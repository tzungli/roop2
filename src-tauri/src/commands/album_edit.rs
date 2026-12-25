//! Finds the release a local album was made from, for the album editor: asks MusicBrainz, iTunes,
//! TIDAL and Discogs, compares every track list with the local one, and loads all details of the chosen release.
//! Nothing here changes the library; the editor shows the result and the person decides.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Runtime, State};

use roo_library::credits::normalize_person_name;
use roo_library::han_traditional::{both_scripts, both_scripts_of, Script, Spellings};
use roo_library::{
    align_release, clean_album_title_for_search, escape_lucene_term, is_cjk_char, is_collective_artist, now_unix_secs,
    read_release_tags, release_facts, release_name_similarity, ReleaseFacts, toc_query, Alignment, LocalAlbum, LocalTrack, ReleaseTags, Verdict,
};

use crate::commands::discogs_release;
use crate::commands::enrich::fetch_tidal_album_credits_internal;
use crate::commands::http::shared_http_client;
use crate::commands::identify::{fetch_musicbrainz, release_id_from, search_queries, Fetched, EVERYTHING};
use crate::commands::library::LibraryState;
use crate::commands::metadata::{extract_discogs_api_url_from_web_url, has_discogs_credentials, mb_cooldown_remaining_ms, HostError, ITUNES_LIMITER};
use crate::commands::tidal::{TidalBgApiError, TidalState};

const LISTING: &str = "recordings+artist-credits+labels+release-groups";
/// How long a person waits for a busy MusicBrainz before the editor says so.
const PATIENCE: Duration = Duration::from_secs(45);
const SHOWN_PER_SOURCE: usize = 10;
const TIDAL_CACHE_SECS: u64 = 24 * 3600;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EditedAlbum {
    pub album_key: String,
    pub title: String,
    pub artist: String,
    pub year: Option<u32>,
    pub catalog_number: String,
    pub barcode: String,
    /// The first file, whose tags may already name the release.
    pub file_path: String,
    pub tracks: Vec<EditedTrack>,
    /// How the library already writes the names of people.
    #[serde(skip)]
    pub known_names: Spellings,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EditedTrack {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub number: u32,
    pub disc: u32,
    pub seconds: f64,
}

impl EditedAlbum {
    fn as_local(&self) -> LocalAlbum {
        LocalAlbum {
            album_key: self.album_key.clone(),
            title: self.title.clone(),
            artist: self.artist.clone(),
            tracks: self
                .tracks
                .iter()
                .map(|t| LocalTrack {
                    id: t.id.clone(),
                    title: t.title.clone(),
                    artist: t.artist.clone(),
                    number: t.number,
                    disc: t.disc.max(1),
                    duration: t.seconds,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FoundRelease {
    pub source: &'static str,
    pub id: String,
    pub url: String,
    pub title: String,
    pub artist: String,
    pub year: String,
    /// When the album first came out, if this is a later edition.
    pub original_year: String,
    pub genre: String,
    pub label: String,
    pub catalog_number: String,
    pub barcode: String,
    pub country: String,
    /// CD, vinyl and so on, if the source tells.
    pub format: String,
    pub thumb_url: String,
    pub cover_url: String,
    /// Tracks on the release, and how many of the local ones were found on it.
    pub track_count: usize,
    pub matched: usize,
    pub local_count: usize,
    /// `good`, `maybe` or `weak`.
    pub level: &'static str,
    pub score: f64,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchOutcome {
    /// `ok`, `busy` (try again later), `failed`, `off` (not signed in, or no token) or
    /// `denied` (the token is not accepted).
    pub status: &'static str,
    pub releases: Vec<FoundRelease>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteTrack {
    pub title: String,
    pub artist: String,
    pub number: u32,
    pub disc: u32,
    pub seconds: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteCredit {
    /// Position in `tracks`; `None` for the whole album.
    pub track: Option<usize>,
    pub name: String,
    pub role: String,
    pub role_raw: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackPair {
    pub track_id: String,
    pub index: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseDetails {
    #[serde(flatten)]
    pub release: FoundRelease,
    pub tracks: Vec<RemoteTrack>,
    pub pairs: Vec<TrackPair>,
    pub credits: Vec<RemoteCredit>,
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

fn list<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

fn any_id(v: &Value) -> String {
    v.get("id").map(|id| id.as_str().map(str::to_string).unwrap_or_else(|| id.to_string())).unwrap_or_default()
}

fn credit_name(entries: &[&Value]) -> String {
    let last = entries.len().saturating_sub(1);
    let mut out = String::new();
    for (i, c) in entries.iter().enumerate() {
        out.push_str(c.get("name").and_then(Value::as_str).unwrap_or(""));
        if i < last {
            out.push_str(c.get("joinphrase").and_then(Value::as_str).filter(|j| !j.is_empty()).unwrap_or(", "));
        }
    }
    out.trim().to_string()
}

/// "℗ 2004 London Symphony Orchestra Ltd" is the closest thing to a label that the shops give.
fn label_from_copyright(raw: &str) -> String {
    let after = raw.rsplit(['℗', '©']).next().unwrap_or(raw).trim();
    let after = after.strip_prefix("(P)").or_else(|| after.strip_prefix("(C)")).unwrap_or(after);
    let name = after.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, ' ' | ',' | '.' | '-' | '/' | '&'));
    let name = name.strip_prefix("by ").unwrap_or(name);
    let lower = name.to_ascii_lowercase();
    let cut = ["under exclusive licen", "exclusively licensed", "licensed to", "a division of", "a label of", "marketed by", "distributed by", ";"]
        .iter()
        .filter_map(|p| lower.find(p))
        .min()
        .unwrap_or(name.len());
    name[..cut].trim().trim_end_matches([',', '.', ' ']).to_string()
}

fn plain_code(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_uppercase).collect::<String>().trim_start_matches('0').to_string()
}

// ---------- One shape for every service: that of MusicBrainz, plus "roo" for the rest ----------

/// A shop's album with its songs.
fn itunes_release(album: &Value, songs: &[&Value], country: &str) -> Value {
    let title = text(album, "collectionName").trim_end_matches(" - EP").trim_end_matches(" - Single");
    let mut discs: Vec<(u64, Vec<Value>)> = Vec::new();
    for song in songs {
        let disc = song.get("discNumber").and_then(Value::as_u64).unwrap_or(1);
        let track = json!({
            "position": song.get("trackNumber"), "title": text(song, "trackName"), "length": song.get("trackTimeMillis"),
            "artist-credit": [{ "name": text(song, "artistName") }],
        });
        match discs.iter_mut().find(|(d, _)| *d == disc) {
            Some((_, tracks)) => tracks.push(track),
            None => discs.push((disc, vec![track])),
        }
    }
    discs.sort_by_key(|(d, _)| *d);
    for (_, tracks) in &mut discs {
        tracks.sort_by_key(|t| t.get("position").and_then(Value::as_u64).unwrap_or(0));
    }
    let art = text(album, "artworkUrl100");
    json!({
        "id": album.get("collectionId").map(Value::to_string).unwrap_or_default(),
        "title": title,
        "artist-credit": [{ "name": text(album, "artistName") }],
        "date": text(album, "releaseDate").get(..10).unwrap_or(""),
        "label-info": [{ "label": { "name": label_from_copyright(text(album, "copyright")) } }],
        "media": discs.into_iter().map(|(d, tracks)| json!({ "position": d, "tracks": tracks })).collect::<Vec<_>>(),
        "roo": {
            "genre": text(album, "primaryGenreName"), "url": text(album, "collectionViewUrl"), "country": country,
            "trackCount": album.get("trackCount"),
            "thumb": art.replace("100x100bb", "200x200bb"), "cover": art.replace("100x100bb", "1400x1400bb"),
        },
    })
}

fn tidal_title(v: &Value) -> String {
    let (title, version) = (text(v, "title"), text(v, "version"));
    if version.is_empty() || title.contains(version) { title.to_string() } else { format!("{title} ({version})") }
}

fn tidal_artists(v: &Value) -> String {
    let names: Vec<&str> = list(v, "artists").map(|a| text(a, "name")).filter(|n| !n.is_empty()).collect();
    if names.is_empty() { v.pointer("/artist/name").and_then(Value::as_str).unwrap_or("").to_string() } else { names.join(", ") }
}

fn tidal_release(album: &Value, items: &[Value]) -> Value {
    let mut discs: Vec<(u64, Vec<Value>)> = Vec::new();
    for entry in items {
        let track = entry.get("item").unwrap_or(entry);
        if text(entry, "type") == "video" {
            continue;
        }
        let disc = track.get("volumeNumber").and_then(Value::as_u64).unwrap_or(1);
        let row = json!({
            "id": any_id(track), "position": track.get("trackNumber"), "title": tidal_title(track),
            "length": track.get("duration").and_then(Value::as_f64).map(|s| s * 1000.0),
            "artist-credit": [{ "name": tidal_artists(track) }],
        });
        match discs.iter_mut().find(|(d, _)| *d == disc) {
            Some((_, tracks)) => tracks.push(row),
            None => discs.push((disc, vec![row])),
        }
    }
    let image = |size: u32| match text(album, "cover") {
        "" => String::new(),
        id => format!("https://resources.tidal.com/images/{}/{size}x{size}.jpg", id.replace('-', "/")),
    };
    json!({
        "id": any_id(album), "title": tidal_title(album), "artist-credit": [{ "name": tidal_artists(album) }],
        "date": text(album, "releaseDate"), "barcode": text(album, "upc"),
        "label-info": [{ "label": { "name": label_from_copyright(text(album, "copyright")) } }],
        "media": discs.into_iter().map(|(d, tracks)| json!({ "position": d, "tracks": tracks })).collect::<Vec<_>>(),
        "roo": { "url": format!("https://tidal.com/album/{}", any_id(album)), "thumb": image(320), "cover": image(1280),
            "trackCount": album.get("numberOfTracks") },
    })
}

/// Composers whom MusicBrainz credits on the sleeve of a classical release, while the recordings
/// themselves name only the performers. A songwriter who also sings is never among them.
fn sleeve_only_composers(release: &Value) -> HashSet<String> {
    let (mut composers, mut performers) = (HashSet::new(), HashSet::new());
    for recording in list(release, "media").flat_map(|m| list(m, "tracks")).filter_map(|t| t.get("recording")) {
        for artist in list(recording, "artist-credit").filter_map(|c| c.get("artist")) {
            performers.insert(any_id(artist));
        }
        for work in list(recording, "relations").filter_map(|r| r.get("work")) {
            for relation in list(work, "relations").filter(|r| text(r, "type") == "composer") {
                composers.extend(relation.get("artist").map(any_id));
            }
        }
    }
    composers.retain(|id| !performers.contains(id));
    composers
}

fn credited(v: &Value, leave_out: &HashSet<String>) -> String {
    let all: Vec<&Value> = list(v, "artist-credit").collect();
    let kept: Vec<&Value> =
        all.iter().copied().filter(|c| c.get("artist").is_none_or(|a| !leave_out.contains(&any_id(a)))).collect();
    credit_name(if kept.is_empty() { &all } else { &kept })
}

fn track_performer(track: &Value, composers: &HashSet<String>) -> String {
    let on_track: Vec<&Value> = list(track, "artist-credit").collect();
    let only_composers = !composers.is_empty()
        && on_track.iter().all(|c| c.get("artist").is_some_and(|a| composers.contains(&any_id(a))));
    match track.get("recording").filter(|r| only_composers && r.get("artist-credit").is_some()) {
        Some(recording) => credited(recording, composers),
        None => credited(track, composers),
    }
}

fn title_case(s: &str) -> String {
    s.split(' ')
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn musicbrainz_genre(release: &Value) -> String {
    let group = release.get("release-group").unwrap_or(&Value::Null);
    list(release, "genres")
        .chain(list(group, "genres"))
        .max_by_key(|g| g.get("count").and_then(Value::as_i64).unwrap_or(0))
        .map(|g| title_case(text(g, "name")))
        .unwrap_or_default()
}

fn describe(source: &'static str, release: &Value, alignment: Option<&Alignment>, album: &EditedAlbum) -> FoundRelease {
    let roo = &release["roo"];
    let id = any_id(release);
    let label = |key: &str| {
        list(release, "label-info")
            .filter_map(|l| if key == "name" { l.pointer("/label/name") } else { l.get(key) }.and_then(Value::as_str))
            .map(str::trim)
            .find(|s| !s.is_empty() && !s.starts_with('['))
            .unwrap_or("")
            .to_string()
    };
    let mut found = FoundRelease {
        source,
        title: text(release, "title").to_string(),
        artist: credited(release, &sleeve_only_composers(release)),
        year: text(release, "date").get(..4).unwrap_or("").to_string(),
        genre: text(roo, "genre").to_string(),
        label: label("name"),
        catalog_number: label("catalog-number"),
        barcode: text(release, "barcode").to_string(),
        country: text(release, "country").to_string(),
        url: text(roo, "url").to_string(),
        format: text(roo, "format").to_string(),
        thumb_url: text(roo, "thumb").to_string(),
        cover_url: text(roo, "cover").to_string(),
        track_count: roo.get("trackCount").and_then(Value::as_u64).unwrap_or(0) as usize,
        local_count: album.tracks.len(),
        level: "weak",
        id,
        ..Default::default()
    };
    if source == "musicbrainz" {
        found.url = format!("https://musicbrainz.org/release/{}", found.id);
        found.genre = musicbrainz_genre(release);
        let first = release.pointer("/release-group/first-release-date").and_then(Value::as_str).unwrap_or("");
        found.original_year = first.get(..4).unwrap_or("").to_string();
        let own_cover = release.pointer("/cover-art-archive/front").and_then(Value::as_bool).unwrap_or(false);
        let group = release.pointer("/release-group/id").and_then(Value::as_str).unwrap_or("");
        let base = if own_cover || group.is_empty() { format!("release/{}", found.id) } else { format!("release-group/{group}") };
        found.thumb_url = format!("https://coverartarchive.org/{base}/front-250");
        found.cover_url = format!("https://coverartarchive.org/{base}/front-1200");
    }
    if found.track_count == 0 {
        found.track_count = list(release, "media").map(|m| list(m, "tracks").count()).sum();
    }
    if let Some(a) = alignment {
        found.matched = a.pairs.len();
        found.level = match a.verdict() {
            Verdict::Sure => "good",
            Verdict::Check => "maybe",
            Verdict::No => "weak",
        };
        found.score = a.score();
    } else {
        let (title, artist) = release_name_similarity(&album.as_local(), release);
        found.score = 0.5 * title + 0.4 * artist;
    }
    // Several editions often share one track list; what is known about this copy decides
    let same = |a: &str, b: &str| !plain_code(a).is_empty() && plain_code(a) == plain_code(b);
    if same(&album.barcode, &found.barcode) {
        found.score += 0.5;
    }
    if same(&album.catalog_number, &found.catalog_number) {
        found.score += 0.3;
    }
    if album.year.is_some_and(|y| found.year == y.to_string()) {
        found.score += 0.1;
    }
    // Between equals the others win: they have covers and, for MusicBrainz, links to people and works
    if source == "discogs" {
        found.score -= 0.1;
    }
    Rewriter::of(release, album).describe(&mut found);
    found
}

fn rank(mut found: Vec<FoundRelease>) -> Vec<FoundRelease> {
    let order = |level: &str| ["good", "maybe", "weak"].iter().position(|l| *l == level);
    found.sort_by(|a, b| order(a.level).cmp(&order(b.level)).then(b.score.total_cmp(&a.score)));
    let mut seen = HashSet::new();
    found.retain(|f| seen.insert(f.id.clone()));
    // The shops list some Chinese albums twice, in either script; written alike they are the same
    let mut shown = HashSet::new();
    found.retain(|f| {
        !f.title.chars().any(is_cjk_char)
            || shown.insert(format!("{:?}", (&f.title, &f.artist, &f.year, &f.label, &f.catalog_number, &f.barcode, &f.country, &f.format, f.track_count, f.matched)))
    });
    // What has nothing in common with the album only distracts from what has
    if found.iter().any(|f| f.score >= 0.7) {
        found.retain(|f| f.matched > 0 || f.score >= 0.3);
    }
    found.truncate(SHOWN_PER_SOURCE);
    found
}

fn judge(source: &'static str, releases: &[Value], album: &EditedAlbum) -> Vec<FoundRelease> {
    let local = album.as_local();
    rank(releases.iter().map(|r| describe(source, r, align_release(&local, r).as_ref(), album)).collect())
}

fn has_good(source: &'static str, releases: &[Value], album: &EditedAlbum) -> bool {
    judge(source, releases, album).first().is_some_and(|f| f.level == "good")
}

/// Writes what a source says in traditional characters if it is in simplified ones.
struct Rewriter {
    script: Script,
    titles: Spellings,
    names: Spellings,
}

impl Rewriter {
    /// All titles of the release decide together whether it is Chinese at all.
    fn of(release: &Value, album: &EditedAlbum) -> Self {
        let mut texts = vec![text(release, "title").to_string(), credited(release, &HashSet::new())];
        texts.extend(list(release, "media").flat_map(|m| list(m, "tracks")).map(|t| text(t, "title").to_string()));
        Rewriter {
            script: Script::of(texts.iter().map(String::as_str)),
            titles: Spellings::new(album.tracks.iter().map(|t| t.title.as_str()).chain([album.title.as_str()])),
            names: Spellings::new(album.tracks.iter().map(|t| t.artist.as_str()).chain([album.artist.as_str()])).with(album.known_names.clone()),
        }
    }

    /// The way the person already writes it wins, for it settles 后 or 後 and the like.
    fn title(&self, raw: &str) -> String {
        match self.titles.get(raw).filter(|_| self.script.converts(raw)) {
            Some(own) => own.to_string(),
            None => self.script.text(raw),
        }
    }

    fn name(&self, raw: &str) -> String {
        match self.names.get(raw).filter(|_| self.script.converts(raw)) {
            Some(own) => own.to_string(),
            None => self.script.name(raw),
        }
    }

    fn describe(&self, found: &mut FoundRelease) {
        found.title = self.title(&found.title);
        found.artist = self.name(&found.artist);
        found.label = self.script.name(&found.label);
        found.genre = self.script.text(&found.genre);
    }

    fn facts(&self, facts: &mut ReleaseFacts) {
        facts.title = self.title(&facts.title);
        facts.artist = self.name(&facts.artist);
        facts.label = self.script.name(&facts.label);
        for credit in &mut facts.credits {
            credit.person_name = self.name(&credit.person_name);
            credit.person_norm = normalize_person_name(&credit.person_name);
        }
        for work in &mut facts.works {
            work.title = self.title(&work.title);
            work.main_title = self.title(&work.main_title);
            work.composer = self.name(&work.composer);
        }
        // Both spellings stay known, so that the artist is found under either
        for artist in &mut facts.artists {
            let name = self.name(&artist.name);
            if name != artist.name {
                artist.names.push(name.clone());
                artist.name = name;
            }
        }
    }
}

/// Whatever the person typed, or else the album name with and without the artist. Each of them
/// in simplified and in traditional characters if it is Chinese, to be asked for together.
fn shop_terms(album: &EditedAlbum, typed: &str) -> Vec<Vec<String>> {
    if !typed.is_empty() {
        return vec![both_scripts(typed)];
    }
    let title = clean_album_title_for_search(&album.title);
    if title.is_empty() {
        return Vec::new();
    }
    let mut terms = Vec::new();
    if !is_collective_artist(&album.artist) {
        terms.push(both_scripts_of(&title, album.artist.trim()).into_iter().map(|(t, a)| format!("{t} {a}")).collect());
    }
    // Files often list every work in the album name, while the shops only use the first ones
    let first = title.split([',', '，', '/', ';', '(']).next().unwrap_or("").trim().to_string();
    terms.push(both_scripts(&title));
    if first != title && first.chars().count() >= 6 {
        terms.push(both_scripts(&first));
    }
    terms
}

// ---------- iTunes ----------

async fn itunes_get(url: String) -> Result<Value, &'static str> {
    let request = shared_http_client().get(&url).timeout(Duration::from_secs(12));
    let reply = ITUNES_LIMITER.send(request, false).await.map_err(|e| match e {
        HostError::Busy => "busy",
        HostError::Network => "failed",
    })?;
    reply.json().await.map_err(|_| "failed")
}

fn itunes_albums(reply: &Value, country: &str) -> Vec<Value> {
    list(reply, "results")
        .filter(|r| text(r, "wrapperType") == "collection")
        .map(|album| {
            let songs: Vec<&Value> = list(reply, "results")
                .filter(|s| text(s, "wrapperType") == "track" && text(s, "kind") == "song" && s["collectionId"] == album["collectionId"])
                .collect();
            itunes_release(album, &songs, country)
        })
        .collect()
}

async fn search_itunes(album: &EditedAlbum, typed: &str) -> SearchOutcome {
    let chinese = format!("{typed}{}{}", album.title, album.artist).chars().any(is_cjk_char);
    let shops = if chinese { ["tw", "us"] } else { ["us", "tw"] };
    let local = album.as_local();
    let terms = shop_terms(album, typed);
    let mut releases: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut status = "ok";
    // The other shop only helps when this one does not have the album
    'search: for (forms, shop) in terms.iter().map(|t| (t, shops[0])).chain(terms.first().map(|t| (t, shops[1]))) {
        let mut found: Vec<Value> = Vec::new();
        for term in forms {
            let url = format!("https://itunes.apple.com/search?term={}&entity=album&country={shop}&limit=25", urlencoding::encode(term));
            match itunes_get(url).await {
                Ok(reply) => found.extend(list(&reply, "results").cloned()),
                // What the other form found is still worth loading
                Err(e) => status = e,
            }
        }
        if found.is_empty() && status != "ok" {
            break;
        }
        let mut hits: Vec<(f64, String)> = found
            .iter()
            .filter_map(|r| {
                let id = r.get("collectionId")?.to_string();
                let (title, artist) = release_name_similarity(&local, &itunes_release(r, &[], shop));
                let same_count = r.get("trackCount").and_then(Value::as_u64) == Some(album.tracks.len() as u64);
                seen.insert(id.clone()).then_some((title + 0.8 * artist + if same_count { 0.3 } else { 0.0 }, id))
            })
            .collect();
        hits.sort_by(|a, b| b.0.total_cmp(&a.0));
        let ids: Vec<String> = hits.into_iter().take(10).map(|(_, id)| id).collect();
        if ids.is_empty() {
            continue;
        }
        let url = format!("https://itunes.apple.com/lookup?id={}&entity=song&limit=200&country={shop}", ids.join(","));
        match itunes_get(url).await {
            Ok(reply) => releases.extend(itunes_albums(&reply, shop)),
            Err(e) => {
                status = e;
                break 'search;
            }
        }
        if !typed.is_empty() || has_good("itunes", &releases, album) {
            break;
        }
    }
    SearchOutcome { status: if releases.is_empty() { status } else { "ok" }, releases: judge("itunes", &releases, album) }
}

// ---------- MusicBrainz ----------

/// Like `fetch_musicbrainz`, but waits while MusicBrainz asks everybody to slow down.
async fn musicbrainz(path: String, deadline: Instant) -> Fetched {
    loop {
        match fetch_musicbrainz(path.clone(), false).await {
            Fetched::Unavailable => {
                let pause = Duration::from_millis(mb_cooldown_remaining_ms());
                if pause.is_zero() || Instant::now() + pause > deadline {
                    return Fetched::Unavailable;
                }
                tokio::time::sleep(pause).await;
            }
            reply => return reply,
        }
    }
}

async fn tags_of(path: String) -> ReleaseTags {
    if path.is_empty() {
        return ReleaseTags::default();
    }
    let read = tokio::task::spawn_blocking(move || read_release_tags(Path::new(&path)));
    // A sleeping network drive must not hold up the search
    tokio::time::timeout(Duration::from_secs(4), read).await.ok().and_then(Result::ok).unwrap_or_default()
}

/// Fills in the barcode and catalogue number from the tags of the first file.
async fn add_codes(album: &mut EditedAlbum) -> ReleaseTags {
    let tags = tags_of(album.file_path.clone()).await;
    if album.barcode.is_empty() {
        album.barcode = tags.barcode.clone();
    }
    if album.catalog_number.is_empty() {
        album.catalog_number = tags.catalog_number.clone();
    }
    tags
}

fn barcode_in(typed: &str) -> Option<String> {
    let digits: String = typed.chars().filter(char::is_ascii_digit).collect();
    (digits.len() >= 8 && typed.chars().all(|c| c.is_ascii_digit() || c == ' ' || c == '-')).then_some(digits)
}

async fn search_musicbrainz(album: &EditedAlbum, typed: &str, known_release: Option<String>) -> SearchOutcome {
    let deadline = Instant::now() + PATIENCE;
    let mut album = album.clone();
    let tags = add_codes(&mut album).await;
    let local = album.as_local();
    let mut releases: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut busy = false;

    let direct: Vec<String> = if let Some(id) = release_id_from(typed) {
        vec![id]
    } else if typed.is_empty() {
        [Some(tags.release_id), known_release].into_iter().flatten().filter_map(|id| release_id_from(&id)).collect()
    } else {
        Vec::new()
    };
    for id in direct {
        if !seen.insert(id.clone()) {
            continue;
        }
        match musicbrainz(format!("release/{id}?inc={LISTING}&fmt=json"), deadline).await {
            Fetched::Json(release) => releases.push(release),
            Fetched::Missing => {}
            Fetched::Unavailable => busy = true,
        }
    }
    if release_id_from(typed).is_some() {
        let status = if busy { "busy" } else { "ok" };
        return SearchOutcome { status, releases: judge("musicbrainz", &releases, &album) };
    }

    if let Some(toc) = toc_query(&local).filter(|_| typed.is_empty() && !busy) {
        match musicbrainz(format!("discid/-?toc={toc}&media-format=all&cdstubs=no&inc={LISTING}&fmt=json"), deadline).await {
            Fetched::Json(reply) => {
                releases.extend(list(&reply, "releases").filter(|r| seen.insert(any_id(r))).cloned());
            }
            Fetched::Missing => {}
            Fetched::Unavailable => busy = true,
        }
    }

    let mut queries: Vec<String> = Vec::new();
    if typed.is_empty() {
        let barcode: String = album.barcode.chars().filter(char::is_ascii_digit).collect();
        if barcode.len() >= 8 {
            queries.push(format!("barcode:{barcode}"));
        }
        if !album.catalog_number.trim().is_empty() {
            queries.push(format!("catno:\"{}\"", escape_lucene_term(&album.catalog_number)));
        }
        queries.extend(search_queries(&local));
    } else {
        let words = escape_lucene_term(typed);
        if let Some(digits) = barcode_in(typed) {
            queries.push(format!("barcode:{digits}"));
        } else {
            let forms = both_scripts(&words).join(") OR (");
            queries.push(format!("release:(({forms})) OR artist:(({forms})) OR catno:\"{words}\""));
        }
    }
    for query in queries {
        if busy || (typed.is_empty() && has_good("musicbrainz", &releases, &album)) {
            break;
        }
        let path = format!("release/?query={}&limit=25&fmt=json", urlencoding::encode(&query));
        let reply = match musicbrainz(path, deadline).await {
            Fetched::Json(reply) => reply,
            Fetched::Missing => continue,
            Fetched::Unavailable => {
                busy = true;
                break;
            }
        };
        // Search results only say how many tracks there are; the best ones are loaded in full
        let mut hits: Vec<(f64, String)> = list(&reply, "releases")
            .map(|r| {
                let (title, artist) = release_name_similarity(&local, r);
                let counts: Vec<u64> = list(r, "media").filter_map(|m| m.get("track-count").and_then(Value::as_u64)).collect();
                let n = album.tracks.len() as u64;
                let same_count = counts.contains(&n) || counts.iter().sum::<u64>() == n;
                let given = r.get("score").and_then(Value::as_f64).unwrap_or(0.0) / 200.0;
                (title + artist + given + if same_count { 0.6 } else { 0.0 }, any_id(r))
            })
            .filter(|(_, id)| !seen.contains(id))
            .collect();
        hits.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, id) in hits.into_iter().take(5) {
            match musicbrainz(format!("release/{id}?inc={LISTING}&fmt=json"), deadline).await {
                Fetched::Json(release) => releases.push(release),
                Fetched::Missing => {}
                Fetched::Unavailable => {
                    busy = true;
                    break;
                }
            }
            seen.insert(id);
            if typed.is_empty() && has_good("musicbrainz", &releases, &album) {
                break;
            }
        }
    }
    SearchOutcome { status: if busy { "busy" } else { "ok" }, releases: judge("musicbrainz", &releases, &album) }
}

// ---------- TIDAL ----------

fn tidal_problem(e: TidalBgApiError) -> &'static str {
    match e {
        TidalBgApiError::RateLimited(_) => "busy",
        TidalBgApiError::AuthExpired => "off",
        _ => "failed",
    }
}

async fn tidal_tracks(tidal: &TidalState, id: &str, country: &str) -> Result<Vec<Value>, TidalBgApiError> {
    let mut items: Vec<Value> = Vec::new();
    loop {
        let url = format!("https://api.tidal.com/v1/albums/{id}/items?limit=100&offset={}&countryCode={country}", items.len());
        let page = tidal.bg_fetch_json(&url, TIDAL_CACHE_SECS).await?;
        let got: Vec<Value> = list(&page, "items").cloned().collect();
        let total = page.get("totalNumberOfItems").and_then(Value::as_u64).unwrap_or(0) as usize;
        let done = got.is_empty() || items.len() + got.len() >= total;
        items.extend(got);
        if done {
            return Ok(items);
        }
    }
}

async fn search_tidal(tidal: &TidalState, album: &EditedAlbum, typed: &str) -> SearchOutcome {
    let Some((_, country)) = tidal.has_auth_token() else {
        return SearchOutcome { status: "off", releases: Vec::new() };
    };
    let local = album.as_local();
    let mut releases: Vec<Value> = Vec::new();
    let mut seen = HashSet::new();
    let mut status = "ok";
    'search: for forms in shop_terms(album, typed) {
        let mut found: Vec<Value> = Vec::new();
        for term in forms {
            let url = format!(
                "https://api.tidal.com/v2/search?query={}&limit=20&types=ALBUMS&countryCode={country}",
                urlencoding::encode(&term)
            );
            match tidal.bg_fetch_json(&url, TIDAL_CACHE_SECS).await {
                Ok(reply) => found.extend(reply.pointer("/albums/items").and_then(Value::as_array).into_iter().flatten().cloned()),
                Err(e) => status = tidal_problem(e),
            }
        }
        if found.is_empty() && status != "ok" {
            break;
        }
        let mut hits: Vec<(f64, Value)> = found
            .iter()
            .filter(|a| seen.insert(any_id(a)))
            .map(|a| {
                let (title, artist) = release_name_similarity(&local, &tidal_release(a, &[]));
                let same_count = a.get("numberOfTracks").and_then(Value::as_u64) == Some(album.tracks.len() as u64);
                (title + 0.8 * artist + if same_count { 0.3 } else { 0.0 }, a.clone())
            })
            .collect();
        hits.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, stub) in hits.into_iter().take(6) {
            match tidal_tracks(tidal, &any_id(&stub), &country).await {
                Ok(items) => releases.push(tidal_release(&stub, &items)),
                Err(TidalBgApiError::NotFound) => {}
                Err(e) => {
                    status = tidal_problem(e);
                    break 'search;
                }
            }
        }
        if has_good("tidal", &releases, album) {
            break;
        }
    }
    SearchOutcome { status: if releases.is_empty() { status } else { "ok" }, releases: judge("tidal", &releases, album) }
}

// ---------- Discogs ----------

fn is_chinese(album: &EditedAlbum) -> bool {
    let titles = album.tracks.iter().filter(|t| t.title.chars().any(is_cjk_char)).count();
    format!("{}{}", album.title, album.artist).chars().any(is_cjk_char) || titles * 2 > album.tracks.len()
}

fn discogs_searches(album: &EditedAlbum, typed: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let mut add = |key: &str, forms: &[String]| out.push(forms.iter().map(|v| format!("{key}={}", urlencoding::encode(v))).collect());
    if !typed.is_empty() {
        match barcode_in(typed) {
            Some(digits) => add("barcode", &[digits]),
            None => add("q", &both_scripts(typed)),
        }
        return out;
    }
    let digits: String = album.barcode.chars().filter(char::is_ascii_digit).collect();
    if digits.len() >= 8 {
        add("barcode", &[digits]);
    }
    if !album.catalog_number.trim().is_empty() {
        add("catno", &[album.catalog_number.trim().to_string()]);
    }
    for term in shop_terms(album, "") {
        add("q", &term);
    }
    out
}

/// The most promising search results. Pressings of one album share their track list, so only a few
/// of each are worth loading, unless the barcode or catalogue number points at one.
fn best_discogs_hits(reply: &Value, album: &EditedAlbum) -> Vec<String> {
    let local = album.as_local();
    let same = |a: &str, b: &str| !plain_code(a).is_empty() && plain_code(a) == plain_code(b);
    let mut hits: Vec<(f64, bool, u64, String)> = list(reply, "results")
        .filter(|r| matches!(text(r, "type"), "" | "release"))
        .map(|r| {
            let (artist, title) = text(r, "title").split_once(" - ").unwrap_or(("", text(r, "title")));
            let names = |raw: &str| raw.split(" = ").map(crate::commands::metadata::plain_discogs_name).collect::<Vec<_>>();
            let credit: Vec<Value> = names(artist).into_iter().map(|n| json!({ "name": n })).collect();
            let (title, artist) = names(title)
                .into_iter()
                .map(|t| release_name_similarity(&local, &json!({ "title": t, "artist-credit": credit })))
                .fold((0.0f64, 0.0f64), |a, b| (a.0.max(b.0), a.1.max(b.1)));
            let coded = list(r, "barcode").filter_map(Value::as_str).any(|b| same(b, &album.barcode))
                || text(r, "catno").split(',').any(|c| same(c, &album.catalog_number));
            let year = album.year.is_some_and(|y| text(r, "year") == y.to_string());
            let score = title + 0.8 * artist + if coded { 1.0 } else { 0.0 } + if year { 0.2 } else { 0.0 };
            (score, coded, r.get("master_id").and_then(Value::as_u64).unwrap_or(0), any_id(r))
        })
        .collect();
    hits.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut of_master: std::collections::HashMap<u64, usize> = std::collections::HashMap::new();
    hits.retain(|(_, coded, master, _)| {
        let n = of_master.entry(*master).or_default();
        *n += 1;
        *coded || *master == 0 || *n <= 2
    });
    hits.into_iter().take(5).map(|(_, _, _, id)| id).collect()
}

async fn search_discogs(album: &EditedAlbum, typed: &str) -> SearchOutcome {
    if !has_discogs_credentials() {
        return SearchOutcome { status: "off", releases: Vec::new() };
    }
    let deadline = Instant::now() + PATIENCE;
    let mut album = album.clone();
    add_codes(&mut album).await;
    let chinese = is_chinese(&album);
    let mut releases: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut status = "ok";
    let mut direct: Option<String> = None;
    let mut searches = Vec::new();
    match extract_discogs_api_url_from_web_url(typed) {
        Some((is_master, url)) => {
            let id = url.rsplit('/').next().unwrap_or("").to_string();
            direct = if !is_master {
                Some(id)
            } else {
                match discogs_release::load(&format!("masters/{id}")).await {
                    Ok(master) => master.get("main_release").map(Value::to_string),
                    Err(e) => {
                        status = if e == "missing" { "ok" } else { e };
                        None
                    }
                }
            };
        }
        // The address of another service says nothing here
        None if typed.contains("://") => {}
        None => searches = discogs_searches(&album, typed),
    }
    let mut waiting: Vec<String> = direct.into_iter().collect();
    let mut searches = searches.into_iter();
    'search: loop {
        for id in std::mem::take(&mut waiting) {
            if !seen.insert(id.clone()) {
                continue;
            }
            if Instant::now() > deadline {
                break 'search;
            }
            match discogs_release::load(&format!("releases/{id}")).await {
                Ok(raw) => releases.push(discogs_release::as_release(&raw, chinese, &album.barcode, &album.catalog_number)),
                Err("missing") => {}
                Err(e) => {
                    status = e;
                    break 'search;
                }
            }
        }
        if typed.is_empty() && has_good("discogs", &releases, &album) {
            break;
        }
        let Some(search) = searches.next() else { break };
        let mut found: Vec<Value> = Vec::new();
        for form in search {
            match discogs_release::load(&format!("database/search?{form}&type=release&per_page=25")).await {
                Ok(reply) => {
                    let new: Vec<Value> = list(&reply, "results").filter(|r| !found.iter().any(|f| f["id"] == r["id"])).cloned().collect();
                    found.extend(new);
                }
                Err("missing") => {}
                Err(e) => status = e,
            }
        }
        if found.is_empty() && status != "ok" {
            break;
        }
        waiting = best_discogs_hits(&json!({ "results": found }), &album);
    }
    SearchOutcome { status: if releases.is_empty() { status } else { "ok" }, releases: judge("discogs", &releases, &album) }
}

/// Read once for the sources that are searched at the same time and for what follows shortly after.
fn known_names(library: &LibraryState) -> Spellings {
    static KEPT: Mutex<Option<(Instant, Spellings)>> = Mutex::new(None);
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, names)) = kept.as_ref().filter(|(at, _)| at.elapsed() < Duration::from_secs(300)) {
        return names.clone();
    }
    let names = library.db.name_spellings().unwrap_or_default();
    *kept = Some((Instant::now(), names.clone()));
    names
}

#[tauri::command]
pub async fn album_edit_search(
    lib_state: State<'_, LibraryState>,
    tidal: State<'_, TidalState>,
    source: String,
    mut album: EditedAlbum,
    query: String,
) -> Result<SearchOutcome, String> {
    album.known_names = known_names(&lib_state);
    let typed = query.trim();
    if typed.is_empty() && clean_album_title_for_search(&album.title).is_empty() && source != "musicbrainz" {
        return Ok(SearchOutcome { status: "ok", releases: Vec::new() });
    }
    Ok(match source.as_str() {
        "itunes" => search_itunes(&album, typed).await,
        "tidal" => search_tidal(&tidal, &album, typed).await,
        "discogs" => search_discogs(&album, typed).await,
        _ => {
            let known = lib_state.db.album_match(&album.album_key).ok().flatten().filter(|m| m.status == "matched").map(|m| m.release_id);
            search_musicbrainz(&album, typed, known).await
        }
    })
}

// ---------- Everything about one release ----------

/// Full MusicBrainz documents of the releases looked at last, to link one after saving.
static LOADED: Mutex<Vec<Value>> = Mutex::new(Vec::new());

fn remember(release: &Value) {
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    loaded.retain(|r| r["id"] != release["id"]);
    loaded.push(release.clone());
    if loaded.len() > 4 {
        loaded.remove(0);
    }
}

async fn full_musicbrainz_release(id: &str) -> Result<Value, String> {
    let loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|r| r["id"] == id).cloned();
    if let Some(release) = loaded {
        return Ok(release);
    }
    match musicbrainz(format!("release/{id}?inc={EVERYTHING}+genres&fmt=json"), Instant::now() + PATIENCE).await {
        Fetched::Json(release) => {
            remember(&release);
            Ok(release)
        }
        Fetched::Missing => Err("NOT_FOUND".into()),
        Fetched::Unavailable => Err("BUSY".into()),
    }
}

/// The release as an album of its own, so that its people can be read off track by track.
fn as_album_of_its_own(release: &Value) -> (LocalAlbum, Alignment) {
    let mut album = LocalAlbum::default();
    let mut alignment = Alignment::default();
    for (m, medium) in list(release, "media").enumerate() {
        for (t, track) in list(medium, "tracks").enumerate() {
            alignment.pairs.push((album.tracks.len(), m, t));
            album.tracks.push(LocalTrack { id: album.tracks.len().to_string(), title: text(track, "title").into(), ..Default::default() });
        }
    }
    (album, alignment)
}

fn musicbrainz_credits(release: &Value) -> Vec<RemoteCredit> {
    let (album, alignment) = as_album_of_its_own(release);
    release_facts(&album, release, &alignment)
        .credits
        .into_iter()
        .filter(|c| !(c.role == "artist" && c.role_raw == "artist"))
        .map(|c| RemoteCredit { track: c.track_id.parse().ok(), name: c.person_name, role: c.role, role_raw: c.role_raw })
        .collect()
}

fn details_of(source: &'static str, release: &Value, album: &EditedAlbum, mut credits: Vec<RemoteCredit>) -> ReleaseDetails {
    let alignment = align_release(&album.as_local(), release);
    let composers = sleeve_only_composers(release);
    let mut tracks = Vec::new();
    let mut first_of_medium = Vec::new();
    let write = Rewriter::of(release, album);
    for credit in &mut credits {
        credit.name = write.name(&credit.name);
        credit.role_raw = write.script.text(&credit.role_raw);
    }
    for (m, medium) in list(release, "media").enumerate() {
        first_of_medium.push(tracks.len());
        for (t, track) in list(medium, "tracks").enumerate() {
            let length = track.get("length").and_then(Value::as_f64).or_else(|| track.pointer("/recording/length").and_then(Value::as_f64));
            tracks.push(RemoteTrack {
                title: write.title(text(track, "title")),
                artist: write.name(&track_performer(track, &composers)),
                number: track.get("position").and_then(Value::as_u64).unwrap_or(t as u64 + 1) as u32,
                disc: medium.get("position").and_then(Value::as_u64).unwrap_or(m as u64 + 1) as u32,
                seconds: length.unwrap_or(0.0) / 1000.0,
            });
        }
    }
    let pairs = alignment
        .iter()
        .flat_map(|a| &a.pairs)
        .filter_map(|&(l, m, t)| Some(TrackPair { track_id: album.tracks.get(l)?.id.clone(), index: first_of_medium.get(m)? + t }))
        .collect();
    ReleaseDetails { release: describe(source, release, alignment.as_ref(), album), tracks, pairs, credits }
}

/// The largest front cover the Cover Art Archive really has.
pub(crate) async fn front_cover_url(release: &Value) -> String {
    let _online = crate::commands::net_activity::begin();
    let mut bases = vec![format!("release/{}", any_id(release))];
    bases.extend(release.pointer("/release-group/id").and_then(Value::as_str).map(|g| format!("release-group/{g}")));
    for base in bases {
        for size in ["front-1200", "front-500"] {
            let url = format!("https://coverartarchive.org/{base}/{size}");
            let reply = shared_http_client().head(&url).timeout(Duration::from_secs(8)).send().await;
            match reply {
                Ok(r) if r.status().is_success() => return url,
                Ok(_) => {}
                Err(_) => return String::new(),
            }
        }
    }
    String::new()
}

#[tauri::command]
pub async fn album_edit_release(
    lib_state: State<'_, LibraryState>,
    tidal: State<'_, TidalState>,
    source: String,
    id: String,
    country: String,
    mut album: EditedAlbum,
) -> Result<ReleaseDetails, String> {
    album.known_names = known_names(&lib_state);
    if source != "musicbrainz" && (id.is_empty() || !id.chars().all(|c| c.is_ascii_digit())) {
        return Err("NOT_FOUND".into());
    }
    match source.as_str() {
        "itunes" => {
            let shop = if country == "tw" { "tw" } else { "us" };
            let reply = itunes_get(format!("https://itunes.apple.com/lookup?id={id}&entity=song&limit=200&country={shop}"))
                .await
                .map_err(str::to_uppercase)?;
            let release = itunes_albums(&reply, shop).pop().ok_or("NOT_FOUND")?;
            Ok(details_of("itunes", &release, &album, Vec::new()))
        }
        "tidal" => {
            let failed = |e| tidal_problem(e).to_uppercase();
            let (_, cc) = tidal.has_auth_token().ok_or("OFF")?;
            let info = tidal
                .bg_fetch_json(&format!("https://api.tidal.com/v1/albums/{id}?countryCode={cc}"), TIDAL_CACHE_SECS)
                .await
                .map_err(failed)?;
            let items = tidal_tracks(&tidal, &id, &cc).await.map_err(failed)?;
            let release = tidal_release(&info, &items);
            let ids: Vec<String> = list(&release, "media").flat_map(|m| list(m, "tracks")).map(any_id).collect();
            let credits = fetch_tidal_album_credits_internal(&tidal, &id, "tidal", "", false, TIDAL_CACHE_SECS)
                .await
                .unwrap_or_default()
                .into_iter()
                .filter(|c| c.role != "artist")
                .filter_map(|c| {
                    let track = match c.track_id.strip_prefix("tidal_") {
                        None => None,
                        Some(t) => Some(ids.iter().position(|id| id == t)?),
                    };
                    Some(RemoteCredit { track, name: c.person_name, role: c.role, role_raw: c.role_raw })
                })
                .collect();
            Ok(details_of("tidal", &release, &album, credits))
        }
        "discogs" => {
            let failed = |e: &str| if e == "missing" { "NOT_FOUND".to_string() } else { e.to_uppercase() };
            let raw = discogs_release::load(&format!("releases/{id}")).await.map_err(failed)?;
            let release = discogs_release::as_release(&raw, is_chinese(&album), &album.barcode, &album.catalog_number);
            let credits = discogs_release::people(&raw)
                .into_iter()
                .map(|p| RemoteCredit { track: p.track, name: p.name, role: p.role.to_string(), role_raw: p.role_raw })
                .collect();
            let mut details = details_of("discogs", &release, &album, credits);
            // The year of a later pressing must not replace that of the first one
            if let Some(master) = raw.get("master_id").and_then(Value::as_u64).filter(|m| *m > 0) {
                if let Ok(master) = discogs_release::load(&format!("masters/{master}")).await {
                    details.release.original_year =
                        master.get("year").and_then(Value::as_u64).filter(|y| *y > 0).map(|y| y.to_string()).unwrap_or_default();
                }
            }
            Ok(details)
        }
        _ => {
            let id = release_id_from(&id).ok_or("NOT_FOUND")?;
            let release = full_musicbrainz_release(&id).await?;
            let mut details = details_of("musicbrainz", &release, &album, musicbrainz_credits(&release));
            details.release.cover_url = front_cover_url(&release).await;
            Ok(details)
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChosenPair {
    track_id: String,
    index: usize,
}

/// Records which MusicBrainz release the saved album is, with the pairing the person saw, so that
/// its people and works are linked with the rest of the library.
#[tauri::command]
pub async fn album_edit_link<R: Runtime>(
    app: AppHandle<R>,
    lib_state: State<'_, LibraryState>,
    id: String,
    mut album: EditedAlbum,
    pairs: Vec<ChosenPair>,
) -> Result<(), String> {
    album.known_names = known_names(&lib_state);
    let id = release_id_from(&id).ok_or("NOT_FOUND")?;
    let release = full_musicbrainz_release(&id).await?;
    let local = album.as_local();
    let (_, whole) = as_album_of_its_own(&release);
    let alignment = Alignment {
        pairs: pairs
            .iter()
            .filter_map(|p| {
                let at = local.tracks.iter().position(|t| t.id == p.track_id)?;
                whole.pairs.get(p.index).map(|&(_, m, t)| (at, m, t))
            })
            .collect(),
        ..Default::default()
    };
    let mut facts = release_facts(&local, &release, &alignment);
    Rewriter::of(&release, &album).facts(&mut facts);
    let earlier = lib_state.db.album_match(&album.album_key).ok().flatten().map(|m| m.candidates).unwrap_or_default();
    lib_state.db.save_album_match(&album.album_key, &facts, &earlier, true, now_unix_secs()).map_err(|e| e.to_string())?;
    let _ = app.emit("library:creditsUpdated", json!({ "albumKey": album.album_key }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sibelius() -> EditedAlbum {
        let titles = [
            ("01 Symphony No. 3 in C, Op.52: I. Allegro moderato", 686.36),
            ("02 Symphony No. 3 in C, Op.52: II. Andantino con moto", 665.146),
            ("03 Symphony No. 3 in C, Op.52: III. Moderato", 506.36),
            ("04 Symphony No. 7 in C, Op.105", 1346.853),
            ("05 The Oceanides", 718.848),
        ];
        EditedAlbum {
            title: "Sibelius: Symphonies Nos. 3 & 7".into(),
            artist: "Sir Colin Davis, London Symphony Orchestra".into(),
            year: Some(2004),
            tracks: titles
                .iter()
                .enumerate()
                .map(|(i, (t, s))| EditedTrack {
                    id: format!("t{i}"),
                    title: t.to_string(),
                    number: i as u32 + 1,
                    disc: 1,
                    seconds: *s,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn test_label_from_copyright() {
        for (raw, label) in [
            ("℗ 2004 London Symphony Orchestra Ltd", "London Symphony Orchestra Ltd"),
            ("This Compilation ℗ 2003 Deutsche Grammophon GmbH, Berlin", "Deutsche Grammophon GmbH, Berlin"),
            ("A Decca Classics Release; ℗ 2022 Universal Music Operations Limited", "Universal Music Operations Limited"),
            ("℗ 2005 by EMI Records Ltd.", "EMI Records Ltd"),
            ("(P) 1999 Capitol Records, a division of Universal", "Capitol Records"),
            ("", ""),
        ] {
            assert_eq!(label_from_copyright(raw), label);
        }
    }

    #[test]
    fn test_shop_album_is_compared_track_by_track() {
        let reply = json!({ "results": [
            { "wrapperType": "collection", "collectionId": 7, "collectionName": "Sibelius: Symphonies Nos. 3 & 7", "artistName": "London Symphony Orchestra & Sir Colin Davis",
              "releaseDate": "2004-03-12T08:00:00Z", "trackCount": 4, "artworkUrl100": "https://x/100x100bb.jpg", "copyright": "℗ 2004 LSO" },
            { "wrapperType": "track", "kind": "song", "collectionId": 7, "trackNumber": 2, "trackName": "Symphony No. 3 in C Major, Op. 52: II. Andantino con moto, quasi allegretto", "trackTimeMillis": 665147 },
            { "wrapperType": "track", "kind": "song", "collectionId": 7, "trackNumber": 1, "trackName": "Symphony No. 3 in C Major, Op. 52: I. Allegro moderato", "trackTimeMillis": 686360 },
            { "wrapperType": "track", "kind": "song", "collectionId": 7, "trackNumber": 3, "trackName": "Symphony No. 3 in C Major, Op. 52: III. Moderato - Allegro ma non tanto", "trackTimeMillis": 506360 },
            { "wrapperType": "track", "kind": "song", "collectionId": 7, "trackNumber": 4, "trackName": "Symphony No. 7 in C Major, Op. 105", "trackTimeMillis": 1346853 },
            { "wrapperType": "collection", "collectionId": 8, "collectionName": "Sibelius: Symphonies Nos. 3 & 7", "artistName": "Somebody Else", "releaseDate": "2004", "trackCount": 1 },
            { "wrapperType": "track", "kind": "song", "collectionId": 8, "trackNumber": 1, "trackName": "Finlandia", "trackTimeMillis": 500000 }
        ] });
        let album = sibelius();
        let releases = itunes_albums(&reply, "us");
        let found = judge("itunes", &releases, &album);
        assert_eq!((found[0].id.as_str(), found[0].level, found[0].matched, found[0].track_count), ("7", "good", 4, 4));
        assert_eq!(found[1].level, "weak");
        assert_eq!((found[0].label.as_str(), found[0].year.as_str(), found[0].thumb_url.as_str()), ("LSO", "2004", "https://x/200x200bb.jpg"));
        let details = details_of("itunes", &releases[0], &album, Vec::new());
        assert_eq!(details.tracks[1].title, "Symphony No. 3 in C Major, Op. 52: II. Andantino con moto, quasi allegretto");
        let pairs: Vec<(&str, usize)> = details.pairs.iter().map(|p| (p.track_id.as_str(), p.index)).collect();
        assert_eq!(pairs, [("t0", 0), ("t1", 1), ("t2", 2), ("t3", 3)], "the track that is not on it stays unpaired");
    }

    fn classical(recording_artist: Value) -> Value {
        json!({ "id": "r", "title": "Symphony", "release-group": { "id": "g", "genres": [{ "name": "classical", "count": 3 }] },
            "artist-credit": [
                { "name": "Sibelius", "joinphrase": "; ", "artist": { "id": "sib", "name": "Jean Sibelius" } },
                { "name": "LSO", "joinphrase": ", ", "artist": { "id": "lso", "name": "London Symphony Orchestra" } },
                { "name": "Colin Davis", "artist": { "id": "cd", "name": "Colin Davis" } }],
            "media": [{ "position": 1, "tracks": [{ "position": 1, "title": "I", "length": 1000,
                "artist-credit": [{ "name": "Jean Sibelius", "artist": { "id": "sib", "name": "Jean Sibelius" } }],
                "recording": { "id": "rec", "artist-credit": recording_artist, "relations": [
                    { "type": "conductor", "artist": { "id": "cd", "name": "Colin Davis" } },
                    { "type": "performance", "work": { "id": "w", "title": "W", "relations": [
                        { "type": "composer", "artist": { "id": "sib", "name": "Jean Sibelius" } }] } }] } }] }] })
    }

    #[test]
    fn test_classical_performers_and_people() {
        let release = classical(json!([{ "name": "LSO", "joinphrase": ", ", "artist": { "id": "lso" } }, { "name": "Colin Davis", "artist": { "id": "cd" } }]));
        let details = details_of("musicbrainz", &release, &sibelius(), musicbrainz_credits(&release));
        assert_eq!(details.release.artist, "LSO, Colin Davis");
        assert_eq!(details.tracks[0].artist, "LSO, Colin Davis");
        assert_eq!(details.release.genre, "Classical");
        let mut people: Vec<_> = details.credits.iter().map(|c| (c.track, c.name.as_str(), c.role.as_str())).collect();
        people.sort();
        assert_eq!(people, [(Some(0), "Colin Davis", "musician"), (Some(0), "Jean Sibelius", "composer")]);

        // Somebody who sings their own songs stays the artist
        let own = classical(json!([{ "name": "Jean Sibelius", "artist": { "id": "sib" } }]));
        assert_eq!(details_of("musicbrainz", &own, &sibelius(), Vec::new()).tracks[0].artist, "Jean Sibelius");
    }

    #[test]
    fn test_simplified_chinese_is_rewritten() {
        let person = |name: &str| json!([{ "name": name, "artist": { "id": name, "name": name } }]);
        let release = |title: &str, artist: &str, titles: &[&str]| {
            let tracks: Vec<Value> = titles.iter().enumerate().map(|(i, t)| json!({ "position": i + 1, "title": t, "length": 200000, "artist-credit": person(artist) })).collect();
            json!({ "id": "r", "title": title, "artist-credit": person(artist), "label-info": [{ "label": { "name": "滚石唱片" } }], "media": [{ "position": 1, "tracks": tracks }] })
        };
        let local = |title: &str, artist: &str, titles: &[&str]| EditedAlbum {
            title: title.into(),
            artist: artist.into(),
            tracks: titles.iter().enumerate().map(|(i, t)| EditedTrack { id: i.to_string(), title: t.to_string(), number: i as u32 + 1, disc: 1, seconds: 200.0, ..Default::default() }).collect(),
            known_names: Spellings::new(["吳國樑"]),
            ..Default::default()
        };
        let credit = |name: &str| vec![RemoteCredit { name: name.into(), role: "producer".into(), role_raw: "制作人".into(), ..Default::default() }];

        // A traditional album on file is found, and its own spelling is kept
        let album = local("爱与诚", "鍾鎮濤", &["頭髮亂了", "皇后", "祇有你", "Track 4"]);
        let remote = release("爱与诚", "钟镇涛", &["头发乱了", "皇后", "只有你", "只要为你活一天"]);
        let d = details_of("tidal", &remote, &album, credit("吴国梁"));
        assert_eq!(d.release.level, "good");
        assert_eq!((d.release.title.as_str(), d.release.artist.as_str(), d.release.label.as_str()), ("愛與誠", "鍾鎮濤", "滾石唱片"));
        assert_eq!(d.tracks.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), ["頭髮亂了", "皇后", "祇有你", "只要為你活一天"]);
        assert!(d.tracks.iter().all(|t| t.artist == "鍾鎮濤"));
        assert_eq!((d.credits[0].name.as_str(), d.credits[0].role_raw.as_str()), ("吳國樑", "製作人"));

        let (whole, all) = as_album_of_its_own(&remote);
        let mut facts = release_facts(&whole, &remote, &all);
        Rewriter::of(&remote, &album).facts(&mut facts);
        assert_eq!((facts.title.as_str(), facts.artist.as_str(), facts.label.as_str()), ("愛與誠", "鍾鎮濤", "滾石唱片"));
        assert!(facts.credits.iter().all(|c| c.person_name == "鍾鎮濤"));
        assert!(facts.artists.iter().all(|a| a.name == "鍾鎮濤" && a.names.iter().any(|n| n == "钟镇涛")));

        // Japanese and traditional releases come through as they are
        for (title, artist, titles) in [
            ("国境の南", "中島みゆき", ["時代", "悪女", "会いたい", "声"]),
            ("皇后大道東", "羅大佑", ["皇后大道東", "千里之外", "余生", "松山"]),
        ] {
            let d = details_of("tidal", &release(title, artist, &titles), &album, Vec::new());
            assert_eq!((d.release.title.as_str(), d.release.artist.as_str()), (title, artist));
            assert_eq!(d.tracks.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), titles);
        }
    }

    #[test]
    fn test_chinese_albums_are_searched_in_both_scripts() {
        let album = EditedAlbum { title: "雙生火焰".into(), artist: "鍾鎮濤".into(), ..Default::default() };
        let both = [vec!["雙生火焰 鍾鎮濤", "双生火焰 钟镇涛"], vec!["雙生火焰", "双生火焰"]];
        assert_eq!(shop_terms(&album, ""), both);
        assert_eq!(shop_terms(&album, "双生火焰"), [["双生火焰", "雙生火焰"]]);
        assert_eq!(shop_terms(&album, "天空"), [["天空"]]);
        assert_eq!(discogs_searches(&album, "")[1].len(), 2);
        assert_eq!(
            search_queries(&album.as_local())[0],
            "((release:\"雙生火焰\" AND artist:(鍾鎮濤)) OR (release:\"双生火焰\" AND artist:(钟镇涛)))"
        );

        let listed = |id: &str, title: &str| FoundRelease { id: id.into(), title: title.into(), level: "weak", ..Default::default() };
        let ids = |found: Vec<FoundRelease>| rank(found).into_iter().map(|f| f.id).collect::<Vec<_>>();
        assert_eq!(ids(vec![listed("1", "雙生火焰"), listed("2", "雙生火焰"), listed("1", "雙生火焰")]), ["1"]);
        assert_eq!(ids(vec![listed("1", "Abbey Road"), listed("2", "Abbey Road")]), ["1", "2"]);
    }

    #[test]
    fn test_known_barcode_picks_the_edition() {
        let edition = |id: &str, barcode: &str| json!({ "id": id, "title": "Sibelius: Symphonies Nos. 3 & 7", "barcode": barcode, "media": [] });
        let mut album = sibelius();
        album.barcode = "0822231105121".into();
        let found = judge("musicbrainz", &[edition("a", "1"), edition("b", "822231105121")], &album);
        assert_eq!(found[0].id, "b");
    }

    #[test]
    fn test_discogs_supplements_the_others() {
        let mut album = sibelius();
        album.barcode = "0822231105121".into();
        album.catalog_number = "LSO0051".into();
        let release = |lengths: bool| {
            let tracks: Vec<Value> = album
                .tracks
                .iter()
                .map(|t| json!({ "position": t.number.to_string(), "type_": "track", "title": &t.title[3..],
                    "duration": if lengths { format!("{}:{:02}", t.seconds as u64 / 60, t.seconds as u64 % 60) } else { String::new() } }))
                .collect();
            json!({ "id": 9, "title": album.title, "artists": [{ "name": "London Symphony Orchestra", "anv": "", "join": "" }],
                "identifiers": [{ "type": "Barcode", "value": "8 22231 10512 1" }], "labels": [{ "name": "LSO Live", "catno": "LSO0051" }], "tracklist": tracks })
        };
        let judged = |lengths: bool| judge("discogs", &[discogs_release::as_release(&release(lengths), false, &album.barcode, &album.catalog_number)], &album).remove(0);
        let (with, without) = (judged(true), judged(false));
        assert_eq!((with.level, with.matched, with.catalog_number.as_str()), ("good", 5, "LSO0051"));
        assert_eq!((without.level, without.thumb_url.as_str(), without.cover_url.as_str()), ("good", "", ""));
        // The same album elsewhere, with lengths but neither barcode nor catalogue number
        let mut plain = discogs_release::as_release(&release(true), false, "", "");
        plain["barcode"] = json!("");
        plain["label-info"] = json!([]);
        let other = judge("musicbrainz", &[plain], &album).remove(0);
        assert!(other.score > without.score, "{} {}", other.score, without.score);
        assert!(with.score > other.score, "a barcode that fits decides between equal track lists");
    }

    #[test]
    fn test_discogs_searches_and_hits() {
        let mut album = sibelius();
        album.barcode = "8 22231 10512 1".into();
        album.catalog_number = "LSO 0051".into();
        let searches = discogs_searches(&album, "").concat();
        assert_eq!(searches[..2], ["barcode=822231105121", "catno=LSO%200051"]);
        assert!(searches[2].starts_with("q=Sibelius"));
        assert_eq!(discogs_searches(&album, "4710149123456").concat(), ["barcode=4710149123456"]);
        assert_eq!(discogs_searches(&album, "Kind of Blue").concat(), ["q=Kind%20of%20Blue"]);
        let hit = |id: u64, title: &str, catno: &str, master: u64| json!({ "id": id, "type": "release", "title": title, "catno": catno, "master_id": master });
        let same = "London Symphony Orchestra - Sibelius: Symphonies Nos. 3 & 7";
        let reply = json!({ "results": [hit(1, "Somebody - Else", "", 5), hit(2, same, "", 6), hit(3, same, "", 6), hit(4, same, "", 6), hit(5, same, "LSO0051", 6)] });
        assert_eq!(best_discogs_hits(&reply, &album), ["5", "2", "1"], "two of each album, the known pressing first");
    }

    #[tokio::test]
    async fn test_discogs_needs_a_token() {
        let found = search_discogs(&sibelius(), "").await;
        assert_eq!((found.status, found.releases.len()), ("off", 0));
    }

    /// Asks the real services: `cargo test -p <app> album_edit -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn test_live_search() {
        let album = sibelius();
        let (shop, mb) = tokio::join!(search_itunes(&album, ""), search_musicbrainz(&album, "", None));
        for outcome in [&shop, &mb] {
            println!("== {}", outcome.status);
            for f in &outcome.releases {
                println!("{:5} {:.2} {}/{} of {:2} | {} | {} | {} {} {} {} | {}", f.level, f.score, f.matched, f.local_count, f.track_count, f.title, f.artist, f.year, f.label, f.catalog_number, f.barcode, f.id);
            }
        }
        assert_eq!(shop.releases[0].level, "good");
        let best = &mb.releases[0];
        assert_eq!((best.level, best.matched), ("good", 5));
        let release = full_musicbrainz_release(&best.id).await.unwrap();
        let mut details = details_of("musicbrainz", &release, &album, musicbrainz_credits(&release));
        details.release.cover_url = front_cover_url(&release).await;
        println!("{}", serde_json::to_string_pretty(&details).unwrap());
    }

    #[tokio::test]
    #[ignore = "asks iTunes and MusicBrainz"]
    async fn test_live_chinese_search() {
        let tracks = ["愛在西元前", "爸我回來了", "簡單愛", "忍者", "開不了口", "上海一九四三", "對不起", "威廉古堡", "雙截棍", "安靜"];
        for (title, artist) in [("范特西", "周杰倫"), ("范特西", "周杰伦")] {
            let album = EditedAlbum {
                title: title.into(),
                artist: artist.into(),
                tracks: tracks.iter().enumerate().map(|(i, t)| EditedTrack { id: i.to_string(), title: t.to_string(), number: i as u32 + 1, disc: 1, ..Default::default() }).collect(),
                ..Default::default()
            };
            let start = Instant::now();
            let (shop, mb) = tokio::join!(async { (search_itunes(&album, "").await, start.elapsed()) }, async { (search_musicbrainz(&album, "", None).await, start.elapsed()) });
            for (outcome, took) in [&shop, &mb] {
                println!("== {artist} {} {took:?}", outcome.status);
                for f in &outcome.releases {
                    println!("{:5} {:.2} {}/{} of {:2} | {} | {} | {} {} {} {} {} | {}", f.level, f.score, f.matched, f.local_count, f.track_count, f.title, f.artist, f.year, f.label, f.catalog_number, f.barcode, f.country, f.id);
                }
            }
            if let Some(best) = mb.0.releases.first() {
                let release = full_musicbrainz_release(&best.id).await.unwrap();
                let d = details_of("musicbrainz", &release, &album, musicbrainz_credits(&release));
                println!("{:?}\n{:?}", d.tracks.iter().map(|t| &t.title).collect::<Vec<_>>(), d.credits.iter().map(|c| &c.name).collect::<HashSet<_>>());
            }
        }
    }
}
