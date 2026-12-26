//! Recognises songs by their sound: calculates an audio fingerprint here, on this computer, and asks
//! AcoustID which recording it belongs to and which albums that recording is on. Only the
//! fingerprint and the length of the song leave the computer. Nothing here changes the library.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use rusty_chromaprint::{Configuration, FingerprintCompressor, Fingerprinter};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::State;

use roo_library::han_traditional::Script;
use roo_library::{is_cjk_char, is_collective_artist, name_similarity, normalize_track_match_key, LibraryDatabase};

use crate::commands::album_edit::front_cover_url;
use crate::commands::http::shared_http_client;
use crate::commands::library::LibraryState;
use crate::commands::metadata::{HostError, ACOUSTID_LIMITER, APP_USER_AGENT};

/// The key of this application, compiled in like the KKBOX one.
const APP_KEY: Option<&str> = option_env!("ACOUSTID_APP_KEY");
const API: &str = "https://api.acoustid.org/v2";
/// As much of a song as AcoustID compares.
const LISTEN_SECS: usize = 120;
/// Longer pauses are reported instead of waited for.
const LONGEST_WAIT_MS: u64 = 60_000;
const REMEMBERED: usize = 3000;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SoundTrack {
    pub id: String,
    pub path: String,
    pub title: String,
    pub artist: String,
    /// The name of the album so far, which may be a placeholder.
    pub album: String,
    pub number: u32,
    pub disc: u32,
    pub seconds: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SoundReply {
    /// `ok`, `none` (AcoustID does not know it), `unreadable`, `busy`, `failed`, `nokey` (this build
    /// or its key cannot ask) or `connect` (the person has to connect an AcoustID account first).
    pub status: &'static str,
    pub title: String,
    pub artist: String,
    /// `good` or `maybe`.
    pub level: &'static str,
}

impl SoundReply {
    fn only(status: &'static str) -> Self {
        SoundReply { status, ..Default::default() }
    }
}

/// Where one recording sits on one release.
#[derive(Debug, Clone, Default)]
struct Place {
    release_id: String,
    title: String,
    date: String,
    track_count: usize,
    /// 0 if there is only one.
    disc: u32,
    number: u32,
}

#[derive(Debug, Clone, Default)]
struct Group {
    id: String,
    artist: String,
    kind: String,
    secondary: Vec<String>,
    places: Vec<Place>,
}

#[derive(Debug, Clone, Default)]
struct Song {
    title: String,
    artist: String,
    score: f64,
    /// How many people sent in this pairing of sound and title.
    sources: u64,
    seconds: f64,
    groups: Vec<Group>,
}

// ---------- Fingerprint ----------

fn fingerprint(path: &str) -> anyhow::Result<String> {
    let config = Configuration::preset_test2();
    let mut printer = Fingerprinter::new(&config);
    let mut started = false;
    let mut problem = false;
    let mut left_over = 0usize;
    let mut samples: Vec<i16> = Vec::new();
    roo_decoder::stream_pcm_chunks(path, |rate, l, r| {
        if !started {
            started = true;
            left_over = rate as usize * LISTEN_SECS;
            if printer.start(rate, 2).is_err() {
                problem = true;
                return false;
            }
        }
        let n = l.len().min(r.len()).min(left_over);
        samples.clear();
        for i in 0..n {
            for v in [l[i], r[i]] {
                samples.push((v * 32767.0).round().clamp(-32768.0, 32767.0) as i16);
            }
        }
        printer.consume(&samples);
        left_over -= n;
        left_over > 0
    })?;
    anyhow::ensure!(started && !problem, "no sound");
    printer.finish();
    anyhow::ensure!(!printer.fingerprint().is_empty(), "too short");
    Ok(base64_url(&FingerprintCompressor::from(&config).compress(printer.fingerprint())))
}

/// Base64 for addresses, without padding.
fn base64_url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 3);
    for chunk in bytes.chunks(3) {
        let v = chunk.iter().fold(0u32, |v, b| (v << 8) | *b as u32) << (8 * (3 - chunk.len()));
        for i in 0..=chunk.len() {
            out.push(TABLE[(v >> (18 - 6 * i)) as usize & 63] as char);
        }
    }
    out
}

// ---------- Answers of AcoustID ----------

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

fn list<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

fn number(v: &Value, key: &str) -> u32 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0) as u32
}

fn artists(v: &Value) -> String {
    let all: Vec<&Value> = list(v, "artists").collect();
    let mut out = String::new();
    for (i, a) in all.iter().enumerate() {
        out.push_str(text(a, "name"));
        if i + 1 < all.len() {
            out.push_str(a.get("joinphrase").and_then(Value::as_str).filter(|j| !j.is_empty()).unwrap_or(", "));
        }
    }
    out.trim().to_string()
}

/// 2004, 2004-03 or 2004-03-12.
fn date(v: &Value) -> String {
    let Some(d) = v.get("date") else { return String::new() };
    let (y, m, day) = (number(d, "year"), number(d, "month"), number(d, "day"));
    match (y, m, day) {
        (0, ..) => String::new(),
        (_, 0, _) => format!("{y:04}"),
        (_, _, 0) => format!("{y:04}-{m:02}"),
        _ => format!("{y:04}-{m:02}-{day:02}"),
    }
}

fn read_group(g: &Value, song_artist: &str) -> Group {
    let title = text(g, "title");
    // The service leaves out whatever repeats the level above
    let or = |s: String, other: &str| if s.is_empty() { other.to_string() } else { s };
    let artist = or(artists(g), song_artist);
    let mut places = Vec::new();
    for release in list(g, "releases") {
        for medium in list(release, "mediums") {
            for track in list(medium, "tracks") {
                places.push(Place {
                    release_id: text(release, "id").to_string(),
                    title: or(text(release, "title").to_string(), title),
                    date: date(release),
                    track_count: number(release, "track_count") as usize,
                    disc: if number(release, "medium_count") > 1 { number(medium, "position") } else { 0 },
                    number: number(track, "position"),
                });
            }
        }
    }
    Group {
        id: text(g, "id").to_string(),
        artist,
        kind: text(g, "type").to_string(),
        secondary: list(g, "secondarytypes").filter_map(Value::as_str).map(str::to_string).collect(),
        places,
    }
}

fn read_songs(reply: &Value) -> Vec<Song> {
    let mut songs = Vec::new();
    for result in list(reply, "results") {
        let score = result.get("score").and_then(Value::as_f64).unwrap_or(0.0);
        for r in list(result, "recordings").filter(|r| !text(r, "title").is_empty()) {
            let artist = artists(r);
            songs.push(Song {
                title: text(r, "title").to_string(),
                score,
                sources: number(r, "sources") as u64,
                seconds: r.get("duration").and_then(Value::as_f64).unwrap_or(0.0),
                groups: list(r, "releasegroups").map(|g| read_group(g, &artist)).collect(),
                artist,
            });
        }
    }
    songs
}

/// Songs in simplified Chinese are shown and saved in traditional characters.
fn in_traditional(mut song: Song) -> Song {
    let mut texts = vec![song.title.as_str(), song.artist.as_str()];
    texts.extend(song.groups.iter().flat_map(|g| &g.places).map(|p| p.title.as_str()));
    let script = Script::of(texts);
    song.title = script.text(&song.title);
    song.artist = script.name(&song.artist);
    for group in &mut song.groups {
        group.artist = script.name(&group.artist);
        for place in &mut group.places {
            place.title = script.text(&place.title);
        }
    }
    song
}

/// "Track 7", "音軌 07", "untitled" and the like say nothing about a song.
fn says_nothing(name: &str) -> bool {
    let key = normalize_track_match_key(name);
    let word = key.trim_matches(|c: char| c.is_ascii_digit() || c == ' ');
    let word = word.strip_suffix(" no").unwrap_or(word);
    ["", "track", "audio track", "audiotrack", "title", "no", "unknown", "unknown title", "unknown track", "unknown album", "unknown artist", "untitled", "曲目", "音轨", "未知", "未知专辑", "未知艺术家", "未知标题"]
        .contains(&word)
}

/// Whether the name on file speaks for or against this one; `None` if it says nothing.
fn agreement(local: &str, found: &str) -> Option<f64> {
    if says_nothing(local) || found.is_empty() {
        return None;
    }
    let alike = name_similarity(local, found);
    let cjk = |s: &str| s.chars().any(is_cjk_char);
    // A translated or romanised title cannot be compared
    (alike > 0.5 || cjk(local) == cjk(found)).then_some(alike)
}

/// The most likely song, with the albums of every entry that is the same song.
fn best_song(songs: &[Song], track: &SoundTrack) -> Option<(Song, &'static str)> {
    // File names such as "03 Artist - Title" often know more than the tag
    let stem = Path::new(&track.path).file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let known = |s: &Song| {
        let tag = agreement(&track.title, &s.title);
        let named = !says_nothing(stem) && s.title.chars().count() >= 4 && normalize_track_match_key(stem).contains(&normalize_track_match_key(&s.title));
        if named { Some(1.0) } else { tag }
    };
    let off = |s: &Song| if s.seconds > 0.0 && track.seconds > 0.0 { (s.seconds - track.seconds).abs() } else { 0.0 };
    let most = songs.iter().map(|s| s.sources).max().unwrap_or(0).max(1) as f64;
    let rate = |s: &Song| {
        s.score + 0.4 * known(s).unwrap_or(0.0) + 0.3 * (s.sources as f64 / most) - if off(s) > 7.0 { 0.3 } else { 0.0 }
            + if s.groups.is_empty() { -0.1 } else { 0.0 }
    };
    let best = songs.iter().max_by(|a, b| rate(a).total_cmp(&rate(b)))?;
    let same = |s: &Song| normalize_track_match_key(&s.title) == normalize_track_match_key(&best.title) && name_similarity(&s.artist, &best.artist) >= 0.6;

    let mut song = best.clone();
    for other in songs.iter().filter(|s| !std::ptr::eq(*s, best) && same(s) && s.score >= best.score - 0.1) {
        song.sources += other.sources;
        for group in &other.groups {
            match song.groups.iter_mut().find(|g| g.id == group.id) {
                Some(g) => g.places.extend(group.places.iter().cloned()),
                None => song.groups.push(group.clone()),
            }
        }
    }
    let rival = songs.iter().filter(|s| !same(s) && s.score >= best.score - 0.1).map(|s| s.sources).max().unwrap_or(0);
    let support = known(best);
    let sure = best.score >= 0.85
        && off(best) <= 7.0
        && support.is_none_or(|a| a >= 0.5)
        && (support.is_some_and(|a| a >= 0.8) || rival * 3 < song.sources.max(1));
    Some((song, if sure { "good" } else { "maybe" }))
}

// ---------- Which album ----------

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumChoice {
    pub group_id: String,
    pub release_id: String,
    pub title: String,
    pub artist: String,
    pub year: String,
    pub track_count: usize,
    pub thumb_url: String,
    /// Disc and number of each song of this folder that is on it.
    pub places: HashMap<String, (u32, u32)>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderAlbums {
    /// Every album offered for at least one of the songs, most likely first.
    pub albums: Vec<AlbumChoice>,
    /// The one that most of the folder is from, as an index; `None` for loose songs.
    pub shared: Option<usize>,
    /// The most likely album of each song, as an index.
    pub each: HashMap<String, usize>,
    /// Songs that so many neighbours confirm that their title is beyond doubt.
    pub confirmed: Vec<String>,
}

/// Works out the albums of the songs in one folder. Songs of one folder usually belong together, but
/// a folder of loose songs gets a different album for each of them.
fn arrange(folder: &[(SoundTrack, Option<Song>)]) -> FolderAlbums {
    let size = folder.len();
    let songs: Vec<(&SoundTrack, &Song)> = folder.iter().filter_map(|(t, s)| Some((t, s.as_ref()?))).collect();
    let name = folder
        .first()
        .and_then(|(t, _)| Path::new(&t.path).parent())
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(normalize_track_or_all)
        .unwrap_or_default();
    let ids: BTreeSet<&str> = songs.iter().flat_map(|(_, s)| &s.groups).map(|g| g.id.as_str()).collect();
    // With each album: how well it suits the folder, and how well one song that is alone on it
    let mut rated: Vec<(f64, f64, AlbumChoice)> = Vec::new();
    for id in ids {
        let mut about: Option<(&Group, &Song)> = None;
        let mut releases: HashMap<&str, (&Place, HashMap<String, (u32, u32)>)> = HashMap::new();
        for &(track, song) in &songs {
            for group in song.groups.iter().filter(|g| g.id == id) {
                about.get_or_insert((group, song));
                for p in &group.places {
                    let spots = &mut releases.entry(p.release_id.as_str()).or_insert_with(|| (p, HashMap::new())).1;
                    // On the same release twice: the place that agrees with the number on file
                    if p.number == track.number || !spots.contains_key(&track.id) {
                        spots.insert(track.id.clone(), (p.disc, p.number));
                    }
                }
            }
        }
        let Some((group, song)) = about else { continue };
        let fits = |spots: &HashMap<String, (u32, u32)>| {
            songs.iter().filter(|(t, _)| t.number > 0 && spots.get(&t.id).is_some_and(|s| s.1 == t.number)).count()
        };
        let year = releases.values().map(|(p, _)| p.date.as_str()).filter(|d| !d.is_empty()).min().unwrap_or("").get(..4).unwrap_or("").to_string();
        let Some((place, spots)) = releases.into_values().max_by(|(pa, a), (pb, b)| {
            (a.len(), fits(a))
                .cmp(&(b.len(), fits(b)))
                .then(pb.track_count.abs_diff(size).cmp(&pa.track_count.abs_diff(size)))
                .then_with(|| {
                    let known = |d: &str| if d.is_empty() { "9999".to_string() } else { d.to_string() };
                    known(&pb.date).cmp(&known(&pa.date)).then_with(|| pb.release_id.cmp(&pa.release_id))
                })
        }) else {
            continue;
        };
        let share = |n: usize, of: usize| n as f64 / of.max(1) as f64;
        let title = normalize_track_or_all(&place.title);
        let named = title.chars().count() >= 3 && (name.contains(&title) || name_similarity(&name, &title) >= 0.8);
        let tagged = songs.iter().filter(|(t, _)| spots.contains_key(&t.id) && agreement(&t.album, &place.title).is_some_and(|a| a >= 0.8)).count();
        let mut kind = match group.kind.as_str() {
            "Album" => 0.3,
            "EP" => 0.2,
            "Single" => 0.1,
            _ => 0.0,
        };
        if group.secondary.iter().any(|s| s == "Compilation" || s == "DJ-mix") {
            kind -= 0.3;
        } else if !group.secondary.is_empty() {
            kind -= 0.15;
        }
        if is_collective_artist(&group.artist) {
            kind -= 0.3;
        }
        let hints = kind + 1.5 * share(tagged, spots.len()) + if named { 1.5 } else { 0.0 };
        let together = 3.0 * share(spots.len(), songs.len()) + share(fits(&spots), spots.len()) + share(spots.len(), place.track_count.max(spots.len())) + hints;
        // One number that agrees is mere chance, but the singer's own album is a good guess
        let alone = hints + 0.4 * name_similarity(&group.artist, &song.artist) + 0.1 * share(fits(&spots), spots.len());
        rated.push((together, alone, AlbumChoice {
            group_id: group.id.clone(),
            release_id: place.release_id.clone(),
            title: place.title.clone(),
            artist: group.artist.clone(),
            year: year.clone(),
            track_count: place.track_count,
            thumb_url: format!("https://coverartarchive.org/release-group/{}/front-250", group.id),
            places: spots,
        }));
    }
    let known_year = |a: &AlbumChoice| if a.year.is_empty() { "9999".to_string() } else { a.year.clone() };
    let older = |a: &AlbumChoice, b: &AlbumChoice| known_year(a).cmp(&known_year(b)).then_with(|| a.group_id.cmp(&b.group_id));
    rated.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| older(&a.2, &b.2)));

    let shared = rated.iter().position(|(_, _, a)| a.places.len() >= 2 && a.places.len() * 2 >= songs.len() && a.places.len() * 3 >= size);
    // With most of the songs on it, the others are from there as well, whatever AcoustID knows of them
    let whole = shared.filter(|&i| rated[i].2.places.len() * 5 >= size * 3);
    let mut by_song: Vec<usize> = (0..rated.len()).collect();
    by_song.sort_by(|&a, &b| rated[b].1.total_cmp(&rated[a].1).then_with(|| older(&rated[a].2, &rated[b].2)));

    // Popular songs are on hundreds of collections; only the likely ones are worth offering
    let mut each = HashMap::new();
    let mut kept: BTreeSet<usize> = shared.into_iter().collect();
    for (track, _) in folder {
        let on = |i: &usize| rated[*i].2.places.contains_key(&track.id);
        kept.extend(by_song.iter().copied().filter(on).take(8));
        if let Some(i) = shared.filter(on).or(whole).or_else(|| by_song.iter().copied().find(on)) {
            each.insert(track.id.clone(), i);
        }
    }
    let moved: HashMap<usize, usize> = kept.iter().enumerate().map(|(new, old)| (*old, new)).collect();
    FolderAlbums {
        shared: shared.map(|i| moved[&i]),
        each: each.into_iter().map(|(id, i)| (id, moved[&i])).collect(),
        confirmed: shared.map(|i| &rated[i].2.places).filter(|p| p.len() >= 4).map(|p| p.keys().cloned().collect()).unwrap_or_default(),
        albums: rated.into_iter().enumerate().filter(|(i, _)| kept.contains(i)).map(|(_, r)| r.2).collect(),
    }
}

/// The comparison key of a name, or of all of it if nothing is left outside the brackets.
fn normalize_track_or_all(name: &str) -> String {
    let key = normalize_track_match_key(name);
    if key.is_empty() { name.trim().to_lowercase() } else { key }
}

// ---------- The person's AcoustID account ----------

const USER_KEY: (&str, &str) = ("app", "acoustid_user");

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct UserKey {
    key: String,
    approved: bool,
}

async fn user_key(db: &Arc<LibraryDatabase>) -> UserKey {
    let db = db.clone();
    let raw = tokio::task::spawn_blocking(move || db.kv_cache_get(USER_KEY.0, USER_KEY.1)).await;
    let key: UserKey = raw.ok().and_then(Result::ok).flatten().and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default();
    crate::app_log::hide(&key.key);
    key
}

async fn save_user_key(db: &Arc<LibraryDatabase>, key: UserKey) -> Result<(), String> {
    crate::app_log::hide(&key.key);
    let db = db.clone();
    let value = serde_json::to_string(&key).map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || db.kv_cache_set(USER_KEY.0, USER_KEY.1, &value, roo_library::now_unix_secs() as i64)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
}

enum Answer {
    Json(Value),
    /// The number AcoustID gives its errors.
    Refused(u64),
    Busy,
    Failed,
}

async fn ask(method: &str, user: &str, form: &[(&str, String)]) -> Answer {
    let Some(app) = app_key() else { return Answer::Refused(4) };
    for _ in 0..5 {
        match ACOUSTID_LIMITER.cooldown_remaining_ms() {
            0 => {}
            wait if wait <= LONGEST_WAIT_MS => tokio::time::sleep(Duration::from_millis(wait + 50)).await,
            _ => return Answer::Busy,
        }
        // Keys go into headers, which do not end up in logs
        let mut request = shared_http_client()
            .post(format!("{API}/{method}"))
            .timeout(Duration::from_secs(20))
            .header("User-Agent", APP_USER_AGENT)
            .header("Acoustid-App-Key", &app)
            .form(form);
        if !user.is_empty() {
            request = request.header("Acoustid-User-Key", user);
        }
        let reply = match ACOUSTID_LIMITER.send(request, false).await {
            Ok(reply) => reply,
            Err(HostError::Busy) => continue,
            Err(_) => return Answer::Failed,
        };
        let body: Value = reply.json().await.unwrap_or(Value::Null);
        let code = body.pointer("/error/code").and_then(Value::as_u64);
        if code == Some(14) {
            ACOUSTID_LIMITER.refused(None);
            continue;
        }
        return match (text(&body, "status"), code) {
            ("ok", _) => Answer::Json(body),
            (_, Some(code)) => Answer::Refused(code),
            _ => Answer::Failed,
        };
    }
    Answer::Busy
}

fn app_key() -> Option<String> {
    #[cfg(test)]
    if let Ok(key) = std::env::var("ACOUSTID_TEST_KEY") {
        return Some(key);
    }
    APP_KEY.map(str::trim).filter(|k| !k.is_empty()).map(str::to_string)
}

/// Asks what became of a key; drops it if it is of no use any more.
async fn check_user_key(db: &Arc<LibraryDatabase>, key: UserKey) -> &'static str {
    if key.key.is_empty() {
        return "none";
    }
    let Answer::Json(reply) = ask("user/link_status", &key.key, &[]).await else { return "unknown" };
    match reply.pointer("/key/state").and_then(Value::as_str).unwrap_or("") {
        "approved" => {
            if !key.approved {
                let _ = save_user_key(db, UserKey { approved: true, ..key }).await;
            }
            "approved"
        }
        "pending" => "pending",
        _ => {
            let _ = save_user_key(db, UserKey::default()).await;
            "none"
        }
    }
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectRequest {
    pub url: String,
    pub code: String,
}

/// Starts connecting an AcoustID account. The person approves it on acoustid.org, so no password or
/// key ever passes through rooPlayer's window.
#[tauri::command]
pub async fn sound_id_connect(lib: State<'_, LibraryState>) -> Result<ConnectRequest, String> {
    let reply = match ask("user/request_link", "", &[("device", "rooPlayer".into())]).await {
        Answer::Json(reply) => reply,
        Answer::Refused(4) => return Err("NOKEY".into()),
        Answer::Busy => return Err("BUSY".into()),
        _ => return Err("FAILED".into()),
    };
    let user = reply.get("user").unwrap_or(&Value::Null);
    let link = user.get("link").unwrap_or(&Value::Null);
    let (key, url) = (text(user, "apikey"), text(link, "url"));
    if key.is_empty() || !url.starts_with("https://acoustid.org/") {
        return Err("FAILED".into());
    }
    save_user_key(&lib.db, UserKey { key: key.to_string(), approved: false }).await?;
    Ok(ConnectRequest { url: url.to_string(), code: text(link, "code").to_string() })
}

/// `approved`, `pending`, `none` or `unknown` (no answer).
#[tauri::command]
pub async fn sound_id_connection(lib: State<'_, LibraryState>) -> Result<&'static str, String> {
    let key = user_key(&lib.db).await;
    Ok(check_user_key(&lib.db, key).await)
}

// ---------- Commands ----------

struct Heard {
    stamp: (String, u64, Option<std::time::SystemTime>),
    songs: Vec<Song>,
}

/// What was already asked since the program started, so that opening the editor again costs nothing.
static HEARD: LazyLock<Mutex<HashMap<String, Heard>>> = LazyLock::new(Default::default);

fn heard<T>(id: &str, read: impl FnOnce(&Heard) -> T) -> Option<T> {
    HEARD.lock().unwrap_or_else(|e| e.into_inner()).get(id).map(read)
}

fn reply_for(songs: &[Song], track: &SoundTrack) -> SoundReply {
    match best_song(songs, track).map(|(song, level)| (in_traditional(song), level)) {
        Some((song, level)) => SoundReply { status: "ok", title: song.title, artist: song.artist, level },
        None => SoundReply::only("none"),
    }
}

async fn identify(db: &Arc<LibraryDatabase>, track: &SoundTrack) -> SoundReply {
    if app_key().is_none() {
        return SoundReply::only("nokey");
    }
    let path = track.path.clone();
    let id = track.id.clone();
    let known_seconds = track.seconds;
    let listened = tokio::task::spawn_blocking(move || {
        let file = std::fs::metadata(&path).ok()?;
        let stamp = (path.clone(), file.len(), file.modified().ok());
        if let Some(songs) = heard(&id, |h| (h.stamp == stamp).then(|| h.songs.clone())).flatten() {
            return Some((stamp, Err(songs)));
        }
        let seconds = if known_seconds >= 1.0 {
            known_seconds
        } else {
            roo_decoder::probe_pcm_frames(&path).map(|(rate, frames)| frames as f64 / rate.max(1) as f64).ok()?
        };
        // A broken file must not take the whole search down with it
        let print = std::panic::catch_unwind(|| fingerprint(&path)).ok()?.ok()?;
        Some((stamp, Ok((print, seconds))))
    })
    .await
    .ok()
    .flatten();
    let (stamp, sound) = match listened {
        None => return SoundReply::only("unreadable"),
        Some((_, Err(songs))) => return reply_for(&songs, track),
        Some((stamp, Ok(sound))) => (stamp, sound),
    };

    let mut key = user_key(db).await;
    if !key.key.is_empty() && !key.approved {
        key.approved = check_user_key(db, key.clone()).await == "approved";
    }
    let mut user = if key.approved { key.key.clone() } else { String::new() };
    let form = [
        ("duration", format!("{}", (sound.1.round() as u64).max(1))),
        ("fingerprint", sound.0),
        ("meta", "recordings releasegroups releases tracks sources compress".to_string()),
    ];
    let reply = loop {
        match ask("lookup", &user, &form).await {
            Answer::Json(reply) => break reply,
            Answer::Busy => return SoundReply::only("busy"),
            Answer::Refused(4) => return SoundReply::only("nokey"),
            Answer::Refused(21) => return SoundReply::only("connect"),
            // The person may have disconnected it on the website
            Answer::Refused(6) if !user.is_empty() => {
                check_user_key(db, key.clone()).await;
                user.clear();
            }
            Answer::Refused(6) => return SoundReply::only("connect"),
            _ => return SoundReply::only("failed"),
        }
    };
    let songs = read_songs(&reply);
    let answer = reply_for(&songs, track);
    let mut all = HEARD.lock().unwrap_or_else(|e| e.into_inner());
    if all.len() >= REMEMBERED {
        all.clear();
    }
    all.insert(track.id.clone(), Heard { stamp, songs });
    answer
}

#[tauri::command]
pub async fn sound_id_track(lib: State<'_, LibraryState>, track: SoundTrack) -> Result<SoundReply, String> {
    Ok(identify(&lib.db, &track).await)
}

/// The albums for the songs of one folder, from the answers `sound_id_track` already got.
#[tauri::command]
pub async fn sound_id_albums(tracks: Vec<SoundTrack>) -> Result<FolderAlbums, String> {
    let folder: Vec<(SoundTrack, Option<Song>)> = tracks
        .into_iter()
        .map(|t| {
            let song = heard(&t.id, |h| best_song(&h.songs, &t)).flatten().map(|(song, _)| in_traditional(song));
            (t, song)
        })
        .collect();
    Ok(arrange(&folder))
}

/// The front cover for a chosen album; empty if there is none.
#[tauri::command]
pub async fn sound_id_cover(release_id: String, group_id: String) -> Result<String, String> {
    Ok(front_cover_url(&json!({ "id": release_id, "release-group": { "id": group_id } })).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str, path: &str, title: &str, number: u32, seconds: f64) -> SoundTrack {
        SoundTrack { id: id.into(), path: path.into(), title: title.into(), album: "Unknown Album".into(), artist: "Lowdown".into(), number, seconds, ..Default::default() }
    }

    fn on(group: &str, kind: &str, secondary: &[&str], artist: &str, places: &[(&str, &str, usize, u32)]) -> Group {
        Group {
            id: group.into(),
            artist: artist.into(),
            kind: kind.into(),
            secondary: secondary.iter().map(|s| s.to_string()).collect(),
            places: places
                .iter()
                .map(|(title, date, count, number)| Place {
                    release_id: format!("{group}-{title}-{date}"),
                    title: title.to_string(),
                    date: date.to_string(),
                    track_count: *count,
                    disc: 0,
                    number: *number,
                })
                .collect(),
        }
    }

    fn song(title: &str, artist: &str, sources: u64, seconds: f64, groups: Vec<Group>) -> Song {
        Song { title: title.into(), artist: artist.into(), score: 0.98, sources, seconds, groups }
    }

    #[test]
    fn test_reading_an_answer() {
        let reply = json!({ "status": "ok", "results": [{ "id": "a", "score": 0.99, "recordings": [
            { "id": "r1", "title": "Für Elise", "duration": 147.0, "sources": 29, "artists": [{ "name": "Richard" , "joinphrase": " & " }, { "name": "Orchestra" }],
              "releasegroups": [{ "id": "g", "title": "Träumereien", "type": "Album", "secondarytypes": ["Compilation"], "releases": [
                { "id": "x", "date": { "year": 1984 }, "track_count": 32, "medium_count": 2, "mediums": [{ "position": 2, "tracks": [{ "position": 6 }] }] },
                { "id": "y", "title": "Rêveries", "date": { "year": 1979, "month": 3 }, "track_count": 16, "medium_count": 1, "mediums": [{ "position": 1, "tracks": [{ "position": 7 }] }] }] }] },
            { "id": "r2" }] }] });
        let songs = read_songs(&reply);
        assert_eq!(songs.len(), 1, "an entry without a title is of no use");
        assert_eq!((songs[0].artist.as_str(), songs[0].sources), ("Richard & Orchestra", 29));
        let g = &songs[0].groups[0];
        assert_eq!(g.artist, "Richard & Orchestra", "left out because it is the same as that of the song");
        assert_eq!((g.places[0].title.as_str(), g.places[0].date.as_str(), g.places[0].disc, g.places[0].number), ("Träumereien", "1984", 2, 6));
        assert_eq!((g.places[1].title.as_str(), g.places[1].date.as_str(), g.places[1].disc), ("Rêveries", "1979-03", 0));
    }

    #[test]
    fn test_names_that_say_nothing() {
        for name in ["Track 1", "track07", "音軌 12", "", "03", "Unknown Album", "未知專輯", "AudioTrack 05", "Track No07"] {
            assert!(says_nothing(name), "{name}");
        }
        for name in ["Tracks of My Tears", "1999 Party", "Unknown Pleasures", "夜曲"] {
            assert!(!says_nothing(name), "{name}");
        }
    }

    #[test]
    fn test_how_sure_the_song_is() {
        let elise = || song("Für Elise", "Richard Clayderman", 29, 147.0, vec![on("g", "Album", &[], "Richard Clayderman", &[("A", "1980", 16, 1)])]);
        let level = |songs: &[Song], t: &SoundTrack| best_song(songs, t).map(|(s, l)| (s.title, l)).unwrap();
        let unnamed = track("t", "Z:/x/16898.flac", "Track 3", 3, 147.0);
        assert_eq!(level(&[elise()], &unnamed), ("Für Elise".into(), "good"));

        let other = song("Moonlight", "Somebody", 25, 147.0, vec![]);
        assert_eq!(level(&[elise(), other.clone()], &unnamed).1, "maybe", "two titles are about equally common");
        let named = track("t", "Z:/x/03 Somebody - Moonlight.flac", "Track 3", 3, 147.0);
        assert_eq!(level(&[elise(), other], &named), ("Moonlight".into(), "good"), "the file name decides");

        assert_eq!(level(&[elise()], &track("t", "Z:/x/1.flac", "Yesterday Once More", 3, 147.0)).1, "maybe", "contradicts the title on file");
        assert_eq!(level(&[elise()], &track("t", "Z:/x/1.flac", "給愛麗絲", 3, 147.0)).1, "good", "a translated title is no contradiction");
        assert_eq!(level(&[elise()], &track("t", "Z:/x/1.flac", "Track 1", 1, 190.0)).1, "maybe", "much longer");
        let weak = Song { score: 0.6, ..elise() };
        assert_eq!(level(&[weak], &unnamed).1, "maybe");
        assert!(best_song(&[], &unnamed).is_none());
    }

    #[test]
    fn test_folder_of_one_album_stays_together() {
        let own = |n: u32| on("own", "Album", &[], "The Bass Gang", &[("La contrabbassata", "2003", 3, n), ("La contrabbassata (reissue)", "2010", 9, n)]);
        let hits = |n: u32| on(&format!("hits{n}"), "Album", &["Compilation"], "Various Artists", &[("Hits", "2001", 40, n)]);
        let folder: Vec<_> = (1..=3)
            .map(|n| (track(&format!("t{n}"), "Z:/855/1462/x.flac", &format!("Track {n}"), n, 100.0), Some(song(&format!("S{n}"), "The Bass Gang", 1, 100.0, vec![hits(n), own(n)]))))
            .chain([(track("t4", "Z:/855/1462/x.flac", "Track 4", 4, 100.0), None)])
            .collect();
        let found = arrange(&folder);
        let shared = &found.albums[found.shared.unwrap()];
        assert_eq!((shared.title.as_str(), shared.year.as_str(), shared.places["t2"]), ("La contrabbassata", "2003", (0, 2)));
        assert!(found.each.len() == 4 && found.each.values().all(|i| Some(*i) == found.shared), "also the song nobody knows");
    }

    #[test]
    fn test_loose_songs_get_their_own_albums() {
        // The same collection has only two of the five songs
        let folder: Vec<_> = (1..=5)
            .map(|n| {
                let mut groups = vec![on(&format!("album{n}"), "Album", &[], &format!("Singer {n}"), &[(&format!("Album {n}"), "1990", 10, n)])];
                if n <= 2 {
                    groups.push(on("now", "Album", &["Compilation"], "Various Artists", &[("Now 40", "1998", 40, n)]));
                }
                (track(&format!("t{n}"), "Z:/loose/x.flac", "Track 1", 1, 100.0), Some(song(&format!("S{n}"), &format!("Singer {n}"), 5, 100.0, groups)))
            })
            .collect();
        let found = arrange(&folder);
        assert_eq!(found.shared, None);
        for n in 1..=5 {
            assert_eq!(found.albums[found.each[&format!("t{n}")]].title, format!("Album {n}"));
        }
    }

    #[test]
    fn simplified_songs_are_written_in_traditional() {
        let place = Place { title: "头发乱了".into(), ..Default::default() };
        let group = Group { artist: "钟镇涛".into(), places: vec![place], ..Default::default() };
        let song = in_traditional(Song { title: "只要为你活一天".into(), artist: "钟镇涛".into(), groups: vec![group], ..Default::default() });
        assert_eq!((song.title.as_str(), song.artist.as_str()), ("只要為你活一天", "鍾鎮濤"));
        assert_eq!((song.groups[0].artist.as_str(), song.groups[0].places[0].title.as_str()), ("鍾鎮濤", "頭髮亂了"));
        let japanese = in_traditional(Song { title: "国境の南".into(), artist: "松山千春".into(), ..Default::default() });
        assert_eq!(japanese.title, "国境の南");
    }

    #[test]
    fn test_folder_name_picks_the_sampler() {
        let folder: Vec<_> = (1..=2)
            .map(|n| {
                let groups = vec![
                    on(&format!("album{n}"), "Album", &[], "Snow Patrol", &[("Eyes Open", "2006", 11, 7)]),
                    on("sampler", "Album", &["Compilation"], "Various Artists", &[("Dynaudio Sampler, Volume 1", "2010", 15, n)]),
                ];
                (track(&format!("t{n}"), "Z:/FLAC/Dynaudio Sampler, Volume 1/02 Chasing Cars.flac", "Chasing Cars", n, 100.0), Some(song("Chasing Cars", "Snow Patrol", 5, 100.0, groups)))
            })
            .collect();
        let found = arrange(&folder);
        assert_eq!(found.albums[found.shared.unwrap()].title, "Dynaudio Sampler, Volume 1");
        assert_eq!(base64_url(&[1, 0, 0, 32, 10, 169, 255]), "AQAAIAqp_w");
    }

    /// Whole folders of the library against the real service:
    /// `ACOUSTID_TEST_KEY=… SOUND_FILES=list.json cargo test -p rooplayer sound_live -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs the internet, a key and music files"]
    async fn test_sound_live() {
        let list: Value = serde_json::from_str(&std::fs::read_to_string(std::env::var("SOUND_FILES").unwrap()).unwrap()).unwrap();
        let db = Arc::new(LibraryDatabase::open(&std::env::temp_dir().join(format!("roo_sound_{}.db", std::process::id()))).unwrap());
        for tracks in list.as_array().unwrap() {
            let tracks: Vec<SoundTrack> = serde_json::from_value(tracks.clone()).unwrap();
            let started = std::time::Instant::now();
            let slots = Arc::new(tokio::sync::Semaphore::new(4));
            let jobs: Vec<_> = tracks
                .iter()
                .cloned()
                .map(|t| {
                    let (db, slots) = (db.clone(), slots.clone());
                    tokio::spawn(async move {
                        let _slot = slots.acquire_owned().await;
                        identify(&db, &t).await
                    })
                })
                .collect();
            let mut replies = Vec::new();
            for job in jobs {
                replies.push(job.await.unwrap());
            }
            let found = sound_id_albums(tracks.clone()).await.unwrap();
            println!("== {} ({:?}) shared {:?}", Path::new(&tracks[0].path).parent().unwrap().display(), started.elapsed(),
                found.shared.map(|i| { let a = &found.albums[i]; format!("{} / {} / {} / {} of {} / {}", a.title, a.artist, a.year, a.places.len(), a.track_count, a.release_id) }));
            for (t, r) in tracks.iter().zip(&replies) {
                let album = found.each.get(&t.id).map(|&i| (&found.albums[i], found.albums[i].places.get(&t.id).copied()));
                println!("  {:>2} {:30} {:5} {:5} {} | {} | {}", t.number, t.title.chars().take(30).collect::<String>(), r.status, r.level, r.title, r.artist,
                    album.map(|(a, p)| format!("{} ({}) {:?}", a.title, a.year, p)).unwrap_or_default());
            }
        }
    }
}
