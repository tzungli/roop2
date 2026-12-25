use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use roo_library::{misplaced_portraits, LibraryDatabase};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, State};
use tokio::sync::Semaphore;

use crate::commands::http::shared_http_client;
use crate::commands::library::LibraryState;
use crate::commands::net_activity::{about, begin_for, Topic};

pub const MAX_PORTRAIT_ENTRIES: usize = 20_000;
pub const TRIM_TO_PORTRAIT_ENTRIES: usize = 19_000;
pub const PORTRAIT_MISS_TTL_SECS: u64 = 7 * 86_400;
const MAX_DOWNLOAD_BYTES: usize = 6 * 1024 * 1024;
const MIN_DOWNLOAD_BYTES: usize = 400;

/// Set in the database once the pictures of earlier versions have been checked.
const CHECKED: (&str, &str) = ("maintenance", "misplaced_portraits_v1");

/// Every artist in the saved answers of TIDAL, by the id of the picture.
fn collect_picture_owners(value: &serde_json::Value, out: &mut HashMap<String, HashSet<String>>) {
    match value {
        serde_json::Value::Array(items) => items.iter().for_each(|v| collect_picture_owners(v, out)),
        serde_json::Value::Object(fields) => {
            let text = |key: &str| fields.get(key).and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            if let (Some(name), Some(picture)) = (text("name"), text("picture")) {
                out.entry(picture.to_lowercase()).or_default().insert(name.to_string());
            }
            fields.values().for_each(|v| collect_picture_owners(v, out));
        }
        _ => {}
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn normalize_artist_cache_key(raw: &str) -> String {
    raw.trim().to_lowercase()
}

pub fn detect_image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < MIN_DOWNLOAD_BYTES || bytes.len() > MAX_DOWNLOAD_BYTES {
        return None;
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("jpg");
    }
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("png");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("gif");
    }
    None
}

/// TIDAL serves every artist picture at 750, while many are refused at 640, the size of album
/// covers. Entries saved by earlier versions hold 640 addresses.
fn fix_tidal_portrait_size(url: &str) -> String {
    if url.contains("://resources.tidal.com/images/") {
        if let Some((base, file)) = url.rsplit_once('/') {
            if file.ends_with(".jpg") {
                return format!("{base}/750x750.jpg");
            }
        }
    }
    url.to_string()
}

pub fn resolve_download_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.starts_with("data:") {
        return None;
    }
    if s.starts_with("http://") || s.starts_with("https://") {
        return Some(fix_tidal_portrait_size(s));
    }
    // TIDAL picture UUID (e.g. "9b185b98-0484-41a2-a921-2226f9ad642b")
    if s.contains('-')
        && !s.contains('/')
        && !s.contains('\\')
        && s.len() >= 16
        && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
    {
        return Some(format!(
            "https://resources.tidal.com/images/{}/750x750.jpg",
            s.replace('-', "/")
        ));
    }
    None
}

fn hash_key_hex24(key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(24);
    for b in digest.iter().take(12) {
        out.push_str(&format!("{:02x}", b));
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PortraitCacheEntry {
    #[serde(default)]
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_file: Option<String>,
    #[serde(default)]
    pub missed_until: u64,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub last_accessed: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortraitEntryDto {
    pub key: String,
    pub url: String,
    pub local_path: Option<String>,
    pub missed_until: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortraitLoadAllResponse {
    pub entries: Vec<PortraitEntryDto>,
    /// Names whose picture was just found to be of somebody else.
    pub misplaced: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PortraitCachedEvent {
    pub key: String,
    pub url: String,
    pub local_path: String,
}

pub struct PortraitCacheState {
    pub index_file: PathBuf,
    pub portraits_dir: PathBuf,
    pub entries: RwLock<HashMap<String, PortraitCacheEntry>>,
    pub in_flight_downloads: Mutex<HashSet<String>>,
    pub download_sem: Semaphore,
    pub dirty: AtomicBool,
    pub flush_scheduled: AtomicBool,
}

impl PortraitCacheState {
    pub fn new(app_data_dir: PathBuf) -> Arc<Self> {
        let index_file = app_data_dir.join("artist_portraits.json");
        let portraits_dir = app_data_dir.join("portraits");
        let _ = fs::create_dir_all(&portraits_dir);

        let initial_entries: HashMap<String, PortraitCacheEntry> =
            if let Ok(raw) = fs::read_to_string(&index_file) {
                serde_json::from_str::<HashMap<String, PortraitCacheEntry>>(&raw).unwrap_or_default()
            } else {
                HashMap::new()
            };

        Arc::new(Self {
            index_file,
            portraits_dir,
            entries: RwLock::new(initial_entries),
            in_flight_downloads: Mutex::new(HashSet::new()),
            download_sem: Semaphore::new(3),
            dirty: AtomicBool::new(false),
            flush_scheduled: AtomicBool::new(false),
        })
    }

    fn resolve_local_path(&self, local_file: Option<&str>) -> Option<String> {
        let fname = local_file?.trim();
        if fname.is_empty() {
            return None;
        }
        let p = self.portraits_dir.join(fname);
        if p.is_file() {
            Some(p.to_string_lossy().into_owned())
        } else {
            None
        }
    }

    fn to_dto(&self, key: &str, entry: &PortraitCacheEntry) -> PortraitEntryDto {
        PortraitEntryDto {
            key: key.to_string(),
            url: entry.url.clone(),
            local_path: self.resolve_local_path(entry.local_file.as_deref()),
            missed_until: entry.missed_until,
        }
    }

    pub fn evict_lru_if_needed(&self, map: &mut HashMap<String, PortraitCacheEntry>) -> Vec<String> {
        if map.len() <= MAX_PORTRAIT_ENTRIES {
            return Vec::new();
        }
        let remove_n = map.len().saturating_sub(TRIM_TO_PORTRAIT_ENTRIES);
        if remove_n == 0 {
            return Vec::new();
        }
        let mut ranked: Vec<(String, u64, u64)> = map
            .iter()
            .map(|(k, v)| (k.clone(), v.last_accessed, v.updated_at))
            .collect();
        ranked.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));

        let mut removed_files = Vec::new();
        for (k, _, _) in ranked.into_iter().take(remove_n) {
            if let Some(removed) = map.remove(&k) {
                if let Some(lf) = removed.local_file {
                    if !lf.is_empty() {
                        removed_files.push(lf);
                    }
                }
            }
        }

        if removed_files.is_empty() {
            return Vec::new();
        }
        let still_referenced: HashSet<String> = map
            .values()
            .filter_map(|v| v.local_file.clone())
            .collect();
        removed_files
            .into_iter()
            .filter(|f| !still_referenced.contains(f))
            .collect()
    }

    fn delete_orphan_files(&self, filenames: Vec<String>) {
        for fname in filenames {
            let clean = PathBuf::from(&fname);
            if let Some(base) = clean.file_name() {
                let target = self.portraits_dir.join(base);
                let _ = fs::remove_file(target);
            }
        }
    }

    /// Earlier versions took the first search hit whatever its name was. Forgets, once, the
    /// pictures that certainly belong to somebody else; they are looked up again when needed.
    fn forget_misplaced(&self, db: &LibraryDatabase, tidal_answers: &Path) -> Vec<String> {
        if !matches!(db.kv_cache_get(CHECKED.0, CHECKED.1), Ok(None)) {
            return Vec::new();
        }
        let mut owners = HashMap::new();
        if let Ok(raw) = fs::read(tidal_answers) {
            // Half a file would hide the evidence for good; try again next time
            let Ok(answers) = serde_json::from_slice::<serde_json::Value>(&raw) else { return Vec::new() };
            collect_picture_owners(&answers, &mut owners);
        }
        let stored: Vec<(String, String)> = match self.entries.read() {
            Ok(guard) => guard.iter().map(|(k, e)| (k.clone(), e.url.clone())).collect(),
            Err(_) => return Vec::new(),
        };
        let misplaced = misplaced_portraits(&stored, &owners, &|name| db.artist_names(name));

        let Ok(mut guard) = self.entries.write() else { return Vec::new() };
        let mut files: Vec<String> = misplaced.iter().filter_map(|k| guard.remove(k)?.local_file).filter(|f| !f.is_empty()).collect();
        files.retain(|f| !guard.values().any(|e| e.local_file.as_ref() == Some(f)));
        drop(guard);
        if !misplaced.is_empty() {
            self.delete_orphan_files(files);
            self.dirty.store(true, Ordering::SeqCst);
            self.flush_if_dirty();
        }
        let _ = db.kv_cache_set(CHECKED.0, CHECKED.1, &misplaced.len().to_string(), now_unix_secs() as i64);
        misplaced
    }

    pub fn flush_if_dirty(&self) {
        if !self.dirty.swap(false, Ordering::SeqCst) {
            return;
        }
        let snapshot = {
            let Ok(guard) = self.entries.read() else {
                return;
            };
            guard.clone()
        };
        if let Some(parent) = self.index_file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json_str) = serde_json::to_string(&snapshot) {
            let tmp_file = self.index_file.with_extension("json.tmp");
            if fs::write(&tmp_file, &json_str).is_ok() {
                if fs::rename(&tmp_file, &self.index_file).is_err() {
                    let _ = fs::write(&self.index_file, &json_str);
                    let _ = fs::remove_file(&tmp_file);
                }
            } else {
                let _ = fs::write(&self.index_file, &json_str);
            }
        }
    }

    pub fn schedule_persist(self: &Arc<Self>) {
        self.dirty.store(true, Ordering::SeqCst);
        if self.flush_scheduled.swap(true, Ordering::SeqCst) {
            return;
        }
        let state_arc = Arc::clone(self);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(900)).await;
            state_arc.flush_scheduled.store(false, Ordering::SeqCst);
            let st_blocking = Arc::clone(&state_arc);
            let _ = tokio::task::spawn_blocking(move || {
                st_blocking.flush_if_dirty();
            })
            .await;
        });
    }

    pub fn spawn_download_thumbnail(
        self: &Arc<Self>,
        app: Option<AppHandle>,
        key: String,
        raw_url: String,
    ) {
        let Some(download_url) = resolve_download_url(&raw_url) else {
            return;
        };
        {
            let Ok(guard) = self.entries.read() else {
                return;
            };
            if let Some(existing) = guard.get(&key) {
                if self.resolve_local_path(existing.local_file.as_deref()).is_some()
                    && existing.url == raw_url
                {
                    return;
                }
            }
        }
        {
            let Ok(mut inf) = self.in_flight_downloads.lock() else {
                return;
            };
            if !inf.insert(key.clone()) {
                return;
            }
        }

        let state_arc = Arc::clone(self);
        tokio::spawn(about(Topic::Portraits, async move {
            let _permit = state_arc.download_sem.acquire().await;
            let _online = begin_for(&download_url);
            let client = shared_http_client();
            let mut req = client
                .get(&download_url)
                .timeout(Duration::from_secs(8));
            if download_url.contains("music.126.net") || download_url.contains("music.163.com") {
                req = req.header("Referer", "https://music.163.com/");
            }

            let saved_local: Option<(String, String)> = match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    if let Ok(bytes) = resp.bytes().await {
                        if let Some(ext) = detect_image_ext(&bytes) {
                            let fname = format!("{}.{}", hash_key_hex24(&key), ext);
                            let dest = state_arc.portraits_dir.join(&fname);
                            let tmp = state_arc.portraits_dir.join(format!("{}.tmp", hash_key_hex24(&key)));
                            let _ = fs::create_dir_all(&state_arc.portraits_dir);
                            let ok = if fs::write(&tmp, &bytes).is_ok() {
                                if fs::rename(&tmp, &dest).is_err() {
                                    let w = fs::write(&dest, &bytes).is_ok();
                                    let _ = fs::remove_file(&tmp);
                                    w
                                } else {
                                    true
                                }
                            } else {
                                false
                            };
                            if ok {
                                Some((fname, dest.to_string_lossy().into_owned()))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            };

            if let Some((fname, full_path)) = saved_local {
                let now = now_unix_secs();
                let mut emit_url = raw_url.clone();
                if let Ok(mut guard) = state_arc.entries.write() {
                    if let Some(entry) = guard.get_mut(&key) {
                        if entry.url == raw_url || entry.url.is_empty() {
                            entry.local_file = Some(fname);
                            entry.updated_at = now;
                            if entry.url.is_empty() {
                                entry.url = raw_url.clone();
                            }
                            emit_url = entry.url.clone();
                        }
                    }
                }
                state_arc.schedule_persist();
                if let Some(ref handle) = app {
                    let _ = handle.emit(
                        "portrait:cached",
                        PortraitCachedEvent {
                            key: key.clone(),
                            url: emit_url,
                            local_path: full_path,
                        },
                    );
                }
            }

            if let Ok(mut inf) = state_arc.in_flight_downloads.lock() {
                inf.remove(&key);
            }
        }));
    }
}

#[tauri::command]
pub async fn portrait_cache_load_all(
    state: State<'_, Arc<PortraitCacheState>>,
    library: State<'_, LibraryState>,
) -> Result<PortraitLoadAllResponse, String> {
    let misplaced = {
        let (cache, db) = (Arc::clone(&state), library.db.clone());
        let answers = cache.index_file.with_file_name("tidal-api-cache.json");
        tokio::task::spawn_blocking(move || cache.forget_misplaced(&db, &answers)).await.unwrap_or_default()
    };
    let now = now_unix_secs();
    let mut cleared_missing = false;
    let mut out = Vec::new();

    {
        let mut guard = state.entries.write().map_err(|e| e.to_string())?;
        let keys: Vec<String> = guard.keys().cloned().collect();
        for k in keys {
            if let Some(entry) = guard.get_mut(&k) {
                if let Some(ref lf) = entry.local_file {
                    if state.resolve_local_path(Some(lf)).is_none() {
                        entry.local_file = None;
                        cleared_missing = true;
                    }
                }
                if entry.url.is_empty() && entry.missed_until <= now {
                    guard.remove(&k);
                    cleared_missing = true;
                    continue;
                }
                out.push(state.to_dto(&k, entry));
            }
        }
    }

    if cleared_missing {
        state.schedule_persist();
    }

    Ok(PortraitLoadAllResponse { entries: out, misplaced })
}

#[tauri::command]
pub async fn portrait_cache_save(
    app: AppHandle,
    state: State<'_, Arc<PortraitCacheState>>,
    artist_name: String,
    url: String,
    skip_download: Option<bool>,
) -> Result<Option<PortraitEntryDto>, String> {
    let key = normalize_artist_cache_key(&artist_name);
    let trimmed_url = url.trim().to_string();
    if key.is_empty() || trimmed_url.is_empty() {
        return Ok(None);
    }

    let now = now_unix_secs();
    let need_download: bool;
    let dto: PortraitEntryDto;
    let orphans: Vec<String>;

    {
        let mut guard = state.entries.write().map_err(|e| e.to_string())?;
        let existing_local = guard.get(&key).and_then(|e| {
            if e.url == trimmed_url {
                state.resolve_local_path(e.local_file.as_deref()).and(e.local_file.clone())
            } else {
                None
            }
        });

        let entry = PortraitCacheEntry {
            url: trimmed_url.clone(),
            local_file: existing_local.clone(),
            missed_until: 0,
            updated_at: now,
            last_accessed: now,
        };
        need_download = existing_local.is_none() && !skip_download.unwrap_or(false);
        dto = state.to_dto(&key, &entry);
        guard.insert(key.clone(), entry);
        orphans = state.evict_lru_if_needed(&mut guard);
    }

    if !orphans.is_empty() {
        state.delete_orphan_files(orphans);
    }
    state.schedule_persist();

    if need_download {
        state.spawn_download_thumbnail(Some(app), key, trimmed_url);
    }

    Ok(Some(dto))
}

#[tauri::command]
pub async fn portrait_cache_mark_miss(
    state: State<'_, Arc<PortraitCacheState>>,
    artist_name: String,
) -> Result<(), String> {
    let key = normalize_artist_cache_key(&artist_name);
    if key.is_empty() {
        return Ok(());
    }
    let now = now_unix_secs();
    let orphans: Vec<String>;

    {
        let mut guard = state.entries.write().map_err(|e| e.to_string())?;
        if let Some(existing) = guard.get(&key) {
            if !existing.url.is_empty() {
                return Ok(());
            }
        }
        guard.insert(
            key,
            PortraitCacheEntry {
                url: String::new(),
                local_file: None,
                missed_until: now + PORTRAIT_MISS_TTL_SECS,
                updated_at: now,
                last_accessed: now,
            },
        );
        orphans = state.evict_lru_if_needed(&mut guard);
    }

    if !orphans.is_empty() {
        state.delete_orphan_files(orphans);
    }
    state.schedule_persist();
    Ok(())
}

#[tauri::command]
pub async fn portrait_cache_touch_many(
    app: AppHandle,
    state: State<'_, Arc<PortraitCacheState>>,
    keys: Vec<String>,
    ensure_local: Option<bool>,
) -> Result<(), String> {
    if keys.is_empty() {
        return Ok(());
    }
    let now = now_unix_secs();
    let mut touched = false;
    let mut to_download: Vec<(String, String)> = Vec::new();
    let want_dl = ensure_local.unwrap_or(false);

    {
        let mut guard = state.entries.write().map_err(|e| e.to_string())?;
        for raw in keys {
            let k = normalize_artist_cache_key(&raw);
            if k.is_empty() {
                continue;
            }
            if let Some(entry) = guard.get_mut(&k) {
                entry.last_accessed = now;
                touched = true;
                if want_dl && to_download.len() < 8 && !entry.url.is_empty() {
                    if state.resolve_local_path(entry.local_file.as_deref()).is_none() {
                        to_download.push((k, entry.url.clone()));
                    }
                }
            }
        }
    }

    if touched {
        state.schedule_persist();
    }
    for (k, u) in to_download {
        state.spawn_download_thumbnail(Some(app.clone()), k, u);
    }
    Ok(())
}

#[tauri::command]
pub async fn portrait_cache_migrate_legacy(
    state: State<'_, Arc<PortraitCacheState>>,
    items: Vec<(String, String)>,
    misses: Vec<(String, u64)>,
) -> Result<usize, String> {
    let now = now_unix_secs();
    let mut added = 0usize;
    let orphans: Vec<String>;

    {
        let mut guard = state.entries.write().map_err(|e| e.to_string())?;
        for (raw_key, raw_url) in items {
            let k = normalize_artist_cache_key(&raw_key);
            let u = raw_url.trim().to_string();
            if k.is_empty() || u.is_empty() {
                continue;
            }
            let should_insert = match guard.get(&k) {
                None => true,
                Some(ex) => ex.url.is_empty(),
            };
            if should_insert {
                guard.insert(
                    k,
                    PortraitCacheEntry {
                        url: u,
                        local_file: None,
                        missed_until: 0,
                        updated_at: now,
                        last_accessed: now,
                    },
                );
                added += 1;
            }
        }
        for (raw_key, until_ms) in misses {
            let k = normalize_artist_cache_key(&raw_key);
            let until_secs = until_ms / 1000;
            if k.is_empty() || until_secs <= now || guard.contains_key(&k) {
                continue;
            }
            guard.insert(
                k,
                PortraitCacheEntry {
                    url: String::new(),
                    local_file: None,
                    missed_until: until_secs,
                    updated_at: now,
                    last_accessed: now,
                },
            );
            added += 1;
        }
        orphans = state.evict_lru_if_needed(&mut guard);
    }

    if !orphans.is_empty() {
        state.delete_orphan_files(orphans);
    }
    if added > 0 {
        state.schedule_persist();
    }
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cache_dir(suffix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rooplayer_portrait_test_{}_{}", std::process::id(), suffix));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_image_magic_detection_and_url_resolution() {
        let mut jpg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        jpg.resize(500, 0x11);
        assert_eq!(detect_image_ext(&jpg), Some("jpg"));

        let mut png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        png.resize(500, 0x22);
        assert_eq!(detect_image_ext(&png), Some("png"));

        let mut html = b"<!DOCTYPE html><html>not found</html>".to_vec();
        html.resize(600, b' ');
        assert_eq!(detect_image_ext(&html), None);

        assert_eq!(
            resolve_download_url("9b185b98-0484-41a2-a921-2226f9ad642b").as_deref(),
            Some("https://resources.tidal.com/images/9b185b98/0484/41a2/a921/2226f9ad642b/750x750.jpg")
        );
        // Saved by an earlier version at a size TIDAL refuses for many artists
        assert_eq!(
            resolve_download_url("https://resources.tidal.com/images/cc6617e6/5dee/475e/8cf8/58b45efa7a84/640x640.jpg").as_deref(),
            Some("https://resources.tidal.com/images/cc6617e6/5dee/475e/8cf8/58b45efa7a84/750x750.jpg")
        );
        assert_eq!(
            resolve_download_url("https://example.com/a.jpg").as_deref(),
            Some("https://example.com/a.jpg")
        );
        assert_eq!(resolve_download_url("data:image/png;base64,abc"), None);
    }

    #[test]
    fn test_lru_eviction_and_orphan_file_cleanup() {
        let dir = temp_cache_dir("lru");
        let st = PortraitCacheState::new(dir.clone());
        let mut map = HashMap::new();

        for i in 0..=MAX_PORTRAIT_ENTRIES {
            let fname = format!("img_{}.jpg", i);
            let p = st.portraits_dir.join(&fname);
            fs::write(&p, b"fake").unwrap();
            map.insert(
                format!("artist_{}", i),
                PortraitCacheEntry {
                    url: format!("https://example.com/{}.jpg", i),
                    local_file: Some(fname),
                    missed_until: 0,
                    updated_at: i as u64,
                    last_accessed: (i + 1) as u64,
                },
            );
        }

        let orphans = st.evict_lru_if_needed(&mut map);
        assert_eq!(map.len(), TRIM_TO_PORTRAIT_ENTRIES);
        assert!(!map.contains_key("artist_0"));
        assert!(map.contains_key(&format!("artist_{}", MAX_PORTRAIT_ENTRIES)));
        assert_eq!(orphans.len(), MAX_PORTRAIT_ENTRIES + 1 - TRIM_TO_PORTRAIT_ENTRIES);

        st.delete_orphan_files(orphans);
        assert!(!st.portraits_dir.join("img_0.jpg").exists());
        assert!(st.portraits_dir.join(format!("img_{}.jpg", MAX_PORTRAIT_ENTRIES)).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_pictures_of_somebody_else_are_forgotten_once() {
        let dir = temp_cache_dir("misplaced");
        let db = LibraryDatabase::open(&dir.join("library.db")).unwrap();
        let answers = dir.join("tidal-api-cache.json");
        let st = PortraitCacheState::new(dir.clone());
        let add = |name: &str, url: &str, file: &str| {
            fs::write(st.portraits_dir.join(file), b"x").unwrap();
            let entry = PortraitCacheEntry { url: url.to_string(), local_file: Some(file.to_string()), ..Default::default() };
            st.entries.write().unwrap().insert(name.to_string(), entry);
        };
        add("大塚 愛", "https://resources.tidal.com/images/aa/1/750x750.jpg", "a.jpg");
        add("羅大佑", "aa-1", "b.jpg");
        add("somebody", "https://example.com/s.jpg", "c.jpg");

        // An unreadable file is no reason to call the pictures checked
        fs::write(&answers, "{\"k\": {").unwrap();
        assert!(st.forget_misplaced(&db, &answers).is_empty());

        fs::write(&answers, r#"{"k":{"data":{"artists":{"items":[{"id":1,"name":"羅大佑","picture":"AA-1"}]}}}}"#).unwrap();
        assert_eq!(st.forget_misplaced(&db, &answers), ["大塚 愛"]);
        assert!(!st.portraits_dir.join("a.jpg").exists());
        assert!(st.portraits_dir.join("b.jpg").exists() && st.portraits_dir.join("c.jpg").exists());
        let mut left: Vec<String> = PortraitCacheState::new(dir.clone()).entries.read().unwrap().keys().cloned().collect();
        left.sort();
        assert_eq!(left, ["somebody", "羅大佑"]);

        add("大塚 愛", "aa-1", "a.jpg");
        assert!(st.forget_misplaced(&db, &answers).is_empty());
        drop(db);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_flush_and_reload_persists_json_index() {
        let dir = temp_cache_dir("flush");
        {
            let st = PortraitCacheState::new(dir.clone());
            let fname = "sample.jpg".to_string();
            fs::write(st.portraits_dir.join(&fname), b"jpegbytes").unwrap();
            {
                let mut g = st.entries.write().unwrap();
                g.insert(
                    "carole king".to_string(),
                    PortraitCacheEntry {
                        url: "https://example.com/ck.jpg".to_string(),
                        local_file: Some(fname),
                        missed_until: 0,
                        updated_at: 100,
                        last_accessed: 200,
                    },
                );
            }
            st.dirty.store(true, Ordering::SeqCst);
            st.flush_if_dirty();
        }

        let st2 = PortraitCacheState::new(dir.clone());
        let g2 = st2.entries.read().unwrap();
        let entry = g2.get("carole king").expect("persisted entry");
        assert_eq!(entry.url, "https://example.com/ck.jpg");
        assert!(st2.resolve_local_path(entry.local_file.as_deref()).is_some());

        drop(g2);
        let _ = fs::remove_dir_all(&dir);
    }
}
