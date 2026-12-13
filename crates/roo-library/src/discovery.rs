use std::collections::{HashMap, HashSet};
use serde::{Deserialize, Serialize};
use crate::catalog::{is_unknown_artist_label, LibraryCatalog};
use crate::db::TrackRecord;
use crate::genre::canonicalize_genre;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryHistoryItem {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub file_path: String,
    #[serde(default)]
    pub year: Option<u32>,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryRecentAlbumItem {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub genre: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryFavoriteAlbumRef {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub year: Option<u32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryFavoriteTrackRef {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub file_path: String,
    #[serde(default)]
    pub duration: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryUserSignals {
    #[serde(default)]
    pub history: Vec<DiscoveryHistoryItem>,
    #[serde(default)]
    pub recent_albums: Vec<DiscoveryRecentAlbumItem>,
    #[serde(default)]
    pub fav_albums: Vec<DiscoveryFavoriteAlbumRef>,
    #[serde(default)]
    pub fav_tracks: Vec<DiscoveryFavoriteTrackRef>,
    #[serde(default)]
    pub fav_album_keys: Vec<String>,
    #[serde(default)]
    pub fav_track_keys: Vec<String>,
    #[serde(default)]
    pub fav_artists: Vec<String>,
    #[serde(default)]
    pub stats_tracks: HashMap<String, f64>,
    #[serde(default)]
    pub stats_albums: HashMap<String, f64>,
    #[serde(default)]
    pub seed: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnderExploredAlbumHit {
    pub album_index: u32,
    pub genre: String,
    pub reason_type: String,
    pub seed_album_title: Option<String>,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnderExploredTrackHit {
    pub track_index: u32,
    pub album_index: u32,
    pub genre: String,
    pub reason_type: String,
    pub seed_track_title: Option<String>,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnderExploredPoolsOutput {
    pub albums: Vec<UnderExploredAlbumHit>,
    pub tracks: Vec<UnderExploredTrackHit>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedMixOutput {
    pub id: String,
    pub name: String,
    pub artist_name: Option<String>,
    pub subtitle: String,
    pub track_indices: Vec<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoverArtistsOutput {
    pub top_artists: Vec<String>,
    pub top_genres: Vec<String>,
    pub seed_names: Vec<String>,
    pub local_artist_indices: Vec<u32>,
}

struct SplitMix64(u64);

impl SplitMix64 {
    fn from_seed(seed: Option<u64>) -> Self {
        let s = seed.unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64 ^ 0x9E37_79B9_7F4A_7C15)
                .unwrap_or(0x1234_5678_9ABC_DEF0)
        });
        Self(if s == 0 { 0x9E37_79B9_7F4A_7C15 } else { s })
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = (self.next_u64() as usize) % (i + 1);
            slice.swap(i, j);
        }
    }
}

#[inline]
fn norm_str(s: &str) -> String {
    s.trim().to_lowercase()
}

#[inline]
fn track_stat_key(t: &TrackRecord) -> String {
    if !t.id.is_empty() {
        t.id.clone()
    } else {
        format!("{}___{}", t.title, t.artist)
    }
}

#[inline]
fn track_identity_key(t: &TrackRecord) -> String {
    if !t.path.trim().is_empty() {
        format!("fp:{}", t.path.trim())
    } else {
        format!("{}___{}___{}", norm_str(&t.title), norm_str(&t.artist), norm_str(&t.album))
    }
}

fn track_fav_key(t: &TrackRecord) -> String {
    if t.is_tidal {
        let tid = t
            .tidal_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| t.id.strip_prefix("tidal_").unwrap_or(&t.id));
        format!("tidal:{}", tid).to_lowercase()
    } else if !t.path.trim().is_empty() {
        t.path.trim().replace('\\', "/").to_lowercase()
    } else {
        format!("{}___{}", t.title, t.artist).to_lowercase()
    }
}

fn build_fav_sets(signals: &DiscoveryUserSignals) -> (HashSet<String>, HashSet<String>, HashSet<String>) {
    let fav_albums: HashSet<String> = signals
        .fav_album_keys
        .iter()
        .map(|k| k.trim().to_lowercase())
        .collect();
    let fav_tracks: HashSet<String> = signals
        .fav_track_keys
        .iter()
        .map(|k| k.trim().replace('\\', "/").to_lowercase())
        .collect();
    let fav_artists: HashSet<String> = signals
        .fav_artists
        .iter()
        .map(|k| norm_str(k))
        .collect();
    (fav_albums, fav_tracks, fav_artists)
}

fn is_album_fav(alb: &crate::catalog::CatalogAlbum, fav_albums: &HashSet<String>) -> bool {
    if fav_albums.is_empty() {
        return false;
    }
    if alb.is_tidal {
        if let Some(ref tid) = alb.tidal_id {
            let k = format!("tidal:{}", tid.trim_start_matches("tidal_album_").trim_start_matches("tidal_")).to_lowercase();
            if fav_albums.contains(&k) {
                return true;
            }
        }
    }
    let k1 = format!("{}___{}", alb.title, alb.artist).to_lowercase();
    let k2 = format!("local:{}||{}", norm_str(&alb.title), norm_str(&alb.artist));
    fav_albums.contains(&k1) || fav_albums.contains(&k2) || fav_albums.contains(&alb.id.to_lowercase())
}

pub fn compute_under_explored_pools(
    catalog: &LibraryCatalog,
    signals: &DiscoveryUserSignals,
) -> UnderExploredPoolsOutput {
    let mut rng = SplitMix64::from_seed(signals.seed);
    let albums = &catalog.payload.albums;
    let tracks = &catalog.track_records;
    if albums.is_empty() && tracks.is_empty() {
        return UnderExploredPoolsOutput {
            albums: Vec::new(),
            tracks: Vec::new(),
        };
    }

    let mut album_by_key: HashMap<String, usize> = HashMap::with_capacity(albums.len());
    for (idx, alb) in albums.iter().enumerate() {
        if alb.title.trim().is_empty() {
            continue;
        }
        let bk = format!("{}___{}", norm_str(&alb.title), norm_str(&alb.artist));
        album_by_key.entry(bk).or_insert(idx);
    }

    // 1. Album signals
    #[derive(Clone)]
    struct SeedAlbum {
        title: String,
        artist_norm: String,
        genre: String,
        score: f64,
    }
    let mut album_play_counts: HashMap<String, f64> = HashMap::new();
    let mut album_seed_map: HashMap<String, SeedAlbum> = HashMap::new();
    let mut album_genre_affinity: HashMap<String, f64> = HashMap::new();
    let mut album_artist_affinity: HashMap<String, f64> = HashMap::new();
    let mut listened_years: HashSet<u32> = HashSet::new();

    let mut register_album_signal =
        |alb_title: &str, art_name: &str, genre_hint: &str, year_hint: Option<u32>, weight: f64, count_inc: f64| {
            let at = alb_title.trim();
            if at.is_empty() {
                return;
            }
            let ar = art_name.trim();
            let bk = format!("{}___{}", norm_str(at), norm_str(ar));
            let matched = album_by_key.get(&bk).copied();
            let g_src = if !genre_hint.trim().is_empty() {
                genre_hint
            } else if let Some(idx) = matched {
                albums[idx].genre.as_str()
            } else {
                ""
            };
            let g = canonicalize_genre(g_src, "", "", at, at, ar, ar).to_string();
            let yr = year_hint
                .or_else(|| matched.and_then(|idx| albums[idx].year))
                .unwrap_or(0);

            if count_inc > 0.0 {
                *album_play_counts.entry(bk.clone()).or_insert(0.0) += count_inc;
            }
            if !g.is_empty() {
                *album_genre_affinity.entry(g.clone()).or_insert(0.0) += weight;
            }
            if !ar.is_empty() && !is_unknown_artist_label(ar) {
                *album_artist_affinity.entry(norm_str(ar)).or_insert(0.0) += weight;
            }
            if yr > 1900 {
                listened_years.insert(yr);
            }
            let title_str = matched
                .map(|idx| albums[idx].title.clone())
                .unwrap_or_else(|| at.to_string());
            album_seed_map
                .entry(bk)
                .and_modify(|s| s.score += weight)
                .or_insert(SeedAlbum {
                    title: title_str,
                    artist_norm: norm_str(ar),
                    genre: g,
                    score: weight,
                });
        };

    for (idx, h) in signals.history.iter().take(150).enumerate() {
        let w = if idx < 20 { 3.0 } else if idx < 60 { 1.8 } else { 1.0 };
        register_album_signal(&h.album, &h.artist, &h.genre, h.year, w, 1.0);
    }
    for t in tracks {
        let plays = signals.stats_tracks.get(&track_stat_key(t)).copied().unwrap_or(0.0);
        if plays > 0.0 {
            register_album_signal(&t.album, &t.artist, &t.genre, t.year, plays.min(12.0) * 1.4, plays);
        }
    }
    for fa in &signals.fav_albums {
        let title = if fa.title.trim().is_empty() { &fa.album } else { &fa.title };
        register_album_signal(title, &fa.artist, &fa.genre, fa.year, 4.5, 0.0);
    }

    let mut seed_albums: Vec<SeedAlbum> = album_seed_map.into_values().collect();
    seed_albums.sort_by(|a, b| b.score.total_cmp(&a.score));

    // Pre-index top seed album per artist and per genre for O(1) lookup instead of O(N*M) scan
    let mut best_seed_by_artist: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut best_seed_by_genre: HashMap<String, (String, Option<String>)> = HashMap::new();
    for s in &seed_albums {
        let s_title_norm = norm_str(&s.title);
        if !s.artist_norm.is_empty() {
            best_seed_by_artist
                .entry(s.artist_norm.clone())
                .and_modify(|pair| {
                    if pair.1.is_none() && pair.0 != s.title {
                        pair.1 = Some(s.title.clone());
                    }
                })
                .or_insert_with(|| (s.title.clone(), None));
        }
        if !s.genre.is_empty() {
            best_seed_by_genre
                .entry(s.genre.clone())
                .and_modify(|pair| {
                    if pair.1.is_none() && norm_str(&pair.0) != s_title_norm {
                        pair.1 = Some(s.title.clone());
                    }
                })
                .or_insert_with(|| (s.title.clone(), None));
        }
    }

    let mut scored_albums: Vec<(f64, usize, String, String, Option<String>)> = Vec::with_capacity(albums.len());
    for (idx, alb) in albums.iter().enumerate() {
        let ak = norm_str(&alb.artist);
        let at_norm = norm_str(&alb.title);
        let bk = format!("{}___{}", at_norm, ak);
        let g = if !alb.genre.is_empty() {
            alb.genre.clone()
        } else {
            "Pop/Rock".to_string()
        };
        let yr = alb.year.unwrap_or(0);

        let b_plays = album_play_counts.get(&bk).copied().unwrap_or(0.0);
        let a_plays = album_artist_affinity.get(&ak).copied().unwrap_or(0.0);
        let g_aff = album_genre_affinity.get(&g).copied().unwrap_or(0.0);

        let mut score = if b_plays == 0.0 {
            6.0
        } else if b_plays <= 2.0 {
            2.0
        } else {
            -12.0 - b_plays.min(15.0)
        };
        score += (g_aff * 2.2).min(10.0);
        score += (a_plays * 2.5).min(9.0);
        if yr > 1900 && listened_years.iter().any(|&sy| sy.abs_diff(yr) <= 5) {
            score += 1.5;
        }
        if alb.cover.as_ref().is_some_and(|c| !c.is_empty()) {
            score += 0.6;
        }
        score += rng.next_f64() * 1.4;

        let mut seed_title: Option<String> = None;
        let mut reason_type = "discovery".to_string();
        if a_plays > 0.0 {
            if let Some((first_t, second_t)) = best_seed_by_artist.get(&ak) {
                seed_title = if norm_str(first_t) != at_norm {
                    Some(first_t.clone())
                } else {
                    second_t.clone().or_else(|| Some(first_t.clone()))
                };
                reason_type = "artist".to_string();
            }
        }
        if seed_title.is_none() && g_aff > 0.0 {
            if let Some((first_t, second_t)) = best_seed_by_genre.get(&g) {
                let picked = if norm_str(first_t) != at_norm {
                    Some(first_t.clone())
                } else {
                    second_t.clone()
                };
                if picked.is_some() {
                    seed_title = picked;
                    reason_type = "genre".to_string();
                }
            }
        }
        scored_albums.push((score, idx, g, reason_type, seed_title));
    }
    scored_albums.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut picked_albums: Vec<UnderExploredAlbumHit> = Vec::with_capacity(15);
    let mut picked_alb_set: HashSet<usize> = HashSet::new();
    let mut used_alb_artists: HashSet<String> = HashSet::new();
    for (score, idx, g, reason_type, seed_album_title) in &scored_albums {
        if picked_albums.len() >= 15 {
            break;
        }
        let ak = norm_str(&albums[*idx].artist);
        if !ak.is_empty() && used_alb_artists.contains(&ak) {
            continue;
        }
        if !ak.is_empty() {
            used_alb_artists.insert(ak);
        }
        picked_alb_set.insert(*idx);
        picked_albums.push(UnderExploredAlbumHit {
            album_index: *idx as u32,
            genre: g.clone(),
            reason_type: reason_type.clone(),
            seed_album_title: seed_album_title.clone(),
            score: *score,
        });
    }
    if picked_albums.len() < 15 {
        for (score, idx, g, reason_type, seed_album_title) in &scored_albums {
            if picked_albums.len() >= 15 {
                break;
            }
            if picked_alb_set.insert(*idx) {
                picked_albums.push(UnderExploredAlbumHit {
                    album_index: *idx as u32,
                    genre: g.clone(),
                    reason_type: reason_type.clone(),
                    seed_album_title: seed_album_title.clone(),
                    score: *score,
                });
            }
        }
    }

    // 2. Track signals
    #[derive(Clone)]
    struct SeedTrack {
        title: String,
        artist_norm: String,
        genre: String,
        score: f64,
    }
    let mut track_artist_affinity: HashMap<String, f64> = HashMap::new();
    let mut track_genre_affinity: HashMap<String, f64> = HashMap::new();
    let mut played_track_keys: HashMap<String, f64> = HashMap::new();
    let mut seed_track_map: HashMap<String, SeedTrack> = HashMap::new();
    let mut dur_sum = 0.0f64;
    let mut dur_cnt = 0usize;

    let mut register_track_signal =
        |tk: String, title: &str, artist: &str, genre: &str, dur: f64, weight: f64, count_inc: f64| {
            if title.trim().is_empty() {
                return;
            }
            let ar = artist.trim();
            let ak = norm_str(ar);
            let g = canonicalize_genre(genre, "", "", title, "", ar, "").to_string();
            if count_inc > 0.0 {
                *played_track_keys.entry(tk.clone()).or_insert(0.0) += count_inc;
            }
            if !ar.is_empty() && !is_unknown_artist_label(ar) {
                *track_artist_affinity.entry(ak.clone()).or_insert(0.0) += weight;
            }
            if !g.is_empty() {
                *track_genre_affinity.entry(g.clone()).or_insert(0.0) += weight;
            }
            if dur > 30.0 && dur < 1800.0 {
                dur_sum += dur;
                dur_cnt += 1;
            }
            seed_track_map
                .entry(tk)
                .and_modify(|s| s.score += weight)
                .or_insert(SeedTrack {
                    title: title.to_string(),
                    artist_norm: ak,
                    genre: g,
                    score: weight,
                });
        };

    for (idx, h) in signals.history.iter().take(150).enumerate() {
        let w = if idx < 15 { 3.5 } else if idx < 50 { 2.0 } else { 1.0 };
        let tk = if !h.file_path.trim().is_empty() {
            format!("fp:{}", h.file_path.trim())
        } else {
            format!("{}___{}___{}", norm_str(&h.title), norm_str(&h.artist), norm_str(&h.album))
        };
        register_track_signal(tk, &h.title, &h.artist, &h.genre, 0.0, w, 1.0);
    }
    for t in tracks {
        let plays = signals.stats_tracks.get(&track_stat_key(t)).copied().unwrap_or(0.0);
        if plays > 0.0 {
            register_track_signal(
                track_identity_key(t),
                &t.title,
                &t.artist,
                &t.genre,
                t.duration,
                plays.min(12.0) * 1.6,
                plays,
            );
        }
    }
    for ft in &signals.fav_tracks {
        let tk = if !ft.file_path.trim().is_empty() {
            format!("fp:{}", ft.file_path.trim())
        } else {
            format!("{}___{}___{}", norm_str(&ft.title), norm_str(&ft.artist), norm_str(&ft.album))
        };
        register_track_signal(tk, &ft.title, &ft.artist, &ft.genre, ft.duration, 4.5, 0.0);
    }

    let mut seed_tracks: Vec<SeedTrack> = seed_track_map.into_values().collect();
    seed_tracks.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut best_track_seed_by_artist: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut best_track_seed_by_genre: HashMap<String, (String, Option<String>)> = HashMap::new();
    for s in &seed_tracks {
        let st_norm = norm_str(&s.title);
        if !s.artist_norm.is_empty() {
            best_track_seed_by_artist
                .entry(s.artist_norm.clone())
                .and_modify(|p| {
                    if p.1.is_none() && norm_str(&p.0) != st_norm {
                        p.1 = Some(s.title.clone());
                    }
                })
                .or_insert_with(|| (s.title.clone(), None));
        }
        if !s.genre.is_empty() {
            best_track_seed_by_genre
                .entry(s.genre.clone())
                .and_modify(|p| {
                    if p.1.is_none() && norm_str(&p.0) != st_norm {
                        p.1 = Some(s.title.clone());
                    }
                })
                .or_insert_with(|| (s.title.clone(), None));
        }
    }

    let avg_dur = if dur_cnt > 0 { dur_sum / (dur_cnt as f64) } else { 0.0 };
    let top_album_keys: HashSet<String> = picked_albums
        .iter()
        .take(10)
        .map(|e| {
            let a = &albums[e.album_index as usize];
            format!("{}___{}", norm_str(&a.title), norm_str(&a.artist))
        })
        .collect();

    let mut scored_tracks: Vec<(f64, usize, usize, String, String, Option<String>)> =
        Vec::with_capacity(tracks.len());
    for (t_idx, t) in tracks.iter().enumerate() {
        if t.title.trim().is_empty() {
            continue;
        }
        let tk = track_identity_key(t);
        let t_plays = signals
            .stats_tracks
            .get(&track_stat_key(t))
            .copied()
            .or_else(|| played_track_keys.get(&tk).copied())
            .unwrap_or(0.0);
        let ak = norm_str(&t.artist);
        let bk = format!("{}___{}", norm_str(&t.album), ak);
        let a_idx = catalog
            .track_to_album_index
            .get(t_idx)
            .copied()
            .filter(|&i| (i as usize) < albums.len())
            .map(|i| i as usize)
            .or_else(|| album_by_key.get(&bk).copied())
            .unwrap_or(0);
        if a_idx >= albums.len() {
            continue;
        }
        let g = if !t.genre.is_empty() {
            t.genre.clone()
        } else {
            albums[a_idx].genre.clone()
        };
        let a_aff = track_artist_affinity.get(&ak).copied().unwrap_or(0.0);
        let g_aff = track_genre_affinity.get(&g).copied().unwrap_or(0.0);

        let mut score = if t_plays == 0.0 {
            6.5
        } else if t_plays == 1.0 {
            1.0
        } else {
            -14.0 - t_plays.min(15.0)
        };
        if top_album_keys.contains(&bk) {
            score -= 15.0;
        }
        score += (a_aff * 2.6).min(10.0);
        score += (g_aff * 2.0).min(8.0);
        if avg_dur > 0.0 && t.duration > 30.0 && (t.duration - avg_dur).abs() <= avg_dur * 0.4 {
            score += 1.5;
        }
        if t.cover_path.as_ref().is_some_and(|c| !c.is_empty())
            || albums[a_idx].cover.as_ref().is_some_and(|c| !c.is_empty())
        {
            score += 0.5;
        }
        score += rng.next_f64() * 1.6;

        let t_norm = norm_str(&t.title);
        let mut seed_title: Option<String> = None;
        let mut reason_type = "discovery".to_string();
        if a_aff > 0.0 {
            if let Some((first_t, second_t)) = best_track_seed_by_artist.get(&ak) {
                let picked = if norm_str(first_t) != t_norm {
                    Some(first_t.clone())
                } else {
                    second_t.clone()
                };
                if picked.is_some() {
                    seed_title = picked;
                    reason_type = "artist".to_string();
                }
            }
        }
        if seed_title.is_none() && g_aff > 0.0 {
            if let Some((first_t, second_t)) = best_track_seed_by_genre.get(&g) {
                let picked = if norm_str(first_t) != t_norm {
                    Some(first_t.clone())
                } else {
                    second_t.clone()
                };
                if picked.is_some() {
                    seed_title = picked;
                    reason_type = "genre".to_string();
                }
            }
        }
        scored_tracks.push((score, t_idx, a_idx, g, reason_type, seed_title));
    }

    // Partial sort top 200 items instead of sorting all N tracks when N is huge
    if scored_tracks.len() > 220 {
        scored_tracks.select_nth_unstable_by(219, |a, b| b.0.total_cmp(&a.0));
        scored_tracks.truncate(220);
    }
    scored_tracks.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut picked_tracks: Vec<UnderExploredTrackHit> = Vec::with_capacity(15);
    let mut picked_trk_set: HashSet<usize> = HashSet::new();
    let mut used_trk_artists: HashSet<String> = HashSet::new();
    let mut used_trk_albums: HashSet<String> = HashSet::new();
    for (score, t_idx, a_idx, g, reason_type, seed_track_title) in &scored_tracks {
        if picked_tracks.len() >= 15 {
            break;
        }
        let tr = &tracks[*t_idx];
        let ak = norm_str(&tr.artist);
        let bk = format!("{}___{}", norm_str(&tr.album), ak);
        if (!ak.is_empty() && used_trk_artists.contains(&ak))
            || (!bk.is_empty() && used_trk_albums.contains(&bk))
        {
            continue;
        }
        if !ak.is_empty() {
            used_trk_artists.insert(ak);
        }
        if !bk.is_empty() {
            used_trk_albums.insert(bk);
        }
        picked_trk_set.insert(*t_idx);
        picked_tracks.push(UnderExploredTrackHit {
            track_index: *t_idx as u32,
            album_index: *a_idx as u32,
            genre: g.clone(),
            reason_type: reason_type.clone(),
            seed_track_title: seed_track_title.clone(),
            score: *score,
        });
    }
    if picked_tracks.len() < 15 {
        for (score, t_idx, a_idx, g, reason_type, seed_track_title) in &scored_tracks {
            if picked_tracks.len() >= 15 {
                break;
            }
            if picked_trk_set.contains(t_idx) {
                continue;
            }
            let tr = &tracks[*t_idx];
            let bk = format!("{}___{}", norm_str(&tr.album), norm_str(&tr.artist));
            if used_trk_albums.contains(&bk) {
                continue;
            }
            used_trk_albums.insert(bk);
            picked_trk_set.insert(*t_idx);
            picked_tracks.push(UnderExploredTrackHit {
                track_index: *t_idx as u32,
                album_index: *a_idx as u32,
                genre: g.clone(),
                reason_type: reason_type.clone(),
                seed_track_title: seed_track_title.clone(),
                score: *score,
            });
        }
    }

    UnderExploredPoolsOutput {
        albums: picked_albums,
        tracks: picked_tracks,
    }
}

pub fn generate_daily_artist_mixes(
    catalog: &LibraryCatalog,
    signals: &DiscoveryUserSignals,
) -> Vec<GeneratedMixOutput> {
    let tracks = &catalog.track_records;
    if tracks.is_empty() {
        return Vec::new();
    }
    let mut rng = SplitMix64::from_seed(signals.seed);
    let (_, fav_tracks, fav_artists) = build_fav_sets(signals);

    struct ArtistBucket {
        name: String,
        track_indices: Vec<u32>,
        score: f64,
    }
    let mut buckets: HashMap<String, ArtistBucket> = HashMap::new();
    for (idx, t) in tracks.iter().enumerate() {
        if t.artist.trim().is_empty() || is_unknown_artist_label(&t.artist) {
            continue;
        }
        let k = norm_str(&t.artist);
        let plays = signals.stats_tracks.get(&track_stat_key(t)).copied().unwrap_or(0.0);
        let is_fav = fav_tracks.contains(&track_fav_key(t));
        let delta = plays * 3.0 + if is_fav { 2.0 } else { 0.0 } + 0.02;
        buckets
            .entry(k)
            .and_modify(|b| {
                b.track_indices.push(idx as u32);
                b.score += delta;
            })
            .or_insert_with(|| ArtistBucket {
                name: t.artist.trim().to_string(),
                track_indices: vec![idx as u32],
                score: delta,
            });
    }

    for (idx, h) in signals.history.iter().take(150).enumerate() {
        let k = norm_str(&h.artist);
        if let Some(b) = buckets.get_mut(&k) {
            b.score += if idx < 30 { 4.0 } else { 2.0 };
        }
    }
    for ak in &fav_artists {
        if let Some(b) = buckets.get_mut(ak) {
            b.score += 6.0;
        }
    }

    let mut ranked: Vec<ArtistBucket> = buckets.into_values().collect();
    ranked.sort_by(|a, b| b.score.total_cmp(&a.score));
    ranked.truncate(20);
    if ranked.is_empty() {
        return Vec::new();
    }
    rng.shuffle(&mut ranked);
    ranked.truncate(3);

    const MIX_IDS: [&str; 3] = ["dailymix_01", "dailymix_02", "dailymix_03"];
    let mut out = Vec::with_capacity(ranked.len());
    for (m_idx, bucket) in ranked.into_iter().enumerate() {
        let mut by_album: HashMap<String, Vec<u32>> = HashMap::new();
        for &tidx in &bucket.track_indices {
            let alb = tracks[tidx as usize].album.trim();
            let ak = if alb.is_empty() {
                "unknown".to_string()
            } else {
                norm_str(alb)
            };
            by_album.entry(ak).or_default().push(tidx);
        }
        let mut album_lists: Vec<Vec<u32>> = by_album.into_values().collect();
        for list in &mut album_lists {
            rng.shuffle(list);
        }
        rng.shuffle(&mut album_lists);

        let mut picked = Vec::with_capacity(10);
        let mut seen_ids = HashSet::new();
        let mut round = 0usize;
        while picked.len() < 10 {
            let mut added = false;
            for list in &album_lists {
                if picked.len() >= 10 {
                    break;
                }
                if round < list.len() {
                    let tidx = list[round];
                    let tk = track_stat_key(&tracks[tidx as usize]);
                    if seen_ids.insert(tk) {
                        picked.push(tidx);
                        added = true;
                    }
                }
            }
            if !added {
                break;
            }
            round += 1;
        }

        let mut album_names = Vec::new();
        let mut seen_alb_names = HashSet::new();
        for &tidx in &picked {
            let an = tracks[tidx as usize].album.trim();
            if !an.is_empty() && seen_alb_names.insert(norm_str(an)) {
                album_names.push(an.to_string());
            }
        }
        let subtitle = if !album_names.is_empty() {
            let joined = album_names.iter().take(2).cloned().collect::<Vec<_>>().join("》、《");
            format!(
                "精選自《{}》{} • {} 首",
                joined,
                if album_names.len() > 2 { "等專輯" } else { "" },
                picked.len()
            )
        } else {
            format!("每日精選 • {} 首", picked.len())
        };

        out.push(GeneratedMixOutput {
            id: MIX_IDS[m_idx].to_string(),
            name: bucket.name.clone(),
            artist_name: Some(bucket.name),
            subtitle,
            track_indices: picked,
        });
    }
    out
}

pub fn generate_monthly_roop_mixes(
    catalog: &LibraryCatalog,
    signals: &DiscoveryUserSignals,
) -> Vec<GeneratedMixOutput> {
    let tracks = &catalog.track_records;
    let albums = &catalog.payload.albums;
    if tracks.is_empty() {
        return Vec::new();
    }
    let mut rng = SplitMix64::from_seed(signals.seed);
    let (fav_albums, fav_tracks, fav_artists) = build_fav_sets(signals);

    let mut artist_scores: HashMap<String, (String, f64)> = HashMap::new();
    let mut album_scores: HashMap<String, (String, String, f64)> = HashMap::new();
    let mut genre_scores: HashMap<String, f64> = HashMap::new();

    let mut add_artist = |name: &str, pts: f64| {
        let k = norm_str(name);
        if k.is_empty() || is_unknown_artist_label(name) {
            return;
        }
        artist_scores
            .entry(k)
            .and_modify(|e| e.1 += pts)
            .or_insert_with(|| (name.trim().to_string(), pts));
    };
    let mut add_album = |alb: &str, artist: &str, pts: f64| {
        let ka = norm_str(alb);
        if ka.is_empty() {
            return;
        }
        let key = format!("{}___{}", ka, norm_str(artist));
        album_scores
            .entry(key)
            .and_modify(|e| e.2 += pts)
            .or_insert_with(|| (alb.trim().to_string(), artist.trim().to_string(), pts));
    };
    let mut add_genre = |genre: &str, pts: f64| {
        if !genre.trim().is_empty() {
            *genre_scores.entry(genre.to_string()).or_insert(0.0) += pts;
        }
    };

    let mut track_affinity_scores: Vec<f64> = Vec::with_capacity(tracks.len());
    for t in tracks {
        let plays = signals.stats_tracks.get(&track_stat_key(t)).copied().unwrap_or(0.0);
        let is_fav = fav_tracks.contains(&track_fav_key(t));
        let fav_boost = if is_fav { 4.0 } else { 0.0 };
        let w = plays * 3.0 + fav_boost + 0.15;
        add_artist(&t.artist, w);
        add_album(&t.album, &t.artist, w);
        add_genre(&t.genre, plays * 2.0 + fav_boost + 0.1);
        track_affinity_scores.push(plays * 3.0 + if is_fav { 5.0 } else { 0.0 } + rng.next_f64() * 1.5);
    }

    for alb in albums {
        let k1 = if !alb.id.is_empty() {
            alb.id.clone()
        } else {
            format!("{}___{}", alb.title, alb.artist)
        };
        let k2 = format!("{}___{}", alb.title, alb.artist);
        let plays = signals
            .stats_albums
            .get(&k1)
            .or_else(|| signals.stats_albums.get(&k2))
            .copied()
            .unwrap_or(0.0);
        let fav_boost = if is_album_fav(alb, &fav_albums) { 6.0 } else { 0.0 };
        if plays > 0.0 || fav_boost > 0.0 {
            add_artist(&alb.artist, plays * 2.0 + fav_boost);
            add_album(&alb.title, &alb.artist, plays * 3.0 + fav_boost);
        }
    }

    for (idx, h) in signals.history.iter().take(120).enumerate() {
        let recency = if idx < 20 { 3.0 } else if idx < 60 { 2.0 } else { 1.0 };
        add_artist(&h.artist, recency * 2.0);
        add_album(&h.album, &h.artist, recency * 2.0);
        if !h.genre.trim().is_empty() {
            let cg = canonicalize_genre(&h.genre, "", "", &h.title, &h.album, &h.artist, "");
            add_genre(cg, recency * 1.5);
        }
    }
    for art in &fav_artists {
        add_artist(art, 8.0);
    }

    let mut top_artists: Vec<(String, f64)> = artist_scores.into_values().collect();
    top_artists.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut top_albums: Vec<(String, String, f64)> = album_scores.into_values().collect();
    top_albums.sort_by(|a, b| b.2.total_cmp(&a.2));
    let mut top_genres: Vec<(String, f64)> = genre_scores.into_iter().collect();
    top_genres.sort_by(|a, b| b.1.total_cmp(&a.1));

    let mut all_ranked: Vec<u32> = (0..tracks.len() as u32).collect();
    all_ranked.sort_by(|&a, &b| track_affinity_scores[b as usize].total_cmp(&track_affinity_scores[a as usize]));

    let mut all_shuffled: Vec<u32> = (0..tracks.len() as u32).collect();
    rng.shuffle(&mut all_shuffled);

    let rank_subset = |mut indices: Vec<u32>| -> Vec<u32> {
        indices.sort_by(|&a, &b| track_affinity_scores[b as usize].total_cmp(&track_affinity_scores[a as usize]));
        indices
    };

    const MIX_SIZE: usize = 18;
    let mut global_used: HashSet<String> = HashSet::new();
    let pick_tracks = |primary: &[u32], secondary: &[u32], global_used: &mut HashSet<String>| -> Vec<u32> {
        let mut picked = Vec::with_capacity(MIX_SIZE);
        let mut local_seen = HashSet::new();
        let try_add = |pool: &[u32],
                       allow_dup: bool,
                       picked: &mut Vec<u32>,
                       local_seen: &mut HashSet<String>,
                       global_used: &mut HashSet<String>| {
            for &tidx in pool {
                if picked.len() >= MIX_SIZE {
                    break;
                }
                let t = &tracks[tidx as usize];
                let k = if !t.id.is_empty() {
                    t.id.clone()
                } else if !t.path.is_empty() {
                    t.path.clone()
                } else {
                    format!("{}___{}", norm_str(&t.title), norm_str(&t.artist))
                };
                if local_seen.contains(&k) {
                    continue;
                }
                if !allow_dup && global_used.contains(&k) {
                    continue;
                }
                local_seen.insert(k.clone());
                global_used.insert(k);
                picked.push(tidx);
            }
        };
        try_add(primary, false, &mut picked, &mut local_seen, global_used);
        try_add(secondary, false, &mut picked, &mut local_seen, global_used);
        if picked.len() < tracks.len().min(8) {
            try_add(primary, true, &mut picked, &mut local_seen, global_used);
            try_add(secondary, true, &mut picked, &mut local_seen, global_used);
        }
        picked
    };

    let mut out = Vec::with_capacity(10);

    // roopmix_01
    {
        let (sub, prim, sec): (String, Vec<u32>, Vec<u32>) = if let Some((art_name, _)) = top_artists.first() {
            let art_norm = norm_str(art_name);
            let by_art = rank_subset(
                tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| norm_str(&t.artist) == art_norm)
                    .map(|(i, _)| i as u32)
                    .collect(),
            );
            let art_genre = by_art
                .first()
                .map(|&i| tracks[i as usize].genre.as_str())
                .or_else(|| top_genres.first().map(|(g, _)| g.as_str()))
                .unwrap_or("Pop/Rock");
            let mut by_genre: Vec<u32> = tracks
                .iter()
                .enumerate()
                .filter(|(_, t)| t.genre == art_genre)
                .map(|(i, _)| i as u32)
                .collect();
            rng.shuffle(&mut by_genre);
            (format!("{} 與同風格精選", art_name), by_art, by_genre)
        } else {
            ("精選綜合推薦".to_string(), all_ranked.clone(), Vec::new())
        };
        let picked = pick_tracks(&prim, &sec, &mut global_used);
        out.push(GeneratedMixOutput {
            id: "roopmix_01".into(),
            name: "roopmix_01".into(),
            artist_name: None,
            subtitle: sub,
            track_indices: picked,
        });
    }

    // roopmix_02
    {
        let mut prim = Vec::new();
        if let Some((alb_title, alb_art, _)) = top_albums.first() {
            let at_n = norm_str(alb_title);
            let ar_n = norm_str(alb_art);
            for (i, t) in tracks.iter().enumerate() {
                if norm_str(&t.album) == at_n && (ar_n.is_empty() || norm_str(&t.artist) == ar_n) {
                    prim.push(i as u32);
                }
            }
        }
        if let Some((art2, _)) = top_artists.get(1) {
            let a2_n = norm_str(art2);
            let by_art2 = rank_subset(
                tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| norm_str(&t.artist) == a2_n)
                    .map(|(i, _)| i as u32)
                    .collect(),
            );
            prim.extend(by_art2);
        }
        let sub = if let Some((art2, _)) = top_artists.get(1) {
            format!("{} 焦點合輯", art2)
        } else if let Some((alb_title, _, _)) = top_albums.first() {
            format!("{} 延伸精選", alb_title)
        } else {
            "焦點專輯精選".to_string()
        };
        let picked = pick_tracks(&prim, &all_ranked, &mut global_used);
        out.push(GeneratedMixOutput {
            id: "roopmix_02".into(),
            name: "roopmix_02".into(),
            artist_name: None,
            subtitle: sub,
            track_indices: picked,
        });
    }

    // roopmix_03
    {
        let g1 = top_genres.first().map(|(g, _)| g.as_str()).unwrap_or("Pop/Rock");
        let by_g1 = rank_subset(
            tracks
                .iter()
                .enumerate()
                .filter(|(_, t)| t.genre == g1)
                .map(|(i, _)| i as u32)
                .collect(),
        );
        let picked = pick_tracks(&by_g1, &all_shuffled, &mut global_used);
        out.push(GeneratedMixOutput {
            id: "roopmix_03".into(),
            name: "roopmix_03".into(),
            artist_name: None,
            subtitle: format!("{} 精選曲風", g1),
            track_indices: picked,
        });
    }

    // roopmix_04
    {
        let g2 = top_genres
            .get(1)
            .or_else(|| top_genres.first())
            .map(|(g, _)| g.as_str())
            .unwrap_or("Jazz");
        let art3 = top_artists.get(2).map(|(a, _)| a.as_str());
        let mut prim = Vec::new();
        if let Some(a3) = art3 {
            let a3_n = norm_str(a3);
            prim.extend(rank_subset(
                tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| norm_str(&t.artist) == a3_n)
                    .map(|(i, _)| i as u32)
                    .collect(),
            ));
        }
        prim.extend(rank_subset(
            tracks
                .iter()
                .enumerate()
                .filter(|(_, t)| t.genre == g2)
                .map(|(i, _)| i as u32)
                .collect(),
        ));
        let sub = match art3 {
            Some(a3) => format!("{} • {}", a3, g2),
            None => format!("{} 精選曲風", g2),
        };
        let picked = pick_tracks(&prim, &all_shuffled, &mut global_used);
        out.push(GeneratedMixOutput {
            id: "roopmix_04".into(),
            name: "roopmix_04".into(),
            artist_name: None,
            subtitle: sub,
            track_indices: picked,
        });
    }

    // roopmix_05
    {
        let fav_and_hires = rank_subset(
            tracks
                .iter()
                .enumerate()
                .filter(|(_, t)| {
                    t.is_tidal || t.bits_per_sample >= 24 || t.sample_rate > 48_000 || fav_tracks.contains(&track_fav_key(t))
                })
                .map(|(i, _)| i as u32)
                .collect(),
        );
        let picked = pick_tracks(&fav_and_hires, &all_shuffled, &mut global_used);
        out.push(GeneratedMixOutput {
            id: "roopmix_05".into(),
            name: "roopmix_05".into(),
            artist_name: None,
            subtitle: "發燒與收藏精選".to_string(),
            track_indices: picked,
        });
    }

    // roopmix_06: Top #4 Artist + same-genre companions
    {
        let (sub, prim, sec): (String, Vec<u32>, Vec<u32>) = if let Some((art_name, _)) = top_artists.get(3) {
            let art_norm = norm_str(art_name);
            let by_art = rank_subset(
                tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| norm_str(&t.artist) == art_norm)
                    .map(|(i, _)| i as u32)
                    .collect(),
            );
            let art_genre = by_art
                .first()
                .map(|&i| tracks[i as usize].genre.as_str())
                .or_else(|| top_genres.get(2).map(|(g, _)| g.as_str()))
                .or_else(|| top_genres.first().map(|(g, _)| g.as_str()))
                .unwrap_or("Pop/Rock");
            let mut by_genre: Vec<u32> = tracks
                .iter()
                .enumerate()
                .filter(|(_, t)| t.genre == art_genre)
                .map(|(i, _)| i as u32)
                .collect();
            rng.shuffle(&mut by_genre);
            (format!("{} 與同風格精選", art_name), by_art, by_genre)
        } else {
            ("深度曲庫精選".to_string(), all_shuffled.clone(), all_ranked.clone())
        };
        let picked = pick_tracks(&prim, &sec, &mut global_used);
        out.push(GeneratedMixOutput {
            id: "roopmix_06".into(),
            name: "roopmix_06".into(),
            artist_name: None,
            subtitle: sub,
            track_indices: picked,
        });
    }

    // roopmix_07: Top #2 Album / #5 Artist mix
    {
        let mut prim = Vec::new();
        if let Some((alb_title, alb_art, _)) = top_albums.get(1) {
            let at_n = norm_str(alb_title);
            let ar_n = norm_str(alb_art);
            for (i, t) in tracks.iter().enumerate() {
                if norm_str(&t.album) == at_n && (ar_n.is_empty() || norm_str(&t.artist) == ar_n) {
                    prim.push(i as u32);
                }
            }
        }
        if let Some((art5, _)) = top_artists.get(4) {
            let a5_n = norm_str(art5);
            let by_art5 = rank_subset(
                tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| norm_str(&t.artist) == a5_n)
                    .map(|(i, _)| i as u32)
                    .collect(),
            );
            prim.extend(by_art5);
        }
        let sub = if let Some((art5, _)) = top_artists.get(4) {
            format!("{} 焦點合輯", art5)
        } else if let Some((alb_title, _, _)) = top_albums.get(1) {
            format!("{} 延伸精選", alb_title)
        } else {
            "經典專輯精選".to_string()
        };
        let picked = pick_tracks(&prim, &all_shuffled, &mut global_used);
        out.push(GeneratedMixOutput {
            id: "roopmix_07".into(),
            name: "roopmix_07".into(),
            artist_name: None,
            subtitle: sub,
            track_indices: picked,
        });
    }

    // roopmix_08: Top #3 Genre mix
    {
        let g3 = top_genres.get(2).map(|(g, _)| g.as_str());
        let (sub, prim) = if let Some(g) = g3 {
            let by_g3 = rank_subset(
                tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.genre == g)
                    .map(|(i, _)| i as u32)
                    .collect(),
            );
            (format!("{} 精選曲風", g), by_g3)
        } else {
            ("多元曲風精選".to_string(), all_shuffled.clone())
        };
        let picked = pick_tracks(&prim, &all_shuffled, &mut global_used);
        out.push(GeneratedMixOutput {
            id: "roopmix_08".into(),
            name: "roopmix_08".into(),
            artist_name: None,
            subtitle: sub,
            track_indices: picked,
        });
    }

    // roopmix_09: Unplayed / Deep Cuts discovery
    {
        let mut unplayed: Vec<u32> = tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| signals.stats_tracks.get(&track_stat_key(t)).copied().unwrap_or(0.0) <= 0.0)
            .map(|(i, _)| i as u32)
            .collect();
        rng.shuffle(&mut unplayed);
        let picked = pick_tracks(&unplayed, &all_shuffled, &mut global_used);
        out.push(GeneratedMixOutput {
            id: "roopmix_09".into(),
            name: "roopmix_09".into(),
            artist_name: None,
            subtitle: "未播遺珠精選".to_string(),
            track_indices: picked,
        });
    }

    // roopmix_10: Late-night / Acoustic / Vocal / Jazz / Classical discovery blend
    {
        let mut late_night: Vec<u32> = tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                let g = t.genre.to_ascii_lowercase();
                g.contains("jazz")
                    || g.contains("classical")
                    || g.contains("vocal")
                    || g.contains("acoustic")
                    || g.contains("ambient")
                    || g.contains("easy")
                    || g.contains("blues")
            })
            .map(|(i, _)| i as u32)
            .collect();
        rng.shuffle(&mut late_night);
        let picked = pick_tracks(&late_night, &all_shuffled, &mut global_used);
        out.push(GeneratedMixOutput {
            id: "roopmix_10".into(),
            name: "roopmix_10".into(),
            artist_name: None,
            subtitle: "深夜探索精選".to_string(),
            track_indices: picked,
        });
    }

    out
}

pub fn generate_daily_recommended_albums(
    catalog: &LibraryCatalog,
    signals: &DiscoveryUserSignals,
    limit: usize,
) -> Vec<u32> {
    let albums = &catalog.payload.albums;
    if albums.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut rng = SplitMix64::from_seed(signals.seed);

    let mut recent_genres = HashSet::new();
    let mut recent_artists = HashSet::new();
    let mut recent_albums = HashSet::new();
    for h in signals.history.iter().take(30) {
        let g = norm_str(&h.genre);
        if !g.is_empty() && g != "various" {
            recent_genres.insert(g);
        }
        if !h.artist.trim().is_empty() && !is_unknown_artist_label(&h.artist) {
            recent_artists.insert(norm_str(&h.artist));
        }
        if !h.album.trim().is_empty() {
            recent_albums.insert(norm_str(&h.album));
        }
    }

    let mut scored: Vec<(f64, u32)> = albums
        .iter()
        .enumerate()
        .map(|(idx, alb)| {
            let mut score = 10.0;
            if recent_genres.contains(&norm_str(&alb.genre)) {
                score += 50.0;
            }
            if recent_artists.contains(&norm_str(&alb.artist)) {
                score += 40.0;
            }
            if recent_albums.contains(&norm_str(&alb.title)) {
                score += 20.0;
            }
            if alb.is_lossless {
                score += 10.0;
            }
            score += rng.next_f64() * 60.0;
            (score, idx as u32)
        })
        .collect();

    let take_n = limit.min(scored.len());
    if scored.len() > take_n {
        scored.select_nth_unstable_by(take_n - 1, |a, b| b.0.total_cmp(&a.0));
        scored.truncate(take_n);
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.into_iter().map(|(_, idx)| idx).collect()
}

pub fn compute_discover_artists(
    catalog: &LibraryCatalog,
    signals: &DiscoveryUserSignals,
    limit: usize,
) -> DiscoverArtistsOutput {
    let tracks = &catalog.track_records;
    let albums = &catalog.payload.albums;
    let artists = &catalog.payload.artists;

    let mut track_by_key: HashMap<String, (&str, &str)> = HashMap::with_capacity(tracks.len());
    let mut track_by_path: HashMap<&str, (&str, &str)> = HashMap::with_capacity(tracks.len());
    for t in tracks {
        let k = track_stat_key(t);
        track_by_key.insert(k, (t.artist.as_str(), t.genre.as_str()));
        if !t.path.is_empty() {
            track_by_path.insert(t.path.as_str(), (t.artist.as_str(), t.genre.as_str()));
        }
    }
    let mut album_by_id: HashMap<String, (&str, &str)> = HashMap::with_capacity(albums.len());
    for alb in albums {
        let k = if !alb.id.is_empty() {
            alb.id.clone()
        } else {
            format!("{}___{}", alb.title, alb.artist)
        };
        album_by_id.insert(k, (alb.artist.as_str(), alb.genre.as_str()));
        album_by_id
            .entry(format!("{}___{}", alb.title, alb.artist))
            .or_insert((alb.artist.as_str(), alb.genre.as_str()));
    }

    let mut artist_score: HashMap<String, (String, f64)> = HashMap::new();
    let mut genre_score: HashMap<String, f64> = HashMap::new();

    let mut add_artist = |name: &str, w: f64| {
        if name.trim().is_empty() || is_unknown_artist_label(name) {
            return;
        }
        let norm = norm_str(name);
        artist_score
            .entry(norm)
            .and_modify(|e| e.1 += w)
            .or_insert_with(|| (name.trim().to_string(), w));
    };
    let mut add_genre = |g: &str, w: f64, title: &str, album: &str, artist: &str| {
        let cg = canonicalize_genre(g, "", "", title, album, artist, "");
        if !cg.is_empty() && cg != "Various" && cg != "Unknown" {
            *genre_score.entry(cg.to_string()).or_insert(0.0) += w;
        }
    };

    for h in &signals.history {
        add_artist(&h.artist, 3.0);
        let found = (!h.file_path.is_empty())
            .then(|| track_by_path.get(h.file_path.as_str()).copied())
            .flatten()
            .or_else(|| (!h.id.is_empty()).then(|| track_by_key.get(&h.id).copied()).flatten())
            .or_else(|| track_by_key.get(&format!("{}___{}", h.title, h.artist)).copied());
        if let Some((_, g)) = found {
            add_genre(g, 3.0, &h.title, &h.album, &h.artist);
        } else {
            add_genre(&h.genre, 3.0, &h.title, &h.album, &h.artist);
        }
    }

    for alb in signals.recent_albums.iter().take(10) {
        add_artist(&alb.artist, 2.0);
        add_genre(&alb.genre, 2.0, &alb.title, &alb.title, &alb.artist);
    }

    for (k, &cnt) in &signals.stats_tracks {
        if let Some(&(art, g)) = track_by_key.get(k) {
            add_artist(art, cnt);
            add_genre(g, cnt, "", "", art);
        } else if let Some((_, art)) = k.split_once("___") {
            add_artist(art, cnt);
        }
    }
    for (k, &cnt) in &signals.stats_albums {
        if let Some(&(art, g)) = album_by_id.get(k) {
            add_artist(art, cnt);
            add_genre(g, cnt, "", "", art);
        }
    }

    let mut top_artists_scored: Vec<(String, f64)> = artist_score.into_values().collect();
    top_artists_scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    let top_artists: Vec<String> = top_artists_scored.into_iter().map(|(n, _)| n).collect();

    let mut top_genres_scored: Vec<(String, f64)> = genre_score.into_iter().collect();
    top_genres_scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    let top_genres: Vec<String> = top_genres_scored.into_iter().map(|(g, _)| g).collect();

    let seed_names: Vec<String> = top_artists.iter().take(6).map(|n| norm_str(n)).collect();
    let exclude_norm: HashSet<String> = seed_names.iter().cloned().collect();

    let mut artist_idx_by_norm: HashMap<String, usize> = HashMap::with_capacity(artists.len());
    for (idx, a) in artists.iter().enumerate() {
        let n = norm_str(&a.name);
        if !n.is_empty() {
            artist_idx_by_norm.entry(n).or_insert(idx);
        }
    }

    let mut seed_genres: HashSet<String> = top_genres.iter().take(4).cloned().collect();
    for sn in &seed_names {
        if let Some(&a_idx) = artist_idx_by_norm.get(sn) {
            for &tidx in &artists[a_idx].track_indices {
                let g = &tracks[tidx as usize].genre;
                if !g.is_empty() && g != "Various" && g != "Unknown" {
                    seed_genres.insert(g.clone());
                }
            }
        }
    }

    let mut scored_related: Vec<(f64, u32)> = Vec::new();
    for (idx, art) in artists.iter().enumerate() {
        let n = norm_str(&art.name);
        if n.is_empty() || exclude_norm.contains(&n) || is_unknown_artist_label(&art.name) {
            continue;
        }
        let mut score = 0.0;
        let mut counted: HashSet<&str> = HashSet::new();
        for &tidx in &art.track_indices {
            let g = tracks[tidx as usize].genre.as_str();
            if !g.is_empty() && seed_genres.contains(g) && counted.insert(g) {
                score += 5.0;
            }
        }
        if score > 0.0 {
            score += (art.albums.len() as f64) * 0.1;
            scored_related.push((score, idx as u32));
        }
    }
    scored_related.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut local_artist_indices: Vec<u32> = scored_related
        .into_iter()
        .take(limit)
        .map(|(_, idx)| idx)
        .collect();
    if local_artist_indices.len() < limit {
        for seed in &top_artists {
            if local_artist_indices.len() >= limit {
                break;
            }
            if let Some(&a_idx) = artist_idx_by_norm.get(&norm_str(seed)) {
                let idx_u32 = a_idx as u32;
                if !local_artist_indices.contains(&idx_u32) {
                    local_artist_indices.push(idx_u32);
                }
            }
        }
    }
    if local_artist_indices.is_empty() {
        let mut fallback: Vec<(usize, u32)> = artists
            .iter()
            .enumerate()
            .filter(|(_, a)| !is_unknown_artist_label(&a.name))
            .map(|(i, a)| (a.albums.len(), i as u32))
            .collect();
        fallback.sort_by(|a, b| b.0.cmp(&a.0));
        local_artist_indices = fallback.into_iter().take(limit).map(|(_, i)| i).collect();
    }

    DiscoverArtistsOutput {
        top_artists: top_artists.into_iter().take(6).collect(),
        top_genres: top_genres.into_iter().take(4).collect(),
        seed_names,
        local_artist_indices,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_discovery_engines_generate_expected_outputs() {
        let mut tracks = vec![
            TrackRecord::from_json_value(&json!({
                "id": "t1", "filePath": r"D:\M\A1\01.flac", "title": "Song 1",
                "artist": "Miles Davis", "album": "Kind of Blue", "genre": "Jazz", "year": 1959, "duration": 240.0
            })),
            TrackRecord::from_json_value(&json!({
                "id": "t2", "filePath": r"D:\M\A2\01.flac", "title": "Song 2",
                "artist": "Bill Evans", "album": "Waltz for Debby", "genre": "Jazz", "year": 1961, "duration": 260.0
            })),
            TrackRecord::from_json_value(&json!({
                "id": "t3", "filePath": r"D:\M\A3\01.flac", "title": "Song 3",
                "artist": "John Coltrane", "album": "Blue Train", "genre": "Jazz", "year": 1957, "duration": 300.0
            })),
            TrackRecord::from_json_value(&json!({
                "id": "t4", "filePath": r"D:\M\A4\01.flac", "title": "Song 4",
                "artist": "Chet Baker", "album": "Chet", "genre": "Jazz", "year": 1959, "duration": 210.0,
                "bitsPerSample": 24, "sampleRate": 96000
            })),
        ];
        let catalog = LibraryCatalog::build_from_tracks(&mut tracks);
        let mut stats_tracks = HashMap::new();
        stats_tracks.insert("t1".to_string(), 5.0);
        let signals = DiscoveryUserSignals {
            history: vec![DiscoveryHistoryItem {
                id: "t1".into(),
                title: "Song 1".into(),
                artist: "Miles Davis".into(),
                album: "Kind of Blue".into(),
                genre: "Jazz".into(),
                ..Default::default()
            }],
            stats_tracks,
            seed: Some(42),
            ..Default::default()
        };

        let pools = compute_under_explored_pools(&catalog, &signals);
        assert_eq!(pools.albums.len(), 4);
        assert_eq!(pools.tracks.len(), 4);
        // Unplayed albums should beat heavily played Kind of Blue (5 plays -> -17 base vs +6 unplayed)
        assert_ne!(
            catalog.payload.albums[pools.albums[0].album_index as usize].title,
            "Kind of Blue"
        );

        let daily_mixes = generate_daily_artist_mixes(&catalog, &signals);
        assert_eq!(daily_mixes.len(), 3);

        let roop_mixes = generate_monthly_roop_mixes(&catalog, &signals);
        assert_eq!(roop_mixes.len(), 10);
        assert!(roop_mixes.iter().all(|m| !m.track_indices.is_empty()));

        let daily_recs = generate_daily_recommended_albums(&catalog, &signals, 5);
        assert_eq!(daily_recs.len(), 4);

        let discover = compute_discover_artists(&catalog, &signals, 10);
        assert_eq!(discover.top_artists.first().map(String::as_str), Some("Miles Davis"));
        assert!(!discover.local_artist_indices.is_empty());
    }
}
