//! Finds out which MusicBrainz release each local album is, slowly and in the background.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tauri::{AppHandle, Emitter, State};

use roo_library::han_traditional::both_scripts_of;
use roo_library::{
    align_release, artist_fact, build_search_queries_for_album, canonical_album_key, clean_album_title_for_search,
    describe_candidate, escape_lucene_term, is_collective_artist, now_unix_secs, release_facts, release_name_similarity, toc_query,
    Alignment, AlbumMatch, LibraryCatalog, LibraryDatabase, LocalAlbum, LocalTrack, ReleaseCandidate, ReleaseFacts,
    TrackPatch, Verdict,
};

use crate::commands::http::shared_http_client;
use crate::commands::library::LibraryState;
use crate::commands::metadata::{mb_send, MbReply};
use crate::commands::net_activity::{about, Topic};

const API: &str = "https://musicbrainz.org/ws/2/";
const TRACKLIST: &str = "recordings+artist-credits+labels";
pub(crate) const EVERYTHING: &str =
    "recordings+artist-credits+labels+release-groups+aliases+artist-rels+recording-level-rels+work-rels+work-level-rels";
/// MusicBrainz keeps growing, so albums it did not know are looked up again after a while.
const LOOK_AGAIN_SECS: u64 = 120 * 86_400;
const MAX_DETAILS: usize = 3;
const NAMES_PER_REQUEST: usize = 25;

pub(crate) enum Fetched {
    Json(Value),
    Missing,
    /// Busy or offline: nothing was learned, ask again later.
    Unavailable,
}

enum Outcome {
    Matched(Box<ReleaseFacts>, Vec<ReleaseCandidate>),
    Unmatched(Vec<ReleaseCandidate>),
    Unavailable,
}

pub(crate) async fn fetch_musicbrainz(path: String, background: bool) -> Fetched {
    let request = shared_http_client()
        .get(format!("{API}{path}"))
        .timeout(Duration::from_secs(20))
        .header("User-Agent", concat!("rooPlayer/", env!("CARGO_PKG_VERSION"), " (https://github.com/tzungli/roop2)"))
        .header("Accept", "application/json");
    match mb_send(request, background).await {
        MbReply::Response(r) if r.status().is_success() => match r.json().await {
            Ok(json) => Fetched::Json(json),
            Err(_) => Fetched::Unavailable,
        },
        MbReply::Response(r) if r.status().is_client_error() => Fetched::Missing,
        _ => Fetched::Unavailable,
    }
}

pub(crate) fn search_queries(album: &LocalAlbum) -> Vec<String> {
    let artist = if is_collective_artist(&album.artist) { "" } else { album.artist.as_str() };
    let (title, primary_artist, _) = build_search_queries_for_album(&album.title, artist);
    let title = if title.is_empty() { clean_album_title_for_search(&album.title) } else { title };
    // Both scripts in one request: a Chinese release may be listed in either
    let both = both_scripts_of(&escape_lucene_term(&title), &escape_lucene_term(&primary_artist));
    let any = |parts: Vec<String>| if parts.len() == 1 { parts.concat() } else { format!("({})", parts.join(" OR ")) };
    if title.is_empty() {
        return Vec::new();
    }
    let n = album.tracks.len();
    let mut out = Vec::new();
    if !primary_artist.is_empty() {
        out.push(any(both.iter().map(|(t, a)| format!("release:\"{t}\" AND artist:({a})")).map(|q| if both.len() > 1 { format!("({q})") } else { q }).collect()));
    }
    out.push(format!("{} AND tracks:[{} TO {}]", any(both.iter().map(|(t, _)| format!("release:({t})")).collect()), n.saturating_sub(2).max(1), n + 30));
    out
}

/// Asks MusicBrainz about one album, with as few requests as possible: the track lengths alone
/// usually settle it in one, and only then the full document of the chosen release is loaded.
async fn identify_album<F, Fut>(album: &LocalAlbum, fetch: F) -> Outcome
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Fetched>,
{
    let mut seen: HashSet<String> = HashSet::new();
    let mut found: Vec<(Alignment, Verdict, ReleaseCandidate)> = Vec::new();
    let mut consider = |release: &Value, found: &mut Vec<(Alignment, Verdict, ReleaseCandidate)>| {
        let id = release.get("id").and_then(Value::as_str).unwrap_or("");
        if id.is_empty() || !seen.insert(id.to_string()) {
            return;
        }
        if let Some(a) = align_release(album, release) {
            let candidate = describe_candidate(release, &a);
            found.push((a.clone(), a.verdict(), candidate));
        }
    };
    let settled = |found: &[(Alignment, Verdict, ReleaseCandidate)]| {
        found.iter().any(|(a, v, _)| *v == Verdict::Sure && a.title_share >= 0.5)
    };

    if let Some(toc) = toc_query(album) {
        match fetch(format!("discid/-?toc={toc}&media-format=all&cdstubs=no&inc={TRACKLIST}&fmt=json")).await {
            Fetched::Json(json) => {
                for release in json.get("releases").and_then(Value::as_array).into_iter().flatten() {
                    consider(release, &mut found);
                }
            }
            Fetched::Missing => {}
            Fetched::Unavailable => return Outcome::Unavailable,
        }
    }
    for query in search_queries(album) {
        if settled(&found) {
            break;
        }
        let results = match fetch(format!("release/?query={}&limit=15&fmt=json", urlencoding::encode(&query))).await {
            Fetched::Json(json) => json,
            Fetched::Missing => continue,
            Fetched::Unavailable => return Outcome::Unavailable,
        };
        // Search results have no track titles, only the number of tracks
        let mut ranked: Vec<(f64, String)> = results
            .get("releases")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|r| {
                let id = r.get("id")?.as_str()?.to_string();
                let (title, artist) = release_name_similarity(album, r);
                let same_count = r
                    .get("media")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .any(|m| m.get("track-count").and_then(Value::as_u64) == Some(album.tracks.len() as u64));
                let rank = title + artist + if same_count { 0.6 } else { 0.0 };
                (rank >= 0.7).then_some((rank, id))
            })
            .collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, id) in ranked.into_iter().take(MAX_DETAILS) {
            match fetch(format!("release/{id}?inc={TRACKLIST}+aliases&fmt=json")).await {
                Fetched::Json(json) => consider(&json, &mut found),
                Fetched::Missing => {}
                Fetched::Unavailable => return Outcome::Unavailable,
            }
            if settled(&found) {
                break;
            }
        }
    }

    found.retain(|(_, v, _)| *v != Verdict::No);
    found.sort_by(|a, b| {
        (b.1 == Verdict::Sure).cmp(&(a.1 == Verdict::Sure)).then_with(|| b.0.score().total_cmp(&a.0.score()))
    });
    let candidates: Vec<ReleaseCandidate> = found.iter().take(6).map(|(_, _, c)| c.clone()).collect();
    match found.first() {
        Some((_, Verdict::Sure, best)) => match load_release(album, &best.release_id, &fetch).await {
            Loaded::Facts(facts) => Outcome::Matched(facts, candidates),
            Loaded::DoesNotFit => Outcome::Unmatched(candidates),
            Loaded::Unavailable => Outcome::Unavailable,
        },
        _ => Outcome::Unmatched(candidates),
    }
}

enum Loaded {
    Facts(Box<ReleaseFacts>),
    DoesNotFit,
    Unavailable,
}

async fn load_release<F, Fut>(album: &LocalAlbum, release_id: &str, fetch: &F) -> Loaded
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Fetched>,
{
    match fetch(format!("release/{release_id}?inc={EVERYTHING}&fmt=json")).await {
        Fetched::Json(json) => match align_release(album, &json).filter(|a| !a.pairs.is_empty()) {
            Some(a) => Loaded::Facts(Box::new(release_facts(album, &json, &a))),
            None => Loaded::DoesNotFit,
        },
        Fetched::Missing => Loaded::DoesNotFit,
        Fetched::Unavailable => Loaded::Unavailable,
    }
}

fn local_album(catalog: &LibraryCatalog, index: usize) -> LocalAlbum {
    let album = &catalog.payload.albums[index];
    LocalAlbum {
        album_key: canonical_album_key(false, None, &album.title, &album.artist),
        title: album.title.clone(),
        artist: album.artist.clone(),
        tracks: album
            .track_indices
            .iter()
            .filter_map(|&i| catalog.track_records.get(i as usize))
            .map(|t| LocalTrack {
                id: t.id.clone(),
                title: t.title.clone(),
                artist: t.artist.clone(),
                number: t.track_number.unwrap_or(0),
                disc: t.disk_number.unwrap_or(1),
                duration: t.duration,
            })
            .collect(),
    }
}

fn find_local_album(catalog: &LibraryCatalog, album_key: &str) -> Option<LocalAlbum> {
    (0..catalog.payload.albums.len())
        .filter(|&i| !catalog.payload.albums[i].is_tidal)
        .find(|&i| {
            let a = &catalog.payload.albums[i];
            canonical_album_key(false, None, &a.title, &a.artist) == album_key
        })
        .map(|i| local_album(catalog, i))
}

/// Albums still to look up: often played ones first, then classical, then the rest; folders with
/// one or two tracks come last because there is little to go by.
fn build_queue(db: &LibraryDatabase, catalog: &LibraryCatalog, now: u64) -> Vec<LocalAlbum> {
    let known: HashMap<String, AlbumMatch> =
        db.album_matches(None).unwrap_or_default().into_iter().map(|m| (m.album_key.clone(), m)).collect();
    let plays = db.get_play_stats_maps().unwrap_or_default().tracks;
    let mut seen = HashSet::new();
    let mut queue: Vec<((bool, u64, bool), LocalAlbum)> = Vec::new();
    for (i, entry) in catalog.payload.albums.iter().enumerate() {
        if entry.is_tidal || entry.title.trim().is_empty() || entry.track_indices.is_empty() {
            continue;
        }
        let album = local_album(catalog, i);
        let done = known
            .get(&album.album_key)
            .is_some_and(|m| m.locked || m.status == "matched" || now < m.checked_at.saturating_add(LOOK_AGAIN_SECS));
        if done || !seen.insert(album.album_key.clone()) {
            continue;
        }
        let played: u64 = album.tracks.iter().filter_map(|t| plays.get(&t.id)).sum();
        let classical = entry.genre.to_lowercase().contains("classic") || entry.genre.contains("古典");
        queue.push(((album.tracks.len() >= 3, played, classical), album));
    }
    queue.sort_by(|a, b| b.0.cmp(&a.0));
    queue.into_iter().map(|(_, a)| a).collect()
}

/// Fills in what the files leave out; a year or label that is already there stays.
fn store_facts(state: &LibraryState, album: &LocalAlbum, facts: &ReleaseFacts, candidates: &[ReleaseCandidate], by_person: bool) -> bool {
    let now = now_unix_secs();
    if !state.db.save_album_match(&album.album_key, facts, candidates, by_person, now).unwrap_or(false) {
        return false;
    }
    if !facts.label.is_empty() {
        let value = serde_json::json!({ "label": facts.label }).to_string();
        let _ = state.db.kv_cache_set("album_label", &album.album_key, &value, now as i64);
    }
    true
}

fn fill_missing_year(state: &LibraryState, catalog: &LibraryCatalog, album: &LocalAlbum, facts: &ReleaseFacts) {
    let Some(year) = facts.date.get(..4).and_then(|y| y.parse::<u32>().ok()).filter(|y| (1900..=2100).contains(y)) else {
        return;
    };
    let ids: HashSet<&str> = album.tracks.iter().map(|t| t.id.as_str()).collect();
    let patches: Vec<TrackPatch> = catalog
        .track_records
        .iter()
        .filter(|t| ids.contains(t.id.as_str()) && t.year.is_none_or(|y| y <= 1900))
        .map(|t| TrackPatch { id: t.id.clone(), year: Some(year), ..Default::default() })
        .collect();
    if !patches.is_empty() && state.db.update_tracks_partial(&patches).is_ok() {
        state.invalidate_catalog();
    }
}

#[derive(Default)]
pub struct IdentifyControl {
    /// Raised for every start and stop, so an older run notices that it is over.
    generation: AtomicU64,
    running: AtomicBool,
    progress: Mutex<Value>,
}

impl IdentifyControl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn cancel(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    fn publish(&self, app: &AppHandle, value: Value) {
        *self.progress.lock().unwrap_or_else(|e| e.into_inner()) = value.clone();
        let _ = app.emit("library:identifyProgress", value);
    }
}

fn progress(db: &LibraryDatabase, running: bool, waiting: bool, remaining: usize) -> Value {
    let counts = db.album_match_counts().unwrap_or_default();
    let of = |k: &str| counts.get(k).copied().unwrap_or(0);
    serde_json::json!({
        "running": running,
        "waiting": waiting,
        "remaining": remaining,
        "matched": of("matched"),
        "review": of("review"),
        "none": of("none"),
    })
}

/// Loads the other spellings (languages, stage names) of people seen on matched albums.
async fn fetch_artist_names<F, Fut>(db: &LibraryDatabase, fetch: F) -> bool
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Fetched>,
{
    let ids = db.artists_without_names(NAMES_PER_REQUEST).unwrap_or_default();
    if ids.is_empty() {
        return false;
    }
    let query = format!("arid:({})", ids.join(" OR "));
    let Fetched::Json(json) = fetch(format!("artist/?query={}&limit=100&fmt=json", urlencoding::encode(&query))).await else {
        return false;
    };
    let artists: Vec<_> = json.get("artists").and_then(Value::as_array).into_iter().flatten().filter_map(artist_fact).collect();
    db.save_artist_names(&ids, &artists, now_unix_secs()).is_ok()
}

fn state_copy(state: &LibraryState) -> LibraryState {
    LibraryState {
        db: state.db.clone(),
        covers_dir: state.covers_dir.clone(),
        rg_scan: state.rg_scan.clone(),
        credits_scan_generation: state.credits_scan_generation.clone(),
        folder_scan: crate::commands::library::FolderScanControl::new(),
        catalog_cache: state.catalog_cache.clone(),
        tracks_cache: Arc::new(std::sync::RwLock::new(None)),
        boot_preload: Arc::new(tokio::sync::Mutex::new(None)),
    }
}

#[tauri::command]
pub async fn library_identify_start(
    app: AppHandle,
    lib_state: State<'_, LibraryState>,
    control: State<'_, Arc<IdentifyControl>>,
) -> Result<(), String> {
    let control = control.inner().clone();
    let state = state_copy(&lib_state);
    let my_run = control.generation.fetch_add(1, Ordering::SeqCst) + 1;
    tokio::spawn(about(Topic::Albums, async move {
        let stopped = || control.generation.load(Ordering::SeqCst) != my_run;
        // An earlier run finishes the album it is working on first
        while control.running.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            if stopped() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        struct Finished<'a>(&'a IdentifyControl);
        impl Drop for Finished<'_> {
            fn drop(&mut self) {
                self.0.running.store(false, Ordering::SeqCst);
            }
        }
        let _finished = Finished(&control);

        let Ok(catalog) = state.get_or_build_catalog().await else { return };
        let db = state.db.clone();
        let queue = {
            let (db, catalog) = (db.clone(), catalog.clone());
            tokio::task::spawn_blocking(move || build_queue(&db, &catalog, now_unix_secs())).await.unwrap_or_default()
        };
        let total = queue.len();
        let mut failures = 0u32;
        let mut next = 0usize;
        let mut since_names = 0usize;
        while next < total && !stopped() {
            control.publish(&app, progress(&db, true, false, total - next));
            let album = &queue[next];
            let outcome = identify_album(album, |path| fetch_musicbrainz(path, true)).await;
            if stopped() {
                break;
            }
            match outcome {
                Outcome::Unavailable => {
                    // Nothing was learned, so the album stays first in line
                    let pause = [15u64, 30, 60, 120, 300][(failures as usize).min(4)];
                    failures += 1;
                    control.publish(&app, progress(&db, true, true, total - next));
                    for _ in 0..pause {
                        if stopped() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    continue;
                }
                Outcome::Matched(facts, candidates) => {
                    failures = 0;
                    if store_facts(&state, album, &facts, &candidates, false) {
                        fill_missing_year(&state, &catalog, album, &facts);
                        let _ = app.emit("library:creditsUpdated", serde_json::json!({ "albumKey": album.album_key }));
                    }
                }
                Outcome::Unmatched(candidates) => {
                    failures = 0;
                    let _ = db.save_unmatched_album(&album.album_key, &candidates, now_unix_secs());
                }
            }
            next += 1;
            since_names += 1;
            if since_names >= 10 {
                since_names = 0;
                fetch_artist_names(&db, |path| fetch_musicbrainz(path, true)).await;
            }
        }
        while !stopped() && fetch_artist_names(&db, |path| fetch_musicbrainz(path, true)).await {}
        control.publish(&app, progress(&db, false, false, total - next));
    }));
    Ok(())
}

#[tauri::command]
pub async fn library_identify_stop(control: State<'_, Arc<IdentifyControl>>) -> Result<(), String> {
    control.cancel();
    Ok(())
}

#[tauri::command]
pub async fn library_identify_status(
    lib_state: State<'_, LibraryState>,
    control: State<'_, Arc<IdentifyControl>>,
) -> Result<Value, String> {
    let last = control.progress.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let running = control.running.load(Ordering::SeqCst);
    let remaining = last.get("remaining").and_then(Value::as_u64).unwrap_or(0) as usize;
    Ok(progress(&lib_state.db, running, last["waiting"] == true, remaining))
}

fn match_with_local_names(catalog: &LibraryCatalog, matches: Vec<AlbumMatch>) -> Vec<Value> {
    let albums: HashMap<String, usize> = (0..catalog.payload.albums.len())
        .filter(|&i| !catalog.payload.albums[i].is_tidal)
        .map(|i| {
            let a = &catalog.payload.albums[i];
            (canonical_album_key(false, None, &a.title, &a.artist), i)
        })
        .collect();
    matches
        .into_iter()
        .filter_map(|m| {
            // An album that was renamed or removed has nothing to confirm any more
            let a = &catalog.payload.albums[*albums.get(&m.album_key)?];
            let mut v = serde_json::to_value(&m).ok()?;
            v["localTitle"] = a.title.clone().into();
            v["localArtist"] = a.artist.clone().into();
            v["localCover"] = a.cover.clone().into();
            v["localTrackCount"] = a.track_indices.len().into();
            Some(v)
        })
        .collect()
}

#[tauri::command]
pub async fn library_identify_review(lib_state: State<'_, LibraryState>) -> Result<Vec<Value>, String> {
    let catalog = lib_state.get_or_build_catalog().await?;
    let matches = lib_state.db.album_matches(Some("review")).map_err(|e| e.to_string())?;
    Ok(match_with_local_names(&catalog, matches))
}

#[tauri::command]
pub async fn library_identify_album_state(lib_state: State<'_, LibraryState>, album_key: String) -> Result<Option<Value>, String> {
    let catalog = lib_state.get_or_build_catalog().await?;
    let known = lib_state.db.album_match(&album_key).map_err(|e| e.to_string())?;
    let entry = known.unwrap_or(AlbumMatch { album_key, status: "unknown".into(), ..Default::default() });
    Ok(match_with_local_names(&catalog, vec![entry]).pop())
}

/// The release number in a MusicBrainz address, or the number on its own.
pub(crate) fn release_id_from(input: &str) -> Option<String> {
    let lower = input.trim().to_ascii_lowercase();
    if lower.contains('/') && !lower.contains("/release/") {
        return None;
    }
    let id = lower.rsplit('/').next()?.split(['?', '#']).next()?;
    let id = if lower.contains("/release/") { lower.split("/release/").nth(1)?.split(['?', '#', '/']).next()? } else { id };
    let parts: Vec<usize> = id.split('-').map(str::len).collect();
    (parts == [8, 4, 4, 4, 12] && id.chars().all(|c| c == '-' || c.is_ascii_hexdigit())).then(|| id.to_string())
}

#[tauri::command]
pub async fn library_identify_choose(
    app: AppHandle,
    lib_state: State<'_, LibraryState>,
    album_key: String,
    release: String,
) -> Result<(), String> {
    let id = release_id_from(&release).ok_or("INVALID_RELEASE")?;
    let catalog = lib_state.get_or_build_catalog().await?;
    let album = find_local_album(&catalog, &album_key).ok_or("ALBUM_NOT_FOUND")?;
    match about(Topic::Albums, load_release(&album, &id, &|path| fetch_musicbrainz(path, false))).await {
        Loaded::Facts(facts) => {
            let earlier = lib_state.db.album_match(&album_key).ok().flatten().map(|m| m.candidates).unwrap_or_default();
            if !store_facts(&lib_state, &album, &facts, &earlier, true) {
                return Err("SAVE_FAILED".into());
            }
            fill_missing_year(&lib_state, &catalog, &album, &facts);
            let _ = app.emit("library:creditsUpdated", serde_json::json!({ "albumKey": album_key }));
            Ok(())
        }
        Loaded::DoesNotFit => Err("DOES_NOT_FIT".into()),
        Loaded::Unavailable => Err("BUSY".into()),
    }
}

#[tauri::command]
pub async fn library_identify_reject(app: AppHandle, lib_state: State<'_, LibraryState>, album_key: String) -> Result<(), String> {
    lib_state.db.reject_album_match(&album_key, now_unix_secs()).map_err(|e| e.to_string())?;
    let _ = app.emit("library:creditsUpdated", serde_json::json!({ "albumKey": album_key }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    fn album() -> LocalAlbum {
        LocalAlbum {
            album_key: "local:合輯||various artists".into(),
            title: "合輯".into(),
            artist: "Various Artists".into(),
            tracks: (1..=5)
                .map(|n| LocalTrack {
                    id: format!("t{n}"),
                    title: format!("曲目 {n}"),
                    artist: "Various Artists".into(),
                    number: n,
                    disc: 1,
                    duration: 180.0 + f64::from(n) * 11.0,
                })
                .collect(),
        }
    }

    fn release(id: &str, title: &str, track_title: &str) -> Value {
        json!({ "id": id, "title": title, "date": "1999-01-02",
            "artist-credit": [{ "name": "Various Artists", "artist": { "id": "va", "name": "Various Artists" } }],
            "media": [{ "position": 1, "tracks": (1..=5).map(|n| json!({
                "id": format!("tr{n}"), "position": n, "title": format!("{track_title} {n}"), "length": 180_000 + n * 11_000,
                "artist-credit": [{ "name": "某歌手", "artist": { "id": "a1", "name": "Some Singer", "type": "Person", "aliases": [{ "name": "某歌手" }] } }],
                "recording": { "id": format!("r{n}"), "relations": [] } })).collect::<Vec<_>>() }] })
    }

    #[tokio::test]
    async fn test_track_lengths_settle_an_album_in_two_requests() {
        let asked = RefCell::new(Vec::new());
        let outcome = identify_album(&album(), |path| {
            asked.borrow_mut().push(path.clone());
            async move {
                if path.starts_with("discid/") {
                    Fetched::Json(json!({ "releases": [release("x1", "合輯", "曲目")] }))
                } else {
                    Fetched::Json(release("x1", "合輯", "曲目"))
                }
            }
        })
        .await;
        let Outcome::Matched(facts, candidates) = outcome else { panic!("expected a match") };
        assert_eq!((facts.release_id.as_str(), candidates.len()), ("x1", 1));
        assert_eq!(facts.credits.len(), 5, "the real performers of a compilation");
        assert!(facts.credits.iter().all(|c| c.person_name == "某歌手" && c.role == "artist"));
        assert_eq!(asked.borrow().len(), 2);
    }

    #[tokio::test]
    async fn test_busy_server_never_counts_as_unknown_album() {
        let outcome = identify_album(&album(), |_| async { Fetched::Unavailable }).await;
        assert!(matches!(outcome, Outcome::Unavailable));
        let calls = RefCell::new(0);
        let outcome = identify_album(&album(), |_| {
            *calls.borrow_mut() += 1;
            let n = *calls.borrow();
            async move { if n == 1 { Fetched::Missing } else { Fetched::Unavailable } }
        })
        .await;
        assert!(matches!(outcome, Outcome::Unavailable));
    }

    #[tokio::test]
    async fn test_doubtful_album_is_left_for_a_person() {
        // Same titles, but the lengths and the album name do not fit
        let mut other = release("x2", "Another Collection", "曲目");
        for t in other["media"][0]["tracks"].as_array_mut().unwrap() {
            t["length"] = json!(60_000);
        }
        let outcome = identify_album(&album(), |path| {
            let other = other.clone();
            async move {
                if path.starts_with("discid/") { Fetched::Json(json!({ "releases": [other] })) } else { Fetched::Missing }
            }
        })
        .await;
        let Outcome::Unmatched(candidates) = outcome else { panic!("must not match by itself") };
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].fit, 100);
    }

    #[test]
    fn test_release_id_from_address() {
        let id = "76df3287-6cda-33eb-8e9a-044b5e15ffdd";
        assert_eq!(release_id_from(id).as_deref(), Some(id));
        assert_eq!(release_id_from(&format!(" https://musicbrainz.org/release/{id}?tport=1 ")).as_deref(), Some(id));
        assert_eq!(release_id_from(&format!("https://musicbrainz.org/release/{id}/cover-art")).as_deref(), Some(id));
        assert_eq!(release_id_from(&format!("https://musicbrainz.org/artist/{id}")), None);
        assert_eq!(release_id_from("not a release"), None);
    }
}
