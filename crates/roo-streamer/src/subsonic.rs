use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, RwLock};
use std::time::{Instant, UNIX_EPOCH};

use axum::{
    body::{Body, Bytes},
    extract::{Path, RawQuery},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::stream::unfold;
use rand::Rng;
use roo_library::{LibraryDatabase, TrackRecord};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::server::{parse_range_header, resolve_cover_for_subsonic, serve_progressive_stream};
use crate::session::{get_progressive_session, start_progressive_stream, DspStreamOptions};

const SUBSONIC_API_VERSION: &str = "1.16.1";
const CATALOG_TTL_SECS: u64 = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubsonicConfig {
    pub enabled: bool,
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub use_dsp: bool,
}

impl Default for SubsonicConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            username: "rooplayer".to_string(),
            password: String::new(),
            use_dsp: false,
        }
    }
}

fn default_subsonic_dsd_order() -> u8 {
    5
}

fn default_subsonic_filter_phase() -> String {
    "precise-linear".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubsonicDspProfile {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub rate_mode: String,
    #[serde(default = "default_subsonic_filter_phase")]
    pub filter_phase: String,
    #[serde(default = "default_subsonic_dsd_order")]
    pub dsd_order: u8,
    #[serde(default)]
    pub dither: Option<String>,
    #[serde(default)]
    pub ultrasonic_filter: Option<String>,
    #[serde(default)]
    pub peq_json: Option<String>,
    #[serde(default)]
    pub conv_json: Option<String>,
    #[serde(default)]
    pub dop: bool,
    #[serde(default)]
    pub headroom_db: f64,
}

impl Default for SubsonicDspProfile {
    fn default() -> Self {
        Self {
            enabled: false,
            rate_mode: "native".to_string(),
            filter_phase: default_subsonic_filter_phase(),
            dsd_order: default_subsonic_dsd_order(),
            dither: Some("tpdf".to_string()),
            ultrasonic_filter: None,
            peq_json: None,
            conv_json: None,
            dop: false,
            headroom_db: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubsonicCatalogStats {
    pub track_count: usize,
    pub album_count: usize,
    pub artist_count: usize,
}

static SUBSONIC_DB: LazyLock<RwLock<Option<Arc<LibraryDatabase>>>> =
    LazyLock::new(|| RwLock::new(None));

static SUBSONIC_CONFIG: LazyLock<RwLock<SubsonicConfig>> =
    LazyLock::new(|| RwLock::new(SubsonicConfig::default()));

static SUBSONIC_DSP_PROFILE: LazyLock<RwLock<SubsonicDspProfile>> =
    LazyLock::new(|| RwLock::new(SubsonicDspProfile::default()));

struct CachedCatalogEntry {
    built_at: Instant,
    catalog: Arc<SubsonicCatalog>,
}

static SUBSONIC_CATALOG: LazyLock<RwLock<Option<CachedCatalogEntry>>> =
    LazyLock::new(|| RwLock::new(None));

pub fn register_subsonic_library(db: Arc<LibraryDatabase>) {
    if let Ok(mut w) = SUBSONIC_DB.write() {
        *w = Some(db);
    }
    invalidate_subsonic_catalog();
}

/// Folders of the registered music library.
pub(crate) fn library_folders() -> Vec<String> {
    let db = SUBSONIC_DB.read().ok().and_then(|g| g.clone());
    db.and_then(|db| db.get_folders().ok()).unwrap_or_default()
}

pub fn set_subsonic_config(cfg: SubsonicConfig) {
    if let Ok(mut w) = SUBSONIC_CONFIG.write() {
        *w = cfg;
    }
}

pub fn get_subsonic_config() -> SubsonicConfig {
    SUBSONIC_CONFIG
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn set_subsonic_dsp_profile(profile: SubsonicDspProfile) {
    if let Ok(mut w) = SUBSONIC_DSP_PROFILE.write() {
        *w = profile;
    }
}

pub fn get_subsonic_dsp_profile() -> SubsonicDspProfile {
    SUBSONIC_DSP_PROFILE
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn build_subsonic_dsp_options(song_path: &str, src_rate: u32, profile: &SubsonicDspProfile) -> DspStreamOptions {
    // DSD files are decimated to PCM first; their catalogue rate is the 1-bit rate
    let lower_path = song_path.to_ascii_lowercase();
    let base_rate = if lower_path.ends_with(".dsf") || lower_path.ends_with(".dff") {
        roo_decoder::DsdToPcmDecimator::new(src_rate).out_rate
    } else {
        src_rate.max(44_100)
    };
    let mode_lc = profile.rate_mode.trim().to_ascii_lowercase();
    let is_dsd = profile.enabled && matches!(mode_lc.as_str(), "dsd64" | "dsd128" | "dsd256" | "dsd512");

    let (target_rate, dsd_mode) = if !profile.enabled {
        (base_rate, None)
    } else if is_dsd {
        (0, Some(mode_lc))
    } else if let Some(mult_str) = mode_lc.strip_suffix('x') {
        let mult = mult_str.parse::<u32>().unwrap_or(1).clamp(1, 16);
        (base_rate.saturating_mul(mult).min(384_000), None)
    } else if let Ok(explicit_rate) = mode_lc.parse::<u32>() {
        (explicit_rate.clamp(44_100, 384_000), None)
    } else {
        (base_rate, None)
    };

    DspStreamOptions {
        file_path: song_path.to_string(),
        start_sec: 0.0,
        target_rate,
        dsd_mode,
        dsd_order: profile.dsd_order.max(1),
        filter_phase: if profile.filter_phase.trim().is_empty() {
            default_subsonic_filter_phase()
        } else {
            profile.filter_phase.clone()
        },
        peq_json: profile.peq_json.clone().filter(|s| !s.trim().is_empty()),
        conv_json: profile.conv_json.clone().filter(|s| !s.trim().is_empty()),
        ultrasonic_filter: profile.ultrasonic_filter.clone().filter(|s| !s.trim().is_empty()),
        dop: Some(profile.dop),
        dsd_48k: None,
        dither: profile.dither.clone().filter(|s| !s.trim().is_empty()),
        gain_db: None,
        pcm_bits: None,
        gapless: None,
        dsp_extra_json: (profile.headroom_db < 0.0)
            .then(|| serde_json::json!({ "headroomDb": profile.headroom_db }).to_string()),
    }
}

pub fn invalidate_subsonic_catalog() {
    if let Ok(mut w) = SUBSONIC_CATALOG.write() {
        *w = None;
    }
}

pub fn get_subsonic_stats() -> SubsonicCatalogStats {
    if !get_subsonic_config().enabled {
        return SubsonicCatalogStats::default();
    }
    get_or_build_catalog()
        .map(|c| SubsonicCatalogStats {
            track_count: c.songs.len(),
            album_count: c.albums.len(),
            artist_count: c.artists.len(),
        })
        .unwrap_or_default()
}

/// Deterministic FNV-1a 64-bit hex ID so Subsonic IDs stay stable across restarts.
fn fnv1a_id(prefix: &str, key: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in key.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{}-{:016x}", prefix, h)
}

/// Pure-Rust RFC 1321 MD5 digest rendered as lowercase hex.
pub fn md5_hex(input: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee,
        0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
        0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa,
        0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
        0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05,
        0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039,
        0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
        0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(((input.len() + 8) / 64 + 1) * 64);
    msg.extend_from_slice(input);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            let off = i * 4;
            *word = u32::from_le_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = String::with_capacity(32);
    for w in [a0, b0, c0, d0] {
        for b in w.to_le_bytes() {
            out.push_str(&format!("{:02x}", b));
        }
    }
    out
}

fn decode_subsonic_password_param(raw: &str) -> String {
    if let Some(hex_str) = raw.strip_prefix("enc:") {
        if hex_str.len() % 2 == 0 {
            let mut bytes = Vec::with_capacity(hex_str.len() / 2);
            let mut valid = true;
            for pair in hex_str.as_bytes().chunks_exact(2) {
                if let Ok(s) = std::str::from_utf8(pair) {
                    if let Ok(val) = u8::from_str_radix(s, 16) {
                        bytes.push(val);
                        continue;
                    }
                }
                valid = false;
                break;
            }
            if valid {
                if let Ok(decoded) = String::from_utf8(bytes) {
                    return decoded;
                }
            }
        }
    }
    raw.to_string()
}

pub fn verify_subsonic_auth(params: &HashMap<String, String>, cfg: &SubsonicConfig) -> Result<(), (i64, &'static str)> {
    if !cfg.enabled {
        return Err((50, "OpenSubsonic server is disabled in rooPlayer settings"));
    }
    if cfg.username.trim().is_empty() || cfg.password.is_empty() {
        return Err((40, "Server credentials are not configured"));
    }
    let user = params.get("u").map(|s| s.as_str()).unwrap_or("");
    if user != cfg.username {
        return Err((40, "Wrong username or password"));
    }

    if let (Some(token), Some(salt)) = (params.get("t"), params.get("s")) {
        if !token.is_empty() && !salt.is_empty() {
            let expected = md5_hex(format!("{}{}", cfg.password, salt).as_bytes());
            if token.eq_ignore_ascii_case(&expected) {
                return Ok(());
            }
            return Err((40, "Wrong username or password"));
        }
    }

    if let Some(raw_pw) = params.get("p") {
        let decoded = decode_subsonic_password_param(raw_pw);
        if decoded == cfg.password {
            return Ok(());
        }
        return Err((40, "Wrong username or password"));
    }

    Err((10, "Required authentication parameter is missing"))
}

#[derive(Debug, Clone)]
struct SubsonicSong {
    id: String,
    album_id: String,
    artist_id: String,
    title: String,
    album: String,
    artist: String,
    track_number: u32,
    disc_number: u32,
    year: Option<u32>,
    genre: String,
    duration_secs: u64,
    size_bytes: u64,
    bit_rate_kbps: u32,
    sampling_rate: u32,
    bit_depth: u32,
    channel_count: u32,
    suffix: String,
    content_type: String,
    path: String,
    cover_path: Option<String>,
    created_iso: String,
}

#[derive(Debug, Clone)]
struct SubsonicAlbum {
    id: String,
    artist_id: String,
    name: String,
    artist: String,
    year: Option<u32>,
    genre: String,
    duration_secs: u64,
    song_count: usize,
    cover_path: Option<String>,
    sample_track_path: String,
    created_iso: String,
    date_added: u64,
    song_ids: Vec<String>,
}

#[derive(Debug, Clone)]
struct SubsonicArtist {
    id: String,
    name: String,
    album_ids: Vec<String>,
    cover_id: Option<String>,
}

#[derive(Debug, Clone)]
struct SubsonicGenre {
    name: String,
    song_count: usize,
    album_count: usize,
}

struct SubsonicCatalog {
    artists: Vec<SubsonicArtist>,
    albums: Vec<SubsonicAlbum>,
    songs: Vec<SubsonicSong>,
    genres: Vec<SubsonicGenre>,
    artist_idx: HashMap<String, usize>,
    album_idx: HashMap<String, usize>,
    song_idx: HashMap<String, usize>,
}

fn format_unix_iso8601(secs: u64) -> String {
    // Civil date from unix seconds (Howard Hinnant's algorithm)
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let h = rem / 3600;
    let m = (rem % 3600) / 60;
    let s = rem % 60;

    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = y + if mo <= 2 { 1 } else { 0 };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z", yr, mo, d, h, m, s)
}

fn infer_audio_mime_and_suffix(path: &str, format_hint: &str) -> (String, String) {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format_hint.trim().to_ascii_lowercase());

    let mime = match ext.as_str() {
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "aif" | "aiff" | "aifc" => "audio/aiff",
        "mp3" => "audio/mpeg",
        "m4a" | "aac" | "alac" | "mp4" => "audio/mp4",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/opus",
        "dsf" => "audio/x-dsf",
        "dff" => "audio/x-dff",
        "wv" => "audio/x-wavpack",
        "ape" => "audio/x-ape",
        "wma" => "audio/x-ms-wma",
        _ => "application/octet-stream",
    };
    let suffix = if ext.is_empty() { "bin".to_string() } else { ext };
    (suffix, mime.to_string())
}

fn normalize_album_dir_for_grouping(raw_path: &str) -> String {
    let norm = raw_path.trim().replace('\\', "/");
    let Some(slash_idx) = norm.rfind('/') else {
        return String::new();
    };
    if slash_idx == 0 {
        return String::new();
    }
    let dir = norm[..slash_idx].trim_end_matches('/');
    let Some(leaf_idx) = dir.rfind('/') else {
        return dir.to_ascii_lowercase();
    };
    let leaf = dir[leaf_idx + 1..].trim();
    let lower_leaf = leaf.to_ascii_lowercase();

    // Strip standalone CD1 / Disc 2 / Part 1 subfolder
    if is_disc_part_token(&lower_leaf) {
        return dir[..leaf_idx].trim_end_matches('/').to_ascii_lowercase();
    }

    // Strip trailing "-Part-1", "(Disc 2)", "-CD1" from album subfolder name
    let mut trimmed = leaf.to_string();
    loop {
        let lower = trimmed.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        // Match trailing separator + token + digits (+ optional ')' or ']')
        let mut stripped = None;
        for pat in ["part", "disc", "disk", "sacd", "cd", "pt", "lp"] {
            if let Some(pos) = lower.rfind(pat) {
                if pos > 0 && matches!(bytes[pos - 1], b' ' | b'-' | b'_' | b'.' | b'(' | b'[') {
                    let after = lower[pos + pat.len()..].trim_matches(|c: char| matches!(c, ' ' | '-' | '_' | '.' | ')' | ']'));
                    if !after.is_empty() && after.chars().all(|c| c.is_ascii_digit()) {
                        let cand = trimmed[..pos].trim_end_matches(|c: char| matches!(c, ' ' | '-' | '_' | '.' | '(' | '['));
                        if !cand.is_empty() {
                            stripped = Some(cand.to_string());
                            break;
                        }
                    }
                }
            }
        }
        if let Some(next) = stripped {
            trimmed = next;
        } else {
            break;
        }
    }
    if trimmed.len() < leaf.len() && !trimmed.is_empty() {
        format!("{}/{}", &dir[..leaf_idx], trimmed).to_ascii_lowercase()
    } else {
        dir.to_ascii_lowercase()
    }
}

fn is_disc_part_token(s: &str) -> bool {
    for pat in ["cd", "disc", "disk", "part", "pt", "lp", "sacd"] {
        if let Some(rest) = s.strip_prefix(pat) {
            let trimmed = rest.trim_start_matches(|c: char| matches!(c, ' ' | '-' | '_' | '.'));
            if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    if let Some(rest) = s.strip_prefix("side") {
        let trimmed = rest.trim_start_matches(|c: char| matches!(c, ' ' | '-' | '_' | '.'));
        if matches!(trimmed, "a" | "b" | "c" | "d" | "1" | "2" | "3" | "4") {
            return true;
        }
    }
    false
}

fn is_unknown_str(s: &str) -> bool {
    let t = s.trim();
    t.is_empty() || t.eq_ignore_ascii_case("unknown") || t.eq_ignore_ascii_case("unknown artist") || t.eq_ignore_ascii_case("unknown album")
}

impl SubsonicCatalog {
    fn build_from_tracks(tracks: Vec<TrackRecord>) -> Self {
        let local_tracks: Vec<TrackRecord> = tracks
            .into_iter()
            .filter(|t| !t.is_tidal && !t.path.trim().is_empty())
            .collect();

        let mut album_map: HashMap<String, usize> = HashMap::new();
        let mut artist_map: HashMap<String, usize> = HashMap::new();
        let mut genre_stats: HashMap<String, (usize, std::collections::HashSet<String>)> = HashMap::new();

        let mut songs = Vec::with_capacity(local_tracks.len());
        let mut albums: Vec<SubsonicAlbum> = Vec::new();
        let mut artists: Vec<SubsonicArtist> = Vec::new();
        let mut song_idx = HashMap::with_capacity(local_tracks.len());

        for t in local_tracks {
            let effective_artist = if !is_unknown_str(&t.album_artist) {
                t.album_artist.trim().to_string()
            } else if !is_unknown_str(&t.artist) {
                t.artist.trim().to_string()
            } else {
                "Unknown Artist".to_string()
            };
            let track_artist = if !is_unknown_str(&t.artist) {
                t.artist.trim().to_string()
            } else {
                effective_artist.clone()
            };
            let album_title = if !t.album.trim().is_empty() {
                t.album.trim().to_string()
            } else {
                "Unknown Album".to_string()
            };
            let album_dir = normalize_album_dir_for_grouping(&t.path);
            let album_group_key = if !album_dir.is_empty() && !album_title.eq_ignore_ascii_case("unknown album") {
                format!("dir::{}::{}", album_dir, album_title.to_ascii_lowercase())
            } else {
                format!("meta::{}::{}", album_title.to_ascii_lowercase(), effective_artist.to_ascii_lowercase())
            };

            let artist_key = effective_artist.to_ascii_lowercase();
            let a_idx = if let Some(&idx) = artist_map.get(&artist_key) {
                idx
            } else {
                let id = fnv1a_id("ar", &artist_key);
                let idx = artists.len();
                artists.push(SubsonicArtist {
                    id,
                    name: effective_artist.clone(),
                    album_ids: Vec::new(),
                    cover_id: None,
                });
                artist_map.insert(artist_key, idx);
                idx
            };
            let artist_id = artists[a_idx].id.clone();

            let alb_idx = if let Some(&idx) = album_map.get(&album_group_key) {
                idx
            } else {
                let id = fnv1a_id("al", &album_group_key);
                let idx = albums.len();
                albums.push(SubsonicAlbum {
                    id: id.clone(),
                    artist_id: artist_id.clone(),
                    name: album_title.clone(),
                    artist: effective_artist.clone(),
                    year: t.year,
                    genre: if is_unknown_str(&t.genre) { String::new() } else { t.genre.trim().to_string() },
                    duration_secs: 0,
                    song_count: 0,
                    cover_path: t.cover_path.clone(),
                    sample_track_path: t.path.clone(),
                    created_iso: format_unix_iso8601(t.date_added),
                    date_added: t.date_added,
                    song_ids: Vec::new(),
                });
                artists[a_idx].album_ids.push(id.clone());
                if artists[a_idx].cover_id.is_none() {
                    artists[a_idx].cover_id = Some(id);
                }
                album_map.insert(album_group_key, idx);
                idx
            };

            let song_id = format!("tr-{}", t.id);
            let duration_secs = t.duration.max(0.0).round() as u64;
            let est_bytes = duration_secs
                .saturating_mul(t.sample_rate.max(44_100) as u64)
                .saturating_mul(t.bits_per_sample.max(16) as u64)
                .saturating_mul(2)
                / 8;
            let (suffix, content_type) = infer_audio_mime_and_suffix(&t.path, &t.format);
            let bit_rate_kbps = ((t.sample_rate.max(8_000) as u64 * t.bits_per_sample.max(1) as u64 * 2) / 1000)
                .max(128) as u32;
            let genre = if is_unknown_str(&t.genre) { String::new() } else { t.genre.trim().to_string() };

            let album_id = albums[alb_idx].id.clone();
            albums[alb_idx].song_count += 1;
            albums[alb_idx].duration_secs += duration_secs;
            if albums[alb_idx].cover_path.is_none() && t.cover_path.is_some() {
                albums[alb_idx].cover_path = t.cover_path.clone();
            }
            if albums[alb_idx].year.is_none() && t.year.is_some() {
                albums[alb_idx].year = t.year;
            }
            if albums[alb_idx].genre.is_empty() && !genre.is_empty() {
                albums[alb_idx].genre = genre.clone();
            }
            if t.date_added > albums[alb_idx].date_added {
                albums[alb_idx].date_added = t.date_added;
                albums[alb_idx].created_iso = format_unix_iso8601(t.date_added);
            }
            albums[alb_idx].song_ids.push(song_id.clone());

            if !genre.is_empty() {
                let entry = genre_stats.entry(genre.clone()).or_insert_with(|| (0, std::collections::HashSet::new()));
                entry.0 += 1;
                entry.1.insert(album_id.clone());
            }

            let s_idx = songs.len();
            song_idx.insert(song_id.clone(), s_idx);
            songs.push(SubsonicSong {
                id: song_id,
                album_id,
                artist_id,
                title: t.title,
                album: album_title,
                artist: track_artist,
                track_number: t.track_number.unwrap_or(1),
                disc_number: t.disk_number.unwrap_or(1),
                year: t.year,
                genre,
                duration_secs,
                size_bytes: est_bytes,
                bit_rate_kbps,
                sampling_rate: t.sample_rate,
                bit_depth: t.bits_per_sample,
                channel_count: 2,
                suffix,
                content_type,
                path: t.path,
                cover_path: t.cover_path,
                created_iso: format_unix_iso8601(t.date_added),
            });
        }

        // Sort songs inside each album by (disc_number, track_number, title)
        for alb in &mut albums {
            alb.song_ids.sort_by(|a, b| {
                let sa = &songs[song_idx[a]];
                let sb = &songs[song_idx[b]];
                sa.disc_number
                    .cmp(&sb.disc_number)
                    .then_with(|| sa.track_number.cmp(&sb.track_number))
                    .then_with(|| sa.title.to_ascii_lowercase().cmp(&sb.title.to_ascii_lowercase()))
            });
        }

        artists.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
        let mut artist_idx_lookup = HashMap::with_capacity(artists.len());
        for (i, a) in artists.iter().enumerate() {
            artist_idx_lookup.insert(a.id.clone(), i);
        }

        let mut album_idx_lookup = HashMap::with_capacity(albums.len());
        for (i, al) in albums.iter().enumerate() {
            album_idx_lookup.insert(al.id.clone(), i);
        }

        let mut genres: Vec<SubsonicGenre> = genre_stats
            .into_iter()
            .map(|(name, (song_count, alb_set))| SubsonicGenre {
                name,
                song_count,
                album_count: alb_set.len(),
            })
            .collect();
        genres.sort_by(|a, b| b.song_count.cmp(&a.song_count).then_with(|| a.name.cmp(&b.name)));

        Self {
            artists,
            albums,
            songs,
            genres,
            artist_idx: artist_idx_lookup,
            album_idx: album_idx_lookup,
            song_idx,
        }
    }

    fn song_to_json(&self, s: &SubsonicSong) -> Value {
        let mut obj = Map::new();
        obj.insert("id".into(), json!(s.id));
        obj.insert("parent".into(), json!(s.album_id));
        obj.insert("isDir".into(), json!(false));
        obj.insert("title".into(), json!(s.title));
        obj.insert("album".into(), json!(s.album));
        obj.insert("artist".into(), json!(s.artist));
        obj.insert("track".into(), json!(s.track_number));
        obj.insert("discNumber".into(), json!(s.disc_number));
        if let Some(y) = s.year {
            obj.insert("year".into(), json!(y));
        }
        if !s.genre.is_empty() {
            obj.insert("genre".into(), json!(s.genre));
        }
        obj.insert("coverArt".into(), json!(s.album_id));
        obj.insert("size".into(), json!(s.size_bytes));
        obj.insert("contentType".into(), json!(s.content_type));
        obj.insert("suffix".into(), json!(s.suffix));
        obj.insert("duration".into(), json!(s.duration_secs));
        obj.insert("bitRate".into(), json!(s.bit_rate_kbps));
        obj.insert("samplingRate".into(), json!(s.sampling_rate));
        obj.insert("bitDepth".into(), json!(s.bit_depth));
        obj.insert("channelCount".into(), json!(s.channel_count));
        obj.insert("path".into(), json!(s.path));
        obj.insert("created".into(), json!(s.created_iso));
        obj.insert("albumId".into(), json!(s.album_id));
        obj.insert("artistId".into(), json!(s.artist_id));
        obj.insert("type".into(), json!("music"));
        obj.insert("isVideo".into(), json!(false));
        obj.insert("mediaType".into(), json!("song"));
        Value::Object(obj)
    }

    fn album_to_json(&self, a: &SubsonicAlbum, include_songs: bool) -> Value {
        let mut obj = Map::new();
        obj.insert("id".into(), json!(a.id));
        obj.insert("parent".into(), json!(a.artist_id));
        obj.insert("isDir".into(), json!(true));
        obj.insert("title".into(), json!(a.name));
        obj.insert("name".into(), json!(a.name));
        obj.insert("album".into(), json!(a.name));
        obj.insert("artist".into(), json!(a.artist));
        obj.insert("displayArtist".into(), json!(a.artist));
        if let Some(y) = a.year {
            obj.insert("year".into(), json!(y));
        }
        if !a.genre.is_empty() {
            obj.insert("genre".into(), json!(a.genre));
        }
        obj.insert("coverArt".into(), json!(a.id));
        obj.insert("songCount".into(), json!(a.song_count));
        obj.insert("duration".into(), json!(a.duration_secs));
        obj.insert("created".into(), json!(a.created_iso));
        obj.insert("artistId".into(), json!(a.artist_id));
        obj.insert("mediaType".into(), json!("album"));
        if include_songs {
            let song_list: Vec<Value> = a
                .song_ids
                .iter()
                .filter_map(|sid| self.song_idx.get(sid).map(|&i| self.song_to_json(&self.songs[i])))
                .collect();
            obj.insert("song".into(), Value::Array(song_list));
        }
        Value::Object(obj)
    }

    fn artist_to_json(&self, a: &SubsonicArtist, include_albums: bool) -> Value {
        let mut obj = Map::new();
        obj.insert("id".into(), json!(a.id));
        obj.insert("name".into(), json!(a.name));
        obj.insert("albumCount".into(), json!(a.album_ids.len()));
        if let Some(cid) = &a.cover_id {
            obj.insert("coverArt".into(), json!(cid));
        }
        obj.insert("mediaType".into(), json!("artist"));
        if include_albums {
            let album_list: Vec<Value> = a
                .album_ids
                .iter()
                .filter_map(|aid| self.album_idx.get(aid).map(|&i| self.album_to_json(&self.albums[i], false)))
                .collect();
            obj.insert("album".into(), Value::Array(album_list));
        }
        Value::Object(obj)
    }
}

fn get_or_build_catalog() -> Option<Arc<SubsonicCatalog>> {
    if let Ok(read) = SUBSONIC_CATALOG.read() {
        if let Some(entry) = read.as_ref() {
            if entry.built_at.elapsed().as_secs() < CATALOG_TTL_SECS {
                return Some(entry.catalog.clone());
            }
        }
    }

    let db = SUBSONIC_DB.read().ok().and_then(|g| g.clone())?;
    let tracks = db.get_all_tracks().ok()?;
    let catalog = Arc::new(SubsonicCatalog::build_from_tracks(tracks));
    if let Ok(mut write) = SUBSONIC_CATALOG.write() {
        *write = Some(CachedCatalogEntry {
            built_at: Instant::now(),
            catalog: catalog.clone(),
        });
    }
    Some(catalog)
}

fn url_decode_component(s: &str) -> String {
    let plus_replaced = s.replace('+', " ");
    let bytes = plus_replaced.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_urlencoded_into(raw: &str, out: &mut HashMap<String, String>) {
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=') {
            out.insert(url_decode_component(k), url_decode_component(v));
        } else {
            out.insert(url_decode_component(pair), String::new());
        }
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn singular_xml_child_name(parent: &str, key: &str) -> String {
    match (parent, key) {
        ("musicFolders", "musicFolder") => "musicFolder".to_string(),
        ("indexes", "index") => "index".to_string(),
        ("artists", "index") => "index".to_string(),
        ("genres", "genre") => "genre".to_string(),
        ("openSubsonicExtensions", _) => "openSubsonicExtensions".to_string(),
        _ => key.to_string(),
    }
}

fn write_xml_element(buf: &mut String, tag: &str, obj: &Map<String, Value>) {
    buf.push('<');
    buf.push_str(tag);
    if tag == "subsonic-response" {
        buf.push_str(r#" xmlns="http://subsonic.org/restapi""#);
    }

    let mut children: Vec<(&String, &Value)> = Vec::new();
    let mut text_value: Option<&str> = None;

    for (k, v) in obj {
        if tag == "genre" && k == "value" {
            if let Some(s) = v.as_str() {
                text_value = Some(s);
                continue;
            }
        }
        match v {
            Value::Null => {}
            Value::Bool(b) => {
                buf.push(' ');
                buf.push_str(k);
                buf.push_str(if *b { "=\"true\"" } else { "=\"false\"" });
            }
            Value::Number(n) => {
                buf.push(' ');
                buf.push_str(k);
                buf.push_str("=\"");
                buf.push_str(&n.to_string());
                buf.push('"');
            }
            Value::String(s) => {
                buf.push(' ');
                buf.push_str(k);
                buf.push_str("=\"");
                buf.push_str(&xml_escape(s));
                buf.push('"');
            }
            Value::Object(_) | Value::Array(_) => children.push((k, v)),
        }
    }

    if children.is_empty() && text_value.is_none() {
        buf.push_str("/>");
        return;
    }

    buf.push('>');
    if let Some(txt) = text_value {
        buf.push_str(&xml_escape(txt));
    }
    for (k, v) in children {
        match v {
            Value::Object(child_map) => write_xml_element(buf, k, child_map),
            Value::Array(arr) => {
                let child_tag = singular_xml_child_name(tag, k);
                for item in arr {
                    if let Value::Object(item_map) = item {
                        write_xml_element(buf, &child_tag, item_map);
                    } else if let Some(s) = item.as_str() {
                        buf.push('<');
                        buf.push_str(&child_tag);
                        buf.push('>');
                        buf.push_str(&xml_escape(s));
                        buf.push_str("</");
                        buf.push_str(&child_tag);
                        buf.push('>');
                    }
                }
            }
            _ => {}
        }
    }
    buf.push_str("</");
    buf.push_str(tag);
    buf.push('>');
}

fn format_subsonic_response(params: &HashMap<String, String>, payload: Map<String, Value>, status: &str) -> Response {
    let mut root_obj = Map::new();
    root_obj.insert("status".into(), json!(status));
    root_obj.insert("version".into(), json!(SUBSONIC_API_VERSION));
    root_obj.insert("type".into(), json!("rooPlayer"));
    root_obj.insert("serverVersion".into(), json!(env!("CARGO_PKG_VERSION")));
    root_obj.insert("openSubsonic".into(), json!(true));
    for (k, v) in payload {
        root_obj.insert(k, v);
    }

    let fmt = params.get("f").map(|s| s.to_ascii_lowercase()).unwrap_or_else(|| "xml".to_string());
    if fmt == "json" || fmt == "jsonp" {
        let envelope = json!({ "subsonic-response": Value::Object(root_obj) });
        let body_str = serde_json::to_string(&envelope).unwrap_or_else(|_| "{}".to_string());
        if fmt == "jsonp" {
            if let Some(cb) = params.get("callback").filter(|s| !s.is_empty()) {
                let safe_cb: String = cb.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.').collect();
                let mut resp = (StatusCode::OK, format!("{}({});", safe_cb, body_str)).into_response();
                resp.headers_mut().insert(header::CONTENT_TYPE, "application/javascript; charset=utf-8".parse().unwrap());
                resp.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
                return resp;
            }
        }
        let mut resp = (StatusCode::OK, body_str).into_response();
        resp.headers_mut().insert(header::CONTENT_TYPE, "application/json; charset=utf-8".parse().unwrap());
        resp.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
        return resp;
    }

    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
    write_xml_element(&mut xml, "subsonic-response", &root_obj);
    let mut resp = (StatusCode::OK, xml).into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, "application/xml; charset=utf-8".parse().unwrap());
    resp.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    resp
}

fn subsonic_ok(params: &HashMap<String, String>, payload: Map<String, Value>) -> Response {
    format_subsonic_response(params, payload, "ok")
}

fn subsonic_err(params: &HashMap<String, String>, code: i64, message: &str) -> Response {
    let mut payload = Map::new();
    payload.insert("error".into(), json!({ "code": code, "message": message }));
    format_subsonic_response(params, payload, "failed")
}

fn param_usize(params: &HashMap<String, String>, key: &str, default_val: usize, max_val: usize) -> usize {
    params
        .get(key)
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(default_val)
        .min(max_val)
}

fn index_bucket_char(name: &str) -> String {
    let first = name.trim().chars().next().unwrap_or('#');
    if first.is_ascii_alphabetic() {
        first.to_ascii_uppercase().to_string()
    } else {
        "#".to_string()
    }
}

fn build_artist_indexes(catalog: &SubsonicCatalog) -> Vec<Value> {
    let mut buckets: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for artist in &catalog.artists {
        let key = index_bucket_char(&artist.name);
        buckets
            .entry(key)
            .or_default()
            .push(catalog.artist_to_json(artist, false));
    }
    buckets
        .into_iter()
        .map(|(name, list)| json!({ "name": name, "artist": list }))
        .collect()
}

fn select_album_indices(catalog: &SubsonicCatalog, params: &HashMap<String, String>) -> Vec<usize> {
    let list_type = params.get("type").map(|s| s.as_str()).unwrap_or("newest");
    let mut indices: Vec<usize> = (0..catalog.albums.len()).collect();

    match list_type {
        "alphabeticalByName" => {
            indices.sort_by(|&a, &b| {
                catalog.albums[a]
                    .name
                    .to_ascii_lowercase()
                    .cmp(&catalog.albums[b].name.to_ascii_lowercase())
            });
        }
        "alphabeticalByArtist" => {
            indices.sort_by(|&a, &b| {
                catalog.albums[a]
                    .artist
                    .to_ascii_lowercase()
                    .cmp(&catalog.albums[b].artist.to_ascii_lowercase())
                    .then_with(|| catalog.albums[a].name.to_ascii_lowercase().cmp(&catalog.albums[b].name.to_ascii_lowercase()))
            });
        }
        "byYear" => {
            let from_y = params.get("fromYear").and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
            let to_y = params.get("toYear").and_then(|s| s.parse::<u32>().ok()).unwrap_or(9999);
            let (lo, hi) = if from_y <= to_y { (from_y, to_y) } else { (to_y, from_y) };
            indices.retain(|&i| catalog.albums[i].year.map(|y| y >= lo && y <= hi).unwrap_or(false));
            indices.sort_by(|&a, &b| {
                if from_y <= to_y {
                    catalog.albums[a].year.cmp(&catalog.albums[b].year)
                } else {
                    catalog.albums[b].year.cmp(&catalog.albums[a].year)
                }
            });
        }
        "byGenre" => {
            let genre_q = params.get("genre").map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
            if !genre_q.is_empty() {
                indices.retain(|&i| catalog.albums[i].genre.to_ascii_lowercase() == genre_q);
            }
        }
        "random" => {
            use rand::seq::SliceRandom;
            let mut rng = rand::thread_rng();
            indices.shuffle(&mut rng);
        }
        // "newest", "recent", "frequent", "highest", fallback
        _ => {
            indices.sort_by(|&a, &b| {
                catalog.albums[b]
                    .date_added
                    .cmp(&catalog.albums[a].date_added)
                    .then_with(|| catalog.albums[a].name.to_ascii_lowercase().cmp(&catalog.albums[b].name.to_ascii_lowercase()))
            });
        }
    }

    let offset = param_usize(params, "offset", 0, usize::MAX);
    let size = param_usize(params, "size", 20, 500);
    indices.into_iter().skip(offset).take(size).collect()
}

async fn handle_subsonic_stream(
    catalog: &SubsonicCatalog,
    params: &HashMap<String, String>,
    req_headers: &HeaderMap,
    method_http: axum::http::Method,
    cfg: &SubsonicConfig,
    is_download: bool,
) -> Response {
    let Some(id) = params.get("id").filter(|s| !s.is_empty()) else {
        return subsonic_err(params, 10, "Required parameter 'id' is missing");
    };
    let Some(&s_idx) = catalog.song_idx.get(id) else {
        return subsonic_err(params, 70, "Requested song was not found");
    };
    let song = &catalog.songs[s_idx];

    // Progressive rooDSP path (only for `stream` when user explicitly opted in)
    if !is_download && cfg.use_dsp {
        let profile = get_subsonic_dsp_profile();
        let opts = build_subsonic_dsp_options(&song.path, song.sampling_rate, &profile);
        let token = format!("subsonic_{}_{}", song.id, fnv1a_id("dsp", &opts.cache_key()));
        let session = if let Some(existing) = get_progressive_session(&token) {
            if !existing.is_cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                Some(existing)
            } else {
                None
            }
        } else {
            None
        };
        let session = match session {
            Some(s) => s,
            None => {
                let opts_clone = opts.clone();
                let token_clone = token.clone();
                match tokio::task::spawn_blocking(move || start_progressive_stream(&opts_clone, &token_clone)).await {
                    Ok(Ok(s)) => s,
                    Ok(Err(e)) => {
                        tracing::warn!("[OpenSubsonic] Progressive DSP stream failed for {}: {}", song.path, e);
                        return subsonic_err(params, 0, &format!("DSP stream failed: {}", e));
                    }
                    Err(e) => {
                        return subsonic_err(params, 0, &format!("DSP task join failed: {}", e));
                    }
                }
            }
        };
        return serve_progressive_stream(&session, method_http, req_headers).await;
    }

    let path = PathBuf::from(&song.path);
    let Ok(meta) = tokio::fs::metadata(&path).await else {
        return subsonic_err(params, 70, "Audio file not accessible on disk");
    };
    let total_len = meta.len();
    if total_len == 0 {
        return subsonic_err(params, 70, "Audio file is empty");
    }

    let range_hdr = req_headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let (status, start, end) = if let Some(r_str) = range_hdr {
        if let Some((s, e)) = parse_range_header(r_str, total_len) {
            (StatusCode::PARTIAL_CONTENT, s, e)
        } else {
            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        }
    } else {
        (StatusCode::OK, 0, total_len - 1)
    };

    let Ok(mut file) = tokio::fs::File::open(&path).await else {
        return subsonic_err(params, 70, "Failed to open audio file");
    };
    if start > 0 && file.seek(std::io::SeekFrom::Start(start)).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }

    let slice_len = end - start + 1;
    let body_stream = unfold((file, slice_len), |(mut f, remaining)| async move {
        if remaining == 0 {
            return None;
        }
        let to_read = (remaining as usize).min(65_536);
        let mut buf = vec![0u8; to_read];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), (f, remaining - n as u64)))
            }
            Err(e) => Some((Err(e), (f, 0))),
        }
    });

    let mut resp = Response::new(Body::from_stream(body_stream));
    *resp.status_mut() = status;
    let headers = resp.headers_mut();
    if let Ok(ct) = song.content_type.parse() {
        headers.insert(header::CONTENT_TYPE, ct);
    } else {
        headers.insert(header::CONTENT_TYPE, "application/octet-stream".parse().unwrap());
    }
    headers.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
    headers.insert(header::CONTENT_LENGTH, slice_len.to_string().parse().unwrap());
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    if status == StatusCode::PARTIAL_CONTENT {
        headers.insert(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{}", start, end, total_len).parse().unwrap(),
        );
    }
    if is_download {
        let filename = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("audio")
            .replace('"', "");
        if let Ok(cd) = format!("attachment; filename=\"{}\"", filename).parse() {
            headers.insert(header::CONTENT_DISPOSITION, cd);
        }
    }
    resp
}

async fn handle_subsonic_cover_art(catalog: &SubsonicCatalog, params: &HashMap<String, String>) -> Response {
    let id = params.get("id").map(|s| s.as_str()).unwrap_or("");
    let size = params.get("size").and_then(|s| s.parse::<u32>().ok()).or(Some(360));

    let (cover_path, file_path) = if let Some(&a_idx) = catalog.album_idx.get(id) {
        let alb = &catalog.albums[a_idx];
        (alb.cover_path.clone(), Some(alb.sample_track_path.clone()))
    } else if let Some(&s_idx) = catalog.song_idx.get(id) {
        let s = &catalog.songs[s_idx];
        (s.cover_path.clone(), Some(s.path.clone()))
    } else if let Some(&ar_idx) = catalog.artist_idx.get(id) {
        let ar = &catalog.artists[ar_idx];
        if let Some(first_alb_id) = ar.album_ids.first() {
            if let Some(&a_idx) = catalog.album_idx.get(first_alb_id) {
                let alb = &catalog.albums[a_idx];
                (alb.cover_path.clone(), Some(alb.sample_track_path.clone()))
            } else {
                (Some("__rooplayer_app_icon__".to_string()), None)
            }
        } else {
            (Some("__rooplayer_app_icon__".to_string()), None)
        }
    } else {
        (Some("__rooplayer_app_icon__".to_string()), None)
    };

    let final_cover = cover_path.or_else(|| Some("__rooplayer_app_icon__".to_string()));
    resolve_cover_for_subsonic(final_cover, file_path, size).await
}

pub async fn handle_subsonic_rest(
    Path(raw_method): Path<String>,
    method_http: axum::http::Method,
    RawQuery(raw_query): RawQuery,
    req_headers: HeaderMap,
    body_bytes: Bytes,
) -> Response {
    let mut params: HashMap<String, String> = HashMap::new();
    if let Some(q) = raw_query.as_deref() {
        parse_urlencoded_into(q, &mut params);
    }
    if !body_bytes.is_empty() {
        let is_form = req_headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|ct| ct.to_ascii_lowercase().contains("application/x-www-form-urlencoded"))
            .unwrap_or(true);
        if is_form {
            if let Ok(body_str) = std::str::from_utf8(&body_bytes) {
                parse_urlencoded_into(body_str, &mut params);
            }
        }
    }

    let method = raw_method.strip_suffix(".view").unwrap_or(&raw_method);
    let cfg = get_subsonic_config();
    if let Err((code, msg)) = verify_subsonic_auth(&params, &cfg) {
        return subsonic_err(&params, code, msg);
    }

    dispatch_subsonic_method(method, &params, &req_headers, method_http, &cfg).await
}

async fn dispatch_subsonic_method(
    method: &str,
    params: &HashMap<String, String>,
    req_headers: &HeaderMap,
    method_http: axum::http::Method,
    cfg: &SubsonicConfig,
) -> Response {
    match method {
        "ping" | "scrobble" | "setRating" | "star" | "unstar" | "savePlayQueue" => {
            subsonic_ok(params, Map::new())
        }
        "getLicense" => {
            let mut p = Map::new();
            p.insert("license".into(), json!({
                "valid": true,
                "email": "rooplayer@local",
                "licenseExpires": "2099-12-31T23:59:59.000Z"
            }));
            subsonic_ok(params, p)
        }
        "getOpenSubsonicExtensions" => {
            let mut p = Map::new();
            p.insert("openSubsonicExtensions".into(), json!([
                { "name": "formPost", "versions": [1] }
            ]));
            subsonic_ok(params, p)
        }
        "getUser" => {
            let username = params.get("username").cloned().unwrap_or_else(|| cfg.username.clone());
            let mut p = Map::new();
            p.insert("user".into(), json!({
                "username": username,
                "email": "rooplayer@local",
                "scrobblingEnabled": false,
                "adminRole": true,
                "settingsRole": false,
                "downloadRole": true,
                "uploadRole": false,
                "playlistRole": true,
                "coverArtRole": true,
                "commentRole": false,
                "podcastRole": false,
                "streamRole": true,
                "jukeboxRole": false,
                "shareRole": false,
                "folder": [1]
            }));
            subsonic_ok(params, p)
        }
        "getMusicFolders" => {
            let mut p = Map::new();
            p.insert("musicFolders".into(), json!({
                "musicFolder": [{ "id": 1, "name": "rooPlayer Library" }]
            }));
            subsonic_ok(params, p)
        }
        "getNowPlaying" => {
            let mut p = Map::new();
            p.insert("nowPlaying".into(), json!({}));
            subsonic_ok(params, p)
        }
        "getPlaylists" => {
            let mut p = Map::new();
            p.insert("playlists".into(), json!({ "playlist": [] }));
            subsonic_ok(params, p)
        }
        "getStarred" => {
            let mut p = Map::new();
            p.insert("starred".into(), json!({}));
            subsonic_ok(params, p)
        }
        "getStarred2" => {
            let mut p = Map::new();
            p.insert("starred2".into(), json!({}));
            subsonic_ok(params, p)
        }
        _ => {
            let Some(catalog) = get_or_build_catalog() else {
                return subsonic_err(params, 0, "Music library database is unavailable");
            };
            dispatch_catalog_method(method, params, req_headers, method_http, cfg, &catalog).await
        }
    }
}

async fn dispatch_catalog_method(
    method: &str,
    params: &HashMap<String, String>,
    req_headers: &HeaderMap,
    method_http: axum::http::Method,
    cfg: &SubsonicConfig,
    catalog: &SubsonicCatalog,
) -> Response {
    match method {
        "stream" => handle_subsonic_stream(catalog, params, req_headers, method_http, cfg, false).await,
        "download" => handle_subsonic_stream(catalog, params, req_headers, method_http, cfg, true).await,
        "getCoverArt" => handle_subsonic_cover_art(catalog, params).await,
        "getScanStatus" => {
            let mut p = Map::new();
            p.insert("scanStatus".into(), json!({
                "scanning": false,
                "count": catalog.songs.len()
            }));
            subsonic_ok(params, p)
        }
        "startScan" => {
            invalidate_subsonic_catalog();
            let mut p = Map::new();
            p.insert("scanStatus".into(), json!({
                "scanning": false,
                "count": catalog.songs.len()
            }));
            subsonic_ok(params, p)
        }
        "getGenres" => {
            let list: Vec<Value> = catalog
                .genres
                .iter()
                .map(|g| json!({
                    "value": g.name,
                    "songCount": g.song_count,
                    "albumCount": g.album_count
                }))
                .collect();
            let mut p = Map::new();
            p.insert("genres".into(), json!({ "genre": list }));
            subsonic_ok(params, p)
        }
        "getArtists" => {
            let mut p = Map::new();
            p.insert("artists".into(), json!({
                "ignoredArticles": "The El La Los Las Le Les",
                "index": build_artist_indexes(catalog)
            }));
            subsonic_ok(params, p)
        }
        "getIndexes" => {
            let now_ms = std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            let mut p = Map::new();
            p.insert("indexes".into(), json!({
                "lastModified": now_ms,
                "ignoredArticles": "The El La Los Las Le Les",
                "index": build_artist_indexes(catalog)
            }));
            subsonic_ok(params, p)
        }
        "getArtist" => {
            let id = params.get("id").map(|s| s.as_str()).unwrap_or("");
            let Some(&idx) = catalog.artist_idx.get(id) else {
                return subsonic_err(params, 70, "Artist not found");
            };
            let mut p = Map::new();
            p.insert("artist".into(), catalog.artist_to_json(&catalog.artists[idx], true));
            subsonic_ok(params, p)
        }
        "getAlbum" => {
            let id = params.get("id").map(|s| s.as_str()).unwrap_or("");
            let Some(&idx) = catalog.album_idx.get(id) else {
                return subsonic_err(params, 70, "Album not found");
            };
            let mut p = Map::new();
            p.insert("album".into(), catalog.album_to_json(&catalog.albums[idx], true));
            subsonic_ok(params, p)
        }
        "getSong" => {
            let id = params.get("id").map(|s| s.as_str()).unwrap_or("");
            let Some(&idx) = catalog.song_idx.get(id) else {
                return subsonic_err(params, 70, "Song not found");
            };
            let mut p = Map::new();
            p.insert("song".into(), catalog.song_to_json(&catalog.songs[idx]));
            subsonic_ok(params, p)
        }
        "getMusicDirectory" => {
            let id = params.get("id").map(|s| s.as_str()).unwrap_or("");
            if let Some(&idx) = catalog.artist_idx.get(id) {
                let ar = &catalog.artists[idx];
                let children: Vec<Value> = ar
                    .album_ids
                    .iter()
                    .filter_map(|aid| catalog.album_idx.get(aid).map(|&i| catalog.album_to_json(&catalog.albums[i], false)))
                    .collect();
                let mut p = Map::new();
                p.insert("directory".into(), json!({ "id": ar.id, "name": ar.name, "child": children }));
                subsonic_ok(params, p)
            } else if let Some(&idx) = catalog.album_idx.get(id) {
                let alb = &catalog.albums[idx];
                let children: Vec<Value> = alb
                    .song_ids
                    .iter()
                    .filter_map(|sid| catalog.song_idx.get(sid).map(|&i| catalog.song_to_json(&catalog.songs[i])))
                    .collect();
                let mut p = Map::new();
                p.insert("directory".into(), json!({
                    "id": alb.id,
                    "parent": alb.artist_id,
                    "name": alb.name,
                    "child": children
                }));
                subsonic_ok(params, p)
            } else {
                subsonic_err(params, 70, "Directory not found")
            }
        }
        "getAlbumList2" | "getAlbumList" => {
            let indices = select_album_indices(catalog, params);
            let list: Vec<Value> = indices
                .into_iter()
                .map(|i| catalog.album_to_json(&catalog.albums[i], false))
                .collect();
            let key = if method == "getAlbumList2" { "albumList2" } else { "albumList" };
            let mut p = Map::new();
            p.insert(key.into(), json!({ "album": list }));
            subsonic_ok(params, p)
        }
        "getRandomSongs" => {
            use rand::seq::SliceRandom;
            let size = param_usize(params, "size", 20, 500);
            let genre_q = params.get("genre").map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
            let from_y = params.get("fromYear").and_then(|s| s.parse::<u32>().ok());
            let to_y = params.get("toYear").and_then(|s| s.parse::<u32>().ok());
            let mut indices: Vec<usize> = (0..catalog.songs.len())
                .filter(|&i| {
                    let s = &catalog.songs[i];
                    if !genre_q.is_empty() && s.genre.to_ascii_lowercase() != genre_q {
                        return false;
                    }
                    if let Some(fy) = from_y {
                        if s.year.map(|y| y < fy).unwrap_or(true) {
                            return false;
                        }
                    }
                    if let Some(ty) = to_y {
                        if s.year.map(|y| y > ty).unwrap_or(true) {
                            return false;
                        }
                    }
                    true
                })
                .collect();
            {
                let mut rng = rand::thread_rng();
                indices.shuffle(&mut rng);
            }
            let list: Vec<Value> = indices.into_iter().take(size).map(|i| catalog.song_to_json(&catalog.songs[i])).collect();
            let mut p = Map::new();
            p.insert("randomSongs".into(), json!({ "song": list }));
            subsonic_ok(params, p)
        }
        "getSongsByGenre" => {
            let genre_q = params.get("genre").map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
            let offset = param_usize(params, "offset", 0, usize::MAX);
            let count = param_usize(params, "count", 20, 500);
            let list: Vec<Value> = catalog
                .songs
                .iter()
                .filter(|s| genre_q.is_empty() || s.genre.to_ascii_lowercase() == genre_q)
                .skip(offset)
                .take(count)
                .map(|s| catalog.song_to_json(s))
                .collect();
            let mut p = Map::new();
            p.insert("songsByGenre".into(), json!({ "song": list }));
            subsonic_ok(params, p)
        }
        "search3" | "search2" => {
            let q = params
                .get("query")
                .map(|s| s.trim().trim_matches('"').to_ascii_lowercase())
                .unwrap_or_default();
            let artist_count = param_usize(params, "artistCount", 20, 5000);
            let artist_offset = param_usize(params, "artistOffset", 0, usize::MAX);
            let album_count = param_usize(params, "albumCount", 20, 5000);
            let album_offset = param_usize(params, "albumOffset", 0, usize::MAX);
            let song_count = param_usize(params, "songCount", 20, 10000);
            let song_offset = param_usize(params, "songOffset", 0, usize::MAX);

            let matched_artists: Vec<Value> = catalog
                .artists
                .iter()
                .filter(|a| q.is_empty() || a.name.to_ascii_lowercase().contains(&q))
                .skip(artist_offset)
                .take(artist_count)
                .map(|a| catalog.artist_to_json(a, false))
                .collect();
            let matched_albums: Vec<Value> = catalog
                .albums
                .iter()
                .filter(|a| q.is_empty() || a.name.to_ascii_lowercase().contains(&q) || a.artist.to_ascii_lowercase().contains(&q))
                .skip(album_offset)
                .take(album_count)
                .map(|a| catalog.album_to_json(a, false))
                .collect();
            let matched_songs: Vec<Value> = catalog
                .songs
                .iter()
                .filter(|s| {
                    q.is_empty()
                        || s.title.to_ascii_lowercase().contains(&q)
                        || s.album.to_ascii_lowercase().contains(&q)
                        || s.artist.to_ascii_lowercase().contains(&q)
                })
                .skip(song_offset)
                .take(song_count)
                .map(|s| catalog.song_to_json(s))
                .collect();

            let key = if method == "search3" { "searchResult3" } else { "searchResult2" };
            let mut p = Map::new();
            p.insert(key.into(), json!({
                "artist": matched_artists,
                "album": matched_albums,
                "song": matched_songs
            }));
            subsonic_ok(params, p)
        }
        "getPlaylist" => subsonic_err(params, 70, "Playlist not found"),
        _ => subsonic_err(params, 0, &format!("Unsupported Subsonic method: {}", method)),
    }
}

pub fn generate_random_password(len: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut rng = rand::thread_rng();
    (0..len)
        .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    fn sample_tracks() -> Vec<TrackRecord> {
        vec![
            TrackRecord {
                id: "t1".into(),
                path: "Z:/Music/Stravinsky-Part-1/01 Oedipus.flac".into(),
                title: "Oedipus Rex I".into(),
                artist: "Sir John Eliot Gardiner".into(),
                album_artist: "Sir John Eliot Gardiner".into(),
                album: "Oedipus Rex".into(),
                year: Some(2014),
                genre: "Classical".into(),
                track_number: Some(1),
                disk_number: Some(1),
                duration: 245.0,
                sample_rate: 96000,
                bits_per_sample: 24,
                format: "FLAC".into(),
                cover_path: None,
                date_added: 1_700_000_000,
                is_tidal: false,
                tidal_id: None,
                tidal_album_id: None,
                audio_quality: None,
                rg_track_gain: None,
                rg_track_peak: None,
                rg_album_gain: None,
                rg_album_peak: None,
                rg_source: None,
            },
            TrackRecord {
                id: "t2".into(),
                path: "Z:/Music/Stravinsky-Part-2/02 Apollon.flac".into(),
                title: "Apollon Musagete".into(),
                artist: "London Symphony Orchestra".into(),
                album_artist: "Sir John Eliot Gardiner".into(),
                album: "Oedipus Rex".into(),
                year: Some(2014),
                genre: "Classical".into(),
                track_number: Some(2),
                disk_number: Some(1),
                duration: 180.0,
                sample_rate: 96000,
                bits_per_sample: 24,
                format: "FLAC".into(),
                cover_path: None,
                date_added: 1_700_000_100,
                is_tidal: false,
                tidal_id: None,
                tidal_album_id: None,
                audio_quality: None,
                rg_track_gain: None,
                rg_track_peak: None,
                rg_album_gain: None,
                rg_album_peak: None,
                rg_source: None,
            },
            TrackRecord {
                id: "t3".into(),
                path: "tidal://12345".into(),
                title: "Virtual TIDAL Track".into(),
                artist: "Tidal Artist".into(),
                album_artist: "Tidal Artist".into(),
                album: "Tidal Album".into(),
                year: Some(2024),
                genre: "Pop".into(),
                track_number: Some(1),
                disk_number: Some(1),
                duration: 200.0,
                sample_rate: 44100,
                bits_per_sample: 16,
                format: "FLAC".into(),
                cover_path: None,
                date_added: 1_700_000_200,
                is_tidal: true,
                tidal_id: Some("12345".into()),
                tidal_album_id: Some("999".into()),
                audio_quality: Some("LOSSLESS".into()),
                rg_track_gain: None,
                rg_track_peak: None,
                rg_album_gain: None,
                rg_album_peak: None,
                rg_source: None,
            },
        ]
    }

    #[test]
    fn test_md5_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
    }

    #[test]
    fn test_subsonic_auth_token_salt_and_enc_password() {
        let cfg = SubsonicConfig {
            enabled: true,
            username: "rooplayer".into(),
            password: "secret99".into(),
            use_dsp: false,
        };
        let salt = "c19b2d";
        let token = md5_hex(format!("{}{}", cfg.password, salt).as_bytes());
        let mut p1 = HashMap::new();
        p1.insert("u".into(), "rooplayer".into());
        p1.insert("t".into(), token);
        p1.insert("s".into(), salt.into());
        assert!(verify_subsonic_auth(&p1, &cfg).is_ok());

        let mut p2 = HashMap::new();
        p2.insert("u".into(), "rooplayer".into());
        p2.insert("p".into(), "enc:7365637265743939".into());
        assert!(verify_subsonic_auth(&p2, &cfg).is_ok());

        let disabled = SubsonicConfig { enabled: false, ..cfg };
        assert_eq!(verify_subsonic_auth(&p1, &disabled), Err((50, "OpenSubsonic server is disabled in rooPlayer settings")));
    }

    #[tokio::test]
    async fn test_subsonic_catalog_and_json_xml_responses() {
        let catalog = SubsonicCatalog::build_from_tracks(sample_tracks());
        // Part-1 & Part-2 merged into 1 album, TIDAL virtual track filtered out
        assert_eq!(catalog.songs.len(), 2);
        assert_eq!(catalog.albums.len(), 1);
        assert_eq!(catalog.artists.len(), 1);

        let mut params = HashMap::new();
        params.insert("f".into(), "json".into());
        let cfg = SubsonicConfig {
            enabled: true,
            username: "rooplayer".into(),
            password: "p".into(),
            use_dsp: false,
        };
        let resp = dispatch_catalog_method("getArtists", &params, &HeaderMap::new(), axum::http::Method::GET, &cfg, &catalog).await;
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let val: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(val["subsonic-response"]["status"], "ok");
        assert_eq!(val["subsonic-response"]["openSubsonic"], true);
        assert_eq!(val["subsonic-response"]["artists"]["index"][0]["name"], "S");

        // Verify empty search3 returns full local catalog (for mobile client sync)
        let resp_search = dispatch_catalog_method("search3", &params, &HeaderMap::new(), axum::http::Method::GET, &cfg, &catalog).await;
        let bytes_search = to_bytes(resp_search.into_body(), 1024 * 1024).await.unwrap();
        let val_search: Value = serde_json::from_slice(&bytes_search).unwrap();
        assert_eq!(val_search["subsonic-response"]["searchResult3"]["song"].as_array().unwrap().len(), 2);

        // Verify XML serialization on getGenres
        let mut xml_params = HashMap::new();
        xml_params.insert("f".into(), "xml".into());
        let resp_xml = dispatch_catalog_method("getGenres", &xml_params, &HeaderMap::new(), axum::http::Method::GET, &cfg, &catalog).await;
        let xml_bytes = to_bytes(resp_xml.into_body(), 1024 * 1024).await.unwrap();
        let xml_str = std::str::from_utf8(&xml_bytes).unwrap();
        assert!(xml_str.contains(r#"status="ok""#));
        assert!(xml_str.contains(">Classical</genre>"));
    }

    #[test]
    fn test_subsonic_dsp_options_mapping_and_default_off() {
        assert!(!SubsonicConfig::default().use_dsp);

        let prof_4x = SubsonicDspProfile {
            enabled: true,
            rate_mode: "4x".into(),
            ..Default::default()
        };
        let opts_4x = build_subsonic_dsp_options("a.flac", 44100, &prof_4x);
        assert_eq!(opts_4x.target_rate, 176400);
        assert_eq!(opts_4x.dsd_mode, None);

        let prof_dsd = SubsonicDspProfile {
            enabled: true,
            rate_mode: "dsd64".into(),
            ..Default::default()
        };
        let opts_dsd = build_subsonic_dsp_options("a.flac", 44100, &prof_dsd);
        assert_eq!(opts_dsd.target_rate, 0);
        assert_eq!(opts_dsd.dsd_mode.as_deref(), Some("dsd64"));

        let prof_native = SubsonicDspProfile {
            enabled: false,
            rate_mode: "4x".into(),
            ..Default::default()
        };
        let opts_native = build_subsonic_dsp_options("a.flac", 96000, &prof_native);
        assert_eq!(opts_native.target_rate, 96000);

        let opts_dsd_file = build_subsonic_dsp_options("a.DSF", 2_822_400, &prof_native);
        assert_eq!(opts_dsd_file.target_rate, 88_200);
        let opts_dsd_file_4x = build_subsonic_dsp_options("a.dff", 5_644_800, &prof_4x);
        assert_eq!(opts_dsd_file_4x.target_rate, 352_800);
        assert_eq!(opts_native.dsd_mode, None);
    }
}
