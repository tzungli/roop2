use rusqlite::{params, Connection};
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use anyhow::Result;
use crate::credits::{
    canonical_album_key, canonical_album_key_for_track, dedup_roles_sorted,
    extract_artist_credits_from_track, normalize_person_name, now_unix_secs,
    role_match_weight, AlbumComparisonMatch, CreditDirectoryEntry, CreditRecord,
    CreditStatsSummary, PersonCollaborator, PersonCreditAlbumEntry, PersonCreditTrackEntry,
    PersonCreditsBundle, SharedCreditPerson,
};

const CURRENT_SCHEMA_VERSION: i64 = 4;

#[derive(Debug, Clone, Default)]
pub struct AlbumStatusInput {
    pub album_key: String,
    pub source: String,
    pub credit_count: usize,
    pub album_title: String,
    pub album_artist: String,
    pub is_tidal: bool,
    pub tidal_album_id: Option<String>,
    pub year: Option<u32>,
    pub cover_path: Option<String>,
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

pub struct LibraryDatabase {
    conn: std::sync::Mutex<Connection>,
}

impl LibraryDatabase {
    pub fn open(db_path: &Path) -> Result<Self> {
        // Safe automatic backup for pre-upgrade user databases before additive migrations
        if db_path.is_file() {
            let backup_ver = {
                if let Ok(probe_conn) = Connection::open(db_path) {
                    let ver = probe_conn
                        .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                        .unwrap_or(0);
                    if ver < CURRENT_SCHEMA_VERSION {
                        Some(ver)
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(prev_ver) = backup_ver {
                let bak_ext = if prev_ver <= 1 {
                    "db.bak-v1".to_string()
                } else {
                    format!("db.bak-v{}", prev_ver)
                };
                let bak_path = db_path.with_extension(bak_ext);
                if !bak_path.exists() {
                    let _ = std::fs::copy(db_path, &bak_path);
                }
            }
        }

        let conn = Connection::open(db_path)?;
        let db = Self {
            conn: std::sync::Mutex::new(conn),
        };
        db.init_schema()?;
        Ok(db)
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
             PRAGMA cache_size = -16000;",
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
                rg_source TEXT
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
            );",
        )?;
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
        // Additive performance indexes (safe for all existing v0..v4 databases)
        let _ = conn.execute("CREATE INDEX IF NOT EXISTS idx_tracks_is_tidal ON tracks(is_tidal)", []);
        let _ = conn.execute("CREATE INDEX IF NOT EXISTS idx_tracks_tidal_album_id ON tracks(tidal_album_id)", []);
        let _ = conn.execute("CREATE INDEX IF NOT EXISTS idx_tracks_rg_track_gain ON tracks(rg_track_gain)", []);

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
        if prev_version < CURRENT_SCHEMA_VERSION {
            let _ = conn.execute(&format!("PRAGMA user_version = {};", CURRENT_SCHEMA_VERSION), []);
        }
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

    fn upsert_credit_with_conn(conn: &Connection, c: &CreditRecord) -> Result<()> {
        if c.person_norm.is_empty() || c.album_key.is_empty() {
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
        Ok(())
    }

    fn upsert_track_with_conn(conn: &Connection, t: &TrackRecord) -> Result<()> {
        let eff_path = t.effective_path();
        let is_tidal_int: i64 = if t.is_tidal || t.tidal_id.is_some() || eff_path.starts_with("tidal://") { 1 } else { 0 };
        let (mut rg_tg, mut rg_tp, mut rg_ag, mut rg_ap, mut rg_src) =
            (t.rg_track_gain, t.rg_track_peak, t.rg_album_gain, t.rg_album_peak, t.rg_source.clone());
        if let Ok((old_id, ex_tg, ex_tp, ex_ag, ex_ap, ex_src)) = conn.query_row(
            "SELECT id, rg_track_gain, rg_track_peak, rg_album_gain, rg_album_peak, rg_source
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
                ))
            },
        ) {
            rg_tg = rg_tg.or(ex_tg);
            rg_tp = rg_tp.or(ex_tp);
            rg_ag = rg_ag.or(ex_ag);
            rg_ap = rg_ap.or(ex_ap);
            rg_src = rg_src.or(ex_src);
            let _ = conn.execute("DELETE FROM tracks WHERE id = ?1", params![old_id]);
        }
        let mut stmt = conn.prepare_cached(
            "INSERT INTO tracks (id, path, title, artist, album_artist, album, year, genre, track_number, disk_number, duration, sample_rate, bits_per_sample, format, cover_path, date_added, is_tidal, tidal_id, tidal_album_id, audio_quality, rg_track_gain, rg_track_peak, rg_album_gain, rg_album_peak, rg_source)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)
             ON CONFLICT(id) DO UPDATE SET
               path = excluded.path,
               title = excluded.title,
               artist = excluded.artist,
               album_artist = excluded.album_artist,
               album = excluded.album,
               year = excluded.year,
               genre = excluded.genre,
               track_number = excluded.track_number,
               disk_number = excluded.disk_number,
               duration = excluded.duration,
               sample_rate = excluded.sample_rate,
               bits_per_sample = excluded.bits_per_sample,
               format = excluded.format,
               cover_path = excluded.cover_path,
               date_added = excluded.date_added,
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
            t.id, eff_path, t.title, t.artist, t.album_artist, t.album, t.year, t.genre,
            t.track_number, t.disk_number, t.duration, t.sample_rate, t.bits_per_sample,
            t.format, t.cover_path, t.date_added, is_tidal_int, t.tidal_id, t.tidal_album_id, t.audio_quality,
            rg_tg, rg_tp, rg_ag, rg_ap, rg_src
        ])?;
        Ok(())
    }

    pub fn insert_or_update_track(&self, t: &TrackRecord) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        Self::upsert_track_with_conn(&conn, t)
    }

    /// Insert or update a batch of tracks inside a single SQLite transaction
    /// (orders of magnitude faster than per-row autocommit during library import).
    pub fn bulk_upsert_tracks(&self, tracks: &[TrackRecord]) -> Result<usize> {
        if tracks.is_empty() {
            return Ok(0);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut count = 0usize;
        for t in tracks {
            Self::upsert_track_with_conn(&tx, t)?;
            for c in extract_artist_credits_from_track(t) {
                let _ = Self::upsert_credit_with_conn(&tx, &c);
            }
            count += 1;
        }
        tx.commit()?;
        Ok(count)
    }

    /// Persist all tracks (upserting local & TIDAL tracks) and prune any previously stored
    /// TIDAL tracks that were removed from the library.
    pub fn sync_library_tracks(&self, tracks: &[TrackRecord]) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;

        let mut keep_tidal_paths: HashSet<String> = HashSet::new();
        for t in tracks {
            let eff_path = t.effective_path();
            if t.is_tidal || t.tidal_id.is_some() || eff_path.starts_with("tidal://") {
                keep_tidal_paths.insert(eff_path);
            }
            let _ = Self::upsert_track_with_conn(&tx, t);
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
            })
        })?;

        let mut list = Vec::new();
        for r in rows {
            list.push(r?);
        }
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
        conn.execute("DELETE FROM tracks WHERE path LIKE ?1", params![format!("{}%", path)])?;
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
        for c in credits {
            if Self::upsert_credit_with_conn(&tx, c).is_ok() {
                saved += 1;
            }
        }
        for st in statuses {
            let _ = Self::upsert_status_with_conn(&tx, st);
        }
        tx.commit()?;
        Ok(saved)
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

        Ok(rows_out)
    }

    /// Return local tracks grouped by album for any local album having at least one analyzable track
    /// missing `rg_track_gain` (ignoring unsupported `.dff` and previously marked `rg_source = 'skip'`).
    pub fn get_local_tracks_missing_replaygain(&self, include_unc: bool) -> Result<Vec<TrackRecord>> {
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

    pub fn get_unchecked_local_tracks(&self, limit: usize, include_unc: bool) -> Result<Vec<TrackRecord>> {
        let conn = self.conn.lock().unwrap();
        let all_tracks = {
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
                })
            })?;
            rows.filter_map(|r| r.ok()).collect::<Vec<_>>()
        };

        let mut checked_albums: HashSet<String> = HashSet::new();
        {
            let mut stmt = conn.prepare("SELECT album_key FROM album_credit_status")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for k in rows.flatten() {
                checked_albums.insert(k);
            }
        }

        let mut out = Vec::new();
        for t in all_tracks {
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

    pub fn list_credit_people(
        &self,
        role_filter: Option<&str>,
        query: Option<&str>,
        limit: usize,
    ) -> Result<Vec<CreditDirectoryEntry>> {
        let conn = self.conn.lock().unwrap();
        let q_norm = query.map(normalize_person_name).unwrap_or_default();
        let rf = role_filter.unwrap_or("").trim().to_lowercase();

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
            roles: BTreeSet<String>,
            albums: HashSet<String>,
            tracks: HashSet<String>,
        }
        let mut by_person: HashMap<String, Acc> = HashMap::new();
        for (p_norm, p_name, role, a_key, t_id) in rows.flatten() {
            if !rf.is_empty() && rf != "all" && role != rf {
                continue;
            }
            if !q_norm.is_empty() && !p_norm.contains(&q_norm) {
                continue;
            }
            let entry = by_person.entry(p_norm).or_insert_with(|| Acc {
                display_name: p_name.clone(),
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

        let mut list: Vec<CreditDirectoryEntry> = by_person
            .into_iter()
            .map(|(p_norm, acc)| CreditDirectoryEntry {
                person_name: acc.display_name,
                person_norm: p_norm,
                roles: dedup_roles_sorted(acc.roles),
                album_count: acc.albums.len(),
                track_count: acc.tracks.len(),
            })
            .collect();

        list.sort_by(|a, b| {
            b.album_count
                .cmp(&a.album_count)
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
                .entry(c.person_norm.clone())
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

        let person_keys: Vec<String> = src_people.keys().cloned().collect();
        let conn = self.conn.lock().unwrap();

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
                acc.overlap_roles.entry(person_norm).or_default().insert(cand_role);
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
                        person_norm: p_norm.clone(),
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

        let mut stmt = conn.prepare(
            "SELECT tc.track_id, tc.album_key, tc.person_name, tc.role, tc.role_raw,
                    COALESCE(tr.title, ''), COALESCE(tr.album, ''), COALESCE(NULLIF(tr.album_artist, ''), tr.artist, ''),
                    COALESCE(tr.artist, ''), COALESCE(tr.is_tidal, 0), tr.tidal_id, tr.tidal_album_id, tr.year, tr.cover_path,
                    COALESCE(st.album_title, ''), COALESCE(st.album_artist, ''), COALESCE(st.is_tidal, 0),
                    st.tidal_album_id, st.year, st.cover_path
             FROM track_credits tc
             LEFT JOIN tracks tr ON tr.id = tc.track_id
             LEFT JOIN album_credit_status st ON st.album_key = tc.album_key
             WHERE tc.person_norm = ?1",
        )?;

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
        let mut raw_album_keys: HashSet<String> = HashSet::new();

        let rows = stmt.query_map(params![p_norm], |row| {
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

            if disp_name.len() > best_name.len() {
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
            raw_album_keys.insert(row_album_key.clone());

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

        // Compute frequent collaborators across all shared albums for infinite Roon-like graph traversal
        let mut collab_map: HashMap<String, (String, HashSet<String>, BTreeSet<String>)> = HashMap::new();
        let a_keys_vec: Vec<String> = raw_album_keys.into_iter().collect();
        for chunk in a_keys_vec.chunks(400) {
            if chunk.is_empty() {
                continue;
            }
            let ph: Vec<String> = (2..=(chunk.len() + 1)).map(|i| format!("?{}", i)).collect();
            let sql_fixed = format!(
                "SELECT person_norm, person_name, role, album_key
                 FROM track_credits
                 WHERE person_norm != ?1 AND album_key IN ({})",
                ph.join(",")
            );
            let mut stmt = conn.prepare(&sql_fixed)?;
            let mut params_vec: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(chunk.len() + 1);
            params_vec.push(&p_norm);
            for k in chunk {
                params_vec.push(k);
            }
            let rows = stmt.query_map(params_vec.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?;
            for (cn, c_disp, crole, cak) in rows.flatten() {
                let entry = collab_map
                    .entry(cn)
                    .or_insert_with(|| (c_disp.clone(), HashSet::new(), BTreeSet::new()));
                if c_disp.len() > entry.0.len() {
                    entry.0 = c_disp;
                }
                entry.1.insert(cak);
                entry.2.insert(crole);
            }
        }

        let mut collaborators: Vec<PersonCollaborator> = collab_map
            .into_iter()
            .map(|(cn, (disp, albs, rset))| PersonCollaborator {
                person_name: disp,
                person_norm: cn,
                shared_albums: albs.len(),
                roles: dedup_roles_sorted(rset),
            })
            .collect();
        collaborators.sort_by(|a, b| {
            b.shared_albums
                .cmp(&a.shared_albums)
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
}
