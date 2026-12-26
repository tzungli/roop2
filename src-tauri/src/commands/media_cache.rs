//! Size-capped, relocatable disk caches for TIDAL tracks and Spotify Connect (soloist.exe).
//!
//! - TIDAL: rooPlayer owns the files, so it evicts least-recently-played tracks itself.
//! - Spotify: soloist.exe owns the files; rooPlayer passes `--cache-dir` / `--cache-size`.
//!
//! A user-chosen folder never holds cache files directly. They always live in a dedicated
//! subfolder (`rooPlayer_tidal_cache` / `rooPlayer_spotify_cache`), and TIDAL cleanup also checks
//! the file name, so nothing else in that folder can be deleted.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

pub const DEFAULT_TIDAL_LIMIT_MB: u64 = 2048;
pub const DEFAULT_SPOTIFY_LIMIT_MB: u64 = 1024;
/// soloist.exe rejects a `--cache-size` between 1 and 99.
const MIN_LIMIT_MB: u64 = 100;
const MIB: u64 = 1024 * 1024;
const MIN_VALID_TRACK_BYTES: u64 = 64 * 1024;
/// Files are re-stamped at most this often: decoder caches are keyed by modification time.
const TOUCH_INTERVAL: Duration = Duration::from_secs(6 * 3600);
const STALE_TEMP_AGE: Duration = Duration::from_secs(3600);
const RECENT_TRACKS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheKind {
    Tidal,
    Spotify,
}

impl CacheKind {
    fn default_dir_name(self) -> &'static str {
        match self {
            CacheKind::Tidal => "tidal_cache",
            CacheKind::Spotify => "soloist_cache",
        }
    }

    fn custom_dir_name(self) -> &'static str {
        match self {
            CacheKind::Tidal => "rooPlayer_tidal_cache",
            CacheKind::Spotify => "rooPlayer_spotify_cache",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CacheEntrySettings {
    /// Full path of the active cache folder; `None` = the default folder in the app data directory.
    dir: Option<PathBuf>,
    /// 0 = unlimited.
    limit_mb: u64,
    /// Earlier custom folders that may still hold cache files.
    old_dirs: Vec<PathBuf>,
}

impl Default for CacheEntrySettings {
    fn default() -> Self {
        Self { dir: None, limit_mb: 0, old_dirs: Vec::new() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct CacheSettings {
    tidal: CacheEntrySettings,
    spotify: CacheEntrySettings,
}

impl Default for CacheSettings {
    fn default() -> Self {
        Self {
            tidal: CacheEntrySettings { limit_mb: DEFAULT_TIDAL_LIMIT_MB, ..Default::default() },
            spotify: CacheEntrySettings { limit_mb: DEFAULT_SPOTIFY_LIMIT_MB, ..Default::default() },
        }
    }
}

impl CacheSettings {
    fn entry(&self, kind: CacheKind) -> &CacheEntrySettings {
        match kind {
            CacheKind::Tidal => &self.tidal,
            CacheKind::Spotify => &self.spotify,
        }
    }

    fn entry_mut(&mut self, kind: CacheKind) -> &mut CacheEntrySettings {
        match kind {
            CacheKind::Tidal => &mut self.tidal,
            CacheKind::Spotify => &mut self.spotify,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheInfo {
    pub dir: String,
    pub is_default: bool,
    pub limit_mb: u64,
    pub used_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrackQuality {
    pub bit_depth: u32,
    pub sample_rate: u32,
}

impl TrackQuality {
    pub fn is_hires(self) -> bool {
        self.bit_depth > 16 || self.sample_rate > 48_000
    }

    pub fn is_better_than(self, other: TrackQuality) -> bool {
        self.bit_depth > other.bit_depth || self.sample_rate > other.sample_rate
    }
}

#[derive(Debug, Clone)]
pub struct CachedTrack {
    pub path: PathBuf,
    pub quality: TrackQuality,
    /// False when Hi-Res was asked for and a better version may still be available from TIDAL.
    pub satisfied: bool,
}

struct TrackFile {
    path: PathBuf,
    id: String,
    len: u64,
    modified: SystemTime,
}

pub struct MediaCache {
    root: PathBuf,
    settings_path: PathBuf,
    settings: Mutex<CacheSettings>,
    /// Serialises writes, evictions and moves of TIDAL cache files.
    io_lock: Mutex<()>,
    migration_lock: Mutex<()>,
    /// Tracks that are playing or queued next, as reported by the UI.
    protected: Mutex<HashSet<String>>,
    /// Tracks this process used last, newest first.
    recent: Mutex<VecDeque<String>>,
    last_used: Mutex<HashMap<String, SystemTime>>,
    /// Tracks TIDAL offers in 16-bit only, so Hi-Res is not requested again on every play.
    lossless_only: Mutex<HashSet<String>>,
    temp_seq: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Track ID for file names rooPlayer writes: `<id>.flac`, `<id>.hires.flac`, `<id>.tmp_*.flac`.
fn parse_cache_file_name(name: &str) -> Option<(&str, bool)> {
    let stem = name.strip_suffix(".flac")?;
    let (id, tag) = match stem.split_once('.') {
        Some((id, tag)) => (id, Some(tag)),
        None => (stem, None),
    };
    if id.is_empty() || !id.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') {
        return None;
    }
    match tag {
        None | Some("hires") => Some((id, false)),
        Some(t) if t.starts_with("tmp_") => Some((id, true)),
        Some(_) => None,
    }
}

fn list_track_files(dir: &Path) -> Vec<TrackFile> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some((id, is_temp)) = name.to_str().and_then(parse_cache_file_name) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        if is_temp {
            // Left behind by a crash; a live download never takes this long.
            if modified.elapsed().map(|age| age > STALE_TEMP_AGE).unwrap_or(false) {
                let _ = fs::remove_file(entry.path());
            }
            continue;
        }
        out.push(TrackFile { path: entry.path(), id: id.to_string(), len: meta.len(), modified });
    }
    out
}

fn dir_size(dir: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

fn clear_dir(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let _ = match e.file_type() {
            Ok(t) if t.is_dir() => fs::remove_dir_all(e.path()),
            _ => fs::remove_file(e.path()),
        };
    }
}

fn set_modified(path: &Path, time: SystemTime) {
    if let Ok(f) = fs::OpenOptions::new().write(true).open(path) {
        let _ = f.set_modified(time);
    }
}

/// Reads bit depth and sample rate from the FLAC STREAMINFO block.
pub fn read_flac_quality(path: &Path) -> Option<TrackQuality> {
    let mut head = [0u8; 26];
    fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    if &head[0..4] != b"fLaC" || head[4] & 0x7F != 0 {
        return None;
    }
    let sample_rate = (head[18] as u32) << 12 | (head[19] as u32) << 4 | (head[20] as u32) >> 4;
    let bit_depth = ((head[20] as u32 & 0x01) << 4 | (head[21] as u32) >> 4) + 1;
    Some(TrackQuality { bit_depth, sample_rate })
}

impl MediaCache {
    pub fn new(app_data_dir: &Path) -> Self {
        let settings_path = app_data_dir.join("cache-settings.json");
        let settings = fs::read_to_string(&settings_path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        Self {
            root: app_data_dir.to_path_buf(),
            settings_path,
            settings: Mutex::new(settings),
            io_lock: Mutex::new(()),
            migration_lock: Mutex::new(()),
            protected: Mutex::new(HashSet::new()),
            recent: Mutex::new(VecDeque::new()),
            last_used: Mutex::new(HashMap::new()),
            lossless_only: Mutex::new(HashSet::new()),
            temp_seq: AtomicU64::new(0),
        }
    }

    fn default_dir(&self, kind: CacheKind) -> PathBuf {
        self.root.join(kind.default_dir_name())
    }

    /// The configured folder, or the default one while the configured drive is unavailable.
    fn active_dir(&self, kind: CacheKind) -> PathBuf {
        let custom = lock(&self.settings).entry(kind).dir.clone();
        if let Some(dir) = custom {
            match fs::create_dir_all(&dir) {
                Ok(()) => return dir,
                Err(e) => tracing::warn!("[Cache] {} unavailable, using default folder: {}", dir.display(), e),
            }
        }
        let dir = self.default_dir(kind);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    /// Active folder first, then every other folder that may still hold cache files.
    fn all_dirs(&self, kind: CacheKind) -> Vec<PathBuf> {
        let mut dirs = vec![self.active_dir(kind)];
        let old = lock(&self.settings).entry(kind).old_dirs.clone();
        for d in std::iter::once(self.default_dir(kind)).chain(old) {
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        }
        dirs
    }

    fn update_settings(&self, edit: impl FnOnce(&mut CacheSettings)) -> Result<(), String> {
        let mut guard = lock(&self.settings);
        let mut next = guard.clone();
        edit(&mut next);
        let json = serde_json::to_string_pretty(&next).map_err(|e| e.to_string())?;
        let tmp = self.settings_path.with_extension("json.tmp");
        fs::write(&tmp, json)
            .and_then(|_| fs::rename(&tmp, &self.settings_path))
            .map_err(|e| format!("無法儲存快取設定：{}", e))?;
        *guard = next;
        Ok(())
    }

    pub fn info(&self, kind: CacheKind) -> CacheInfo {
        let entry = lock(&self.settings).entry(kind).clone();
        let used_bytes = match kind {
            CacheKind::Tidal => self
                .all_dirs(kind)
                .iter()
                .flat_map(|d| list_track_files(d))
                .map(|f| f.len)
                .sum(),
            CacheKind::Spotify => self.all_dirs(kind).iter().map(|d| dir_size(d)).sum(),
        };
        CacheInfo {
            is_default: entry.dir.is_none(),
            dir: entry.dir.unwrap_or_else(|| self.default_dir(kind)).to_string_lossy().into_owned(),
            limit_mb: entry.limit_mb,
            used_bytes,
        }
    }

    pub fn set_limit(&self, kind: CacheKind, limit_mb: u64) -> Result<(), String> {
        let limit_mb = if limit_mb == 0 { 0 } else { limit_mb.max(MIN_LIMIT_MB) };
        self.update_settings(|s| s.entry_mut(kind).limit_mb = limit_mb)?;
        if kind == CacheKind::Tidal {
            self.prune_tidal(0);
        }
        Ok(())
    }

    /// Switches to a dedicated subfolder of `base`, or back to the default folder for `None`.
    pub fn set_dir(&self, kind: CacheKind, base: Option<&Path>) -> Result<(), String> {
        let dir = match base {
            None => None,
            Some(base) => {
                if !base.is_absolute() {
                    return Err("請選擇完整的資料夾路徑".to_string());
                }
                let dir = if base.file_name().and_then(|n| n.to_str()) == Some(kind.custom_dir_name()) {
                    base.to_path_buf()
                } else {
                    base.join(kind.custom_dir_name())
                };
                let nested = [CacheKind::Tidal, CacheKind::Spotify]
                    .iter()
                    .flat_map(|k| self.all_dirs(*k))
                    .any(|d| dir != d && dir.starts_with(&d));
                if nested {
                    return Err("不能選擇快取資料夾裡面的資料夾".to_string());
                }
                let probe = dir.join(".rooplayer_write_test");
                fs::create_dir_all(&dir)
                    .and_then(|_| fs::File::create(&probe))
                    .and_then(|mut f| f.write_all(b"ok"))
                    .map_err(|e| format!("無法寫入這個資料夾：{}", e))?;
                let _ = fs::remove_file(&probe);
                Some(dir)
            }
        };
        self.update_settings(|s| {
            let entry = s.entry_mut(kind);
            if entry.dir == dir {
                return;
            }
            if let Some(prev) = entry.dir.take() {
                if !entry.old_dirs.contains(&prev) {
                    entry.old_dirs.push(prev);
                }
            }
            if let Some(d) = &dir {
                entry.old_dirs.retain(|o| o != d);
            }
            entry.dir = dir;
        })
    }

    fn forget_old_dirs(&self, kind: CacheKind, done: &[PathBuf]) {
        if !done.is_empty() {
            let _ = self.update_settings(|s| s.entry_mut(kind).old_dirs.retain(|d| !done.contains(d)));
        }
    }

    // ---------------------------------------------------------------- TIDAL

    pub fn set_protected(&self, ids: impl IntoIterator<Item = String>) {
        *lock(&self.protected) = ids.into_iter().collect();
    }

    pub fn mark_lossless_only(&self, id: &str) {
        lock(&self.lossless_only).insert(id.to_string());
    }

    fn touch(&self, id: &str, path: &Path) {
        let now = SystemTime::now();
        lock(&self.last_used).insert(id.to_string(), now);
        {
            let mut recent = lock(&self.recent);
            recent.retain(|r| r != id);
            recent.push_front(id.to_string());
            recent.truncate(RECENT_TRACKS);
        }
        let stale = fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .map(|age| age > TOUCH_INTERVAL)
            .unwrap_or(false);
        if stale {
            set_modified(path, now);
        }
    }

    pub fn find_tidal(&self, id: &str, want_hires: bool) -> Option<CachedTrack> {
        let mut found: Vec<(PathBuf, TrackQuality)> = Vec::new();
        for dir in self.all_dirs(CacheKind::Tidal) {
            for name in [format!("{}.flac", id), format!("{}.hires.flac", id)] {
                let path = dir.join(name);
                let valid = fs::metadata(&path)
                    .map(|m| m.is_file() && m.len() > MIN_VALID_TRACK_BYTES)
                    .unwrap_or(false);
                if valid {
                    let quality = read_flac_quality(&path).unwrap_or_default();
                    found.push((path, quality));
                }
            }
        }
        let pick = found.iter().position(|(_, q)| q.is_hires() == want_hires).unwrap_or(0);
        if found.is_empty() {
            return None;
        }
        let (path, quality) = found.swap_remove(pick);
        let satisfied = !want_hires || quality.is_hires() || lock(&self.lossless_only).contains(id);
        self.touch(id, &path);
        Some(CachedTrack { path, quality, satisfied })
    }

    /// Writes a downloaded track, evicting older ones first so the cache stays within its limit.
    /// A track larger than the limit is still stored: playback needs the file.
    pub fn store_tidal(&self, id: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        self.touch(id, Path::new(""));
        self.prune_tidal(bytes.len() as u64);

        let _io = lock(&self.io_lock);
        let dir = self.active_dir(CacheKind::Tidal);
        let seq = self.temp_seq.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!("{}.tmp_{}_{}.flac", id, std::process::id(), seq));
        if let Err(e) = fs::write(&temp, bytes) {
            let _ = fs::remove_file(&temp);
            return Err(format!("寫入快取檔案失敗: {}", e));
        }
        let hires = read_flac_quality(&temp).map(|q| q.is_hires()).unwrap_or(false);
        let target = dir.join(if hires { format!("{}.hires.flac", id) } else { format!("{}.flac", id) });
        if let Err(e) = fs::rename(&temp, &target) {
            let _ = fs::remove_file(&temp);
            // Another request may have stored the same track while this one was downloading.
            let same = fs::metadata(&target).map(|m| m.len() == bytes.len() as u64).unwrap_or(false);
            if !same {
                return Err(format!("覆寫快取檔案失敗: {}", e));
            }
        }
        Ok(target)
    }

    fn protected_ids(&self) -> HashSet<String> {
        let mut ids = lock(&self.protected).clone();
        ids.extend(lock(&self.recent).iter().cloned());
        ids
    }

    /// Deletes least-recently-played tracks until `incoming` more bytes fit within the limit.
    pub fn prune_tidal(&self, incoming: u64) {
        let limit = lock(&self.settings).tidal.limit_mb.saturating_mul(MIB);
        if limit == 0 {
            return;
        }
        let _io = lock(&self.io_lock);
        let mut files: Vec<TrackFile> =
            self.all_dirs(CacheKind::Tidal).iter().flat_map(|d| list_track_files(d)).collect();
        let mut total = files.iter().map(|f| f.len).sum::<u64>().saturating_add(incoming);
        if total <= limit {
            return;
        }
        let keep = self.protected_ids();
        {
            let used = lock(&self.last_used);
            for f in &mut files {
                if let Some(t) = used.get(&f.id) {
                    f.modified = f.modified.max(*t);
                }
            }
        }
        files.sort_by_key(|f| f.modified);
        for f in files.iter().filter(|f| !keep.contains(&f.id)) {
            if total <= limit {
                break;
            }
            match fs::remove_file(&f.path) {
                Ok(()) => total = total.saturating_sub(f.len),
                Err(e) => tracing::warn!("[Cache] cannot delete {}: {}", f.path.display(), e),
            }
        }
    }

    /// True when TIDAL files remain outside the active folder.
    pub fn needs_tidal_migration(&self) -> bool {
        self.all_dirs(CacheKind::Tidal).iter().skip(1).any(|d| !list_track_files(d).is_empty())
            || !lock(&self.settings).tidal.old_dirs.is_empty()
    }

    /// Moves TIDAL files from earlier folders into the active one, most recent first.
    /// Tracks in use stay where they are and are moved the next time the app starts.
    pub fn migrate_tidal(&self) {
        let _one = lock(&self.migration_lock);
        let old_dirs: Vec<PathBuf> = self.all_dirs(CacheKind::Tidal).into_iter().skip(1).collect();
        let mut files: Vec<TrackFile> = old_dirs.iter().flat_map(|d| list_track_files(d)).collect();
        files.sort_by_key(|f| std::cmp::Reverse(f.modified));
        for f in &files {
            // Taken per file so downloads are not blocked during a long move.
            let _io = lock(&self.io_lock);
            if self.protected_ids().contains(&f.id) || !f.path.exists() {
                continue;
            }
            let active = self.active_dir(CacheKind::Tidal);
            if f.path.parent() == Some(active.as_path()) {
                continue;
            }
            if let Err(e) = self.move_track(f, &active) {
                tracing::warn!("[Cache] moving {} failed: {}", f.path.display(), e);
                break;
            }
        }
        let default = self.default_dir(CacheKind::Tidal);
        let active = self.active_dir(CacheKind::Tidal);
        let done: Vec<PathBuf> = old_dirs
            .into_iter()
            .filter(|d| *d != default && *d != active)
            // `read_dir` fails while a drive is unplugged: keep the entry until it is back.
            .filter(|d| fs::read_dir(d).is_ok() && list_track_files(d).is_empty())
            .collect();
        for d in &done {
            let _ = fs::remove_dir(d);
        }
        self.forget_old_dirs(CacheKind::Tidal, &done);
    }

    fn move_track(&self, f: &TrackFile, to_dir: &Path) -> std::io::Result<()> {
        let name = f.path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?;
        let target = to_dir.join(name);
        if fs::metadata(&target).map(|m| m.len() == f.len).unwrap_or(false) {
            return fs::remove_file(&f.path);
        }
        if fs::rename(&f.path, &target).is_ok() {
            return Ok(());
        }
        let seq = self.temp_seq.fetch_add(1, Ordering::Relaxed);
        let temp = to_dir.join(format!("{}.tmp_{}_{}.flac", f.id, std::process::id(), seq));
        let copied = fs::copy(&f.path, &temp).and_then(|n| {
            if n != f.len {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            set_modified(&temp, f.modified);
            fs::rename(&temp, &target)
        });
        if let Err(e) = copied {
            let _ = fs::remove_file(&temp);
            return Err(e);
        }
        fs::remove_file(&f.path)
    }

    // ---------------------------------------------------------------- Spotify

    /// Deletes earlier Spotify cache folders. Call only while soloist.exe is not running.
    pub fn clear_old_spotify_dirs(&self) {
        let dirs = self.all_dirs(CacheKind::Spotify);
        let default = self.default_dir(CacheKind::Spotify);
        let custom_unavailable = lock(&self.settings)
            .spotify
            .dir
            .as_ref()
            .map(|d| *d != dirs[0])
            .unwrap_or(false);
        if custom_unavailable {
            return;
        }
        let mut done = Vec::new();
        for d in dirs.into_iter().skip(1) {
            if fs::read_dir(&d).is_err() {
                continue;
            }
            clear_dir(&d);
            let _ = fs::remove_dir(&d);
            if d != default && !d.exists() {
                done.push(d);
            }
        }
        self.forget_old_dirs(CacheKind::Spotify, &done);
    }

    /// Folder and limit (MB, 0 = unlimited) for soloist.exe. Call only while it is not running.
    /// An existing cache above the limit is emptied; Spotify downloads what it needs again.
    pub fn prepare_spotify(&self) -> (PathBuf, u64) {
        self.clear_old_spotify_dirs();
        let dir = self.active_dir(CacheKind::Spotify);
        let limit_mb = lock(&self.settings).spotify.limit_mb;
        // 10% headroom: soloist's own bookkeeping may sit slightly above the limit.
        if limit_mb > 0 && dir_size(&dir) > limit_mb.saturating_mul(MIB) / 10 * 11 {
            clear_dir(&dir);
        }
        (dir, limit_mb)
    }
}

// -------------------------------------------------------------------- Commands

#[derive(Debug, Clone, Serialize)]
pub struct CacheOverview {
    pub tidal: CacheInfo,
    pub spotify: CacheInfo,
}

fn overview(cache: &MediaCache) -> CacheOverview {
    CacheOverview { tidal: cache.info(CacheKind::Tidal), spotify: cache.info(CacheKind::Spotify) }
}

#[tauri::command]
pub async fn media_cache_get(cache: tauri::State<'_, Arc<MediaCache>>) -> Result<CacheOverview, String> {
    let cache = cache.inner().clone();
    tokio::task::spawn_blocking(move || overview(&cache)).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn media_cache_pick_dir(app: tauri::AppHandle, current: Option<String>) -> Result<Option<String>, String> {
    let picked = super::file_dialog::file_dialog(&app, move |dialog| {
        let mut dialog = dialog.set_title(crate::ui_language::pick("選擇快取資料夾", "Choose the cache folder"));
        if let Some(dir) = current.map(PathBuf::from).filter(|d| d.is_dir()) {
            dialog = dialog.set_directory(dir);
        }
        dialog.pick_folder()
    })
    .await?;
    Ok(picked.map(|f| f.to_string_lossy().into_owned()))
}

#[tauri::command]
pub async fn media_cache_set_dir(
    app: tauri::AppHandle,
    cache: tauri::State<'_, Arc<MediaCache>>,
    spotify: tauri::State<'_, crate::commands::spotify_rx::SpotifyConnectController>,
    kind: CacheKind,
    dir: Option<String>,
) -> Result<CacheOverview, String> {
    let cache = cache.inner().clone();
    let spotify_running = spotify.is_running();
    tokio::task::spawn_blocking(move || {
        cache.set_dir(kind, dir.as_deref().map(Path::new))?;
        match kind {
            CacheKind::Tidal => spawn_tidal_migration(cache.clone(), Some(app)),
            CacheKind::Spotify if !spotify_running => cache.clear_old_spotify_dirs(),
            CacheKind::Spotify => {}
        }
        Ok(overview(&cache))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn media_cache_set_limit(
    cache: tauri::State<'_, Arc<MediaCache>>,
    kind: CacheKind,
    limit_mb: u64,
    protect_ids: Option<Vec<String>>,
) -> Result<CacheOverview, String> {
    let cache = cache.inner().clone();
    tokio::task::spawn_blocking(move || {
        if let Some(ids) = protect_ids {
            cache.set_protected(ids);
        }
        cache.set_limit(kind, limit_mb)?;
        Ok(overview(&cache))
    })
    .await
    .map_err(|e| e.to_string())?
}

pub fn spawn_tidal_migration(cache: Arc<MediaCache>, app: Option<tauri::AppHandle>) {
    std::thread::spawn(move || {
        if !cache.needs_tidal_migration() {
            return;
        }
        cache.migrate_tidal();
        if let Some(app) = app {
            use tauri::Emitter;
            let _ = app.emit("media-cache:updated", overview(&cache));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("roo_media_cache_{}_{}", tag, std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn flac(bits: u32, rate: u32, len: u64) -> Vec<u8> {
        let mut v = vec![0u8; len as usize];
        v[0..4].copy_from_slice(b"fLaC");
        v[7] = 34;
        v[18] = (rate >> 12) as u8;
        v[19] = (rate >> 4) as u8;
        v[20] = ((rate & 0xF) << 4) as u8 | 0x02 | ((bits - 1) >> 4) as u8;
        v[21] = ((bits - 1) << 4) as u8;
        v
    }

    fn put(dir: &Path, name: &str, mb: u64, age_hours: u64) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(name), flac(16, 44_100, mb * MIB)).unwrap();
        set_modified(&dir.join(name), SystemTime::now() - Duration::from_secs(age_hours * 3600));
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        v.sort();
        v
    }

    #[test]
    fn test_defaults_and_settings_survive_restart() {
        let t = TempDir::new("defaults");
        let c = MediaCache::new(&t.0);
        let tidal = c.info(CacheKind::Tidal);
        assert_eq!((tidal.limit_mb, tidal.is_default), (2048, true));
        assert_eq!(PathBuf::from(&tidal.dir), t.0.join("tidal_cache"));
        let spotify = c.info(CacheKind::Spotify);
        assert_eq!((spotify.limit_mb, spotify.is_default), (1024, true));
        assert_eq!(PathBuf::from(&spotify.dir), t.0.join("soloist_cache"));

        c.set_limit(CacheKind::Tidal, 5120).unwrap();
        c.set_dir(CacheKind::Spotify, Some(&t.0.join("other"))).unwrap();
        let c = MediaCache::new(&t.0);
        assert_eq!(c.info(CacheKind::Tidal).limit_mb, 5120);
        assert_eq!(c.info(CacheKind::Spotify).limit_mb, 1024);
        assert_eq!(PathBuf::from(c.info(CacheKind::Spotify).dir), t.0.join("other/rooPlayer_spotify_cache"));
    }

    #[test]
    fn test_nothing_is_deleted_until_a_new_track_is_stored() {
        let t = TempDir::new("lazy");
        let dir = t.0.join("tidal_cache");
        for i in 0..5 {
            put(&dir, &format!("{}.flac", i), 50, 100 - i);
        }
        MediaCache::new(&t.0)
            .update_settings(|s| s.tidal.limit_mb = 100)
            .unwrap();
        let c = MediaCache::new(&t.0);
        assert_eq!(c.info(CacheKind::Tidal).used_bytes, 250 * MIB);
        assert!(c.find_tidal("0", false).is_some());
        assert_eq!(names(&dir).len(), 5);

        c.store_tidal("99", &flac(16, 44_100, 10 * MIB)).unwrap();
        // "0" is the oldest file but was just played; "4" is the newest of the rest.
        assert_eq!(names(&dir), ["0.flac", "99.flac"]);
    }

    #[test]
    fn test_prune_is_lru_and_keeps_protected_and_foreign_files() {
        let t = TempDir::new("lru");
        let dir = t.0.join("tidal_cache");
        put(&dir, "1.flac", 40, 50);
        put(&dir, "2.flac", 40, 40);
        put(&dir, "3.hires.flac", 40, 30);
        put(&dir, "4.flac", 40, 20);
        put(&dir, "My Song.flac", 40, 900);
        put(&dir, "1.backup.flac", 1, 900);
        fs::write(dir.join("notes.txt"), "x").unwrap();
        fs::create_dir_all(dir.join("5.flac")).unwrap();
        let c = MediaCache::new(&t.0);
        c.set_protected(["1".to_string()]);
        c.set_limit(CacheKind::Tidal, 100).unwrap();
        assert_eq!(names(&dir), ["1.backup.flac", "1.flac", "4.flac", "5.flac", "My Song.flac", "notes.txt"]);
    }

    #[test]
    fn test_track_larger_than_limit_is_stored_and_playable() {
        let t = TempDir::new("huge");
        let dir = t.0.join("tidal_cache");
        put(&dir, "1.flac", 60, 10);
        let c = MediaCache::new(&t.0);
        c.set_limit(CacheKind::Tidal, 100).unwrap();
        let p = c.store_tidal("7", &flac(24, 192_000, 130 * MIB)).unwrap();
        assert!(p.exists());
        assert_eq!(names(&dir), ["7.hires.flac"]);
        assert_eq!(c.find_tidal("7", true).unwrap().path, p);
        // Still kept while in use, replaced once other tracks have been played.
        for i in 10..14 {
            c.store_tidal(&i.to_string(), &flac(16, 44_100, MIB)).unwrap();
        }
        assert!(!p.exists());
    }

    #[test]
    fn test_unlimited_never_deletes() {
        let t = TempDir::new("unlimited");
        let dir = t.0.join("tidal_cache");
        put(&dir, "1.flac", 120, 10);
        let c = MediaCache::new(&t.0);
        c.set_limit(CacheKind::Tidal, 0).unwrap();
        c.store_tidal("2", &flac(16, 44_100, MIB)).unwrap();
        assert_eq!(names(&dir), ["1.flac", "2.flac"]);
    }

    #[test]
    fn test_hires_is_not_satisfied_by_16_bit_copy() {
        let t = TempDir::new("hires");
        let c = MediaCache::new(&t.0);
        c.store_tidal("5", &flac(16, 44_100, MIB)).unwrap();
        assert!(c.find_tidal("5", false).unwrap().satisfied);
        assert!(!c.find_tidal("5", true).unwrap().satisfied);

        c.store_tidal("5", &flac(24, 96_000, MIB)).unwrap();
        let hi = c.find_tidal("5", true).unwrap();
        assert!(hi.satisfied);
        assert_eq!(hi.quality, TrackQuality { bit_depth: 24, sample_rate: 96_000 });
        assert_eq!(c.find_tidal("5", false).unwrap().quality.bit_depth, 16);

        // Files cached by earlier versions as `<id>.flac` can already be Hi-Res.
        fs::write(t.0.join("tidal_cache/6.flac"), flac(24, 192_000, MIB)).unwrap();
        assert!(c.find_tidal("6", true).unwrap().satisfied);

        c.store_tidal("8", &flac(16, 44_100, MIB)).unwrap();
        c.mark_lossless_only("8");
        assert!(c.find_tidal("8", true).unwrap().satisfied);
    }

    #[test]
    fn test_changing_folder_moves_only_cache_files() {
        let t = TempDir::new("move");
        let old = t.0.join("tidal_cache");
        put(&old, "1.flac", 1, 50);
        put(&old, "2.flac", 1, 5);
        fs::write(old.join("mine.txt"), "x").unwrap();
        let music = t.0.join("music");
        put(&music, "01.flac", 1, 999);

        let c = MediaCache::new(&t.0);
        c.set_protected(["2".to_string()]);
        c.set_dir(CacheKind::Tidal, Some(&music)).unwrap();
        c.migrate_tidal();
        let new = music.join("rooPlayer_tidal_cache");
        assert_eq!(names(&new), ["1.flac"]);
        assert_eq!(names(&old), ["2.flac", "mine.txt"]);
        // A track that was in use is still found at its old location.
        assert_eq!(c.find_tidal("2", false).unwrap().path, old.join("2.flac"));
        let age = fs::metadata(new.join("1.flac")).unwrap().modified().unwrap().elapsed().unwrap();
        assert!(age > Duration::from_secs(49 * 3600));

        let c = MediaCache::new(&t.0);
        assert!(c.needs_tidal_migration());
        c.migrate_tidal();
        assert_eq!(names(&new), ["1.flac", "2.flac"]);

        c.set_dir(CacheKind::Tidal, None).unwrap();
        c.migrate_tidal();
        assert_eq!(names(&old), ["1.flac", "2.flac", "mine.txt"]);
        assert!(!new.exists());
        assert_eq!(names(&music), ["01.flac"]);
        assert!(lock(&c.settings).tidal.old_dirs.is_empty());
    }

    #[test]
    fn test_limit_counts_files_left_in_old_folder() {
        let t = TempDir::new("union");
        put(&t.0.join("tidal_cache"), "1.flac", 80, 50);
        let c = MediaCache::new(&t.0);
        c.set_dir(CacheKind::Tidal, Some(&t.0.join("d"))).unwrap();
        c.set_limit(CacheKind::Tidal, 100).unwrap();
        c.store_tidal("2", &flac(16, 44_100, 40 * MIB)).unwrap();
        assert!(!t.0.join("tidal_cache/1.flac").exists());
    }

    #[test]
    fn test_unavailable_drive_falls_back_to_default() {
        let t = TempDir::new("offline");
        let c = MediaCache::new(&t.0);
        // A file where the folder should be makes the location unusable, like an unplugged drive.
        fs::write(t.0.join("blocked"), "x").unwrap();
        c.update_settings(|s| s.tidal.dir = Some(t.0.join("blocked/rooPlayer_tidal_cache"))).unwrap();
        let p = c.store_tidal("1", &flac(16, 44_100, MIB)).unwrap();
        assert_eq!(p, t.0.join("tidal_cache/1.flac"));
        c.migrate_tidal();
        assert!(p.exists());
        assert!(c.set_dir(CacheKind::Tidal, Some(&t.0.join("blocked"))).is_err());
    }

    #[test]
    fn test_nested_and_relative_folders_are_rejected() {
        let t = TempDir::new("nested");
        let c = MediaCache::new(&t.0);
        assert!(c.set_dir(CacheKind::Spotify, Some(&t.0.join("soloist_cache/x"))).is_err());
        assert!(c.set_dir(CacheKind::Tidal, Some(&t.0.join("soloist_cache"))).is_err());
        assert!(c.set_dir(CacheKind::Tidal, Some(Path::new("cache"))).is_err());
        assert!(c.info(CacheKind::Tidal).is_default);
    }

    #[test]
    fn test_spotify_cleanup() {
        let t = TempDir::new("spotify");
        let old = t.0.join("soloist_cache");
        fs::create_dir_all(old.join("ab")).unwrap();
        fs::write(old.join("ab/blob"), vec![0u8; (120 * MIB) as usize]).unwrap();
        let c = MediaCache::new(&t.0);
        assert_eq!(c.prepare_spotify(), (old.clone(), 1024));
        assert!(old.join("ab/blob").exists());

        c.set_limit(CacheKind::Spotify, 100).unwrap();
        assert!(old.join("ab/blob").exists());
        c.prepare_spotify();
        assert_eq!(names(&old).len(), 0);

        fs::write(old.join("blob"), "x").unwrap();
        let base = t.0.join("d");
        fs::create_dir_all(&base).unwrap();
        fs::write(base.join("mine.txt"), "x").unwrap();
        c.set_dir(CacheKind::Spotify, Some(&base)).unwrap();
        assert_eq!(c.prepare_spotify(), (base.join("rooPlayer_spotify_cache"), 100));
        assert!(!old.exists());

        c.set_dir(CacheKind::Spotify, None).unwrap();
        c.clear_old_spotify_dirs();
        assert_eq!(names(&base), ["mine.txt"]);
        assert!(lock(&c.settings).spotify.old_dirs.is_empty());
    }

    #[test]
    fn test_stale_temp_files_are_removed() {
        let t = TempDir::new("temp");
        let dir = t.0.join("tidal_cache");
        put(&dir, "1.tmp_9_0.flac", 1, 5);
        put(&dir, "2.tmp_9_1.flac", 1, 0);
        let c = MediaCache::new(&t.0);
        assert_eq!(c.info(CacheKind::Tidal).used_bytes, 0);
        assert_eq!(names(&dir), ["2.tmp_9_1.flac"]);
    }
}
