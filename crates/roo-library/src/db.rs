use rusqlite::{params, Connection};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use anyhow::Result;
use crate::credits::{
    canonical_album_key, canonical_album_key_for_track, dedup_roles_sorted,
    extract_artist_credits_from_track, is_lyrics_text_or_sort_key, is_publisher_only_role,
    normalize_person_name, now_unix_secs, person_match_key, role_match_weight, AlbumComparisonMatch, CreditDirectoryEntry, CreditRecord,
    CreditStatsSummary, PersonCollaborator, PersonCreditAlbumEntry, PersonCreditTrackEntry,
    PersonCreditsBundle, SharedCreditPerson,
};
use crate::han_fold::fold_han;

pub const CURRENT_SCHEMA_VERSION: i64 = 8;

/// Bump when the scanner starts reading more (or different) metadata, so that files
/// recorded by an earlier scanner are read again even though they did not change on disk.
pub const SCAN_METADATA_REVISION: i64 = 1;

/// What the previous scan recorded for a file; used to skip files that did not change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedFileState {
    pub file_size: i64,
    pub file_mtime_ms: i64,
    pub cover_path: Option<String>,
}

/// Size and modification time to remember for a scanned track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedFileStamp {
    pub track_id: String,
    pub file_size: i64,
    pub file_mtime_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListeningDeltaInput {
    pub date_key: String,
    #[serde(default)]
    pub delta_sec: f64,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub album_artist: String,
    #[serde(default)]
    pub cover: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayStatsPayload {
    pub tracks: HashMap<String, u64>,
    pub albums: HashMap<String, u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAlbumRatingEntry {
    pub found: bool,
    #[serde(default)]
    pub rating: f64,
    #[serde(default)]
    pub votes: u64,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub ts: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumRatingsSnapshot {
    pub personal: HashMap<String, f64>,
    pub external: HashMap<String, ExternalAlbumRatingEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumStatusInput {
    #[serde(default)]
    pub album_key: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub credit_count: usize,
    #[serde(default)]
    pub album_title: String,
    #[serde(default)]
    pub album_artist: String,
    #[serde(default)]
    pub is_tidal: bool,
    #[serde(default)]
    pub tidal_album_id: Option<String>,
    #[serde(default)]
    pub year: Option<u32>,
    #[serde(default)]
    pub cover_path: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrackPatch {
    #[serde(default, deserialize_with = "de_string_or_empty")]
    pub id: String,
    #[serde(default, deserialize_with = "de_opt_string_or_num")]
    pub genre: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_num")]
    pub artist: Option<String>,
    #[serde(rename = "albumArtist", alias = "album_artist", default, deserialize_with = "de_opt_string_or_num")]
    pub album_artist: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_num")]
    pub album: Option<String>,
    #[serde(default, deserialize_with = "de_opt_string_or_num")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "de_opt_u32_flexible")]
    pub year: Option<u32>,
    #[serde(rename = "sampleRate", alias = "sample_rate", default, deserialize_with = "de_opt_u32_flexible")]
    pub sample_rate: Option<u32>,
    #[serde(rename = "bitsPerSample", alias = "bits_per_sample", alias = "bitDepth", default, deserialize_with = "de_opt_u32_flexible")]
    pub bits_per_sample: Option<u32>,
    #[serde(rename = "formatName", alias = "format", default, deserialize_with = "de_opt_string_or_num")]
    pub format: Option<String>,
    #[serde(rename = "cover", alias = "coverPath", alias = "cover_path", default, deserialize_with = "de_opt_string_or_num")]
    pub cover_path: Option<String>,
    #[serde(rename = "audioQuality", alias = "audio_quality", default, deserialize_with = "de_opt_string_or_num")]
    pub audio_quality: Option<String>,
    #[serde(rename = "rgTrackGain", alias = "rg_track_gain", default, deserialize_with = "de_opt_f64_flexible")]
    pub rg_track_gain: Option<f64>,
    #[serde(rename = "rgTrackPeak", alias = "rg_track_peak", default, deserialize_with = "de_opt_f64_flexible")]
    pub rg_track_peak: Option<f64>,
    #[serde(rename = "rgAlbumGain", alias = "rg_album_gain", default, deserialize_with = "de_opt_f64_flexible")]
    pub rg_album_gain: Option<f64>,
    #[serde(rename = "rgAlbumPeak", alias = "rg_album_peak", default, deserialize_with = "de_opt_f64_flexible")]
    pub rg_album_peak: Option<f64>,
    #[serde(rename = "rgSource", alias = "rg_source", default, deserialize_with = "de_opt_string_or_num")]
    pub rg_source: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AlbumCreditsLookupInput {
    #[serde(rename = "albumKey", alias = "album_key", default)]
    pub album_key: String,
    #[serde(rename = "trackIds", alias = "track_ids", default)]
    pub track_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AlbumCreditFlags {
    #[serde(rename = "hasExternalDeep")]
    pub has_external_deep: bool,
    #[serde(rename = "hasTidalDeep")]
    pub has_tidal_deep: bool,
}

fn default_id() -> String {
    format!("{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())
}
fn default_unknown() -> String { "Unknown".to_string() }
fn default_sample_rate() -> u32 { 44100 }
fn default_bits_per_sample() -> u32 { 16 }
fn default_format() -> String { "UNKNOWN".to_string() }
fn default_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

fn de_string_or_num<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    match v {
        serde_json::Value::String(s) => Ok(s),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        _ => Ok(default_id()),
    }
}

fn de_string_or_empty<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    match v {
        serde_json::Value::String(s) => Ok(s.trim().to_string()),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        _ => Ok(String::new()),
    }
}

fn de_opt_string_or_num<'de, D>(deserializer: D) -> std::result::Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    match v {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(s) => {
            let t = s.trim();
            if t.is_empty() { Ok(None) } else { Ok(Some(t.to_string())) }
        }
        serde_json::Value::Number(n) => Ok(Some(n.to_string())),
        _ => Ok(None),
    }
}

fn de_opt_u32_flexible<'de, D>(deserializer: D) -> std::result::Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    match v {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Number(n) => Ok(n.as_u64().map(|x| x as u32).or_else(|| n.as_f64().map(|x| x as u32))),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                // Support "1994" or "1994-05-01"
                let prefix: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
                Ok(prefix.parse::<u32>().ok())
            }
        }
        _ => Ok(None),
    }
}

fn de_u32_sample_rate<'de, D>(deserializer: D) -> std::result::Result<u32, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(de_opt_u32_flexible(deserializer)?.filter(|&x| x > 0).unwrap_or(44100))
}

fn de_u32_bits<'de, D>(deserializer: D) -> std::result::Result<u32, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(de_opt_u32_flexible(deserializer)?.filter(|&x| x > 0).unwrap_or(16))
}

fn de_f64_flexible<'de, D>(deserializer: D) -> std::result::Result<f64, D::Error>
where
    D: Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    match v {
        serde_json::Value::Number(n) => Ok(n.as_f64().unwrap_or(0.0)),
        serde_json::Value::String(s) => Ok(s.trim().parse::<f64>().unwrap_or(0.0)),
        _ => Ok(0.0),
    }
}

fn de_opt_f64_flexible<'de, D>(deserializer: D) -> std::result::Result<Option<f64>, D::Error>
where
    D: Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    let parsed = match v {
        serde_json::Value::Null => None,
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s
            .trim()
            .trim_end_matches("dB")
            .trim_end_matches("DB")
            .trim_end_matches("db")
            .trim()
            .parse::<f64>()
            .ok(),
        _ => None,
    };
    Ok(parsed.filter(|x| x.is_finite()))
}

fn de_u64_flexible<'de, D>(deserializer: D) -> std::result::Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    match v {
        serde_json::Value::Number(n) => Ok(n.as_u64().or_else(|| n.as_f64().map(|x| x as u64)).unwrap_or_else(default_now)),
        serde_json::Value::String(s) => Ok(s.trim().parse::<u64>().unwrap_or_else(|_| default_now())),
        _ => Ok(default_now()),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackRecord {
    #[serde(default = "default_id", deserialize_with = "de_string_or_num")]
    pub id: String,
    #[serde(rename = "filePath", alias = "path", default)]
    pub path: String,
    #[serde(default = "default_unknown")]
    pub title: String,
    #[serde(default = "default_unknown")]
    pub artist: String,
    #[serde(rename = "albumArtist", alias = "album_artist", default)]
    pub album_artist: String,
    #[serde(default = "default_unknown")]
    pub album: String,
    #[serde(default, deserialize_with = "de_opt_u32_flexible")]
    pub year: Option<u32>,
    #[serde(default = "default_unknown")]
    pub genre: String,
    #[serde(rename = "trackNumber", alias = "track_number", default, deserialize_with = "de_opt_u32_flexible")]
    pub track_number: Option<u32>,
    #[serde(rename = "diskNumber", alias = "disk_number", default, deserialize_with = "de_opt_u32_flexible")]
    pub disk_number: Option<u32>,
    #[serde(default, deserialize_with = "de_f64_flexible")]
    pub duration: f64,
    #[serde(rename = "sampleRate", alias = "sample_rate", default = "default_sample_rate", deserialize_with = "de_u32_sample_rate")]
    pub sample_rate: u32,
    #[serde(rename = "bitsPerSample", alias = "bits_per_sample", default = "default_bits_per_sample", deserialize_with = "de_u32_bits")]
    pub bits_per_sample: u32,
    #[serde(rename = "formatName", alias = "format", default = "default_format")]
    pub format: String,
    #[serde(rename = "cover", alias = "coverPath", alias = "cover_path", default)]
    pub cover_path: Option<String>,
    #[serde(rename = "dateAdded", alias = "addedAt", alias = "date_added", default = "default_now", deserialize_with = "de_u64_flexible")]
    pub date_added: u64,
    #[serde(rename = "isTidal", alias = "is_tidal", default)]
    pub is_tidal: bool,
    #[serde(rename = "tidalId", alias = "tidal_id", default, deserialize_with = "de_opt_string_or_num")]
    pub tidal_id: Option<String>,
    #[serde(rename = "tidalAlbumId", alias = "tidal_album_id", alias = "albumId", default, deserialize_with = "de_opt_string_or_num")]
    pub tidal_album_id: Option<String>,
    #[serde(rename = "audioQuality", alias = "audio_quality", default)]
    pub audio_quality: Option<String>,
    #[serde(rename = "rgTrackGain", alias = "rg_track_gain", default)]
    pub rg_track_gain: Option<f64>,
    #[serde(rename = "rgTrackPeak", alias = "rg_track_peak", default)]
    pub rg_track_peak: Option<f64>,
    #[serde(rename = "rgAlbumGain", alias = "rg_album_gain", default)]
    pub rg_album_gain: Option<f64>,
    #[serde(rename = "rgAlbumPeak", alias = "rg_album_peak", default)]
    pub rg_album_peak: Option<f64>,
    #[serde(rename = "rgSource", alias = "rg_source", default)]
    pub rg_source: Option<String>,
    /// The merged album this track belongs to (see `album_merge`). Only read, never stored with the track.
    #[serde(rename = "mergeId", default, skip_serializing_if = "Option::is_none")]
    pub merge_id: Option<String>,
}

impl TrackRecord {
    /// Parse a TrackRecord from an arbitrary frontend JSON object without failing on
    /// duplicate alias keys (e.g. `filePath` + `path`, `cover` + `coverPath`, `formatName` + `format`)
    /// or JS type variations (string vs number year/id).
    pub fn from_json_value(v: &serde_json::Value) -> Self {
        let str_any = |keys: &[&str]| -> Option<String> {
            for k in keys {
                if let Some(val) = v.get(*k) {
                    match val {
                        serde_json::Value::String(s) => {
                            let t = s.trim();
                            if !t.is_empty() {
                                return Some(t.to_string());
                            }
                        }
                        serde_json::Value::Number(n) => return Some(n.to_string()),
                        _ => {}
                    }
                }
            }
            None
        };

        let opt_u32 = |keys: &[&str]| -> Option<u32> {
            for k in keys {
                if let Some(val) = v.get(*k) {
                    match val {
                        serde_json::Value::Number(n) => {
                            if let Some(x) = n.as_u64() { return Some(x as u32); }
                            if let Some(x) = n.as_f64() { return Some(x as u32); }
                        }
                        serde_json::Value::String(s) => {
                            let prefix: String = s.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
                            if let Ok(x) = prefix.parse::<u32>() {
                                return Some(x);
                            }
                        }
                        _ => {}
                    }
                }
            }
            None
        };

        let f64_any = |keys: &[&str]| -> f64 {
            for k in keys {
                if let Some(val) = v.get(*k) {
                    match val {
                        serde_json::Value::Number(n) => if let Some(x) = n.as_f64() { return x; },
                        serde_json::Value::String(s) => if let Ok(x) = s.trim().parse::<f64>() { return x; },
                        _ => {}
                    }
                }
            }
            0.0
        };

        let u64_any = |keys: &[&str]| -> Option<u64> {
            for k in keys {
                if let Some(val) = v.get(*k) {
                    match val {
                        serde_json::Value::Number(n) => {
                            if let Some(x) = n.as_u64() { return Some(x); }
                            if let Some(x) = n.as_f64() { return Some(x as u64); }
                        }
                        serde_json::Value::String(s) => {
                            if let Ok(x) = s.trim().parse::<u64>() { return Some(x); }
                        }
                        _ => {}
                    }
                }
            }
            None
        };

        let path = str_any(&["filePath", "path"]).unwrap_or_default();
        let tidal_id = str_any(&["tidalId", "tidal_id"]);
        let tidal_album_id = str_any(&["tidalAlbumId", "tidal_album_id", "albumId"]);
        let is_tidal_flag = v.get("isTidal")
            .or_else(|| v.get("is_tidal"))
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        let is_tidal = is_tidal_flag || tidal_id.is_some() || path.starts_with("tidal://");
        let id = str_any(&["id"]).unwrap_or_else(|| {
            if let Some(ref tid) = tidal_id {
                format!("tidal_{}", tid)
            } else {
                default_id()
            }
        });

        let opt_f64_any = |keys: &[&str]| -> Option<f64> {
            for k in keys {
                if let Some(val) = v.get(*k) {
                    let parsed = match val {
                        serde_json::Value::Number(n) => n.as_f64(),
                        serde_json::Value::String(s) => s
                            .trim()
                            .trim_end_matches("dB")
                            .trim_end_matches("DB")
                            .trim_end_matches("db")
                            .trim()
                            .parse::<f64>()
                            .ok(),
                        _ => None,
                    };
                    if let Some(x) = parsed {
                        if x.is_finite() {
                            return Some(x);
                        }
                    }
                }
            }
            None
        };

        let rg_track_gain = opt_f64_any(&["rgTrackGain", "rg_track_gain", "trackReplayGain", "replayGain"]);
        let rg_track_peak = opt_f64_any(&["rgTrackPeak", "rg_track_peak", "trackPeakAmplitude", "peak"]).filter(|p| *p > 0.0);
        let rg_album_gain = opt_f64_any(&["rgAlbumGain", "rg_album_gain", "albumReplayGain"]);
        let rg_album_peak = opt_f64_any(&["rgAlbumPeak", "rg_album_peak", "albumPeakAmplitude"]).filter(|p| *p > 0.0);
        let rg_source = str_any(&["rgSource", "rg_source"]).or_else(|| {
            if is_tidal && (rg_track_gain.is_some() || rg_album_gain.is_some()) {
                Some("tag".to_string())
            } else {
                None
            }
        });

        TrackRecord {
            id,
            path,
            title: str_any(&["title"]).unwrap_or_else(default_unknown),
            artist: str_any(&["artist"]).unwrap_or_else(default_unknown),
            album_artist: str_any(&["albumArtist", "album_artist"]).unwrap_or_default(),
            album: str_any(&["album"]).unwrap_or_else(default_unknown),
            year: opt_u32(&["year"]),
            genre: str_any(&["genre"]).unwrap_or_else(default_unknown),
            track_number: opt_u32(&["trackNumber", "track_number"]),
            disk_number: opt_u32(&["diskNumber", "discNumber", "disk_number"]),
            duration: f64_any(&["duration"]),
            sample_rate: opt_u32(&["sampleRate", "sample_rate"]).filter(|&x| x > 0).unwrap_or(44100),
            bits_per_sample: opt_u32(&["bitsPerSample", "bits_per_sample"]).filter(|&x| x > 0).unwrap_or(16),
            format: str_any(&["formatName", "format"]).unwrap_or_else(default_format),
            cover_path: str_any(&["cover", "coverPath", "cover_path"]),
            date_added: u64_any(&["dateAdded", "addedAt", "date_added"]).unwrap_or_else(default_now),
            is_tidal,
            tidal_id,
            tidal_album_id,
            audio_quality: str_any(&["audioQuality", "audio_quality"]),
            rg_track_gain,
            rg_track_peak,
            rg_album_gain,
            rg_album_peak,
            rg_source,
            merge_id: None,
        }
    }

    /// Ensure every track (especially TIDAL streaming tracks with empty filesystem paths)
    /// has a stable, unique `path` key for SQLite `UNIQUE(path)` upsert semantics.
    pub fn effective_path(&self) -> String {
        let trimmed = self.path.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        if self.is_tidal || self.tidal_id.is_some() {
            let tid = self.tidal_id.as_deref().unwrap_or(&self.id);
            return format!("tidal://track/{}", tid);
        }
        format!("track://{}", self.id)
    }
}

/// Namespace and key in `metadata_kv_cache` of the rows that `remove_misread_credits` took out.
const REMOVED_CREDITS_COPY: (&str, &str) = ("credits_cleanup", "removed_v1");

pub struct LibraryDatabase {
    pub(crate) conn: std::sync::Mutex<Connection>,
}

impl LibraryDatabase {
    pub fn open(db_path: &Path) -> Result<Self> {
        let existed = db_path.is_file();
        let conn = Connection::open(db_path)?;
        let prev_version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap_or(0);

        if existed && prev_version == CURRENT_SCHEMA_VERSION {
            let _ = conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous = NORMAL;
                 PRAGMA temp_store = MEMORY;
                 PRAGMA cache_size = -64000;
                 PRAGMA mmap_size = 268435456;",
            );
            return Ok(Self {
                conn: std::sync::Mutex::new(conn),
            });
        }

        // Safe automatic backup for pre-upgrade user databases before additive migrations
        if existed && prev_version < CURRENT_SCHEMA_VERSION {
            let bak_ext = if prev_version <= 1 {
                "db.bak-v1".to_string()
            } else {
                format!("db.bak-v{}", prev_version)
            };
            let bak_path = db_path.with_extension(bak_ext);
            let backup = if bak_path.exists() {
                Ok(())
            } else {
                Self::backup_database(&conn, &bak_path)
            };
            let db = Self {
                conn: std::sync::Mutex::new(conn),
            };
            match backup {
                Ok(()) => db.init_schema()?,
                // Never upgrade without a backup: keep using the old format and try again on the next start
                Err(e) => tracing::error!(
                    "Could not back up {:?} to {:?}, database upgrade postponed: {}",
                    db_path,
                    bak_path,
                    e
                ),
            }
            return Ok(db);
        }

        let db = Self {
            conn: std::sync::Mutex::new(conn),
        };
        db.init_schema()?;
        Ok(db)
    }

    /// Writes a consistent copy (including changes still in the WAL file) and only gives it its
    /// final name once complete, so a partial copy is never mistaken for a backup.
    fn backup_database(conn: &Connection, bak_path: &Path) -> Result<()> {
        let mut partial = bak_path.as_os_str().to_owned();
        partial.push(".partial");
        let partial = std::path::PathBuf::from(partial);
        if partial.exists() {
            std::fs::remove_file(&partial)?;
        }
        let result = conn
            .execute("VACUUM INTO ?1", params![partial.to_string_lossy()])
            .map_err(anyhow::Error::from)
            .and_then(|_| std::fs::rename(&partial, bak_path).map_err(anyhow::Error::from));
        if result.is_err() {
            let _ = std::fs::remove_file(&partial);
        }
        result
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self {
            conn: std::sync::Mutex::new(conn),
        };
        db.init_schema()?;
        Ok(db)
    }

    fn init_schema(&self) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let prev_version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap_or(0);

        let _ = conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -64000;
             PRAGMA mmap_size = 268435456;",
        );
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS tracks (
                id TEXT PRIMARY KEY,
                path TEXT UNIQUE,
                title TEXT,
                artist TEXT,
                album_artist TEXT,
                album TEXT,
                year INTEGER,
                genre TEXT,
                track_number INTEGER,
                disk_number INTEGER,
                duration REAL,
                sample_rate INTEGER,
                bits_per_sample INTEGER,
                format TEXT,
                cover_path TEXT,
                date_added INTEGER,
                is_tidal INTEGER DEFAULT 0,
                tidal_id TEXT,
                tidal_album_id TEXT,
                audio_quality TEXT,
                rg_track_gain REAL,
                rg_track_peak REAL,
                rg_album_gain REAL,
                rg_album_peak REAL,
                rg_source TEXT,
                file_size INTEGER,
                file_mtime_ms INTEGER,
                scan_revision INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_album ON tracks(album);
            CREATE INDEX IF NOT EXISTS idx_artist ON tracks(artist);
            CREATE INDEX IF NOT EXISTS idx_genre ON tracks(genre);
            CREATE TABLE IF NOT EXISTS folders (
                path TEXT PRIMARY KEY,
                added_at INTEGER
            );
            CREATE TABLE IF NOT EXISTS track_credits (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                track_id TEXT NOT NULL,
                album_key TEXT NOT NULL,
                person_name TEXT NOT NULL,
                person_norm TEXT NOT NULL,
                role TEXT NOT NULL,
                role_raw TEXT NOT NULL DEFAULT '',
                source TEXT NOT NULL DEFAULT 'local_tag',
                updated_at INTEGER NOT NULL DEFAULT 0,
                UNIQUE(track_id, album_key, person_norm, role, source)
            );
            CREATE INDEX IF NOT EXISTS idx_credits_person_role ON track_credits(person_norm, role);
            CREATE INDEX IF NOT EXISTS idx_credits_album_key ON track_credits(album_key);
            CREATE INDEX IF NOT EXISTS idx_credits_track_id ON track_credits(track_id);
            CREATE TABLE IF NOT EXISTS album_credit_status (
                album_key TEXT PRIMARY KEY,
                source TEXT NOT NULL,
                credit_count INTEGER NOT NULL DEFAULT 0,
                checked_at INTEGER NOT NULL DEFAULT 0,
                album_title TEXT DEFAULT '',
                album_artist TEXT DEFAULT '',
                is_tidal INTEGER DEFAULT 0,
                tidal_album_id TEXT,
                year INTEGER,
                cover_path TEXT
            );
            CREATE TABLE IF NOT EXISTS app_cache (
                cache_key TEXT PRIMARY KEY,
                payload TEXT NOT NULL,
                updated_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS listening_days (
                date_key TEXT PRIMARY KEY,
                total_sec REAL NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS listening_breakdowns (
                bucket_type TEXT NOT NULL,
                item_key TEXT NOT NULL,
                label TEXT NOT NULL DEFAULT '',
                artist TEXT NOT NULL DEFAULT '',
                cover TEXT NOT NULL DEFAULT '',
                total_sec REAL NOT NULL DEFAULT 0,
                PRIMARY KEY (bucket_type, item_key)
            );
            CREATE TABLE IF NOT EXISTS play_stats (
                stat_type TEXT NOT NULL,
                item_key TEXT NOT NULL,
                count INTEGER NOT NULL DEFAULT 0,
                last_played_at INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (stat_type, item_key)
            );
            CREATE TABLE IF NOT EXISTS album_ratings (
                album_key TEXT PRIMARY KEY,
                personal_rating REAL NOT NULL DEFAULT 0,
                personal_updated_at INTEGER NOT NULL DEFAULT 0,
                ext_found INTEGER NOT NULL DEFAULT 0,
                ext_rating REAL NOT NULL DEFAULT 0,
                ext_votes INTEGER NOT NULL DEFAULT 0,
                ext_source TEXT NOT NULL DEFAULT '',
                ext_updated_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS metadata_kv_cache (
                namespace TEXT NOT NULL,
                entry_key TEXT NOT NULL,
                value_json TEXT NOT NULL,
                updated_at INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (namespace, entry_key)
            );",
        )?;
        // v8: new tables only
        conn.execute_batch(crate::identity::IDENTITY_SCHEMA)?;
        // Safe schema migration for existing SQLite databases created before TIDAL columns existed
        let _ = conn.execute("ALTER TABLE tracks ADD COLUMN is_tidal INTEGER DEFAULT 0", []);
        let _ = conn.execute("ALTER TABLE tracks ADD COLUMN tidal_id TEXT", []);
        let _ = conn.execute("ALTER TABLE tracks ADD COLUMN tidal_album_id TEXT", []);
        let _ = conn.execute("ALTER TABLE tracks ADD COLUMN audio_quality TEXT", []);
        let _ = conn.execute("ALTER TABLE tracks ADD COLUMN rg_track_gain REAL", []);
        let _ = conn.execute("ALTER TABLE tracks ADD COLUMN rg_track_peak REAL", []);
        let _ = conn.execute("ALTER TABLE tracks ADD COLUMN rg_album_gain REAL", []);
        let _ = conn.execute("ALTER TABLE tracks ADD COLUMN rg_album_peak REAL", []);
        let _ = conn.execute("ALTER TABLE tracks ADD COLUMN rg_source TEXT", []);
        // v7: nullable columns only, so rooPlayer versions that do not know them keep working on this database
        let _ = conn.execute("ALTER TABLE tracks ADD COLUMN file_size INTEGER", []);
        let _ = conn.execute("ALTER TABLE tracks ADD COLUMN file_mtime_ms INTEGER", []);
        let _ = conn.execute("ALTER TABLE tracks ADD COLUMN scan_revision INTEGER", []);
        // Additive performance indexes (safe for all existing v0..v5 databases)
        let _ = conn.execute("CREATE INDEX IF NOT EXISTS idx_tracks_is_tidal ON tracks(is_tidal)", []);
        let _ = conn.execute("CREATE INDEX IF NOT EXISTS idx_tracks_tidal_album_id ON tracks(tidal_album_id)", []);
        let _ = conn.execute("CREATE INDEX IF NOT EXISTS idx_tracks_rg_track_gain ON tracks(rg_track_gain)", []);
        let _ = conn.execute("CREATE INDEX IF NOT EXISTS idx_listening_breakdowns_type ON listening_breakdowns(bucket_type, total_sec DESC)", []);
        let _ = conn.execute("CREATE INDEX IF NOT EXISTS idx_play_stats_type ON play_stats(stat_type, count DESC)", []);
        let _ = conn.execute("CREATE INDEX IF NOT EXISTS idx_metadata_kv_ns ON metadata_kv_cache(namespace, updated_at DESC)", []);

        // Seed artist credits from pre-existing tracks rows for seamless v1/v2->v3 upgrade
        if prev_version < 3 {
            let existing: Vec<TrackRecord> = {
                let mut stmt = conn.prepare(
                    "SELECT id, path, title, artist, album_artist, album, year, genre, track_number, disk_number, duration, sample_rate, bits_per_sample, format, cover_path, date_added, COALESCE(is_tidal, 0), tidal_id, tidal_album_id, audio_quality, rg_track_gain, rg_track_peak, rg_album_gain, rg_album_peak, rg_source
                     FROM tracks"
                )?;
                let rows = stmt.query_map([], |row| {
                    let is_tidal_int: i64 = row.get(16)?;
                    let path: String = row.get(1)?;
                    Ok(TrackRecord {
                        id: row.get(0)?,
                        is_tidal: is_tidal_int != 0 || path.starts_with("tidal://"),
                        path,
                        title: row.get(2)?,
                        artist: row.get(3)?,
                        album_artist: row.get(4)?,
                        album: row.get(5)?,
                        year: row.get(6)?,
                        genre: row.get(7)?,
                        track_number: row.get(8)?,
                        disk_number: row.get(9)?,
                        duration: row.get(10)?,
                        sample_rate: row.get(11)?,
                        bits_per_sample: row.get(12)?,
                        format: row.get(13)?,
                        cover_path: row.get(14)?,
                        date_added: row.get(15)?,
                        tidal_id: row.get(17)?,
                        tidal_album_id: row.get(18)?,
                        audio_quality: row.get(19)?,
                        rg_track_gain: row.get(20)?,
                        rg_track_peak: row.get(21)?,
                        rg_album_gain: row.get(22)?,
                        rg_album_peak: row.get(23)?,
                        rg_source: row.get(24)?,
                        merge_id: None,
                    })
                })?;
                rows.filter_map(|r| r.ok()).collect()
            };

            if !existing.is_empty() {
                let tx = conn.transaction()?;
                for t in &existing {
                    for c in extract_artist_credits_from_track(t) {
                        let _ = Self::upsert_credit_with_conn(&tx, &c);
                    }
                }
                tx.commit()?;
            }
        }
        if prev_version < 4 {
            let _ = conn.execute(
                "UPDATE tracks
                 SET rg_source = 'tag'
                 WHERE (rg_source IS NULL OR rg_source = '')
                   AND rg_track_gain IS NOT NULL
                   AND (COALESCE(is_tidal, 0) = 1 OR path LIKE 'tidal://%')",
                [],
            );
        }
        if prev_version < 6 {
            Self::backfill_v5_caches_to_v6(&conn);
        }
        let has_scan_columns = conn
            .prepare("SELECT file_size, file_mtime_ms, scan_revision FROM tracks LIMIT 0")
            .is_ok();
        if prev_version < CURRENT_SCHEMA_VERSION && has_scan_columns {
            let _ = conn.execute(&format!("PRAGMA user_version = {};", CURRENT_SCHEMA_VERSION), []);
        }
        let _ = conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_tracks_album_track ON tracks(album, disk_number, track_number);
             CREATE INDEX IF NOT EXISTS idx_tracks_rg_source ON tracks(is_tidal, rg_track_gain, rg_source);",
        );
        // Idempotently backfill missing `rg_source` on TIDAL tracks that already hold ReplayGain tags
        let _ = conn.execute(
            "UPDATE tracks
             SET rg_source = 'tag'
             WHERE (rg_source IS NULL OR rg_source = '')
               AND rg_track_gain IS NOT NULL
               AND (COALESCE(is_tidal, 0) = 1 OR path LIKE 'tidal://%')",
            [],
        );
        Ok(())
    }

    pub(crate) fn upsert_credit_with_conn(conn: &Connection, c: &CreditRecord) -> Result<()> {
        if c.person_norm.is_empty() || c.album_key.is_empty() || crate::album_edit::role_is_locked(conn, c)? {
            return Ok(());
        }
        let mut stmt = conn.prepare_cached(
            "INSERT INTO track_credits (track_id, album_key, person_name, person_norm, role, role_raw, source, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(track_id, album_key, person_norm, role, source)
             DO UPDATE SET
               person_name = CASE WHEN length(excluded.person_name) >= length(track_credits.person_name) THEN excluded.person_name ELSE track_credits.person_name END,
               role_raw = CASE WHEN excluded.role_raw != '' THEN excluded.role_raw ELSE track_credits.role_raw END,
               updated_at = excluded.updated_at;",
        )?;
        stmt.execute(params![
            c.track_id,
            c.album_key,
            c.person_name,
            c.person_norm,
            c.role,
            c.role_raw,
            c.source,
            c.updated_at,
        ])?;
        Ok(())
    }

    fn upsert_status_with_conn(conn: &Connection, st: &AlbumStatusInput) -> Result<()> {
        if st.album_key.is_empty() {
            return Ok(());
        }
        let now = now_unix_secs();
        let mut stmt = conn.prepare_cached(
            "INSERT INTO album_credit_status (album_key, source, credit_count, checked_at, album_title, album_artist, is_tidal, tidal_album_id, year, cover_path)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(album_key) DO UPDATE SET
               source = CASE WHEN excluded.credit_count > 0 OR album_credit_status.credit_count = 0 THEN excluded.source ELSE album_credit_status.source END,
               credit_count = CASE WHEN excluded.credit_count > album_credit_status.credit_count THEN excluded.credit_count ELSE album_credit_status.credit_count END,
               checked_at = excluded.checked_at,
               album_title = CASE WHEN excluded.album_title != '' THEN excluded.album_title ELSE album_credit_status.album_title END,
               album_artist = CASE WHEN excluded.album_artist != '' THEN excluded.album_artist ELSE album_credit_status.album_artist END,
               is_tidal = CASE WHEN excluded.is_tidal != 0 THEN excluded.is_tidal ELSE album_credit_status.is_tidal END,
               tidal_album_id = COALESCE(excluded.tidal_album_id, album_credit_status.tidal_album_id),
               year = COALESCE(excluded.year, album_credit_status.year),
               cover_path = COALESCE(excluded.cover_path, album_credit_status.cover_path);",
        )?;
        stmt.execute(params![
            st.album_key,
            st.source,
            st.credit_count as i64,
            now,
            st.album_title,
            st.album_artist,
            if st.is_tidal { 1i64 } else { 0i64 },
            st.tidal_album_id,
            st.year,
            st.cover_path,
        ])?;
        crate::tidal_edit::refresh_status(conn, &st.album_key)
    }

    fn upsert_track_with_conn(conn: &Connection, t: &TrackRecord, preserve_manual: bool) -> Result<()> {
        let eff_path = t.effective_path();
        let is_tidal = t.is_tidal || t.tidal_id.is_some() || eff_path.starts_with("tidal://");
        let is_tidal_int = i64::from(is_tidal);
        // Edits of TIDAL tracks are kept per field, so that the other fields can follow TIDAL
        let edited = if is_tidal { crate::tidal_edit::with_edits(conn, t)? } else { None };
        let t = edited.as_ref().unwrap_or(t);
        let preserve_manual = preserve_manual && !is_tidal;
        let (mut rg_tg, mut rg_tp, mut rg_ag, mut rg_ap, mut rg_src, mut eff_cover) = (
            t.rg_track_gain,
            t.rg_track_peak,
            t.rg_album_gain,
            t.rg_album_peak,
            t.rg_source.clone(),
            t.cover_path.clone(),
        );
        let (mut eff_album, mut eff_aa, mut eff_artist, mut eff_year, mut eff_genre) = (
            t.album.clone(),
            t.album_artist.clone(),
            t.artist.clone(),
            t.year,
            t.genre.clone(),
        );
        let mut eff_date_added = t.date_added;
        if let Ok((old_id, ex_tg, ex_tp, ex_ag, ex_ap, ex_src, ex_cover, ex_alb, ex_aa, ex_art, ex_yr, ex_gen, ex_added)) = conn.query_row(
            "SELECT id, rg_track_gain, rg_track_peak, rg_album_gain, rg_album_peak, rg_source, cover_path, album, album_artist, artist, year, genre, date_added
             FROM tracks WHERE path = ?1 AND id != ?2 LIMIT 1",
            params![eff_path, t.id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<f64>>(1)?,
                    row.get::<_, Option<f64>>(2)?,
                    row.get::<_, Option<f64>>(3)?,
                    row.get::<_, Option<f64>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, Option<u32>>(10)?,
                    row.get::<_, String>(11)?,
                    row.get::<_, Option<u64>>(12)?,
                ))
            },
        ) {
            if let Some(added) = ex_added.filter(|v| *v > 0) {
                eff_date_added = added;
            }
            rg_tg = rg_tg.or(ex_tg);
            rg_tp = rg_tp.or(ex_tp);
            rg_ag = rg_ag.or(ex_ag);
            rg_ap = rg_ap.or(ex_ap);
            rg_src = rg_src.or(ex_src);
            if ex_cover.as_deref().map(|c| c.contains("custom_")).unwrap_or(false) {
                eff_cover = ex_cover;
            }
            if preserve_manual {
                eff_album = ex_alb;
                eff_aa = ex_aa;
                eff_artist = ex_art;
                eff_year = ex_yr;
                eff_genre = ex_gen;
            }
            let _ = conn.execute("DELETE FROM tracks WHERE id = ?1", params![old_id]);
        }
        let preserve_flag: i64 = if preserve_manual { 1 } else { 0 };
        let manual = if preserve_manual { crate::album_edit::manual_track(conn, &t.id) } else { None }.unwrap_or_default();
        let eff_title = manual.title.as_ref().unwrap_or(&t.title);
        let eff_track_number = manual.track_number.map_or(t.track_number, |n| (n > 0).then_some(n));
        let eff_disk_number = manual.disk_number.map_or(t.disk_number, |n| (n > 0).then_some(n));
        let mut stmt = conn.prepare_cached(
            "INSERT INTO tracks (id, path, title, artist, album_artist, album, year, genre, track_number, disk_number, duration, sample_rate, bits_per_sample, format, cover_path, date_added, is_tidal, tidal_id, tidal_album_id, audio_quality, rg_track_gain, rg_track_peak, rg_album_gain, rg_album_peak, rg_source)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)
             ON CONFLICT(id) DO UPDATE SET
               path = excluded.path,
               title = excluded.title,
               artist = CASE WHEN ?26 != 0 THEN tracks.artist ELSE excluded.artist END,
               album_artist = CASE WHEN ?26 != 0 THEN tracks.album_artist ELSE excluded.album_artist END,
               album = CASE WHEN ?26 != 0 THEN tracks.album ELSE excluded.album END,
               year = CASE WHEN ?26 != 0 THEN tracks.year ELSE excluded.year END,
               genre = CASE WHEN ?26 != 0 THEN tracks.genre ELSE excluded.genre END,
               track_number = excluded.track_number,
               disk_number = excluded.disk_number,
               duration = excluded.duration,
               sample_rate = excluded.sample_rate,
               bits_per_sample = excluded.bits_per_sample,
               format = excluded.format,
               cover_path = CASE WHEN ?26 != 0 OR COALESCE(tracks.cover_path, '') LIKE '%custom_%' THEN tracks.cover_path ELSE excluded.cover_path END,
               date_added = CASE WHEN COALESCE(tracks.date_added, 0) > 0 THEN tracks.date_added ELSE excluded.date_added END,
               is_tidal = excluded.is_tidal,
               tidal_id = excluded.tidal_id,
               tidal_album_id = excluded.tidal_album_id,
               audio_quality = excluded.audio_quality,
               rg_track_gain = COALESCE(excluded.rg_track_gain, tracks.rg_track_gain),
               rg_track_peak = COALESCE(excluded.rg_track_peak, tracks.rg_track_peak),
               rg_album_gain = COALESCE(excluded.rg_album_gain, tracks.rg_album_gain),
               rg_album_peak = COALESCE(excluded.rg_album_peak, tracks.rg_album_peak),
               rg_source = COALESCE(NULLIF(excluded.rg_source, ''), NULLIF(tracks.rg_source, ''));",
        )?;
        stmt.execute(params![
            t.id, eff_path, eff_title, eff_artist, eff_aa, eff_album, eff_year, eff_genre,
            eff_track_number, eff_disk_number, t.duration, t.sample_rate, t.bits_per_sample,
            t.format, eff_cover, eff_date_added, is_tidal_int, t.tidal_id, t.tidal_album_id, t.audio_quality,
            rg_tg, rg_tp, rg_ag, rg_ap, rg_src, preserve_flag
        ])?;
        Ok(())
    }

    pub(crate) fn load_manual_edited_track_ids_conn(conn: &Connection) -> HashSet<String> {
        conn.query_row(
            "SELECT payload FROM app_cache WHERE cache_key = 'roo_manual_edited_track_ids_v1'",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .map(|v| v.into_iter().collect())
        .unwrap_or_default()
    }

    /// Match key of every known name with the MusicBrainz artists that use it.
    pub(crate) fn artist_name_owners(&self) -> HashMap<String, HashSet<String>> {
        let conn = self.conn.lock().unwrap();
        let mut out: HashMap<String, HashSet<String>> = HashMap::new();
        // The table is missing when an upgrade was put off
        let Ok(mut stmt) = conn.prepare("SELECT name_key, artist_id FROM mb_artist_names") else { return out };
        if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
            for (key, artist) in rows.flatten() {
                out.entry(key).or_default().insert(artist);
            }
        }
        out
    }

    /// Changes whenever people or their names change.
    pub fn credits_stamp(&self) -> String {
        let conn = self.conn.lock().unwrap();
        let one = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, String>(0)).unwrap_or_default();
        [
            one("SELECT COUNT(*) || ':' || COALESCE(MAX(id), 0) || ':' || COALESCE(MAX(updated_at), 0) FROM track_credits"),
            one("SELECT CAST(COUNT(*) AS TEXT) FROM mb_artist_names"),
            one("SELECT COUNT(*) || ':' || COALESCE(MAX(updated_at), 0) FROM metadata_kv_cache WHERE namespace = 'album_label'"),
        ]
        .join("|")
    }

    /// Match keys of every name that is known for this artist.
    pub fn artist_names(&self, artist: &str) -> HashSet<String> {
        let key = person_match_key(artist);
        if key.is_empty() || crate::identity::is_collective_artist(artist) {
            return HashSet::new();
        }
        let conn = self.conn.lock().unwrap();
        crate::identity::person_key_group(&conn, &key).unwrap_or_else(|_| HashSet::from([key]))
    }

    /// Tracks whose details the user edited by hand.
    pub fn manual_edited_track_ids(&self) -> HashSet<String> {
        Self::load_manual_edited_track_ids_conn(&self.conn.lock().unwrap())
    }

    pub fn insert_or_update_track(&self, t: &TrackRecord) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let manual_ids = Self::load_manual_edited_track_ids_conn(&conn);
        Self::upsert_track_with_conn(&conn, t, manual_ids.contains(&t.id))?;
        crate::album_merge::join_new_files(&conn, std::slice::from_ref(&t.id))
    }

    /// Insert or update a batch of tracks inside a single SQLite transaction
    /// (orders of magnitude faster than per-row autocommit during library import).
    pub fn bulk_upsert_tracks(&self, tracks: &[TrackRecord]) -> Result<usize> {
        if tracks.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock().unwrap();
        let manual_ids = Self::load_manual_edited_track_ids_conn(&conn);
        let tx = conn.transaction()?;
        let mut count = 0usize;
        for t in tracks {
            let preserve = manual_ids.contains(&t.id);
            Self::upsert_track_with_conn(&tx, t, preserve)?;
            if preserve || t.is_tidal {
                // What the file or TIDAL says is not what the album is called here
                Self::refresh_track_meta_credits_conn(&tx, &t.id)?;
            } else {
                for c in extract_artist_credits_from_track(t) {
                    let _ = Self::upsert_credit_with_conn(&tx, &c);
                }
            }
            count += 1;
        }
        let ids: Vec<String> = tracks.iter().map(|t| t.id.clone()).collect();
        crate::album_merge::join_new_files(&tx, &ids)?;
        tx.commit()?;
        Ok(count)
    }

    /// Files read by an earlier scan with the current scanner, keyed by path.
    pub fn get_scanned_file_states(&self) -> Result<HashMap<String, ScannedFileState>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT path, file_size, file_mtime_ms, cover_path FROM tracks
             WHERE file_size IS NOT NULL AND file_mtime_ms IS NOT NULL AND scan_revision = ?1",
        )?;
        let rows = stmt.query_map(params![SCAN_METADATA_REVISION], |row| {
            Ok((
                row.get::<_, String>(0)?,
                ScannedFileState {
                    file_size: row.get(1)?,
                    file_mtime_ms: row.get(2)?,
                    cover_path: row.get(3)?,
                },
            ))
        })?;
        let mut states = HashMap::new();
        for r in rows {
            let (path, state) = r?;
            states.insert(path, state);
        }
        Ok(states)
    }

    /// Remember size and modification time of files whose metadata has been stored.
    pub fn set_scanned_file_stamps(&self, stamps: &[ScannedFileStamp]) -> Result<()> {
        if stamps.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "UPDATE tracks SET file_size = ?2, file_mtime_ms = ?3, scan_revision = ?4 WHERE id = ?1",
            )?;
            for s in stamps {
                stmt.execute(params![s.track_id, s.file_size, s.file_mtime_ms, SCAN_METADATA_REVISION])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Persist all tracks (upserting local & TIDAL tracks) and prune any previously stored
    /// TIDAL tracks that were removed from the library.
    pub fn sync_library_tracks(&self, tracks: &[TrackRecord]) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let manual_ids = Self::load_manual_edited_track_ids_conn(&tx);

        let mut keep_tidal_paths: HashSet<String> = HashSet::new();
        for t in tracks {
            let eff_path = t.effective_path();
            if t.is_tidal || t.tidal_id.is_some() || eff_path.starts_with("tidal://") {
                keep_tidal_paths.insert(eff_path);
            }
            let _ = Self::upsert_track_with_conn(&tx, t, manual_ids.contains(&t.id));
            if t.is_tidal {
                let _ = Self::refresh_track_meta_credits_conn(&tx, &t.id);
                continue;
            }
            for c in extract_artist_credits_from_track(t) {
                let _ = Self::upsert_credit_with_conn(&tx, &c);
            }
        }

        // Remove TIDAL tracks that are no longer in the saved library list
        let existing_tidal_paths: Vec<String> = {
            let mut stmt = tx.prepare("SELECT path FROM tracks WHERE is_tidal = 1 OR path LIKE 'tidal://%'")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.filter_map(|r| r.ok()).collect()
        };

        for old_path in existing_tidal_paths {
            if !keep_tidal_paths.contains(&old_path) {
                let _ = tx.execute("DELETE FROM tracks WHERE path = ?1", params![old_path]);
            }
        }
        let _ = tx.execute(
            "DELETE FROM track_credits
             WHERE source = 'track_meta'
               AND NOT EXISTS (SELECT 1 FROM tracks t WHERE t.id = track_credits.track_id)",
            [],
        );

        tx.commit()?;
        Ok(())
    }

    /// Incrementally remove all persisted TIDAL tracks belonging to `tidal_album_id`
    /// without rewriting the rest of the library.
    pub fn remove_tidal_album(&self, tidal_album_id: &str) -> Result<usize> {
        let trimmed = tidal_album_id.trim();
        if trimmed.is_empty() {
            return Ok(0);
        }
        let bare = trimmed
            .strip_prefix("tidal_album_")
            .or_else(|| trimmed.strip_prefix("tidal_"))
            .unwrap_or(trimmed);
        let prefixed = format!("tidal_album_{}", bare);

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let deleted = tx.execute(
            "DELETE FROM tracks
             WHERE (is_tidal = 1 OR path LIKE 'tidal://%')
               AND (tidal_album_id = ?1 OR tidal_album_id = ?2 OR tidal_album_id = ?3)",
            params![trimmed, bare, prefixed],
        )?;
        if deleted > 0 {
            let _ = tx.execute(
                "DELETE FROM track_credits WHERE source = 'track_meta' AND track_id NOT IN (SELECT id FROM tracks)",
                [],
            );
        }
        tx.commit()?;
        Ok(deleted)
    }

    pub fn get_all_tracks(&self) -> Result<Vec<TrackRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, path, title, artist, album_artist, album, year, genre, track_number, disk_number, duration, sample_rate, bits_per_sample, format, cover_path, date_added, COALESCE(is_tidal, 0), tidal_id, tidal_album_id, audio_quality, rg_track_gain, rg_track_peak, rg_album_gain, rg_album_peak, rg_source
             FROM tracks ORDER BY album, track_number"
        )?;

        let rows = stmt.query_map([], |row| {
            let is_tidal_int: i64 = row.get(16)?;
            let path: String = row.get(1)?;
            Ok(TrackRecord {
                id: row.get(0)?,
                is_tidal: is_tidal_int != 0 || path.starts_with("tidal://"),
                path,
                title: row.get(2)?,
                artist: row.get(3)?,
                album_artist: row.get(4)?,
                album: row.get(5)?,
                year: row.get(6)?,
                genre: row.get(7)?,
                track_number: row.get(8)?,
                disk_number: row.get(9)?,
                duration: row.get(10)?,
                sample_rate: row.get(11)?,
                bits_per_sample: row.get(12)?,
                format: row.get(13)?,
                cover_path: row.get(14)?,
                date_added: row.get(15)?,
                tidal_id: row.get(17)?,
                tidal_album_id: row.get(18)?,
                audio_quality: row.get(19)?,
                rg_track_gain: row.get(20)?,
                rg_track_peak: row.get(21)?,
                rg_album_gain: row.get(22)?,
                rg_album_peak: row.get(23)?,
                rg_source: row.get(24)?,
                merge_id: None,
            })
        })?;

        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
        crate::album_merge::mark_merged(&conn, &mut list)?;
        Ok(list)
    }

    pub fn add_folder(&self, path: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        conn.execute(
            "INSERT OR IGNORE INTO folders (path, added_at) VALUES (?1, ?2)",
            params![path, now],
        )?;
        Ok(())
    }

    pub fn remove_folder(&self, path: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM folders WHERE path = ?1", params![path])?;

        // Escape SQLite LIKE wildcards with '!' and enforce a path separator boundary
        // so removing `D:\Music` never matches sibling `D:\Music2`.
        let trimmed = path.trim_end_matches(|c| c == '\\' || c == '/');
        let escaped: String = trimmed
            .chars()
            .flat_map(|c| match c {
                '!' | '%' | '_' => vec!['!', c],
                _ => vec![c],
            })
            .collect();
        let like_win = format!("{}\\%", escaped);
        let like_posix = format!("{}/%", escaped);

        conn.execute(
            "DELETE FROM tracks
             WHERE path = ?1
                OR path LIKE ?2 ESCAPE '!'
                OR path LIKE ?3 ESCAPE '!'",
            params![trimmed, like_win, like_posix],
        )?;
        let _ = conn.execute(
            "DELETE FROM track_credits
             WHERE source IN ('track_meta', 'local_tag')
               AND track_id != ''
               AND NOT EXISTS (SELECT 1 FROM tracks t WHERE t.id = track_credits.track_id)",
            [],
        );
        Ok(())
    }

    pub fn get_folders(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT path FROM folders")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        let mut res = Vec::new();
        for r in rows {
            res.push(r?);
        }
        Ok(res)
    }

    pub fn upsert_credits(&self, credits: &[CreditRecord], statuses: &[AlbumStatusInput]) -> Result<usize> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut saved = 0usize;
        let manual_ids = Self::load_manual_edited_track_ids_conn(&tx);
        for c in credits {
            // A scan names the album as the file does; a renamed album keeps its people together
            let renamed = if c.source == "local_tag" && manual_ids.contains(&c.track_id) {
                crate::album_edit::album_key_of(&tx, &c.track_id).ok().filter(|key| *key != c.album_key)
            } else {
                None
            };
            let moved = renamed.map(|album_key| CreditRecord { album_key, ..c.clone() });
            if Self::upsert_credit_with_conn(&tx, moved.as_ref().unwrap_or(c)).is_ok() {
                saved += 1;
            }
        }
        for st in statuses {
            let _ = Self::upsert_status_with_conn(&tx, st);
        }
        tx.commit()?;
        Ok(saved)
    }

    /// Removes credit rows that earlier versions misread as people: lyrics text, sort names and
    /// music publishers. Only touches this derived table, never the audio files or their tags.
    ///
    /// Runs once. The removed rows are kept as JSON in the same transaction, and that copy is also
    /// the mark that it ran, so an interrupted start leaves everything as it was.
    pub fn remove_misread_credits(&self) -> Result<usize> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let done: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM metadata_kv_cache WHERE namespace = ?1 AND entry_key = ?2)",
            params![REMOVED_CREDITS_COPY.0, REMOVED_CREDITS_COPY.1],
            |r| r.get(0),
        )?;
        if done {
            return Ok(0);
        }
        let mut ids: Vec<i64> = Vec::new();
        let mut copy: Vec<serde_json::Value> = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT id, track_id, album_key, person_name, person_norm, role, role_raw, source, updated_at
                 FROM track_credits
                 WHERE role_raw LIKE '%lyric%' OR role_raw LIKE '%sort%'
                    OR role_raw LIKE '%publish%' OR role_raw LIKE '%出版%'",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let raw: String = r.get(6)?;
                // Tag names are stored in capitals; ordinary role labels such as "Lyrics" stay
                let is_tag_name = !raw.chars().any(char::is_lowercase);
                if is_publisher_only_role(&raw) || (is_tag_name && is_lyrics_text_or_sort_key(&raw)) {
                    ids.push(r.get(0)?);
                    copy.push(serde_json::json!({
                        "trackId": r.get::<_, String>(1)?,
                        "albumKey": r.get::<_, String>(2)?,
                        "personName": r.get::<_, String>(3)?,
                        "personNorm": r.get::<_, String>(4)?,
                        "role": r.get::<_, String>(5)?,
                        "roleRaw": raw,
                        "source": r.get::<_, String>(7)?,
                        "updatedAt": r.get::<_, i64>(8)?,
                    }));
                }
            }
        }
        tx.execute(
            "INSERT INTO metadata_kv_cache (namespace, entry_key, value_json, updated_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                REMOVED_CREDITS_COPY.0,
                REMOVED_CREDITS_COPY.1,
                serde_json::to_string(&copy)?,
                now_unix_secs() as i64
            ],
        )?;
        {
            let mut stmt = tx.prepare("DELETE FROM track_credits WHERE id = ?1")?;
            for id in &ids {
                stmt.execute(params![id])?;
            }
        }
        tx.commit()?;
        Ok(ids.len())
    }

    /// Every stored spelling whose match key satisfies `wanted`, grouped by that key.
    fn person_spellings(
        conn: &Connection,
        wanted: impl Fn(&str) -> bool,
    ) -> Result<HashMap<String, Vec<String>>> {
        let mut stmt = conn.prepare("SELECT DISTINCT person_norm FROM track_credits")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out: HashMap<String, Vec<String>> = HashMap::new();
        for norm in rows.flatten() {
            let key = person_match_key(&norm);
            if !key.is_empty() && wanted(&key) {
                out.entry(key).or_default().push(norm);
            }
        }
        Ok(out)
    }

    pub fn get_all_credits(&self) -> Result<Vec<CreditRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT track_id, album_key, person_name, person_norm, role, role_raw, source, updated_at FROM track_credits",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(CreditRecord {
                track_id: row.get(0)?,
                album_key: row.get(1)?,
                person_name: row.get(2)?,
                person_norm: row.get(3)?,
                role: row.get(4)?,
                role_raw: row.get(5)?,
                source: row.get(6)?,
                updated_at: row.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_all_album_credit_statuses(&self) -> Result<Vec<AlbumStatusInput>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT album_key, source, credit_count, album_title, album_artist, is_tidal, tidal_album_id, year, cover_path
             FROM album_credit_status",
        )?;
        let rows = stmt.query_map([], |row| {
            let credit_count_i64: i64 = row.get(2)?;
            let is_tidal_i64: i64 = row.get(5)?;
            let year_i64: Option<i64> = row.get(7)?;
            Ok(AlbumStatusInput {
                album_key: row.get(0)?,
                source: row.get(1)?,
                credit_count: credit_count_i64.max(0) as usize,
                album_title: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                album_artist: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                is_tidal: is_tidal_i64 != 0,
                tidal_album_id: row.get(6)?,
                year: year_i64.and_then(|y| if y > 0 { Some(y as u32) } else { None }),
                cover_path: row.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn has_checked_album_credits(&self, album_key: &str) -> Result<bool> {
        if album_key.trim().is_empty() {
            return Ok(false);
        }
        let conn = self.conn.lock().unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(1) FROM album_credit_status WHERE album_key = ?1",
                params![album_key],
                |row| row.get(0),
            )
            .unwrap_or(0);
        Ok(count > 0)
    }

    pub fn get_credits_for_album(&self, album_key: &str, track_ids: &[String]) -> Result<Vec<CreditRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut rows_out: Vec<CreditRecord> = Vec::new();
        let mut seen: HashSet<(String, String, String, String)> = HashSet::new();

        if !album_key.trim().is_empty() {
            let mut stmt = conn.prepare(
                "SELECT track_id, album_key, person_name, person_norm, role, role_raw, source, updated_at
                 FROM track_credits
                 WHERE album_key = ?1",
            )?;
            let mapped = stmt.query_map(params![album_key], |row| {
                Ok(CreditRecord {
                    track_id: row.get(0)?,
                    album_key: row.get(1)?,
                    person_name: row.get(2)?,
                    person_norm: row.get(3)?,
                    role: row.get(4)?,
                    role_raw: row.get(5)?,
                    source: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            })?;
            for r in mapped.flatten() {
                let k = (r.track_id.clone(), r.person_norm.clone(), r.role.clone(), r.source.clone());
                if seen.insert(k) {
                    rows_out.push(r);
                }
            }
        }

        for chunk in track_ids.chunks(400) {
            if chunk.is_empty() {
                continue;
            }
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT track_id, album_key, person_name, person_norm, role, role_raw, source, updated_at
                 FROM track_credits
                 WHERE track_id IN ({})",
                placeholders
            );
            let mut stmt = conn.prepare(&sql)?;
            let params_ref: Vec<&dyn rusqlite::ToSql> =
                chunk.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            let mapped = stmt.query_map(params_ref.as_slice(), |row| {
                Ok(CreditRecord {
                    track_id: row.get(0)?,
                    album_key: row.get(1)?,
                    person_name: row.get(2)?,
                    person_norm: row.get(3)?,
                    role: row.get(4)?,
                    role_raw: row.get(5)?,
                    source: row.get(6)?,
                    updated_at: row.get(7)?,
                })
            })?;
            for r in mapped.flatten() {
                let k = (r.track_id.clone(), r.person_norm.clone(), r.role.clone(), r.source.clone());
                if seen.insert(k) {
                    rows_out.push(r);
                }
            }
        }

        crate::identity::drop_repeated_people(&conn, &mut rows_out)?;
        Ok(rows_out)
    }

    /// Return local tracks grouped by album for any local album having at least one analyzable track
    /// missing `rg_track_gain` (ignoring unsupported `.dff` and previously marked `rg_source = 'skip'`).
    pub fn get_local_tracks_missing_replaygain(&self, include_unc: bool) -> Result<Vec<TrackRecord>> {
        {
            let conn = self.conn.lock().unwrap();
            let probe_sql = if include_unc {
                "SELECT EXISTS(
                    SELECT 1 FROM tracks
                    WHERE COALESCE(is_tidal, 0) = 0
                      AND path NOT LIKE 'tidal://%'
                      AND TRIM(path) != ''
                      AND LOWER(path) NOT LIKE '%.dff'
                      AND rg_track_gain IS NULL
                      AND COALESCE(rg_source, '') != 'skip'
                )"
            } else {
                "SELECT EXISTS(
                    SELECT 1 FROM tracks
                    WHERE COALESCE(is_tidal, 0) = 0
                      AND path NOT LIKE 'tidal://%'
                      AND TRIM(path) != ''
                      AND substr(path, 1, 2) != '\\\\'
                      AND substr(path, 1, 2) != '//'
                      AND LOWER(path) NOT LIKE '%.dff'
                      AND rg_track_gain IS NULL
                      AND COALESCE(rg_source, '') != 'skip'
                )"
            };
            let has_missing: bool = conn
                .query_row(probe_sql, [], |r| r.get::<_, i64>(0))
                .unwrap_or(1)
                != 0;
            if !has_missing {
                return Ok(Vec::new());
            }
        }
        let all = self.get_all_tracks()?;
        let mut needs_album: HashSet<String> = HashSet::new();
        let mut candidates: Vec<TrackRecord> = Vec::new();
        for t in all {
            if t.is_tidal || t.path.starts_with("tidal://") || t.path.trim().is_empty() {
                continue;
            }
            if !include_unc && (t.path.starts_with("\\\\") || t.path.starts_with("//")) {
                continue;
            }
            let lower_path = t.path.to_ascii_lowercase();
            let is_unsupported = lower_path.ends_with(".dff");
            let is_skipped = t.rg_source.as_deref() == Some("skip");
            if t.rg_track_gain.is_none() && !is_unsupported && !is_skipped {
                needs_album.insert(canonical_album_key_for_track(&t));
            }
            candidates.push(t);
        }
        if needs_album.is_empty() {
            return Ok(Vec::new());
        }
        candidates.retain(|t| needs_album.contains(&canonical_album_key_for_track(t)));
        Ok(candidates)
    }

    /// Return saved TIDAL library tracks grouped by album for any TIDAL album having at least one
    /// track missing `rg_track_gain` or `rg_album_gain`.
    pub fn get_tidal_tracks_missing_replaygain(&self) -> Result<Vec<TrackRecord>> {
        {
            let conn = self.conn.lock().unwrap();
            let has_missing: bool = conn
                .query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM tracks
                        WHERE (COALESCE(is_tidal, 0) = 1 OR path LIKE 'tidal://%')
                          AND (rg_track_gain IS NULL OR rg_album_gain IS NULL)
                    )",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(1)
                != 0;
            if !has_missing {
                return Ok(Vec::new());
            }
        }
        let all = self.get_all_tracks()?;
        let mut needs_album: HashSet<String> = HashSet::new();
        let mut candidates: Vec<TrackRecord> = Vec::new();
        for t in all {
            if !(t.is_tidal || t.path.starts_with("tidal://")) {
                continue;
            }
            if t.rg_track_gain.is_none() || t.rg_album_gain.is_none() {
                let grp = t
                    .tidal_album_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|aid| format!("tidal_alb:{}", aid))
                    .unwrap_or_else(|| canonical_album_key_for_track(&t));
                needs_album.insert(grp);
            }
            candidates.push(t);
        }
        if needs_album.is_empty() {
            return Ok(Vec::new());
        }
        candidates.retain(|t| {
            let grp = t
                .tidal_album_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|aid| format!("tidal_alb:{}", aid))
                .unwrap_or_else(|| canonical_album_key_for_track(t));
            needs_album.contains(&grp)
        });
        Ok(candidates)
    }

    /// Persist computed ReplayGain analysis values without overwriting non-NULL existing tags when `None` is passed.
    pub fn update_tracks_replaygain(
        &self,
        updates: &[(String, Option<f64>, Option<f64>, Option<f64>, Option<f64>, Option<String>)],
    ) -> Result<usize> {
        if updates.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut updated = 0usize;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE tracks
                 SET rg_track_gain = COALESCE(?2, rg_track_gain),
                     rg_track_peak = COALESCE(?3, rg_track_peak),
                     rg_album_gain = COALESCE(?4, rg_album_gain),
                     rg_album_peak = COALESCE(?5, rg_album_peak),
                     rg_source = COALESCE(NULLIF(rg_source, ''), ?6)
                 WHERE id = ?1",
            )?;
            for (id, tg, tp, ag, ap, src) in updates {
                updated += stmt.execute(params![id, tg, tp, ag, ap, src])?;
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    pub fn get_local_tracks_missing_rg_source(&self) -> Result<Vec<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, path
             FROM tracks
             WHERE COALESCE(is_tidal, 0) = 0
               AND path NOT LIKE 'tidal://%'
               AND rg_track_gain IS NOT NULL
               AND (rg_source IS NULL OR rg_source = '')",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    }

    pub fn update_tracks_rg_source(&self, updates: &[(String, String)]) -> Result<usize> {
        if updates.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut updated = 0usize;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE tracks
                 SET rg_source = ?2
                 WHERE id = ?1 AND (rg_source IS NULL OR rg_source = '')",
            )?;
            for (id, src) in updates {
                updated += stmt.execute(params![id, src])?;
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    fn row_to_track_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<TrackRecord> {
        let is_tidal_int: i64 = row.get(16)?;
        let path: String = row.get(1)?;
        Ok(TrackRecord {
            id: row.get(0)?,
            is_tidal: is_tidal_int != 0 || path.starts_with("tidal://"),
            path,
            title: row.get(2)?,
            artist: row.get(3)?,
            album_artist: row.get(4)?,
            album: row.get(5)?,
            year: row.get(6)?,
            genre: row.get(7)?,
            track_number: row.get(8)?,
            disk_number: row.get(9)?,
            duration: row.get(10)?,
            sample_rate: row.get(11)?,
            bits_per_sample: row.get(12)?,
            format: row.get(13)?,
            cover_path: row.get(14)?,
            date_added: row.get(15)?,
            tidal_id: row.get(17)?,
            tidal_album_id: row.get(18)?,
            audio_quality: row.get(19)?,
            rg_track_gain: row.get(20)?,
            rg_track_peak: row.get(21)?,
            rg_album_gain: row.get(22)?,
            rg_album_peak: row.get(23)?,
            rg_source: row.get(24)?,
            merge_id: None,
        })
    }

    pub(crate) fn track_by_id(conn: &Connection, track_id: &str) -> Result<TrackRecord> {
        Ok(conn
            .prepare_cached(
                "SELECT id, path, title, artist, album_artist, album, year, genre, track_number, disk_number, duration, sample_rate, bits_per_sample, format, cover_path, date_added, COALESCE(is_tidal, 0), tidal_id, tidal_album_id, audio_quality, rg_track_gain, rg_track_peak, rg_album_gain, rg_album_peak, rg_source
                 FROM tracks WHERE id = ?1",
            )?
            .query_row(params![track_id], Self::row_to_track_record)?)
    }

    pub(crate) fn refresh_track_meta_credits_conn(conn: &Connection, track_id: &str) -> Result<()> {
        let _ = conn.execute(
            "DELETE FROM track_credits WHERE track_id = ?1 AND source = 'track_meta'",
            params![track_id],
        );
        if let Ok(track) = Self::track_by_id(conn, track_id) {
            for c in extract_artist_credits_from_track(&track) {
                let _ = Self::upsert_credit_with_conn(conn, &c);
            }
        }
        Ok(())
    }

    /// Partially update specific columns for targeted track IDs inside one SQLite transaction,
    /// avoiding full-library IPC serialization and re-sync overhead.
    pub fn update_tracks_partial(&self, patches: &[TrackPatch]) -> Result<usize> {
        if patches.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut updated = 0usize;
        let mut credit_refresh_ids: Vec<String> = Vec::new();
        // These patches come from lookups; an album the person edited keeps the person's texts
        let manual_ids = Self::load_manual_edited_track_ids_conn(&tx);
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE tracks
                 SET genre           = COALESCE(NULLIF(?2, ''), genre),
                     artist          = COALESCE(NULLIF(?3, ''), artist),
                     album_artist    = COALESCE(NULLIF(?4, ''), album_artist),
                     album           = COALESCE(NULLIF(?5, ''), album),
                     title           = COALESCE(NULLIF(?6, ''), title),
                     year            = COALESCE(?7, year),
                     sample_rate     = COALESCE(?8, sample_rate),
                     bits_per_sample = COALESCE(?9, bits_per_sample),
                     format          = COALESCE(NULLIF(?10, ''), format),
                     cover_path      = COALESCE(NULLIF(?11, ''), cover_path),
                     audio_quality   = COALESCE(NULLIF(?12, ''), audio_quality),
                     rg_track_gain   = COALESCE(?13, rg_track_gain),
                     rg_track_peak   = COALESCE(?14, rg_track_peak),
                     rg_album_gain   = COALESCE(?15, rg_album_gain),
                     rg_album_peak   = COALESCE(?16, rg_album_peak),
                     rg_source       = COALESCE(NULLIF(rg_source, ''), NULLIF(?17, ''))
                 WHERE id = ?1",
            )?;
            for p in patches {
                let id = p.id.trim();
                if id.is_empty() {
                    continue;
                }
                let manual = manual_ids.contains(id);
                let own = if manual { crate::tidal_edit::changed_fields(&tx, id)? } else { None };
                let open = |field: &str| !manual || own.as_ref().is_some_and(|f| !f.contains(field));
                let changed = stmt.execute(params![
                    id,
                    p.genre.as_deref().filter(|_| open("genre")),
                    p.artist.as_deref().filter(|_| open("artist")),
                    p.album_artist.as_deref().filter(|_| open("albumArtist")),
                    p.album.as_deref().filter(|_| open("album")),
                    p.title.as_deref().filter(|_| open("title")),
                    p.year.filter(|&y| y > 0 && open("year")),
                    p.sample_rate.filter(|&sr| sr > 0),
                    p.bits_per_sample.filter(|&bps| bps > 0),
                    p.format.as_deref(),
                    p.cover_path.as_deref().filter(|_| own.is_none() || open("cover")),
                    p.audio_quality.as_deref(),
                    p.rg_track_gain.filter(|v| v.is_finite()),
                    p.rg_track_peak.filter(|v| v.is_finite() && *v > 0.0),
                    p.rg_album_gain.filter(|v| v.is_finite()),
                    p.rg_album_peak.filter(|v| v.is_finite() && *v > 0.0),
                    p.rg_source.as_deref(),
                ])?;
                if changed > 0 {
                    updated += changed;
                    if p.artist.is_some() || p.album_artist.is_some() || p.album.is_some() {
                        credit_refresh_ids.push(id.to_string());
                    }
                }
            }
        }
        for tid in credit_refresh_ids {
            Self::refresh_track_meta_credits_conn(&tx, &tid)?;
        }
        tx.commit()?;
        Ok(updated)
    }

    /// Persist a resolved artist name onto the local tracks of the album `album_title` whose artist is
    /// not known, without rewriting the full library. Other albums may have the same title: only folders
    /// with a track of that title that says nothing about its artist count. What a person edited stays.
    pub fn update_album_artist(&self, album_title: &str, artist_name: &str) -> Result<usize> {
        let alb = album_title.trim();
        let art = artist_name.trim();
        if alb.is_empty() || art.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let manual_ids = Self::load_manual_edited_track_ids_conn(&tx);
        // id, folder, whether the artist is unknown; the album artist of all of them is unknown
        let open: Vec<(String, String, bool)> = {
            let mut stmt = tx.prepare(
                "SELECT id, COALESCE(path, ''), COALESCE(album_artist, ''), COALESCE(artist, '')
                 FROM tracks
                 WHERE LOWER(TRIM(album)) = LOWER(TRIM(?1))",
            )?;
            let rows = stmt.query_map(params![alb], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?))
            })?;
            rows.filter_map(|r| r.ok())
                .filter(|(id, _, album_artist, _)| crate::catalog::is_unknown_artist_label(album_artist) && !manual_ids.contains(id))
                .map(|(id, path, _, artist)| {
                    let folder = path.rfind(['/', '\\']).map_or("", |i| &path[..i]).to_string();
                    (id, folder, crate::catalog::is_unknown_artist_label(&artist))
                })
                .collect()
        };
        let folders: HashSet<&str> = open.iter().filter(|(_, _, unknown)| *unknown).map(|(_, f, _)| f.as_str()).collect();
        let mut updated = 0;
        for (id, _, unknown) in open.iter().filter(|(_, f, _)| folders.contains(f.as_str())) {
            updated += tx.execute(
                "UPDATE tracks SET album_artist = ?2, artist = CASE WHEN ?3 THEN ?2 ELSE artist END WHERE id = ?1",
                params![id, art, unknown],
            )?;
            Self::refresh_track_meta_credits_conn(&tx, id)?;
        }
        tx.commit()?;
        Ok(updated)
    }

    /// Batch-check which candidate albums already possess deep external credits
    /// (`tidal | wikipedia | musicbrainz | baidu | netease` with role `producer | composer | lyricist | arranger | musician | engineer`)
    /// in a single SQLite pass, eliminating N+1 per-album IPC calls during background enrichment.
    pub fn get_batch_album_credit_flags(&self, queries: &[AlbumCreditsLookupInput]) -> Result<Vec<AlbumCreditFlags>> {
        if queries.is_empty() {
            return Ok(Vec::new());
        }
        let mut flags = vec![AlbumCreditFlags::default(); queries.len()];
        let mut by_album_key: HashMap<String, Vec<usize>> = HashMap::with_capacity(queries.len());
        let mut by_track_id: HashMap<String, Vec<usize>> = HashMap::new();

        for (idx, q) in queries.iter().enumerate() {
            let ak = q.album_key.trim();
            if !ak.is_empty() {
                by_album_key.entry(ak.to_string()).or_default().push(idx);
            }
            for tid in &q.track_ids {
                let t = tid.trim();
                if !t.is_empty() {
                    by_track_id.entry(t.to_string()).or_default().push(idx);
                }
            }
        }

        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare_cached(
            "SELECT track_id, album_key, source
             FROM track_credits
             WHERE LOWER(TRIM(source)) IN ('tidal', 'wikipedia', 'musicbrainz', 'baidu', 'netease')
               AND LOWER(TRIM(role)) IN ('producer', 'composer', 'lyricist', 'arranger', 'musician', 'engineer')",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;

        for row in rows.flatten() {
            let (track_id, album_key, source) = row;
            let is_tidal = source.trim().eq_ignore_ascii_case("tidal");
            if let Some(indices) = by_album_key.get(album_key.trim()) {
                for &idx in indices {
                    flags[idx].has_external_deep = true;
                    if is_tidal {
                        flags[idx].has_tidal_deep = true;
                    }
                }
            }
            let tid = track_id.trim();
            if !tid.is_empty() {
                if let Some(indices) = by_track_id.get(tid) {
                    for &idx in indices {
                        flags[idx].has_external_deep = true;
                        if is_tidal {
                            flags[idx].has_tidal_deep = true;
                        }
                    }
                }
            }
        }

        Ok(flags)
    }

    pub fn get_app_caches(&self, keys: Option<&[String]>) -> Result<HashMap<String, String>> {
        let conn = self.conn.lock().unwrap();
        let mut out = HashMap::new();
        match keys {
            Some(list) if !list.is_empty() => {
                for chunk in list.chunks(400) {
                    let placeholders = vec!["?"; chunk.len()].join(",");
                    let sql = format!(
                        "SELECT cache_key, payload FROM app_cache WHERE cache_key IN ({})",
                        placeholders
                    );
                    let mut stmt = conn.prepare(&sql)?;
                    let params_ref: Vec<&dyn rusqlite::ToSql> =
                        chunk.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
                    let rows = stmt.query_map(params_ref.as_slice(), |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?;
                    for r in rows.flatten() {
                        out.insert(r.0, r.1);
                    }
                }
            }
            _ => {
                let mut stmt = conn.prepare("SELECT cache_key, payload FROM app_cache")?;
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                for r in rows.flatten() {
                    out.insert(r.0, r.1);
                }
            }
        }
        Ok(out)
    }

    pub fn set_app_cache(&self, cache_key: &str, payload: &str) -> Result<()> {
        let key = cache_key.trim();
        if key.is_empty() {
            return Ok(());
        }
        let now = now_unix_secs();
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare_cached(
            "INSERT INTO app_cache (cache_key, payload, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(cache_key) DO UPDATE SET
               payload = excluded.payload,
               updated_at = excluded.updated_at",
        )?;
        stmt.execute(params![key, payload, now])?;
        Ok(())
    }

    pub fn set_app_caches_batch(&self, entries: &[(String, String)]) -> Result<usize> {
        if entries.is_empty() {
            return Ok(0);
        }
        let now = now_unix_secs();
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut count = 0usize;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO app_cache (cache_key, payload, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(cache_key) DO UPDATE SET
                   payload = excluded.payload,
                   updated_at = excluded.updated_at",
            )?;
            for (k, v) in entries {
                let key = k.trim();
                if key.is_empty() {
                    continue;
                }
                count += stmt.execute(params![key, v, now])?;
            }
        }
        tx.commit()?;
        Ok(count)
    }

    pub fn get_manual_edited_track_ids(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let ids = Self::load_manual_edited_track_ids_conn(&conn);
        let sorted: BTreeSet<String> = ids.into_iter().collect();
        Ok(sorted.into_iter().collect())
    }

    pub fn merge_manual_edited_track_ids(&self, ids: &[String]) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut existing = Self::load_manual_edited_track_ids_conn(&tx);
        let mut added = 0usize;
        for id in ids {
            let clean = id.trim();
            if !clean.is_empty() && existing.insert(clean.to_string()) {
                added += 1;
            }
        }
        if added > 0 {
            let sorted: Vec<String> = existing.into_iter().collect::<BTreeSet<_>>().into_iter().collect();
            if let Ok(payload) = serde_json::to_string(&sorted) {
                tx.execute(
                    "INSERT INTO app_cache (cache_key, payload, updated_at)
                     VALUES ('roo_manual_edited_track_ids_v1', ?1, ?2)
                     ON CONFLICT(cache_key) DO UPDATE SET
                       payload = excluded.payload,
                       updated_at = excluded.updated_at",
                    params![payload, now_unix_secs()],
                )?;
            }
        }
        tx.commit()?;
        Ok(added)
    }

    pub fn get_unchecked_local_tracks(&self, limit: usize, include_unc: bool) -> Result<Vec<TrackRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.conn.lock().unwrap();

        let mut checked_albums: HashSet<String> = HashSet::new();
        {
            let mut stmt = conn.prepare("SELECT album_key FROM album_credit_status")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for k in rows.flatten() {
                checked_albums.insert(k);
            }
        }

        let mut stmt = conn.prepare(
            "SELECT t.id, t.path, t.title, t.artist, t.album_artist, t.album, t.year, t.genre,
                    t.track_number, t.disk_number, t.duration, t.sample_rate, t.bits_per_sample,
                    t.format, t.cover_path, t.date_added, COALESCE(t.is_tidal, 0), t.tidal_id,
                    t.tidal_album_id, t.audio_quality,
                    t.rg_track_gain, t.rg_track_peak, t.rg_album_gain, t.rg_album_peak, t.rg_source
             FROM tracks t
             WHERE COALESCE(t.is_tidal, 0) = 0 AND t.path NOT LIKE 'tidal://%'",
        )?;
        let rows = stmt.query_map([], |row| {
            let is_tidal_int: i64 = row.get(16)?;
            let path: String = row.get(1)?;
            Ok(TrackRecord {
                id: row.get(0)?,
                is_tidal: is_tidal_int != 0 || path.starts_with("tidal://"),
                path,
                title: row.get(2)?,
                artist: row.get(3)?,
                album_artist: row.get(4)?,
                album: row.get(5)?,
                year: row.get(6)?,
                genre: row.get(7)?,
                track_number: row.get(8)?,
                disk_number: row.get(9)?,
                duration: row.get(10)?,
                sample_rate: row.get(11)?,
                bits_per_sample: row.get(12)?,
                format: row.get(13)?,
                cover_path: row.get(14)?,
                date_added: row.get(15)?,
                tidal_id: row.get(17)?,
                tidal_album_id: row.get(18)?,
                audio_quality: row.get(19)?,
                rg_track_gain: row.get(20)?,
                rg_track_peak: row.get(21)?,
                rg_album_gain: row.get(22)?,
                rg_album_peak: row.get(23)?,
                rg_source: row.get(24)?,
                merge_id: None,
            })
        })?;

        let mut out = Vec::with_capacity(limit.min(128));
        for t in rows.flatten() {
            if !include_unc && (t.path.starts_with("\\\\") || t.path.starts_with("//")) {
                continue;
            }
            let a_key = canonical_album_key_for_track(&t);
            if !checked_albums.contains(&a_key) {
                out.push(t);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    pub fn get_unchecked_tidal_albums(&self, limit: usize) -> Result<Vec<(String, String, String, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut checked: HashSet<String> = HashSet::new();
        {
            let mut stmt = conn.prepare("SELECT album_key FROM album_credit_status")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for k in rows.flatten() {
                checked.insert(k);
            }
        }

        let mut stmt = conn.prepare(
            "SELECT DISTINCT tidal_album_id, album, COALESCE(NULLIF(album_artist, ''), artist)
             FROM tracks
             WHERE COALESCE(is_tidal, 0) = 1 AND tidal_album_id IS NOT NULL AND tidal_album_id != ''",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;

        let mut out = Vec::new();
        for r in rows.flatten() {
            let a_key = canonical_album_key(true, Some(&r.0), &r.1, &r.2);
            if !checked.contains(&a_key) {
                out.push((a_key, r.0, r.1, r.2));
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    pub fn get_credit_stats(&self) -> Result<CreditStatsSummary> {
        let conn = self.conn.lock().unwrap();
        let total_credits: i64 = conn
            .query_row("SELECT COUNT(1) FROM track_credits", [], |r| r.get(0))
            .unwrap_or(0);
        let albums_checked: i64 = conn
            .query_row("SELECT COUNT(1) FROM album_credit_status", [], |r| r.get(0))
            .unwrap_or(0);
        let mut summary = CreditStatsSummary {
            total_credits: total_credits as usize,
            albums_checked: albums_checked as usize,
            ..Default::default()
        };
        let mut stmt = conn.prepare(
            "SELECT role, COUNT(DISTINCT person_norm) FROM track_credits GROUP BY role",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for (role, cnt) in rows.flatten() {
            match role.as_str() {
                "composer" => summary.composer_count = cnt as usize,
                "producer" => summary.producer_count = cnt as usize,
                "lyricist" => summary.lyricist_count = cnt as usize,
                "arranger" => summary.arranger_count = cnt as usize,
                "musician" => summary.musician_count = cnt as usize,
                "artist" => summary.artist_count = cnt as usize,
                _ => {}
            }
        }
        Ok(summary)
    }

    /// 名稱包含 `query` 的作曲家：回傳（曲目 id → 人名, 專輯鍵 → 人名），後者為未指定曲目的專輯層級名單。
    pub fn find_composer_matches(
        &self,
        query: &str,
    ) -> Result<(HashMap<String, String>, HashMap<String, String>)> {
        let mut by_track = HashMap::new();
        let mut by_album = HashMap::new();
        let q_key = fold_han(&person_match_key(query));
        if q_key.is_empty() {
            return Ok((by_track, by_album));
        }
        let conn = self.conn.lock().unwrap();
        let spellings = Self::person_spellings(&conn, |key| fold_han(key).contains(&q_key))?;
        let mut stmt = conn.prepare(
            "SELECT track_id, album_key, person_name FROM track_credits
             WHERE role = 'composer' AND person_norm = ?1",
        )?;
        for norm in spellings.into_values().flatten() {
            let rows = stmt.query_map([norm], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })?;
            for (track_id, album_key, name) in rows.flatten() {
                if track_id.is_empty() {
                    by_album.entry(album_key).or_insert(name);
                } else {
                    by_track.entry(track_id).or_insert(name);
                }
            }
        }
        Ok((by_track, by_album))
    }

    pub fn list_credit_people(
        &self,
        role_filter: Option<&str>,
        query: Option<&str>,
        limit: usize,
    ) -> Result<Vec<CreditDirectoryEntry>> {
        let conn = self.conn.lock().unwrap();
        let q_key = query.map(|q| fold_han(&person_match_key(q))).unwrap_or_default();
        let rf = role_filter.unwrap_or("").trim().to_lowercase();
        let spellings = Self::person_spellings(&conn, |key| fold_han(key).contains(&q_key))?;
        let key_of: HashMap<String, String> = spellings
            .into_iter()
            .flat_map(|(key, norms)| norms.into_iter().map(move |n| (n, key.clone())))
            .collect();
        if key_of.is_empty() {
            return Ok(Vec::new());
        }

        let mut stmt = conn.prepare(
            "SELECT person_norm, person_name, role, album_key, track_id FROM track_credits",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;

        struct Acc {
            display_name: String,
            norm: String,
            roles: BTreeSet<String>,
            albums: HashSet<String>,
            tracks: HashSet<String>,
        }
        let mut by_person: HashMap<String, Acc> = HashMap::new();
        for (p_norm, p_name, role, a_key, t_id) in rows.flatten() {
            if !rf.is_empty() && rf != "all" && role != rf {
                continue;
            }
            let Some(key) = key_of.get(&p_norm) else {
                continue;
            };
            let entry = by_person.entry(key.clone()).or_insert_with(|| Acc {
                display_name: p_name.clone(),
                norm: p_norm.clone(),
                roles: BTreeSet::new(),
                albums: HashSet::new(),
                tracks: HashSet::new(),
            });
            if p_name.len() > entry.display_name.len() {
                entry.display_name = p_name;
            }
            entry.roles.insert(role);
            entry.albums.insert(a_key);
            if !t_id.is_empty() {
                entry.tracks.insert(t_id);
            }
        }

        // With a query: exact names first, then names that start with it, then the rest
        let rank = |norm: &str| {
            let key = person_match_key(norm);
            if q_key.is_empty() || key == q_key {
                0
            } else if key.starts_with(&q_key) {
                1
            } else {
                2
            }
        };
        let mut list: Vec<CreditDirectoryEntry> = by_person
            .into_values()
            .map(|acc| CreditDirectoryEntry {
                person_name: acc.display_name,
                person_norm: acc.norm,
                roles: dedup_roles_sorted(acc.roles),
                album_count: acc.albums.len(),
                track_count: acc.tracks.len(),
            })
            .collect();

        list.sort_by(|a, b| {
            rank(&a.person_norm)
                .cmp(&rank(&b.person_norm))
                .then_with(|| b.album_count.cmp(&a.album_count))
                .then_with(|| b.track_count.cmp(&a.track_count))
                .then_with(|| a.person_name.cmp(&b.person_name))
        });
        list.truncate(limit.max(1));
        Ok(list)
    }

    pub fn compare_album_credits(
        &self,
        src_album_key: &str,
        src_track_ids: &[String],
        inline_credits: &[CreditRecord],
        role_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<AlbumComparisonMatch>> {
        // 1. Collect source credits (DB + inline fallback)
        let db_src_credits = self.get_credits_for_album(src_album_key, src_track_ids)?;
        let mut src_people: HashMap<String, (String, BTreeSet<String>)> = HashMap::new();
        let src_track_set: HashSet<String> = src_track_ids.iter().cloned().collect();
        let src_tidal_id = src_album_key.strip_prefix("tidal:").map(|s| s.to_string());

        for c in inline_credits.iter().chain(db_src_credits.iter()) {
            if c.person_norm.is_empty() {
                continue;
            }
            let entry = src_people
                .entry(person_match_key(&c.person_norm))
                .or_insert_with(|| (c.person_name.clone(), BTreeSet::new()));
            if c.person_name.len() >= entry.0.len() {
                entry.0 = c.person_name.clone();
            }
            entry.1.insert(c.role.clone());
        }

        let rf = role_filter.unwrap_or("").trim().to_lowercase();
        if !rf.is_empty() && rf != "all" {
            src_people.retain(|_, (_, roles)| roles.contains(&rf));
        }

        if src_people.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.conn.lock().unwrap();
        // The same person under other names, as on the person's own page
        let mut src_key_of: HashMap<String, String> = src_people.keys().map(|k| (k.clone(), k.clone())).collect();
        for key in src_people.keys() {
            for other in crate::identity::person_key_group(&conn, key)? {
                src_key_of.entry(other).or_insert_with(|| key.clone());
            }
        }
        let spellings = Self::person_spellings(&conn, |key| src_key_of.contains_key(key))?;
        let key_of: HashMap<String, String> = spellings
            .into_iter()
            .flat_map(|(key, norms)| {
                let src_key = src_key_of[&key].clone();
                norms.into_iter().map(move |n| (n, src_key.clone()))
            })
            .collect();
        let person_keys: Vec<String> = key_of.keys().cloned().collect();

        #[derive(Default)]
        struct CandAlbumAcc {
            album_key: String,
            album_title: String,
            album_artist: String,
            is_tidal: bool,
            tidal_album_id: Option<String>,
            year: Option<u32>,
            cover_path: Option<String>,
            track_ids: BTreeSet<String>,
            overlap_roles: HashMap<String, BTreeSet<String>>,
        }

        let mut cand_map: HashMap<String, CandAlbumAcc> = HashMap::new();

        for chunk in person_keys.chunks(400) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT tc.track_id, tc.album_key, tc.person_norm, tc.role,
                        COALESCE(tr.album, ''), COALESCE(NULLIF(tr.album_artist, ''), tr.artist, ''),
                        COALESCE(tr.is_tidal, 0), tr.tidal_album_id, tr.year, tr.cover_path,
                        COALESCE(st.album_title, ''), COALESCE(st.album_artist, ''),
                        COALESCE(st.is_tidal, 0), st.tidal_album_id, st.year, st.cover_path
                 FROM track_credits tc
                 LEFT JOIN tracks tr ON tr.id = tc.track_id
                 LEFT JOIN album_credit_status st ON st.album_key = tc.album_key
                 WHERE tc.person_norm IN ({})",
                placeholders
            );
            let mut stmt = conn.prepare(&sql)?;
            let params_ref: Vec<&dyn rusqlite::ToSql> =
                chunk.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            let rows = stmt.query_map(params_ref.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<u32>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, String>(11)?,
                    row.get::<_, i64>(12)?,
                    row.get::<_, Option<String>>(13)?,
                    row.get::<_, Option<u32>>(14)?,
                    row.get::<_, Option<String>>(15)?,
                ))
            })?;

            for r in rows.flatten() {
                let (
                    track_id,
                    row_album_key,
                    person_norm,
                    cand_role,
                    tr_album,
                    tr_artist,
                    tr_is_tidal,
                    tr_tidal_album_id,
                    tr_year,
                    tr_cover,
                    st_album,
                    st_artist,
                    st_is_tidal,
                    st_tidal_album_id,
                    st_year,
                    st_cover,
                ) = r;

                if (!track_id.is_empty() && src_track_set.contains(&track_id))
                    || (!src_album_key.is_empty() && row_album_key == src_album_key)
                {
                    continue;
                }

                let is_tidal = tr_is_tidal != 0 || st_is_tidal != 0 || row_album_key.starts_with("tidal:");
                let tidal_album_id = tr_tidal_album_id.or(st_tidal_album_id);
                if let (Some(src_tid), Some(cand_tid)) = (src_tidal_id.as_deref(), tidal_album_id.as_deref()) {
                    if src_tid == cand_tid {
                        continue;
                    }
                }

                let eff_title = if !tr_album.is_empty() { tr_album } else { st_album };
                let eff_artist = if !tr_artist.is_empty() { tr_artist } else { st_artist };
                let eff_key = if !eff_title.is_empty() {
                    canonical_album_key(is_tidal, tidal_album_id.as_deref(), &eff_title, &eff_artist)
                } else {
                    row_album_key.clone()
                };
                if !src_album_key.is_empty() && eff_key == src_album_key {
                    continue;
                }

                let acc = cand_map.entry(eff_key.clone()).or_insert_with(|| CandAlbumAcc {
                    album_key: eff_key,
                    album_title: eff_title.clone(),
                    album_artist: eff_artist.clone(),
                    is_tidal,
                    tidal_album_id: tidal_album_id.clone(),
                    year: tr_year.or(st_year),
                    cover_path: tr_cover.clone().or_else(|| st_cover.clone()),
                    track_ids: BTreeSet::new(),
                    overlap_roles: HashMap::new(),
                });
                if acc.album_title.is_empty() && !eff_title.is_empty() {
                    acc.album_title = eff_title;
                }
                if acc.album_artist.is_empty() && !eff_artist.is_empty() {
                    acc.album_artist = eff_artist;
                }
                if acc.year.is_none() {
                    acc.year = tr_year.or(st_year);
                }
                if acc.cover_path.is_none() {
                    acc.cover_path = tr_cover.or(st_cover);
                }
                if !track_id.is_empty() {
                    acc.track_ids.insert(track_id);
                }
                if let Some(key) = key_of.get(&person_norm) {
                    acc.overlap_roles.entry(key.clone()).or_default().insert(cand_role);
                }
            }
        }

        let mut results = Vec::new();
        for (_, acc) in cand_map {
            if acc.album_title.is_empty() && acc.track_ids.is_empty() {
                continue;
            }
            let mut shared_people = Vec::new();
            let mut total_score = 0usize;

            for (p_norm, cand_roles_set) in &acc.overlap_roles {
                if let Some((display_name, src_roles_set)) = src_people.get(p_norm) {
                    let src_roles = dedup_roles_sorted(src_roles_set.clone());
                    let cand_roles = dedup_roles_sorted(cand_roles_set.clone());
                    let max_w = src_roles
                        .iter()
                        .chain(cand_roles.iter())
                        .map(|r| role_match_weight(r))
                        .max()
                        .unwrap_or(15);
                    let same_role_bonus = if src_roles.iter().any(|r| cand_roles.contains(r)) { 10 } else { 4 };
                    total_score += max_w + same_role_bonus;

                    shared_people.push(SharedCreditPerson {
                        person_name: display_name.clone(),
                        person_norm: normalize_person_name(display_name),
                        src_roles,
                        cand_roles,
                    });
                }
            }

            if shared_people.is_empty() {
                continue;
            }
            shared_people.sort_by(|a, b| {
                let wa = a.src_roles.iter().map(|r| role_match_weight(r)).max().unwrap_or(0);
                let wb = b.src_roles.iter().map(|r| role_match_weight(r)).max().unwrap_or(0);
                wb.cmp(&wa).then_with(|| a.person_name.cmp(&b.person_name))
            });

            // Cross-collaborator bonus when 2+ distinct crew members overlap
            if shared_people.len() > 1 {
                total_score += (shared_people.len() - 1) * 15;
            }

            let shared_count = shared_people.len();
            results.push(AlbumComparisonMatch {
                album_key: acc.album_key,
                album_title: acc.album_title,
                album_artist: acc.album_artist,
                is_tidal: acc.is_tidal,
                tidal_album_id: acc.tidal_album_id,
                year: acc.year,
                cover_path: acc.cover_path,
                track_ids: acc.track_ids.into_iter().collect(),
                shared_count,
                score: total_score,
                shared_people,
            });
        }

        results.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| b.shared_count.cmp(&a.shared_count))
                .then_with(|| b.year.unwrap_or(0).cmp(&a.year.unwrap_or(0)))
                .then_with(|| a.album_title.cmp(&b.album_title))
        });
        results.truncate(limit.max(1));
        Ok(results)
    }

    pub fn query_person_credits(&self, person_name: &str, role_filter: Option<&str>) -> Result<PersonCreditsBundle> {
        let p_norm = normalize_person_name(person_name);
        if p_norm.is_empty() {
            return Ok(PersonCreditsBundle {
                person_name: person_name.to_string(),
                person_norm: String::new(),
                role_counts: HashMap::new(),
                albums: Vec::new(),
                tracks: Vec::new(),
                collaborators: Vec::new(),
            });
        }

        let rf = role_filter.unwrap_or("").trim().to_lowercase();
        let conn = self.conn.lock().unwrap();
        let p_key = person_match_key(&p_norm);
        // The same person under other names, e.g. in another language
        let p_keys = crate::identity::person_key_group(&conn, &p_key)?;
        let names: Vec<String> = Self::person_spellings(&conn, |key| p_keys.contains(key))?
            .into_values()
            .flatten()
            .collect();

        let mut stmt = conn.prepare(&format!(
            "SELECT tc.track_id, tc.album_key, tc.person_name, tc.role, tc.role_raw,
                    COALESCE(tr.title, ''), COALESCE(tr.album, ''), COALESCE(NULLIF(tr.album_artist, ''), tr.artist, ''),
                    COALESCE(tr.artist, ''), COALESCE(tr.is_tidal, 0), tr.tidal_id, tr.tidal_album_id, tr.year, tr.cover_path,
                    COALESCE(st.album_title, ''), COALESCE(st.album_artist, ''), COALESCE(st.is_tidal, 0),
                    st.tidal_album_id, st.year, st.cover_path
             FROM track_credits tc
             LEFT JOIN tracks tr ON tr.id = tc.track_id
             LEFT JOIN album_credit_status st ON st.album_key = tc.album_key
             WHERE tc.person_norm IN ({})",
            vec!["?"; names.len()].join(",")
        ))?;

        struct AlbAcc {
            album_key: String,
            album_title: String,
            album_artist: String,
            is_tidal: bool,
            tidal_album_id: Option<String>,
            year: Option<u32>,
            cover_path: Option<String>,
            track_ids: BTreeSet<String>,
            roles: BTreeSet<String>,
            role_details: BTreeSet<String>,
        }

        let mut best_name = person_name.trim().to_string();
        let mut role_album_sets: HashMap<String, HashSet<String>> = HashMap::new();
        let mut albums_map: HashMap<String, AlbAcc> = HashMap::new();
        let mut tracks_list: Vec<PersonCreditTrackEntry> = Vec::new();
        let mut seen_track_roles: HashSet<(String, String)> = HashSet::new();
        let mut own_songs: HashSet<String> = HashSet::new();
        #[derive(Default)]
        struct OwnPart {
            /// Named without telling the songs.
            whole: bool,
            as_artist: bool,
        }
        let mut own_albums: HashMap<String, OwnPart> = HashMap::new();

        let rows = stmt.query_map(rusqlite::params_from_iter(&names), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, Option<u32>>(12)?,
                row.get::<_, Option<String>>(13)?,
                row.get::<_, String>(14)?,
                row.get::<_, String>(15)?,
                row.get::<_, i64>(16)?,
                row.get::<_, Option<String>>(17)?,
                row.get::<_, Option<u32>>(18)?,
                row.get::<_, Option<String>>(19)?,
            ))
        })?;

        for r in rows.flatten() {
            let (
                track_id,
                row_album_key,
                disp_name,
                role,
                role_raw,
                tr_title,
                tr_album,
                tr_alb_artist,
                tr_artist,
                tr_is_tidal,
                tr_tidal_id,
                tr_tidal_album_id,
                tr_year,
                tr_cover,
                st_album,
                st_artist,
                st_is_tidal,
                st_tidal_album_id,
                st_year,
                st_cover,
            ) = r;

            if disp_name.len() > best_name.len() && person_match_key(&disp_name) == p_key {
                best_name = disp_name;
            }

            let is_tidal = tr_is_tidal != 0 || st_is_tidal != 0 || row_album_key.starts_with("tidal:");
            let tidal_album_id = tr_tidal_album_id.or(st_tidal_album_id);
            let eff_title = if !tr_album.is_empty() { tr_album } else { st_album };
            let eff_artist = if !tr_alb_artist.is_empty() { tr_alb_artist } else { st_artist };
            let eff_key = if !eff_title.is_empty() {
                canonical_album_key(is_tidal, tidal_album_id.as_deref(), &eff_title, &eff_artist)
            } else {
                row_album_key.clone()
            };

            role_album_sets.entry(role.clone()).or_default().insert(eff_key.clone());
            let part = own_albums.entry(row_album_key.clone()).or_default();
            part.whole |= track_id.is_empty();
            part.as_artist |= role == "artist";
            if !track_id.is_empty() {
                own_songs.insert(track_id.clone());
            }

            if !rf.is_empty() && rf != "all" && role != rf {
                continue;
            }

            let acc = albums_map.entry(eff_key.clone()).or_insert_with(|| AlbAcc {
                album_key: eff_key.clone(),
                album_title: eff_title.clone(),
                album_artist: eff_artist.clone(),
                is_tidal,
                tidal_album_id: tidal_album_id.clone(),
                year: tr_year.or(st_year),
                cover_path: tr_cover.clone().or_else(|| st_cover.clone()),
                track_ids: BTreeSet::new(),
                roles: BTreeSet::new(),
                role_details: BTreeSet::new(),
            });
            if acc.album_title.is_empty() && !eff_title.is_empty() {
                acc.album_title = eff_title.clone();
            }
            if acc.album_artist.is_empty() && !eff_artist.is_empty() {
                acc.album_artist = eff_artist.clone();
            }
            if acc.year.is_none() {
                acc.year = tr_year.or(st_year);
            }
            if acc.cover_path.is_none() {
                acc.cover_path = tr_cover.or(st_cover);
            }
            if !track_id.is_empty() {
                acc.track_ids.insert(track_id.clone());
            }
            acc.roles.insert(role.clone());
            if !role_raw.is_empty() {
                acc.role_details.insert(role_raw.clone());
            }

            if !track_id.is_empty() && !tr_title.is_empty() && seen_track_roles.insert((track_id.clone(), role.clone())) {
                tracks_list.push(PersonCreditTrackEntry {
                    track_id,
                    album_key: eff_key,
                    album_title: eff_title,
                    track_title: tr_title,
                    artist: if !tr_artist.is_empty() { tr_artist } else { eff_artist },
                    role,
                    role_raw,
                    is_tidal,
                    tidal_id: tr_tidal_id,
                    tidal_album_id,
                });
            }
        }

        let role_counts: HashMap<String, usize> = role_album_sets
            .into_iter()
            .map(|(k, v)| (k, v.len()))
            .collect();

        let mut albums: Vec<PersonCreditAlbumEntry> = albums_map
            .into_values()
            .filter(|a| !a.album_title.is_empty() || !a.track_ids.is_empty())
            .map(|a| {
                let track_count = a.track_ids.len();
                PersonCreditAlbumEntry {
                    album_key: a.album_key,
                    album_title: a.album_title,
                    album_artist: a.album_artist,
                    is_tidal: a.is_tidal,
                    tidal_album_id: a.tidal_album_id,
                    year: a.year,
                    cover_path: a.cover_path,
                    track_ids: a.track_ids.into_iter().collect(),
                    roles: dedup_roles_sorted(a.roles),
                    role_details: a.role_details.into_iter().collect(),
                    track_count,
                }
            })
            .collect();

        albums.sort_by(|a, b| {
            b.year
                .unwrap_or(0)
                .cmp(&a.year.unwrap_or(0))
                .then_with(|| b.track_count.cmp(&a.track_count))
                .then_with(|| a.album_title.cmp(&b.album_title))
        });

        // Frequent collaborators took part in the same songs. Being on the same album is not enough,
        // unless one of the two is its artist and the songs are not known.
        #[derive(Default)]
        struct CollabAcc {
            name: String,
            songs: HashSet<String>,
            song_albums: HashSet<String>,
            whole_albums: HashSet<String>,
            roles: BTreeSet<String>,
        }
        let mut collab_map: HashMap<String, CollabAcc> = HashMap::new();
        let mut key_cache: HashMap<String, String> = HashMap::new();
        let a_keys_vec: Vec<String> = own_albums.keys().cloned().collect();
        for chunk in a_keys_vec.chunks(400) {
            if chunk.is_empty() {
                continue;
            }
            let sql_fixed = format!(
                "SELECT person_norm, person_name, role, album_key, track_id
                 FROM track_credits
                 WHERE album_key IN ({})",
                vec!["?"; chunk.len()].join(",")
            );
            let mut stmt = conn.prepare(&sql_fixed)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })?;
            for (cn, c_disp, crole, cak, song) in rows.flatten() {
                let same_song = own_songs.contains(&song);
                let part = &own_albums[&cak];
                if !same_song && !((song.is_empty() || part.whole) && (crole == "artist" || part.as_artist)) {
                    continue;
                }
                let key = key_cache
                    .entry(cn)
                    .or_insert_with_key(|n| person_match_key(n))
                    .clone();
                if p_keys.contains(&key) {
                    continue;
                }
                let entry = collab_map
                    .entry(key)
                    .or_default();
                if c_disp.len() > entry.name.len() {
                    entry.name = c_disp;
                }
                if same_song {
                    entry.songs.insert(song);
                    entry.song_albums.insert(cak);
                } else {
                    entry.whole_albums.insert(cak);
                }
                entry.roles.insert(crole);
            }
        }

        let mut collaborators: Vec<PersonCollaborator> = collab_map
            .into_iter()
            .map(|(_, c)| PersonCollaborator {
                person_norm: normalize_person_name(&c.name),
                person_name: c.name,
                shared_songs: c.songs.len(),
                shared_albums: c.whole_albums.difference(&c.song_albums).count(),
                roles: dedup_roles_sorted(c.roles),
            })
            .collect();
        collaborators.sort_by(|a, b| {
            (b.shared_songs + b.shared_albums)
                .cmp(&(a.shared_songs + a.shared_albums))
                .then_with(|| a.person_name.cmp(&b.person_name))
        });
        collaborators.truncate(16);

        Ok(PersonCreditsBundle {
            person_name: best_name,
            person_norm: p_norm,
            role_counts,
            albums,
            tracks: tracks_list,
            collaborators,
        })
    }

    fn backfill_v5_caches_to_v6(conn: &Connection) {
        let get_cache = |key: &str| -> Option<serde_json::Value> {
            let raw: String = conn
                .query_row(
                    "SELECT payload FROM app_cache WHERE cache_key = ?1",
                    params![key],
                    |r| r.get(0),
                )
                .ok()?;
            serde_json::from_str(&raw).ok()
        };

        let now = now_unix_secs() as i64;

        if let Some(ledger) = get_cache("rooplayer_listening_ledger_v1") {
            let _ = Self::merge_listening_ledger_on_conn(conn, &ledger, now);
        }

        let backfill_kv = |ns: &str, cache_key: &str| {
            let Some(val) = get_cache(cache_key) else {
                return;
            };
            if let Some(obj) = val.as_object() {
                if let Ok(mut stmt) = conn.prepare_cached(
                    "INSERT INTO metadata_kv_cache (namespace, entry_key, value_json, updated_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(namespace, entry_key) DO NOTHING",
                ) {
                    for (k, v) in obj {
                        let k_trimmed = k.trim();
                        if k_trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(js) = serde_json::to_string(v) {
                            let ts = v
                                .get("ts")
                                .and_then(|t| t.as_i64())
                                .unwrap_or(now);
                            let _ = stmt.execute(params![ns, k_trimmed, js, ts]);
                        }
                    }
                }
            }
        };

        backfill_kv("online_genre", "rooplayer_online_album_genres_v2");
        backfill_kv("resolved_artist", "rooplayer_resolved_artists");
        backfill_kv("credit_miss", "roo_local_credit_misses_v1");

        if let Some(ratings_val) = get_cache("roo_cache_ext_album_ratings_v1") {
            let _ = Self::merge_external_ratings_on_conn(conn, &ratings_val);
        }
    }

    fn merge_listening_ledger_on_conn(
        conn: &Connection,
        ledger: &serde_json::Value,
        now_secs: i64,
    ) -> Result<usize> {
        let mut count = 0usize;
        if let Some(days) = ledger.get("days").and_then(|v| v.as_object()) {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO listening_days (date_key, total_sec, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(date_key) DO UPDATE SET
                   total_sec = MAX(listening_days.total_sec, excluded.total_sec),
                   updated_at = MAX(listening_days.updated_at, excluded.updated_at)",
            )?;
            for (k, v) in days {
                let sec = v.as_f64().or_else(|| v.as_i64().map(|n| n as f64)).unwrap_or(0.0);
                if !k.trim().is_empty() && sec > 0.0 {
                    count += stmt.execute(params![k.trim(), sec, now_secs])?;
                }
            }
        }
        let mut b_stmt = conn.prepare_cached(
            "INSERT INTO listening_breakdowns (bucket_type, item_key, label, artist, cover, total_sec)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(bucket_type, item_key) DO UPDATE SET
               label = CASE WHEN excluded.label != '' THEN excluded.label ELSE listening_breakdowns.label END,
               artist = CASE WHEN excluded.artist != '' THEN excluded.artist ELSE listening_breakdowns.artist END,
               cover = CASE WHEN excluded.cover != '' THEN excluded.cover ELSE listening_breakdowns.cover END,
               total_sec = MAX(listening_breakdowns.total_sec, excluded.total_sec)",
        )?;
        for (bucket_name, json_key) in [("genre", "genres"), ("artist", "artists"), ("album", "albums")] {
            if let Some(obj) = ledger.get(json_key).and_then(|v| v.as_object()) {
                for (k, v) in obj {
                    let sec = v
                        .as_f64()
                        .or_else(|| v.as_i64().map(|n| n as f64))
                        .or_else(|| {
                            v.get("secs")
                                .or_else(|| v.get("sec"))
                                .and_then(|n| n.as_f64().or_else(|| n.as_i64().map(|i| i as f64)))
                        })
                        .unwrap_or(0.0);
                    if k.trim().is_empty() || sec <= 0.0 {
                        continue;
                    }
                    let label = v
                        .get("name")
                        .or_else(|| v.get("title"))
                        .or_else(|| v.get("label"))
                        .and_then(|s| s.as_str())
                        .unwrap_or(if bucket_name == "genre" { k.as_str() } else { "" })
                        .trim();
                    let artist = v.get("artist").and_then(|s| s.as_str()).unwrap_or("").trim();
                    let cover = v.get("cover").and_then(|s| s.as_str()).unwrap_or("").trim();
                    count += b_stmt.execute(params![bucket_name, k.trim(), label, artist, cover, sec])?;
                }
            }
        }
        Ok(count)
    }

    fn merge_external_ratings_on_conn(
        conn: &Connection,
        map_or_val: &serde_json::Value,
    ) -> Result<usize> {
        let mut count = 0usize;
        let mut stmt = conn.prepare_cached(
            "INSERT INTO album_ratings (album_key, ext_found, ext_rating, ext_votes, ext_source, ext_updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(album_key) DO UPDATE SET
               ext_found = CASE WHEN excluded.ext_updated_at >= album_ratings.ext_updated_at THEN excluded.ext_found ELSE album_ratings.ext_found END,
               ext_rating = CASE WHEN excluded.ext_updated_at >= album_ratings.ext_updated_at THEN excluded.ext_rating ELSE album_ratings.ext_rating END,
               ext_votes = CASE WHEN excluded.ext_updated_at >= album_ratings.ext_updated_at THEN excluded.ext_votes ELSE album_ratings.ext_votes END,
               ext_source = CASE WHEN excluded.ext_updated_at >= album_ratings.ext_updated_at THEN excluded.ext_source ELSE album_ratings.ext_source END,
               ext_updated_at = MAX(album_ratings.ext_updated_at, excluded.ext_updated_at)",
        )?;
        let mut insert_pair = |k: &str, v: &serde_json::Value| -> Option<usize> {
            let key = k.trim();
            if key.is_empty() {
                return None;
            }
            let found = v.get("found").and_then(|b| b.as_bool()).unwrap_or_else(|| {
                v.get("rating").and_then(|r| r.as_f64()).unwrap_or(0.0) > 0.0
            });
            let rating = v.get("rating").and_then(|r| r.as_f64()).unwrap_or(0.0);
            let votes = v.get("votes").and_then(|n| n.as_u64()).unwrap_or(0) as i64;
            let source = v.get("source").and_then(|s| s.as_str()).unwrap_or("");
            let ts = v.get("ts").and_then(|n| n.as_i64()).unwrap_or(0);
            stmt.execute(params![
                key,
                if found { 1i64 } else { 0i64 },
                rating,
                votes,
                source,
                ts,
            ])
            .ok()
        };
        if let Some(obj) = map_or_val.as_object() {
            for (k, v) in obj {
                if let Some(c) = insert_pair(k, v) {
                    count += c;
                }
            }
        } else if let Some(arr) = map_or_val.as_array() {
            for item in arr {
                if let Some(pair) = item.as_array() {
                    if pair.len() == 2 {
                        if let Some(k) = pair[0].as_str() {
                            if let Some(c) = insert_pair(k, &pair[1]) {
                                count += c;
                            }
                        }
                    }
                }
            }
        }
        Ok(count)
    }

    pub fn record_listening_delta(&self, delta: &ListeningDeltaInput) -> Result<()> {
        let dk = delta.date_key.trim();
        if dk.is_empty() || delta.delta_sec <= 0.0 || !delta.delta_sec.is_finite() {
            return Ok(());
        }
        let sec = delta.delta_sec;
        let now = now_unix_secs() as i64;
        let canon_genre = crate::genre::canonicalize_genre(
            &delta.genre,
            "",
            "",
            &delta.title,
            &delta.album,
            &delta.artist,
            &delta.album_artist,
        );
        let art_clean = delta.artist.trim();
        let alb_clean = delta.album.trim();
        let aa_clean = if delta.album_artist.trim().is_empty() {
            art_clean
        } else {
            delta.album_artist.trim()
        };
        let cover_clean = delta.cover.trim();

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO listening_days (date_key, total_sec, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(date_key) DO UPDATE SET
               total_sec = listening_days.total_sec + excluded.total_sec,
               updated_at = excluded.updated_at",
            params![dk, sec, now],
        )?;
        if !canon_genre.is_empty() {
            tx.execute(
                "INSERT INTO listening_breakdowns (bucket_type, item_key, label, artist, cover, total_sec)
                 VALUES ('genre', ?1, ?1, '', '', ?2)
                 ON CONFLICT(bucket_type, item_key) DO UPDATE SET
                   label = excluded.label,
                   total_sec = listening_breakdowns.total_sec + excluded.total_sec",
                params![canon_genre, sec],
            )?;
        }
        if !art_clean.is_empty() && !crate::catalog::is_unknown_artist_label(art_clean) {
            let art_key = art_clean.to_lowercase();
            tx.execute(
                "INSERT INTO listening_breakdowns (bucket_type, item_key, label, artist, cover, total_sec)
                 VALUES ('artist', ?1, ?2, '', '', ?3)
                 ON CONFLICT(bucket_type, item_key) DO UPDATE SET
                   label = excluded.label,
                   total_sec = listening_breakdowns.total_sec + excluded.total_sec",
                params![art_key, art_clean, sec],
            )?;
        }
        if !alb_clean.is_empty() && !alb_clean.eq_ignore_ascii_case("unknown album") {
            let alb_key = format!("{}___{}", alb_clean.to_lowercase(), aa_clean.to_lowercase());
            tx.execute(
                "INSERT INTO listening_breakdowns (bucket_type, item_key, label, artist, cover, total_sec)
                 VALUES ('album', ?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(bucket_type, item_key) DO UPDATE SET
                   label = excluded.label,
                   artist = CASE WHEN excluded.artist != '' THEN excluded.artist ELSE listening_breakdowns.artist END,
                   cover = CASE WHEN excluded.cover != '' THEN excluded.cover ELSE listening_breakdowns.cover END,
                   total_sec = listening_breakdowns.total_sec + excluded.total_sec",
                params![alb_key, alb_clean, aa_clean, cover_clean, sec],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn get_listening_ledger(&self) -> Result<serde_json::Value> {
        let conn = self.conn.lock().unwrap();
        let mut days = serde_json::Map::new();
        {
            let mut stmt = conn.prepare("SELECT date_key, total_sec FROM listening_days")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?;
            for (k, sec) in rows.flatten() {
                days.insert(k, serde_json::json!((sec * 10.0).round() / 10.0));
            }
        }
        let mut genres = serde_json::Map::new();
        let mut artists = serde_json::Map::new();
        let mut albums = serde_json::Map::new();
        {
            let mut stmt = conn.prepare(
                "SELECT bucket_type, item_key, label, artist, cover, total_sec FROM listening_breakdowns",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, f64>(5)?,
                ))
            })?;
            for (btype, key, label, artist, cover, sec) in rows.flatten() {
                let rounded = (sec * 10.0).round() / 10.0;
                match btype.as_str() {
                    "genre" => {
                        let g_key = if label.is_empty() { key } else { label };
                        genres.insert(g_key, serde_json::json!(rounded));
                    }
                    "artist" => {
                        let disp = if label.is_empty() { key.clone() } else { label };
                        artists.insert(key, serde_json::json!({ "name": disp, "secs": rounded }));
                    }
                    "album" => {
                        albums.insert(
                            key,
                            serde_json::json!({ "title": label, "artist": artist, "cover": cover, "secs": rounded }),
                        );
                    }
                    _ => {}
                }
            }
        }
        Ok(serde_json::json!({
            "days": days,
            "genres": genres,
            "artists": artists,
            "albums": albums,
        }))
    }

    pub fn merge_legacy_listening_ledger(&self, ledger: &serde_json::Value) -> Result<usize> {
        let now = now_unix_secs() as i64;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let n = Self::merge_listening_ledger_on_conn(&tx, ledger, now)?;
        tx.commit()?;
        Ok(n)
    }

    pub fn record_play_count(
        &self,
        track_key: &str,
        album_key: &str,
        ts_secs: i64,
    ) -> Result<(u64, u64)> {
        let tk = track_key.trim();
        let ak = album_key.trim();
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut track_cnt = 0u64;
        let mut album_cnt = 0u64;
        if !tk.is_empty() {
            tx.execute(
                "INSERT INTO play_stats (stat_type, item_key, count, last_played_at)
                 VALUES ('track', ?1, 1, ?2)
                 ON CONFLICT(stat_type, item_key) DO UPDATE SET
                   count = play_stats.count + 1,
                   last_played_at = MAX(play_stats.last_played_at, excluded.last_played_at)",
                params![tk, ts_secs],
            )?;
            track_cnt = tx
                .query_row(
                    "SELECT count FROM play_stats WHERE stat_type = 'track' AND item_key = ?1",
                    params![tk],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(1)
                .max(0) as u64;
        }
        if !ak.is_empty() {
            tx.execute(
                "INSERT INTO play_stats (stat_type, item_key, count, last_played_at)
                 VALUES ('album', ?1, 1, ?2)
                 ON CONFLICT(stat_type, item_key) DO UPDATE SET
                   count = play_stats.count + 1,
                   last_played_at = MAX(play_stats.last_played_at, excluded.last_played_at)",
                params![ak, ts_secs],
            )?;
            album_cnt = tx
                .query_row(
                    "SELECT count FROM play_stats WHERE stat_type = 'album' AND item_key = ?1",
                    params![ak],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap_or(1)
                .max(0) as u64;
        }
        tx.commit()?;
        Ok((track_cnt, album_cnt))
    }

    pub fn get_play_stats_maps(&self) -> Result<PlayStatsPayload> {
        let conn = self.conn.lock().unwrap();
        let mut payload = PlayStatsPayload::default();
        let mut stmt = conn.prepare("SELECT stat_type, item_key, count FROM play_stats")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for (stype, key, cnt) in rows.flatten() {
            if cnt <= 0 {
                continue;
            }
            if stype == "track" {
                payload.tracks.insert(key, cnt as u64);
            } else if stype == "album" {
                payload.albums.insert(key, cnt as u64);
            }
        }
        Ok(payload)
    }

    pub fn merge_legacy_play_stats(
        &self,
        tracks: &HashMap<String, u64>,
        albums: &HashMap<String, u64>,
    ) -> Result<usize> {
        let now = now_unix_secs() as i64;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut count = 0usize;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO play_stats (stat_type, item_key, count, last_played_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(stat_type, item_key) DO UPDATE SET
                   count = MAX(play_stats.count, excluded.count)",
            )?;
            for (k, &v) in tracks {
                let kt = k.trim();
                if !kt.is_empty() && v > 0 {
                    count += stmt.execute(params!["track", kt, v as i64, now])?;
                }
            }
            for (k, &v) in albums {
                let ka = k.trim();
                if !ka.is_empty() && v > 0 {
                    count += stmt.execute(params!["album", ka, v as i64, now])?;
                }
            }
        }
        tx.commit()?;
        Ok(count)
    }

    pub fn set_personal_album_rating(&self, album_key: &str, rating: f64, ts_ms: i64) -> Result<()> {
        let key = album_key.trim();
        if key.is_empty() {
            return Ok(());
        }
        let clean_rating = if rating > 0.0 {
            rating.clamp(0.5, 5.0)
        } else {
            0.0
        };
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO album_ratings (album_key, personal_rating, personal_updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(album_key) DO UPDATE SET
               personal_rating = excluded.personal_rating,
               personal_updated_at = excluded.personal_updated_at",
            params![key, clean_rating, ts_ms],
        )?;
        Ok(())
    }

    pub fn set_external_album_rating(
        &self,
        album_key: &str,
        found: bool,
        rating: f64,
        votes: u64,
        source: &str,
        ts_ms: i64,
    ) -> Result<()> {
        let key = album_key.trim();
        if key.is_empty() {
            return Ok(());
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO album_ratings (album_key, ext_found, ext_rating, ext_votes, ext_source, ext_updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(album_key) DO UPDATE SET
               ext_found = excluded.ext_found,
               ext_rating = excluded.ext_rating,
               ext_votes = excluded.ext_votes,
               ext_source = excluded.ext_source,
               ext_updated_at = excluded.ext_updated_at",
            params![
                key,
                if found { 1i64 } else { 0i64 },
                rating,
                votes as i64,
                source,
                ts_ms,
            ],
        )?;
        Ok(())
    }

    pub fn get_all_album_ratings(&self) -> Result<AlbumRatingsSnapshot> {
        let conn = self.conn.lock().unwrap();
        let mut snap = AlbumRatingsSnapshot::default();
        let mut stmt = conn.prepare(
            "SELECT album_key, personal_rating, ext_found, ext_rating, ext_votes, ext_source, ext_updated_at
             FROM album_ratings",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, f64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
            ))
        })?;
        for (key, personal, ext_found, ext_rating, ext_votes, ext_source, ext_ts) in rows.flatten() {
            if personal > 0.0 {
                snap.personal.insert(key.clone(), personal);
            }
            if ext_ts > 0 || ext_found != 0 || ext_rating > 0.0 {
                snap.external.insert(
                    key,
                    ExternalAlbumRatingEntry {
                        found: ext_found != 0,
                        rating: ext_rating,
                        votes: ext_votes.max(0) as u64,
                        source: ext_source,
                        ts: ext_ts,
                    },
                );
            }
        }
        Ok(snap)
    }

    pub fn purge_external_rating_misses(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "UPDATE album_ratings
             SET ext_found = 0, ext_rating = 0, ext_votes = 0, ext_source = '', ext_updated_at = 0
             WHERE ext_found = 0 AND ext_updated_at > 0",
            [],
        )?;
        Ok(changed)
    }

    pub fn merge_legacy_personal_ratings(&self, ratings: &HashMap<String, f64>) -> Result<usize> {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut count = 0usize;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO album_ratings (album_key, personal_rating, personal_updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(album_key) DO UPDATE SET
                   personal_rating = CASE
                     WHEN album_ratings.personal_rating > 0 THEN album_ratings.personal_rating
                     ELSE excluded.personal_rating
                   END,
                   personal_updated_at = MAX(album_ratings.personal_updated_at, excluded.personal_updated_at)",
            )?;
            for (k, &r) in ratings {
                let kt = k.trim();
                if !kt.is_empty() && r > 0.0 {
                    count += stmt.execute(params![kt, r.clamp(0.5, 5.0), now_ms])?;
                }
            }
        }
        tx.commit()?;
        Ok(count)
    }

    pub fn merge_legacy_external_ratings(&self, val: &serde_json::Value) -> Result<usize> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let n = Self::merge_external_ratings_on_conn(&tx, val)?;
        tx.commit()?;
        Ok(n)
    }

    pub fn kv_cache_get(&self, namespace: &str, entry_key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let res = conn.query_row(
            "SELECT value_json FROM metadata_kv_cache WHERE namespace = ?1 AND entry_key = ?2",
            params![namespace.trim(), entry_key.trim()],
            |r| r.get::<_, String>(0),
        );
        match res {
            Ok(v) => Ok(Some(v)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Like `kv_cache_get`, with the time the entry was saved (ms), for entries that expire.
    pub fn kv_cache_get_with_time(&self, namespace: &str, entry_key: &str) -> Result<Option<(String, i64)>> {
        let conn = self.conn.lock().unwrap();
        let res = conn.query_row(
            "SELECT value_json, updated_at FROM metadata_kv_cache WHERE namespace = ?1 AND entry_key = ?2",
            params![namespace.trim(), entry_key.trim()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        );
        match res {
            Ok(v) => Ok(Some(v)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn kv_cache_get_all(&self, namespace: &str) -> Result<HashMap<String, String>> {
        let conn = self.conn.lock().unwrap();
        let mut out = HashMap::new();
        let mut stmt = conn.prepare(
            "SELECT entry_key, value_json FROM metadata_kv_cache WHERE namespace = ?1",
        )?;
        let rows = stmt.query_map(params![namespace.trim()], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for (k, v) in rows.flatten() {
            out.insert(k, v);
        }
        Ok(out)
    }

    pub fn kv_cache_set(
        &self,
        namespace: &str,
        entry_key: &str,
        value_json: &str,
        updated_at: i64,
    ) -> Result<()> {
        let ns = namespace.trim();
        let k = entry_key.trim();
        if ns.is_empty() || k.is_empty() {
            return Ok(());
        }
        let conn = self.conn.lock().unwrap();
        conn.execute(
            &format!(
                "INSERT INTO metadata_kv_cache (namespace, entry_key, value_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(namespace, entry_key) DO UPDATE SET
                   value_json = excluded.value_json,
                   updated_at = excluded.updated_at
                 {}",
                crate::album_edit::KEEP_MANUAL_ROWS
            ),
            params![ns, k, value_json, updated_at],
        )?;
        Ok(())
    }

    pub fn kv_cache_set_batch(
        &self,
        namespace: &str,
        entries: &[(String, String, i64)],
    ) -> Result<usize> {
        let ns = namespace.trim();
        if ns.is_empty() || entries.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut count = 0usize;
        {
            let mut stmt = tx.prepare_cached(&format!(
                "INSERT INTO metadata_kv_cache (namespace, entry_key, value_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(namespace, entry_key) DO UPDATE SET
                   value_json = excluded.value_json,
                   updated_at = excluded.updated_at
                 {}",
                crate::album_edit::KEEP_MANUAL_ROWS
            ))?;
            for (k, val, ts) in entries {
                let kt = k.trim();
                if !kt.is_empty() {
                    count += stmt.execute(params![ns, kt, val, ts])?;
                }
            }
        }
        tx.commit()?;
        Ok(count)
    }

    pub fn kv_cache_delete(&self, namespace: &str, entry_key: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM metadata_kv_cache WHERE namespace = ?1 AND entry_key = ?2",
            params![namespace.trim(), entry_key.trim()],
        )?;
        Ok(())
    }

    pub fn compute_listening_analytics_from_db(
        &self,
        today_ymd: Option<&str>,
    ) -> Result<crate::analytics::ListeningAnalyticsOutput> {
        let ledger_val = self.get_listening_ledger()?;
        let stats = self.get_play_stats_maps()?;

        let mut days = HashMap::new();
        if let Some(obj) = ledger_val.get("days").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                days.insert(k.clone(), v.as_f64().unwrap_or(0.0));
            }
        }
        let mut genres = HashMap::new();
        if let Some(obj) = ledger_val.get("genres").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                let sec = v
                    .as_f64()
                    .or_else(|| v.get("sec").and_then(|n| n.as_f64()))
                    .unwrap_or(0.0);
                let label = v
                    .get("label")
                    .and_then(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(k.as_str())
                    .to_string();
                if sec > 0.0 {
                    *genres.entry(label).or_insert(0.0) += sec;
                }
            }
        }
        let mut artists = HashMap::new();
        if let Some(obj) = ledger_val.get("artists").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                artists.insert(
                    k.clone(),
                    crate::analytics::AnalyticsArtistEntryInput {
                        name: v
                            .get("name")
                            .or_else(|| v.get("label"))
                            .and_then(|s| s.as_str())
                            .unwrap_or(k.as_str())
                            .to_string(),
                        secs: v
                            .get("secs")
                            .or_else(|| v.get("sec"))
                            .and_then(|n| n.as_f64())
                            .unwrap_or(0.0),
                    },
                );
            }
        }
        let mut albums = HashMap::new();
        if let Some(obj) = ledger_val.get("albums").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                albums.insert(
                    k.clone(),
                    crate::analytics::AnalyticsAlbumEntryInput {
                        title: v
                            .get("title")
                            .or_else(|| v.get("label"))
                            .and_then(|s| s.as_str())
                            .unwrap_or("")
                            .to_string(),
                        artist: v.get("artist").and_then(|s| s.as_str()).unwrap_or("").to_string(),
                        cover: v.get("cover").and_then(|s| s.as_str()).unwrap_or("").to_string(),
                        secs: v
                            .get("secs")
                            .or_else(|| v.get("sec"))
                            .and_then(|n| n.as_f64())
                            .unwrap_or(0.0),
                    },
                );
            }
        }

        let stats_tracks: HashMap<String, f64> =
            stats.tracks.into_iter().map(|(k, v)| (k, v as f64)).collect();
        let needs_tracks =
            genres.is_empty() && artists.is_empty() && albums.is_empty() && !stats_tracks.is_empty();
        let tracks = if needs_tracks {
            self.get_all_tracks()?
        } else {
            Vec::new()
        };

        let input = crate::analytics::AnalyticsLedgerInput {
            days,
            genres,
            artists,
            albums,
            stats_tracks,
            today_ymd: today_ymd.unwrap_or_default().to_string(),
        };
        Ok(crate::analytics::compute_listening_analytics(&input, &tracks))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tidal_tracks_persist_and_remove() {
        let db = LibraryDatabase::in_memory().unwrap();

        // Simulate JS payloads from frontend (string year, numeric tidalId, empty filePath)
        let js_tracks: Vec<TrackRecord> = serde_json::from_value(serde_json::json!([
            {
                "id": "local_1",
                "filePath": "D:\\Music\\test.flac",
                "title": "Local Song",
                "artist": "Local Artist",
                "album": "Local Album",
                "year": 2020,
                "duration": 210.5
            },
            {
                "id": "tidal_1001",
                "filePath": "",
                "title": "Tidal Song 1",
                "artist": "Rebecca Pidgeon",
                "album": "The Raven",
                "year": "1994",
                "trackNumber": 1,
                "duration": 180,
                "isTidal": true,
                "tidalId": 1001,
                "tidalAlbumId": 5555,
                "audioQuality": "LOSSLESS",
                "cover": "https://resources.tidal.com/images/test.jpg"
            },
            {
                "id": "tidal_1002",
                "filePath": "",
                "title": "Tidal Song 2",
                "artist": "Rebecca Pidgeon",
                "album": "The Raven",
                "year": "1994-05-01",
                "trackNumber": 2,
                "duration": 240,
                "isTidal": true,
                "tidalId": "1002",
                "tidalAlbumId": "5555",
                "audioQuality": "HI_RES_LOSSLESS"
            }
        ])).unwrap();

        db.sync_library_tracks(&js_tracks).unwrap();

        let loaded = db.get_all_tracks().unwrap();
        assert_eq!(loaded.len(), 3, "All 3 tracks (1 local + 2 TIDAL) must persist without path collision");

        let tidal_loaded: Vec<&TrackRecord> = loaded.iter().filter(|t| t.is_tidal).collect();
        assert_eq!(tidal_loaded.len(), 2);
        assert_eq!(tidal_loaded[0].tidal_album_id.as_deref(), Some("5555"));
        assert_eq!(tidal_loaded[0].year, Some(1994));
        assert_eq!(tidal_loaded[0].audio_quality.as_deref(), Some("LOSSLESS"));
        assert_eq!(tidal_loaded[1].audio_quality.as_deref(), Some("HI_RES_LOSSLESS"));

        // Now remove the TIDAL album (sync with only local track)
        db.sync_library_tracks(&js_tracks[0..1]).unwrap();
        let after_remove = db.get_all_tracks().unwrap();
        assert_eq!(after_remove.len(), 1);
        assert!(!after_remove[0].is_tidal);
    }

    #[test]
    fn test_from_json_value_with_duplicate_shim_aliases() {
        let db = LibraryDatabase::in_memory().unwrap();
        // Exact shape produced by frontend/tauri-shim.js normalizeShimTrack()
        let raw = serde_json::json!([
            {
                "id": "tidal_777",
                "filePath": "",
                "path": "",
                "title": "Spanish Harlem",
                "artist": "Rebecca Pidgeon",
                "album": "The Raven",
                "year": "1994",
                "trackNumber": 2,
                "discNumber": 1,
                "duration": 225,
                "cover": "https://resources.tidal.com/images/abc.jpg",
                "coverPath": "https://resources.tidal.com/images/abc.jpg",
                "formatName": "FLAC",
                "format": "FLAC",
                "isTidal": true,
                "tidalId": 777,
                "tidalAlbumId": 9999,
                "albumId": 9999,
                "audioQuality": "HI_RES_LOSSLESS"
            }
        ]);
        let recs: Vec<TrackRecord> = raw.as_array().unwrap().iter().map(TrackRecord::from_json_value).collect();
        db.sync_library_tracks(&recs).unwrap();

        let loaded = db.get_all_tracks().unwrap();
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].is_tidal);
        assert_eq!(loaded[0].path, "tidal://track/777");
        assert_eq!(loaded[0].tidal_id.as_deref(), Some("777"));
        assert_eq!(loaded[0].tidal_album_id.as_deref(), Some("9999"));
        assert_eq!(loaded[0].disk_number, Some(1));
        assert_eq!(loaded[0].cover_path.as_deref(), Some("https://resources.tidal.com/images/abc.jpg"));
    }

    #[test]
    fn test_bulk_upsert_tracks_transaction_speed_and_accuracy() {
        let db = LibraryDatabase::in_memory().unwrap();
        let mut batch = Vec::with_capacity(1000);
        for i in 0..1000 {
            let raw = serde_json::json!({
                "id": format!("trk_{}", i),
                "filePath": format!("D:\\Music\\Album\\{:04}.flac", i),
                "path": format!("D:\\Music\\Album\\{:04}.flac", i),
                "title": format!("Track {}", i),
                "artist": "Test Artist",
                "album": "Test Album",
                "sampleRate": 192000,
                "bitsPerSample": 24,
                "dateAdded": 1700000000000u64 + i as u64,
                "addedAt": 1700000000000u64 + i as u64
            });
            batch.push(TrackRecord::from_json_value(&raw));
        }
        let t0 = std::time::Instant::now();
        let inserted = db.bulk_upsert_tracks(&batch).unwrap();
        let elapsed = t0.elapsed();
        assert_eq!(inserted, 1000);
        assert_eq!(db.get_all_tracks().unwrap().len(), 1000);
        assert!(elapsed.as_millis() < 2000, "Bulk import took too long: {:?}", elapsed);
    }

    #[test]
    fn test_legacy_v0_database_upgrades_without_data_loss_and_creates_backup() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "roo_legacy_mig_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let db_path = tmp_dir.join("library.db");
        let bak_path = db_path.with_extension("db.bak-v1");

        // Simulate an older user's v0 SQLite library (no track_credits, no TIDAL columns, user_version=0)
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE tracks (
                    id TEXT PRIMARY KEY,
                    path TEXT UNIQUE,
                    title TEXT,
                    artist TEXT,
                    album_artist TEXT,
                    album TEXT,
                    year INTEGER,
                    genre TEXT,
                    track_number INTEGER,
                    disk_number INTEGER,
                    duration REAL,
                    sample_rate INTEGER,
                    bits_per_sample INTEGER,
                    format TEXT,
                    cover_path TEXT,
                    date_added INTEGER
                );
                CREATE TABLE folders (path TEXT PRIMARY KEY, added_at INTEGER);
                INSERT INTO folders VALUES ('D:\\OldMusic', 1700000000);
                INSERT INTO tracks VALUES (
                    'old_1', 'D:\\OldMusic\\track1.flac', 'Old Song', 'Old Artist', 'Old Artist',
                    'Old Album', 2018, 'Jazz', 1, 1, 210.0, 96000, 24, 'FLAC', NULL, 1700000000
                );",
            )
            .unwrap();
        }

        let db = LibraryDatabase::open(&db_path).unwrap();
        assert!(bak_path.exists(), "Pre-migration backup file should be created for old users");

        let tracks = db.get_all_tracks().unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "Old Song");
        assert_eq!(db.get_folders().unwrap(), vec!["D:\\OldMusic".to_string()]);

        // Verify legacy artist credits were seeded automatically
        let person = db.query_person_credits("Old Artist", None).unwrap();
        assert_eq!(person.albums.len(), 1);
        assert_eq!(person.albums[0].album_title, "Old Album");

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_cross_album_credits_comparison_across_local_and_tidal() {
        let db = LibraryDatabase::in_memory().unwrap();
        let local_track = TrackRecord::from_json_value(&serde_json::json!({
            "id": "loc_1",
            "filePath": "D:\\Music\\AlbA\\01.flac",
            "title": "Song A",
            "artist": "Singer A",
            "albumArtist": "Singer A",
            "album": "Local Masterpiece",
            "year": 2020
        }));
        let tidal_track = TrackRecord::from_json_value(&serde_json::json!({
            "id": "tidal_200",
            "filePath": "",
            "title": "Song B",
            "artist": "Eric Clapton",
            "albumArtist": "Eric Clapton",
            "album": "TIDAL Session",
            "year": 2023,
            "isTidal": true,
            "tidalId": 200,
            "tidalAlbumId": 888
        }));
        db.sync_library_tracks(&[local_track.clone(), tidal_track.clone()]).unwrap();

        let key_local = canonical_album_key_for_track(&local_track);
        let key_tidal = canonical_album_key_for_track(&tidal_track);

        let credits = vec![
            CreditRecord {
                track_id: "loc_1".into(),
                album_key: key_local.clone(),
                person_name: "Jonathan Lee".into(),
                person_norm: "jonathan lee".into(),
                role: "producer".into(),
                role_raw: "Producer".into(),
                source: "local_tag".into(),
                updated_at: 1,
            },
            CreditRecord {
                track_id: "loc_1".into(),
                album_key: key_local.clone(),
                person_name: "Eric Clapton".into(),
                person_norm: "eric clapton".into(),
                role: "musician".into(),
                role_raw: "Electric Guitar".into(),
                source: "local_tag".into(),
                updated_at: 1,
            },
            CreditRecord {
                track_id: "tidal_200".into(),
                album_key: key_tidal.clone(),
                person_name: "Jonathan Lee".into(),
                person_norm: "jonathan lee".into(),
                role: "lyricist".into(),
                role_raw: "Lyricist".into(),
                source: "tidal".into(),
                updated_at: 1,
            },
        ];
        db.upsert_credits(
            &credits,
            &[
                AlbumStatusInput {
                    album_key: key_local.clone(),
                    source: "local_tag".into(),
                    credit_count: 2,
                    album_title: "Local Masterpiece".into(),
                    album_artist: "Singer A".into(),
                    is_tidal: false,
                    tidal_album_id: None,
                    year: Some(2020),
                    cover_path: None,
                },
                AlbumStatusInput {
                    album_key: key_tidal.clone(),
                    source: "tidal".into(),
                    credit_count: 2,
                    album_title: "TIDAL Session".into(),
                    album_artist: "Eric Clapton".into(),
                    is_tidal: true,
                    tidal_album_id: Some("888".into()),
                    year: Some(2023),
                    cover_path: None,
                },
            ],
        )
        .unwrap();

        let matches = db
            .compare_album_credits(&key_local, &["loc_1".to_string()], &[], None, 10)
            .unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].album_title, "TIDAL Session");
        assert_eq!(matches[0].shared_count, 2); // Jonathan Lee + Eric Clapton!

        let person = db.query_person_credits("Jonathan Lee", None).unwrap();
        assert_eq!(person.albums.len(), 2);
        assert_eq!(person.role_counts.get("producer").copied(), Some(1));
        assert_eq!(person.role_counts.get("lyricist").copied(), Some(1));
        assert!(person
            .collaborators
            .iter()
            .any(|c| c.person_norm == "eric clapton"));
    }

    #[test]
    fn test_schema_v2_to_v3_migration_and_replaygain_roundtrip() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "roo_v2_v3_rg_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let db_path = tmp_dir.join("library.db");
        let bak_path = db_path.with_extension("db.bak-v2");

        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "PRAGMA user_version = 2;
                CREATE TABLE tracks (
                    id TEXT PRIMARY KEY,
                    path TEXT UNIQUE,
                    title TEXT,
                    artist TEXT,
                    album_artist TEXT,
                    album TEXT,
                    year INTEGER,
                    genre TEXT,
                    track_number INTEGER,
                    disk_number INTEGER,
                    duration REAL,
                    sample_rate INTEGER,
                    bits_per_sample INTEGER,
                    format TEXT,
                    cover_path TEXT,
                    date_added INTEGER,
                    is_tidal INTEGER DEFAULT 0,
                    tidal_id TEXT,
                    tidal_album_id TEXT,
                    audio_quality TEXT
                );
                CREATE TABLE folders (path TEXT PRIMARY KEY, added_at INTEGER);
                INSERT INTO tracks VALUES (
                    'v2_1', 'D:\\Music\\v2.flac', 'V2 Track', 'Artist', 'Artist',
                    'Album', 2022, 'Pop', 1, 1, 180.0, 44100, 16, 'FLAC', NULL, 1700000000, 0, NULL, NULL, NULL
                );",
            )
            .unwrap();
        }

        let db = LibraryDatabase::open(&db_path).unwrap();
        assert!(bak_path.exists(), "Pre-v3 upgrade backup db.bak-v2 should exist");

        let mut tracks = db.get_all_tracks().unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].rg_track_gain, None);

        let rg_json = TrackRecord::from_json_value(&serde_json::json!({
            "id": "rg_1",
            "filePath": "D:\\Music\\rg.flac",
            "title": "RG Track",
            "artist": "Artist",
            "album": "Album",
            "rgTrackGain": "-6.42 dB",
            "rgTrackPeak": 0.985,
            "rgAlbumGain": -7.1,
            "rgAlbumPeak": "1.0"
        }));
        tracks.push(rg_json);
        db.sync_library_tracks(&tracks).unwrap();

        let reloaded = db.get_all_tracks().unwrap();
        let rg_loaded = reloaded.iter().find(|t| t.id == "rg_1").unwrap();
        assert_eq!(rg_loaded.rg_track_gain, Some(-6.42));
        assert_eq!(rg_loaded.rg_track_peak, Some(0.985));
        assert_eq!(rg_loaded.rg_album_gain, Some(-7.1));
        assert_eq!(rg_loaded.rg_album_peak, Some(1.0));

        // Verify re-scan upsert with None ReplayGain preserves existing analyzed ReplayGain values,
        // and update_tracks_replaygain merges partial updates cleanly.
        let mut blank_rescan = rg_loaded.clone();
        blank_rescan.rg_track_gain = None;
        blank_rescan.rg_track_peak = None;
        blank_rescan.rg_album_gain = None;
        blank_rescan.rg_album_peak = None;
        db.bulk_upsert_tracks(&[blank_rescan]).unwrap();
        let preserved = db.get_all_tracks().unwrap();
        let rg_preserved = preserved.iter().find(|t| t.id == "rg_1").unwrap();
        assert_eq!(rg_preserved.rg_track_gain, Some(-6.42));
        assert_eq!(rg_preserved.rg_album_gain, Some(-7.1));

        let missing = db.get_local_tracks_missing_replaygain(false).unwrap();
        // Both v2_1 (untagged) and rg_1 (same "Album" / "Artist") are returned as a complete album batch
        assert_eq!(missing.len(), 2);
        assert!(missing.iter().any(|t| t.id == "v2_1"));

        // Separate already-tagged album should not appear in missing scan list
        let rg_separate = TrackRecord::from_json_value(&serde_json::json!({
            "id": "rg_sep",
            "filePath": "D:\\Music\\rg_sep.flac",
            "title": "RG Sep",
            "artist": "Other Artist",
            "album": "Other Album",
            "rgTrackGain": -4.5,
            "rgTrackPeak": 0.91
        }));
        db.insert_or_update_track(&rg_separate).unwrap();
        let missing2 = db.get_local_tracks_missing_replaygain(false).unwrap();
        assert!(!missing2.iter().any(|t| t.id == "rg_sep"));

        db.update_tracks_replaygain(&[("v2_1".to_string(), Some(-5.2), Some(0.95), Some(-5.2), Some(0.95), Some("scan".to_string()))]).unwrap();
        assert!(db.get_local_tracks_missing_replaygain(false).unwrap().is_empty());
        let after_scan = db.get_all_tracks().unwrap();
        let v2_after = after_scan.iter().find(|t| t.id == "v2_1").unwrap();
        assert_eq!(v2_after.rg_source.as_deref(), Some("scan"));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_get_tidal_tracks_missing_replaygain() {
        let db = LibraryDatabase::in_memory().unwrap();
        let local_trk = TrackRecord::from_json_value(&serde_json::json!({
            "id": "local_1",
            "filePath": "D:\\Music\\local.flac",
            "title": "Local Track",
            "artist": "Local Artist",
            "album": "Local Album"
        }));
        let tidal_a1 = TrackRecord::from_json_value(&serde_json::json!({
            "id": "tidal_101",
            "isTidal": true,
            "tidalId": "101",
            "tidalAlbumId": "9001",
            "title": "Tidal A1",
            "artist": "Artist A",
            "album": "Album A"
        }));
        let tidal_a2 = TrackRecord::from_json_value(&serde_json::json!({
            "id": "tidal_102",
            "isTidal": true,
            "tidalId": "102",
            "tidalAlbumId": "9001",
            "title": "Tidal A2",
            "artist": "Artist A",
            "album": "Album A",
            "rgTrackGain": -6.0
        }));
        let tidal_b_done = TrackRecord::from_json_value(&serde_json::json!({
            "id": "tidal_201",
            "isTidal": true,
            "tidalId": "201",
            "tidalAlbumId": "9002",
            "title": "Tidal B",
            "artist": "Artist B",
            "album": "Album B",
            "rgTrackGain": -4.2,
            "rgTrackPeak": 0.92,
            "rgAlbumGain": -4.5,
            "rgAlbumPeak": 0.96
        }));
        let tidal_c_no_album_rg = TrackRecord::from_json_value(&serde_json::json!({
            "id": "tidal_301",
            "isTidal": true,
            "tidalId": "301",
            "tidalAlbumId": "9003",
            "title": "Tidal C",
            "artist": "Artist C",
            "album": "Album C",
            "rgTrackGain": -7.1
        }));
        db.bulk_upsert_tracks(&[local_trk, tidal_a1, tidal_a2, tidal_b_done, tidal_c_no_album_rg]).unwrap();

        let missing = db.get_tidal_tracks_missing_replaygain().unwrap();
        let ids: HashSet<String> = missing.into_iter().map(|t| t.id).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.contains("tidal_101"));
        assert!(ids.contains("tidal_102"));
        assert!(ids.contains("tidal_301"));
        assert!(!ids.contains("local_1"));
        assert!(!ids.contains("tidal_201"));
    }

    #[test]
    fn test_rg_source_migration_and_backfill() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "roo_rg_src_test_{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let db_path = tmp_dir.join("library.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "PRAGMA user_version = 3;
                CREATE TABLE tracks (
                    id TEXT PRIMARY KEY,
                    path TEXT UNIQUE,
                    title TEXT,
                    artist TEXT,
                    album_artist TEXT,
                    album TEXT,
                    year INTEGER,
                    genre TEXT,
                    track_number INTEGER,
                    disk_number INTEGER,
                    duration REAL,
                    sample_rate INTEGER,
                    bits_per_sample INTEGER,
                    format TEXT,
                    cover_path TEXT,
                    date_added INTEGER,
                    is_tidal INTEGER DEFAULT 0,
                    tidal_id TEXT,
                    tidal_album_id TEXT,
                    audio_quality TEXT,
                    rg_track_gain REAL,
                    rg_track_peak REAL,
                    rg_album_gain REAL,
                    rg_album_peak REAL
                );
                INSERT INTO tracks VALUES (
                    'loc_legacy', 'D:\\Music\\legacy.flac', 'Legacy', 'Art', 'Art',
                    'Alb', 2021, 'Pop', 1, 1, 180.0, 44100, 16, 'FLAC', NULL, 1700000000,
                    0, NULL, NULL, NULL, -5.5, 0.9, -5.5, 0.9
                );
                INSERT INTO tracks VALUES (
                    'tid_legacy', 'tidal://track/999', 'Tidal Legacy', 'Art', 'Art',
                    'Alb', 2021, 'Pop', 2, 1, 180.0, 44100, 16, 'FLAC', NULL, 1700000000,
                    1, '999', '888', 'LOSSLESS', -6.1, 0.95, -6.1, 0.95
                );",
            )
            .unwrap();
        }

        let db = LibraryDatabase::open(&db_path).unwrap();
        assert!(db_path.with_extension("db.bak-v3").exists());
        let all = db.get_all_tracks().unwrap();
        let tid = all.iter().find(|t| t.id == "tid_legacy").unwrap();
        assert_eq!(tid.rg_source.as_deref(), Some("tag"));

        let pending = db.get_local_tracks_missing_rg_source().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].0, "loc_legacy");

        db.update_tracks_rg_source(&[("loc_legacy".to_string(), "scan".to_string())]).unwrap();
        assert!(db.get_local_tracks_missing_rg_source().unwrap().is_empty());
        let after = db.get_all_tracks().unwrap();
        assert_eq!(after.iter().find(|t| t.id == "loc_legacy").unwrap().rg_source.as_deref(), Some("scan"));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_remove_tidal_album_incremental() {
        let db = LibraryDatabase::in_memory().unwrap();
        let local_trk = TrackRecord::from_json_value(&serde_json::json!({
            "id": "loc_1",
            "filePath": "D:\\Music\\a.flac",
            "title": "Local Track",
            "artist": "Local Artist",
            "album": "Local Album"
        }));
        let tidal_a1 = TrackRecord::from_json_value(&serde_json::json!({
            "id": "tidal_101",
            "isTidal": true,
            "tidalId": "101",
            "tidalAlbumId": "556677",
            "title": "Tidal A1",
            "artist": "Tidal Artist",
            "album": "Tidal Album A"
        }));
        let tidal_b1 = TrackRecord::from_json_value(&serde_json::json!({
            "id": "tidal_201",
            "isTidal": true,
            "tidalId": "201",
            "tidalAlbumId": "889900",
            "title": "Tidal B1",
            "artist": "Other Artist",
            "album": "Tidal Album B"
        }));
        db.bulk_upsert_tracks(&[local_trk, tidal_a1, tidal_b1]).unwrap();
        assert_eq!(db.get_all_tracks().unwrap().len(), 3);

        let removed = db.remove_tidal_album("556677").unwrap();
        assert_eq!(removed, 1);

        let remaining = db.get_all_tracks().unwrap();
        assert_eq!(remaining.len(), 2);
        assert!(remaining.iter().any(|t| t.id == "loc_1"));
        assert!(remaining.iter().any(|t| t.id == "tidal_201"));
    }

    #[test]
    fn test_skip_dff_and_preserve_rg_on_partial_upsert() {
        let db = LibraryDatabase::in_memory().unwrap();
        let analyzed = TrackRecord::from_json_value(&serde_json::json!({
            "id": "loc_done",
            "filePath": "D:\\Music\\Alb\\01.flac",
            "title": "Done",
            "artist": "Art",
            "album": "Mixed DFF Album",
            "rgTrackGain": -6.2,
            "rgTrackPeak": 0.91,
            "rgAlbumGain": -6.5,
            "rgAlbumPeak": 0.95,
            "rgSource": "scan"
        }));
        let dff_trk = TrackRecord::from_json_value(&serde_json::json!({
            "id": "loc_dff",
            "filePath": "D:\\Music\\Alb\\02.dff",
            "title": "DSD Raw",
            "artist": "Art",
            "album": "Mixed DFF Album"
        }));
        let skip_trk = TrackRecord::from_json_value(&serde_json::json!({
            "id": "loc_skip",
            "filePath": "D:\\Music\\Alb\\03.flac",
            "title": "Corrupt",
            "artist": "Art",
            "album": "Mixed DFF Album",
            "rgSource": "skip"
        }));
        let tidal_auto_src = TrackRecord::from_json_value(&serde_json::json!({
            "id": "tidal_777",
            "isTidal": true,
            "tidalId": "777",
            "tidalAlbumId": "999",
            "title": "Tidal Auto",
            "artist": "Art",
            "album": "Tidal Auto Alb",
            "rgTrackGain": -7.5
        }));
        assert_eq!(tidal_auto_src.rg_source.as_deref(), Some("tag"));

        db.bulk_upsert_tracks(&[analyzed, dff_trk, skip_trk, tidal_auto_src]).unwrap();
        // Unsupported .dff and 'skip' tracks must NOT force completed albums back into RG queue
        assert!(db.get_local_tracks_missing_replaygain(false).unwrap().is_empty());

        // sync_library_tracks with blank RG fields must preserve existing ReplayGain values & rgSource
        let mut reloaded = db.get_all_tracks().unwrap();
        for t in &mut reloaded {
            t.genre = "Jazz".to_string();
            t.rg_track_gain = None;
            t.rg_album_gain = None;
            t.rg_source = None;
        }
        db.sync_library_tracks(&reloaded).unwrap();
        let after = db.get_all_tracks().unwrap();
        let done_after = after.iter().find(|t| t.id == "loc_done").unwrap();
        assert_eq!(done_after.genre, "Jazz");
        assert_eq!(done_after.rg_track_gain, Some(-6.2));
        assert_eq!(done_after.rg_album_gain, Some(-6.5));
        assert_eq!(done_after.rg_source.as_deref(), Some("scan"));
    }

    #[test]
    fn test_update_tracks_partial_and_album_artist() {
        let db = LibraryDatabase::in_memory().unwrap();
        let tr1 = TrackRecord::from_json_value(&serde_json::json!({
            "id": "p1",
            "filePath": "D:\\Music\\Unk\\01.flac",
            "title": "Song 1",
            "artist": "Unknown Artist",
            "albumArtist": "",
            "album": "Mystery Album",
            "genre": "Rock",
            "rgTrackGain": -5.0,
            "rgSource": "scan"
        }));
        let tr2 = TrackRecord::from_json_value(&serde_json::json!({
            "id": "p2",
            "filePath": "D:\\Music\\Unk\\02.flac",
            "title": "Song 2",
            "artist": "Guest Vocal",
            "albumArtist": "",
            "album": "Mystery Album",
            "genre": "Electronic"
        }));
        db.bulk_upsert_tracks(&[tr1, tr2]).unwrap();

        // Genre-only patch preserves ReplayGain & 'scan' rgSource, and allows ReplayGain patch on p2
        let patches: Vec<TrackPatch> = serde_json::from_value(serde_json::json!([
            { "id": "p1", "genre": "Pop/Rock", "rgSource": "tag", "sampleRate": 0 },
            { "id": "p2", "rgTrackGain": -7.25, "rgSource": "tag", "audioQuality": "HI_RES_LOSSLESS", "bitDepth": 24, "sampleRate": 96000 }
        ]))
        .unwrap();
        let updated = db.update_tracks_partial(&patches).unwrap();
        assert_eq!(updated, 2);

        let all = db.get_all_tracks().unwrap();
        let p1 = all.iter().find(|t| t.id == "p1").unwrap();
        let p2 = all.iter().find(|t| t.id == "p2").unwrap();
        assert_eq!(p1.genre, "Pop/Rock");
        assert_eq!(p1.rg_track_gain, Some(-5.0));
        assert_eq!(p1.rg_source.as_deref(), Some("scan"));
        assert_eq!(p1.sample_rate, 44100);
        assert_eq!(p2.genre, "Electronic");
        assert_eq!(p2.rg_track_gain, Some(-7.25));
        assert_eq!(p2.rg_source.as_deref(), Some("tag"));
        assert_eq!(p2.audio_quality.as_deref(), Some("HI_RES_LOSSLESS"));
        assert_eq!(p2.bits_per_sample, 24);
        assert_eq!(p2.sample_rate, 96000);

        // update_album_artist updates empty/unknown artist & album_artist without clobbering "Guest Vocal"
        let art_updated = db.update_album_artist("mystery album", "A-Mei").unwrap();
        assert_eq!(art_updated, 2);
        let all_after = db.get_all_tracks().unwrap();
        let p1_after = all_after.iter().find(|t| t.id == "p1").unwrap();
        let p2_after = all_after.iter().find(|t| t.id == "p2").unwrap();
        assert_eq!(p1_after.artist, "A-Mei");
        assert_eq!(p1_after.album_artist, "A-Mei");
        assert_eq!(p2_after.artist, "Guest Vocal");
        assert_eq!(p2_after.album_artist, "A-Mei");
    }

    #[test]
    fn an_artist_that_was_looked_up_stays_with_its_album() {
        let db = LibraryDatabase::in_memory().unwrap();
        let track = |id: &str, folder: &str, artist: &str, album_artist: &str| {
            TrackRecord::from_json_value(&serde_json::json!({
                "id": id, "filePath": format!("D:\\Music\\{folder}\\{id}.flac"), "title": id,
                "artist": artist, "albumArtist": album_artist, "album": "Greatest Hits"
            }))
        };
        db.bulk_upsert_tracks(&[
            track("u1", "Unknown", "Unknown Artist", ""),
            track("u2", "Unknown", "Unknown Artist", "Unknown Artist"),
            track("edited", "Unknown", "Unknown Artist", ""),
            track("queen", "Queen", "Queen", "Queen"),
            track("abba", "ABBA", "ABBA", ""),
            track("va", "Mix", "Someone", "Various Artists"),
            track("va2", "Mix", "Unknown Artist", "Various Artists"),
        ])
        .unwrap();
        db.merge_manual_edited_track_ids(&["edited".into()]).unwrap();
        let before = db.get_all_tracks().unwrap();

        assert_eq!(db.update_album_artist("Greatest Hits", "Bee Gees").unwrap(), 2);
        for t in db.get_all_tracks().unwrap() {
            if t.id == "u1" || t.id == "u2" {
                assert_eq!((t.artist.as_str(), t.album_artist.as_str()), ("Bee Gees", "Bee Gees"));
            } else {
                let old = before.iter().find(|b| b.id == t.id).unwrap();
                assert_eq!((&t.artist, &t.album_artist), (&old.artist, &old.album_artist), "{}", t.id);
            }
        }
    }

    #[test]
    fn test_find_composer_matches() {
        let db = LibraryDatabase::in_memory().unwrap();
        let credit = |track_id: &str, album_key: &str, name: &str, role: &str| CreditRecord {
            track_id: track_id.into(),
            album_key: album_key.into(),
            person_name: name.into(),
            person_norm: normalize_person_name(name),
            role: role.into(),
            role_raw: String::new(),
            source: "local_tag".into(),
            updated_at: 1,
        };
        db.upsert_credits(
            &[
                credit("t1", "local:a||x", "Johann Sebastian Bach", "composer"),
                credit("", "local:b||x", "C.P.E. Bach", "composer"),
                credit("t3", "local:c||x", "Bach Collegium", "producer"),
            ],
            &[],
        )
        .unwrap();
        let (by_track, by_album) = db.find_composer_matches(" BACH ").unwrap();
        assert_eq!(by_track.get("t1").map(String::as_str), Some("Johann Sebastian Bach"));
        assert_eq!(by_track.len(), 1);
        assert_eq!(by_album.get("local:b||x").map(String::as_str), Some("C.P.E. Bach"));
        assert!(db.find_composer_matches("%").unwrap().0.is_empty());
        assert!(db.find_composer_matches("  ").unwrap().0.is_empty());
    }

    fn credit(track: &str, album: &str, name: &str, role: &str, raw: &str) -> CreditRecord {
        CreditRecord {
            track_id: track.to_string(),
            album_key: album.to_string(),
            person_name: name.to_string(),
            person_norm: normalize_person_name(name),
            role: role.to_string(),
            role_raw: raw.to_string(),
            source: "local_tag".to_string(),
            updated_at: 1,
        }
    }

    #[test]
    fn test_remove_misread_credits_keeps_real_people() {
        let db = LibraryDatabase::in_memory().unwrap();
        db.upsert_credits(
            &[
                credit("t1", "local:a||x", "First line of the song", "lyricist", "UNSYNCEDLYRICS"),
                credit("t1", "local:a||x", "Bach, Johann Sebastian", "composer", "COMPOSERSORT"),
                credit("t1", "local:a||x", "Some Music Ltd", "musician", "Music Publisher"),
                credit("t1", "local:a||x", "林夕", "lyricist", "Lyricist"),
                credit("t1", "local:a||x", "Bob", "lyricist", "Lyrics"),
                credit("t1", "local:a||x", "Ann", "composer", "Composer, Publisher"),
                credit("t1", "local:a||x", "Eve", "lyricist", "LYRICS BY"),
            ],
            &[],
        )
        .unwrap();
        let all = |db: &LibraryDatabase| {
            let mut v: Vec<_> = db.get_all_credits().unwrap().into_iter()
                .map(|c| (c.person_name, c.role, c.role_raw, c.source, c.updated_at)).collect();
            v.sort();
            v
        };
        let before = all(&db);

        // A failure halfway leaves the rows and no mark, so the next start tries again
        db.conn.lock().unwrap().execute_batch(
            "CREATE TRIGGER stop_it BEFORE DELETE ON track_credits WHEN OLD.role = 'musician'
             BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        ).unwrap();
        assert!(db.remove_misread_credits().is_err());
        assert_eq!(all(&db), before);
        assert!(db.kv_cache_get(REMOVED_CREDITS_COPY.0, REMOVED_CREDITS_COPY.1).unwrap().is_none());
        db.conn.lock().unwrap().execute_batch("DROP TRIGGER stop_it").unwrap();

        assert_eq!(db.remove_misread_credits().unwrap(), 3);
        let left: Vec<String> = all(&db).into_iter().map(|c| c.0).collect();
        assert_eq!(left, vec!["Ann", "Bob", "Eve", "林夕"]);

        // The copy brings every removed row back, and the clean-up does not run a second time
        let copy = db.kv_cache_get(REMOVED_CREDITS_COPY.0, REMOVED_CREDITS_COPY.1).unwrap().unwrap();
        let removed: Vec<CreditRecord> = serde_json::from_str(&copy).unwrap();
        db.upsert_credits(&removed, &[]).unwrap();
        assert_eq!(all(&db), before);
        assert_eq!(db.remove_misread_credits().unwrap(), 0);
        assert_eq!(all(&db), before);
    }

    #[test]
    fn test_collaborators_took_part_in_the_same_song() {
        let db = LibraryDatabase::in_memory().unwrap();
        db.upsert_credits(
            &[
                credit("t1", "local:a||x", "Singer", "artist", "Artist"),
                credit("t2", "local:a||x", "Singer", "artist", "Artist"),
                credit("t1", "local:a||x", "Ann", "composer", "Composer"),
                credit("t2", "local:a||x", "Ann", "composer", "Composer"),
                credit("t1", "local:a||x", "Bob", "producer", "Producer"),
                credit("t2", "local:a||x", "Cat", "producer", "Producer"),
                // The songs are not known
                credit("", "local:a||x", "Dan", "producer", "Producer"),
                credit("", "local:a||x", "Singer", "artist", "Artist"),
                credit("", "local:a||x", "Eve", "musician", "Guitar"),
            ],
            &[],
        )
        .unwrap();
        let with = |name: &str| -> Vec<(String, usize, usize)> {
            let found = db.query_person_credits(name, None).unwrap().collaborators;
            found.into_iter().map(|c| (c.person_name, c.shared_songs, c.shared_albums)).collect()
        };
        let row = |name: &str, songs: usize, albums: usize| (name.to_string(), songs, albums);
        assert_eq!(with("Bob"), [row("Ann", 1, 0), row("Singer", 1, 0)]);
        assert_eq!(with("Dan"), [row("Singer", 0, 1)], "two musicians of one album need not have met");
        assert_eq!(with("Ann")[0], row("Singer", 2, 0));
        assert!(with("Singer").contains(&row("Dan", 0, 1)) && with("Singer").contains(&row("Eve", 0, 1)));
    }

    #[test]
    fn test_person_lookups_ignore_spelling_differences() {
        let db = LibraryDatabase::in_memory().unwrap();
        db.upsert_credits(
            &[
                credit("t1", "local:a||x", "Antonín Dvořák", "composer", "Composer"),
                credit("t2", "local:b||y", "Antonin Dvorak", "composer", "Composer"),
                credit("t1", "local:a||x", "張學友", "artist", "Artist"),
                credit("t2", "local:b||y", "张学友", "artist", "Artist"),
                credit("t3", "local:c||z", "Someone Else", "composer", "Composer"),
            ],
            &[
                AlbumStatusInput { album_key: "local:a||x".into(), album_title: "A".into(), album_artist: "X".into(), ..Default::default() },
                AlbumStatusInput { album_key: "local:b||y".into(), album_title: "B".into(), album_artist: "Y".into(), ..Default::default() },
            ],
        )
        .unwrap();

        let person = db.query_person_credits("Dvorak, Antonin", None).unwrap();
        assert!(person.albums.is_empty(), "word order is not guessed");
        let person = db.query_person_credits("ANTONÍN DVORAK", None).unwrap();
        assert_eq!(person.albums.len(), 2);
        assert_eq!(person.collaborators.len(), 1);
        assert_eq!((person.collaborators[0].shared_songs, person.collaborators[0].shared_albums), (2, 0));

        let people = db.list_credit_people(None, Some("dvorak"), 10).unwrap();
        assert_eq!(people.len(), 1);
        assert_eq!(people[0].album_count, 2);
        assert_eq!(db.list_credit_people(None, Some("张学"), 10).unwrap().len(), 1);
        assert_eq!(db.list_credit_people(None, None, 10).unwrap().len(), 3);
        assert_eq!(db.find_composer_matches("dvořák").unwrap().0.len(), 2);

        let related = db.compare_album_credits("local:a||x", &["t1".to_string()], &[], None, 10).unwrap();
        assert_eq!(related.len(), 1);
        assert_eq!(related[0].album_key, "local:b||y");
        assert_eq!(related[0].shared_count, 2);
    }

    #[test]
    fn test_related_albums_know_other_names_of_a_person() {
        let db = LibraryDatabase::in_memory().unwrap();
        db.upsert_credits(
            &[
                credit("t1", "local:a||x", "Jacky Cheung", "artist", "Artist"),
                credit("t2", "local:b||y", "張學友", "artist", "Artist"),
                credit("t3", "local:c||z", "Someone Else", "artist", "Artist"),
            ],
            &[],
        )
        .unwrap();
        let related = |db: &LibraryDatabase| {
            let found = db.compare_album_credits("local:a||x", &["t1".to_string()], &[], None, 10).unwrap();
            found.into_iter().map(|m| (m.album_key, m.shared_count)).collect::<Vec<_>>()
        };
        assert!(related(&db).is_empty());
        for name in ["Jacky Cheung", "張學友"] {
            db.conn
                .lock()
                .unwrap()
                .execute(
                    "INSERT INTO mb_artist_names (artist_id, name, name_key) VALUES ('id-1', ?1, ?2)",
                    params![name, person_match_key(name)],
                )
                .unwrap();
        }
        assert_eq!(related(&db), vec![("local:b||y".to_string(), 1)]);
    }

    #[test]
    fn test_get_batch_album_credit_flags() {
        let db = LibraryDatabase::in_memory().unwrap();
        let credits = vec![
            CreditRecord {
                track_id: "t_loc".into(),
                album_key: "local:a||art".into(),
                person_name: "Someone".into(),
                person_norm: "someone".into(),
                role: "producer".into(),
                role_raw: "Producer".into(),
                source: "local_tag".into(),
                updated_at: 1,
            },
            CreditRecord {
                track_id: "t_wiki".into(),
                album_key: "local:b||art".into(),
                person_name: "Wiki Producer".into(),
                person_norm: "wikiproducer".into(),
                role: "producer".into(),
                role_raw: "Producer".into(),
                source: "wikipedia".into(),
                updated_at: 1,
            },
            CreditRecord {
                track_id: "t_tidal_by_track".into(),
                album_key: "local:other_key||art".into(),
                person_name: "Tidal Composer".into(),
                person_norm: "tidalcomposer".into(),
                role: "composer".into(),
                role_raw: "Composer".into(),
                source: "tidal".into(),
                updated_at: 1,
            },
        ];
        db.upsert_credits(&credits, &[]).unwrap();

        let queries = vec![
            AlbumCreditsLookupInput {
                album_key: "local:a||art".into(),
                track_ids: vec!["t_loc".into()],
            },
            AlbumCreditsLookupInput {
                album_key: "local:b||art".into(),
                track_ids: vec![],
            },
            AlbumCreditsLookupInput {
                album_key: "local:c||art".into(),
                track_ids: vec!["t_tidal_by_track".into()],
            },
        ];
        let flags = db.get_batch_album_credit_flags(&queries).unwrap();
        assert_eq!(flags.len(), 3);
        assert_eq!(flags[0], AlbumCreditFlags { has_external_deep: false, has_tidal_deep: false });
        assert_eq!(flags[1], AlbumCreditFlags { has_external_deep: true, has_tidal_deep: false });
        assert_eq!(flags[2], AlbumCreditFlags { has_external_deep: true, has_tidal_deep: true });
    }

    #[test]
    fn test_seamless_v4_to_v5_upgrade_and_app_cache() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "roo_v4_to_v5_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let db_path = tmp_dir.join("library.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "PRAGMA user_version = 4;
                CREATE TABLE tracks (
                    id TEXT PRIMARY KEY,
                    path TEXT UNIQUE,
                    title TEXT,
                    artist TEXT,
                    album_artist TEXT,
                    album TEXT,
                    year INTEGER,
                    genre TEXT,
                    track_number INTEGER,
                    disk_number INTEGER,
                    duration REAL,
                    sample_rate INTEGER,
                    bits_per_sample INTEGER,
                    format TEXT,
                    cover_path TEXT,
                    date_added INTEGER,
                    is_tidal INTEGER DEFAULT 0,
                    tidal_id TEXT,
                    tidal_album_id TEXT,
                    audio_quality TEXT,
                    rg_track_gain REAL,
                    rg_track_peak REAL,
                    rg_album_gain REAL,
                    rg_album_peak REAL,
                    rg_source TEXT
                );
                CREATE TABLE folders (
                    path TEXT PRIMARY KEY,
                    added_at INTEGER
                );
                CREATE TABLE track_credits (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    track_id TEXT NOT NULL,
                    album_key TEXT NOT NULL,
                    person_name TEXT NOT NULL,
                    person_norm TEXT NOT NULL,
                    role TEXT NOT NULL,
                    role_raw TEXT NOT NULL DEFAULT '',
                    source TEXT NOT NULL DEFAULT 'local_tag',
                    updated_at INTEGER NOT NULL DEFAULT 0,
                    UNIQUE(track_id, album_key, person_norm, role, source)
                );
                CREATE TABLE album_credit_status (
                    album_key TEXT PRIMARY KEY,
                    source TEXT NOT NULL,
                    credit_count INTEGER NOT NULL DEFAULT 0,
                    checked_at INTEGER NOT NULL DEFAULT 0,
                    album_title TEXT DEFAULT '',
                    album_artist TEXT DEFAULT '',
                    is_tidal INTEGER DEFAULT 0,
                    tidal_album_id TEXT,
                    year INTEGER,
                    cover_path TEXT
                );
                INSERT INTO folders VALUES ('D:\\Music', 1700000000);
                INSERT INTO tracks VALUES (
                    'v4_t1', 'D:\\Music\\Alb\\01.flac', 'Keep Track', 'Keep Artist', 'Keep Artist',
                    'Keep Album', 2022, 'Jazz', 1, 1, 210.0, 96000, 24, 'FLAC', NULL, 1700000000,
                    0, NULL, NULL, NULL, -6.5, 0.92, -6.5, 0.92, 'scan'
                );
                INSERT INTO track_credits (track_id, album_key, person_name, person_norm, role, role_raw, source, updated_at)
                VALUES ('v4_t1', 'local:keep album||keep artist', 'Bob', 'bob', 'producer', 'Producer', 'tidal', 1700000000);",
            )
            .unwrap();
        }

        let db = LibraryDatabase::open(&db_path).unwrap();
        assert!(
            db_path.with_extension("db.bak-v4").exists(),
            "Pre-v5 upgrade backup library.db.bak-v4 must be created automatically"
        );
        {
            let conn = db.conn.lock().unwrap();
            let ver: i64 = conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(ver, CURRENT_SCHEMA_VERSION);
        }

        // Existing v4 data must remain 100% intact
        let tracks = db.get_all_tracks().unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "Keep Track");
        assert_eq!(tracks[0].rg_source.as_deref(), Some("scan"));
        assert_eq!(db.get_folders().unwrap(), vec!["D:\\Music".to_string()]);
        let creds = db
            .get_credits_for_album("local:keep album||keep artist", &["v4_t1".to_string()])
            .unwrap();
        assert_eq!(creds.len(), 1);
        assert_eq!(creds[0].person_name, "Bob");

        // app_cache CRUD round-trip
        db.set_app_cache("roo_cache_test_1", "{\"a\":1}").unwrap();
        db.set_app_caches_batch(&[
            ("roo_cache_test_2".to_string(), "[[\"k\",2]]".to_string()),
            ("roo_cache_test_1".to_string(), "{\"a\":2}".to_string()),
        ])
        .unwrap();
        let all = db.get_app_caches(None).unwrap();
        assert_eq!(all.get("roo_cache_test_1").map(String::as_str), Some("{\"a\":2}"));
        assert_eq!(all.get("roo_cache_test_2").map(String::as_str), Some("[[\"k\",2]]"));

        let subset = db
            .get_app_caches(Some(&["roo_cache_test_2".to_string()]))
            .unwrap();
        assert_eq!(subset.len(), 1);
        assert_eq!(subset.get("roo_cache_test_2").map(String::as_str), Some("[[\"k\",2]]"));

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_seamless_v5_to_v6_upgrade_preserves_all_data_and_creates_backup() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "rooplayer_v5_to_v6_upgrade_{}_{}",
            std::process::id(),
            now_unix_secs()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let db_path = tmp_dir.join("library.db");

        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE tracks (
                    id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, title TEXT, artist TEXT,
                    album_artist TEXT DEFAULT '', album TEXT, year INTEGER, genre TEXT,
                    track_number INTEGER, disk_number INTEGER, duration REAL, sample_rate INTEGER,
                    bits_per_sample INTEGER, format TEXT, cover_path TEXT, date_added INTEGER,
                    is_tidal INTEGER DEFAULT 0, tidal_id TEXT, tidal_album_id TEXT, audio_quality TEXT,
                    rg_track_gain REAL, rg_track_peak REAL, rg_album_gain REAL, rg_album_peak REAL, rg_source TEXT
                );
                CREATE TABLE folders (path TEXT PRIMARY KEY);
                CREATE TABLE track_credits (
                    track_id TEXT NOT NULL, album_key TEXT NOT NULL, person_name TEXT NOT NULL,
                    person_norm TEXT NOT NULL, role TEXT NOT NULL, role_raw TEXT, source TEXT NOT NULL,
                    updated_at INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (album_key, track_id, person_norm, role, source)
                );
                CREATE TABLE album_credit_status (
                    album_key TEXT PRIMARY KEY, last_checked_at INTEGER NOT NULL DEFAULT 0,
                    source TEXT, credit_count INTEGER NOT NULL DEFAULT 0,
                    album_title TEXT, album_artist TEXT, is_tidal INTEGER DEFAULT 0,
                    tidal_album_id TEXT, year INTEGER, cover_path TEXT
                );
                CREATE TABLE app_cache (
                    cache_key TEXT PRIMARY KEY, payload TEXT NOT NULL, updated_at INTEGER NOT NULL DEFAULT 0
                );
                PRAGMA user_version = 5;",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO tracks (id, path, title, artist, album_artist, album, year, genre, duration, sample_rate, bits_per_sample, format, date_added)
                 VALUES ('v5_t1', 'D:\\Music\\Jay\\01.flac', '晴天', '周杰倫', '周杰倫', '葉惠美', 2003, '國語流行', 269.0, 44100, 16, 'FLAC', 100)",
                [],
            ).unwrap();
            conn.execute("INSERT INTO folders (path) VALUES ('D:\\Music\\Jay')", []).unwrap();
            conn.execute(
                "INSERT INTO app_cache (cache_key, payload, updated_at) VALUES (?1, ?2, 100)",
                params![
                    "rooplayer_listening_ledger_v1",
                    r#"{"days":{"2026-12-01":420},"genres":{"mandopop":{"sec":420}},"artists":{"周杰倫":{"label":"周杰倫","sec":420}},"albums":{"葉惠美|||周杰倫":{"label":"葉惠美","artist":"周杰倫","sec":420}}}"#,
                ],
            ).unwrap();
            conn.execute(
                "INSERT INTO app_cache (cache_key, payload, updated_at) VALUES (?1, ?2, 100)",
                params![
                    "rooplayer_online_album_genres_v2",
                    r#"{"葉惠美___周杰倫":{"genre":"Mandopop","raw":"Pop","source":"itunes","ts":1700000000000}}"#,
                ],
            ).unwrap();
            conn.execute(
                "INSERT INTO app_cache (cache_key, payload, updated_at) VALUES (?1, ?2, 100)",
                params![
                    "roo_cache_ext_album_ratings_v1",
                    r#"{"local:葉惠美||周杰倫":{"found":true,"rating":4.6,"votes":128,"source":"MusicBrainz","ts":1700000000000}}"#,
                ],
            ).unwrap();
        }

        // Open triggers automatic .db.bak-v5 backup and seamless migration to v6
        let db = LibraryDatabase::open(&db_path).unwrap();
        let bak_path = tmp_dir.join("library.db.bak-v5");
        assert!(bak_path.exists(), "Expected automatic .db.bak-v5 backup file before upgrading to v6");

        {
            let conn = db.conn.lock().unwrap();
            let ver: i64 = conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(ver, CURRENT_SCHEMA_VERSION);
        }

        // All legacy tracks, folders & app_cache remain 100% intact
        let tracks = db.get_all_tracks().unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "晴天");
        assert_eq!(db.get_folders().unwrap(), vec!["D:\\Music\\Jay".to_string()]);
        assert!(db.get_app_caches(None).unwrap().contains_key("rooplayer_listening_ledger_v1"));

        // Backfilled v6 structured tables contain exact legacy data
        let ledger = db.get_listening_ledger().unwrap();
        assert!((ledger["days"]["2026-12-01"].as_f64().unwrap() - 420.0).abs() < 1e-3);
        assert!((ledger["artists"]["周杰倫"]["secs"].as_f64().unwrap() - 420.0).abs() < 1e-3);
        assert!((ledger["albums"]["葉惠美|||周杰倫"]["secs"].as_f64().unwrap() - 420.0).abs() < 1e-3);

        let ratings = db.get_all_album_ratings().unwrap();
        let ext = ratings.external.get("local:葉惠美||周杰倫").expect("migrated ext rating");
        assert!(ext.found);
        assert!((ext.rating - 4.6).abs() < 1e-6);
        assert_eq!(ext.votes, 128);

        let online_genre_kv = db.kv_cache_get("online_genre", "葉惠美___周杰倫").unwrap();
        assert!(online_genre_kv.is_some());

        // Structured deltas & play stats & ratings operations work atomically
        db.record_listening_delta(&ListeningDeltaInput {
            date_key: "2026-12-01".into(),
            delta_sec: 30.5,
            genre: "Mandopop".into(),
            title: "晴天".into(),
            artist: "周杰倫".into(),
            album: "葉惠美".into(),
            album_artist: "周杰倫".into(),
            cover: String::new(),
        })
        .unwrap();
        let ledger2 = db.get_listening_ledger().unwrap();
        assert!((ledger2["days"]["2026-12-01"].as_f64().unwrap() - 450.5).abs() < 1e-3);

        let (tc, ac) = db.record_play_count("v5_t1", "葉惠美|||周杰倫", 1700000100).unwrap();
        assert_eq!(tc, 1);
        assert_eq!(ac, 1);
        // Legacy merge must never reduce newer play counts
        let mut older_tracks = HashMap::new();
        older_tracks.insert("v5_t1".to_string(), 0);
        older_tracks.insert("v5_old".to_string(), 5);
        db.merge_legacy_play_stats(&older_tracks, &HashMap::new()).unwrap();
        let stats = db.get_play_stats_maps().unwrap();
        assert_eq!(stats.tracks.get("v5_t1").copied(), Some(1));
        assert_eq!(stats.tracks.get("v5_old").copied(), Some(5));

        db.set_personal_album_rating("local:葉惠美||周杰倫", 5.0, 1700000200).unwrap();
        let ratings2 = db.get_all_album_ratings().unwrap();
        assert_eq!(ratings2.personal.get("local:葉惠美||周杰倫").copied(), Some(5.0));
        // External rating untouched when personal rating set
        assert!(ratings2.external.contains_key("local:葉惠美||周杰倫"));

        let analytics = db.compute_listening_analytics_from_db(Some("2026-12-03")).unwrap();
        assert!(!analytics.top_artists.is_empty());

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_open_existing_current_schema_fast_path() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "roo_fast_path_db_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp_dir).unwrap();
        let db_path = tmp_dir.join("library.db");

        {
            let db1 = LibraryDatabase::open(&db_path).unwrap();
            db1.sync_library_tracks(&[TrackRecord {
                id: "fp_1".to_string(),
                path: "D:\\Music\\fp.flac".to_string(),
                title: "Fast Track".to_string(),
                artist: "Fast Artist".to_string(),
                album_artist: "Fast Artist".to_string(),
                album: "Fast Album".to_string(),
                year: Some(2026),
                genre: "Jazz".to_string(),
                track_number: Some(1),
                disk_number: Some(1),
                duration: 180.0,
                sample_rate: 96000,
                bits_per_sample: 24,
                format: "FLAC".to_string(),
                cover_path: None,
                date_added: 1,
                is_tidal: false,
                tidal_id: None,
                tidal_album_id: None,
                audio_quality: None,
                rg_track_gain: Some(-4.5),
                rg_track_peak: Some(0.9),
                rg_album_gain: None,
                rg_album_peak: None,
                rg_source: Some("tag".to_string()),
                merge_id: None,
            }])
            .unwrap();
            db1.add_folder("D:\\Music").unwrap();
        }

        // Reopen existing v6 DB via single-connection fast-path
        let db2 = LibraryDatabase::open(&db_path).unwrap();
        let tracks = db2.get_all_tracks().unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "Fast Track");
        assert_eq!(db2.get_folders().unwrap(), vec!["D:\\Music".to_string()]);
        let ver: i64 = db2
            .conn
            .lock()
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ver, CURRENT_SCHEMA_VERSION);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn test_update_album_metadata_leaves_other_tracks_alone() {
        let db = LibraryDatabase::in_memory().unwrap();
        let local_t = TrackRecord {
            id: "loc_1".to_string(),
            path: "D:\\Music\\Alb\\01.flac".to_string(),
            title: "Track 1".to_string(),
            artist: "Old Artist".to_string(),
            album_artist: "Old Artist".to_string(),
            album: "Old Album".to_string(),
            year: Some(2000),
            genre: "Pop".to_string(),
            track_number: Some(1),
            disk_number: Some(1),
            duration: 200.0,
            sample_rate: 44100,
            bits_per_sample: 16,
            format: "FLAC".to_string(),
            cover_path: Some("C:\\covers\\old.jpg".to_string()),
            date_added: 1,
            is_tidal: false,
            tidal_id: None,
            tidal_album_id: None,
            audio_quality: None,
            rg_track_gain: None,
            rg_track_peak: None,
            rg_album_gain: None,
            rg_album_peak: None,
            rg_source: None,
            merge_id: None,
        };
        let tidal_t = TrackRecord {
            id: "tidal_1".to_string(),
            path: "tidal://999".to_string(),
            title: "Cloud Track".to_string(),
            artist: "Tidal Artist".to_string(),
            album_artist: "Tidal Artist".to_string(),
            album: "Tidal Album".to_string(),
            year: Some(2020),
            genre: "Rock".to_string(),
            track_number: Some(1),
            disk_number: Some(1),
            duration: 200.0,
            sample_rate: 44100,
            bits_per_sample: 16,
            format: "FLAC".to_string(),
            cover_path: Some("https://tidal.example/orig.jpg".to_string()),
            date_added: 2,
            is_tidal: true,
            tidal_id: Some("999".to_string()),
            tidal_album_id: Some("888".to_string()),
            audio_quality: Some("LOSSLESS".to_string()),
            rg_track_gain: None,
            rg_track_peak: None,
            rg_album_gain: None,
            rg_album_peak: None,
            rg_source: None,
            merge_id: None,
        };
        db.bulk_upsert_tracks(&[local_t.clone(), tidal_t.clone()]).unwrap();

        let upd = crate::AlbumMetadataUpdate {
            track_ids: vec!["loc_1".to_string()],
            album: Some("New Local Album".to_string()),
            album_artist: Some("New Artist".to_string()),
            artist: Some("New Artist".to_string()),
            year: Some(2024),
            clear_year: false,
            genre: Some("Jazz".to_string()),
            cover_path: Some("C:\\covers\\custom_1234.jpg".to_string()),
            ..Default::default()
        };
        let updated = db.update_album_metadata(&upd).unwrap();
        assert_eq!(updated, 1);

        let all = db.get_all_tracks().unwrap();
        let loc_after = all.iter().find(|t| t.id == "loc_1").unwrap();
        let tid_after = all.iter().find(|t| t.id == "tidal_1").unwrap();
        assert_eq!(loc_after.album, "New Local Album");
        assert_eq!(loc_after.album_artist, "New Artist");
        assert_eq!(loc_after.artist, "New Artist");
        assert_eq!(loc_after.year, Some(2024));
        assert_eq!(loc_after.genre, "Jazz");
        assert_eq!(loc_after.cover_path.as_deref(), Some("C:\\covers\\custom_1234.jpg"));
        assert_eq!(tid_after.album, "Tidal Album");
        assert_eq!(tid_after.cover_path.as_deref(), Some("https://tidal.example/orig.jpg"));

        // Rescanning local track with old embedded tags must preserve manual edits and custom_ cover
        db.bulk_upsert_tracks(&[local_t]).unwrap();
        let all2 = db.get_all_tracks().unwrap();
        let loc_rescan = all2.iter().find(|t| t.id == "loc_1").unwrap();
        assert_eq!(loc_rescan.album, "New Local Album");
        assert_eq!(loc_rescan.album_artist, "New Artist");
        assert_eq!(loc_rescan.year, Some(2024));
        assert_eq!(loc_rescan.genre, "Jazz");
        assert_eq!(loc_rescan.cover_path.as_deref(), Some("C:\\covers\\custom_1234.jpg"));
    }

    #[test]
    fn test_export_import_db_helpers_credit_status_and_manual_ids() {
        let dir = std::env::temp_dir().join(format!(
            "roo_export_helpers_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = LibraryDatabase::open(&dir.join("lib.sqlite")).unwrap();

        let status = AlbumStatusInput {
            album_key: "album_key_1".to_string(),
            source: "musicbrainz".to_string(),
            credit_count: 5,
            album_title: "Test Album".to_string(),
            album_artist: "Test Artist".to_string(),
            is_tidal: false,
            tidal_album_id: None,
            year: Some(2021),
            cover_path: Some("C:\\covers\\custom_abcd.jpg".to_string()),
        };
        db.upsert_credits(&[], &[status.clone()]).unwrap();

        let statuses = db.get_all_album_credit_statuses().unwrap();
        assert_eq!(statuses.len(), 1);
        assert_eq!(statuses[0].album_key, "album_key_1");
        assert_eq!(statuses[0].source, "musicbrainz");
        assert_eq!(statuses[0].credit_count, 5);
        assert_eq!(statuses[0].year, Some(2021));
        assert_eq!(statuses[0].cover_path.as_deref(), Some("C:\\covers\\custom_abcd.jpg"));

        assert_eq!(db.merge_manual_edited_track_ids(&["t1".into(), "t2".into()]).unwrap(), 2);
        assert_eq!(db.merge_manual_edited_track_ids(&["t2".into(), " t3 ".into(), "".into()]).unwrap(), 1);
        let ids = db.get_manual_edited_track_ids().unwrap();
        assert_eq!(ids, vec!["t1".to_string(), "t2".to_string(), "t3".to_string()]);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_remove_folder_respects_path_boundary_and_wildcards() {
        let dir = std::env::temp_dir().join(format!(
            "roo_lib_rm_folder_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = LibraryDatabase::open(&dir.join("lib.sqlite")).unwrap();

        db.add_folder("D:\\Music").unwrap();
        db.add_folder("D:\\Music2").unwrap();
        db.add_folder("D:\\Music_Jazz").unwrap();

        let mk = |id: &str, p: &str| -> TrackRecord {
            serde_json::from_value(serde_json::json!({
                "id": id,
                "filePath": p,
                "title": id,
                "artist": "Artist",
                "album": "Album",
                "formatName": "FLAC"
            }))
            .unwrap()
        };
        db.bulk_upsert_tracks(&[
            mk("t1", "D:\\Music\\Album\\song1.flac"),
            mk("t2", "D:\\Music2\\Album\\song2.flac"),
            mk("t3", "D:\\Music_Jazz\\Album\\song3.flac"),
        ])
        .unwrap();

        db.remove_folder("D:\\Music").unwrap();

        let remaining: Vec<String> = db
            .get_all_tracks()
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(remaining.len(), 2);
        assert!(remaining.contains(&"t2".to_string()));
        assert!(remaining.contains(&"t3".to_string()));
        assert!(!remaining.contains(&"t1".to_string()));

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    const V6_TRACKS_TABLE: &str = "CREATE TABLE tracks (
            id TEXT PRIMARY KEY, path TEXT UNIQUE, title TEXT, artist TEXT, album_artist TEXT, album TEXT,
            year INTEGER, genre TEXT, track_number INTEGER, disk_number INTEGER, duration REAL,
            sample_rate INTEGER, bits_per_sample INTEGER, format TEXT, cover_path TEXT, date_added INTEGER,
            is_tidal INTEGER DEFAULT 0, tidal_id TEXT, tidal_album_id TEXT, audio_quality TEXT,
            rg_track_gain REAL, rg_track_peak REAL, rg_album_gain REAL, rg_album_peak REAL, rg_source TEXT
        );
        CREATE TABLE folders (path TEXT PRIMARY KEY, added_at INTEGER);
        CREATE TABLE play_stats (
            stat_type TEXT NOT NULL, item_key TEXT NOT NULL, count INTEGER NOT NULL DEFAULT 0,
            last_played_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (stat_type, item_key)
        );
        CREATE TABLE album_ratings (
            album_key TEXT PRIMARY KEY, personal_rating REAL NOT NULL DEFAULT 0,
            personal_updated_at INTEGER NOT NULL DEFAULT 0, ext_found INTEGER NOT NULL DEFAULT 0,
            ext_rating REAL NOT NULL DEFAULT 0, ext_votes INTEGER NOT NULL DEFAULT 0,
            ext_source TEXT NOT NULL DEFAULT '', ext_updated_at INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE app_cache (cache_key TEXT PRIMARY KEY, payload TEXT NOT NULL, updated_at INTEGER NOT NULL DEFAULT 0);
        INSERT INTO tracks (id, path, title, artist, album_artist, album, year, genre, duration, sample_rate, bits_per_sample, format, date_added, rg_track_gain, rg_source)
            VALUES ('v6_t1', 'D:/Music/01.flac', 'T1', 'A', 'A', 'Alb', 2003, 'Pop', 269.0, 44100, 16, 'FLAC', 100, -7.5, 'scan');
        INSERT INTO folders VALUES ('D:/Music', 100);
        INSERT INTO play_stats VALUES ('track', 'v6_t1', 5, 100);
        INSERT INTO album_ratings (album_key, personal_rating) VALUES ('alb||a', 4.5);
        INSERT INTO app_cache VALUES ('user_playlists', '[1]', 100);
        PRAGMA user_version = 6;";

    /// The statement released versions with schema v6 use to store a track.
    const V6_UPSERT: &str = "INSERT INTO tracks (id, path, title, artist, album_artist, album, year, genre, track_number, disk_number, duration, sample_rate, bits_per_sample, format, cover_path, date_added, is_tidal, tidal_id, tidal_album_id, audio_quality, rg_track_gain, rg_track_peak, rg_album_gain, rg_album_peak, rg_source)
        VALUES (?1, ?2, 'New title', 'A', 'A', 'Alb', 2003, 'Pop', 1, 1, 200.0, 44100, 16, 'FLAC', NULL, 200, 0, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)
        ON CONFLICT(id) DO UPDATE SET title = excluded.title, date_added = excluded.date_added";

    fn v6_test_dir(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("roo_v7_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("library.db");
        Connection::open(&db_path).unwrap().execute_batch(V6_TRACKS_TABLE).unwrap();
        (dir, db_path)
    }

    fn stored_version(db: &LibraryDatabase) -> i64 {
        db.conn.lock().unwrap().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn test_v6_to_v7_keeps_data_and_stays_usable_by_v6() {
        let (dir, db_path) = v6_test_dir("upgrade");
        let db = LibraryDatabase::open(&db_path).unwrap();
        assert_eq!(stored_version(&db), CURRENT_SCHEMA_VERSION);

        let tracks = db.get_all_tracks().unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!((tracks[0].title.as_str(), tracks[0].date_added), ("T1", 100));
        assert_eq!(tracks[0].rg_track_gain, Some(-7.5));
        assert_eq!(db.get_folders().unwrap(), vec!["D:/Music".to_string()]);
        assert_eq!(db.get_all_album_ratings().unwrap().personal.get("alb||a").copied(), Some(4.5));
        assert_eq!(db.get_app_caches(None).unwrap().get("user_playlists").map(String::as_str), Some("[1]"));
        let plays: i64 = db.conn.lock().unwrap()
            .query_row("SELECT count FROM play_stats WHERE item_key = 'v6_t1'", [], |r| r.get(0)).unwrap();
        assert_eq!(plays, 5);
        assert!(db.get_scanned_file_states().unwrap().is_empty(), "upgraded files must be read once");

        // The backup is a complete v6 database
        let bak = Connection::open(dir.join("library.db.bak-v6")).unwrap();
        let (ver, count): (i64, i64) = (
            bak.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap(),
            bak.query_row("SELECT count(*) FROM tracks", [], |r| r.get(0)).unwrap(),
        );
        assert_eq!((ver, count), (6, 1));
        drop(bak);

        // A v6 build can still update and add tracks; a stamp it leaves behind never hides a changed file
        db.set_scanned_file_stamps(&[ScannedFileStamp { track_id: "v6_t1".into(), file_size: 10, file_mtime_ms: 20 }]).unwrap();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(V6_UPSERT, params!["v6_t1", "D:/Music/01.flac"]).unwrap();
            conn.execute(V6_UPSERT, params!["v6_t2", "D:/Music/02.flac"]).unwrap();
        }
        drop(db);
        let db = LibraryDatabase::open(&db_path).unwrap();
        assert_eq!(db.get_all_tracks().unwrap().len(), 2);
        let states = db.get_scanned_file_states().unwrap();
        assert_eq!(states.len(), 1);
        assert_eq!(states["D:/Music/01.flac"].file_mtime_ms, 20);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_failed_backup_postpones_upgrade() {
        let (dir, db_path) = v6_test_dir("nobackup");
        // A directory in place of the temporary backup file makes the backup fail
        let blocker = dir.join("library.db.bak-v6.partial");
        std::fs::create_dir_all(&blocker).unwrap();
        let db = LibraryDatabase::open(&db_path).unwrap();
        assert_eq!(stored_version(&db), 6);
        let track = db.get_all_tracks().unwrap().remove(0);
        db.bulk_upsert_tracks(&[track]).unwrap();
        assert!(db.get_scanned_file_states().is_err());
        drop(db);

        std::fs::remove_dir_all(&blocker).unwrap();
        let db = LibraryDatabase::open(&db_path).unwrap();
        assert_eq!(stored_version(&db), CURRENT_SCHEMA_VERSION);
        assert_eq!(db.get_all_tracks().unwrap().len(), 1);
        assert!(dir.join("library.db.bak-v6").exists());
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_rescan_keeps_original_added_date() {
        let (dir, db_path) = v6_test_dir("added");
        let db = LibraryDatabase::open(&db_path).unwrap();
        let mut track = db.get_all_tracks().unwrap().remove(0);
        track.date_added = 999;
        track.title = "Edited".into();
        db.bulk_upsert_tracks(&[track.clone()]).unwrap();
        let stored = db.get_all_tracks().unwrap().remove(0);
        assert_eq!((stored.title.as_str(), stored.date_added), ("Edited", 100));

        // Same file stored under a different id
        track.id = "other_id".into();
        db.bulk_upsert_tracks(&[track]).unwrap();
        let stored = db.get_all_tracks().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!((stored[0].id.as_str(), stored[0].date_added), ("other_id", 100));
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every table and index a released v7 build creates, taken from its schema.
    fn make_v7(db_path: &Path) {
        drop(LibraryDatabase::open(db_path).unwrap());
        let conn = Connection::open(db_path).unwrap();
        let new_tables: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'mb\\_%' ESCAPE '\\'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(new_tables.len(), 6);
        for t in new_tables {
            conn.execute_batch(&format!("DROP TABLE {t};")).unwrap();
        }
        conn.execute_batch("PRAGMA user_version = 7;").unwrap();
    }

    fn table_counts(conn: &Connection) -> Vec<(String, i64)> {
        let names: Vec<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite%' AND name NOT LIKE 'mb\\_%' ESCAPE '\\' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        names
            .into_iter()
            .map(|n| {
                let c = conn.query_row(&format!("SELECT count(*) FROM {n}"), [], |r| r.get(0)).unwrap();
                (n, c)
            })
            .collect()
    }

    #[test]
    fn test_v7_to_v8_only_adds_tables_and_stays_usable_by_v7() {
        let (dir, db_path) = v6_test_dir("v8");
        make_v7(&db_path);
        let schema_of = |conn: &Connection| -> Vec<String> {
            conn.prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE '%mb\\_%' ESCAPE '\\' ORDER BY name")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let (before_schema, before_rows) = {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "INSERT INTO track_credits (track_id, album_key, person_name, person_norm, role) VALUES ('v6_t1', 'local:alb||a', 'P', 'p', 'composer');
                 INSERT INTO listening_days VALUES ('2026-12-24', 60, 1);",
            )
            .unwrap();
            (schema_of(&conn), table_counts(&conn))
        };

        let db = LibraryDatabase::open(&db_path).unwrap();
        assert_eq!(stored_version(&db), 8);
        {
            let conn = db.conn.lock().unwrap();
            assert_eq!(schema_of(&conn), before_schema, "existing tables must not change");
            assert_eq!(table_counts(&conn), before_rows);
        }
        assert!(db.album_matches(None).unwrap().is_empty());
        let bak = Connection::open(dir.join("library.db.bak-v7")).unwrap();
        assert_eq!(bak.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 7);
        assert_eq!(table_counts(&bak), before_rows);
        drop(bak);

        // A v7 build opens this file, sees an unknown version, and runs its own statements
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(V6_UPSERT, params!["v6_t2", "D:/Music/02.flac"]).unwrap();
            conn.execute("DELETE FROM tracks WHERE id = 'v6_t1'", []).unwrap();
        }
        drop(db);
        let db = LibraryDatabase::open(&db_path).unwrap();
        assert_eq!(stored_version(&db), 8);
        assert_eq!(db.get_all_tracks().unwrap().len(), 1);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
