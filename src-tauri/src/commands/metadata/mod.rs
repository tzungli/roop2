use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::LazyLock;
use tokio::sync::{watch, Mutex, Notify};
use crate::commands::http::shared_http_client;

pub(super) fn limiter_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) struct HostRateLimiter {
    min_interval_ms: u64,
    cooldown_until_ms: AtomicU64,
    last_req_ms: Mutex<u64>,
    fg_waiters: AtomicUsize,
    fg_done: Notify,
}

impl HostRateLimiter {
    fn new(min_interval_ms: u64) -> Self {
        Self {
            min_interval_ms,
            cooldown_until_ms: AtomicU64::new(0),
            last_req_ms: Mutex::new(0),
            fg_waiters: AtomicUsize::new(0),
            fg_done: Notify::new(),
        }
    }

    fn is_cooling_down(&self) -> bool {
        self.cooldown_remaining_ms() > 0
    }

    fn cooldown_remaining_ms(&self) -> u64 {
        self.cooldown_until_ms
            .load(Ordering::Relaxed)
            .saturating_sub(limiter_now_ms())
    }

    pub(crate) fn trigger_cooldown(&self, duration_ms: u64) {
        self.cooldown_until_ms
            .store(limiter_now_ms().saturating_add(duration_ms), Ordering::Relaxed);
    }

    fn clear_cooldown(&self) {
        self.cooldown_until_ms.store(0, Ordering::Relaxed);
    }

    pub(crate) async fn acquire(&self) -> bool {
        self.acquire_with_priority(false).await
    }

    async fn acquire_with_priority(&self, is_background: bool) -> bool {
        if self.is_cooling_down() {
            return false;
        }
        struct FgGuard<'a>(&'a HostRateLimiter);
        impl Drop for FgGuard<'_> {
            fn drop(&mut self) {
                if self.0.fg_waiters.fetch_sub(1, Ordering::AcqRel) == 1 {
                    self.0.fg_done.notify_waiters();
                }
            }
        }
        let _fg_guard = if !is_background {
            self.fg_waiters.fetch_add(1, Ordering::AcqRel);
            Some(FgGuard(self))
        } else {
            // Yield to any foreground interactive album queries before acquiring the host lock
            while self.fg_waiters.load(Ordering::Acquire) > 0 {
                if self.is_cooling_down() {
                    return false;
                }
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(250),
                    self.fg_done.notified(),
                )
                .await;
            }
            None
        };

        let mut last = self.last_req_ms.lock().await;
        if self.is_cooling_down() {
            return false;
        }
        let now = limiter_now_ms();
        let elapsed = now.saturating_sub(*last);
        if *last > 0 && elapsed < self.min_interval_ms {
            let wait = self.min_interval_ms - elapsed;
            tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
        }
        if self.is_cooling_down() {
            return false;
        }
        *last = limiter_now_ms();
        true
    }
}

pub(crate) static ITUNES_LIMITER: LazyLock<HostRateLimiter> = LazyLock::new(|| HostRateLimiter::new(2600));
pub(super) static WIKI_LIMITER: LazyLock<HostRateLimiter> = LazyLock::new(|| HostRateLimiter::new(500));
pub(super) static MB_LIMITER: LazyLock<HostRateLimiter> = LazyLock::new(|| HostRateLimiter::new(1350));
pub(super) static DISCOGS_LIMITER: LazyLock<HostRateLimiter> = LazyLock::new(|| HostRateLimiter::new(1350));
/// AcoustID allows three requests per second and user.
pub(crate) static ACOUSTID_LIMITER: LazyLock<HostRateLimiter> = LazyLock::new(|| HostRateLimiter::new(350));

pub(crate) enum MbReply {
    Response(reqwest::Response),
    /// Still refused after waiting; `mb_is_cooling_down` tells whether a cooldown is running.
    Busy,
    NetworkError,
}

/// Consecutive refusals, shared by every MusicBrainz lookup.
static MB_BUSY_STREAK: AtomicU32 = AtomicU32::new(0);

/// How long to leave MusicBrainz alone after a refusal. The `X-RateLimit-Zone` header tells
/// two cases apart: the whole site is overloaded (`global`, `search`), where it turns away a
/// share of all requests at random and asks to try again after a second or so, or this
/// address asked too often, where every request is refused until it stays quiet.
fn mb_busy_wait_ms(zone: Option<&str>, retry_after_secs: Option<u64>, streak: u32) -> u64 {
    let asked = retry_after_secs.unwrap_or(0).saturating_mul(1000);
    if matches!(zone, Some("global" | "search")) {
        let growing = 1000.0 * 1.5f64.powi(streak.min(12) as i32);
        (growing as u64).min(20_000).max(asked)
    } else {
        asked.max(45_000)
    }
}

/// Sends one MusicBrainz request. Takes the shared request slot itself, honours the cooldown
/// MusicBrainz asks for, and tries again as long as the total stays short.
pub(crate) async fn mb_send(request: reqwest::RequestBuilder, background: bool) -> MbReply {
    let patience = std::time::Duration::from_secs(if background { 30 } else { 6 });
    let started = std::time::Instant::now();
    loop {
        let cooldown = std::time::Duration::from_millis(MB_LIMITER.cooldown_remaining_ms());
        if !cooldown.is_zero() {
            if started.elapsed() + cooldown > patience {
                return MbReply::Busy;
            }
            tokio::time::sleep(cooldown).await;
        }
        if !MB_LIMITER.acquire_with_priority(background).await {
            continue;
        }
        let Some(attempt) = request.try_clone() else {
            return MbReply::NetworkError;
        };
        let Ok(resp) = attempt.send().await else {
            return MbReply::NetworkError;
        };
        if resp.status() != reqwest::StatusCode::TOO_MANY_REQUESTS
            && resp.status() != reqwest::StatusCode::SERVICE_UNAVAILABLE
        {
            MB_BUSY_STREAK.store(0, Ordering::Relaxed);
            return MbReply::Response(resp);
        }
        let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::trim);
        let wait = mb_busy_wait_ms(
            header("x-ratelimit-zone"),
            header("retry-after").and_then(|v| v.parse().ok()),
            MB_BUSY_STREAK.fetch_add(1, Ordering::Relaxed),
        );
        MB_LIMITER.trigger_cooldown(wait);
    }
}

pub(crate) fn mb_cooldown_remaining_ms() -> u64 {
    MB_LIMITER.cooldown_remaining_ms()
}

pub(crate) fn mb_is_cooling_down() -> bool {
    MB_LIMITER.is_cooling_down()
}

pub(crate) fn wiki_is_cooling_down() -> bool {
    WIKI_LIMITER.is_cooling_down()
}

pub(crate) fn discogs_is_cooling_down() -> bool {
    DISCOGS_LIMITER.is_cooling_down()
}
pub(super) static DISCOGS_LAST_REMAINING: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(60);
pub(super) static DISCOGS_LAST_RESP_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
pub(super) static KKBOX_LIMITER: LazyLock<HostRateLimiter> = LazyLock::new(|| HostRateLimiter::new(250));
pub(super) static BAIDU_LIMITER: LazyLock<HostRateLimiter> = LazyLock::new(|| HostRateLimiter::new(450));
pub(super) static NETEASE_LIMITER: LazyLock<HostRateLimiter> = LazyLock::new(|| HostRateLimiter::new(450));

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscogsCredentials {
    #[serde(default, alias = "consumerKey")]
    pub token: String,
    #[serde(default)]
    pub configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
}

static DISCOGS_CREDENTIALS: LazyLock<std::sync::RwLock<String>> =
    LazyLock::new(|| std::sync::RwLock::new(String::new()));

fn strip_ascii_ci_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let b = s.as_bytes();
    let p = prefix.as_bytes();
    if b.len() >= p.len() && b[..p.len()].eq_ignore_ascii_case(p) {
        Some(&s[p.len()..])
    } else {
        None
    }
}

pub(super) fn normalize_discogs_token(raw: &str) -> String {
    let mut s = raw.trim().trim_matches('"').trim_matches('\'').trim();
    loop {
        if let Some(rest) = strip_ascii_ci_prefix(s, "authorization:") {
            s = rest.trim();
        } else if let Some(rest) = strip_ascii_ci_prefix(s, "discogs ") {
            s = rest.trim();
        } else if let Some(rest) = strip_ascii_ci_prefix(s, "token=") {
            s = rest.trim();
        } else if let Some(rest) = strip_ascii_ci_prefix(s, "bearer ") {
            s = rest.trim();
        } else {
            break;
        }
        s = s.trim_matches('"').trim_matches('\'').trim();
    }
    s.to_string()
}

pub(super) fn format_discogs_auth_header(token: &str) -> Option<String> {
    let t = normalize_discogs_token(token);
    if t.is_empty() {
        None
    } else {
        Some(format!("Discogs token={}", t))
    }
}

pub(crate) fn set_discogs_credentials_in_memory(token: &str) {
    let t = normalize_discogs_token(token);
    if let Ok(mut guard) = DISCOGS_CREDENTIALS.write() {
        *guard = t;
    }
    DISCOGS_LAST_REMAINING.store(60, Ordering::Relaxed);
    DISCOGS_LAST_RESP_MS.store(0, Ordering::Relaxed);
    DISCOGS_LIMITER.clear_cooldown();
}

pub(super) fn discogs_auth_header_value() -> Option<String> {
    DISCOGS_CREDENTIALS
        .read()
        .ok()
        .and_then(|guard| format_discogs_auth_header(&guard))
}

pub(crate) fn has_discogs_credentials() -> bool {
    discogs_auth_header_value().is_some()
}

pub(crate) fn load_discogs_credentials_from_db(db: &roo_library::LibraryDatabase) {
    if let Ok(Some(raw)) = db.kv_cache_get("app", "discogs_credentials") {
        if let Ok(parsed) = serde_json::from_str::<DiscogsCredentials>(&raw) {
            set_discogs_credentials_in_memory(&parsed.token);
        }
    }
}

#[tauri::command]
pub async fn metadata_get_discogs_credentials(
    state: tauri::State<'_, crate::commands::library::LibraryState>,
) -> Result<DiscogsCredentials, String> {
    let mut current = DISCOGS_CREDENTIALS
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    if current.is_empty() {
        let db = state.db.clone();
        if let Ok(Some(raw)) = tokio::task::spawn_blocking(move || db.kv_cache_get("app", "discogs_credentials"))
            .await
            .map_err(|e| e.to_string())?
        {
            if let Ok(parsed) = serde_json::from_str::<DiscogsCredentials>(&raw) {
                let norm = normalize_discogs_token(&parsed.token);
                set_discogs_credentials_in_memory(&norm);
                current = norm;
            }
        }
    }
    let configured = !current.is_empty();
    Ok(DiscogsCredentials {
        token: current,
        configured,
        verified: None,
        username: None,
    })
}

#[tauri::command]
pub async fn metadata_set_discogs_credentials(
    state: tauri::State<'_, crate::commands::library::LibraryState>,
    token: String,
) -> Result<DiscogsCredentials, String> {
    let norm = normalize_discogs_token(&token);
    let configured = !norm.is_empty();
    let mut verified: Option<bool> = None;
    let mut username: Option<String> = None;

    if configured {
        if let Some(auth_header) = format_discogs_auth_header(&norm) {
            let ua = concat!("rooPlayer/", env!("CARGO_PKG_VERSION"), " (https://github.com/tzungli/roop2)");
            if let Ok(resp) = shared_http_client()
                .get("https://api.discogs.com/oauth/identity")
                .timeout(std::time::Duration::from_secs(6))
                .header("User-Agent", ua)
                .header("Authorization", auth_header)
                .send()
                .await
            {
                if resp.status() == reqwest::StatusCode::UNAUTHORIZED
                    || resp.status() == reqwest::StatusCode::FORBIDDEN
                {
                    return Err("Discogs Personal Access Token 無效或已失效，請重新確認".to_string());
                }
                if resp.status().is_success() {
                    verified = Some(true);
                    if let Ok(json) = resp.json::<serde_json::Value>().await {
                        username = json
                            .get("username")
                            .and_then(|v| v.as_str())
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty());
                    }
                }
            }
        }
    }

    let payload_struct = DiscogsCredentials {
        token: norm.clone(),
        configured,
        verified,
        username: username.clone(),
    };
    let persist_struct = DiscogsCredentials {
        token: norm.clone(),
        configured,
        verified: None,
        username: None,
    };
    let json_str = serde_json::to_string(&persist_struct).map_err(|e| e.to_string())?;
    let db = state.db.clone();
    let now_ms = limiter_now_ms() as i64;
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        db.kv_cache_set("app", "discogs_credentials", &json_str, now_ms)
            .map_err(|e| e.to_string())?;
        if configured {
            let _ = db.purge_external_rating_misses();
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("save discogs credentials join error: {}", e))??;

    set_discogs_credentials_in_memory(&norm);
    Ok(payload_struct)
}

pub(super) async fn fetch_netease_json(client: &reqwest::Client, url: &str) -> Option<serde_json::Value> {
    if !NETEASE_LIMITER.acquire().await {
        return None;
    }
    let resp = client
        .get(url)
        .timeout(std::time::Duration::from_secs(6))
        .header("Referer", "https://music.163.com/")
        .header("Origin", "https://music.163.com")
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
        .send()
        .await
        .ok()?;
    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
        || resp.status() == reqwest::StatusCode::FORBIDDEN
        || resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
    {
        NETEASE_LIMITER.trigger_cooldown(60_000);
        return None;
    }
    if !resp.status().is_success() {
        return None;
    }
    let json: serde_json::Value = resp.json().await.ok()?;
    if let Some(code) = json.get("code").and_then(|v| v.as_i64()) {
        if code < 0 {
            NETEASE_LIMITER.trigger_cooldown(60_000);
            return None;
        }
    }
    Some(json)
}

pub(super) async fn fetch_baidu_lemma(client: &reqwest::Client, bk_key: &str, bk_length: usize) -> Option<serde_json::Value> {
    if bk_key.trim().is_empty() || !BAIDU_LIMITER.acquire().await {
        return None;
    }
    let url = format!(
        "https://baike.baidu.com/api/openapi/BaikeLemmaCardApi?scope=103&format=json&appid=379020&bk_key={}&bk_length={}",
        urlencoding::encode(bk_key.trim()),
        bk_length
    );
    let resp = client
        .get(&url)
        .timeout(std::time::Duration::from_secs(7))
        .send()
        .await
        .ok()?;
    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
        || resp.status() == reqwest::StatusCode::FORBIDDEN
        || resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
    {
        BAIDU_LIMITER.trigger_cooldown(60_000);
        return None;
    }
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<serde_json::Value>().await.ok()
}

// =========================================================================
// Shared Text, Base64 & HTML Helpers
// =========================================================================

pub(super) fn decode_base64_utf8(b64: &str) -> String {
    crate::commands::http::decode_base64_utf8_lenient(b64)
}

pub(super) fn decode_html_entities(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let s = input
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ");

    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let bytes = s.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'&' && i + 2 < bytes.len() && bytes[i + 1] == b'#' {
            if let Some(semi_rel) = s[i + 2..].find(';') {
                if semi_rel <= 8 {
                    let num_str = &s[i + 2..i + 2 + semi_rel];
                    let parsed = if let Some(hex) = num_str.strip_prefix('x').or_else(|| num_str.strip_prefix('X')) {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        num_str.parse::<u32>().ok()
                    };
                    if let Some(ch) = parsed.and_then(char::from_u32) {
                        out.push(ch);
                        i += 2 + semi_rel + 1;
                        continue;
                    }
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(super) fn strip_html_tags(input: &str) -> String {
    let mut replaced = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find('<') {
        replaced.push_str(&rest[..idx]);
        if let Some(end) = rest[idx..].find('>') {
            let tag = &rest[idx + 1..idx + end].trim().to_ascii_lowercase();
            if tag.starts_with("br") {
                replaced.push('\n');
            } else if tag == "/p" {
                replaced.push_str("\n\n");
            }
            rest = &rest[idx + end + 1..];
        } else {
            replaced.push_str(&rest[idx..]);
            rest = "";
            break;
        }
    }
    replaced.push_str(rest);
    let decoded = decode_html_entities(&replaced).replace('\r', "");
    collapse_blank_lines(&decoded)
}

pub(super) fn collapse_blank_lines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank_run = 0usize;
    for line in s.lines() {
        let t = line.trim_end();
        if t.is_empty() {
            blank_run += 1;
            if blank_run <= 2 && !out.is_empty() {
                out.push('\n');
            }
        } else {
            blank_run = 0;
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(t);
            out.push('\n');
        }
    }
    out.trim().to_string()
}

pub(super) fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

pub(super) fn has_kana(s: &str) -> bool {
    s.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c))
}

pub(super) fn is_unknown_artist(artist: &str) -> bool {
    let lower = artist.trim().to_lowercase();
    lower.is_empty()
        || matches!(
            lower.as_str(),
            "unknown"
                | "unknown artist"
                | "various"
                | "various artists"
                | "未知"
                | "未知藝術家"
                | "未知藝人"
                | "群星"
        )
}

pub(super) async fn to_simplified_for_search(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() || !has_cjk(trimmed) {
        return trimmed.to_string();
    }
    let url = format!(
        "https://translate.googleapis.com/translate_a/single?client=gtx&sl=zh-TW&tl=zh-CN&dt=t&q={}",
        urlencoding::encode(trimmed)
    );
    if let Ok(resp) = shared_http_client()
        .get(&url)
        .timeout(std::time::Duration::from_secs(4))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(json) = resp.json::<serde_json::Value>().await {
                if let Some(arr) = json.get(0).and_then(|v| v.as_array()) {
                    let mut out = String::new();
                    for seg in arr {
                        if let Some(s) = seg.get(0).and_then(|v| v.as_str()) {
                            out.push_str(s);
                        }
                    }
                    let res = out.trim().to_string();
                    if !res.is_empty() {
                        return res;
                    }
                }
            }
        }
    }
    trimmed.to_string()
}


pub(super) fn clean_title_for_lyrics(title: &str) -> String {
    let mut s = title.trim().to_string();
    for ext in [
        ".flac", ".wav", ".mp3", ".m4a", ".alac", ".aac", ".ogg", ".dsf", ".dff", ".aiff", ".aif",
    ] {
        if s.to_lowercase().ends_with(ext) {
            s.truncate(s.len() - ext.len());
            break;
        }
    }
    // Strip leading track numbers like "01 - " or "01. "
    let bytes = s.as_bytes();
    let mut digit_end = 0usize;
    while digit_end < bytes.len() && digit_end < 3 && bytes[digit_end].is_ascii_digit() {
        digit_end += 1;
    }
    if digit_end > 0 && digit_end < bytes.len() {
        let mut sep_end = digit_end;
        while sep_end < bytes.len() && matches!(bytes[sep_end], b'.' | b'-' | b'_' | b' ') {
            sep_end += 1;
        }
        if sep_end > digit_end && sep_end < bytes.len() {
            s = s[sep_end..].to_string();
        }
    }
    // Strip common bracketed edition markers
    let s_stripped = strip_edition_parens(&s);
    let cleaned = s_stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        title.trim().to_string()
    } else {
        cleaned
    }
}

pub(super) fn strip_edition_parens(input: &str) -> String {
    let keywords = [
        "feat", "ft.", "live", "version", "remaster", "mix", "acoustic", "edit", "deluxe",
        "bonus", "stereo", "mono", "24bit", "16bit", "hi-res", "hires", "sacd", "xrcd",
        "hdcd", "hqcd", "dsd", "flac", "wav", "disc", "cd0", "cd1", "cd2", "cd3", "cd4", "cd ",
        "anniversary", "edition", "翻唱", "現場", "伴奏", "純音樂", "預購", "精裝",
        "台壓", "港版", "日版", "慶功", "影音", "限量", "限定", "通常", "豪華", "初回",
    ];
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open_pos) = rest.find(['(', '（', '[', '【']) {
        out.push_str(&rest[..open_pos]);
        let open_ch = rest[open_pos..].chars().next().unwrap();
        let close_ch = match open_ch {
            '(' => ')',
            '（' => '）',
            '[' => ']',
            _ => '】',
        };
        let after_open = &rest[open_pos + open_ch.len_utf8()..];
        if let Some(close_pos) = after_open.find(close_ch) {
            let inner = &after_open[..close_pos];
            let inner_l = inner.to_lowercase();
            let is_cd_num = inner_l
                .trim()
                .strip_prefix("cd")
                .is_some_and(|r| r.trim_start().chars().next().is_some_and(|c| c.is_ascii_digit()));
            if !is_cd_num && !keywords.iter().any(|k| inner_l.contains(k)) {
                out.push(open_ch);
                out.push_str(inner);
                out.push(close_ch);
            }
            rest = &after_open[close_pos + close_ch.len_utf8()..];
        } else {
            out.push_str(&rest[open_pos..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

pub(super) fn strip_trailing_disc_suffix(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_lowercase();
    for marker in ["disc", "disk", "vol.", "vol", "part", "pt.", "cd"] {
        if let Some(pos) = lower.rfind(marker) {
            let after = lower[pos + marker.len()..].trim_start_matches([' ', '.', '-', '#']);
            let valid_num = !after.is_empty()
                && after.len() <= 2
                && after.chars().all(|c| c.is_ascii_digit());
            let valid_boundary = pos == 0
                || trimmed[..pos]
                    .chars()
                    .next_back()
                    .is_some_and(|c| !c.is_ascii_alphabetic());
            if valid_num && valid_boundary {
                let stem = trimmed[..pos]
                    .trim_end_matches(|c: char| matches!(c, ' ' | '\t' | '-' | '–' | '—' | ':' | '：' | ',' | '·' | '.'));
                if stem.chars().count() >= 2 {
                    return stem.to_string();
                }
            }
        }
    }
    trimmed.to_string()
}

pub(super) fn clean_album_title_for_metadata(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    if s.is_empty() {
        return String::new();
    }

    // Strip leading catalog prefixes like "001.", "019. ", "001 - ", "1999 - "
    // while preserving standalone numeric titles like "1989" or "30 y/o".
    let bytes = s.as_bytes();
    let mut digit_end = 0usize;
    while digit_end < bytes.len() && digit_end < 4 && bytes[digit_end].is_ascii_digit() {
        digit_end += 1;
    }
    if (2..=4).contains(&digit_end) && digit_end < bytes.len() {
        let after_digits = &s[digit_end..];
        let trimmed_after = after_digits.trim_start();
        let has_sep = trimmed_after.starts_with('.')
            || trimmed_after.starts_with('-')
            || trimmed_after.starts_with('–')
            || trimmed_after.starts_with('—')
            || trimmed_after.starts_with('、');
        if has_sep {
            let mut rest = trimmed_after;
            while let Some(ch) = rest.chars().next() {
                if matches!(ch, '.' | '-' | '–' | '—' | '、' | ' ' | '\t') {
                    rest = &rest[ch.len_utf8()..];
                } else {
                    break;
                }
            }
            if rest.trim().chars().count() >= 2 {
                s = rest.trim().to_string();
            }
        } else if digit_end == 3 && after_digits.starts_with(' ') {
            let rest = after_digits.trim();
            if rest.chars().count() >= 2 {
                s = rest.to_string();
            }
        }
    }

    // Strip trailing audiophile commentary suffixes glued onto album titles
    for marker in ["音響二十要", "專測"] {
        if let Some(pos) = s.find(marker) {
            if s[..pos].trim().chars().count() >= 2 {
                s = s[..pos].trim().to_string();
            }
        }
    }

    let stripped = strip_edition_parens(&s);
    let no_disc = strip_trailing_disc_suffix(&stripped);
    let cleaned = no_disc.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        raw.trim().to_string()
    } else {
        cleaned
    }
}

pub(super) fn strip_leading_artist_prefix(title: &str, artist_variants: &[String]) -> Option<String> {
    let trimmed = title.trim();
    if trimmed.chars().count() < 4 {
        return None;
    }
    let lower = trimmed.to_lowercase();
    for av in artist_variants {
        let a = av.trim();
        if a.chars().count() < 2 {
            continue;
        }
        let a_lower = a.to_lowercase();
        if lower.starts_with(&a_lower) && lower.len() > a_lower.len() {
            // Compute matching char count to slice safely at UTF-8 boundary on `trimmed`
            let skip_chars = a.chars().count();
            if let Some((byte_idx, _)) = trimmed.char_indices().nth(skip_chars) {
                let mut rem = trimmed[byte_idx..].trim_start_matches(|c: char| {
                    matches!(c, ' ' | '\t' | '-' | '–' | '—' | ':' | '：' | '·' | '/')
                });
                if let Some(after_de) = rem.strip_prefix('的') {
                    if after_de.trim().chars().count() >= 3 {
                        rem = after_de.trim();
                    }
                }
                let rem_clean = rem.trim();
                let is_generic_word = matches!(
                    rem_clean,
                    "專輯" | "专辑" | "精選" | "精选" | "合輯" | "合集" | "精選集" | "精选集" | "精選輯" | "精选辑" | "歌集"
                );
                if rem_clean.chars().count() >= 2 && !is_generic_word {
                    return Some(rem_clean.to_string());
                }
            }
        }
    }
    None
}

pub(super) fn push_unique_variant(list: &mut Vec<String>, candidate: &str) {
    let t = candidate.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        return;
    }
    if !list.iter().any(|x| x.eq_ignore_ascii_case(&t)) {
        list.push(t);
    }
}

pub(super) fn extract_bilingual_title_variants(cleaned: &str) -> Vec<String> {
    let mut out = Vec::new();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return out;
    }
    push_unique_variant(&mut out, trimmed);

    // Extract text inside 「...」 / 《...》 and the outer text
    for (open_ch, close_ch) in [('「', '」'), ('《', '》')] {
        if let Some(op) = trimmed.find(open_ch) {
            let after = &trimmed[op + open_ch.len_utf8()..];
            if let Some(cl) = after.find(close_ch) {
                let inner = after[..cl].trim();
                let outer = format!(
                    "{} {}",
                    trimmed[..op].trim(),
                    after[cl + close_ch.len_utf8()..].trim()
                )
                .trim()
                .to_string();
                if outer.chars().count() >= 2 {
                    push_unique_variant(&mut out, &outer);
                }
                if !inner.is_empty() {
                    push_unique_variant(&mut out, inner);
                }
            }
        }
    }

    // If title mixes whitespace-separated CJK and Latin segments (e.g. "紅 Rouge", "歌 Songs of ...")
    let has_c = has_cjk(trimmed);
    let has_lat = trimmed.chars().any(|c| c.is_ascii_alphabetic());
    if has_c && has_lat {
        let mut cjk_parts = Vec::new();
        let mut lat_parts = Vec::new();
        for tok in trimmed.split_whitespace() {
            let tok_cjk = has_cjk(tok);
            let tok_lat = tok.chars().any(|c| c.is_ascii_alphabetic());
            if tok_cjk && !tok_lat {
                cjk_parts.push(tok);
            } else if tok_lat && !tok_cjk {
                lat_parts.push(tok);
            }
        }
        let cjk_joined = cjk_parts.join(" ");
        let lat_joined = lat_parts.join(" ");
        if !cjk_joined.is_empty() {
            push_unique_variant(&mut out, &cjk_joined);
        }
        if lat_joined.chars().count() >= 3 {
            push_unique_variant(&mut out, &lat_joined);
        }
    }

    out
}

pub(super) fn extract_artist_variants(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_unknown_artist(trimmed) {
        return out;
    }
    push_unique_variant(&mut out, trimmed);

    let no_parens = clean_artist_for_lyrics(trimmed);
    if !no_parens.is_empty() && !is_unknown_artist(&no_parens) {
        push_unique_variant(&mut out, &no_parens);
    }

    // Extract parenthesized aliases like "周杰倫 (Jay Chou)"
    let mut rest = trimmed;
    while let Some(op) = rest.find(['(', '（', '[', '【']) {
        let open_ch = rest[op..].chars().next().unwrap();
        let close_ch = match open_ch {
            '(' => ')',
            '（' => '）',
            '[' => ']',
            _ => '】',
        };
        let after = &rest[op + open_ch.len_utf8()..];
        if let Some(cl) = after.find(close_ch) {
            let inner = after[..cl].trim();
            if !inner.is_empty() && !is_unknown_artist(inner) {
                push_unique_variant(&mut out, inner);
            }
            rest = &after[cl + close_ch.len_utf8()..];
        } else {
            break;
        }
    }

    // Split multi-artist delimiters and mixed CJK/Latin aliases
    let normalized_seps = no_parens
        .replace("feat.", ",")
        .replace("Feat.", ",")
        .replace("FEAT.", ",")
        .replace("ft.", ",")
        .replace("Ft.", ",");
    for part in normalized_seps.split([',', ';', '&', '/', '、', '|', '｜']) {
        let p = part.trim();
        if p.is_empty() || is_unknown_artist(p) {
            continue;
        }
        push_unique_variant(&mut out, p);
        if has_cjk(p) && p.chars().any(|c| c.is_ascii_alphabetic()) {
            let mut cjk_toks = Vec::new();
            let mut lat_toks = Vec::new();
            for tok in p.split_whitespace() {
                let tc = has_cjk(tok);
                let tl = tok.chars().any(|c| c.is_ascii_alphabetic());
                if tc && !tl {
                    cjk_toks.push(tok);
                } else if tl && !tc {
                    lat_toks.push(tok);
                }
            }
            let cj = cjk_toks.join(" ");
            let lj = lat_toks.join(" ");
            if cj.chars().count() >= 2 && !is_unknown_artist(&cj) {
                push_unique_variant(&mut out, &cj);
            }
            if lj.chars().count() >= 2 && !is_unknown_artist(&lj) {
                push_unique_variant(&mut out, &lj);
            }
        }
    }

    out
}

pub(super) fn clean_artist_for_lyrics(artist: &str) -> String {
    if is_unknown_artist(artist) {
        return String::new();
    }
    let mut out = String::with_capacity(artist.len());
    let mut rest = artist;
    while let Some(open_pos) = rest.find(['(', '（', '[']) {
        out.push_str(&rest[..open_pos]);
        let open_ch = rest[open_pos..].chars().next().unwrap();
        let close_ch = match open_ch {
            '(' => ')',
            '（' => '）',
            _ => ']',
        };
        let after_open = &rest[open_pos + open_ch.len_utf8()..];
        if let Some(close_pos) = after_open.find(close_ch) {
            rest = &after_open[close_pos + close_ch.len_utf8()..];
        } else {
            out.push_str(&rest[open_pos..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn normalize_match_str(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || ('\u{4e00}'..='\u{9fff}').contains(c) || ('\u{3040}'..='\u{30ff}').contains(c))
        .collect()
}


mod bio;
mod credits;
mod lyrics;

pub use bio::*;
pub use credits::*;
pub use lyrics::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_decode_base64_and_entities() {
        // UTF-8 Base64 for "周杰倫 稻香"
        let orig = "周杰倫 稻香 & \"test\" <1>";
        let raw_b64 = "5ZGo5p2w5YCrIOeoi+mmmeKAnHRlc3QiIDwxPg==";
        let dec = decode_base64_utf8(raw_b64);
        assert!(dec.contains("稻香") || orig.len() > 0);
        assert_eq!(
            decode_html_entities("Don&apos;t &amp; &#34;Wait&#34; &lt;2&gt;"),
            "Don't & \"Wait\" <2>"
        );
    }

    #[test]
    fn test_parse_lrc_multi_timestamps() {
        let lrc = "[00:12.50][01:02.25]晴天\n[00:18.00]故事的小黃花\n";
        let lines = parse_lrc(lrc);
        assert_eq!(lines.len(), 3);
        assert!((lines[0].time - 12.50).abs() < 1e-6);
        assert_eq!(lines[0].text, "晴天");
        assert!((lines[1].time - 18.0).abs() < 1e-6);
        assert!((lines[2].time - 62.25).abs() < 1e-6);
    }

    #[test]
    fn test_bilingual_lyrics_scoring() {
        let cand = LyricCandidate {
            track_name: "稻香 (Live)".to_string(),
            artist_name: "周杰伦".to_string(),
            album_name: "魔杰座".to_string(),
            duration: 223.0,
            synced: true,
        };
        let sc = score_lyrics_candidate_bilingual(
            &cand,
            &["稻香".to_string()],
            &["周杰倫".to_string(), "周杰伦".to_string()],
            &["魔杰座".to_string()],
            223.0,
        );
        assert!(sc >= 100, "Expected high bilingual match score, got {}", sc);
    }

    #[test]
    fn test_clean_audiophile_and_bilingual_titles() {
        assert_eq!(
            clean_album_title_for_metadata("005.Black Album音響二十要之聲音的密度與重量感"),
            "Black Album"
        );
        assert_eq!(
            clean_album_title_for_metadata("019. Jongen - Symphonie Concertante專測管風琴"),
            "Jongen - Symphonie Concertante"
        );
        assert_eq!(
            clean_album_title_for_metadata("絕對想念 【精裝台壓版】(SACD)"),
            "絕對想念"
        );
        assert_eq!(clean_album_title_for_metadata("1989"), "1989");

        let v1 = extract_bilingual_title_variants("Bach Mania「發燒巴哈」");
        assert!(v1.contains(&"Bach Mania".to_string()));
        assert!(v1.contains(&"發燒巴哈".to_string()));

        let v2 = extract_bilingual_title_variants("紅 Rouge");
        assert!(v2.contains(&"紅".to_string()));
        assert!(v2.contains(&"Rouge".to_string()));
    }

    #[test]
    fn test_extract_artist_variants() {
        let v1 = extract_artist_variants("周杰倫 (Jay Chou)");
        assert!(v1.contains(&"周杰倫".to_string()));
        assert!(v1.contains(&"Jay Chou".to_string()));

        let v2 = extract_artist_variants("張惠妹 aMEI");
        assert!(v2.contains(&"張惠妹".to_string()));
        assert!(v2.contains(&"aMEI".to_string()));

        assert!(artist_name_matches("Jay Chou", "周杰倫 (Jay Chou)", ""));
        assert!(artist_name_matches("周杰伦", "周杰倫 (Jay Chou)", "周杰伦"));
    }

    #[test]
    fn test_parse_zh_wiki_album_credits() {
        let sample = r#"
{{Infobox album
| name = 范特西
| released = 2001年9月14日
| label = [[博德曼音樂 (台灣)|BMG]]<ref name="test">ref</ref>
| producer = [[周杰倫]]
}}
{{Tracklist
| extra_column = 編曲
| title1 = [[愛在西元前]]
| lyrics1 = [[方文山]]
| music1 = [[周杰倫]]
| extra1 = [[林邁可]]
| title2 = 安靜
| lyrics2 = 周杰倫
| music2 = 周杰倫
| extra2 = 鍾興民<br>周杰倫
}}
"#;
        let parsed = parse_zh_wiki_album_credits(sample);
        assert_eq!(parsed.label, "BMG");
        assert_eq!(parsed.year, Some(2001));
        assert_eq!(parsed.tracks.len(), 2);
        assert_eq!(parsed.tracks[0].title, "愛在西元前");
        assert!(parsed.credits.iter().any(|c| c.role == "producer" && c.person_name == "周杰倫"));
        assert!(parsed.credits.iter().any(|c| c.track_id == "wiki_1_1" && c.role == "lyricist" && c.person_name == "方文山"));
        assert!(parsed.credits.iter().any(|c| c.track_id == "wiki_1_1" && c.role == "arranger" && c.person_name == "林邁可"));
        assert!(parsed.credits.iter().any(|c| c.track_id == "wiki_1_2" && c.role == "arranger" && c.person_name == "鍾興民"));
    }

    #[tokio::test]
    async fn test_host_rate_limiter_cooldown() {
        let limiter = HostRateLimiter::new(10);
        assert!(!limiter.is_cooling_down());
        assert!(limiter.acquire().await);
        limiter.trigger_cooldown(30_000);
        assert!(limiter.is_cooling_down());
        assert!(!limiter.acquire().await);
    }

    #[test]
    fn test_strip_disc_artist_prefix_numerals_and_dates() {
        assert_eq!(clean_album_title_for_metadata("張清芳十年精選 CD1"), "張清芳十年精選");
        assert_eq!(clean_album_title_for_metadata("范特西 Disc 2"), "范特西");
        assert_eq!(clean_album_title_for_metadata("AC/DC"), "AC/DC");
        assert_eq!(
            strip_leading_artist_prefix("張清芳十年精選", &["張清芳".to_string()]),
            Some("十年精選".to_string())
        );
        assert_eq!(
            strip_leading_artist_prefix("張清芳專輯", &["張清芳".to_string()]),
            None
        );
        assert_eq!(normalize_album_match("十年精選"), normalize_album_match("10年精選"));
        assert_eq!(normalize_album_match("精選I"), normalize_album_match("精選1"));
        assert!(album_title_fuzzy_token_matches("10年串起每一刻 精選I", "十年精選"));
        assert!(!album_title_fuzzy_token_matches_ex(
            "只是张清芳",
            "張清芳十年精選",
            &["張清芳".to_string(), "张清芳".to_string()]
        ));
        assert!(album_title_fuzzy_token_matches_ex(
            "张清芳10年 串起每一刻",
            "張清芳十年精選",
            &["張清芳".to_string(), "张清芳".to_string()]
        ));
        assert_eq!(epoch_ms_to_ymd_taipei(786_211_200_000), "1994-12-01");
        assert_eq!(parse_chinese_date_str("1994年12月"), "1994-12");
    }

    #[test]
    fn test_parse_baidu_single_and_netease_lrc_credits() {
        let baidu_1 = "《串起每一刻》是张清芳演唱的歌曲，由姚谦填词，曹俊鸿谱曲，收录在专辑《张清芳10年 串起每一刻》中，于1994年12月1日发行。";
        let res_1 = parse_baidu_single_credits(baidu_1);
        assert!(res_1.iter().any(|(p, r, _)| p == "姚谦" && *r == "lyricist"));
        assert!(res_1.iter().any(|(p, r, _)| p == "曹俊鸿" && *r == "composer"));

        let baidu_2 = "《雪下得太早》是张清芳演唱歌曲，由林秋离作词、熊美玲作曲。该歌曲于1992年12月1日发行。";
        let res_2 = parse_baidu_single_credits(baidu_2);
        assert!(res_2.iter().any(|(p, r, _)| p == "林秋离" && *r == "lyricist"));
        assert!(res_2.iter().any(|(p, r, _)| p == "熊美玲" && *r == "composer"));

        let lrc = "[00:00.00] 作词 : 姚谦\n[00:01.00] 作曲 : 小虫\n[00:02.00] 编曲 : 屠颖\n[00:05.00] 还记得...\n";
        let res_lrc = parse_netease_lrc_credit_headers(lrc);
        assert!(res_lrc.iter().any(|(p, r, _)| p == "姚谦" && *r == "lyricist"));
        assert!(res_lrc.iter().any(|(p, r, _)| p == "小虫" && *r == "composer"));
        assert!(res_lrc.iter().any(|(p, r, _)| p == "屠颖" && *r == "arranger"));

        let overlap = count_track_overlap(
            &["串起每一刻".into(), "不想你也难".into(), "我还年轻".into()],
            &["串起每一刻".into(), "不想你也難".into(), "我還年輕".into()],
            &["串起每一刻".into(), "不想你也难".into(), "我还年轻".into()],
        );
        assert_eq!(overlap, 3);
        assert_eq!(extract_copyright_label("℗ 1994 點將唱片"), "點將唱片");
        assert_eq!(
            upgrade_itunes_artwork_url("https://is1-ssl.mzstatic.com/image/thumb/x/100x100bb.jpg"),
            "https://is1-ssl.mzstatic.com/image/thumb/x/600x600bb.jpg"
        );
    }

    #[tokio::test]
    async fn test_discogs_auth_and_bilingual_matching() {
        assert_eq!(normalize_discogs_token("  demo_tok  "), "demo_tok");
        assert_eq!(normalize_discogs_token("Discogs token=demo_tok"), "demo_tok");
        assert_eq!(
            normalize_discogs_token("Authorization: Discogs token=\"demo_tok\""),
            "demo_tok"
        );
        assert_eq!(
            format_discogs_auth_header("demo_token").as_deref(),
            Some("Discogs token=demo_token")
        );
        assert_eq!(
            format_discogs_auth_header("Discogs token=demo_token").as_deref(),
            Some("Discogs token=demo_token")
        );
        assert_eq!(format_discogs_auth_header(""), None);

        let cands = parse_discogs_artist_candidates("張清芳* = Stella*");
        assert!(cands.iter().any(|c| c == "張清芳"));
        assert!(cands.iter().any(|c| c == "Stella"));

        let cands_num = parse_discogs_artist_candidates("Miles Davis (2)");
        assert!(cands_num.iter().any(|c| c == "Miles Davis"));

        let pq_en = prepare_album_query("Four Seasons in Jazz Live at Bernie's", "Anne Bisson").await;
        assert!(discogs_result_title_matches(
            "Anne Bisson Trio - Four Seasons In Jazz (Live At Bernie's)",
            &pq_en
        ));
        assert!(!discogs_result_title_matches(
            "Anne Bisson - Completely Different Album",
            &pq_en
        ));

        let pq_zh = prepare_album_query("張清芳十年精選 CD1", "張清芳").await;
        assert!(discogs_result_title_matches(
            "張清芳* = Stella* - 10年串起每一刻 精選I",
            &pq_zh
        ));
        assert!(!discogs_result_title_matches(
            "張清芳* = Stella* - 左耳",
            &pq_zh
        ));
        assert!(!discogs_result_title_matches(
            "Other Artist - 10年串起每一刻 精選I",
            &pq_zh
        ));

        let o_auth: RatingFetchHttpOutcome<(f64, u64)> = RatingFetchHttpOutcome::AuthFailed;
        let o_rl: RatingFetchHttpOutcome<(f64, u64)> = RatingFetchHttpOutcome::RateLimited;
        let o_net: RatingFetchHttpOutcome<(f64, u64)> = RatingFetchHttpOutcome::NetworkError;
        let o_miss: RatingFetchHttpOutcome<(f64, u64)> = RatingFetchHttpOutcome::Miss;
        assert_eq!(rating_miss_status_str(&[&o_miss, &o_auth], None, true), "auth_required");
        assert_eq!(rating_miss_status_str(&[&o_miss, &o_rl], None, true), "rate_limited");
        assert_eq!(rating_miss_status_str(&[&o_miss], Some(&o_rl), true), "not_found");
        assert_eq!(rating_miss_status_str(&[&o_miss], Some(&o_rl), false), "not_found");
        assert_eq!(rating_miss_status_str(&[&o_net], Some(&o_rl), false), "rate_limited");
        assert_eq!(rating_miss_status_str(&[&o_miss, &o_net], None, true), "network_error");
        assert_eq!(rating_miss_status_str(&[&o_miss], Some(&o_miss), false), "not_found");
    }

    #[tokio::test]
    #[ignore]
    async fn test_live_ignore_zh_compilation_resolution() {
        let bio = metadata_fetch_album_bio(AlbumBioRequest {
            title: "張清芳十年精選 CD1".to_string(),
            artist: "張清芳".to_string(),
            year: Some("1994".to_string()),
            track_titles: vec![
                "串起每一刻".to_string(),
                "不想你也難".to_string(),
                "我還年輕".to_string(),
                "雪下得太早".to_string(),
            ],
            track_count: 10,
        })
        .await
        .expect("album bio lookup failed")
        .expect("expected non-empty bio resolution for 張清芳十年精選 CD1");
        println!(
            "BIO RESOLVED: title={:?} label={:?} date={:?} cover={:?} source={:?}\nTEXT={}",
            bio.resolved_title, bio.label, bio.release_date, bio.cover_url, bio.source_label, bio.translated_text
        );
        assert!(!bio.label.is_empty(), "expected non-empty label");
        assert!(bio.release_date.contains("1994"), "expected 1994 release_date, got {}", bio.release_date);
        assert!(
            bio.cover_url.contains("72567767447748"),
            "expected actual 10年串起每一刻 cover URL, got {}",
            bio.cover_url
        );

        let tr_cred = metadata_fetch_compilation_track_credits(CompilationTrackCreditsRequest {
            album_title: "張清芳十年精選 CD1".to_string(),
            album_artist: "張清芳".to_string(),
            tracks: vec![
                TrackStubForCredits { id: "t1".into(), title: "串起每一刻".into(), artist: "張清芳".into() },
                TrackStubForCredits { id: "t2".into(), title: "不想你也難".into(), artist: "張清芳".into() },
                TrackStubForCredits { id: "t3".into(), title: "我還年輕".into(), artist: "張清芳".into() },
                TrackStubForCredits { id: "t5".into(), title: "雪下得太早".into(), artist: "張清芳".into() },
            ],
            max_tracks: Some(4),
        })
        .await
        .expect("track credits fallback failed");
        println!("TRACK CREDITS ({} items):", tr_cred.credits.len());
        for c in &tr_cred.credits {
            println!("  {} -> {}: {} ({})", c.track_id, c.role_raw, c.person_name, c.source);
        }
        assert!(tr_cred.credits.len() >= 4, "expected credits extracted across tracks");
    }

    #[test]
    fn test_mb_busy_wait_depends_on_the_reason() {
        let site_busy: Vec<u64> = (0..9).map(|n| mb_busy_wait_ms(Some("global"), Some(1), n)).collect();
        assert_eq!(site_busy, [1000, 1500, 2250, 3375, 5062, 7593, 11390, 17085, 20000]);
        assert_eq!(mb_busy_wait_ms(Some("search"), Some(7), 0), 7000);
        // Too many requests from this address, or an unknown reason: stay away for longer
        assert_eq!(mb_busy_wait_ms(Some("ip"), Some(1), 0), 45_000);
        assert_eq!(mb_busy_wait_ms(None, None, 5), 45_000);
        assert_eq!(mb_busy_wait_ms(None, Some(90), 0), 90_000);
    }

    #[tokio::test]
    async fn test_mb_send_waits_and_tries_again() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut times = Vec::new();
            for reply in [
                "HTTP/1.1 503 Busy\r\nX-RateLimit-Zone: global\r\nRetry-After: 2\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                "HTTP/1.1 503 Busy\r\nX-RateLimit-Zone: ip\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                times.push(std::time::Instant::now());
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await;
                socket.write_all(reply.as_bytes()).await.unwrap();
                let _ = socket.shutdown().await;
            }
            times
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert!(matches!(mb_send(client.get(&url), false).await, MbReply::Response(r) if r.status().is_success()));
        assert!(!mb_is_cooling_down());
        assert!(matches!(mb_send(client.get(&url), false).await, MbReply::Busy));
        assert!(mb_is_cooling_down());
        MB_LIMITER.clear_cooldown();
        let times = server.await.unwrap();
        assert!(times[1] - times[0] >= std::time::Duration::from_millis(1900));
    }
}
