//! High-performance Rust offloading for heavy frontend (`app.js`) operations:
//!
//! 1. **Library Search, Filter & Sort** (`library_query_tracks`, `library_query_albums`)
//!    — multi-token search, multi-filter, and sorting directly over `tracks_cache` in Rust.
//! 2. **Genre Buckets & Discovery / Under-Explored Pools** (`library_compute_genre_buckets`,
//!    `library_compute_under_explored`) — single-pass canonical genre bucketing & unplayed/affinity
//!    scoring off the WebView main thread.
//! 3. **Cover Dominant Color Persistent Cache** (`library_load_cover_accents`,
//!    `library_save_cover_accent`) — persisted in existing `metadata_kv_cache` (`cover_accent_v1`),
//!    zero schema changes.
//! 4. **Album Version Grouping Index** (`library_build_version_index`,
//!    `library_get_album_versions`) — O(1) normalized multi-edition album matching.
//! 5. **Async KV State Persistence** — backed by existing `app_cache` (`library_set_app_caches_batch`
//!    / `library_load_app_caches`) with debounced frontend batching.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::State;

use roo_library::{canonical_album_key_for_track, TrackRecord};

use crate::commands::library::LibraryState;

const COVER_ACCENT_NAMESPACE: &str = "cover_accent_v1";

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Fetch `tracks_cache` if populated, otherwise load from SQLite and populate `tracks_cache`.
fn get_or_load_tracks(state: &LibraryState) -> Result<Arc<Vec<TrackRecord>>, String> {
    if let Ok(guard) = state.tracks_cache.read() {
        if let Some(arc) = guard.as_ref() {
            return Ok(Arc::clone(arc));
        }
    }
    let loaded = state.db.get_all_tracks().map_err(|e| e.to_string())?;
    let arc = Arc::new(loaded);
    if let Ok(mut guard) = state.tracks_cache.write() {
        *guard = Some(Arc::clone(&arc));
    }
    Ok(arc)
}

// =========================================================================
// Item 3: Cover Dominant Color Persistent Cache (metadata_kv_cache)
// =========================================================================

#[tauri::command]
pub async fn library_load_cover_accents(
    state: State<'_, LibraryState>,
) -> Result<HashMap<String, [u8; 3]>, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let raw = db
            .kv_cache_get_all(COVER_ACCENT_NAMESPACE)
            .map_err(|e| e.to_string())?;
        let mut out = HashMap::with_capacity(raw.len());
        for (k, v) in raw {
            if let Ok(rgb) = serde_json::from_str::<[u8; 3]>(&v) {
                out.insert(k, rgb);
            }
        }
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn library_save_cover_accent(
    state: State<'_, LibraryState>,
    key: String,
    r: u8,
    g: u8,
    b: u8,
) -> Result<(), String> {
    let key = key.trim().to_string();
    if key.is_empty() {
        return Ok(());
    }
    let db = state.db.clone();
    let val = format!("[{},{},{}]", r, g, b);
    let ts = now_unix_secs();
    tokio::task::spawn_blocking(move || {
        db.kv_cache_set(COVER_ACCENT_NAMESPACE, &key, &val, ts)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

// =========================================================================
// Item 2: Genre Buckets & Under-Explored Discovery Pools
// =========================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenreBucketsResult {
    pub genre_list: Vec<String>,
    pub track_ids_by_genre: HashMap<String, Vec<String>>,
    pub album_keys_by_genre: HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnderExploredPoolsResult {
    pub unplayed_album_keys: Vec<String>,
    pub rarely_played_album_keys: Vec<String>,
    pub top_genres: Vec<String>,
    pub total_albums: usize,
}

pub fn compute_genre_buckets_from_tracks(tracks: &[TrackRecord]) -> GenreBucketsResult {
    let mut track_ids_by_genre: HashMap<String, Vec<String>> = HashMap::new();
    let mut album_sets_by_genre: HashMap<String, HashSet<String>> = HashMap::new();

    for t in tracks {
        let g = t.genre.trim();
        let genre_key = if g.is_empty() || g.eq_ignore_ascii_case("unknown") {
            "Other".to_string()
        } else {
            g.to_string()
        };
        let akey = canonical_album_key_for_track(t);
        track_ids_by_genre
            .entry(genre_key.clone())
            .or_default()
            .push(t.id.clone());
        album_sets_by_genre
            .entry(genre_key)
            .or_default()
            .insert(akey);
    }

    let mut genre_list: Vec<String> = track_ids_by_genre.keys().cloned().collect();
    genre_list.sort_by(|a, b| {
        let ca = track_ids_by_genre.get(a).map(|v| v.len()).unwrap_or(0);
        let cb = track_ids_by_genre.get(b).map(|v| v.len()).unwrap_or(0);
        cb.cmp(&ca).then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
    });

    let album_keys_by_genre: HashMap<String, Vec<String>> = album_sets_by_genre
        .into_iter()
        .map(|(k, set)| (k, set.into_iter().collect()))
        .collect();

    GenreBucketsResult {
        genre_list,
        track_ids_by_genre,
        album_keys_by_genre,
    }
}

#[tauri::command]
pub async fn library_compute_genre_buckets(
    state: State<'_, LibraryState>,
) -> Result<GenreBucketsResult, String> {
    let tracks = get_or_load_tracks(&state)?;
    tokio::task::spawn_blocking(move || compute_genre_buckets_from_tracks(&tracks))
        .await
        .map_err(|e| e.to_string())
}

pub fn compute_under_explored_from_tracks(
    tracks: &[TrackRecord],
    album_play_counts: &HashMap<String, u64>,
    limit: usize,
) -> UnderExploredPoolsResult {
    let mut album_meta: HashMap<String, (u64, String)> = HashMap::new(); // albumKey -> (latest dateAdded, genre)
    let mut genre_plays: HashMap<String, u64> = HashMap::new();

    for t in tracks {
        let akey = canonical_album_key_for_track(t);
        let plays = *album_play_counts.get(&akey).unwrap_or(&0);
        if plays > 0 && !t.genre.trim().is_empty() {
            *genre_plays.entry(t.genre.trim().to_string()).or_insert(0) += plays;
        }
        album_meta
            .entry(akey)
            .and_modify(|(da, _)| {
                if t.date_added > *da {
                    *da = t.date_added;
                }
            })
            .or_insert_with(|| (t.date_added, t.genre.trim().to_string()));
    }

    let total_albums = album_meta.len();
    let mut unplayed: Vec<(String, u64)> = Vec::new();
    let mut rarely: Vec<(String, u64, u64)> = Vec::new();

    for (akey, (date_added, _)) in album_meta {
        let plays = *album_play_counts.get(&akey).unwrap_or(&0);
        if plays == 0 {
            unplayed.push((akey, date_added));
        } else if plays <= 2 {
            rarely.push((akey, plays, date_added));
        }
    }

    // Prefer older neglected unplayed albums first (classic rediscovery), capped to limit
    unplayed.sort_by(|a, b| a.1.cmp(&b.1));
    rarely.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));

    let mut top_genres_vec: Vec<(String, u64)> = genre_plays.into_iter().collect();
    top_genres_vec.sort_by(|a, b| b.1.cmp(&a.1));

    let cap = limit.clamp(12, 500);
    UnderExploredPoolsResult {
        unplayed_album_keys: unplayed.into_iter().take(cap).map(|(k, _)| k).collect(),
        rarely_played_album_keys: rarely.into_iter().take(cap).map(|(k, _, _)| k).collect(),
        top_genres: top_genres_vec.into_iter().take(8).map(|(g, _)| g).collect(),
        total_albums,
    }
}

#[tauri::command]
pub async fn library_compute_under_explored(
    state: State<'_, LibraryState>,
    limit: Option<usize>,
) -> Result<UnderExploredPoolsResult, String> {
    let tracks = get_or_load_tracks(&state)?;
    let db = state.db.clone();
    let cap = limit.unwrap_or(120);
    tokio::task::spawn_blocking(move || {
        let play_stats = db.get_play_stats_maps().unwrap_or_default();
        compute_under_explored_from_tracks(&tracks, &play_stats.albums, cap)
    })
    .await
    .map_err(|e| e.to_string())
}

// =========================================================================
// Item 4: Album Version Grouping Index (O(1) lookup)
// =========================================================================

/// Normalize an album title into a edition-agnostic version key:
/// strips parenthetical/bracketed edition tags `(Deluxe)`, `[Remastered]`, `（...）`, `【...】`
/// and non-alphanumeric / non-CJK punctuation, lowercased.
pub fn normalize_version_album_key(raw: &str) -> String {
    let mut stripped = String::with_capacity(raw.len());
    let mut depth_paren = 0usize;
    let mut depth_brack = 0usize;
    let mut depth_cjk_paren = 0usize;
    let mut depth_cjk_brack = 0usize;

    for ch in raw.chars() {
        match ch {
            '(' => {
                depth_paren += 1;
                continue;
            }
            ')' => {
                depth_paren = depth_paren.saturating_sub(1);
                continue;
            }
            '[' => {
                depth_brack += 1;
                continue;
            }
            ']' => {
                depth_brack = depth_brack.saturating_sub(1);
                continue;
            }
            '（' => {
                depth_cjk_paren += 1;
                continue;
            }
            '）' => {
                depth_cjk_paren = depth_cjk_paren.saturating_sub(1);
                continue;
            }
            '【' => {
                depth_cjk_brack += 1;
                continue;
            }
            '】' => {
                depth_cjk_brack = depth_cjk_brack.saturating_sub(1);
                continue;
            }
            _ => {}
        }
        if depth_paren > 0 || depth_brack > 0 || depth_cjk_paren > 0 || depth_cjk_brack > 0 {
            continue;
        }
        for lc in ch.to_lowercase() {
            let is_cjk = ('\u{4E00}'..='\u{9FFF}').contains(&lc);
            if lc.is_ascii_alphanumeric() || is_cjk {
                stripped.push(lc);
            }
        }
    }
    stripped
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumVersionHit {
    pub album_key: String,
    pub title: String,
    pub artist: String,
    pub format_name: String,
    pub sample_rate: u32,
    pub bits_per_sample: u32,
    pub track_count: usize,
    pub first_file_path: String,
}

pub fn build_version_index_from_tracks(tracks: &[TrackRecord]) -> HashMap<String, Vec<String>> {
    let mut seen_albums: HashMap<String, String> = HashMap::new(); // albumKey -> raw album title
    for t in tracks {
        let akey = canonical_album_key_for_track(t);
        seen_albums.entry(akey).or_insert_with(|| t.album.clone());
    }
    let mut index: HashMap<String, Vec<String>> = HashMap::new();
    for (akey, title) in seen_albums {
        let vkey = normalize_version_album_key(&title);
        if !vkey.is_empty() {
            index.entry(vkey).or_default().push(akey);
        }
    }
    // Keep only keys that actually exist; sort deterministic
    for list in index.values_mut() {
        list.sort();
    }
    index
}

pub fn find_album_versions_from_tracks(
    tracks: &[TrackRecord],
    title: &str,
    artist_filter: Option<&str>,
) -> Vec<AlbumVersionHit> {
    let target_key = normalize_version_album_key(title);
    if target_key.is_empty() {
        return Vec::new();
    }
    let artist_norm = artist_filter
        .map(|s| normalize_version_album_key(s))
        .filter(|s| !s.is_empty());

    let mut grouped: HashMap<String, AlbumVersionHit> = HashMap::new();
    for t in tracks {
        if normalize_version_album_key(&t.album) != target_key {
            continue;
        }
        if let Some(ref ar_target) = artist_norm {
            let t_ar = if !t.album_artist.trim().is_empty() {
                &t.album_artist
            } else {
                &t.artist
            };
            let t_ar_norm = normalize_version_album_key(t_ar);
            if !t_ar_norm.is_empty()
                && !t_ar_norm.contains(ar_target)
                && !ar_target.contains(&t_ar_norm)
            {
                continue;
            }
        }
        let akey = canonical_album_key_for_track(t);
        grouped
            .entry(akey.clone())
            .and_modify(|h| {
                h.track_count += 1;
                if t.sample_rate > h.sample_rate {
                    h.sample_rate = t.sample_rate;
                }
                if t.bits_per_sample > h.bits_per_sample {
                    h.bits_per_sample = t.bits_per_sample;
                }
            })
            .or_insert_with(|| AlbumVersionHit {
                album_key: akey,
                title: t.album.clone(),
                artist: if !t.album_artist.trim().is_empty() {
                    t.album_artist.clone()
                } else {
                    t.artist.clone()
                },
                format_name: t.format.clone(),
                sample_rate: t.sample_rate,
                bits_per_sample: t.bits_per_sample,
                track_count: 1,
                first_file_path: t.path.clone(),
            });
    }

    let mut out: Vec<AlbumVersionHit> = grouped.into_values().collect();
    out.sort_by(|a, b| {
        b.sample_rate
            .cmp(&a.sample_rate)
            .then_with(|| b.bits_per_sample.cmp(&a.bits_per_sample))
            .then_with(|| a.title.cmp(&b.title))
    });
    out
}

#[tauri::command]
pub async fn library_build_version_index(
    state: State<'_, LibraryState>,
) -> Result<HashMap<String, Vec<String>>, String> {
    let tracks = get_or_load_tracks(&state)?;
    tokio::task::spawn_blocking(move || build_version_index_from_tracks(&tracks))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn library_get_album_versions(
    state: State<'_, LibraryState>,
    title: String,
    artist: Option<String>,
) -> Result<Vec<AlbumVersionHit>, String> {
    let tracks = get_or_load_tracks(&state)?;
    tokio::task::spawn_blocking(move || {
        find_album_versions_from_tracks(&tracks, &title, artist.as_deref())
    })
    .await
    .map_err(|e| e.to_string())
}

// =========================================================================
// Item 1: Full-Library Search, Filter & Sort in Rust
// =========================================================================

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryTrackQuery {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub min_sample_rate: u32,
    #[serde(default)]
    pub sort_by: String,
    #[serde(default)]
    pub sort_desc: bool,
    #[serde(default)]
    pub offset: usize,
    #[serde(default)]
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryTrackQueryResult {
    pub total: usize,
    pub track_ids: Vec<String>,
}

pub fn query_tracks_in_memory(
    tracks: &[TrackRecord],
    req: &LibraryTrackQuery,
) -> LibraryTrackQueryResult {
    let tokens: Vec<String> = req
        .query
        .split_whitespace()
        .map(|s| s.to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let genre_f = req.genre.trim().to_lowercase();
    let artist_f = req.artist.trim().to_lowercase();
    let album_f = req.album.trim().to_lowercase();
    let fmt_f = req.format.trim().to_lowercase();

    let mut indices: Vec<usize> = Vec::with_capacity(tracks.len().min(4096));

    for (idx, t) in tracks.iter().enumerate() {
        if req.min_sample_rate > 0 && t.sample_rate < req.min_sample_rate {
            continue;
        }
        if !genre_f.is_empty() && !t.genre.to_lowercase().contains(&genre_f) {
            continue;
        }
        if !artist_f.is_empty()
            && !t.artist.to_lowercase().contains(&artist_f)
            && !t.album_artist.to_lowercase().contains(&artist_f)
        {
            continue;
        }
        if !album_f.is_empty() && !t.album.to_lowercase().contains(&album_f) {
            continue;
        }
        if !fmt_f.is_empty() && !t.format.to_lowercase().contains(&fmt_f) {
            continue;
        }
        if !tokens.is_empty() {
            let title_l = t.title.to_lowercase();
            let artist_l = t.artist.to_lowercase();
            let album_l = t.album.to_lowercase();
            let genre_l = t.genre.to_lowercase();
            let aa_l = t.album_artist.to_lowercase();
            let all_match = tokens.iter().all(|tok| {
                title_l.contains(tok)
                    || artist_l.contains(tok)
                    || album_l.contains(tok)
                    || genre_l.contains(tok)
                    || aa_l.contains(tok)
            });
            if !all_match {
                continue;
            }
        }
        indices.push(idx);
    }

    let sort_key = req.sort_by.trim().to_lowercase();
    if !sort_key.is_empty() {
        indices.sort_by(|&ia, &ib| {
            let a = &tracks[ia];
            let b = &tracks[ib];
            let ord = match sort_key.as_str() {
                "title" | "name" => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
                "artist" => a
                    .artist
                    .to_lowercase()
                    .cmp(&b.artist.to_lowercase())
                    .then_with(|| a.album.to_lowercase().cmp(&b.album.to_lowercase())),
                "album" => a
                    .album
                    .to_lowercase()
                    .cmp(&b.album.to_lowercase())
                    .then_with(|| a.disk_number.unwrap_or(1).cmp(&b.disk_number.unwrap_or(1)))
                    .then_with(|| a.track_number.unwrap_or(0).cmp(&b.track_number.unwrap_or(0))),
                "year" => a.year.unwrap_or(0).cmp(&b.year.unwrap_or(0)),
                "duration" => a
                    .duration
                    .partial_cmp(&b.duration)
                    .unwrap_or(std::cmp::Ordering::Equal),
                "samplerate" | "sample_rate" | "quality" => a
                    .sample_rate
                    .cmp(&b.sample_rate)
                    .then_with(|| a.bits_per_sample.cmp(&b.bits_per_sample)),
                "dateadded" | "date_added" | "added" => a.date_added.cmp(&b.date_added),
                _ => ia.cmp(&ib),
            };
            if req.sort_desc {
                ord.reverse()
            } else {
                ord
            }
        });
    }

    let total = indices.len();
    let start = req.offset.min(total);
    let end = if req.limit > 0 {
        (start + req.limit).min(total)
    } else {
        total
    };
    let track_ids = indices[start..end]
        .iter()
        .map(|&i| tracks[i].id.clone())
        .collect();

    LibraryTrackQueryResult { total, track_ids }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryAlbumQuery {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub sort_by: String,
    #[serde(default)]
    pub sort_desc: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryAlbumQueryResult {
    pub total: usize,
    pub album_keys: Vec<String>,
}

pub fn query_albums_in_memory(
    tracks: &[TrackRecord],
    req: &LibraryAlbumQuery,
) -> LibraryAlbumQueryResult {
    struct AlbumAgg {
        key: String,
        title_l: String,
        artist_l: String,
        genre_l: String,
        format_l: String,
        year: u32,
        date_added: u64,
        max_sr: u32,
        track_count: usize,
    }

    let mut map: HashMap<String, AlbumAgg> = HashMap::new();
    for t in tracks {
        let akey = canonical_album_key_for_track(t);
        let ar = if !t.album_artist.trim().is_empty() {
            &t.album_artist
        } else {
            &t.artist
        };
        map.entry(akey.clone())
            .and_modify(|a| {
                a.track_count += 1;
                if t.date_added > a.date_added {
                    a.date_added = t.date_added;
                }
                if t.sample_rate > a.max_sr {
                    a.max_sr = t.sample_rate;
                }
                if a.year == 0 {
                    if let Some(y) = t.year {
                        a.year = y;
                    }
                }
            })
            .or_insert_with(|| AlbumAgg {
                key: akey,
                title_l: t.album.to_lowercase(),
                artist_l: ar.to_lowercase(),
                genre_l: t.genre.to_lowercase(),
                format_l: t.format.to_lowercase(),
                year: t.year.unwrap_or(0),
                date_added: t.date_added,
                max_sr: t.sample_rate,
                track_count: 1,
            });
    }

    let tokens: Vec<String> = req
        .query
        .split_whitespace()
        .map(|s| s.to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let genre_f = req.genre.trim().to_lowercase();
    let fmt_f = req.format.trim().to_lowercase();

    let mut items: Vec<AlbumAgg> = map
        .into_values()
        .filter(|a| {
            if !genre_f.is_empty() && !a.genre_l.contains(&genre_f) {
                return false;
            }
            if !fmt_f.is_empty() && !a.format_l.contains(&fmt_f) {
                return false;
            }
            if !tokens.is_empty() {
                let ok = tokens.iter().all(|tok| {
                    a.title_l.contains(tok) || a.artist_l.contains(tok) || a.genre_l.contains(tok)
                });
                if !ok {
                    return false;
                }
            }
            true
        })
        .collect();

    let sort_key = req.sort_by.trim().to_lowercase();
    items.sort_by(|a, b| {
        let ord = match sort_key.as_str() {
            "title" | "name" => a.title_l.cmp(&b.title_l),
            "artist" => a.artist_l.cmp(&b.artist_l).then_with(|| a.title_l.cmp(&b.title_l)),
            "year" => a.year.cmp(&b.year).then_with(|| a.title_l.cmp(&b.title_l)),
            "quality" | "samplerate" => a.max_sr.cmp(&b.max_sr),
            "tracks" => a.track_count.cmp(&b.track_count),
            _ => a.date_added.cmp(&b.date_added),
        };
        if req.sort_desc {
            ord.reverse()
        } else {
            ord
        }
    });

    let total = items.len();
    let album_keys = items.into_iter().map(|a| a.key).collect();
    LibraryAlbumQueryResult { total, album_keys }
}

#[tauri::command]
pub async fn library_fast_query_tracks(
    state: State<'_, LibraryState>,
    req: LibraryTrackQuery,
) -> Result<LibraryTrackQueryResult, String> {
    let tracks = get_or_load_tracks(&state)?;
    tokio::task::spawn_blocking(move || query_tracks_in_memory(&tracks, &req))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn library_fast_query_albums(
    state: State<'_, LibraryState>,
    req: LibraryAlbumQuery,
) -> Result<LibraryAlbumQueryResult, String> {
    let tracks = get_or_load_tracks(&state)?;
    tokio::task::spawn_blocking(move || query_albums_in_memory(&tracks, &req))
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_track(id: &str, title: &str, artist: &str, album: &str, genre: &str, sr: u32, da: u64) -> TrackRecord {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "filePath": format!("D:/Music/{}/{}.flac", album, title),
            "title": title,
            "artist": artist,
            "albumArtist": artist,
            "album": album,
            "year": 2020,
            "genre": genre,
            "trackNumber": 1,
            "diskNumber": 1,
            "duration": 210.0,
            "sampleRate": sr,
            "bitsPerSample": 24,
            "formatName": "FLAC",
            "dateAdded": da
        }))
        .expect("valid TrackRecord JSON")
    }

    #[test]
    fn test_normalize_version_album_key_strips_editions_and_cjk_brackets() {
        assert_eq!(
            normalize_version_album_key("Kind of Blue (Legacy Edition) [24-bit Remaster]"),
            "kindofblue"
        );
        assert_eq!(
            normalize_version_album_key("終於了解自由（Deluxe 版）【MQA】"),
            "終於了解自由"
        );
    }

    #[test]
    fn test_find_album_versions_groups_multiple_editions() {
        let tracks = vec![
            mk_track("1", "So What", "Miles Davis", "Kind of Blue", "Jazz", 44100, 10),
            mk_track("2", "So What", "Miles Davis", "Kind of Blue (24-bit Remaster)", "Jazz", 192000, 20),
            mk_track("3", "Other", "Other", "Unrelated Album", "Pop", 44100, 30),
        ];
        let hits = find_album_versions_from_tracks(&tracks, "Kind of Blue", Some("Miles Davis"));
        assert_eq!(hits.len(), 2);
        // Sorted by sample_rate desc
        assert_eq!(hits[0].sample_rate, 192000);
        assert_eq!(hits[1].sample_rate, 44100);
    }

    #[test]
    fn test_compute_genre_buckets_and_under_explored() {
        let tracks = vec![
            mk_track("1", "T1", "A1", "Alb1", "Jazz", 96000, 100),
            mk_track("2", "T2", "A1", "Alb1", "Jazz", 96000, 101),
            mk_track("3", "T3", "A2", "Alb2", "Classical", 44100, 50),
        ];
        let buckets = compute_genre_buckets_from_tracks(&tracks);
        assert_eq!(buckets.genre_list[0], "Jazz");
        assert_eq!(buckets.track_ids_by_genre["Jazz"].len(), 2);

        let mut plays = HashMap::new();
        plays.insert(canonical_album_key_for_track(&tracks[0]), 5);
        let pools = compute_under_explored_from_tracks(&tracks, &plays, 50);
        assert_eq!(pools.total_albums, 2);
        assert_eq!(pools.unplayed_album_keys.len(), 1);
        assert_eq!(pools.top_genres[0], "Jazz");
    }

    #[test]
    fn test_query_tracks_and_albums_multi_token_and_sort() {
        let tracks = vec![
            mk_track("1", "Blue in Green", "Miles Davis", "Kind of Blue", "Jazz", 96000, 100),
            mk_track("2", "All Blues", "Miles Davis", "Kind of Blue", "Jazz", 192000, 200),
            mk_track("3", "Moonlight", "Beethoven", "Sonatas", "Classical", 44100, 300),
        ];
        let res = query_tracks_in_memory(
            &tracks,
            &LibraryTrackQuery {
                query: "miles blue".to_string(),
                sort_by: "sampleRate".to_string(),
                sort_desc: true,
                ..Default::default()
            },
        );
        assert_eq!(res.total, 2);
        assert_eq!(res.track_ids, vec!["2".to_string(), "1".to_string()]);

        let ares = query_albums_in_memory(
            &tracks,
            &LibraryAlbumQuery {
                genre: "classical".to_string(),
                ..Default::default()
            },
        );
        assert_eq!(ares.total, 1);
    }
}
