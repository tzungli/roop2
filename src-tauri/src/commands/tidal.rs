use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tokio::sync::{Semaphore, SemaphorePermit};
use anyhow::Result;
use crate::commands::media_cache::{read_flac_quality, CachedTrack, MediaCache, TrackQuality};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedTidalEntry {
    pub ts_secs: u64,
    pub data: serde_json::Value,
}

#[derive(Clone)]
pub struct TidalState {
    pub cache_file: PathBuf,
    pub api_cache_file: PathBuf,
    pub http_client: reqwest::Client,
    pub auth_data: Arc<RwLock<Option<serde_json::Value>>>,
    pub api_cache: Arc<RwLock<HashMap<String, CachedTidalEntry>>>,
    pub api_cache_dirty: Arc<AtomicBool>,
    pub api_cache_flush_scheduled: Arc<AtomicBool>,
    /// False only while the background loader started by `start_api_cache_load` is still running.
    api_cache_loaded: Arc<AtomicBool>,
    /// Set when user-specific entries are invalidated before the loader has merged the saved file.
    api_cache_user_invalidated: Arc<AtomicBool>,
    api_cache_flush_lock: Arc<Mutex<()>>,
    pub api_semaphore: Arc<Semaphore>,
    pub playback_semaphore: Arc<Semaphore>,
    pub api_rate_limit: Arc<Mutex<RateLimitWindow>>,
    pub playback_rate_limit: Arc<Mutex<RateLimitWindow>>,
    /// When the next metadata request may leave.
    pub next_api_slot: Arc<Mutex<Instant>>,
    pub active_queries: Arc<AtomicUsize>,
    pub media_cache: Arc<MediaCache>,
}

struct TidalQueryGuard<'a> {
    app: &'a AppHandle,
    counter: &'a Arc<AtomicUsize>,
}

impl<'a> TidalQueryGuard<'a> {
    fn enter(app: &'a AppHandle, counter: &'a Arc<AtomicUsize>) -> Self {
        let count = counter.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = app.emit(
            "tidal:queryState",
            serde_json::json!({ "active": true, "count": count }),
        );
        Self { app, counter }
    }
}

impl<'a> Drop for TidalQueryGuard<'a> {
    fn drop(&mut self) {
        let prev = self.counter.fetch_sub(1, Ordering::SeqCst);
        let count = prev.saturating_sub(1);
        let _ = self.app.emit(
            "tidal:queryState",
            serde_json::json!({ "active": count > 0, "count": count }),
        );
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl TidalState {
    pub fn new(cache_dir: PathBuf) -> Self {
        let cache_file = cache_dir.join("tidal-auth.json");
        let api_cache_file = cache_dir.join("tidal-api-cache.json");
        let initial_auth = if let Ok(data) = fs::read_to_string(&cache_file) {
            serde_json::from_str(&data).ok()
        } else {
            None
        };
        let mut default_headers = reqwest::header::HeaderMap::new();
        default_headers.insert(
            reqwest::header::ORIGIN,
            reqwest::header::HeaderValue::from_static("https://listen.tidal.com"),
        );
        default_headers.insert(
            reqwest::header::REFERER,
            reqwest::header::HeaderValue::from_static("https://listen.tidal.com/"),
        );
        default_headers.insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static("application/json, text/plain, */*"),
        );
        default_headers.insert(
            reqwest::header::ACCEPT_LANGUAGE,
            reqwest::header::HeaderValue::from_static("zh-TW,zh;q=0.9,en-US;q=0.8,en;q=0.7"),
        );
        default_headers.insert(
            reqwest::header::HeaderName::from_static("sec-fetch-dest"),
            reqwest::header::HeaderValue::from_static("empty"),
        );
        default_headers.insert(
            reqwest::header::HeaderName::from_static("sec-fetch-mode"),
            reqwest::header::HeaderValue::from_static("cors"),
        );
        default_headers.insert(
            reqwest::header::HeaderName::from_static("sec-fetch-site"),
            reqwest::header::HeaderValue::from_static("same-site"),
        );
        let media_cache = Arc::new(MediaCache::new(&cache_dir));
        Self {
            media_cache,
            cache_file,
            api_cache_file,
            http_client: reqwest::Client::builder()
                .user_agent(tidal_http_user_agent())
                .default_headers(default_headers)
                .local_address(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED))
                .connect_timeout(Duration::from_secs(6))
                .timeout(Duration::from_secs(12))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            auth_data: Arc::new(RwLock::new(initial_auth.inspect(hide_tokens))),
            api_cache: Arc::new(RwLock::new(HashMap::new())),
            api_cache_dirty: Arc::new(AtomicBool::new(false)),
            api_cache_flush_scheduled: Arc::new(AtomicBool::new(false)),
            api_cache_loaded: Arc::new(AtomicBool::new(true)),
            api_cache_user_invalidated: Arc::new(AtomicBool::new(false)),
            api_cache_flush_lock: Arc::new(Mutex::new(())),
            api_semaphore: Arc::new(Semaphore::new(3)),
            playback_semaphore: Arc::new(Semaphore::new(4)),
            api_rate_limit: Arc::new(Mutex::new(RateLimitWindow::default())),
            playback_rate_limit: Arc::new(Mutex::new(RateLimitWindow::default())),
            next_api_slot: Arc::new(Mutex::new(Instant::now())),
            active_queries: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Loads the saved API cache on a background thread so it never delays the main window.
    pub fn start_api_cache_load(&self) {
        self.api_cache_loaded.store(false, Ordering::SeqCst);
        let this = self.clone();
        std::thread::spawn(move || this.load_api_cache_from_disk());
    }

    fn load_api_cache_from_disk(&self) {
        let saved: HashMap<String, CachedTidalEntry> = fs::read(&self.api_cache_file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let now = now_unix_secs();
        let mut trimmed = false;
        if let Ok(mut guard) = self.api_cache.write() {
            let user_invalidated = self.api_cache_user_invalidated.load(Ordering::SeqCst);
            for (key, mut entry) in saved {
                if now.saturating_sub(entry.ts_secs) >= Self::cache_retention_secs(&key)
                    || (user_invalidated && Self::is_user_cache_key(&key))
                {
                    trimmed = true;
                    continue;
                }
                trimmed |= Self::strip_unused_response_fields(&key, &mut entry.data);
                // Responses fetched while the file was loading are newer than the saved ones
                guard.entry(key).or_insert(entry);
            }
        }
        self.api_cache_loaded.store(true, Ordering::SeqCst);
        if trimmed {
            self.api_cache_dirty.store(true, Ordering::SeqCst);
        }
        self.flush_api_cache_if_dirty();
    }

    /// Waits briefly for the background loader so early requests can still use saved responses.
    async fn wait_api_cache_loaded(&self) {
        for _ in 0..150 {
            if self.api_cache_loaded.load(Ordering::SeqCst) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn is_search_url(key: &str) -> bool {
        key.split('?').next().unwrap_or("").ends_with("/search")
    }

    fn is_user_cache_key(key: &str) -> bool {
        key.contains("/users/") || key.contains("/favorites/") || key.contains("/playlists/")
    }

    /// How long an entry stays on disk and in memory. Entries other than searches are kept
    /// beyond their TTL as a fallback while TIDAL cannot be reached.
    fn cache_retention_secs(key: &str) -> u64 {
        if Self::is_search_url(key) {
            86400
        } else {
            14 * 86400
        }
    }

    /// `topHits` repeats entries of the other search sections, makes up most of a search response
    /// and is never read by rooPlayer.
    fn strip_unused_response_fields(url: &str, data: &mut serde_json::Value) -> bool {
        Self::is_search_url(url)
            && data
                .as_object_mut()
                .map(|obj| obj.remove("topHits").is_some())
                .unwrap_or(false)
    }

    pub fn cache_ttl_secs(endpoint: &str) -> u64 {
        if endpoint.starts_with("/sessions") || endpoint.contains("playbackinfo") {
            return 0;
        }
        if endpoint.starts_with("/albums/") || endpoint.starts_with("/artists/") {
            return 14 * 86400; // 14 days for album/artist metadata, covers, portraits, discographies & reviews
        }
        if endpoint.contains("/favorites/") || endpoint.contains("/users/") {
            return 1800; // 30 minutes for user collection (auto-invalidated on writes)
        }
        24 * 3600 // 24 hours for search, curated Hi-Res picks, official playlists, home modules
    }

    pub fn get_cached_api(&self, key: &str, ttl_secs: u64) -> Option<serde_json::Value> {
        if ttl_secs == 0 {
            return None;
        }
        let now = now_unix_secs();
        let guard = self.api_cache.read().ok()?;
        let entry = guard.get(key)?;
        if now.saturating_sub(entry.ts_secs) <= ttl_secs {
            Some(entry.data.clone())
        } else {
            None
        }
    }

    /// Stale-on-error fallback: returns any previously cached response even if expired,
    /// protecting the UI during temporary offline or HTTP 429/503 windows.
    pub fn get_stale_cached_api(&self, key: &str) -> Option<serde_json::Value> {
        let guard = self.api_cache.read().ok()?;
        guard.get(key).map(|entry| entry.data.clone())
    }

    pub fn flush_api_cache_if_dirty(&self) {
        let Ok(_flush_guard) = self.api_cache_flush_lock.lock() else { return };
        // Writing before the saved file has been merged would discard it; the loader flushes when it is done
        if !self.api_cache_loaded.load(Ordering::SeqCst) {
            return;
        }
        if !self.api_cache_dirty.swap(false, Ordering::SeqCst) {
            return;
        }
        let now = now_unix_secs();
        if let Ok(mut guard) = self.api_cache.write() {
            guard.retain(|k, v| now.saturating_sub(v.ts_secs) < Self::cache_retention_secs(k));
        }
        let serialized = {
            let Ok(guard) = self.api_cache.read() else { return };
            serde_json::to_vec(&*guard)
        };
        let Ok(bytes) = serialized else { return };
        if let Some(parent) = self.api_cache_file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp_file = self.api_cache_file.with_extension("json.tmp");
        let saved = fs::write(&tmp_file, bytes).and_then(|_| fs::rename(&tmp_file, &self.api_cache_file));
        if let Err(e) = saved {
            tracing::warn!("[TIDAL] Failed to save API cache: {}", e);
            self.api_cache_dirty.store(true, Ordering::SeqCst);
        }
    }

    pub fn put_cached_api(&self, key: String, data: serde_json::Value) {
        let now = now_unix_secs();
        {
            let Ok(mut guard) = self.api_cache.write() else { return };
            guard.insert(key, CachedTidalEntry { ts_secs: now, data });
            if guard.len() > 1500 {
                let mut pairs: Vec<(String, u64)> =
                    guard.iter().map(|(k, v)| (k.clone(), v.ts_secs)).collect();
                pairs.sort_by_key(|(_, ts)| *ts);
                let remove_count = guard.len().saturating_sub(1250);
                for (k, _) in pairs.into_iter().take(remove_count) {
                    guard.remove(&k);
                }
            }
        }
        self.api_cache_dirty.store(true, Ordering::SeqCst);
        if self
            .api_cache_flush_scheduled
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let this = self.clone();
                handle.spawn(async move {
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    this.api_cache_flush_scheduled.store(false, Ordering::SeqCst);
                    let flush_state = this.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        flush_state.flush_api_cache_if_dirty();
                    })
                    .await;
                });
            } else {
                self.api_cache_flush_scheduled.store(false, Ordering::SeqCst);
                self.flush_api_cache_if_dirty();
            }
        }
    }

    pub fn invalidate_user_cache(&self) {
        if let Ok(mut guard) = self.api_cache.write() {
            if !self.api_cache_loaded.load(Ordering::SeqCst) {
                self.api_cache_user_invalidated.store(true, Ordering::SeqCst);
            }
            guard.retain(|k, _| !Self::is_user_cache_key(k));
        }
    }

    pub fn is_priority_endpoint(endpoint: &str) -> bool {
        endpoint.contains("playbackinfopostpaywall") || endpoint.starts_with("/sessions")
    }

    fn rate_limit(&self, is_priority: bool) -> &Mutex<RateLimitWindow> {
        if is_priority {
            &self.playback_rate_limit
        } else {
            &self.api_rate_limit
        }
    }

    /// Whether TIDAL pages and metadata are paused.
    pub fn is_cooling_down(&self) -> bool {
        !self.api_rate_limit.lock().unwrap().remaining().is_zero()
    }

    /// Waits for a turn to send one request. While TIDAL wants to be left alone for longer than
    /// `patience`, nothing is sent and the remaining time is returned.
    async fn wait_for_turn(&self, is_priority: bool, patience: Duration) -> Result<SemaphorePermit<'_>, Duration> {
        let started = Instant::now();
        let semaphore = if is_priority { &self.playback_semaphore } else { &self.api_semaphore };
        loop {
            let left = self.rate_limit(is_priority).lock().unwrap().remaining();
            if !left.is_zero() {
                if started.elapsed() + left > patience {
                    return Err(left);
                }
                tokio::time::sleep(left).await;
            }
            // The semaphores are never closed
            let permit = semaphore.acquire().await.map_err(|_| Duration::ZERO)?;
            if !is_priority {
                let slot = {
                    let mut next = self.next_api_slot.lock().unwrap();
                    let slot = (*next).max(Instant::now());
                    *next = slot + API_REQUEST_GAP;
                    slot
                };
                tokio::time::sleep_until(slot.into()).await;
            }
            if self.rate_limit(is_priority).lock().unwrap().remaining().is_zero() {
                return Ok(permit);
            }
        }
    }

    /// Remembers a refusal and returns how long to leave TIDAL alone.
    fn note_refusal(&self, is_priority: bool, headers: &reqwest::header::HeaderMap) -> Duration {
        let longest = Duration::from_secs(if is_priority { 15 } else { 60 });
        self.rate_limit(is_priority).lock().unwrap().refused(retry_after(headers), longest)
    }

    fn note_answer(&self, is_priority: bool) {
        self.rate_limit(is_priority).lock().unwrap().answered();
    }

    pub fn has_auth_token(&self) -> Option<(String, String)> {
        let guard = self.auth_data.read().ok()?;
        let auth = guard.as_ref()?;
        let tok = auth.get("accessToken").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if tok.is_empty() {
            return None;
        }
        let cc = auth
            .get("countryCode")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("TW")
            .to_string();
        Some((tok, cc))
    }

    pub fn extract_replaygain_meta(v: &serde_json::Value) -> TidalReplayGainMeta {
        let pick_f64 = |keys: &[&str]| -> Option<f64> {
            for k in keys {
                if let Some(raw) = v.get(*k) {
                    let parsed = raw
                        .as_f64()
                        .or_else(|| raw.as_i64().map(|n| n as f64))
                        .or_else(|| raw.as_str().and_then(|s| s.trim().parse::<f64>().ok()));
                    if let Some(num) = parsed {
                        if num.is_finite() {
                            return Some(num);
                        }
                    }
                }
            }
            None
        };
        let pick_peak = |keys: &[&str]| -> Option<f64> {
            pick_f64(keys).filter(|p| *p > 0.0)
        };
        TidalReplayGainMeta {
            track_gain: pick_f64(&["trackReplayGain", "replayGain"]),
            track_peak: pick_peak(&["trackPeakAmplitude", "peak"]),
            album_gain: pick_f64(&["albumReplayGain"]),
            album_peak: pick_peak(&["albumPeakAmplitude"]),
        }
    }

    pub fn is_rg_checked_cached(&self, cache_key: &str) -> bool {
        let full_key = format!("__rg_checked__:{}", cache_key);
        self.get_cached_api(&full_key, 14 * 86400).is_some()
    }

    pub fn mark_rg_checked(&self, cache_key: &str) {
        let full_key = format!("__rg_checked__:{}", cache_key);
        self.put_cached_api(full_key, serde_json::json!(true));
    }

    /// Background-safe non-priority HTTP GET against TIDAL API. Never competes with playback semaphore.
    pub async fn bg_fetch_json(&self, url: &str, cache_ttl_secs: u64) -> Result<serde_json::Value, TidalBgApiError> {
        if cache_ttl_secs > 0 {
            self.wait_api_cache_loaded().await;
            if let Some(cached) = self.get_cached_api(url, cache_ttl_secs) {
                return Ok(cached);
            }
        }
        let (token, _) = self.has_auth_token().ok_or(TidalBgApiError::AuthExpired)?;
        let _permit = self.wait_for_turn(false, API_PATIENCE).await.map_err(TidalBgApiError::RateLimited)?;

        let resp = self
            .http_client
            .get(url)
            .header("Authorization", format!("Bearer {}", token))
            .send()
            .await
            .map_err(|_| TidalBgApiError::Transient)?;

        let status = resp.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(TidalBgApiError::AuthExpired);
        }
        if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
            return Err(TidalBgApiError::NotFound);
        }
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            return Err(TidalBgApiError::RateLimited(self.note_refusal(false, resp.headers())));
        }
        self.note_answer(false);
        if !status.is_success() {
            return Err(TidalBgApiError::Transient);
        }

        let mut json_val: serde_json::Value = resp
            .json()
            .await
            .map_err(|_| TidalBgApiError::Transient)?;
        Self::strip_unused_response_fields(url, &mut json_val);
        if cache_ttl_secs > 0 {
            self.put_cached_api(url.to_string(), json_val.clone());
        }
        Ok(json_val)
    }

    pub async fn bg_fetch_album_items_rg(
        &self,
        album_id: &str,
    ) -> Result<HashMap<String, TidalReplayGainMeta>, TidalBgApiError> {
        let (_, cc) = self.has_auth_token().ok_or(TidalBgApiError::AuthExpired)?;
        let clean_alb = album_id.trim().trim_start_matches("tidal_album_").trim_start_matches("tidal_");
        if clean_alb.is_empty() {
            return Ok(HashMap::new());
        }

        let mut out = HashMap::new();
        let mut offset = 0usize;
        for _page in 0..5 {
            let url = format!(
                "https://api.tidal.com/v1/albums/{}/items?countryCode={}&limit=100&offset={}",
                clean_alb, cc, offset
            );
            let json = self.bg_fetch_json(&url, 14 * 86400).await?;
            let Some(items) = json.get("items").and_then(|v| v.as_array()) else {
                break;
            };
            let total = json
                .get("totalNumberOfItems")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .unwrap_or(offset + items.len());
            for entry in items {
                let item = entry.get("item").unwrap_or(entry);
                let tid_opt = item.get("id").and_then(|v| {
                    v.as_i64()
                        .map(|n| n.to_string())
                        .or_else(|| v.as_str().map(|s| s.trim().to_string()))
                });
                if let Some(tid) = tid_opt.filter(|s| !s.is_empty()) {
                    out.insert(tid, Self::extract_replaygain_meta(item));
                }
            }
            offset += items.len();
            if items.len() < 100 || offset >= total {
                break;
            }
        }
        Ok(out)
    }

    pub async fn bg_fetch_track_playbackinfo_rg(
        &self,
        track_id: &str,
    ) -> Result<TidalReplayGainMeta, TidalBgApiError> {
        let (_, cc) = self.has_auth_token().ok_or(TidalBgApiError::AuthExpired)?;
        let clean_tid = track_id.trim().trim_start_matches("tidal_");
        if clean_tid.is_empty() {
            return Err(TidalBgApiError::NotFound);
        }
        let url = format!(
            "https://api.tidal.com/v1/tracks/{}/playbackinfopostpaywall?countryCode={}&audioquality=LOSSLESS&playbackmode=STREAM&assetpresentation=FULL",
            clean_tid, cc
        );
        let json = self.bg_fetch_json(&url, 0).await?;
        Ok(Self::extract_replaygain_meta(&json))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TidalReplayGainMeta {
    pub track_gain: Option<f64>,
    pub track_peak: Option<f64>,
    pub album_gain: Option<f64>,
    pub album_peak: Option<f64>,
}

#[derive(Debug)]
pub enum TidalBgApiError {
    AuthExpired,
    RateLimited(Duration),
    NotFound,
    Transient,
}

/// Smallest gap between two requests for TIDAL pages and metadata.
const API_REQUEST_GAP: Duration = Duration::from_millis(100);
/// How long a request may wait for the end of a pause before it gives up.
const API_PATIENCE: Duration = Duration::from_secs(30);
const PLAYBACK_PATIENCE: Duration = Duration::from_secs(10);
const LONGEST_ASKED_WAIT: Duration = Duration::from_secs(3600);

/// The pause that TIDAL asked for, and how often in a row it refused.
#[derive(Default)]
pub struct RateLimitWindow {
    until: Option<Instant>,
    streak: u32,
}

impl RateLimitWindow {
    fn remaining(&self) -> Duration {
        self.until.map_or(Duration::ZERO, |until| until.saturating_duration_since(Instant::now()))
    }

    /// Waits as long as TIDAL asks for, and longer each time it refuses again (up to `longest`).
    fn refused(&mut self, asked: Option<Duration>, longest: Duration) -> Duration {
        // Requests that were already under way when the pause began do not make it longer
        if self.remaining().is_zero() {
            self.streak += 1;
        }
        let growing = Duration::from_millis(1200 << (self.streak - 1).min(10)).min(longest);
        let wait = growing.max(asked.unwrap_or_default().min(LONGEST_ASKED_WAIT));
        self.until = self.until.max(Some(Instant::now() + wait));
        self.remaining()
    }

    fn answered(&mut self) {
        if self.remaining().is_zero() {
            self.streak = 0;
        }
    }
}

fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let secs = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim().parse().ok()?;
    Some(Duration::from_secs(secs))
}

fn tidal_busy_message(left: Duration) -> String {
    format!("TIDAL 暫時限制查詢，請約 {} 秒後再試", left.as_secs() + 1)
}

#[tauri::command]
pub async fn tidal_get_stored_auth(state: State<'_, TidalState>) -> Result<Option<serde_json::Value>, String> {
    Ok(state.auth_data.read().unwrap().clone())
}

/// Keeps everything in a stored login that is named a token, secret or session out of the log.
fn hide_tokens(auth: &serde_json::Value) {
    match auth {
        serde_json::Value::Object(map) => {
            for (name, value) in map {
                let name = name.to_ascii_lowercase();
                match value.as_str() {
                    Some(text) if ["token", "secret", "session"].iter().any(|n| name.contains(n)) => crate::app_log::hide(text),
                    _ => hide_tokens(value),
                }
            }
        }
        serde_json::Value::Array(list) => list.iter().for_each(hide_tokens),
        _ => {}
    }
}

#[tauri::command]
pub async fn tidal_save_auth(state: State<'_, TidalState>, data: serde_json::Value) -> Result<(), String> {
    hide_tokens(&data);
    *state.auth_data.write().unwrap() = Some(data.clone());
    if let Some(parent) = state.cache_file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json_str) = serde_json::to_string_pretty(&data) {
        let _ = fs::write(&state.cache_file, json_str);
    }
    Ok(())
}

#[tauri::command]
pub async fn tidal_logout(state: State<'_, TidalState>) -> Result<(), String> {
    *state.auth_data.write().unwrap() = None;
    let _ = fs::remove_file(&state.cache_file);
    Ok(())
}

#[tauri::command]
pub async fn tidal_focus_login_window(app: AppHandle) -> Result<bool, String> {
    if let Some(win) = app.get_webview_window("tidal-login") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
        Ok(true)
    } else {
        Ok(false)
    }
}

fn tidal_http_user_agent() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
    }
}

fn tidal_webview_user_agent() -> &'static str {
    tidal_http_user_agent()
}

fn extract_rooplayer_token(url: &tauri::Url) -> Option<String> {
    if url.host_str() != Some("rooplayer.local") {
        return None;
    }
    let query = url.query()?;
    for param in query.split('&') {
        let mut parts = param.splitn(2, '=');
        if let (Some("token"), Some(v)) = (parts.next(), parts.next()) {
            if let Ok(decoded) = urlencoding::decode(v) {
                let tok = decoded.into_owned();
                if !tok.is_empty() {
                    return Some(tok);
                }
            }
        }
    }
    None
}

fn build_tidal_token_hook_script(
    redirect_path: &str,
    old_token: Option<&str>,
    include_banner: bool,
) -> String {
    let old_token_json = serde_json::to_string(old_token.unwrap_or("")).unwrap_or_else(|_| "\"\"".to_string());
    let redirect_json = serde_json::to_string(redirect_path).unwrap_or_else(|_| "\"/auth\"".to_string());
    let banner_block = if include_banner {
        r#"
            setInterval(function() {
                if (window.location && window.location.hostname && window.location.hostname.indexOf('tidal.com') !== -1 && window.location.pathname.indexOf('/login') === -1) {
                    if (!document.getElementById('rooplayer-sync-banner')) {
                        var banner = document.createElement('div');
                        banner.id = 'rooplayer-sync-banner';
                        banner.style.cssText = 'position:fixed;top:12px;left:50%;transform:translateX(-50%);z-index:99999999;background:#000;border:2px solid #00e5ff;padding:8px 20px;border-radius:24px;color:#00e5ff;font-family:sans-serif;font-size:13px;font-weight:bold;cursor:pointer;box-shadow:0 6px 20px rgba(0,229,255,0.4);display:flex;align-items:center;gap:8px;';
                        banner.innerHTML = '<span>💎 已進入 TIDAL 首頁？點此立即同步授權至 rooPlayer</span>';
                        banner.onclick = function() {
                            banner.innerHTML = '<span>⏳ 正在同步授權...</span>';
                            sentSet = {};
                            scanStorage();
                            try { fetch('https://api.tidal.com/v1/sessions').catch(function() {}); } catch(_) {}
                        };
                        if (document.body) document.body.appendChild(banner);
                    }
                }
            }, 1000);
        "#
    } else {
        ""
    };

    format!(
        r#"
        (function() {{
            // Only activate on TIDAL's authenticated web player origins (`tidal.com`, `www.tidal.com`, `listen.tidal.com`).
            // Never monkey-patch fetch/XHR or touch navigation on `login.tidal.com`, `auth.tidal.com`, or third-party OAuth pages
            // (prevents macOS WKWebView login blocks and redirect interruptions).
            var currentHost = (window.location && window.location.hostname)
                ? String(window.location.hostname).toLowerCase()
                : '';
            var isPlayerHost = currentHost === 'listen.tidal.com'
                || currentHost === 'tidal.com'
                || currentHost === 'www.tidal.com';
            if (!isPlayerHost) return;

            var oldToken = {old_token_json};
            var redirectPath = {redirect_json};
            var sentSet = {{}};
            function sendToken(token) {{
                if (!token) return;
                token = String(token).trim();
                if (token.length < 25) return;
                if (!token.startsWith('eyJ') && token.indexOf('.') === -1) return;
                if (oldToken && token === oldToken) return;
                if (sentSet[token]) return;
                sentSet[token] = true;
                try {{
                    window.location.href = 'https://rooplayer.local' + redirectPath + '?token=' + encodeURIComponent(token);
                }} catch(_) {{}}
            }}

            var origFetch = window.fetch;
            window.fetch = function() {{
                try {{
                    var req = arguments[0];
                    if (req && req.headers) {{
                        var h0 = req.headers;
                        var auth0 = (typeof Headers !== 'undefined' && h0 instanceof Headers)
                            ? (h0.get('authorization') || h0.get('Authorization'))
                            : (h0['Authorization'] || h0['authorization']);
                        if (auth0 && String(auth0).toLowerCase().indexOf('bearer ') === 0) {{
                            sendToken(String(auth0).slice(7).trim());
                        }}
                    }}
                    var opts = arguments[1];
                    if (opts && opts.headers) {{
                        var h = opts.headers;
                        var auth = null;
                        if (typeof Headers !== 'undefined' && h instanceof Headers) {{
                            auth = h.get('authorization') || h.get('Authorization');
                        }} else if (typeof h === 'object') {{
                            auth = h['Authorization'] || h['authorization'];
                        }}
                        if (auth && String(auth).toLowerCase().indexOf('bearer ') === 0) {{
                            sendToken(String(auth).slice(7).trim());
                        }}
                    }}
                }} catch(_) {{}}

                var p = origFetch.apply(this, arguments);
                if (p && typeof p.then === 'function') {{
                    p.then(function(res) {{
                        try {{
                            if (res && res.clone) {{
                                res.clone().json().then(function(data) {{
                                    if (data) {{
                                        if (data.access_token) sendToken(data.access_token);
                                        else if (data.token) sendToken(data.token);
                                        else if (data.session && data.session.token) sendToken(data.session.token);
                                    }}
                                }}).catch(function() {{}});
                            }}
                        }} catch(_) {{}}
                    }}).catch(function() {{}});
                }}
                return p;
            }};

            if (typeof XMLHttpRequest !== 'undefined' && XMLHttpRequest.prototype) {{
                var origSetHeader = XMLHttpRequest.prototype.setRequestHeader;
                XMLHttpRequest.prototype.setRequestHeader = function(header, value) {{
                    try {{
                        if (header && String(header).toLowerCase() === 'authorization' && value && String(value).toLowerCase().indexOf('bearer ') === 0) {{
                            sendToken(String(value).slice(7).trim());
                        }}
                    }} catch(_) {{}}
                    return origSetHeader.apply(this, arguments);
                }};
            }}

            function scanStorage() {{
                try {{
                    var stores = [window.localStorage, window.sessionStorage];
                    for (var sIdx = 0; sIdx < stores.length; sIdx++) {{
                        var s = stores[sIdx];
                        if (!s) continue;
                        for (var i = 0; i < s.length; i++) {{
                            var v = s.getItem(s.key(i));
                            if (!v) continue;
                            var matches = v.match(/eyJ[A-Za-z0-9_-]{{15,}}\.[A-Za-z0-9_-]{{15,}}\.[A-Za-z0-9_-]{{10,}}/g);
                            if (matches) {{
                                for (var j = 0; j < matches.length; j++) {{
                                    sendToken(matches[j]);
                                }}
                            }}
                        }}
                    }}
                }} catch(_) {{}}
            }}

            setInterval(scanStorage, 350);
            if (document.readyState === 'complete' || document.readyState === 'interactive') {{
                scanStorage();
            }} else {{
                document.addEventListener('DOMContentLoaded', scanStorage);
            }}
            {banner_block}
        }})();
        "#
    )
}

fn store_verified_tidal_auth(state: &TidalState, token: &str, json: &serde_json::Value) -> serde_json::Value {
    let user_id = json.get("userId").and_then(|v| v.as_i64()).map(|id| id.to_string()).unwrap_or_default();
    let session_id = json.get("sessionId").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let country_code = json.get("countryCode").and_then(|v| v.as_str()).unwrap_or("TW").to_string();
    let now_iso = format!(
        "{}Z",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    );
    let auth_data = serde_json::json!({
        "accessToken": token,
        "userId": user_id,
        "sessionId": session_id,
        "countryCode": country_code,
        "channel": "",
        "updatedAt": now_iso
    });
    hide_tokens(&auth_data);
    *state.auth_data.write().unwrap() = Some(auth_data.clone());
    if let Some(parent) = state.cache_file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(
        &state.cache_file,
        serde_json::to_string_pretty(&auth_data).unwrap_or_default(),
    );
    auth_data
}

#[tauri::command]
pub async fn tidal_probe_auth(app: AppHandle) -> Result<serde_json::Value, String> {
    if let Some(win) = app.get_webview_window("tidal-login") {
        let _ = win.eval(r#"
            (function() {
                try {
                    var stores = [window.localStorage, window.sessionStorage];
                    for (var sIdx = 0; sIdx < stores.length; sIdx++) {
                        var s = stores[sIdx];
                        if (!s) continue;
                        for (var i = 0; i < s.length; i++) {
                            var v = s.getItem(s.key(i));
                            if (!v) continue;
                            var m = v.match(/eyJ[A-Za-z0-9_-]{15,}\.[A-Za-z0-9_-]{15,}\.[A-Za-z0-9_-]{10,}/);
                            if (m) {
                                window.location.href = 'https://rooplayer.local/auth?token=' + encodeURIComponent(m[0]);
                                return;
                            }
                        }
                    }
                } catch(_) {}
            })()
        "#);
    }
    Ok(serde_json::json!({ "ok": true }))
}

#[tauri::command]
pub async fn tidal_login_with_window(
    app: AppHandle,
    state: State<'_, TidalState>,
) -> Result<serde_json::Value, String> {
    // 1. Close any existing login window
    if let Some(existing) = app.get_webview_window("tidal-login") {
        let _ = existing.close();
    }

    let (token_tx, mut token_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (close_tx, close_rx) = tokio::sync::oneshot::channel::<()>();
    let close_tx = Arc::new(Mutex::new(Some(close_tx)));

    let login_url = tauri::Url::parse("https://listen.tidal.com/login")
        .map_err(|e| format!("Failed to parse login URL: {}", e))?;

    let init_script = build_tidal_token_hook_script("/auth", None, true);

    let token_tx_clone = token_tx.clone();
    let win = WebviewWindowBuilder::new(&app, "tidal-login", WebviewUrl::External(login_url))
        .title(crate::ui_language::pick("TIDAL 官方帳號登入 — rooPlayer", "Sign in to TIDAL — rooPlayer"))
        .inner_size(560.0, 780.0)
        .center()
        .user_agent(tidal_webview_user_agent())
        .initialization_script(&init_script)
        .on_navigation(move |url| {
            if url.host_str() == Some("rooplayer.local") {
                if let Some(tok) = extract_rooplayer_token(&url) {
                    let _ = token_tx_clone.send(tok);
                }
                return false;
            }
            true
        })
        .build()
        .map_err(|e| format!("Failed to create TIDAL login window: {}", e))?;

    let _ = win.show();
    let _ = win.unminimize();
    let _ = win.set_focus();

    let close_tx_clone = close_tx.clone();
    win.on_window_event(move |event| {
        if let tauri::WindowEvent::Destroyed = event {
            if let Ok(mut lock) = close_tx_clone.lock() {
                if let Some(tx) = lock.take() {
                    let _ = tx.send(());
                }
            }
        }
    });

    tokio::pin!(close_rx);
    let mut tested_tokens = std::collections::HashSet::<String>::new();

    // Wait for a verified user session token OR user window close
    loop {
        tokio::select! {
            maybe_token = token_rx.recv() => {
                let Some(token) = maybe_token else {
                    return Ok(serde_json::json!({
                        "success": false,
                        "error": "登入授權通道已結束"
                    }));
                };
                if !tested_tokens.insert(token.clone()) {
                    continue;
                }
                tracing::info!("TIDAL candidate token received, verifying with sessions endpoint...");
                let sess_resp = state
                    .http_client
                    .get("https://api.tidal.com/v1/sessions")
                    .header("Authorization", format!("Bearer {}", token))
                    .send()
                    .await;

                match sess_resp {
                    Ok(resp) if resp.status().is_success() => {
                        let json = resp.json::<serde_json::Value>().await.unwrap_or_default();
                        let auth_data = store_verified_tidal_auth(&state, &token, &json);
                        if let Some(w) = app.get_webview_window("tidal-login") {
                            let _ = w.close();
                        }
                        return Ok(serde_json::json!({
                            "success": true,
                            "auth": auth_data
                        }));
                    }
                    Ok(resp) => {
                        tracing::warn!(
                            "Ignoring unverified TIDAL token candidate (HTTP {}); waiting for authenticated session...",
                            resp.status()
                        );
                    }
                    Err(e) => {
                        tracing::warn!("Failed to verify TIDAL token candidate: {}; keeping login window open", e);
                    }
                }
            }
            _ = &mut close_rx => {
                return Ok(serde_json::json!({
                    "success": false,
                    "error": "使用者關閉了登入視窗"
                }));
            }
        }
    }
}

/// Silently refresh an expired TIDAL JWT access token in a hidden background WebView window
/// using the persisted `listen.tidal.com` login cookies. Ignores the previous expired token
/// and verifies any captured candidate against `/v1/sessions` before accepting it.
#[tauri::command]
pub async fn tidal_silent_refresh(
    app: AppHandle,
    state: State<'_, TidalState>,
) -> Result<serde_json::Value, String> {
    if let Some(existing) = app.get_webview_window("tidal-silent-refresh") {
        let _ = existing.close();
    }

    let old_token = state
        .auth_data
        .read()
        .unwrap()
        .as_ref()
        .and_then(|v| v.get("accessToken"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let (token_tx, mut token_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    let refresh_url = tauri::Url::parse("https://listen.tidal.com/")
        .map_err(|e| format!("Failed to parse TIDAL URL: {}", e))?;

    let init_script = build_tidal_token_hook_script("/silent-auth", Some(&old_token), false);

    let token_tx_clone = token_tx.clone();
    let win_res = WebviewWindowBuilder::new(&app, "tidal-silent-refresh", WebviewUrl::External(refresh_url))
        .title("TIDAL Silent Refresh")
        .inner_size(400.0, 400.0)
        .visible(false)
        .user_agent(tidal_webview_user_agent())
        .initialization_script(&init_script)
        .on_navigation(move |url| {
            if url.host_str() == Some("rooplayer.local") {
                if let Some(tok) = extract_rooplayer_token(&url) {
                    let _ = token_tx_clone.send(tok);
                }
                return false;
            }
            true
        })
        .build();

    if let Err(e) = win_res {
        return Ok(serde_json::json!({ "success": false, "error": format!("Silent refresh window error: {}", e) }));
    }

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(6);
    let mut refreshed_auth: Option<serde_json::Value> = None;
    let mut tested_tokens = std::collections::HashSet::<String>::new();

    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, token_rx.recv()).await {
            Ok(Some(token)) => {
                if !tested_tokens.insert(token.clone()) {
                    continue;
                }
                let sess_resp = state
                    .http_client
                    .get("https://api.tidal.com/v1/sessions")
                    .header("Authorization", format!("Bearer {}", token))
                    .send()
                    .await;

                if let Ok(resp) = sess_resp {
                    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                        break;
                    }
                    if resp.status().is_success() {
                        if let Ok(json) = resp.json::<serde_json::Value>().await {
                            let auth_data = store_verified_tidal_auth(&state, &token, &json);
                            tracing::info!("TIDAL token silently refreshed successfully");
                            refreshed_auth = Some(auth_data);
                            break;
                        }
                    }
                }
            }
            _ => break,
        }
    }

    if let Some(w) = app.get_webview_window("tidal-silent-refresh") {
        let _ = w.close();
    }

    if let Some(auth) = refreshed_auth {
        Ok(serde_json::json!({ "success": true, "auth": auth }))
    } else {
        Ok(serde_json::json!({ "success": false, "error": "Silent refresh timed out" }))
    }
}

#[tauri::command]
pub async fn tidal_api(
    app: AppHandle,
    state: State<'_, TidalState>,
    options: serde_json::Value,
) -> Result<serde_json::Value, String> {
    perform_tidal_api_request(Some(&app), &state, &options).await
}

pub(crate) async fn perform_tidal_api_request(
    app: Option<&AppHandle>,
    state: &TidalState,
    options: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let endpoint = options.get("endpoint").and_then(|v| v.as_str()).unwrap_or("").trim();
    let method = options.get("method").and_then(|v| v.as_str()).unwrap_or("GET");
    let mut token = options
        .get("token")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if token.is_empty() {
        if let Some(stored) = state.auth_data.read().unwrap().as_ref() {
            if let Some(t) = stored.get("accessToken").and_then(|v| v.as_str()) {
                token = t.trim().to_string();
            }
        }
    }

    let url = if endpoint.starts_with("http") {
        endpoint.to_string()
    } else if endpoint.starts_with("/v2/") {
        format!("https://api.tidal.com{}", endpoint)
    } else if endpoint == "/search" || endpoint.starts_with("/search?") {
        format!("https://api.tidal.com/v2{}", endpoint)
    } else {
        format!("https://api.tidal.com/v1{}", endpoint)
    };

    let method_upper = method.to_uppercase();
    let force_refresh = options
        .get("forceRefresh")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let include_meta = options
        .get("includeMeta")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let explicit_priority = options
        .get("priority")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let is_priority = explicit_priority || TidalState::is_priority_endpoint(endpoint);
    let wrap_result = |data: serde_json::Value, from_cache: bool| -> serde_json::Value {
        if include_meta {
            serde_json::json!({
                "__tidalMeta": true,
                "fromCache": from_cache,
                "data": data
            })
        } else {
            data
        }
    };
    let ttl_secs = if method_upper == "GET" {
        TidalState::cache_ttl_secs(endpoint)
    } else {
        state.invalidate_user_cache();
        0
    };

    if method_upper == "GET" && ttl_secs > 0 {
        state.wait_api_cache_loaded().await;
    }
    if method_upper == "GET" && !force_refresh && ttl_secs > 0 {
        if let Some(cached) = state.get_cached_api(&url, ttl_secs) {
            return Ok(wrap_result(cached, true));
        }
    }

    let _query_guard = app.map(|a| TidalQueryGuard::enter(a, &state.active_queries));

    let max_retries: u32 = 1;
    let mut last_err = "TIDAL API 請求過於頻繁（HTTP 429），請稍候再試".to_string();

    for attempt in 0..=max_retries {
        let patience = if is_priority { PLAYBACK_PATIENCE } else { API_PATIENCE };
        let _permit = match state.wait_for_turn(is_priority, patience).await {
            Ok(permit) => permit,
            Err(left) => {
                last_err = tidal_busy_message(left);
                break;
            }
        };

        let mut req = match method_upper.as_str() {
            "POST" => state.http_client.post(&url),
            "PUT" => state.http_client.put(&url),
            "DELETE" => state.http_client.delete(&url),
            "PATCH" => state.http_client.patch(&url),
            _ => state.http_client.get(&url),
        };

        if !token.is_empty() {
            req = req.header("Authorization", format!("Bearer {}", token));
        }

        if method_upper != "GET" && method_upper != "HEAD" {
            if let Some(body) = options.get("body") {
                if !body.is_null() {
                    req = req.json(body);
                }
            }
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                drop(_permit);
                if method_upper == "GET" && ttl_secs > 0 {
                    if let Some(stale) = state.get_stale_cached_api(&url) {
                        tracing::warn!("[TIDAL] Network error on {} ({}), serving stale cache", endpoint, e);
                        return Ok(wrap_result(stale, false));
                    }
                }
                return Err(e.to_string());
            }
        };
        let status = resp.status();

        if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            let wait_dur = state.note_refusal(is_priority, resp.headers());
            let err_text = resp.text().await.unwrap_or_default();
            drop(_permit);
            let snippet: String = err_text.chars().take(120).collect();
            last_err = if snippet.trim().is_empty() {
                format!("TIDAL API HTTP {}（{}）", status.as_u16(), url.split('?').next().unwrap_or(&url))
            } else {
                format!("TIDAL API HTTP {}: {}", status.as_u16(), snippet.trim())
            };
            if attempt < max_retries {
                tracing::warn!("[TIDAL] HTTP {} on {} — backing off {:?}", status.as_u16(), endpoint, wait_dur);
            }
            continue;
        }
        state.note_answer(is_priority);

        let text = resp.text().await.map_err(|e| e.to_string())?;
        drop(_permit);

        if !status.is_success() {
            return Err(format!("TIDAL API HTTP {}: {}", status.as_u16(), text));
        }

        let mut json_val: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
            format!("JSON parse error ({}): {}", e, text)
        })?;
        TidalState::strip_unused_response_fields(&url, &mut json_val);
        if method_upper == "GET" && ttl_secs > 0 {
            state.put_cached_api(url.clone(), json_val.clone());
        }
        return Ok(wrap_result(json_val, false));
    }

    if method_upper == "GET" && ttl_secs > 0 {
        if let Some(stale) = state.get_stale_cached_api(&url) {
            tracing::warn!("[TIDAL] {} on {}, serving stale cache", last_err, endpoint);
            return Ok(wrap_result(stale, false));
        }
    }
    Err(last_err)
}

fn clean_track_id(track_id: &serde_json::Value) -> String {
    let raw = match track_id {
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => s.trim_start_matches("tidal_").to_string(),
        _ => track_id.to_string().replace('"', ""),
    };
    raw.chars().filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-').collect()
}

fn decode_base64_str(input: &str) -> Option<String> {
    crate::commands::http::decode_base64_utf8_strict(input)
}

#[derive(Debug, Clone)]
pub struct ManifestSegments {
    pub init_url: Option<String>,
    pub segment_urls: Vec<String>,
}

pub fn parse_tidal_manifest(manifest_str: &str) -> Option<ManifestSegments> {
    let trimmed = manifest_str.trim();

    // 1. BTS JSON Manifest
    if trimmed.starts_with('{') {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if let Some(arr) = v.get("urls").and_then(|u| u.as_array()) {
                let urls: Vec<String> = arr.iter().filter_map(|s| s.as_str().map(String::from)).collect();
                if !urls.is_empty() {
                    return Some(ManifestSegments {
                        init_url: None,
                        segment_urls: urls,
                    });
                }
            }
        }
        return None;
    }

    // 2. DASH XML Manifest
    let tpl_start = trimmed.find("<SegmentTemplate")?;
    let tpl_end = trimmed[tpl_start..].find('>')? + tpl_start;
    let tpl_tag = &trimmed[tpl_start..=tpl_end];

    let get_attr = |name: &str| -> Option<String> {
        let pattern = format!("{}=\"", name);
        let start = tpl_tag.find(&pattern)? + pattern.len();
        let end = tpl_tag[start..].find('"')? + start;
        Some(tpl_tag[start..end].to_string())
    };

    let media_tpl = get_attr("media")?;
    let init_tpl = get_attr("initialization");
    let start_number: u32 = get_attr("startNumber").and_then(|s| s.parse().ok()).unwrap_or(1);

    let mut segment_count = 0u32;
    if let Some(timeline_start) = trimmed.find("<SegmentTimeline>") {
        if let Some(timeline_end) = trimmed.find("</SegmentTimeline>") {
            let timeline_str = &trimmed[timeline_start..timeline_end];
            for s_match in timeline_str.split("<S ") {
                if let Some(s_end) = s_match.find("/>") {
                    let s_tag = &s_match[..s_end];
                    let r_count: u32 = if let Some(r_idx) = s_tag.find("r=\"") {
                        let r_val_str = &s_tag[r_idx + 3..];
                        if let Some(q_end) = r_val_str.find('"') {
                            r_val_str[..q_end].parse().unwrap_or(0)
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    segment_count += r_count + 1;
                }
            }
        }
    }

    if segment_count == 0 {
        if let Some(dur_str) = get_attr("duration") {
            if let Ok(seg_dur) = dur_str.parse::<f64>() {
                let timescale: f64 = get_attr("timescale").and_then(|s| s.parse().ok()).unwrap_or(1.0);
                if let Some(mpd_idx) = trimmed.find("mediaPresentationDuration=\"PT") {
                    let dur_part = &trimmed[mpd_idx + 28..];
                    if let Some(end_q) = dur_part.find('"') {
                        let dur_text = &dur_part[..end_q];
                        let mut total_sec = 0.0;
                        let mut temp = String::new();
                        for c in dur_text.chars() {
                            if c.is_digit(10) || c == '.' {
                                temp.push(c);
                            } else if c == 'H' {
                                if let Ok(val) = temp.parse::<f64>() { total_sec += val * 3600.0; }
                                temp.clear();
                            } else if c == 'M' {
                                if let Ok(val) = temp.parse::<f64>() { total_sec += val * 60.0; }
                                temp.clear();
                            } else if c == 'S' {
                                if let Ok(val) = temp.parse::<f64>() { total_sec += val; }
                                temp.clear();
                            }
                        }
                        if seg_dur > 0.0 && total_sec > 0.0 {
                            segment_count = ((total_sec * timescale) / seg_dur).ceil() as u32;
                        }
                    }
                }
            }
        }
    }

    if segment_count == 0 {
        segment_count = 1;
    }

    let mut segment_urls = Vec::with_capacity(segment_count as usize);
    for i in 0..segment_count {
        let num = start_number + i;
        let url = media_tpl.replace("$Number$", &num.to_string());
        segment_urls.push(url);
    }

    let init_url = init_tpl.map(|t| t.replace("$Number$", &start_number.to_string()));

    Some(ManifestSegments {
        init_url,
        segment_urls,
    })
}

/// Quality TIDAL offers for this track according to its playback info.
fn playback_info_quality(info: &serde_json::Value) -> TrackQuality {
    let num = |key: &str| info.get(key).and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    TrackQuality { bit_depth: num("bitDepth"), sample_rate: num("sampleRate") }
}

async fn find_cached_tidal_track(cache: &Arc<MediaCache>, safe_id: &str, want_hires: bool) -> Option<CachedTrack> {
    let cache = cache.clone();
    let id = safe_id.to_string();
    tokio::task::spawn_blocking(move || cache.find_tidal(&id, want_hires)).await.ok().flatten()
}

fn register_tidal_stream(safe_id: &str, path: &std::path::Path) {
    let _ = roo_streamer::register_direct_file_stream(&format!("tidal_{}", safe_id), path, "audio/flac");
}

async fn ensure_tidal_track_cached(
    app: Option<&AppHandle>,
    state: &TidalState,
    safe_id: &str,
    playback_info: Option<&serde_json::Value>,
) -> Result<CachedTrack, String> {
    let offered = playback_info.map(playback_info_quality).unwrap_or_default();
    let hires_requested = playback_info
        .and_then(|i| i.get("requestedQuality"))
        .and_then(|v| v.as_str())
        .map(|q| q.starts_with("HI_RES"))
        .unwrap_or(false);
    if hires_requested && offered.bit_depth > 0 && !offered.is_hires() {
        state.media_cache.mark_lossless_only(safe_id);
    }

    // Reuse the cached file unless TIDAL now offers a better version of it.
    let cached = find_cached_tidal_track(&state.media_cache, safe_id, offered.is_hires()).await;
    if let Some(hit) = &cached {
        if !offered.is_better_than(hit.quality) {
            register_tidal_stream(safe_id, &hit.path);
            return Ok(hit.clone());
        }
    }

    let _query_guard = app.map(|a| TidalQueryGuard::enter(a, &state.active_queries));

    // Resolve manifest or direct URLs
    let mut manifest_str = String::new();
    let mut direct_urls = Vec::new();

    if let Some(info) = playback_info {
        if let Some(s) = info.as_str() {
            if s.starts_with("http") {
                direct_urls.push(s.to_string());
            }
        } else {
            if let Some(m) = info.get("manifest").and_then(|v| v.as_str()) {
                if m.trim().starts_with('<') || m.trim().starts_with('{') {
                    manifest_str = m.to_string();
                } else if let Some(decoded) = decode_base64_str(m) {
                    manifest_str = decoded;
                }
            }
            if let Some(urls) = info.get("urls").and_then(|u| u.as_array()) {
                for u in urls {
                    if let Some(s) = u.as_str() {
                        direct_urls.push(s.to_string());
                    }
                }
            }
        }
    }

    // If neither manifest nor direct URLs provided, fetch from TIDAL API directly
    if manifest_str.is_empty() && direct_urls.is_empty() {
        let (token, country_code) = {
            let guard = state.auth_data.read().unwrap();
            if let Some(auth) = guard.as_ref() {
                let tok = auth.get("accessToken").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let cc = auth.get("countryCode").and_then(|v| v.as_str()).unwrap_or("TW").to_string();
                (tok, cc)
            } else {
                (String::new(), "TW".to_string())
            }
        };

        if token.is_empty() {
            return Err("TIDAL 尚未登入且未提供串流 Manifest".to_string());
        }

        let url = format!(
            "https://api.tidal.com/v1/tracks/{}/playbackinfopostpaywall?countryCode={}&audioquality=LOSSLESS&playbackmode=STREAM&assetpresentation=FULL",
            safe_id, country_code
        );

        let mut body_json_opt: Option<serde_json::Value> = None;
        for attempt in 0..=3u32 {
            let _permit = state.wait_for_turn(true, PLAYBACK_PATIENCE).await.map_err(tidal_busy_message)?;

            let resp = state
                .http_client
                .get(&url)
                .header("Authorization", format!("Bearer {}", token))
                .send()
                .await
                .map_err(|e| format!("取得 TIDAL 播放資訊失敗: {}", e))?;

            if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
                || resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
            {
                state.note_refusal(true, resp.headers());
                if attempt < 3 {
                    continue;
                }
                return Err(format!("TIDAL 播放授權請求過於頻繁 HTTP {}", resp.status()));
            }
            state.note_answer(true);

            if !resp.status().is_success() {
                return Err(format!("TIDAL 播放授權錯誤 HTTP {}", resp.status()));
            }

            let parsed: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| format!("解析播放資訊 JSON 失敗: {}", e))?;
            body_json_opt = Some(parsed);
            break;
        }
        let body_json = body_json_opt
            .ok_or_else(|| "TIDAL 播放授權請求過於頻繁 HTTP 429".to_string())?;

        if let Some(m) = body_json.get("manifest").and_then(|v| v.as_str()) {
            if m.trim().starts_with('<') || m.trim().starts_with('{') {
                manifest_str = m.to_string();
            } else if let Some(decoded) = decode_base64_str(m) {
                manifest_str = decoded;
            }
        }
        if let Some(urls) = body_json.get("urls").and_then(|u| u.as_array()) {
            for u in urls {
                if let Some(s) = u.as_str() {
                    direct_urls.push(s.to_string());
                }
            }
        }
    }

    let mut all_urls = Vec::new();
    if !direct_urls.is_empty() {
        all_urls = direct_urls;
    } else if !manifest_str.is_empty() {
        let segments = parse_tidal_manifest(&manifest_str)
            .ok_or_else(|| "無法解析 TIDAL 串流 Manifest 分段".to_string())?;
        if let Some(init) = &segments.init_url {
            all_urls.push(init.clone());
        }
        all_urls.extend(segments.segment_urls);
    } else {
        return Err("無法取得 TIDAL 串流 Manifest 或音訊連結".to_string());
    }

    let total = all_urls.len();
    if total == 0 {
        return Err("未找到任何分段下載連結".to_string());
    }

    let semaphore = Arc::new(tokio::sync::Semaphore::new(8));
    let mut handles = Vec::with_capacity(total);

    for (idx, url) in all_urls.into_iter().enumerate() {
        let sem = semaphore.clone();
        let cl = state.http_client.clone();
        handles.push(tokio::spawn(async move {
            let _permit = sem.acquire().await.map_err(|e| e.to_string())?;
            let resp = cl.get(&url).send().await.map_err(|e| format!("分段 {} 下載失敗: {}", idx, e))?;
            if !resp.status().is_success() {
                return Err(format!("分段 {} 回應 HTTP {}", idx, resp.status()));
            }
            let bytes = resp.bytes().await.map_err(|e| format!("分段 {} 讀取失敗: {}", idx, e))?;
            Ok::<_, String>((idx, bytes))
        }));
    }

    let mut results = Vec::with_capacity(total);
    for handle in handles {
        let res = handle.await.map_err(|e| format!("下載任務中止: {}", e))??;
        results.push(res);
    }
    results.sort_by_key(|(idx, _)| *idx);

    let total_size: usize = results.iter().map(|(_, b)| b.len()).sum();
    let mut concatenated = Vec::with_capacity(total_size);
    for (_, b) in results {
        concatenated.extend_from_slice(&b);
    }

    let flac_bytes = if roo_decoder::is_isobmff(&concatenated) {
        roo_decoder::extract_flac_from_isobmff(&concatenated).unwrap_or(concatenated)
    } else {
        concatenated
    };

    let cache = state.media_cache.clone();
    let id = safe_id.to_string();
    let stored = tokio::task::spawn_blocking(move || {
        let path = cache.store_tidal(&id, &flac_bytes)?;
        let quality = read_flac_quality(&path).unwrap_or_default();
        Ok::<_, String>(CachedTrack { path, quality, satisfied: true })
    })
    .await
    .map_err(|e| e.to_string())??;

    register_tidal_stream(safe_id, &stored.path);
    Ok(stored)
}

fn protect_tidal_tracks(state: &TidalState, ids: Option<Vec<String>>) {
    if let Some(ids) = ids {
        state.media_cache.set_protected(ids);
    }
}

/// Cached file for a track, without contacting TIDAL. `satisfied` is false when Hi-Res is wanted
/// but only a 16-bit copy is on disk and TIDAL may have a better one.
#[tauri::command]
pub async fn tidal_cache_lookup(
    state: State<'_, TidalState>,
    track_id: serde_json::Value,
    want_hires: bool,
    protect_ids: Option<Vec<String>>,
) -> Result<Option<serde_json::Value>, String> {
    let safe_id = clean_track_id(&track_id);
    protect_tidal_tracks(&state, protect_ids);
    if safe_id.is_empty() {
        return Ok(None);
    }
    Ok(find_cached_tidal_track(&state.media_cache, &safe_id, want_hires).await.map(|hit| {
        serde_json::json!({
            "filePath": hit.path.to_string_lossy(),
            "bitDepth": hit.quality.bit_depth,
            "sampleRate": hit.quality.sample_rate,
            "satisfied": hit.satisfied,
        })
    }))
}

#[tauri::command]
pub async fn tidal_get_stream_url(
    app: AppHandle,
    state: State<'_, TidalState>,
    track_id: serde_json::Value,
    playback_info: Option<serde_json::Value>,
    protect_ids: Option<Vec<String>>,
) -> Result<serde_json::Value, String> {
    let safe_id = clean_track_id(&track_id);
    if safe_id.is_empty() {
        return Err("缺少有效的曲目 ID".to_string());
    }

    protect_tidal_tracks(&state, protect_ids);
    let track = ensure_tidal_track_cached(Some(&app), &state, &safe_id, playback_info.as_ref()).await?;
    tracing::info!("[TIDAL] Track {safe_id} is ready: {} Hz, {} bit", track.quality.sample_rate, track.quality.bit_depth);

    // Prefer what the file really contains: a cached copy can differ from the offered quality.
    let offered = playback_info.as_ref().map(playback_info_quality).unwrap_or_default();
    let pick = |file: u32, info: u32, fallback: u32| [file, info].into_iter().find(|v| *v > 0).unwrap_or(fallback);
    let bit_depth = pick(track.quality.bit_depth, offered.bit_depth, 16);
    let sample_rate = pick(track.quality.sample_rate, offered.sample_rate, 44100);
    let audio_quality = playback_info.as_ref().and_then(|i| i.get("audioQuality")).and_then(|v| v.as_str()).unwrap_or("LOSSLESS");
    let rg_track_gain = playback_info
        .as_ref()
        .and_then(|i| i.get("trackReplayGain").or_else(|| i.get("replayGain")))
        .and_then(|v| v.as_f64())
        .filter(|g| g.is_finite());
    let rg_track_peak = playback_info
        .as_ref()
        .and_then(|i| i.get("trackPeakAmplitude").or_else(|| i.get("peak")))
        .and_then(|v| v.as_f64())
        .filter(|p| p.is_finite() && *p > 0.0);
    let rg_album_gain = playback_info
        .as_ref()
        .and_then(|i| i.get("albumReplayGain"))
        .and_then(|v| v.as_f64())
        .filter(|g| g.is_finite());
    let rg_album_peak = playback_info
        .as_ref()
        .and_then(|i| i.get("albumPeakAmplitude"))
        .and_then(|v| v.as_f64())
        .filter(|p| p.is_finite() && *p > 0.0);

    let token = format!("tidal_{}", safe_id);
    let stream_url = format!("http://127.0.0.1:39840/stream/{}/track.flac", token);

    let rg_source = if rg_track_gain.is_some() || rg_album_gain.is_some() {
        Some("tag")
    } else {
        None
    };

    Ok(serde_json::json!({
        "streamUrl": stream_url,
        "filePath": track.path.to_string_lossy(),
        "bitDepth": bit_depth,
        "sampleRate": sample_rate,
        "audioQuality": audio_quality,
        "rgTrackGain": rg_track_gain,
        "rgTrackPeak": rg_track_peak,
        "rgAlbumGain": rg_album_gain,
        "rgAlbumPeak": rg_album_peak,
        "rgSource": rg_source
    }))
}

#[tauri::command]
pub async fn tidal_cache_track(
    app: AppHandle,
    state: State<'_, TidalState>,
    track_id: serde_json::Value,
    stream_url_or_info: Option<serde_json::Value>,
    optional_info: Option<serde_json::Value>,
    protect_ids: Option<Vec<String>>,
) -> Result<Option<String>, String> {
    let safe_id = clean_track_id(&track_id);
    if safe_id.is_empty() {
        return Ok(None);
    }
    protect_tidal_tracks(&state, protect_ids);

    if stream_url_or_info.is_none() && optional_info.is_none() {
        return Ok(find_cached_tidal_track(&state.media_cache, &safe_id, false).await.map(|hit| {
            register_tidal_stream(&safe_id, &hit.path);
            hit.path.to_string_lossy().into_owned()
        }));
    }

    let info_ref = optional_info.as_ref().or(stream_url_or_info.as_ref());
    match ensure_tidal_track_cached(Some(&app), &state, &safe_id, info_ref).await {
        Ok(track) => Ok(Some(track.path.to_string_lossy().into_owned())),
        Err(e) => {
            tracing::warn!("[TIDAL] Cache track {} error: {}", safe_id, e);
            Ok(None)
        }
    }
}

fn tidal_cover_url(cover_id: Option<&serde_json::Value>, size: u32) -> String {
    let Some(raw_val) = cover_id else {
        return String::new();
    };
    let s = raw_val.as_str().unwrap_or("").trim();
    if s.is_empty() {
        return String::new();
    }
    if s.starts_with("http://") || s.starts_with("https://") {
        return s.to_string();
    }
    let clean = s.replace('-', "/");
    format!("https://resources.tidal.com/images/{}/{}x{}.jpg", clean, size, size)
}

fn clean_tidal_copyright_label(raw: &str) -> String {
    let stripped = raw
        .trim()
        .trim_start_matches(|c: char| {
            matches!(c, '℗' | '©' | 'p' | 'P' | 'c' | 'C' | ' ' | ',' | '.' | '-')
                || c.is_ascii_digit()
        })
        .trim();
    let lower = stripped.to_ascii_lowercase();
    let cut = ["under exclusive license to", "licensed to", "a division of"]
        .iter()
        .filter_map(|pat| lower.find(pat))
        .min()
        .unwrap_or(stripped.len());
    stripped[..cut].trim().to_string()
}

fn extract_tidal_year_value(date_str: Option<&str>) -> serde_json::Value {
    if let Some(s) = date_str {
        let t = s.trim();
        if t.len() >= 4 && t.as_bytes()[..4].iter().all(|b| b.is_ascii_digit()) {
            if let Ok(yr) = t[..4].parse::<u32>() {
                return serde_json::json!(yr);
            }
        }
    }
    serde_json::json!("")
}

fn has_hires_marker(v: &serde_json::Value) -> bool {
    let in_tags = v
        .pointer("/mediaMetadata/tags")
        .and_then(|t| t.as_array())
        .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some("HIRES_LOSSLESS")));
    let in_modes = v
        .get("audioModes")
        .and_then(|t| t.as_array())
        .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some("HIRES_LOSSLESS")));
    let q = v.get("audioQuality").and_then(|s| s.as_str()).unwrap_or("");
    in_tags || in_modes || q == "HI_RES_LOSSLESS" || q == "HIRES"
}

pub fn normalize_tidal_track_value(
    t: &serde_json::Value,
    parent_album: Option<&serde_json::Value>,
) -> Option<serde_json::Value> {
    if !t.is_object() {
        return None;
    }
    let tid = t.get("id").cloned().unwrap_or(serde_json::Value::Null);
    if tid.is_null() {
        return None;
    }
    let tid_str = tid
        .as_i64()
        .map(|n| n.to_string())
        .or_else(|| tid.as_str().map(str::to_string))
        .unwrap_or_default();
    let artists = if let Some(arr) = t.get("artists").and_then(|v| v.as_array()) {
        let joined: Vec<&str> = arr.iter().filter_map(|a| a.get("name").and_then(|n| n.as_str())).collect();
        if joined.is_empty() {
            "Unknown Artist".to_string()
        } else {
            joined.join(", ")
        }
    } else {
        t.pointer("/artist/name")
            .and_then(|n| n.as_str())
            .unwrap_or("Unknown Artist")
            .to_string()
    };

    let album_title = parent_album
        .and_then(|pa| pa.get("title").and_then(|v| v.as_str()))
        .or_else(|| t.pointer("/album/title").and_then(|v| v.as_str()))
        .unwrap_or("TIDAL Album");
    let cover_val = parent_album
        .and_then(|pa| pa.get("cover").or_else(|| pa.get("coverId")))
        .or_else(|| t.pointer("/album/cover"));
    let cover_url = tidal_cover_url(cover_val, 640);

    let hires = has_hires_marker(t) || parent_album.is_some_and(has_hires_marker);
    let quality = if hires {
        "HI_RES_LOSSLESS".to_string()
    } else {
        t.get("audioQuality")
            .and_then(|v| v.as_str())
            .unwrap_or("LOSSLESS")
            .to_string()
    };
    let is_hi = quality == "HI_RES_LOSSLESS" || quality == "HIRES";
    let quality_label = if is_hi { "Hi-Res FLAC" } else { "Lossless FLAC" };
    let year_val = extract_tidal_year_value(
        t.get("streamStartDate")
            .and_then(|v| v.as_str())
            .or_else(|| t.pointer("/album/releaseDate").and_then(|v| v.as_str()))
            .or_else(|| parent_album.and_then(|pa| pa.get("releaseDate").and_then(|v| v.as_str()))),
    );
    let rg = TidalState::extract_replaygain_meta(t);
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_string(), serde_json::json!(format!("tidal_{}", tid_str)));
    obj.insert("tidalId".to_string(), tid);
    obj.insert("isTidal".to_string(), serde_json::json!(true));
    obj.insert(
        "title".to_string(),
        serde_json::json!(t.get("title").and_then(|v| v.as_str()).unwrap_or("Unknown Title")),
    );
    obj.insert("artist".to_string(), serde_json::json!(artists));
    obj.insert("album".to_string(), serde_json::json!(album_title));
    obj.insert(
        "duration".to_string(),
        t.get("duration").cloned().unwrap_or_else(|| serde_json::json!(0)),
    );
    obj.insert(
        "trackNumber".to_string(),
        t.get("trackNumber").cloned().unwrap_or_else(|| serde_json::json!(1)),
    );
    obj.insert(
        "discNumber".to_string(),
        t.get("volumeNumber").cloned().unwrap_or_else(|| serde_json::json!(1)),
    );
    obj.insert("cover".to_string(), serde_json::json!(cover_url));
    obj.insert("year".to_string(), year_val);
    obj.insert("formatName".to_string(), serde_json::json!("FLAC"));
    obj.insert("audioQuality".to_string(), serde_json::json!(quality));
    obj.insert("qualityLabel".to_string(), serde_json::json!(quality_label));
    obj.insert("sampleRate".to_string(), serde_json::json!(if is_hi { 96000 } else { 44100 }));
    obj.insert("bitsPerSample".to_string(), serde_json::json!(if is_hi { 24 } else { 16 }));
    obj.insert("channels".to_string(), serde_json::json!(2));
    if let Some(tg) = rg.track_gain {
        obj.insert("rgTrackGain".to_string(), serde_json::json!(tg));
    }
    if let Some(tp) = rg.track_peak {
        obj.insert("rgTrackPeak".to_string(), serde_json::json!(tp));
    }
    if let Some(ag) = rg.album_gain {
        obj.insert("rgAlbumGain".to_string(), serde_json::json!(ag));
    }
    if let Some(ap) = rg.album_peak {
        obj.insert("rgAlbumPeak".to_string(), serde_json::json!(ap));
    }
    if rg.track_gain.is_some() || rg.album_gain.is_some() {
        obj.insert("rgSource".to_string(), serde_json::json!("tag"));
    }
    Some(serde_json::Value::Object(obj))
}

pub fn normalize_tidal_album_value(a: &serde_json::Value) -> Option<serde_json::Value> {
    if !a.is_object() {
        return None;
    }
    let aid = a.get("id").cloned().unwrap_or(serde_json::Value::Null);
    if aid.is_null() {
        return None;
    }
    let aid_str = aid
        .as_i64()
        .map(|n| n.to_string())
        .or_else(|| aid.as_str().map(str::to_string))
        .unwrap_or_default();
    let raw_artists: Vec<&serde_json::Value> = if let Some(arr) = a.get("artists").and_then(|v| v.as_array()) {
        if !arr.is_empty() {
            arr.iter().collect()
        } else {
            a.get("artist").into_iter().collect()
        }
    } else {
        a.get("artist").into_iter().collect()
    };
    let artist_names: Vec<&str> = raw_artists
        .iter()
        .filter_map(|ar| ar.get("name").and_then(|n| n.as_str()))
        .collect();
    let artists = if artist_names.is_empty() {
        "Unknown Artist".to_string()
    } else {
        artist_names.join(", ")
    };
    let primary_artist_id = raw_artists
        .first()
        .and_then(|ar| ar.get("id"))
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let artists_meta: Vec<serde_json::Value> = raw_artists
        .iter()
        .filter_map(|ar| {
            let name = ar.get("name").and_then(|n| n.as_str())?.trim();
            if name.is_empty() {
                return None;
            }
            let pic_url = tidal_cover_url(ar.get("picture"), 750);
            Some(serde_json::json!({
                "id": ar.get("id").cloned().unwrap_or(serde_json::Value::Null),
                "name": name,
                "pictureUrl": if pic_url.is_empty() { serde_json::Value::Null } else { serde_json::json!(pic_url) }
            }))
        })
        .collect();

    let cover_raw = a.get("cover").cloned().unwrap_or(serde_json::Value::Null);
    let cover_url = tidal_cover_url(if cover_raw.is_null() { None } else { Some(&cover_raw) }, 640);
    let hires = has_hires_marker(a);
    let quality = if hires {
        "HI_RES_LOSSLESS".to_string()
    } else {
        a.get("audioQuality")
            .and_then(|v| v.as_str())
            .unwrap_or("LOSSLESS")
            .to_string()
    };
    let is_hi = quality == "HI_RES_LOSSLESS" || quality == "HIRES";
    let quality_label = if is_hi { "Hi-Res 24-bit" } else { "Lossless 16-bit" };
    let rel_date = a.get("releaseDate").and_then(|v| v.as_str()).unwrap_or("");
    let copyright = a.get("copyright").and_then(|v| v.as_str()).unwrap_or("");

    Some(serde_json::json!({
        "id": format!("tidal_album_{}", aid_str),
        "tidalId": aid,
        "isTidal": true,
        "title": a.get("title").and_then(|v| v.as_str()).unwrap_or("Unknown Album"),
        "artist": artists,
        "artistId": primary_artist_id,
        "_artistsMeta": artists_meta,
        "cover": cover_url,
        "coverId": cover_raw,
        "year": extract_tidal_year_value(if rel_date.is_empty() { None } else { Some(rel_date) }),
        "releaseDate": rel_date,
        "numberOfTracks": a.get("numberOfTracks").cloned().unwrap_or_else(|| serde_json::json!(0)),
        "duration": a.get("duration").cloned().unwrap_or_else(|| serde_json::json!(0)),
        "audioQuality": quality,
        "qualityLabel": quality_label,
        "type": a.get("type").and_then(|v| v.as_str()).unwrap_or("ALBUM"),
        "mediaMetadata": a.get("mediaMetadata").cloned().unwrap_or(serde_json::Value::Null),
        "copyright": copyright,
        "label": clean_tidal_copyright_label(copyright),
    }))
}

fn tidal_user_id_and_country(state: &TidalState) -> Result<(String, String), String> {
    let guard = state.auth_data.read().unwrap();
    let Some(auth) = guard.as_ref() else {
        return Err("TIDAL 尚未登入".to_string());
    };
    let uid = auth
        .get("userId")
        .or_else(|| auth.pointer("/user/userId"))
        .map(|v| {
            v.as_i64()
                .map(|n| n.to_string())
                .or_else(|| v.as_str().map(str::to_string))
                .unwrap_or_default()
        })
        .unwrap_or_default();
    if uid.trim().is_empty() {
        return Err("缺少使用者 ID".to_string());
    }
    let cc = auth
        .get("countryCode")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("TW")
        .to_string();
    Ok((uid, cc))
}

#[tauri::command]
pub async fn tidal_get_all_favorite_albums_normalized(
    app: AppHandle,
    state: State<'_, TidalState>,
    max_count: Option<usize>,
) -> Result<Vec<serde_json::Value>, String> {
    let (user_id, cc) = tidal_user_id_and_country(&state)?;
    let cap = max_count.unwrap_or(500).clamp(1, 5000);
    let mut out = Vec::new();
    let mut offset = 0usize;
    let page_size = 100usize;
    let cc_enc = urlencoding::encode(&cc);

    while out.len() < cap {
        let ep = format!(
            "/users/{}/favorites/albums?countryCode={}&limit={}&offset={}&order=DATE&orderDirection=DESC",
            user_id, cc_enc, page_size, offset
        );
        let res = perform_tidal_api_request(
            Some(&app),
            &state,
            &serde_json::json!({ "endpoint": ep, "method": "GET" }),
        )
        .await?;
        let items = res.get("items").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        if items.is_empty() {
            break;
        }
        for entry in &items {
            let raw = entry.get("item").or_else(|| entry.get("album")).unwrap_or(entry);
            if let Some(norm) = normalize_tidal_album_value(raw) {
                out.push(norm);
            }
        }
        let total = res
            .get("totalNumberOfItems")
            .and_then(|n| n.as_u64())
            .unwrap_or(out.len() as u64) as usize;
        let _ = app.emit(
            "tidal:favAlbumsProgress",
            serde_json::json!({ "loaded": out.len(), "total": total }),
        );
        if items.len() < page_size || out.len() >= total {
            break;
        }
        offset += page_size;
    }
    out.truncate(cap);
    Ok(out)
}

#[tauri::command]
pub async fn tidal_get_all_favorite_tracks_normalized(
    app: AppHandle,
    state: State<'_, TidalState>,
    max_count: Option<usize>,
) -> Result<Vec<serde_json::Value>, String> {
    let (user_id, cc) = tidal_user_id_and_country(&state)?;
    let cap = max_count.unwrap_or(1000).clamp(1, 5000);
    let mut out = Vec::new();
    let mut offset = 0usize;
    let page_size = 100usize;
    let cc_enc = urlencoding::encode(&cc);

    while out.len() < cap {
        let ep = format!(
            "/users/{}/favorites/tracks?countryCode={}&limit={}&offset={}&order=DATE&orderDirection=DESC",
            user_id, cc_enc, page_size, offset
        );
        let res = perform_tidal_api_request(
            Some(&app),
            &state,
            &serde_json::json!({ "endpoint": ep, "method": "GET" }),
        )
        .await?;
        let items = res.get("items").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        if items.is_empty() {
            break;
        }
        for entry in &items {
            let raw = entry.get("item").or_else(|| entry.get("track")).unwrap_or(entry);
            if let Some(norm) = normalize_tidal_track_value(raw, None) {
                out.push(norm);
            }
        }
        let total = res
            .get("totalNumberOfItems")
            .and_then(|n| n.as_u64())
            .unwrap_or(out.len() as u64) as usize;
        let _ = app.emit(
            "tidal:favTracksProgress",
            serde_json::json!({ "loaded": out.len(), "total": total }),
        );
        if items.len() < page_size || out.len() >= total {
            break;
        }
        offset += page_size;
    }
    out.truncate(cap);
    Ok(out)
}

#[tauri::command]
pub async fn tidal_get_album_normalized(
    app: AppHandle,
    state: State<'_, TidalState>,
    album_id: String,
    preloaded_album: Option<serde_json::Value>,
    priority: Option<bool>,
) -> Result<serde_json::Value, String> {
    let clean_id = album_id
        .trim()
        .trim_start_matches("tidal_album_")
        .trim_start_matches("tidal_");
    if clean_id.is_empty() {
        return Err("無效的專輯 ID".to_string());
    }
    let cc = state
        .has_auth_token()
        .map(|(_, c)| c)
        .unwrap_or_else(|| "TW".to_string());
    let cc_enc = urlencoding::encode(&cc);
    let prio = priority.unwrap_or(false);

    let (album_raw_for_parent, normalized_album) = if let Some(pre) = preloaded_album.filter(|v| {
        v.get("title")
            .and_then(|t| t.as_str())
            .is_some_and(|s| !s.trim().is_empty())
    }) {
        (pre.clone(), pre)
    } else {
        let ep_alb = format!("/albums/{}?countryCode={}", clean_id, cc_enc);
        let alb_res = perform_tidal_api_request(
            Some(&app),
            &state,
            &serde_json::json!({ "endpoint": ep_alb, "method": "GET", "priority": prio }),
        )
        .await?;
        let norm_alb = normalize_tidal_album_value(&alb_res).unwrap_or_else(|| alb_res.clone());
        (alb_res, norm_alb)
    };

    let mut all_items = Vec::new();
    let mut offset = 0usize;
    let first_ep = format!(
        "/albums/{}/items?countryCode={}&limit=100&offset=0",
        clean_id, cc_enc
    );
    let first_res = perform_tidal_api_request(
        Some(&app),
        &state,
        &serde_json::json!({ "endpoint": first_ep, "method": "GET", "priority": prio }),
    )
    .await?;
    let first_batch = first_res
        .get("items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let total = first_res
        .get("totalNumberOfItems")
        .and_then(|n| n.as_u64())
        .unwrap_or(first_batch.len() as u64) as usize;
    offset += first_batch.len();
    all_items.extend(first_batch);

    while offset > 0 && offset < total && offset < 500 && all_items.len() >= offset {
        let ep = format!(
            "/albums/{}/items?countryCode={}&limit=100&offset={}",
            clean_id, cc_enc, offset
        );
        let page = perform_tidal_api_request(
            Some(&app),
            &state,
            &serde_json::json!({ "endpoint": ep, "method": "GET", "priority": prio }),
        )
        .await?;
        let batch = page
            .get("items")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if batch.is_empty() {
            break;
        }
        let batch_len = batch.len();
        all_items.extend(batch);
        offset += batch_len;
        if batch_len < 100 {
            break;
        }
    }

    let tracks: Vec<serde_json::Value> = all_items
        .iter()
        .filter_map(|item| {
            let tr = item.get("item").unwrap_or(item);
            normalize_tidal_track_value(tr, Some(&album_raw_for_parent))
        })
        .collect();

    Ok(serde_json::json!({
        "album": normalized_album,
        "tracks": tracks,
    }))
}

#[tauri::command]
pub async fn tidal_search_normalized(
    app: AppHandle,
    state: State<'_, TidalState>,
    query: String,
    limit: Option<usize>,
    types: Option<String>,
) -> Result<serde_json::Value, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(serde_json::json!({ "albums": [], "tracks": [], "artists": [], "playlists": [] }));
    }
    let lim = limit.unwrap_or(20).clamp(1, 100);
    let norm_lim = if lim <= 10 { 10 } else if lim <= 20 { 20 } else { lim };
    let cc = state
        .has_auth_token()
        .map(|(_, c)| c)
        .unwrap_or_else(|| "TW".to_string());
    let mut ep = format!(
        "/search?countryCode={}&limit={}&query={}",
        urlencoding::encode(&cc),
        norm_lim,
        urlencoding::encode(q)
    );
    if let Some(t) = types.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        ep.push_str("&types=");
        ep.push_str(&urlencoding::encode(&t.to_ascii_uppercase()));
    }
    let res = perform_tidal_api_request(
        Some(&app),
        &state,
        &serde_json::json!({ "endpoint": ep, "method": "GET" }),
    )
    .await?;

    let albums: Vec<serde_json::Value> = res
        .pointer("/albums/items")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(normalize_tidal_album_value)
        .take(lim)
        .collect();
    let tracks: Vec<serde_json::Value> = res
        .pointer("/tracks/items")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|t| normalize_tidal_track_value(t, None))
        .take(lim)
        .collect();
    let artists: Vec<serde_json::Value> = res
        .pointer("/artists/items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .take(lim)
        .collect();
    let playlists: Vec<serde_json::Value> = res
        .pointer("/playlists/items")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .take(lim)
        .collect();

    Ok(serde_json::json!({
        "albums": albums,
        "tracks": tracks,
        "artists": artists,
        "playlists": playlists,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clean_track_id() {
        assert_eq!(clean_track_id(&serde_json::json!(12345)), "12345");
        assert_eq!(clean_track_id(&serde_json::json!("tidal_67890")), "67890");
        assert_eq!(clean_track_id(&serde_json::json!("999-abc")), "999-abc");
    }

    #[test]
    fn test_priority_endpoint_and_isolated_cooldown() {
        assert!(TidalState::is_priority_endpoint("/tracks/12345/playbackinfopostpaywall?audioquality=HI_RES_LOSSLESS"));
        assert!(TidalState::is_priority_endpoint("/sessions"));
        assert!(!TidalState::is_priority_endpoint("/search?query=test&types=ARTISTS"));
        assert!(!TidalState::is_priority_endpoint("/artists/123/albums?limit=50"));

        let temp_dir = std::env::temp_dir().join(format!("rooplayer_tidal_test_{}", std::process::id()));
        let state = TidalState::new(temp_dir.clone());
        state.note_refusal(false, &reqwest::header::HeaderMap::new());
        assert!(!state.api_rate_limit.lock().unwrap().remaining().is_zero());
        assert!(state.playback_rate_limit.lock().unwrap().remaining().is_zero());
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_pause_follows_tidal_and_grows() {
        let longest = Duration::from_secs(60);
        let close = |got: Duration, want: f64| assert!((got.as_secs_f64() - want).abs() < 0.2, "{got:?} instead of {want}");
        let mut window = RateLimitWindow::default();
        close(window.refused(None, longest), 1.2);
        // Answers to requests sent before the pause change nothing
        window.answered();
        close(window.refused(None, longest), 1.2);
        for want in [2.4, 4.8, 9.6, 19.2, 38.4, 60.0, 60.0] {
            window.until = None;
            close(window.refused(Some(Duration::from_secs(1)), longest), want);
        }
        window.until = None;
        close(window.refused(Some(Duration::from_secs(300)), longest), 300.0);
        close(window.refused(None, longest), 300.0);
        window.until = None;
        window.answered();
        close(window.refused(Some(Duration::from_secs(90_000)), longest), 3600.0);
    }

    #[tokio::test]
    async fn test_a_refused_page_request_is_not_repeated_too_early() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/albums/1", listener.local_addr().unwrap());
        let connections = Arc::new(AtomicUsize::new(0));
        let seen = connections.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                seen.fetch_add(1, Ordering::SeqCst);
                let _ = socket.read(&mut [0u8; 2048]).await;
                let _ = socket
                    .write_all(b"HTTP/1.1 429 Busy\r\nRetry-After: 120\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });
        let dir = std::env::temp_dir().join(format!("rooplayer_tidal_refused_{}", std::process::id()));
        let state = TidalState::new(dir.clone());
        let options = serde_json::json!({ "endpoint": url, "token": "test" });
        for _ in 0..3 {
            let err = perform_tidal_api_request(None, &state, &options).await.unwrap_err();
            assert!(err.contains("秒後再試"), "{err}");
        }
        assert_eq!(connections.load(Ordering::SeqCst), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn test_nothing_is_sent_during_a_long_pause() {
        let dir = std::env::temp_dir().join(format!("rooplayer_tidal_turn_{}", std::process::id()));
        let state = TidalState::new(dir.clone());
        let started = Instant::now();
        for _ in 0..4 {
            drop(state.wait_for_turn(false, API_PATIENCE).await.unwrap());
        }
        assert!(started.elapsed() >= API_REQUEST_GAP * 3);

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, reqwest::header::HeaderValue::from_static("120"));
        state.note_refusal(false, &headers);
        let left = state.wait_for_turn(false, API_PATIENCE).await.unwrap_err();
        assert!(left > Duration::from_secs(118));
        assert!(state.wait_for_turn(true, PLAYBACK_PATIENCE).await.is_ok());

        // A short pause is waited out
        state.note_refusal(true, &reqwest::header::HeaderMap::new());
        let started = Instant::now();
        assert!(state.wait_for_turn(true, PLAYBACK_PATIENCE).await.is_ok());
        assert!(started.elapsed() >= Duration::from_millis(1100));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_decode_base64_str() {
        let text = "Hello TIDAL";
        let encoded = "SGVsbG8gVElEQUw=";
        assert_eq!(decode_base64_str(encoded).unwrap(), text);
    }

    #[test]
    fn test_parse_bts_manifest() {
        let manifest = r#"{"mimeType":"audio/flac","urls":["https://sp-pr-cf.audio.tidal.com/1.flac"]}"#;
        let res = parse_tidal_manifest(manifest).expect("Should parse BTS");
        assert_eq!(res.init_url, None);
        assert_eq!(res.segment_urls.len(), 1);
        assert_eq!(res.segment_urls[0], "https://sp-pr-cf.audio.tidal.com/1.flac");
    }

    #[test]
    fn test_parse_dash_manifest() {
        let dash = r#"<MPD mediaPresentationDuration="PT30.000S">
            <Period>
                <AdaptationSet>
                    <Representation id="1">
                        <SegmentTemplate timescale="1000" initialization="https://example.com/init_$Number$.mp4" media="https://example.com/seg_$Number$.mp4" startNumber="1">
                            <SegmentTimeline>
                                <S d="10000" r="2"/>
                            </SegmentTimeline>
                        </SegmentTemplate>
                    </Representation>
                </AdaptationSet>
            </Period>
        </MPD>"#;
        let res = parse_tidal_manifest(dash).expect("Should parse DASH");
        assert_eq!(res.init_url, Some("https://example.com/init_1.mp4".to_string()));
        assert_eq!(res.segment_urls.len(), 3);
        assert_eq!(res.segment_urls[0], "https://example.com/seg_1.mp4");
        assert_eq!(res.segment_urls[1], "https://example.com/seg_2.mp4");
        assert_eq!(res.segment_urls[2], "https://example.com/seg_3.mp4");
    }

    #[test]
    fn test_extract_replaygain_meta_and_checked_cache() {
        let m1 = TidalState::extract_replaygain_meta(&serde_json::json!({
            "trackReplayGain": -7.54,
            "trackPeakAmplitude": 0.9912,
            "albumReplayGain": "-8.10",
            "albumPeakAmplitude": "1.0"
        }));
        assert_eq!(m1.track_gain, Some(-7.54));
        assert_eq!(m1.track_peak, Some(0.9912));
        assert_eq!(m1.album_gain, Some(-8.10));
        assert_eq!(m1.album_peak, Some(1.0));

        let m2 = TidalState::extract_replaygain_meta(&serde_json::json!({
            "replayGain": -4.2,
            "peak": 0.0
        }));
        assert_eq!(m2.track_gain, Some(-4.2));
        assert_eq!(m2.track_peak, None);
        assert_eq!(m2.album_gain, None);

        let tmp = std::env::temp_dir().join(format!("rooplayer_rg_miss_test_{}", std::process::id()));
        let st = TidalState::new(tmp.clone());
        assert!(!st.is_rg_checked_cached("track:123"));
        st.mark_rg_checked("track:123");
        assert!(st.is_rg_checked_cached("track:123"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_api_cache_load_trims_saved_file() {
        let tmp = std::env::temp_dir().join(format!("rooplayer_tidal_cache_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let now = now_unix_secs();
        let fresh_search = "https://api.tidal.com/v2/search?query=a";
        let old_search = "https://api.tidal.com/v2/search?query=b";
        let album = "https://api.tidal.com/v1/albums/1";
        let old_album = "https://api.tidal.com/v1/albums/2";
        let favorites = "https://api.tidal.com/v1/users/1/favorites/albums";
        fs::write(
            tmp.join("tidal-api-cache.json"),
            serde_json::json!({
                fresh_search: { "ts_secs": now - 60, "data": { "topHits": [1, 2], "albums": { "items": [7] } } },
                old_search: { "ts_secs": now - 2 * 86400, "data": { "albums": {} } },
                album: { "ts_secs": now - 5 * 86400, "data": { "id": 1 } },
                old_album: { "ts_secs": now - 15 * 86400, "data": { "id": 2 } },
                favorites: { "ts_secs": now - 60, "data": { "items": [] } },
            })
            .to_string(),
        )
        .unwrap();

        let st = TidalState::new(tmp.clone());
        // While the file is still loading, nothing may overwrite it
        st.api_cache_loaded.store(false, Ordering::SeqCst);
        st.put_cached_api("https://api.tidal.com/v1/albums/3".into(), serde_json::json!({ "id": 3 }));
        st.invalidate_user_cache();
        st.flush_api_cache_if_dirty();
        assert!(fs::read_to_string(tmp.join("tidal-api-cache.json")).unwrap().contains("/v1/albums/1"));

        st.load_api_cache_from_disk();
        assert_eq!(st.get_cached_api(fresh_search, 86400), Some(serde_json::json!({ "albums": { "items": [7] } })));
        assert!(st.get_stale_cached_api(old_search).is_none());
        assert!(st.get_stale_cached_api(album).is_some());
        assert!(st.get_stale_cached_api(old_album).is_none());
        assert!(st.get_stale_cached_api(favorites).is_none(), "invalidated entries must not come back");

        let saved: HashMap<String, CachedTidalEntry> =
            serde_json::from_slice(&fs::read(tmp.join("tidal-api-cache.json")).unwrap()).unwrap();
        let mut keys: Vec<&str> = saved.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec![album, "https://api.tidal.com/v1/albums/3", fresh_search]);
        assert!(!tmp.join("tidal-api-cache.json.tmp").exists());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn test_live_v2_search_with_stored_auth() {
        let Some(local_data) = dirs::data_local_dir() else { return };
        let dir = local_data.join("rooPlayer");
        let st = TidalState::new(dir);
        let auth = st.auth_data.read().unwrap().clone();
        let Some(auth_val) = auth else { return };
        let token = auth_val.get("accessToken").and_then(|v| v.as_str()).unwrap_or("");
        if token.is_empty() { return; }
        let t0 = Instant::now();
        let resp = st
            .http_client
            .get("https://api.tidal.com/v2/search?countryCode=TW&query=Audiophile+Hi-Res+Master&limit=5")
            .header("Authorization", format!("Bearer {}", token))
            .send()
            .await
            .expect("reqwest send");
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        println!("LIVE_V2_SEARCH_STATUS={} ELAPSED_MS={} BODY_LEN={}", code, t0.elapsed().as_millis(), body.len());
        assert_eq!(code, 200, "Expected 200 OK from v2/search, got {}: {}", code, &body[..body.len().min(200)]);
    }

    #[tokio::test]
    async fn test_live_album_credits_endpoint() {
        let Some(local_data) = dirs::data_local_dir() else { return };
        let dir = local_data.join("rooPlayer");
        let st = TidalState::new(dir);
        let auth = st.auth_data.read().unwrap().clone();
        let Some(auth_val) = auth else { return };
        let token = auth_val.get("accessToken").and_then(|v| v.as_str()).unwrap_or("");
        if token.is_empty() { return; }
        let cc = auth_val.get("countryCode").and_then(|v| v.as_str()).unwrap_or("TW");

        // Find one real album ID from search
        let search_url = format!("https://api.tidal.com/v2/search?countryCode={}&query=Diana+Krall&limit=3", cc);
        let s_resp = st.http_client.get(&search_url).header("Authorization", format!("Bearer {}", token)).send().await.expect("search");
        if s_resp.status().as_u16() != 200 { return; }
        let s_json: serde_json::Value = s_resp.json().await.expect("search json");
        let alb_id = s_json.pointer("/albums/items/0/id").and_then(|v| v.as_i64().map(|n| n.to_string()).or_else(|| v.as_str().map(|s| s.to_string())));
        let Some(aid) = alb_id else { println!("NO_ALBUM_ID_FROM_SEARCH"); return; };

        let ep = format!("https://api.tidal.com/v1/albums/{}/items/credits?countryCode={}&limit=10&offset=0&replace=true&includeContributors=true", aid, cc);
        let r = st.http_client.get(&ep).header("Authorization", format!("Bearer {}", token)).send().await.expect("credits req");
        let code = r.status().as_u16();
        assert_eq!(code, 200, "Expected 200 OK from /v1/albums/{}/items/credits", aid);
        let v: serde_json::Value = r.json().await.expect("credits json");
        let items = v.get("items").and_then(|x| x.as_array()).expect("items array");
        println!("LIVE_ITEMS_CREDITS STATUS={} ITEMS={}", code, items.len());
    }

    #[test]
    fn test_normalize_tidal_album_and_track_parity() {
        let raw_alb = serde_json::json!({
            "id": 987654,
            "title": "Test HiRes Album",
            "artists": [{ "id": 11, "name": "Jay Chou", "picture": "aa-bb-cc" }],
            "cover": "11-22-33",
            "releaseDate": "2023-07-15",
            "numberOfTracks": 10,
            "duration": 2400,
            "mediaMetadata": { "tags": ["HIRES_LOSSLESS"] },
            "copyright": "℗ 2023 JVR Music, under exclusive license to Sony"
        });
        let norm_alb = normalize_tidal_album_value(&raw_alb).unwrap();
        assert_eq!(norm_alb["id"], "tidal_album_987654");
        assert_eq!(norm_alb["artist"], "Jay Chou");
        assert_eq!(norm_alb["cover"], "https://resources.tidal.com/images/11/22/33/640x640.jpg");
        assert_eq!(norm_alb["year"], 2023);
        assert_eq!(norm_alb["audioQuality"], "HI_RES_LOSSLESS");
        assert_eq!(norm_alb["qualityLabel"], "Hi-Res 24-bit");
        assert_eq!(norm_alb["label"], "JVR Music,");

        let raw_trk = serde_json::json!({
            "id": 445566,
            "title": "Track One",
            "artists": [{ "name": "Jay Chou" }],
            "duration": 215,
            "trackNumber": 2,
            "volumeNumber": 1,
            "trackReplayGain": -6.25,
            "trackPeakAmplitude": 0.95
        });
        let norm_trk = normalize_tidal_track_value(&raw_trk, Some(&raw_alb)).unwrap();
        assert_eq!(norm_trk["id"], "tidal_445566");
        assert_eq!(norm_trk["audioQuality"], "HI_RES_LOSSLESS");
        assert_eq!(norm_trk["sampleRate"], 96000);
        assert_eq!(norm_trk["bitsPerSample"], 24);
        assert_eq!(norm_trk["rgTrackGain"], -6.25);
        assert_eq!(norm_trk["rgSource"], "tag");
    }
}
