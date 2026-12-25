use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use serde::{Deserialize, Serialize};
use crate::analytics::{artist_keys_match, normalize_song_key, SongMatchHit, SongMatchQuery};
use crate::credits::{canonical_album_key, person_match_key};
use crate::db::TrackRecord;
use crate::han_fold::search_key;
use crate::han_traditional::name_sort_key;
use crate::links::{
    daily_order, edition_key, genre_ignores_language, is_same_artist, is_unnamed_album, AlbumLanguage, LanguageFit,
    TitleScripts,
};
use crate::genre::{canonicalize_genre, get_roon_genre_zh_name, CANONICAL_GENRES, UNCLASSIFIED};
use crate::playlist::{build_unmatched_m3u_entry, normalize_track_path_key, parse_m3u_text, ResolvedM3uEntry};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogAlbum {
    pub id: String,
    pub is_tidal: bool,
    pub tidal_id: Option<String>,
    pub audio_quality: Option<String>,
    pub title: String,
    pub artist: String,
    pub year: Option<u32>,
    pub genre: String,
    pub cover: Option<String>,
    pub is_lossless: bool,
    pub format_name: String,
    pub sample_rate: u32,
    pub bits_per_sample: u32,
    pub added_at: u64,
    pub track_indices: Vec<u32>,
    pub title_rank: u32,
    pub is_hires: bool,
    pub is_flac: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogArtist {
    pub name: String,
    pub albums: Vec<String>,
    pub track_indices: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogGenreBuckets {
    pub genre_list: Vec<String>,
    pub tracks_by_genre: Vec<Vec<u32>>,
    pub albums_by_genre: Vec<Vec<u32>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogAlbumOrders {
    pub added: Vec<u32>,
    pub title: Vec<u32>,
    pub artist: Vec<u32>,
    pub year: Vec<u32>,
    pub tracks: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogTrackOrders {
    pub default: Vec<u32>,
    pub title: Vec<u32>,
    pub artist: Vec<u32>,
    pub duration: Vec<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogStats {
    pub total_albums: usize,
    pub total_tracks: usize,
    pub total_artists: usize,
    pub hires_track_count: usize,
    pub non_empty_genre_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPayload {
    pub albums: Vec<CatalogAlbum>,
    pub artists: Vec<CatalogArtist>,
    pub genres: Vec<String>,
    pub genre_buckets: CatalogGenreBuckets,
    pub album_orders: CatalogAlbumOrders,
    pub track_orders: CatalogTrackOrders,
    pub stats: CatalogStats,
}

#[derive(Debug, Clone)]
struct AlbumSearchMeta {
    title_lower: String,
    artist_lower: String,
    title_search: String,
    artist_search: String,
    genre_lower: String,
    genre_search: String,
    is_hires: bool,
    is_flac: bool,
    is_tidal: bool,
}

#[derive(Debug, Clone)]
struct AlbumSimilarityMeta {
    is_dsd: bool,
    is_hires: bool,
    is_various: bool,
    is_compilation: bool,
    language: AlbumLanguage,
    edition: String,
    artist_key: String,
    recordings: HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecommendedAlbumHit {
    pub album_index: u32,
    pub score: i32,
    pub shared: usize,
    pub reason_label: String,
    pub reason_detail: String,
}

/// What `recommend_similar_albums_with` knows besides the catalog itself.
#[derive(Debug, Clone, Default)]
pub struct RecommendContext {
    /// From `shared_people_signals`.
    pub shared_people: HashMap<usize, Vec<(i32, String)>>,
    pub same_label: HashSet<usize>,
    pub label_name: String,
    /// Every name of the source artist, from `LibraryDatabase::artist_names`.
    pub own_names: HashSet<String>,
    /// Albums that another list on the same page already shows.
    pub shown_elsewhere: HashSet<usize>,
    /// Changes once a day, so that equally good albums take turns.
    pub day: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackSearchHit {
    pub index: u32,
    /// 只有「因作曲家相符」而命中時才有值
    pub composer: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackSearchResult {
    pub total: usize,
    pub hits: Vec<TrackSearchHit>,
}

#[derive(Debug, Clone)]
struct SongMatchIndexItem {
    track_index: u32,
    album_index: u32,
    album_track_count: usize,
}

#[derive(Debug, Clone)]
pub struct LibraryCatalog {
    pub payload: CatalogPayload,
    pub track_records: Vec<TrackRecord>,
    pub track_to_album_index: Vec<u32>,
    album_meta: Vec<AlbumSearchMeta>,
    album_sim_meta: Vec<AlbumSimilarityMeta>,
    song_key_to_albums: HashMap<String, Vec<u32>>,
    song_match_index: HashMap<String, Vec<SongMatchIndexItem>>,
    path_to_track_index: HashMap<String, u32>,
    filename_to_track_indices: HashMap<String, Vec<u32>>,
}

#[inline]
pub fn is_unknown_artist_label(raw: &str) -> bool {
    let s = raw.trim().to_lowercase();
    matches!(
        s.as_str(),
        "" | "unknown"
            | "unknown artist"
            | "unknown artists"
            | "unknown album"
            | "未知藝術家"
            | "未知演出者"
            | "未知歌手"
            | "未知"
            | "undefined"
            | "null"
    )
}

#[inline]
fn normalize_ms_timestamp(raw: u64) -> u64 {
    if raw > 0 && raw < 1_000_000_000_000 {
        raw.saturating_mul(1000)
    } else {
        raw
    }
}

fn is_disc_keyword_prefix(s: &str) -> Option<&str> {
    let lower = s.to_ascii_lowercase();
    for kw in ["disc", "disk", "part", "sacd", "cd", "pt", "lp"] {
        if lower.starts_with(kw) {
            return Some(&s[kw.len()..]);
        }
    }
    None
}

fn is_pure_disc_subfolder(leaf: &str) -> bool {
    let t = leaf.trim();
    if let Some(rest) = is_disc_keyword_prefix(t) {
        let rest_trimmed = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '.' || c == '_' || c == '-');
        return !rest_trimmed.is_empty() && rest_trimmed.chars().all(|c| c.is_ascii_digit());
    }
    let lower = t.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("side") {
        let rest_trimmed = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '.' || c == '_' || c == '-');
        if rest_trimmed.len() == 1 {
            let ch = rest_trimmed.chars().next().unwrap_or('\0');
            return matches!(ch, 'a'..='d' | '0'..='9');
        }
    }
    false
}

#[inline]
fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    haystack
        .as_bytes()
        .get(..prefix.len())
        .map_or(false, |head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn strip_trailing_disc_suffix(leaf: &str) -> String {
    let mut cur = leaf.to_string();
    loop {
        let trimmed_end = cur.trim_end_matches(|c: char| c.is_ascii_whitespace() || c == '.' || c == '_' || c == '-');
        let mut s = trimmed_end;
        while s.ends_with(')') || s.ends_with(']') {
            s = &s[..s.len() - 1];
        }
        let without_digits = s.trim_end_matches(|c: char| c.is_ascii_digit());
        if without_digits.len() == s.len() {
            break;
        }
        let before_num = without_digits.trim_end_matches(|c: char| c.is_ascii_whitespace() || c == '.' || c == '_' || c == '-');
        let before_lower = before_num.to_ascii_lowercase();
        let mut matched_kw_start: Option<usize> = None;
        for kw in ["disc", "disk", "part", "sacd", "cd", "pt", "lp"] {
            if before_lower.ends_with(kw) {
                let candidate_start = before_num.len() - kw.len();
                let prefix = &before_num[..candidate_start];
                if let Some(last_ch) = prefix.chars().last() {
                    if last_ch.is_ascii_whitespace()
                        || matches!(last_ch, '.' | '_' | '-' | '(' | '[')
                    {
                        matched_kw_start = Some(candidate_start);
                        break;
                    }
                }
            }
        }
        let Some(kw_start) = matched_kw_start else {
            break;
        };
        let cut = before_num[..kw_start].trim_end_matches(|c: char| {
            c.is_ascii_whitespace() || matches!(c, '.' | '_' | '-' | '(' | '[')
        });
        if cut.is_empty() || cut.len() >= cur.len() {
            break;
        }
        cur = cut.to_string();
    }
    cur.trim_end_matches(|c: char| c.is_ascii_whitespace() || c == '.' || c == '_' || c == '-').to_string()
}

pub fn local_track_album_dir(raw_path: &str) -> String {
    let raw = raw_path.trim();
    if raw.is_empty()
        || starts_with_ignore_ascii_case(raw, "tidal://")
        || starts_with_ignore_ascii_case(raw, "http://")
        || starts_with_ignore_ascii_case(raw, "https://")
    {
        return String::new();
    }
    let norm = raw.replace('\\', "/");
    let Some(slash_idx) = norm.rfind('/') else {
        return String::new();
    };
    if slash_idx == 0 {
        return String::new();
    }
    let mut dir = norm[..slash_idx].trim_end_matches('/').to_string();
    if let Some(leaf_idx) = dir.rfind('/') {
        if leaf_idx > 0 {
            let leaf = dir[leaf_idx + 1..].trim();
            if is_pure_disc_subfolder(leaf) {
                dir = dir[..leaf_idx].trim_end_matches('/').to_string();
            } else {
                let stripped = strip_trailing_disc_suffix(leaf);
                if !stripped.is_empty() && stripped.len() < leaf.len() {
                    dir = format!("{}/{}", &dir[..leaf_idx], stripped);
                }
            }
        }
    }
    dir.to_lowercase()
}

fn split_artist_tokens(raw: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let bytes = raw.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = raw[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        if matches!(ch, ',' | ';' | '/') {
            let tok = raw[start..i].trim();
            if !tok.is_empty() {
                tokens.push(tok);
            }
            i += ch_len;
            start = i;
            continue;
        }
        // Check ASCII word boundary before "feat" / "ft"
        if ch.is_ascii_alphabetic() {
            let prev_is_space = i > start && bytes[i - 1].is_ascii_whitespace();
            if prev_is_space {
                let rest = &raw[i..];
                let rest_bytes = rest.as_bytes();
                let matched_len = if starts_with_ignore_ascii_case(rest, "feat.") {
                    Some(5)
                } else if starts_with_ignore_ascii_case(rest, "feat")
                    && !matches!(rest_bytes.get(4), Some(b) if b.is_ascii_alphanumeric() || *b == b'_')
                {
                    Some(4)
                } else if starts_with_ignore_ascii_case(rest, "ft.") {
                    Some(3)
                } else if starts_with_ignore_ascii_case(rest, "ft")
                    && !matches!(rest_bytes.get(2), Some(b) if b.is_ascii_alphanumeric() || *b == b'_')
                {
                    Some(2)
                } else {
                    None
                };
                if let Some(mlen) = matched_len {
                    let tok = raw[start..i].trim();
                    if !tok.is_empty() {
                        tokens.push(tok);
                    }
                    i += mlen;
                    start = i;
                    continue;
                }
            }
        }
        i += ch_len;
    }
    let tail = raw[start..].trim();
    if !tail.is_empty() {
        tokens.push(tail);
    }
    tokens
}

fn resolve_merged_album_artist(track_indices: &[u32], tracks: &[TrackRecord], fallback: &str) -> String {
    if track_indices.is_empty() {
        return if fallback.trim().is_empty() {
            "Unknown Artist".to_string()
        } else {
            fallback.to_string()
        };
    }

    // 1. Prefer explicit album_artist tags when distinct from per-track artist
    let mut explicit_aa_votes: HashMap<String, (String, usize)> = HashMap::new();
    let mut has_distinct_album_artist = false;
    for &idx in track_indices {
        let tr = &tracks[idx as usize];
        let aa = tr.album_artist.trim();
        let ar = tr.artist.trim();
        if !aa.is_empty() && !is_unknown_artist_label(aa) {
            if !ar.is_empty() && !aa.eq_ignore_ascii_case(ar) && aa.to_lowercase() != ar.to_lowercase() {
                has_distinct_album_artist = true;
            }
            let key = aa.to_lowercase();
            explicit_aa_votes
                .entry(key)
                .and_modify(|e| e.1 += 1)
                .or_insert_with(|| (aa.to_string(), 1));
        }
    }
    if has_distinct_album_artist && !explicit_aa_votes.is_empty() {
        if let Some((_, (label, _))) = explicit_aa_votes.into_iter().max_by_key(|(_, (_, c))| *c) {
            return label;
        }
    }

    // 2. If all non-unknown track artists are identical, keep it as-is
    let mut full_artist_map: HashMap<String, (String, usize)> = HashMap::new();
    for &idx in track_indices {
        let ar = tracks[idx as usize].artist.trim();
        if !ar.is_empty() && !is_unknown_artist_label(ar) {
            let key = ar.to_lowercase();
            full_artist_map
                .entry(key)
                .and_modify(|e| e.1 += 1)
                .or_insert_with(|| (ar.to_string(), 1));
        }
    }
    if full_artist_map.len() == 1 {
        if let Some((label, _)) = full_artist_map.values().next() {
            return label.clone();
        }
    }

    // 3. Multiple per-track artists: pick shared primary artist present in >= 60% of tracks
    if full_artist_map.len() > 1 {
        let mut token_votes: HashMap<String, (String, usize, usize)> = HashMap::new();
        let mut non_empty_tracks = 0usize;
        for &idx in track_indices {
            let ar = tracks[idx as usize].artist.trim();
            if ar.is_empty() || is_unknown_artist_label(ar) {
                continue;
            }
            non_empty_tracks += 1;
            let mut seen_in_track = HashSet::new();
            for (pos, part) in split_artist_tokens(ar).into_iter().enumerate() {
                let k = part.to_lowercase();
                if !seen_in_track.insert(k.clone()) {
                    continue;
                }
                token_votes
                    .entry(k)
                    .and_modify(|e| {
                        e.1 += 1;
                        if pos == 0 {
                            e.2 += 1;
                        }
                    })
                    .or_insert_with(|| (part.to_string(), 1, if pos == 0 { 1 } else { 0 }));
            }
        }
        if non_empty_tracks > 0 {
            let threshold = (non_empty_tracks * 6 + 9) / 10; // ceil(n * 0.6)
            if let Some((_, (label, _, _))) = token_votes
                .into_iter()
                .filter(|(_, (_, cnt, _))| *cnt >= threshold)
                .max_by_key(|(_, (_, cnt, lead))| (*cnt, *lead))
            {
                return label;
            }
            return "Various Artists".to_string();
        }
    }

    if fallback.trim().is_empty() {
        "Unknown Artist".to_string()
    } else {
        fallback.to_string()
    }
}

fn album_is_flac(first_track_path: &str, format_name: &str) -> bool {
    let p_lower = first_track_path.trim().to_ascii_lowercase();
    if p_lower.starts_with("tidal_") || p_lower.contains("tidal") {
        return true;
    }
    let no_query = p_lower.split(['?', '#']).next().unwrap_or(&p_lower);
    if let Some((_, ext)) = no_query.rsplit_once('.') {
        return ext == "flac";
    }
    format_name.trim().eq_ignore_ascii_case("flac")
}

#[inline]
fn compare_ci_then_exact(a: &str, a_lower: &str, b: &str, b_lower: &str) -> std::cmp::Ordering {
    a_lower.cmp(b_lower).then_with(|| a.cmp(b))
}

fn contains_ascii_phrase(haystack_lower: &str, phrase: &str) -> bool {
    if phrase.is_empty() {
        return false;
    }
    let bytes = haystack_lower.as_bytes();
    let p_bytes = phrase.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = haystack_lower[start..].find(phrase) {
        let abs = start + rel;
        let left_ok = abs == 0
            || !bytes[abs - 1].is_ascii_alphanumeric() && bytes[abs - 1] != b'_';
        let right_idx = abs + p_bytes.len();
        let right_ok = right_idx >= bytes.len()
            || !bytes[right_idx].is_ascii_alphanumeric() && bytes[right_idx] != b'_';
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
        while start < bytes.len() && !haystack_lower.is_char_boundary(start) {
            start += 1;
        }
        if start >= bytes.len() {
            break;
        }
    }
    false
}

#[inline]
fn is_various_artists_lower(artist_lower: &str) -> bool {
    contains_ascii_phrase(artist_lower, "various artists")
        || contains_ascii_phrase(artist_lower, "various artist")
        || matches!(artist_lower.trim(), "various" | "va" | "v.a." | "群星" | "合輯")
}

fn is_compilation_album_meta(title_lower: &str, artist_lower: &str) -> bool {
    if is_various_artists_lower(artist_lower) {
        return true;
    }
    for kw in [
        "best of",
        "greatest hits",
        "the very best",
        "ultimate collection",
        "compilation",
        "anthology",
        "box set",
        "boxset",
        "collection",
        "recording sessions",
    ] {
        if contains_ascii_phrase(title_lower, kw) {
            return true;
        }
    }
    title_lower.contains("合輯")
        || title_lower.contains("精選")
        || title_lower.contains("全集")
        || title_lower.contains("全輯")
}

fn is_genre_affinity_neighbor(src_genre: &str, cand_genre: &str) -> bool {
    let neighbors: &[&str] = match src_genre {
        "Jazz" => &["Blues", "R&B", "Vocal", "Easy Listening", "Stage & Screen", "Latin"],
        "Blues" => &["Jazz", "Pop/Rock", "R&B", "Folk", "Country"],
        "Classical" => &["Stage & Screen", "New Age", "Vocal", "Easy Listening", "Avant-Garde"],
        "Stage & Screen" => &["Classical", "New Age", "Electronic", "Vocal", "Pop/Rock"],
        "Electronic" => &["New Age", "Pop/Rock", "Stage & Screen", "Avant-Garde", "Rap"],
        "New Age" => &["Electronic", "Classical", "Easy Listening", "Stage & Screen", "International"],
        "Pop/Rock" => &["Blues", "Folk", "Vocal", "R&B", "Electronic", "Country"],
        "Folk" => &["Country", "Blues", "Vocal", "Pop/Rock", "International"],
        "Country" => &["Folk", "Blues", "Pop/Rock"],
        "Vocal" => &["Jazz", "Pop/Rock", "Easy Listening", "R&B", "Classical"],
        "R&B" => &["Jazz", "Pop/Rock", "Blues", "Rap", "Vocal"],
        "Rap" => &["R&B", "Electronic", "Pop/Rock"],
        "International" => &["Folk", "Latin", "New Age", "Vocal", "Reggae"],
        "Latin" => &["Jazz", "International", "Pop/Rock", "Vocal"],
        "Easy Listening" => &["Vocal", "Jazz", "New Age", "Classical"],
        "Holiday" => &["Vocal", "Classical", "Easy Listening", "Pop/Rock"],
        "Children's" => &["Stage & Screen", "Pop/Rock", "Folk"],
        "Avant-Garde" => &["Classical", "Jazz", "Electronic"],
        "Religious" => &["Classical", "Vocal", "R&B"],
        "Reggae" => &["R&B", "International", "Pop/Rock"],
        "Comedy/Spoken" => &["Stage & Screen"],
        _ => &[],
    };
    neighbors.iter().any(|g| g.eq_ignore_ascii_case(cand_genre))
}

#[inline]
fn genre_era_tolerance(src_genre: &str) -> u32 {
    match src_genre {
        "Rap" => 8,
        "Electronic" => 10,
        "Jazz" | "Blues" | "Folk" | "Vocal" => 25,
        "Easy Listening" => 30,
        "Stage & Screen" => 40,
        "Classical" => 60,
        _ => 15,
    }
}

impl LibraryCatalog {
    pub(crate) fn album_language(&self, album: usize) -> AlbumLanguage {
        self.album_sim_meta[album].language
    }

    pub(crate) fn is_various_artists(&self, album: usize) -> bool {
        self.album_sim_meta[album].is_various
    }

    /// Build complete normalized albums, artists, canonical genres, pre-sorted index permutations,
    /// and search structures from `tracks`, mutating `tracks` in place so their genres reflect
    /// canonicalized Roon genres and album majority votes.
    pub fn build_from_tracks(tracks: &mut [TrackRecord]) -> Self {
        let mut album_map: HashMap<String, usize> = HashMap::new();
        let mut albums: Vec<CatalogAlbum> = Vec::new();
        let mut artist_map: HashMap<String, usize> = HashMap::new();
        let mut artists_acc: Vec<(String, BTreeSet<String>, Vec<u32>)> = Vec::new();
        let mut genre_set: HashSet<String> = HashSet::new();

        for g in CANONICAL_GENRES {
            genre_set.insert(g.to_string());
        }

        let mut hires_track_count = 0usize;

        for (idx, t) in tracks.iter_mut().enumerate() {
            let idx_u32 = idx as u32;
            let canon = canonicalize_genre(
                &t.genre,
                &t.genre,
                "",
                &t.title,
                &t.album,
                &t.artist,
                &t.album_artist,
            );
            t.genre = canon.to_string();

            if t.bits_per_sample >= 24 || t.sample_rate > 48_000 {
                hires_track_count += 1;
            }

            let album_key = if t.is_tidal {
                let tid = t
                    .tidal_album_id
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("{}___{}", t.album, t.artist));
                format!("tidal_album_{}", tid)
            } else if let Some(merge) = &t.merge_id {
                format!("merged::{merge}")
            } else {
                let norm_alb_title = t.album.trim().to_lowercase();
                let album_dir = local_track_album_dir(&t.path);
                if !album_dir.is_empty() && !norm_alb_title.is_empty() && norm_alb_title != "unknown album" {
                    format!("local_dir::{}::{}", album_dir, norm_alb_title)
                } else {
                    let effective_artist = if !t.album_artist.trim().is_empty() && !is_unknown_artist_label(&t.album_artist) {
                        t.album_artist.trim()
                    } else {
                        t.artist.trim()
                    };
                    format!("{}___{}", t.album, effective_artist)
                }
            };

            let t_added_ms = normalize_ms_timestamp(t.date_added);
            let alb_pos = if let Some(&existing_pos) = album_map.get(&album_key) {
                existing_pos
            } else {
                let init_artist = if !t.album_artist.trim().is_empty() && !is_unknown_artist_label(&t.album_artist) {
                    t.album_artist.trim().to_string()
                } else {
                    t.artist.clone()
                };
                let pos = albums.len();
                album_map.insert(album_key.clone(), pos);
                albums.push(CatalogAlbum {
                    id: album_key,
                    is_tidal: t.is_tidal,
                    tidal_id: if t.is_tidal {
                        t.tidal_album_id.clone().or_else(|| t.tidal_id.clone())
                    } else {
                        None
                    },
                    audio_quality: t.audio_quality.clone(),
                    title: t.album.clone(),
                    artist: init_artist,
                    year: t.year,
                    genre: t.genre.clone(),
                    cover: t.cover_path.clone().filter(|c| !c.trim().is_empty()),
                    is_lossless: true,
                    format_name: if t.format.trim().is_empty() {
                        if t.is_tidal { "FLAC".to_string() } else { "PCM".to_string() }
                    } else {
                        t.format.clone()
                    },
                    sample_rate: t.sample_rate,
                    bits_per_sample: t.bits_per_sample,
                    added_at: t_added_ms,
                    track_indices: Vec::new(),
                    title_rank: 0,
                    is_hires: false,
                    is_flac: false,
                });
                pos
            };

            let alb = &mut albums[alb_pos];
            alb.track_indices.push(idx_u32);
            if t_added_ms > alb.added_at {
                alb.added_at = t_added_ms;
            }
            if t.is_tidal {
                alb.is_tidal = true;
                if alb.tidal_id.is_none() {
                    alb.tidal_id = t.tidal_album_id.clone();
                }
                if alb.audio_quality.is_none() {
                    alb.audio_quality = t.audio_quality.clone();
                }
            }
            if alb.cover.is_none() {
                alb.cover = t.cover_path.clone().filter(|c| !c.trim().is_empty());
            }
            if (alb.genre.is_empty() || alb.genre == "Unknown") && !t.genre.is_empty() && t.genre != "Unknown" {
                alb.genre = t.genre.clone();
            }
            if alb.year.is_none() && t.year.is_some() {
                alb.year = t.year;
            }

            if let Some(&art_pos) = artist_map.get(&t.artist) {
                let entry = &mut artists_acc[art_pos];
                entry.1.insert(t.album.clone());
                entry.2.push(idx_u32);
            } else {
                let pos = artists_acc.len();
                artist_map.insert(t.artist.clone(), pos);
                let mut alb_names = BTreeSet::new();
                alb_names.insert(t.album.clone());
                artists_acc.push((t.artist.clone(), alb_names, vec![idx_u32]));
            }

            genre_set.insert(t.genre.clone());
        }

        // Post-process albums: merged artist, TIDAL normalization, majority genre vote, track order, format flags
        let mut used_local_ids: HashSet<String> = HashSet::new();
        for alb in &mut albums {
            if !alb.is_tidal {
                alb.artist = resolve_merged_album_artist(&alb.track_indices, tracks, &alb.artist);
                let legacy_id = format!("{}___{}", alb.title, alb.artist);
                if used_local_ids.insert(legacy_id.to_lowercase()) {
                    alb.id = legacy_id;
                }
            } else {
                alb.format_name = "FLAC".to_string();
                alb.is_lossless = true;
                let aq = alb.audio_quality.as_deref().unwrap_or("");
                let hi_res_tidal = aq == "HI_RES_LOSSLESS"
                    || aq == "HIRES"
                    || alb.bits_per_sample >= 24
                    || alb.sample_rate > 48_000;
                if hi_res_tidal {
                    if alb.bits_per_sample < 24 {
                        alb.bits_per_sample = 24;
                    }
                    if alb.sample_rate <= 48_000 {
                        alb.sample_rate = 96_000;
                    }
                } else {
                    if alb.bits_per_sample == 0 {
                        alb.bits_per_sample = 16;
                    }
                    if alb.sample_rate == 0 {
                        alb.sample_rate = 44_100;
                    }
                }
            }

            // Majority genre vote across album's tracks
            let mut genre_votes: BTreeMap<&str, usize> = BTreeMap::new();
            for &tidx in &alb.track_indices {
                let g = tracks[tidx as usize].genre.as_str();
                if !g.is_empty() {
                    *genre_votes.entry(g).or_insert(0) += 1;
                }
            }
            let majority_genre = genre_votes
                .into_iter()
                .max_by_key(|(_, cnt)| *cnt)
                .map(|(g, _)| g.to_string())
                .unwrap_or_else(|| alb.genre.clone());
            let final_alb_genre = canonicalize_genre(
                &majority_genre,
                "",
                "",
                &alb.title,
                &alb.title,
                &alb.artist,
                &alb.artist,
            )
            .to_string();
            alb.genre = final_alb_genre.clone();
            genre_set.insert(alb.genre.clone());

            for &tidx in &alb.track_indices {
                tracks[tidx as usize].genre = final_alb_genre.clone();
            }

            alb.track_indices.sort_by_key(|&tidx| {
                let tr = &tracks[tidx as usize];
                (tr.disk_number.unwrap_or(1), tr.track_number.unwrap_or(0))
            });

            alb.is_hires = alb.bits_per_sample >= 24 || alb.sample_rate > 48_000;
            let first_path = alb
                .track_indices
                .first()
                .map(|&tidx| tracks[tidx as usize].path.as_str())
                .unwrap_or("");
            alb.is_flac = album_is_flac(first_path, &alb.format_name);
        }

        // Convert artists
        let artists: Vec<CatalogArtist> = artists_acc
            .into_iter()
            .map(|(name, alb_names, track_indices)| CatalogArtist {
                name,
                albums: alb_names.into_iter().collect(),
                track_indices,
            })
            .collect();

        // Build genre list & pre-bucket indices
        let genres: Vec<String> = genre_set.iter().cloned().collect();
        let mut bucket_genre_set: HashSet<String> = HashSet::new();
        for g in CANONICAL_GENRES {
            bucket_genre_set.insert(g.to_string());
        }
        for g in &genres {
            let cg = canonicalize_genre(g, "", "", "", "", "", "");
            if !cg.is_empty() {
                bucket_genre_set.insert(cg.to_string());
            }
        }
        let genre_list: Vec<String> = bucket_genre_set.into_iter().collect();
        let genre_targets_lower: Vec<String> = genre_list.iter().map(|g| g.trim().to_lowercase()).collect();
        let target_to_gpos: HashMap<String, usize> = genre_targets_lower
            .iter()
            .enumerate()
            .map(|(pos, t)| (t.clone(), pos))
            .collect();

        let mut tracks_by_genre: Vec<Vec<u32>> = vec![Vec::new(); genre_list.len()];
        let mut albums_by_genre: Vec<Vec<u32>> = vec![Vec::new(); genre_list.len()];

        for (i, t) in tracks.iter().enumerate() {
            let raw = t.genre.trim().to_lowercase();
            let primary_pos = target_to_gpos.get(&raw).copied();
            if let Some(p) = primary_pos {
                tracks_by_genre[p].push(i as u32);
            }
            if !raw.is_empty() {
                for (j, gt) in genre_targets_lower.iter().enumerate() {
                    if Some(j) == primary_pos {
                        continue;
                    }
                    if raw == *gt || raw.contains(gt.as_str()) || gt.contains(raw.as_str()) {
                        tracks_by_genre[j].push(i as u32);
                    }
                }
            }
        }

        for (i, a) in albums.iter().enumerate() {
            let raw = a.genre.trim().to_lowercase();
            let primary_pos = target_to_gpos.get(&raw).copied();
            if let Some(p) = primary_pos {
                albums_by_genre[p].push(i as u32);
            }
            if !raw.is_empty() {
                for (j, gt) in genre_targets_lower.iter().enumerate() {
                    if Some(j) == primary_pos {
                        continue;
                    }
                    if raw == *gt || raw.contains(gt.as_str()) || gt.contains(raw.as_str()) {
                        albums_by_genre[j].push(i as u32);
                    }
                }
            }
        }

        // Sort genre buckets by track count desc, then name
        let mut genre_order: Vec<usize> = (0..genre_list.len()).collect();
        genre_order.sort_by(|&a, &b| {
            tracks_by_genre[b]
                .len()
                .cmp(&tracks_by_genre[a].len())
                .then_with(|| genre_list[a].cmp(&genre_list[b]))
        });
        let sorted_genre_list: Vec<String> = genre_order.iter().map(|&i| genre_list[i].clone()).collect();
        let sorted_tracks_by_genre: Vec<Vec<u32>> = genre_order
            .iter()
            .map(|&i| std::mem::take(&mut tracks_by_genre[i]))
            .collect();
        let sorted_albums_by_genre: Vec<Vec<u32>> = genre_order
            .iter()
            .map(|&i| std::mem::take(&mut albums_by_genre[i]))
            .collect();

        let non_empty_genre_count = sorted_genre_list
            .iter()
            .enumerate()
            .filter(|(_, g)| *g != crate::genre::UNCLASSIFIED)
            .filter(|(i, _)| !sorted_albums_by_genre[*i].is_empty() || !sorted_tracks_by_genre[*i].is_empty())
            .count();

        // Build search metadata and sort keys for albums
        let album_meta: Vec<AlbumSearchMeta> = albums
            .iter()
            .map(|a| {
                let genre_zh = get_roon_genre_zh_name(&a.genre);
                AlbumSearchMeta {
                    title_lower: a.title.trim().to_lowercase(),
                    artist_lower: a.artist.trim().to_lowercase(),
                    title_search: search_key(a.title.trim()),
                    artist_search: search_key(a.artist.trim()),
                    genre_lower: a.genre.trim().to_lowercase(),
                    genre_search: search_key(&format!("{}\n{genre_zh}", a.genre.trim())),
                    is_hires: a.is_hires,
                    is_flac: a.is_flac,
                    is_tidal: a.is_tidal,
                }
            })
            .collect();

        let n_albums = albums.len();
        let base_album_indices: Vec<u32> = (0..n_albums as u32).collect();

        let mut album_order_title = base_album_indices.clone();
        album_order_title.sort_by(|&a, &b| {
            let ai = a as usize;
            let bi = b as usize;
            compare_ci_then_exact(
                &albums[ai].title,
                &album_meta[ai].title_lower,
                &albums[bi].title,
                &album_meta[bi].title_lower,
            )
        });
        for (rank, &alb_idx) in album_order_title.iter().enumerate() {
            albums[alb_idx as usize].title_rank = rank as u32;
        }

        let mut album_order_added = base_album_indices.clone();
        album_order_added.sort_by(|&a, &b| {
            let ai = a as usize;
            let bi = b as usize;
            albums[bi].added_at.cmp(&albums[ai].added_at).then_with(|| {
                compare_ci_then_exact(
                    &albums[ai].title,
                    &album_meta[ai].title_lower,
                    &albums[bi].title,
                    &album_meta[bi].title_lower,
                )
            })
        });

        let mut album_order_artist = base_album_indices.clone();
        let album_artist_sort: Vec<String> = albums.iter().map(|a| name_sort_key(&a.artist)).collect();
        album_order_artist.sort_by(|&a, &b| {
            let ai = a as usize;
            let bi = b as usize;
            album_artist_sort[ai]
                .cmp(&album_artist_sort[bi])
                .then_with(|| albums[ai].title_rank.cmp(&albums[bi].title_rank))
        });

        let mut album_order_year = base_album_indices.clone();
        album_order_year.sort_by(|&a, &b| {
            let ai = a as usize;
            let bi = b as usize;
            albums[bi]
                .year
                .unwrap_or(0)
                .cmp(&albums[ai].year.unwrap_or(0))
                .then_with(|| albums[ai].title_rank.cmp(&albums[bi].title_rank))
        });

        let mut album_order_tracks = base_album_indices;
        album_order_tracks.sort_by(|&a, &b| {
            let ai = a as usize;
            let bi = b as usize;
            albums[bi]
                .track_indices
                .len()
                .cmp(&albums[ai].track_indices.len())
                .then_with(|| albums[ai].title_rank.cmp(&albums[bi].title_rank))
        });

        // Pre-sort track indices
        let n_tracks = tracks.len();
        let track_keys_lower: Vec<(String, String)> = tracks
            .iter()
            .map(|t| (t.title.trim().to_lowercase(), name_sort_key(&t.artist)))
            .collect();

        let track_order_default: Vec<u32> = (0..n_tracks as u32).collect();

        let mut track_order_title = track_order_default.clone();
        track_order_title.sort_by(|&a, &b| {
            let ai = a as usize;
            let bi = b as usize;
            compare_ci_then_exact(
                &tracks[ai].title,
                &track_keys_lower[ai].0,
                &tracks[bi].title,
                &track_keys_lower[bi].0,
            )
        });

        let mut track_order_artist = track_order_default.clone();
        track_order_artist.sort_by(|&a, &b| {
            let ai = a as usize;
            let bi = b as usize;
            track_keys_lower[ai].1.cmp(&track_keys_lower[bi].1).then_with(|| {
                compare_ci_then_exact(
                    &tracks[ai].title,
                    &track_keys_lower[ai].0,
                    &tracks[bi].title,
                    &track_keys_lower[bi].0,
                )
            })
        });

        let mut track_order_duration = track_order_default.clone();
        track_order_duration.sort_by(|&a, &b| {
            let da = tracks[a as usize].duration;
            let db = tracks[b as usize].duration;
            db.total_cmp(&da).then_with(|| a.cmp(&b))
        });

        let stats = CatalogStats {
            total_albums: albums.len(),
            total_tracks: tracks.len(),
            total_artists: artists.len(),
            hires_track_count,
            non_empty_genre_count,
        };

        let payload = CatalogPayload {
            albums,
            artists,
            genres,
            genre_buckets: CatalogGenreBuckets {
                genre_list: sorted_genre_list,
                tracks_by_genre: sorted_tracks_by_genre,
                albums_by_genre: sorted_albums_by_genre,
            },
            album_orders: CatalogAlbumOrders {
                added: album_order_added,
                title: album_order_title,
                artist: album_order_artist,
                year: album_order_year,
                tracks: album_order_tracks,
            },
            track_orders: CatalogTrackOrders {
                default: track_order_default,
                title: track_order_title,
                artist: track_order_artist,
                duration: track_order_duration,
            },
            stats,
        };

        // Build similarity metadata, inverted song-key -> album index, O(1) song matcher, and path/filename maps
        let mut album_sim_meta: Vec<AlbumSimilarityMeta> = Vec::with_capacity(payload.albums.len());
        let mut song_key_to_albums: HashMap<String, Vec<u32>> = HashMap::new();
        let mut song_match_index: HashMap<String, Vec<SongMatchIndexItem>> = HashMap::new();
        let mut track_to_album_index: Vec<u32> = vec![u32::MAX; tracks.len()];
        let mut path_to_track_index: HashMap<String, u32> = HashMap::with_capacity(tracks.len());
        let mut filename_to_track_indices: HashMap<String, Vec<u32>> = HashMap::with_capacity(tracks.len());

        for (i, tr) in tracks.iter().enumerate() {
            let norm_p = normalize_track_path_key(&tr.path);
            if !norm_p.is_empty() {
                path_to_track_index.entry(norm_p.clone()).or_insert(i as u32);
                if let Some(fname) = norm_p.rsplit('/').next().filter(|s| !s.is_empty()) {
                    filename_to_track_indices
                        .entry(fname.to_string())
                        .or_default()
                        .push(i as u32);
                }
            }
        }

        let album_scripts: Vec<TitleScripts> = payload
            .albums
            .iter()
            .map(|a| {
                let mut scripts = TitleScripts::default();
                scripts.add_title(&a.title);
                a.track_indices.iter().for_each(|&t| scripts.add_title(&tracks[t as usize].title));
                scripts
            })
            .collect();
        let mut artist_scripts: HashMap<&str, TitleScripts> = HashMap::new();
        for (meta, scripts) in album_meta.iter().zip(&album_scripts) {
            artist_scripts.entry(meta.artist_lower.as_str()).or_default().merge(scripts);
        }

        for (alb_idx, a) in payload.albums.iter().enumerate() {
            let meta = &album_meta[alb_idx];
            let fmt_upper = a.format_name.trim().to_ascii_uppercase();
            let is_dsd = matches!(fmt_upper.as_str(), "DSD" | "DSF" | "DFF");
            let aq = a.audio_quality.as_deref().unwrap_or("");
            let is_hires_rec = is_dsd
                || aq == "HI_RES_LOSSLESS"
                || aq == "HIRES"
                || a.bits_per_sample >= 24
                || a.sample_rate > 48_000;
            let is_various = is_various_artists_lower(&meta.artist_lower);
            let is_compilation = is_compilation_album_meta(&meta.title_lower, &meta.artist_lower);

            let mut recordings: HashMap<String, Vec<String>> = HashMap::new();
            let alb_track_count = a.track_indices.len();
            for &tidx in &a.track_indices {
                if (tidx as usize) < track_to_album_index.len() {
                    track_to_album_index[tidx as usize] = alb_idx as u32;
                }
                let tr = &tracks[tidx as usize];
                let tk = normalize_song_key(&tr.title);
                if tk.is_empty() {
                    continue;
                }
                let match_bucket = song_match_index.entry(tk.clone()).or_default();
                if match_bucket.len() < 24 && !match_bucket.iter().any(|e| e.album_index == alb_idx as u32) {
                    match_bucket.push(SongMatchIndexItem {
                        track_index: tidx,
                        album_index: alb_idx as u32,
                        album_track_count: alb_track_count,
                    });
                }
                let list = recordings.entry(tk).or_default();
                for cand_a in [tr.artist.as_str(), tr.album_artist.as_str(), a.artist.as_str()] {
                    let trimmed = cand_a.trim();
                    if !trimmed.is_empty() && !list.iter().any(|x| x == trimmed) {
                        list.push(trimmed.to_string());
                    }
                }
            }
            for tk in recordings.keys() {
                song_key_to_albums
                    .entry(tk.clone())
                    .or_default()
                    .push(alb_idx as u32);
            }
            album_sim_meta.push(AlbumSimilarityMeta {
                is_dsd,
                is_hires: is_hires_rec,
                is_various,
                is_compilation,
                language: album_scripts[alb_idx].language(
                    &a.artist,
                    artist_scripts
                        .get(meta.artist_lower.as_str())
                        .filter(|_| !is_various && !is_unknown_artist_label(&a.artist)),
                ),
                edition: edition_key(&a.title),
                artist_key: if is_various { String::new() } else { person_match_key(&a.artist) },
                recordings,
            });
        }
        for bucket in song_match_index.values_mut() {
            bucket.sort_by(|a, b| b.album_track_count.cmp(&a.album_track_count));
        }

        Self {
            payload,
            track_records: tracks.to_vec(),
            track_to_album_index,
            album_meta,
            album_sim_meta,
            song_key_to_albums,
            song_match_index,
            path_to_track_index,
            filename_to_track_indices,
        }
    }

    pub fn find_album_index(&self, album_id: &str, title: Option<&str>, artist: Option<&str>) -> Option<usize> {
        let id_trim = album_id.trim();
        if !id_trim.is_empty() {
            if let Some(pos) = self.payload.albums.iter().position(|a| a.id == id_trim) {
                return Some(pos);
            }
        }
        if let Some(t) = title.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()) {
            let ar = artist.map(|s| s.trim().to_lowercase()).unwrap_or_default();
            if !ar.is_empty() {
                if let Some(pos) = self
                    .album_meta
                    .iter()
                    .position(|m| m.title_lower == t && m.artist_lower == ar)
                {
                    return Some(pos);
                }
            }
            return self.album_meta.iter().position(|m| m.title_lower == t);
        }
        None
    }

    /// Like `find_album_index`, but never an album by somebody else that only has the same title.
    pub fn find_same_album(&self, album_id: &str, title: &str, artist: &str) -> Option<usize> {
        let found = self.find_album_index(album_id, Some(title), Some(artist))?;
        let same_id = self.payload.albums[found].id == album_id.trim();
        let artist = artist.trim().to_lowercase();
        (same_id || artist.is_empty() || self.album_meta[found].artist_lower == artist).then_some(found)
    }

    /// The library together with an album that is not part of it, such as one being browsed on TIDAL.
    pub fn with_visitor(&self, tracks: Vec<TrackRecord>) -> Self {
        let mut all = self.track_records.clone();
        all.extend(tracks);
        Self::build_from_tracks(&mut all)
    }

    /// Album key and track ids under which an album's credits are stored.
    pub fn album_credit_lookup(&self, idx: usize) -> (String, Vec<String>) {
        let Some(album) = self.payload.albums.get(idx) else {
            return Default::default();
        };
        let key = canonical_album_key(album.is_tidal, album.tidal_id.as_deref(), &album.title, &album.artist);
        let ids = album
            .track_indices
            .iter()
            .filter_map(|&ti| self.track_records.get(ti as usize))
            .map(|t| t.id.clone())
            .collect();
        (key, ids)
    }

    /// Links from the credits database for `recommend_similar_albums`: album index → signals,
    /// strongest first. `matches` comes from `compare_album_credits` for the same source album.
    pub fn shared_people_signals(
        &self,
        matches: &[crate::credits::AlbumComparisonMatch],
    ) -> HashMap<usize, Vec<(i32, String)>> {
        // People found on a large part of the library say little about any single album
        const COMMON_PERSON_ALBUMS: usize = 60;
        let mut album_count: HashMap<&str, usize> = HashMap::new();
        for m in matches {
            for p in &m.shared_people {
                *album_count.entry(p.person_norm.as_str()).or_insert(0) += 1;
            }
        }

        let mut match_by_track: HashMap<&str, usize> = HashMap::new();
        for (i, m) in matches.iter().enumerate() {
            for id in &m.track_ids {
                match_by_track.insert(id.as_str(), i);
            }
        }

        let mut out = HashMap::new();
        for (track, &a_idx) in self.track_records.iter().zip(&self.track_to_album_index) {
            let Some(&m_idx) = match_by_track.get(track.id.as_str()) else {
                continue;
            };
            let a_idx = a_idx as usize;
            if out.contains_key(&a_idx) {
                continue;
            }
            let mut signals: Vec<(i32, String)> = matches[m_idx]
                .shared_people
                .iter()
                .filter_map(|p| {
                    let (weight, title) = p
                        .src_roles
                        .iter()
                        .filter(|r| p.cand_roles.contains(r))
                        .filter_map(|r| match r.as_str() {
                            "producer" => Some((30, "同一位製作人")),
                            "artist" => Some((26, "共同演出")),
                            "composer" => Some((22, "同一位作曲家")),
                            "arranger" => Some((22, "同一位編曲")),
                            "musician" => Some((22, "共同演奏")),
                            "lyricist" => Some((16, "同一位作詞人")),
                            "engineer" => Some((12, "同一位錄音師")),
                            _ => None,
                        })
                        .max_by_key(|(w, _)| *w)?;
                    let common = album_count.get(p.person_norm.as_str()).copied().unwrap_or(0) > COMMON_PERSON_ALBUMS;
                    let weight = if common { weight / 2 } else { weight };
                    Some((weight, format!("{} {}", title, p.person_name)))
                })
                .collect();
            signals.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            // Two people are a clear link; a longer list would only crowd out the other reasons
            signals.truncate(2);
            if !signals.is_empty() {
                out.insert(a_idx, signals);
            }
        }
        out
    }

    pub fn recommend_similar_albums(&self, src_idx: usize, limit: usize) -> Vec<RecommendedAlbumHit> {
        self.recommend_similar_albums_with(src_idx, limit, &RecommendContext::default())
    }

    /// Albums by other artists in the same style and, for songs, the same language. The artist's
    /// own albums and those with the same people have lists of their own.
    pub fn recommend_similar_albums_with(
        &self,
        src_idx: usize,
        limit: usize,
        context: &RecommendContext,
    ) -> Vec<RecommendedAlbumHit> {
        let RecommendContext { shared_people, same_label, label_name, .. } = context;
        // A company with hundreds of albums in the library is a weaker link than a small label
        let label_weight = if same_label.len() > 60 { 12 } else { 25 };
        const MIN_SCORE: i32 = 40;
        // Below this many, albums in another language are better than an almost empty list
        const ENOUGH: usize = 4;
        let Some(src) = self.payload.albums.get(src_idx) else {
            return Vec::new();
        };
        let src_meta = &self.album_meta[src_idx];
        let src_sim = &self.album_sim_meta[src_idx];
        let src_artist = src.artist.trim();
        let src_genre = src.genre.trim();
        let src_year = src.year.unwrap_or(0);

        // Precompute shared recording count only for candidate albums that share >= 1 song key
        let mut shared_counts: HashMap<usize, usize> = HashMap::new();
        for (tk, src_artists) in &src_sim.recordings {
            if let Some(cand_indices) = self.song_key_to_albums.get(tk) {
                for &c_u32 in cand_indices {
                    let c_idx = c_u32 as usize;
                    if c_idx == src_idx {
                        continue;
                    }
                    if let Some(cand_artists) = self.album_sim_meta[c_idx].recordings.get(tk) {
                        let matched = cand_artists.iter().any(|ca| {
                            src_artists.iter().any(|sa| {
                                ca.eq_ignore_ascii_case(sa) || artist_keys_match(ca, sa)
                            })
                        });
                        if matched {
                            *shared_counts.entry(c_idx).or_insert(0) += 1;
                        }
                    }
                }
            }
        }

        let any_language = genre_ignores_language(src_genre);
        let src_has_genre = !matches!(src_genre, "" | "Various" | UNCLASSIFIED);
        let mut scored: Vec<(i32, usize, usize, Vec<(i32, String)>, bool)> = Vec::new();

        for (c_idx, cand) in self.payload.albums.iter().enumerate() {
            if c_idx == src_idx {
                continue;
            }
            let cand_meta = &self.album_meta[c_idx];
            let cand_sim = &self.album_sim_meta[c_idx];
            let cand_artist = cand.artist.trim();
            let cand_genre = cand.genre.trim();

            let mut score: i32 = 0;
            let mut signals: Vec<(i32, String)> = Vec::new();

            if is_same_artist(src_artist, cand_artist, &context.own_names)
                || context.shown_elsewhere.contains(&c_idx)
                || (src_sim.is_various && cand_sim.is_various && src_sim.edition == cand_sim.edition)
                || is_unnamed_album(&cand.title)
            {
                continue;
            }
            let language = if any_language { LanguageFit::Same } else { src_sim.language.fit(cand_sim.language) };
            if language == LanguageFit::Partly {
                score -= 30;
                signals.push((-30, "部分語言不同".to_string()));
            }

            if src_has_genre && !matches!(cand_genre, "" | "Various" | UNCLASSIFIED) {
                if src_meta.genre_lower == cand_meta.genre_lower {
                    score += 60;
                    signals.push((60, format!("同曲風 {}", cand_genre)));
                } else if is_genre_affinity_neighbor(src_genre, cand_genre) {
                    score += 26;
                    signals.push((26, format!("{} 相近曲風 {}", src_genre, cand_genre)));
                } else if !shared_people.contains_key(&c_idx) {
                    score -= 25;
                }
            }

            for (w, label) in shared_people.get(&c_idx).into_iter().flatten() {
                score += w;
                signals.push((*w, label.clone()));
            }

            let shared = shared_counts.get(&c_idx).copied().unwrap_or(0);
            if shared > 0 {
                let w = (15 * shared as i32).min(45);
                score += w;
                signals.push((w, format!("收錄 {} 首相同曲目", shared)));
            }

            let cand_year = cand.year.unwrap_or(0);
            if same_label.contains(&c_idx) {
                let same_period = src_year > 0
                    && cand_year > 0
                    && src_year.abs_diff(cand_year) <= genre_era_tolerance(src_genre).min(10);
                let w = if same_period { label_weight + 7 } else { label_weight };
                score += w;
                signals.push((
                    w,
                    format!("{} {}", if same_period { "同廠牌同時期" } else { "同廠牌" }, label_name),
                ));
            }
            if src_year > 0 && cand_year > 0 {
                let diff = src_year.abs_diff(cand_year);
                let tol = genre_era_tolerance(src_genre);
                if diff <= tol.min(3) {
                    score += 18;
                    signals.push((18, format!("同為 {} 年發行", cand_year)));
                } else if diff <= tol {
                    score += 10;
                    signals.push((10, format!("相近年代 {}", cand_year)));
                } else if diff > tol * 2 {
                    score -= 8;
                }
            }

            if src_sim.is_dsd && cand_sim.is_dsd {
                score += 12;
                signals.push((12, "同為 DSD 發燒母帶".to_string()));
            } else if src_sim.is_hires && cand_sim.is_hires {
                score += 8;
                signals.push((8, "同為 Hi-Res 高解析版本".to_string()));
            }

            // From one compilation to the next is a fair step, so only other albums hold it back
            if cand_sim.is_compilation && !src_sim.is_various {
                score -= 35;
                signals.push((-35, "合輯／精選（關聯較弱）".to_string()));
            }
            if cand_sim.is_various && !src_sim.is_various {
                score -= 25;
                signals.push((-25, "藝術家為 Various Artists".to_string()));
            }

            let cand_track_count = cand.track_indices.len();
            if cand_track_count == 1 {
                score -= 18;
                signals.push((-18, "單曲".to_string()));
            } else if cand_track_count == 2 {
                score -= 12;
                signals.push((-12, "EP／少量曲目".to_string()));
            } else if cand_track_count <= 3 {
                score -= 20;
                signals.push((-20, "曲目過少".to_string()));
            }
            if is_unknown_artist_label(cand_artist) {
                score -= 30;
                signals.push((-30, "藝術家不明".to_string()));
            }

            if score >= MIN_SCORE {
                scored.push((score, shared, c_idx, signals, language != LanguageFit::Different));
            }
        }

        scored.sort_by_cached_key(|(score, shared, c_idx, ..)| {
            let cand = &self.payload.albums[*c_idx];
            (
                std::cmp::Reverse((*score, *shared)),
                daily_order(context.day, &src.title, &cand.title, &cand.artist),
            )
        });

        // One album per artist first, a second one when there is room
        let mut picked: Vec<usize> = Vec::new();
        let mut per_artist: HashMap<&str, usize> = HashMap::new();
        let mut editions: HashSet<(&str, &str)> = HashSet::new();
        for (most, other_languages) in [(1, false), (2, false), (1, true)] {
            let room = if other_languages { limit.min(ENOUGH) } else { limit };
            for (i, (_, _, c_idx, _, language_fits)) in scored.iter().enumerate() {
                if picked.len() >= room {
                    break;
                }
                let sim = &self.album_sim_meta[*c_idx];
                let artist = sim.artist_key.as_str();
                let shown = per_artist.get(artist).copied().unwrap_or(0);
                if *language_fits == other_languages
                    || (!artist.is_empty() && shown >= most)
                    || !editions.insert((artist, sim.edition.as_str()))
                {
                    continue;
                }
                *per_artist.entry(artist).or_insert(0) += 1;
                picked.push(i);
            }
        }
        let mut scored: Vec<Option<_>> = scored.into_iter().map(Some).collect();

        picked
            .into_iter()
            .filter_map(|i| scored[i].take())
            .map(|(score, shared, c_idx, mut signals, _)| {
                let detail_parts: Vec<String> = signals
                    .iter()
                    .map(|(w, lbl)| format!("{}（{}{}）", lbl, if *w > 0 { "+" } else { "" }, w))
                    .collect();
                let reason_detail = format!(
                    "關聯原因：{}｜關聯分 {}",
                    if detail_parts.is_empty() {
                        "無".to_string()
                    } else {
                        detail_parts.join("、")
                    },
                    score
                );

                signals.retain(|(w, _)| *w > 0);
                signals.sort_by(|a, b| b.0.cmp(&a.0));
                let reason_label = if signals.is_empty() {
                    "精選推薦".to_string()
                } else {
                    signals
                        .into_iter()
                        .take(2)
                        .map(|(_, lbl)| lbl)
                        .collect::<Vec<_>>()
                        .join("・")
                };

                RecommendedAlbumHit {
                    album_index: c_idx as u32,
                    score,
                    shared,
                    reason_label,
                    reason_detail,
                }
            })
            .collect()
    }

    pub fn query_albums(
        &self,
        genre_filter: Option<&str>,
        active_filter: Option<&str>,
        sort_by: &str,
    ) -> Vec<u32> {
        let base_order: &[u32] = match sort_by.trim() {
            "title" => &self.payload.album_orders.title,
            "artist" => &self.payload.album_orders.artist,
            "year" => &self.payload.album_orders.year,
            "tracks" => &self.payload.album_orders.tracks,
            _ => &self.payload.album_orders.added,
        };

        let g_raw_lower = genre_filter
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty());
        let g_canon_lower = genre_filter
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| canonicalize_genre(s, "", "", "", "", "", "").to_lowercase());
        let af = active_filter.unwrap_or("all").trim();

        let mut out = Vec::with_capacity(base_order.len());
        for &idx in base_order {
            let meta = &self.album_meta[idx as usize];
            match af {
                "hires" if !meta.is_hires => continue,
                "flac" if !meta.is_flac => continue,
                "local" if meta.is_tidal => continue,
                "tidal" if !meta.is_tidal => continue,
                _ => {}
            }
            if let Some(ref g_raw) = g_raw_lower {
                let canon_hit = g_canon_lower.as_deref() == Some(meta.genre_lower.as_str());
                let raw_hit = !meta.genre_lower.is_empty()
                    && (meta.genre_lower == *g_raw
                        || meta.genre_lower.contains(g_raw.as_str())
                        || g_raw.contains(meta.genre_lower.as_str()));
                if !canon_hit && !raw_hit {
                    continue;
                }
            }
            out.push(idx);
        }
        out
    }

    pub fn query_tracks(&self, sort_by: &str) -> Vec<u32> {
        match sort_by.trim() {
            "title" => self.payload.track_orders.title.clone(),
            "artist" => self.payload.track_orders.artist.clone(),
            "duration" => self.payload.track_orders.duration.clone(),
            _ => self.payload.track_orders.default.clone(),
        }
    }

    pub fn search_albums(&self, query: &str) -> Vec<u32> {
        let q = search_key(query.trim());
        if q.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (idx, meta) in self.album_meta.iter().enumerate() {
            let hit = meta.title_search.contains(q.as_str())
                || meta.artist_search.contains(q.as_str())
                || meta.genre_search.contains(q.as_str());
            if hit {
                out.push(idx as u32);
            }
        }
        out
    }

    /// 曲目搜尋：依「曲名完全相符 → 曲名開頭 → 曲名包含 → 藝術家 → 作曲家」排序。
    /// 作曲家由呼叫端自 `track_credits` 查好傳入（曲目層級以 track id、專輯層級以 album key 為鍵）。
    pub fn search_tracks(
        &self,
        query: &str,
        composers_by_track: &HashMap<String, String>,
        composers_by_album: &HashMap<String, String>,
        limit: usize,
    ) -> TrackSearchResult {
        let q = search_key(query.trim());
        if q.is_empty() {
            return TrackSearchResult::default();
        }
        let mut ranked: Vec<(u8, TrackSearchHit)> = Vec::new();
        for (idx, tr) in self.track_records.iter().enumerate() {
            let title = search_key(&tr.title);
            let mut composer = None;
            let rank = if title == q {
                0
            } else if title.starts_with(&q) {
                1
            } else if title.contains(&q) {
                2
            } else if search_key(&tr.artist).contains(&q) || search_key(&tr.album_artist).contains(&q) {
                3
            } else {
                composer = composers_by_track.get(&tr.id).cloned();
                if composer.is_none() && !composers_by_album.is_empty() {
                    let artist = if tr.album_artist.trim().is_empty() { &tr.artist } else { &tr.album_artist };
                    let key = canonical_album_key(tr.is_tidal, tr.tidal_album_id.as_deref(), &tr.album, artist);
                    composer = composers_by_album.get(&key).cloned();
                }
                if composer.is_none() {
                    continue;
                }
                4
            };
            ranked.push((rank, TrackSearchHit { index: idx as u32, composer }));
        }
        ranked.sort_by_key(|(rank, _)| *rank);
        TrackSearchResult {
            total: ranked.len(),
            hits: ranked.into_iter().take(limit).map(|(_, hit)| hit).collect(),
        }
    }

    /// Fast O(Q) batch song matching using the pre-built catalog index (prioritizing fullest albums).
    pub fn match_songs(&self, queries: &[SongMatchQuery]) -> Vec<SongMatchHit> {
        let mut hits = Vec::new();
        for (qi, q) in queries.iter().enumerate() {
            let qk = normalize_song_key(&q.title);
            if qk.is_empty() {
                continue;
            }
            let Some(cands) = self.song_match_index.get(&qk) else {
                continue;
            };
            let mut has_local = false;
            let mut has_tidal = false;
            for item in cands {
                let tr = &self.track_records[item.track_index as usize];
                let alb = &self.payload.albums[item.album_index as usize];
                let eff_artist = if tr.artist.trim().is_empty() {
                    alb.artist.as_str()
                } else {
                    tr.artist.as_str()
                };
                if !q.artist.trim().is_empty()
                    && !artist_keys_match(&q.artist, eff_artist)
                    && !artist_keys_match(&q.artist, &tr.album_artist)
                    && !artist_keys_match(&q.artist, &alb.artist)
                {
                    continue;
                }
                let is_tidal = alb.is_tidal || tr.is_tidal || tr.path.starts_with("tidal://");
                if is_tidal && has_tidal {
                    continue;
                }
                if !is_tidal && has_local {
                    continue;
                }
                if is_tidal {
                    has_tidal = true;
                } else {
                    has_local = true;
                }
                hits.push(SongMatchHit {
                    query_index: qi,
                    kind: if is_tidal { "tidal".to_string() } else { "local".to_string() },
                    track_id: tr.id.clone(),
                    album: tr.album.clone(),
                    artist: tr.artist.clone(),
                    title: tr.title.clone(),
                    file_path: tr.path.clone(),
                    tidal_album_id: tr.tidal_album_id.clone(),
                    album_index: Some(item.album_index),
                    album_id: Some(alb.id.clone()),
                });
                if has_local && has_tidal {
                    break;
                }
            }
        }
        hits
    }

    /// Parse M3U/M3U8 text and match paths against the catalog in O(lines).
    pub fn resolve_m3u_entries(&self, text: &str) -> Vec<ResolvedM3uEntry> {
        let parsed = parse_m3u_text(text);
        let mut out = Vec::with_capacity(parsed.len());
        for entry in parsed {
            let norm_key = normalize_track_path_key(&entry.file_path);
            let mut matched_idx = self.path_to_track_index.get(&norm_key).copied();
            if matched_idx.is_none() && !norm_key.is_empty() {
                if let Some(fname) = norm_key.rsplit('/').next().filter(|s| !s.is_empty()) {
                    if let Some(cands) = self.filename_to_track_indices.get(fname) {
                        for &tidx in cands {
                            let tk = normalize_track_path_key(&self.track_records[tidx as usize].path);
                            if tk.ends_with(&format!("/{}", fname)) || norm_key.ends_with(&format!("/{}", fname)) {
                                matched_idx = Some(tidx);
                                break;
                            }
                        }
                    }
                }
            }
            if let Some(tidx) = matched_idx {
                let tr = &self.track_records[tidx as usize];
                let fname = tr
                    .path
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(&tr.path)
                    .to_string();
                let fmt_u = tr.format.to_ascii_uppercase();
                let is_lossless = tr.is_tidal
                    || matches!(
                        fmt_u.as_str(),
                        "FLAC" | "WAV" | "AIFF" | "AIF" | "ALAC" | "APE" | "WV" | "DSD" | "DSF" | "DFF" | "PCM"
                    );
                out.push(ResolvedM3uEntry {
                    id: Some(tr.id.clone()),
                    file_path: tr.path.clone(),
                    file_name: fname,
                    title: tr.title.clone(),
                    artist: tr.artist.clone(),
                    album: tr.album.clone(),
                    album_artist: if tr.album_artist.trim().is_empty() {
                        None
                    } else {
                        Some(tr.album_artist.clone())
                    },
                    duration: tr.duration,
                    track_number: tr.track_number,
                    sample_rate: tr.sample_rate,
                    bits_per_sample: tr.bits_per_sample,
                    format_name: tr.format.clone(),
                    is_lossless,
                    year: tr.year,
                    genre: Some(tr.genre.clone()),
                    cover: tr.cover_path.clone(),
                    is_tidal: tr.is_tidal,
                    tidal_id: tr.tidal_id.clone(),
                    audio_quality: tr.audio_quality.clone(),
                    matched_library: true,
                });
            } else if let Some(unmatched) = build_unmatched_m3u_entry(&entry) {
                out.push(unmatched);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_local_track_album_dir_merges_multi_disc() {
        assert_eq!(
            local_track_album_dir(r"D:\Music\Jay\Fantasy\CD1\01.flac"),
            "d:/music/jay/fantasy"
        );
        assert_eq!(
            local_track_album_dir(r"D:\Music\Jay\Fantasy\Disc 2\02.flac"),
            "d:/music/jay/fantasy"
        );
        assert_eq!(
            local_track_album_dir(r"D:\Music\Jay\Fantasy (CD2)\02.flac"),
            "d:/music/jay/fantasy"
        );
        assert_eq!(local_track_album_dir("tidal://track/12345"), "");
    }

    #[test]
    fn test_catalog_build_sort_and_cjk_search() {
        let mut tracks = vec![
            TrackRecord::from_json_value(&json!({
                "id": "t2",
                "filePath": r"D:\Music\Chang\10Years\CD1\02.flac",
                "title": "不想你也難",
                "artist": "張清芳",
                "album": "張清芳十年精選 CD1",
                "genre": "Mandopop",
                "trackNumber": 2,
                "diskNumber": 1,
                "duration": 282.0,
                "bitsPerSample": 16,
                "sampleRate": 44100,
                "dateAdded": 1000
            })),
            TrackRecord::from_json_value(&json!({
                "id": "t1",
                "filePath": r"D:\Music\Chang\10Years\CD1\01.flac",
                "title": "串起每一刻",
                "artist": "張清芳",
                "album": "張清芳十年精選 CD1",
                "genre": "Mandopop",
                "trackNumber": 1,
                "diskNumber": 1,
                "duration": 240.0,
                "bitsPerSample": 24,
                "sampleRate": 96000,
                "dateAdded": 1000
            })),
            TrackRecord::from_json_value(&json!({
                "id": "t3",
                "filePath": "tidal://track/999",
                "isTidal": true,
                "tidalId": "999",
                "tidalAlbumId": "888",
                "title": "Blue in Green",
                "artist": "Miles Davis",
                "album": "Kind of Blue",
                "genre": "Jazz",
                "trackNumber": 1,
                "duration": 337.0,
                "audioQuality": "HI_RES_LOSSLESS",
                "dateAdded": 2000
            })),
        ];

        let catalog = LibraryCatalog::build_from_tracks(&mut tracks);
        assert_eq!(catalog.payload.albums.len(), 2);
        assert_eq!(catalog.payload.stats.total_tracks, 3);
        assert_eq!(catalog.payload.stats.hires_track_count, 1);

        // Local album track order is sorted (disk 1 track 1 before track 2)
        let local_alb = catalog
            .payload
            .albums
            .iter()
            .find(|a| !a.is_tidal)
            .unwrap();
        assert_eq!(local_alb.genre, "Pop/Rock");
        assert_eq!(local_alb.track_indices, vec![1, 0]);

        // Search handles 2-char CJK substrings and Chinese genre names ("爵士")
        assert_eq!(catalog.search_albums("清芳").len(), 1);
        assert_eq!(catalog.search_albums("爵士").len(), 1);

        // 曲目搜尋：曲名優先於藝術家，作曲家由曲目或專輯層級的製作名單帶入
        let none = HashMap::new();
        let title_of = |i: u32| catalog.track_records[i as usize].title.clone();
        let by_title = catalog.search_tracks("每一刻", &none, &none, 50);
        assert_eq!(by_title.total, 1);
        assert_eq!(title_of(by_title.hits[0].index), "串起每一刻");
        assert!(by_title.hits[0].composer.is_none());
        assert_eq!(catalog.search_tracks("張清芳", &none, &none, 50).total, 2);
        // Typed in Simplified Chinese
        assert_eq!(catalog.search_tracks("张清芳", &none, &none, 50).total, 2);
        assert_eq!(catalog.search_albums("张清芳").len(), catalog.search_albums("張清芳").len());
        let limited = catalog.search_tracks("張清芳", &none, &none, 1);
        assert_eq!((limited.total, limited.hits.len()), (2, 1));
        assert_eq!(catalog.search_tracks("  ", &none, &none, 50).total, 0);

        let by_track = HashMap::from([("t2".to_string(), "陳志遠".to_string())]);
        let hit = catalog.search_tracks("陳志遠", &by_track, &none, 50);
        assert_eq!(hit.total, 1);
        assert_eq!(title_of(hit.hits[0].index), "不想你也難");
        assert_eq!(hit.hits[0].composer.as_deref(), Some("陳志遠"));

        let by_album = HashMap::from([("tidal:888".to_string(), "Bill Evans".to_string())]);
        let hit = catalog.search_tracks("bill evans", &none, &by_album, 50);
        assert_eq!(hit.total, 1);
        assert_eq!(title_of(hit.hits[0].index), "Blue in Green");
        assert_eq!(
            catalog.query_albums(Some("Jazz"), Some("tidal"), "title").len(),
            1
        );
        assert_eq!(
            catalog.query_albums(None, Some("flac"), "added").len(),
            2
        );
        assert_eq!(catalog.query_tracks("duration")[0], 2);
    }

    #[test]
    fn test_recommend_similar_albums_parity() {
        let mk_album = |id_prefix: &str, album: &str, artist: &str, genre: &str, year: u32, titles: &[&str], hires: bool| {
            titles
                .iter()
                .enumerate()
                .map(|(i, title)| {
                    TrackRecord::from_json_value(&json!({
                        "id": format!("{}_t{}", id_prefix, i),
                        "filePath": format!(r"D:\__rec__\{}\{}.flac", album, i + 1),
                        "title": title,
                        "artist": artist,
                        "albumArtist": artist,
                        "album": album,
                        "year": year,
                        "genre": genre,
                        "trackNumber": i + 1,
                        "formatName": "FLAC",
                        "sampleRate": if hires { 96000 } else { 44100 },
                        "bitsPerSample": if hires { 24 } else { 16 },
                        "dateAdded": 1000
                    }))
                })
                .collect::<Vec<_>>()
        };

        let mut tracks = Vec::new();
        tracks.extend(mk_album("src", "Blue Field Sessions", "Miles Test", "Jazz", 1959, &["Song Alpha", "Song Beta", "Song Gamma", "Song Delta"], true));
        tracks.extend(mk_album("c1", "Second Field Session", "Miles Test", "Jazz", 1960, &["Song Alpha", "Quiet River", "Night Harbor", "Old Town"], true));
        tracks.extend(mk_album("c2", "Third Field Session", "Monk Test", "Jazz", 1961, &["Song Beta", "Quiet River", "Night Harbor", "Old Town"], false));
        tracks.extend(mk_album("c3", "Fourth Field Session", "Sonny Test", "Blues", 1960, &["Delta Morning", "Slow Train", "Evening Dust", "Cold Hall"], false));
        tracks.extend(mk_album("c4", "Fifth Field Session", "Nina Test", "Electronic", 1995, &["Heavy Anvil", "Iron Peak", "Storm Forge", "Deep Cellar"], false));
        tracks.extend(mk_album("c5", "Field Session Anthology", "Miles Test", "Jazz", 1959, &["Song Alpha", "Song Beta", "Song Gamma", "Song Delta"], false));
        tracks.extend(mk_album("c6", "Field Session Sampler", "Various Artists", "Jazz", 1959, &["Sample One", "Sample Two", "Sample Three", "Sample Four"], false));

        let catalog = LibraryCatalog::build_from_tracks(&mut tracks);
        let src_idx = catalog.find_album_index("", Some("Blue Field Sessions"), None).unwrap();
        let recs = catalog.recommend_similar_albums(src_idx, 8);
        let rec_titles: Vec<&str> = recs
            .iter()
            .map(|r| catalog.payload.albums[r.album_index as usize].title.as_str())
            .collect();
        // The artist's own albums have a list of their own; Electronic (-25) and the sampler
        // (78 - 35 - 25 = 18 < 40) do not fit.
        assert_eq!(rec_titles, vec!["Third Field Session", "Fourth Field Session"]);
        assert_eq!(recs[0].score, 78); // 60 genre + 18 year
        assert!(recs[0].reason_label.contains("同曲風 Jazz"));
    }

    #[test]
    fn test_order_by_artist_keeps_both_spellings_together() {
        let mut tracks: Vec<TrackRecord> = [("孙露", "B"), ("张学友", "D"), ("孫露", "A"), ("張學友", "C"), ("Abba", "E"), ("孙露", "C2"), ("孫燕姿", "F")]
            .iter()
            .map(|(artist, album)| {
                let path = format!(r"D:\Music\{album}\1.flac");
                TrackRecord::from_json_value(&json!({ "id": path, "filePath": path, "title": album, "artist": artist, "album": album }))
            })
            .collect();
        let catalog = LibraryCatalog::build_from_tracks(&mut tracks);
        let of_albums: Vec<&str> = catalog.payload.album_orders.artist.iter().map(|&i| catalog.payload.albums[i as usize].title.as_str()).collect();
        let of_tracks: Vec<&str> = catalog.payload.track_orders.artist.iter().map(|&i| tracks[i as usize].title.as_str()).collect();
        assert_eq!(of_albums, ["E", "F", "A", "B", "C2", "C", "D"]);
        assert_eq!(of_tracks, of_albums);
        // The stored spelling stays
        assert!(catalog.payload.albums.iter().any(|a| a.artist == "孙露"));
    }

    #[test]
    fn test_recommend_keeps_language_editions_and_artists_apart() {
        let mut tracks = Vec::new();
        let mut add = |album: &str, artist: &str, titles: [&str; 4]| {
            for (n, title) in titles.iter().enumerate() {
                tracks.push(TrackRecord::from_json_value(&json!({
                    "id": format!("{album}-{artist}-{n}"),
                    "path": format!("D:/Music/{artist}/{album}/{n}.flac"),
                    "title": title, "artist": artist, "albumArtist": artist,
                    "album": album, "genre": "Pop/Rock", "year": 2000, "duration": 200.0
                })));
            }
        };
        let zh = ["天黑黑", "遇見", "我懷念的", "雨天"];
        let en = ["Yellow", "Trouble", "Shiver", "Sparks"];
        add("來源", "甲歌手", zh);
        add("來源二", "甲歌手", zh);
        for i in 0..12 {
            add(&format!("專輯{i}"), &format!("歌手{i}"), ["一", "二", "三", "四"]);
        }
        add("專輯0 CD2", "歌手0", ["五", "六", "七", "八"]);
        add("Parachutes", "Coldplay", en);
        add("Lonely", "Solo", ["하나", "둘", "셋", "넷"]);
        let catalog = LibraryCatalog::build_from_tracks(&mut tracks);
        let title = |i: u32| catalog.payload.albums[i as usize].title.clone();
        let index = |t: &str| catalog.payload.albums.iter().position(|a| a.title == t).unwrap();
        let list = |src: &str, day: u32| -> Vec<String> {
            let context = RecommendContext { day, ..Default::default() };
            let hits = catalog.recommend_similar_albums_with(index(src), 8, &context);
            hits.iter().map(|h| title(h.album_index)).collect()
        };

        let today = list("來源", 1);
        assert_eq!(today.len(), 8);
        assert!(today.iter().all(|t| t.starts_with("專輯")), "{today:?}");
        assert!(!(today.contains(&"專輯0".to_string()) && today.contains(&"專輯0 CD2".to_string())));
        assert_eq!(today, list("來源", 1));
        assert!((2..6).any(|day| list("來源", day) != today));
        // Nothing else is Korean, so a few others stand in
        assert_eq!(list("Lonely", 1).len(), 4);
    }

    #[test]
    fn test_related_albums_leave_the_artist_out() {
        let person = |name: &str, role: &str| crate::credits::SharedCreditPerson {
            person_name: name.into(),
            person_norm: name.to_lowercase(),
            src_roles: vec![role.into()],
            cand_roles: vec![role.into()],
        };
        let album = |title: &str, artist: &str, people: Vec<crate::credits::SharedCreditPerson>| {
            crate::credits::AlbumComparisonMatch {
                album_key: format!("local:{title}"),
                album_title: title.into(),
                album_artist: artist.into(),
                is_tidal: false,
                tidal_album_id: None,
                year: None,
                cover_path: None,
                track_ids: Vec::new(),
                shared_count: people.len(),
                score: 0,
                shared_people: people,
            }
        };
        let catalog = LibraryCatalog::build_from_tracks(&mut []);
        let source = crate::links::LinkSource {
            title: "Source".into(),
            artist: "Ann".into(),
            own_names: HashSet::from(["安".to_string()]),
        };
        let found = catalog.related_albums(
            &source,
            vec![
                album("Own", "Ann", vec![person("Ann", "artist")]),
                album("Own in Chinese", "安", vec![person("Ann", "artist")]),
                album("Folk Tunes", "Bob", vec![person("Traditional", "composer")]),
                album("Test CD", "Cid", vec![person("Hifi CD 100", "artist")]),
                album("Mixed", "Dan", vec![person("Eve", "engineer")]),
                album("Produced", "Fay", vec![person("Gus", "producer")]),
                album("Produced (Deluxe)", "Fay", vec![person("Gus", "producer")]),
            ],
            24,
        );
        let titles: Vec<&str> = found.iter().map(|m| m.album_title.as_str()).collect();
        assert_eq!(titles, ["Produced", "Mixed"]);
    }

    #[test]
    fn test_various_artists_is_not_one_artist() {
        let mut tracks = Vec::new();
        for (album, artist, genre) in [
            ("Jazz Sampler", "Various Artists", "Jazz"),
            ("Jazz Night", "VA", "Jazz"),
            ("Jazz Trio", "Ann", "Jazz"),
            ("Country Sampler", "Various Artists", "Country"),
        ] {
            for n in 1..=5 {
                tracks.push(TrackRecord::from_json_value(&serde_json::json!({
                    "id": format!("{album}-{n}"),
                    "path": format!("D:/Music/{album}/{n}.flac"),
                    "title": format!("{album} {n}"), "artist": artist, "albumArtist": artist,
                    "album": album, "genre": genre, "year": 1990, "duration": 200.0
                })));
            }
        }
        let catalog = LibraryCatalog::build_from_tracks(&mut tracks);
        let src = catalog.payload.albums.iter().position(|a| a.title == "Jazz Sampler").unwrap();
        let hits = catalog.recommend_similar_albums(src, 8);
        let titles: HashSet<&str> =
            hits.iter().map(|h| catalog.payload.albums[h.album_index as usize].title.as_str()).collect();
        assert_eq!(titles, HashSet::from(["Jazz Night", "Jazz Trio"]));
        assert!(hits.iter().all(|h| !h.reason_label.contains("同藝術家")));
    }

    #[test]
    fn test_recommend_uses_shared_people_and_label() {
        let mut tracks = Vec::new();
        for (album, artist, genre, year) in [
            ("Source", "Ann", "Jazz", 1960),
            ("By Producer", "Bob", "Country", 1961),
            ("By Label", "Cid", "Jazz", 1962),
            ("Unrelated", "Dan", "Country", 1961),
        ] {
            for n in 1..=5 {
                tracks.push(TrackRecord::from_json_value(&serde_json::json!({
                    "id": format!("{album}-{n}"),
                    "path": format!("D:/Music/{album}/{n}.flac"),
                    "title": format!("{album} {n}"),
                    "artist": artist, "album": album, "genre": genre, "year": year, "duration": 200.0
                })));
            }
        }
        let catalog = LibraryCatalog::build_from_tracks(&mut tracks);
        let index = |title: &str| catalog.payload.albums.iter().position(|a| a.title == title).unwrap();

        let db = crate::db::LibraryDatabase::in_memory().unwrap();
        let credits = crate::credits::parse_credit_inputs(
            &["Source", "By Producer"].map(|album| {
                let artist = if album == "Source" { "Ann" } else { "Bob" };
                serde_json::json!({
                    "trackId": format!("{album}-1"),
                    "albumKey": canonical_album_key(false, None, album, artist),
                    "personName": "Rudy Van Gelder", "role": "producer", "roleRaw": "Producer"
                })
            }),
            "local_tag",
        );
        db.upsert_credits(&credits, &[]).unwrap();
        let (key, ids) = catalog.album_credit_lookup(index("Source"));
        let matches = db.compare_album_credits(&key, &ids, &[], None, usize::MAX).unwrap();
        let people = catalog.shared_people_signals(&matches);
        assert_eq!(people.keys().copied().collect::<Vec<_>>(), vec![index("By Producer")]);

        let labels = HashSet::from([index("By Label")]);
        let hits = catalog.recommend_similar_albums_with(
            index("Source"),
            8,
            &RecommendContext {
                shared_people: people,
                same_label: labels,
                label_name: "Blue Note".into(),
                ..Default::default()
            },
        );
        let reason = |title: &str| {
            hits.iter().find(|h| h.album_index as usize == index(title)).map(|h| h.reason_label.clone())
        };
        assert!(reason("By Producer").unwrap().contains("同一位製作人 Rudy Van Gelder"));
        assert!(reason("By Label").unwrap().contains("同廠牌同時期 Blue Note"));
        assert_eq!(reason("Unrelated"), None);
    }

    #[test]
    fn test_catalog_match_songs_and_resolve_m3u() {
        let mut tracks = vec![
            TrackRecord::from_json_value(&json!({
                "id": "loc_1",
                "filePath": r"D:\Music\Beyonce\Lemonade\01_Formation.flac",
                "title": "Formation",
                "artist": "Beyoncé",
                "album": "Lemonade",
                "formatName": "FLAC",
                "sampleRate": 44100,
                "bitsPerSample": 16,
                "duration": 206.0
            })),
            TrackRecord::from_json_value(&json!({
                "id": "tidal_55",
                "isTidal": true,
                "tidalId": "55",
                "tidalAlbumId": "9900",
                "title": "Formation (Live)",
                "artist": "Beyonce",
                "album": "Homecoming",
                "duration": 230.0
            })),
        ];
        let catalog = LibraryCatalog::build_from_tracks(&mut tracks);
        let hits = catalog.match_songs(&[
            SongMatchQuery {
                title: "Formation".to_string(),
                artist: "Beyonce".to_string(),
            },
            SongMatchQuery {
                title: "Formation".to_string(),
                artist: "Beyonce Cover Band".to_string(),
            },
        ]);
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().any(|h| h.kind == "local" && h.track_id == "loc_1" && h.album_index.is_some()));
        assert!(hits.iter().any(|h| h.kind == "tidal" && h.track_id == "tidal_55"));

        let m3u = "#EXTM3U\n#EXTINF:206,Beyoncé - Formation\nD:/Music/Beyonce/Lemonade/01_Formation.flac\n#EXTINF:180,Miles Davis - So What\nE:\\External\\01_So_What.wav\n";
        let resolved = catalog.resolve_m3u_entries(m3u);
        assert_eq!(resolved.len(), 2);
        assert!(resolved[0].matched_library);
        assert_eq!(resolved[0].id.as_deref(), Some("loc_1"));
        assert!(!resolved[1].matched_library);
        assert_eq!(resolved[1].artist, "Miles Davis");
        assert_eq!(resolved[1].title, "So What");
        assert_eq!(resolved[1].format_name, "WAV");
    }
}
