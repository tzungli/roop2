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

const CURRENT_SCHEMA_VERSION: i64 = 2;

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
        // Safe automatic backup for pre-v2 user databases before additive credits migration
        if db_path.is_file() {
            let needs_backup = {
                if let Ok(probe_conn) = Connection::open(db_path) {
                    probe_conn
                        .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                        .unwrap_or(0)
                        < CURRENT_SCHEMA_VERSION
                } else {
                    false
                }
            };
            if needs_backup {
                let bak_path = db_path.with_extension("db.bak-v1");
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
                audio_quality TEXT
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

        // Seed artist credits from pre-existing tracks rows for seamless v1->v2 upgrade
        if prev_version < CURRENT_SCHEMA_VERSION {
            let existing: Vec<TrackRecord> = {
                let mut stmt = conn.prepare(
                    "SELECT id, path, title, artist, album_artist, album, year, genre, track_number, disk_number, duration, sample_rate, bits_per_sample, format, cover_path, date_added, COALESCE(is_tidal, 0), tidal_id, tidal_album_id, audio_quality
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
            let _ = conn.execute(&format!("PRAGMA user_version = {};", CURRENT_SCHEMA_VERSION), []);
        }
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
        let mut stmt = conn.prepare_cached(
            "INSERT OR REPLACE INTO tracks (id, path, title, artist, album_artist, album, year, genre, track_number, disk_number, duration, sample_rate, bits_per_sample, format, cover_path, date_added, is_tidal, tidal_id, tidal_album_id, audio_quality)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20);",
        )?;
        stmt.execute(params![
            t.id, eff_path, t.title, t.artist, t.album_artist, t.album, t.year, t.genre,
            t.track_number, t.disk_number, t.duration, t.sample_rate, t.bits_per_sample,
            t.format, t.cover_path, t.date_added, is_tidal_int, t.tidal_id, t.tidal_album_id, t.audio_quality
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
            "DELETE FROM track_credits WHERE source = 'track_meta' AND track_id NOT IN (SELECT id FROM tracks)",
            [],
        );

        tx.commit()?;
        Ok(())
    }

    pub fn get_all_tracks(&self) -> Result<Vec<TrackRecord>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, path, title, artist, album_artist, album, year, genre, track_number, disk_number, duration, sample_rate, bits_per_sample, format, cover_path, date_added, COALESCE(is_tidal, 0), tidal_id, tidal_album_id, audio_quality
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
            "DELETE FROM track_credits WHERE source IN ('track_meta', 'local_tag') AND track_id != '' AND track_id NOT IN (SELECT id FROM tracks)",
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

    pub fn get_unchecked_local_tracks(&self, limit: usize, include_unc: bool) -> Result<Vec<TrackRecord>> {
        let conn = self.conn.lock().unwrap();
        let all_tracks = {
            let mut stmt = conn.prepare(
                "SELECT t.id, t.path, t.title, t.artist, t.album_artist, t.album, t.year, t.genre,
                        t.track_number, t.disk_number, t.duration, t.sample_rate, t.bits_per_sample,
                        t.format, t.cover_path, t.date_added, COALESCE(t.is_tidal, 0), t.tidal_id,
                        t.tidal_album_id, t.audio_quality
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
}
