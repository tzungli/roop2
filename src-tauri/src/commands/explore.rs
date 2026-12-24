//! Music beyond the library: an artist's full list of releases and the people around them, from
//! MusicBrainz. Runs only when the person turned it on and opens an artist page.

use std::future::Future;

use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use tauri::State;

use roo_library::{
    artists_called, canonical_album_key, escape_lucene_term, is_collective_artist, is_telling_name, mark_owned, now_unix_secs,
    person_match_key, relations_of, releases_on_page, ArtistChoice, ArtistRelation, ArtistRelease, LibraryCatalog, LibraryDatabase,
    OwnedAlbum,
};

use crate::commands::identify::{fetch_musicbrainz, Fetched};
use crate::commands::library::LibraryState;

/// `metadata_kv_cache` namespaces: answers from MusicBrainz, and which artist a person picked.
const CACHE: &str = "explore_v1";
const PICKED: &str = "explore_artist";
const KEEP_SECS: u64 = 30 * 86_400;
const PAGE: usize = 100;
const NOBODY: &str = "none";
const BUSY: &str = "BUSY";

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistAnswer {
    /// `found`, `choose` (several people, or an unproven one, share the name), `none`, or
    /// `declined` when a person said it is none of them.
    status: &'static str,
    artist: Option<ArtistChoice>,
    choices: Vec<ArtistChoice>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseList {
    total: usize,
    loaded: usize,
    releases: Vec<ArtistRelease>,
}

async fn fetch_now(path: String) -> Fetched {
    // The site turns away a share of all requests at busy times, so one refusal means little
    for _ in 0..2 {
        match fetch_musicbrainz(path.clone(), false).await {
            Fetched::Unavailable => {}
            answer => return answer,
        }
    }
    fetch_musicbrainz(path, false).await
}

fn is_artist_id(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// A kept answer if it is recent; otherwise asks, and falls back to the old answer when the
/// server is busy. `read` picks out the few fields worth keeping.
async fn cached<T, F, Fut>(db: &LibraryDatabase, key: &str, path: String, fetch: &F, read: impl Fn(&Value) -> T) -> Result<T, String>
where
    T: Serialize + DeserializeOwned,
    F: Fn(String) -> Fut,
    Fut: Future<Output = Fetched>,
{
    let now = now_unix_secs();
    let kept: Option<(u64, T)> =
        db.kv_cache_get(CACHE, key).ok().flatten().and_then(|text| serde_json::from_str::<(u64, T)>(&text).ok());
    if let Some((at, value)) = kept {
        if now < at.saturating_add(KEEP_SECS) {
            return Ok(value);
        }
        return Ok(match fetch(path).await {
            Fetched::Json(reply) => store(db, key, now, read(&reply)),
            _ => value,
        });
    }
    match fetch(path).await {
        Fetched::Json(reply) => Ok(store(db, key, now, read(&reply))),
        Fetched::Missing => Ok(store(db, key, now, read(&Value::Null))),
        Fetched::Unavailable => Err(BUSY.to_string()),
    }
}

fn store<T: Serialize>(db: &LibraryDatabase, key: &str, now: u64, value: T) -> T {
    if let Ok(text) = serde_json::to_string(&(now, &value)) {
        let _ = db.kv_cache_set(CACHE, key, &text, now as i64);
    }
    value
}

fn artist_albums(catalog: &LibraryCatalog, wanted: impl Fn(&str, &str) -> bool) -> Vec<OwnedAlbum> {
    let mut albums = Vec::new();
    for album in &catalog.payload.albums {
        let album_key = canonical_album_key(album.is_tidal, album.tidal_id.as_deref(), &album.title, &album.artist);
        if wanted(&album_key, &album.artist) {
            albums.push(OwnedAlbum {
                album_key,
                album_title: album.title.clone(),
                album_artist: album.artist.clone(),
                year: album.year,
                cover_path: album.cover.clone(),
                track_ids: album
                    .track_indices
                    .first()
                    .and_then(|&i| catalog.track_records.get(i as usize))
                    .map(|t| vec![t.id.clone()])
                    .unwrap_or_default(),
            });
        }
    }
    albums
}

async fn release_page<F, Fut>(db: &LibraryDatabase, artist_id: &str, page: usize, fetch: &F) -> Result<(usize, Vec<ArtistRelease>), String>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Fetched>,
{
    let offset = page * PAGE;
    let path = format!(
        "release-group?artist={artist_id}&type=album%7Cep&release-group-status=website-default&inc=artist-credits&limit={PAGE}&offset={offset}&fmt=json"
    );
    cached(db, &format!("releases:{artist_id}:{page}"), path, fetch, releases_on_page).await
}

/// Everyone on MusicBrainz who goes by one of these names.
async fn search_artists<F, Fut>(db: &LibraryDatabase, names: &[String], fetch: &F) -> Result<Vec<ArtistChoice>, String>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Fetched>,
{
    for name in names.iter().take(3) {
        let key = person_match_key(name);
        if key.is_empty() || is_collective_artist(name) {
            continue;
        }
        let term = escape_lucene_term(name.trim());
        let query = format!("artist:\"{term}\" OR alias:\"{term}\"");
        let path = format!("artist/?query={}&limit=25&fmt=json", urlencoding::encode(&query));
        let found = cached(db, &format!("name:{key}"), path, fetch, |reply| artists_called(name, reply)).await?;
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

/// Decides who the artist page is about. Never guesses between people who share a name: an
/// album of theirs in the library settles it, otherwise the person is asked once.
async fn resolve_artist<F, Fut>(db: &LibraryDatabase, catalog: &LibraryCatalog, names: &[String], fetch: &F) -> Result<ArtistAnswer, String>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Fetched>,
{
    let found = |artist: ArtistChoice| ArtistAnswer { status: "found", artist: Some(artist), choices: Vec::new() };
    let Some(first) = names.first() else { return Ok(ArtistAnswer { status: "none", ..Default::default() }) };
    if let Some(text) = db.kv_cache_get(PICKED, &person_match_key(first)).ok().flatten() {
        return Ok(match serde_json::from_str::<ArtistChoice>(&text) {
            Ok(picked) => found(picked),
            Err(_) => ArtistAnswer { status: "declined", ..Default::default() },
        });
    }
    let known = db.known_artists_called(names).map_err(|e| e.to_string())?;
    if let [only] = known.as_slice() {
        return Ok(found(only.clone()));
    }
    let choices = if known.is_empty() { search_artists(db, names, fetch).await? } else { known };
    if choices.is_empty() {
        return Ok(ArtistAnswer { status: "none", ..Default::default() });
    }
    if let [only] = choices.as_slice() {
        if is_telling_name(first) {
            return Ok(found(only.clone()));
        }
    }
    let keys: Vec<String> = names.iter().map(|n| person_match_key(n)).collect();
    let mine = artist_albums(catalog, |_, artist| keys.contains(&person_match_key(artist)));
    if !mine.is_empty() {
        for choice in choices.iter().take(3) {
            let (_, mut releases) = release_page(db, &choice.artist_id, 0, fetch).await?;
            mark_owned(&mut releases, &mine, &Default::default());
            if releases.iter().any(|r| r.owned_album.is_some()) {
                return Ok(found(choice.clone()));
            }
        }
    }
    Ok(ArtistAnswer { status: "choose", artist: None, choices })
}

/// Every name the library already knows for this artist, as match keys. Asks nobody online.
#[tauri::command]
pub async fn library_artist_names(lib_state: State<'_, LibraryState>, artist: String) -> Result<Vec<String>, String> {
    Ok(lib_state.db.artist_names(&artist).into_iter().collect())
}

#[tauri::command]
pub async fn library_explore_artist(lib_state: State<'_, LibraryState>, names: Vec<String>) -> Result<ArtistAnswer, String> {
    let catalog = lib_state.get_or_build_catalog().await?;
    resolve_artist(&lib_state.db, &catalog, &names, &fetch_now).await
}

/// For "not this artist": everyone who could be meant instead.
#[tauri::command]
pub async fn library_explore_choices(lib_state: State<'_, LibraryState>, names: Vec<String>) -> Result<Vec<ArtistChoice>, String> {
    let mut choices = search_artists(&lib_state.db, &names, &fetch_now).await?;
    for known in lib_state.db.known_artists_called(&names).map_err(|e| e.to_string())? {
        if !choices.iter().any(|c| c.artist_id == known.artist_id) {
            choices.push(known);
        }
    }
    Ok(choices)
}

/// Remembers which artist a name on the artist page stands for; no artist means none of them.
#[tauri::command]
pub async fn library_explore_choose(lib_state: State<'_, LibraryState>, name: String, artist: Option<ArtistChoice>) -> Result<(), String> {
    let value = match &artist {
        Some(a) if is_artist_id(&a.artist_id) => serde_json::to_string(a).map_err(|e| e.to_string())?,
        Some(_) => return Err("INVALID_ARTIST".to_string()),
        None => format!("\"{NOBODY}\""),
    };
    lib_state.db.kv_cache_set(PICKED, &person_match_key(&name), &value, now_unix_secs() as i64).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn library_explore_relations(lib_state: State<'_, LibraryState>, artist_id: String) -> Result<Vec<ArtistRelation>, String> {
    if !is_artist_id(&artist_id) {
        return Err("INVALID_ARTIST".to_string());
    }
    let path = format!("artist/{artist_id}?inc=artist-rels&fmt=json");
    cached(&lib_state.db, &format!("relations:{artist_id}"), path, &fetch_now, relations_of).await
}

/// The first `pages` pages of an artist's releases, newest first, with the owned ones marked.
#[tauri::command]
pub async fn library_explore_releases(
    lib_state: State<'_, LibraryState>,
    artist_id: String,
    names: Vec<String>,
    pages: usize,
) -> Result<ReleaseList, String> {
    if !is_artist_id(&artist_id) {
        return Err("INVALID_ARTIST".to_string());
    }
    let catalog = lib_state.get_or_build_catalog().await?;
    load_releases(&lib_state.db, &catalog, &artist_id, &names, pages.clamp(1, 50), &fetch_now).await
}

async fn load_releases<F, Fut>(
    db: &LibraryDatabase,
    catalog: &LibraryCatalog,
    artist_id: &str,
    names: &[String],
    pages: usize,
    fetch: &F,
) -> Result<ReleaseList, String>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Fetched>,
{
    let mut list = ReleaseList::default();
    for page in 0..pages {
        let (total, releases) = release_page(db, artist_id, page, fetch).await?;
        list.total = total;
        list.loaded = ((page + 1) * PAGE).min(total);
        // The list can shift by one between two requests
        for release in releases {
            if !list.releases.iter().any(|r| r.group_id == release.group_id) {
                list.releases.push(release);
            }
        }
        if list.loaded >= total {
            break;
        }
    }
    let mut keys = db.artist_name_keys(artist_id).map_err(|e| e.to_string())?;
    keys.extend(names.iter().map(|n| person_match_key(n)).filter(|k| !k.is_empty()));
    let crediting = db.album_keys_crediting(artist_id).map_err(|e| e.to_string())?;
    let groups = db.album_release_groups().map_err(|e| e.to_string())?;
    let mine = artist_albums(catalog, |key, artist| crediting.contains(key) || keys.contains(&person_match_key(artist)));
    mark_owned(&mut list.releases, &mine, &groups);
    list.releases.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| a.title.cmp(&b.title)));
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    const ID_A: &str = "00000000-0000-0000-0000-00000000000a";
    const ID_B: &str = "00000000-0000-0000-0000-00000000000b";

    fn library() -> (LibraryDatabase, LibraryCatalog) {
        let db = LibraryDatabase::in_memory().unwrap();
        let mut tracks = [roo_library::TrackRecord::from_json_value(&json!({
            "id": "t1", "filePath": "C:/x/t1.flac", "title": "Song", "artist": "Vivian", "albumArtist": "Vivian", "album": "First Light"
        }))];
        (db, LibraryCatalog::build_from_tracks(&mut tracks))
    }

    fn groups(title: &str) -> Value {
        json!({ "release-group-count": 1, "release-groups": [
            { "id": format!("g-{title}"), "title": title, "primary-type": "Album", "first-release-date": "2001" }
        ]})
    }

    fn two_vivians() -> Value {
        json!({ "artists": [
            { "id": ID_A, "name": "Vivian", "disambiguation": "Dutch singer" },
            { "id": ID_B, "name": "Vivian", "disambiguation": "Taiwanese singer" },
        ]})
    }

    #[tokio::test]
    async fn test_an_owned_album_tells_namesakes_apart() {
        let (db, catalog) = library();
        let asked = RefCell::new(0);
        let fetch = |path: String| {
            *asked.borrow_mut() += 1;
            let reply = if path.starts_with("artist/") {
                two_vivians()
            } else if path.contains(ID_B) {
                groups("First Light")
            } else {
                groups("Iets Anders")
            };
            async move { Fetched::Json(reply) }
        };
        let names = ["Vivian".to_string()];
        let answer = resolve_artist(&db, &catalog, &names, &fetch).await.unwrap();
        assert_eq!((answer.status, answer.artist.unwrap().artist_id.as_str()), ("found", ID_B));
        let list = load_releases(&db, &catalog, ID_B, &names, 3, &fetch).await.unwrap();
        assert_eq!(list.releases[0].owned_album.as_ref().unwrap().album_title, "First Light");
        // Everything came from the kept answers the second time
        assert_eq!(*asked.borrow(), 3);
    }

    #[tokio::test]
    async fn test_unproven_namesakes_are_left_to_the_person() {
        let (db, catalog) = library();
        let fetch = |path: String| {
            let reply = if path.starts_with("artist/") { two_vivians() } else { groups("Something Else") };
            async move { Fetched::Json(reply) }
        };
        let names = ["Vivian".to_string()];
        let answer = resolve_artist(&db, &catalog, &names, &fetch).await.unwrap();
        assert_eq!((answer.status, answer.choices.len()), ("choose", 2));
        db.kv_cache_set(PICKED, "vivian", &serde_json::to_string(&answer.choices[0]).unwrap(), 1).unwrap();
        assert_eq!(resolve_artist(&db, &catalog, &names, &fetch).await.unwrap().artist.unwrap().artist_id, ID_A);
        db.kv_cache_set(PICKED, "vivian", "\"none\"", 1).unwrap();
        assert_eq!(resolve_artist(&db, &catalog, &names, &fetch).await.unwrap().status, "declined");
    }

    #[tokio::test]
    async fn test_busy_is_reported_and_not_kept() {
        let (db, catalog) = library();
        let names = ["Vivian".to_string()];
        let busy = |_: String| async { Fetched::Unavailable };
        assert_eq!(resolve_artist(&db, &catalog, &names, &busy).await.unwrap_err(), BUSY);
        assert!(db.kv_cache_get_all(CACHE).unwrap().is_empty());
        // An old answer is better than none
        let old = json!([1, [1, [{ "groupId": "g", "title": "Old", "artist": "", "date": "", "kind": "album" }]]]).to_string();
        db.kv_cache_set(CACHE, &format!("releases:{ID_A}:0"), &old, 1).unwrap();
        assert_eq!(load_releases(&db, &catalog, ID_A, &names, 1, &busy).await.unwrap().releases[0].title, "Old");
    }

    #[test]
    fn test_artist_id_check() {
        assert!(is_artist_id(ID_A));
        assert!(!is_artist_id("cc197bad-dc9c-440d-a5b5-d52ba2e14234?x=1"));
        assert!(!is_artist_id(""));
    }
}
