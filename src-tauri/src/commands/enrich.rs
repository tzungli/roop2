use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

use roo_library::{
    build_search_queries_for_album, canonical_album_key, canonicalize_genre,
    clean_album_title_for_search, compute_tracklist_overlap_count, escape_lucene_term,
    extract_core_work_title, extract_musicbrainz_release_credits, fold_traditional_to_simplified,
    has_deep_credit_role, is_generic_or_unknown_artist, is_unknown_artist_label,
    map_remote_credits_to_local_tracks, normalize_credit_roles,
    normalize_person_name, now_unix_secs, score_album_candidate,
    AlbumCandidateStub, AlbumCreditsLookupInput, AlbumStatusInput, CreditRecord,
    LibraryDatabase, MatchTrackRef, RawRemoteCredit, TrackPatch,
};

use crate::commands::http::shared_http_client;
use crate::commands::library::{run_local_credits_backfill_batch, LibraryState};
use crate::commands::metadata::{
    discogs_is_cooling_down, mb_acquire_with_priority, mb_is_cooling_down, mb_trigger_cooldown,
    metadata_fetch_album_rating, metadata_fetch_compilation_track_credits,
    metadata_fetch_online_genre, metadata_fetch_wiki_album_credits, metadata_find_artist_by_album,
    wiki_is_cooling_down, CompilationTrackCreditsRequest, TrackStubForCredits,
};
use crate::commands::tidal::{TidalBgApiError, TidalState};

const CREDIT_MISS_CACHE_KEY: &str = "roo_local_credit_misses_v1";
const CREDIT_MISS_TTL_SECS: u64 = 14 * 86_400;
const TIDAL_ALBUM_CACHE_SECS: u64 = 14 * 86_400;
const ONLINE_GENRE_CACHE_KEY: &str = "rooplayer_online_album_genres_v2";
const ONLINE_GENRE_MISS_TTL_SECS: u64 = 30 * 86_400;
const RESOLVED_ARTISTS_CACHE_KEY: &str = "rooplayer_resolved_artists";
const EXT_RATING_HIT_TTL_SECS: u64 = 30 * 86_400;
const EXT_RATING_MISS_TTL_SECS: u64 = 7 * 86_400;

pub struct EnrichControlState {
    pub credits_backfill_running: AtomicBool,
    pub credits_backfill_cancel: std::sync::Mutex<Option<Arc<AtomicBool>>>,
    /// Set when a start request arrives while a scan is running (e.g. after an import),
    /// so the running scan picks up the new albums.
    pub credits_rescan_requested: AtomicBool,
    pub genre_backfill_running: AtomicBool,
    pub genre_backfill_cancel: std::sync::Mutex<Option<Arc<AtomicBool>>>,
    pub artist_resolve_running: AtomicBool,
    pub ratings_backfill_running: AtomicBool,
    pub ratings_backfill_cancel: std::sync::Mutex<Option<Arc<AtomicBool>>>,
    pub album_detail_enrich_seq: AtomicU64,
}

impl EnrichControlState {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            credits_backfill_running: AtomicBool::new(false),
            credits_backfill_cancel: std::sync::Mutex::new(None),
            credits_rescan_requested: AtomicBool::new(false),
            genre_backfill_running: AtomicBool::new(false),
            genre_backfill_cancel: std::sync::Mutex::new(None),
            artist_resolve_running: AtomicBool::new(false),
            ratings_backfill_running: AtomicBool::new(false),
            ratings_backfill_cancel: std::sync::Mutex::new(None),
            album_detail_enrich_seq: AtomicU64::new(0),
        })
    }

    pub fn cancel_credits_backfill(&self) {
        if let Ok(guard) = self.credits_backfill_cancel.lock() {
            if let Some(flag) = guard.as_ref() {
                flag.store(true, Ordering::SeqCst);
            }
        }
    }

    pub fn cancel_genre_backfill(&self) {
        if let Ok(guard) = self.genre_backfill_cancel.lock() {
            if let Some(flag) = guard.as_ref() {
                flag.store(true, Ordering::SeqCst);
            }
        }
    }

    pub fn cancel_ratings_backfill(&self) {
        if let Ok(guard) = self.ratings_backfill_cancel.lock() {
            if let Some(flag) = guard.as_ref() {
                flag.store(true, Ordering::SeqCst);
            }
        }
    }

    pub fn cancel_all(&self) {
        self.album_detail_enrich_seq.fetch_add(1, Ordering::SeqCst);
        self.cancel_credits_backfill();
        self.cancel_genre_backfill();
        self.cancel_ratings_backfill();
    }
}

struct CreditsProgressGuard<'a> {
    flag: &'a AtomicBool,
    app: AppHandle,
    is_silent: bool,
    completed: bool,
}

impl<'a> Drop for CreditsProgressGuard<'a> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
        if !self.completed {
            let _ = self.app.emit(
                "library:creditsScanProgress",
                serde_json::json!({
                    "running": false,
                    "message": "",
                    "summary": serde_json::Value::Null,
                    "silent": self.is_silent,
                }),
            );
        }
    }
}

struct FlagGuard<'a> {
    flag: &'a AtomicBool,
}

impl<'a> Drop for FlagGuard<'a> {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrichTrackInput {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album_artist: String,
    #[serde(default)]
    pub track_number: u32,
    #[serde(default)]
    pub disc_number: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrichAlbumRequest {
    #[serde(default)]
    pub album_key: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album_artist: String,
    #[serde(default)]
    pub year: Option<u32>,
    #[serde(default)]
    pub cover_path: Option<String>,
    #[serde(default)]
    pub is_tidal_album: bool,
    #[serde(default)]
    pub tidal_album_id: Option<String>,
    #[serde(default)]
    pub tracks: Vec<EnrichTrackInput>,
    #[serde(default)]
    pub force_refresh: bool,
    #[serde(default = "default_true")]
    pub allow_tidal: bool,
    #[serde(default = "default_true")]
    pub allow_wiki: bool,
    #[serde(default = "default_true")]
    pub allow_musicbrainz: bool,
    #[serde(default = "default_true")]
    pub allow_track_fallback: bool,
    #[serde(default)]
    pub skip_album_level_tidal: bool,
    #[serde(default)]
    pub interactive: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchedAlbumHit {
    pub label: Option<String>,
    pub year: Option<u32>,
    pub copyright: Option<String>,
    /// Labels read from TIDAL are only used while the player is open and are not stored.
    #[serde(skip)]
    pub from_tidal: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrichAlbumResponse {
    pub aborted: bool,
    pub source: Option<String>,
    pub credits: Vec<CreditRecord>,
    pub hit: Option<MatchedAlbumHit>,
    pub tidal_rate_limited: bool,
    pub wiki_rate_limited: bool,
    pub mb_rate_limited: bool,
    pub saved: bool,
    /// Providers that failed with a network error (not a rate limit) during this lookup.
    #[serde(skip)]
    pub network_failed: ProviderSet,
}

/// One flag per online credit provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProviderSet {
    pub tidal: bool,
    pub wiki: bool,
    pub mb: bool,
}

impl ProviderSet {
    fn any(self) -> bool {
        self.tidal || self.wiki || self.mb
    }

    fn and(self, other: Self) -> Self {
        Self {
            tidal: self.tidal && other.tidal,
            wiki: self.wiki && other.wiki,
            mb: self.mb && other.mb,
        }
    }

    fn without(self, other: Self) -> Self {
        Self {
            tidal: self.tidal && !other.tidal,
            wiki: self.wiki && !other.wiki,
            mb: self.mb && !other.mb,
        }
    }
}

/// Backoff for one provider. The first pause is `base_secs`; it grows while the provider
/// stays unavailable, so an overloaded service only sees an occasional probe.
#[derive(Debug, Clone)]
struct ProviderPause {
    base_secs: u64,
    until: u64,
    hits: usize,
    net_errors: u32,
}

impl ProviderPause {
    const LONGER_PAUSES: [u64; 3] = [120, 300, 600];
    const NET_ERRORS_BEFORE_PAUSE: u32 = 3;

    fn new(base_secs: u64) -> Self {
        Self { base_secs, until: 0, hits: 0, net_errors: 0 }
    }

    fn on_busy(&mut self, now: u64) {
        let secs = match self.hits {
            0 => self.base_secs,
            n => Self::LONGER_PAUSES[(n - 1).min(Self::LONGER_PAUSES.len() - 1)],
        };
        self.hits += 1;
        self.until = now + secs;
    }

    fn on_network_error(&mut self, now: u64) {
        self.net_errors += 1;
        if self.net_errors >= Self::NET_ERRORS_BEFORE_PAUSE {
            self.on_busy(now);
        }
    }

    fn on_ok(&mut self) {
        self.hits = 0;
        self.net_errors = 0;
        self.until = 0;
    }
}

/// Albums that only wait for a busy provider are listed separately, so the remaining count
/// keeps falling while the other providers make progress.
fn lookup_progress_message(remaining: usize, total: usize) -> String {
    match total.saturating_sub(remaining) {
        0 => format!("正在比對線上資料庫（剩餘 {} 張專輯）...", remaining),
        waiting => format!("正在比對線上資料庫（剩餘 {} 張專輯，另有 {} 張等候忙碌的資料庫）...", remaining, waiting),
    }
}

struct PendingCreditAlbum {
    req: EnrichAlbumRequest,
    needs: ProviderSet,
}

/// Albums still waiting for an online lookup. An album leaves the queue only once every
/// provider it needs has answered, and a busy provider never holds up albums that
/// another provider can serve.
struct CreditLookupQueue {
    items: VecDeque<PendingCreditAlbum>,
}

impl CreditLookupQueue {
    fn len(&self) -> usize {
        self.items.len()
    }

    /// First album that one of the `ready` providers can serve.
    fn next(&self, ready: ProviderSet) -> Option<(usize, ProviderSet)> {
        self.items.iter().enumerate().find_map(|(i, item)| {
            let usable = item.needs.and(ready);
            usable.any().then_some((i, usable))
        })
    }

    fn count_ready(&self, ready: ProviderSet) -> usize {
        self.items.iter().filter(|it| it.needs.and(ready).any()).count()
    }

    fn needed(&self) -> ProviderSet {
        self.items.iter().fold(ProviderSet::default(), |acc, it| ProviderSet {
            tidal: acc.tidal || it.needs.tidal,
            wiki: acc.wiki || it.needs.wiki,
            mb: acc.mb || it.needs.mb,
        })
    }

    /// Records which providers answered for the album; `found` ends its lookup.
    fn settle(&mut self, idx: usize, answered: ProviderSet, found: bool) {
        let Some(item) = self.items.get_mut(idx) else {
            return;
        };
        item.needs = item.needs.without(answered);
        if found || !item.needs.any() {
            self.items.remove(idx);
        }
    }

    fn drop_tidal(&mut self) {
        for item in &mut self.items {
            item.needs.tidal = false;
        }
        self.items.retain(|it| it.needs.any());
    }
}

#[inline]
fn has_cjk_str(s: &str) -> bool {
    s.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

#[inline]
fn is_generic_local_placeholder(clean_title: &str, artist: &str) -> bool {
    let lower = clean_title.trim().to_ascii_lowercase();
    let is_placeholder_title = lower == "unknown"
        || lower == "unknown album"
        || lower.starts_with("test cd")
        || lower.starts_with("testcd");
    is_placeholder_title && is_generic_or_unknown_artist(artist)
}

fn build_local_artist_pool(
    album_artist: &str,
    track_artists: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push_art = |s: &str| -> bool {
        if out.len() >= 12 {
            return false;
        }
        let t = s.trim();
        if !t.is_empty() && !is_generic_or_unknown_artist(t) && seen.insert(t.to_lowercase()) {
            out.push(t.to_string());
        }
        out.len() < 12
    };
    push_art(album_artist);
    for ta in track_artists {
        if !push_art(ta) {
            break;
        }
    }
    out
}

fn build_match_track_refs(tracks: &[EnrichTrackInput]) -> Vec<MatchTrackRef> {
    tracks
        .iter()
        .map(|t| MatchTrackRef {
            id: t.id.clone(),
            title: t.title.clone(),
            track_number: t.track_number,
            disc_number: t.disc_number,
        })
        .collect()
}

fn extract_year_prefix(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.len() >= 4 && trimmed.as_bytes()[..4].iter().all(|b| b.is_ascii_digit()) {
        trimmed[..4].parse::<u32>().ok().filter(|&y| (1900..=2100).contains(&y))
    } else {
        None
    }
}

fn extract_tidal_credits_list(
    groups: &[serde_json::Value],
    track_id: &str,
    album_key: &str,
    now: u64,
    out: &mut Vec<CreditRecord>,
    seen: &mut HashSet<String>,
) {
    for grp in groups {
        let Some(obj) = grp.as_object() else {
            continue;
        };
        if let Some(contributors) = obj.get("contributors").and_then(|v| v.as_array()) {
            let raw_role = obj
                .get("type")
                .or_else(|| obj.get("role"))
                .and_then(|v| v.as_str())
                .unwrap_or("Contributor")
                .trim();
            let roles = normalize_credit_roles(raw_role);
            if roles.is_empty() {
                continue;
            }
            for c in contributors {
                let name = c
                    .get("name")
                    .or_else(|| c.get("title"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let norm = normalize_person_name(name);
                if norm.is_empty() {
                    continue;
                }
                for role in &roles {
                    let key = format!("{}||{}||{}", track_id, norm, role);
                    if !seen.insert(key) {
                        continue;
                    }
                    out.push(CreditRecord {
                        track_id: track_id.to_string(),
                        album_key: album_key.to_string(),
                        person_name: name.to_string(),
                        person_norm: norm.clone(),
                        role: (*role).to_string(),
                        role_raw: raw_role.to_string(),
                        source: "tidal".to_string(),
                        updated_at: now,
                    });
                }
            }
            continue;
        }

        let flat_name = obj.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
        let flat_norm = normalize_person_name(flat_name);
        if flat_norm.is_empty() {
            continue;
        }
        let flat_role = obj
            .get("role")
            .or_else(|| obj.get("type"))
            .and_then(|v| v.as_str())
            .unwrap_or("Contributor")
            .trim();
        let raw_role = if flat_role.is_empty() { "Contributor" } else { flat_role };
        for role in normalize_credit_roles(raw_role) {
            let key = format!("{}||{}||{}", track_id, flat_norm, role);
            if !seen.insert(key) {
                continue;
            }
            out.push(CreditRecord {
                track_id: track_id.to_string(),
                album_key: album_key.to_string(),
                person_name: flat_name.to_string(),
                person_norm: flat_norm.clone(),
                role: role.to_string(),
                role_raw: raw_role.to_string(),
                source: "tidal".to_string(),
                updated_at: now,
            });
        }
    }
}

fn process_tidal_items_credits(
    items: &[serde_json::Value],
    album_key: &str,
    now: u64,
    out: &mut Vec<CreditRecord>,
    seen: &mut HashSet<String>,
) {
    for entry in items {
        let Some(entry_obj) = entry.as_object() else {
            continue;
        };
        let tr = entry_obj.get("item").unwrap_or(entry);
        let tid_raw = tr
            .get("id")
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let clean_tid = tid_raw.trim().trim_start_matches("tidal_").to_string();
        let track_id = if clean_tid.is_empty() {
            String::new()
        } else {
            format!("tidal_{}", clean_tid)
        };

        if let Some(artists) = tr.get("artists").and_then(|v| v.as_array()) {
            for ar in artists {
                let ar_name = ar.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
                let ar_norm = normalize_person_name(ar_name);
                if ar_norm.is_empty() {
                    continue;
                }
                let ar_role = ar
                    .get("type")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Artist");
                let key = format!("{}||{}||artist", track_id, ar_norm);
                if seen.insert(key) {
                    out.push(CreditRecord {
                        track_id: track_id.clone(),
                        album_key: album_key.to_string(),
                        person_name: ar_name.to_string(),
                        person_norm: ar_norm,
                        role: "artist".to_string(),
                        role_raw: ar_role.to_string(),
                        source: "tidal".to_string(),
                        updated_at: now,
                    });
                }
            }
        }

        if let Some(arr) = entry_obj.get("credits").and_then(|v| v.as_array()) {
            extract_tidal_credits_list(arr, &track_id, album_key, now, out, seen);
        }
        if let Some(arr) = tr.get("credits").and_then(|v| v.as_array()) {
            extract_tidal_credits_list(arr, &track_id, album_key, now, out, seen);
        }
        if let Some(arr) = tr.get("contributors").and_then(|v| v.as_array()) {
            extract_tidal_credits_list(arr, &track_id, album_key, now, out, seen);
        }
    }
}

pub async fn fetch_tidal_album_credits_internal(
    tidal: &TidalState,
    raw_album_id: &str,
    album_key: &str,
    artist_hint: &str,
    skip_album_level: bool,
    cache_ttl_secs: u64,
) -> Result<Vec<CreditRecord>, TidalBgApiError> {
    let (_, cc) = tidal.has_auth_token().ok_or(TidalBgApiError::AuthExpired)?;
    let clean_id = raw_album_id
        .trim()
        .trim_start_matches("tidal_album_")
        .trim_start_matches("tidal_");
    if clean_id.is_empty() {
        return Ok(Vec::new());
    }
    let cc_enc = urlencoding::encode(&cc);
    let now = now_unix_secs();
    let mut credits = Vec::new();
    let mut seen = HashSet::new();

    let url1 = format!(
        "https://api.tidal.com/v1/albums/{}/items/credits?limit=100&offset=0&replace=true&includeContributors=true&countryCode={}",
        clean_id, cc_enc
    );
    match tidal.bg_fetch_json(&url1, cache_ttl_secs).await {
        Ok(res) => {
            if let Some(items) = res.get("items").and_then(|v| v.as_array()) {
                process_tidal_items_credits(items, album_key, now, &mut credits, &mut seen);
                let total = res
                    .get("totalNumberOfItems")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(items.len() as u64) as usize;
                if total > items.len() && items.len() >= 100 {
                    let url2 = format!(
                        "https://api.tidal.com/v1/albums/{}/items/credits?limit=100&offset=100&replace=true&includeContributors=true&countryCode={}",
                        clean_id, cc_enc
                    );
                    if let Ok(page2) = tidal.bg_fetch_json(&url2, cache_ttl_secs).await {
                        if let Some(items2) = page2.get("items").and_then(|v| v.as_array()) {
                            process_tidal_items_credits(items2, album_key, now, &mut credits, &mut seen);
                        }
                    }
                }
            }
            if !skip_album_level {
                let alb_url = format!(
                    "https://api.tidal.com/v1/albums/{}/credits?includeContributors=true&countryCode={}",
                    clean_id, cc_enc
                );
                if let Ok(alb_res) = tidal.bg_fetch_json(&alb_url, cache_ttl_secs).await {
                    if let Some(arr) = alb_res.as_array() {
                        extract_tidal_credits_list(arr, "", album_key, now, &mut credits, &mut seen);
                    } else if let Some(arr) = alb_res.get("credits").and_then(|v| v.as_array()) {
                        extract_tidal_credits_list(arr, "", album_key, now, &mut credits, &mut seen);
                    }
                }
            }
        }
        Err(TidalBgApiError::RateLimited(d)) => return Err(TidalBgApiError::RateLimited(d)),
        Err(TidalBgApiError::AuthExpired) => return Err(TidalBgApiError::AuthExpired),
        Err(_) => {
            let fallback_url = format!(
                "https://api.tidal.com/v1/albums/{}/credits?includeContributors=true&countryCode={}",
                clean_id, cc_enc
            );
            match tidal.bg_fetch_json(&fallback_url, cache_ttl_secs).await {
                Ok(fb) => {
                    if let Some(arr) = fb.as_array() {
                        extract_tidal_credits_list(arr, "", album_key, now, &mut credits, &mut seen);
                    } else if let Some(arr) = fb.get("credits").and_then(|v| v.as_array()) {
                        extract_tidal_credits_list(arr, "", album_key, now, &mut credits, &mut seen);
                    } else if let Some(items) = fb.get("items").and_then(|v| v.as_array()) {
                        process_tidal_items_credits(items, album_key, now, &mut credits, &mut seen);
                    }
                }
                Err(TidalBgApiError::RateLimited(d)) => return Err(TidalBgApiError::RateLimited(d)),
                Err(TidalBgApiError::AuthExpired) => return Err(TidalBgApiError::AuthExpired),
                Err(_) => {}
            }
        }
    }

    for raw_name in artist_hint.split(['、', ';', ',', '/']) {
        let name = raw_name.trim();
        let norm = normalize_person_name(name);
        if norm.is_empty() || is_unknown_artist_label(name) {
            continue;
        }
        let key = format!("||{}||artist", norm);
        if seen.insert(key) {
            credits.push(CreditRecord {
                track_id: String::new(),
                album_key: album_key.to_string(),
                person_name: name.to_string(),
                person_norm: norm,
                role: "artist".to_string(),
                role_raw: "Album Artist".to_string(),
                source: "tidal".to_string(),
                updated_at: now,
            });
        }
    }

    Ok(credits)
}

fn tidal_is_cooling_down(tidal: &TidalState) -> bool {
    let guard = tidal.rate_limit_until.lock().unwrap_or_else(|e| e.into_inner());
    guard.is_some_and(|until| until > std::time::Instant::now())
}

fn parse_tidal_search_album_stub(v: &serde_json::Value) -> Option<(AlbumCandidateStub, MatchedAlbumHit)> {
    let id = v
        .get("id")
        .map(|val| {
            val.as_str()
                .map(str::to_string)
                .or_else(|| val.as_i64().map(|n| n.to_string()))
                .unwrap_or_default()
        })
        .unwrap_or_default();
    if id.is_empty() {
        return None;
    }
    let title = v.get("title").and_then(|s| s.as_str()).unwrap_or("").trim().to_string();
    let artist = if let Some(arr) = v.get("artists").and_then(|a| a.as_array()) {
        let names: Vec<&str> = arr.iter().filter_map(|x| x.get("name").and_then(|n| n.as_str())).collect();
        names.join(", ")
    } else {
        v.pointer("/artist/name")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let num_tracks = v.get("numberOfTracks").and_then(|n| n.as_u64()).unwrap_or(0) as usize;
    let album_type = v.get("type").and_then(|s| s.as_str()).unwrap_or("ALBUM").to_string();
    let year = v
        .get("releaseDate")
        .and_then(|s| s.as_str())
        .and_then(extract_year_prefix);
    let copyright = v
        .get("copyright")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let hit = MatchedAlbumHit {
        label: copyright.clone(),
        year,
        copyright,
        from_tidal: true,
    };
    Some((
        AlbumCandidateStub {
            id,
            title,
            artist,
            number_of_tracks: num_tracks,
            album_type,
        },
        hit,
    ))
}

async fn enrich_local_album_from_tidal_internal(
    req: &EnrichAlbumRequest,
    album_key: &str,
    tidal: &TidalState,
) -> (Vec<CreditRecord>, Option<MatchedAlbumHit>, bool, bool) {
    if tidal.has_auth_token().is_none() || req.title.trim().is_empty() {
        return (Vec::new(), None, false, false);
    }
    if tidal_is_cooling_down(tidal) {
        return (Vec::new(), None, true, true);
    }
    let track_artists: Vec<String> = req
        .tracks
        .iter()
        .flat_map(|t| [t.album_artist.clone(), t.artist.clone()])
        .collect();
    let primary_raw = if !req.album_artist.trim().is_empty() {
        req.album_artist.as_str()
    } else {
        req.artist.as_str()
    };
    let local_artists = build_local_artist_pool(primary_raw, &track_artists);
    let (clean_title, _, queries) = build_search_queries_for_album(&req.title, primary_raw);
    if clean_title.is_empty() || is_generic_local_placeholder(&clean_title, primary_raw) {
        return (Vec::new(), None, false, false);
    }
    let Some((_, cc)) = tidal.has_auth_token() else {
        return (Vec::new(), None, false, false);
    };
    let cc_enc = urlencoding::encode(&cc);
    // A library-wide background scan would push browsing data out of the API cache;
    // its results are stored in the library database instead.
    let tidal_cache_ttl = if req.interactive { TIDAL_ALBUM_CACHE_SECS } else { 0 };

    let mut all_candidates: HashMap<String, (AlbumCandidateStub, MatchedAlbumHit)> = HashMap::new();
    let mut had_transient_err = false;
    let mut rate_limited = false;
    let mut succeeded_queries = 0usize;

    for q in queries.iter().take(3) {
        if rate_limited {
            break;
        }
        let search_url = format!(
            "https://api.tidal.com/v2/search?query={}&limit=10&types=ALBUMS&countryCode={}",
            urlencoding::encode(q),
            cc_enc
        );
        match tidal.bg_fetch_json(&search_url, if req.interactive { 24 * 3600 } else { 0 }).await {
            Ok(res) => {
                succeeded_queries += 1;
                if let Some(items) = res.pointer("/albums/items").and_then(|v| v.as_array()) {
                    for item in items {
                        if let Some((stub, hit)) = parse_tidal_search_album_stub(item) {
                            all_candidates.entry(stub.id.clone()).or_insert((stub, hit));
                        }
                    }
                }
                if !all_candidates.is_empty() && all_candidates.values().any(|(c, _)| {
                    score_album_candidate(c, &req.title, &local_artists, req.tracks.len())
                        .is_some_and(|s| s.score >= 165)
                }) {
                    break;
                }
            }
            Err(TidalBgApiError::RateLimited(_)) => {
                rate_limited = true;
                had_transient_err = true;
                break;
            }
            Err(TidalBgApiError::AuthExpired) => {
                // Treat expired token like rate_limited for batch backfill so we stop
                // hammering TIDAL with 401s for every remaining album in the batch.
                return (Vec::new(), None, true, true);
            }
            Err(_) => {
                had_transient_err = true;
            }
        }
    }

    let local_titles: Vec<String> = req
        .tracks
        .iter()
        .map(|t| t.title.clone())
        .filter(|s| !s.trim().is_empty())
        .collect();

    let mut scored: Vec<(AlbumCandidateStub, MatchedAlbumHit, roo_library::AlbumCandidateScore)> =
        all_candidates
            .into_values()
            .filter_map(|(stub, hit)| {
                score_album_candidate(&stub, &req.title, &local_artists, req.tracks.len())
                    .map(|sc| (stub, hit, sc))
            })
            .collect();
    scored.sort_by(|a, b| b.2.score.cmp(&a.2.score));

    let mut best_match: Option<(AlbumCandidateStub, MatchedAlbumHit, Vec<MatchTrackRef>)> = None;
    for (cand, hit, sc) in scored.into_iter().take(8) {
        if sc.score < 95 {
            break;
        }
        if !sc.artist_matched && sc.title_score < 88 {
            continue;
        }
        let items_url = format!(
            "https://api.tidal.com/v1/albums/{}/items?limit=100&offset=0&countryCode={}",
            cand.id, cc_enc
        );
        let mut remote_tracks = Vec::new();
        let mut remote_titles = Vec::new();
        match tidal.bg_fetch_json(&items_url, tidal_cache_ttl).await {
            Ok(res) => {
                if let Some(items) = res.get("items").and_then(|v| v.as_array()) {
                    for (idx, entry) in items.iter().enumerate() {
                        let tr = entry.get("item").unwrap_or(entry);
                        let rid = tr
                            .get("id")
                            .map(|v| {
                                v.as_str()
                                    .map(str::to_string)
                                    .or_else(|| v.as_i64().map(|n| n.to_string()))
                                    .unwrap_or_default()
                            })
                            .unwrap_or_default();
                        let rtitle = tr.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        if !rtitle.is_empty() {
                            remote_titles.push(rtitle.clone());
                        }
                        if !rid.is_empty() {
                            let clean_rid = rid.trim_start_matches("tidal_");
                            remote_tracks.push(MatchTrackRef {
                                id: format!("tidal_{}", clean_rid),
                                title: rtitle,
                                track_number: tr.get("trackNumber").and_then(|n| n.as_u64()).unwrap_or((idx + 1) as u64) as u32,
                                disc_number: tr.get("volumeNumber").and_then(|n| n.as_u64()).unwrap_or(1) as u32,
                            });
                        }
                    }
                }
            }
            Err(TidalBgApiError::RateLimited(_)) | Err(TidalBgApiError::AuthExpired) => {
                return (Vec::new(), None, true, true);
            }
            Err(_) => {
                if sc.needs_track_verification {
                    had_transient_err = true;
                    continue;
                }
            }
        }
        if sc.needs_track_verification && !local_titles.is_empty() {
            if remote_titles.is_empty() {
                continue;
            }
            let overlap = compute_tracklist_overlap_count(&remote_titles, &local_titles);
            let min_req = if !sc.artist_matched && sc.has_local_artist {
                if local_titles.len() <= 2 { 1 } else { local_titles.len().min(3) }
            } else {
                if local_titles.len() <= 2 { 1 } else { 2 }
            };
            if overlap < min_req {
                continue;
            }
        }
        best_match = Some((cand, hit, remote_tracks));
        break;
    }

    let Some((best_cand, best_hit, remote_tracks)) = best_match else {
        return (
            Vec::new(),
            None,
            succeeded_queries == 0 && had_transient_err,
            rate_limited,
        );
    };

    let raw_credits = match fetch_tidal_album_credits_internal(
        tidal,
        &best_cand.id,
        &format!("tidal:{}", best_cand.id),
        &best_cand.artist,
        false,
        tidal_cache_ttl,
    )
    .await
    {
        Ok(c) => c,
        Err(TidalBgApiError::RateLimited(_)) | Err(TidalBgApiError::AuthExpired) => {
            return (Vec::new(), Some(best_hit), true, true)
        }
        Err(_) => return (Vec::new(), Some(best_hit), true, false),
    };

    if raw_credits.is_empty() {
        return (Vec::new(), Some(best_hit), false, false);
    }

    let local_refs = build_match_track_refs(&req.tracks);
    let raw_remote: Vec<RawRemoteCredit> = raw_credits
        .into_iter()
        .map(|c| RawRemoteCredit {
            track_id: c.track_id,
            person_name: c.person_name,
            role: c.role,
            role_raw: c.role_raw,
            source: "tidal".to_string(),
        })
        .collect();
    let mapped = map_remote_credits_to_local_tracks(
        &raw_remote,
        &remote_tracks,
        &local_refs,
        album_key,
        "tidal",
    );
    (mapped, Some(best_hit), false, false)
}

enum MbSendResult {
    Response(reqwest::Response),
    Busy,
    NetworkError,
}

/// Sends one MusicBrainz request (the caller already holds a rate-limit slot). MusicBrainz
/// answers 503 with a short `Retry-After` whenever the whole site is busy, so background
/// lookups honour it once before the shared 45 s cooldown starts.
async fn mb_send(client: &reqwest::Client, url: &str, ua: &str, background: bool) -> MbSendResult {
    let mut may_retry = background;
    loop {
        let Ok(resp) = client
            .get(url)
            .timeout(Duration::from_secs(9))
            .header("User-Agent", ua)
            .header("Accept", "application/json")
            .send()
            .await
        else {
            return MbSendResult::NetworkError;
        };
        if resp.status() != reqwest::StatusCode::TOO_MANY_REQUESTS
            && resp.status() != reqwest::StatusCode::SERVICE_UNAVAILABLE
        {
            return MbSendResult::Response(resp);
        }
        if may_retry {
            may_retry = false;
            let secs = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(5);
            if secs <= 10 {
                tokio::time::sleep(Duration::from_secs(secs.max(3))).await;
                if mb_acquire_with_priority(background).await {
                    continue;
                }
                return MbSendResult::Busy;
            }
        }
        mb_trigger_cooldown(45_000);
        return MbSendResult::Busy;
    }
}

async fn enrich_local_album_from_mb_internal(
    req: &EnrichAlbumRequest,
    album_key: &str,
) -> (Vec<CreditRecord>, Option<MatchedAlbumHit>, bool, bool) {
    if req.title.trim().is_empty() || mb_is_cooling_down() {
        return (Vec::new(), None, mb_is_cooling_down(), mb_is_cooling_down());
    }
    let track_artists: Vec<String> = req
        .tracks
        .iter()
        .flat_map(|t| [t.album_artist.clone(), t.artist.clone()])
        .collect();
    let primary_raw = if !req.album_artist.trim().is_empty() {
        req.album_artist.as_str()
    } else {
        req.artist.as_str()
    };
    let local_artists = build_local_artist_pool(primary_raw, &track_artists);
    let (clean_title, primary_artist, _) = build_search_queries_for_album(&req.title, primary_raw);
    if clean_title.is_empty() || is_generic_local_placeholder(&clean_title, primary_raw) {
        return (Vec::new(), None, false, false);
    }

    let mut lucene_queries = Vec::new();
    let mut push_lq = |q: String| {
        if !lucene_queries.contains(&q) {
            lucene_queries.push(q);
        }
    };
    if !primary_artist.is_empty() {
        push_lq(format!(
            "release:\"{}\" AND artist:\"{}\"",
            escape_lucene_term(&clean_title),
            escape_lucene_term(&primary_artist)
        ));
    }
    push_lq(format!("release:\"{}\"", escape_lucene_term(&clean_title)));

    let core_title = extract_core_work_title(&clean_title);
    let simp_title = fold_traditional_to_simplified(&clean_title);
    let variant_title = if !core_title.is_empty() {
        Some(core_title)
    } else if !simp_title.is_empty() && simp_title != clean_title {
        Some(simp_title)
    } else {
        None
    };
    if let Some(vt) = variant_title {
        if !primary_artist.is_empty() {
            push_lq(format!(
                "release:\"{}\" AND artist:\"{}\"",
                escape_lucene_term(&vt),
                escape_lucene_term(&primary_artist)
            ));
        } else {
            push_lq(format!("release:\"{}\"", escape_lucene_term(&vt)));
        }
    }

    let client = shared_http_client();
    let ua = concat!("rooPlayer/", env!("CARGO_PKG_VERSION"), " (https://github.com/tzungli/roop2)");
    let mut all_candidates: HashMap<String, AlbumCandidateStub> = HashMap::new();
    let mut had_transient = false;
    let mut rate_limited = false;
    let mut succeeded_queries = 0usize;

    for lq in lucene_queries.iter().take(3) {
        if !mb_acquire_with_priority(!req.interactive).await {
            rate_limited = true;
            had_transient = true;
            break;
        }
        let url = format!(
            "https://musicbrainz.org/ws/2/release/?query={}&fmt=json&limit=8",
            urlencoding::encode(lq)
        );
        let resp = match mb_send(client, &url, ua, !req.interactive).await {
            MbSendResult::Response(resp) => resp,
            MbSendResult::Busy => {
                rate_limited = true;
                had_transient = true;
                break;
            }
            MbSendResult::NetworkError => {
                had_transient = true;
                continue;
            }
        };
        if !resp.status().is_success() {
            if !resp.status().is_client_error() {
                had_transient = true;
            }
            continue;
        }
        let Ok(json) = resp.json::<serde_json::Value>().await else {
            had_transient = true;
            continue;
        };
        succeeded_queries += 1;
        for rel in json.get("releases").and_then(|v| v.as_array()).into_iter().flatten() {
            let mbid = rel.get("id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if mbid.is_empty() {
                continue;
            }
            let title = rel.get("title").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let artist = rel
                .get("artist-credit")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|ac| {
                            ac.get("name")
                                .or_else(|| ac.pointer("/artist/name"))
                                .and_then(|n| n.as_str())
                        })
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            let media_sum: usize = rel
                .get("media")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|m| m.get("track-count").and_then(|n| n.as_u64()).unwrap_or(0) as usize)
                        .sum()
                })
                .unwrap_or(0);
            let num_tracks = if media_sum > 0 {
                media_sum
            } else {
                rel.get("track-count").and_then(|n| n.as_u64()).unwrap_or(0) as usize
            };
            let album_type = rel
                .pointer("/release-group/primary-type")
                .and_then(|v| v.as_str())
                .unwrap_or("Album")
                .to_string();
            all_candidates.entry(mbid.clone()).or_insert(AlbumCandidateStub {
                id: mbid,
                title,
                artist,
                number_of_tracks: num_tracks,
                album_type,
            });
        }

        if all_candidates.values().any(|c| {
            score_album_candidate(c, &req.title, &local_artists, req.tracks.len())
                .is_some_and(|s| s.score >= 165)
        }) {
            break;
        }
    }

    if rate_limited && all_candidates.is_empty() {
        return (Vec::new(), None, true, true);
    }

    let mut scored: Vec<(AlbumCandidateStub, roo_library::AlbumCandidateScore)> = all_candidates
        .into_values()
        .filter_map(|stub| {
            score_album_candidate(&stub, &req.title, &local_artists, req.tracks.len())
                .map(|sc| (stub, sc))
        })
        .collect();
    scored.sort_by(|a, b| b.1.score.cmp(&a.1.score));

    let local_refs = build_match_track_refs(&req.tracks);
    let local_titles: Vec<String> = local_refs
        .iter()
        .map(|t| t.title.clone())
        .filter(|s| !s.trim().is_empty())
        .collect();

    for (cand, sc) in scored.into_iter().take(2) {
        if sc.score < 95 {
            break;
        }
        if !sc.artist_matched && sc.title_score < 88 {
            continue;
        }
        if !mb_acquire_with_priority(!req.interactive).await {
            rate_limited = true;
            had_transient = true;
            break;
        }
        let det_url = format!(
            "https://musicbrainz.org/ws/2/release/{}?inc=recordings+artist-rels+work-rels+recording-level-rels+labels&fmt=json",
            cand.id
        );
        let resp = match mb_send(client, &det_url, ua, !req.interactive).await {
            MbSendResult::Response(resp) => resp,
            MbSendResult::Busy => return (Vec::new(), None, true, true),
            MbSendResult::NetworkError => {
                had_transient = true;
                continue;
            }
        };
        if !resp.status().is_success() {
            if !resp.status().is_client_error() {
                had_transient = true;
            }
            continue;
        }
        let Ok(rel_json) = resp.json::<serde_json::Value>().await else {
            had_transient = true;
            continue;
        };
        let (credits, remote_tracks) = extract_musicbrainz_release_credits(&rel_json, album_key, &local_refs);
        if sc.needs_track_verification && !local_titles.is_empty() {
            let remote_titles: Vec<String> = remote_tracks.iter().map(|t| t.title.clone()).collect();
            let overlap = compute_tracklist_overlap_count(&remote_titles, &local_titles);
            let min_req = if !sc.artist_matched && sc.has_local_artist {
                if local_titles.len() <= 2 { 1 } else { local_titles.len().min(3) }
            } else {
                if local_titles.len() <= 2 { 1 } else { 2 }
            };
            if overlap < min_req {
                continue;
            }
        }
        let label = rel_json
            .pointer("/label-info/0/label/name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let year = rel_json
            .get("date")
            .and_then(|v| v.as_str())
            .and_then(extract_year_prefix);
        let hit = MatchedAlbumHit {
            label,
            year,
            copyright: None,
            from_tidal: false,
        };
        if has_deep_credit_role(&credits) {
            return (credits, Some(hit), false, false);
        }
    }

    (
        Vec::new(),
        None,
        succeeded_queries == 0 && had_transient,
        rate_limited,
    )
}

async fn enrich_local_album_from_wiki_internal(
    req: &EnrichAlbumRequest,
    album_key: &str,
) -> (Vec<CreditRecord>, Option<MatchedAlbumHit>, bool, bool) {
    if wiki_is_cooling_down() {
        return (Vec::new(), None, true, true);
    }
    let artist_hint = if !req.album_artist.trim().is_empty() {
        req.album_artist.clone()
    } else {
        req.artist.clone()
    };
    let Ok(wres) = metadata_fetch_wiki_album_credits(req.title.clone(), artist_hint).await else {
        return (Vec::new(), None, true, false);
    };
    if wres.rate_limited {
        return (Vec::new(), None, true, true);
    }
    if !wres.found || wres.credits.is_empty() {
        return (Vec::new(), None, false, false);
    }
    let remote_tracks: Vec<MatchTrackRef> = wres
        .tracks
        .iter()
        .map(|t| MatchTrackRef {
            id: t.id.clone(),
            title: t.title.clone(),
            track_number: t.track_number as u32,
            disc_number: t.disc_number as u32,
        })
        .collect();
    let remote_credits: Vec<RawRemoteCredit> = wres
        .credits
        .iter()
        .map(|c| RawRemoteCredit {
            track_id: c.track_id.clone(),
            person_name: c.person_name.clone(),
            role: c.role.clone(),
            role_raw: c.role_raw.clone(),
            source: if c.source.is_empty() {
                "wikipedia".to_string()
            } else {
                c.source.clone()
            },
        })
        .collect();
    let local_refs = build_match_track_refs(&req.tracks);
    let mapped = map_remote_credits_to_local_tracks(
        &remote_credits,
        &remote_tracks,
        &local_refs,
        album_key,
        "wikipedia",
    );
    let hit = MatchedAlbumHit {
        label: if wres.label.trim().is_empty() {
            None
        } else {
            Some(wres.label)
        },
        year: wres.year,
        copyright: None,
        from_tidal: false,
    };
    (mapped, Some(hit), false, false)
}

async fn enrich_local_album_from_track_fallback_internal(
    req: &EnrichAlbumRequest,
    album_key: &str,
) -> (Vec<CreditRecord>, String, bool, bool) {
    let stubs: Vec<TrackStubForCredits> = req
        .tracks
        .iter()
        .filter(|t| !t.id.is_empty() && !t.title.trim().is_empty())
        .take(14)
        .map(|t| TrackStubForCredits {
            id: t.id.clone(),
            title: t.title.clone(),
            artist: if t.artist.trim().is_empty() {
                req.artist.clone()
            } else {
                t.artist.clone()
            },
        })
        .collect();
    if stubs.is_empty() {
        return (Vec::new(), String::new(), false, false);
    }
    let album_artist = if !req.album_artist.trim().is_empty() {
        req.album_artist.clone()
    } else {
        req.artist.clone()
    };
    let Ok(res) = metadata_fetch_compilation_track_credits(CompilationTrackCreditsRequest {
        album_title: req.title.clone(),
        album_artist,
        tracks: stubs,
        max_tracks: Some(14),
    })
    .await
    else {
        return (Vec::new(), String::new(), true, false);
    };
    let now = now_unix_secs();
    let mut credits = Vec::new();
    let mut seen = HashSet::new();
    let mut primary_source = String::new();
    for c in res.credits {
        let norm = normalize_person_name(&c.person_name);
        if norm.is_empty() || c.role.trim().is_empty() {
            continue;
        }
        let src = if c.source.is_empty() {
            "baidu".to_string()
        } else {
            c.source
        };
        if primary_source.is_empty() {
            primary_source = src.clone();
        }
        let k = format!("{}||{}||{}||{}", c.track_id, norm, c.role, src);
        if seen.insert(k) {
            credits.push(CreditRecord {
                track_id: c.track_id,
                album_key: album_key.to_string(),
                person_name: c.person_name,
                person_norm: norm,
                role: c.role,
                role_raw: c.role_raw,
                source: src,
                updated_at: now,
            });
        }
    }
    if primary_source.is_empty() {
        primary_source = "baidu".to_string();
    }
    (credits, primary_source, false, res.rate_limited)
}

fn kv_ns_for_cache_key(cache_key: &str) -> &'static str {
    match cache_key {
        CREDIT_MISS_CACHE_KEY => "credit_miss",
        ONLINE_GENRE_CACHE_KEY => "online_genre",
        RESOLVED_ARTISTS_CACHE_KEY => "resolved_artist",
        _ => "app",
    }
}

fn load_json_cache_map(db: &LibraryDatabase, cache_key: &str) -> serde_json::Map<String, serde_json::Value> {
    let ns = kv_ns_for_cache_key(cache_key);
    let mut out = serde_json::Map::new();
    if let Ok(rows) = db.kv_cache_get_all(ns) {
        for (k, raw) in rows {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                out.insert(k, val);
            }
        }
    }
    if out.is_empty() {
        if let Ok(map) = db.get_app_caches(Some(&[cache_key.to_string()])) {
            if let Some(raw) = map.get(cache_key) {
                if let Some(obj) = serde_json::from_str::<serde_json::Value>(raw)
                    .ok()
                    .and_then(|v| v.as_object().cloned())
                {
                    return obj;
                }
            }
        }
    }
    out
}

fn kv_upsert_entry(
    db: &LibraryDatabase,
    cache_key: &str,
    entry_key: &str,
    val: &serde_json::Value,
    ts: i64,
) {
    let ns = kv_ns_for_cache_key(cache_key);
    if let Ok(js) = serde_json::to_string(val) {
        let _ = db.kv_cache_set(ns, entry_key, &js, ts);
    }
}

fn kv_upsert_batch_map(
    db: &LibraryDatabase,
    cache_key: &str,
    map: &serde_json::Map<String, serde_json::Value>,
    ts: i64,
) {
    if map.is_empty() {
        return;
    }
    let ns = kv_ns_for_cache_key(cache_key);
    let mut batch = Vec::with_capacity(map.len());
    for (k, v) in map {
        if let Ok(js) = serde_json::to_string(v) {
            let item_ts = v.get("ts").and_then(|t| t.as_i64()).unwrap_or(ts);
            batch.push((k.clone(), js, item_ts));
        }
    }
    if !batch.is_empty() {
        let _ = db.kv_cache_set_batch(ns, &batch);
    }
}

fn is_single_miss_fresh(
    entry: Option<&serde_json::Value>,
    provider: &str,
    now_secs: u64,
) -> bool {
    let Some(ts) = entry
        .and_then(|v| v.get(provider))
        .and_then(|v| v.as_u64())
    else {
        return false;
    };
    now_secs.saturating_sub(ts) < CREDIT_MISS_TTL_SECS
}

fn upsert_single_miss_entry(
    db: &LibraryDatabase,
    album_key: &str,
    provider: &str,
    ts_secs: u64,
) {
    let mut obj = db
        .kv_cache_get("credit_miss", album_key)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    obj.insert(provider.to_string(), serde_json::json!(ts_secs));
    let val = serde_json::Value::Object(obj);
    kv_upsert_entry(db, CREDIT_MISS_CACHE_KEY, album_key, &val, ts_secs as i64);
}

fn short_backoff_miss_ts(now_secs: u64) -> u64 {
    // Expires in ~6 hours instead of full 14-day TTL so transient failures don't repeat on every launch
    const BACKOFF_SECS: u64 = 6 * 3600;
    now_secs.saturating_sub(CREDIT_MISS_TTL_SECS.saturating_sub(BACKOFF_SECS))
}

fn is_miss_fresh(
    miss_map: &serde_json::Map<String, serde_json::Value>,
    album_key: &str,
    provider: &str,
    now_secs: u64,
) -> bool {
    let Some(ts) = miss_map
        .get(album_key)
        .and_then(|v| v.get(provider))
        .and_then(|v| v.as_u64())
    else {
        return false;
    };
    now_secs.saturating_sub(ts) < CREDIT_MISS_TTL_SECS
}

fn patch_tracks_year_if_missing(
    db: &LibraryDatabase,
    tracks: &[EnrichTrackInput],
    cur_year: Option<u32>,
    new_year: Option<u32>,
) -> bool {
    let Some(y) = new_year.filter(|&n| n > 1900) else {
        return false;
    };
    if cur_year.is_some_and(|existing| existing > 1900) {
        return false;
    }
    let patches: Vec<TrackPatch> = tracks
        .iter()
        .filter(|t| !t.id.is_empty())
        .map(|t| TrackPatch {
            id: t.id.clone(),
            genre: None,
            artist: None,
            album_artist: None,
            album: None,
            title: None,
            year: Some(y),
            sample_rate: None,
            bits_per_sample: None,
            format: None,
            cover_path: None,
            audio_quality: None,
            rg_track_gain: None,
            rg_track_peak: None,
            rg_album_gain: None,
            rg_album_peak: None,
            rg_source: None,
        })
        .collect();
    if patches.is_empty() {
        return false;
    }
    db.update_tracks_partial(&patches).map(|n| n > 0).unwrap_or(false)
}

fn remember_album_label(db: &LibraryDatabase, album_key: &str, hit: &MatchedAlbumHit) {
    let label = hit.label.as_deref().unwrap_or("").trim();
    if label.is_empty() || hit.from_tidal {
        return;
    }
    let value = serde_json::json!({ "label": label }).to_string();
    let _ = db.kv_cache_set("album_label", album_key, &value, now_unix_secs() as i64);
}

#[allow(clippy::too_many_arguments)]
async fn finalize_enriched_credits(
    app: Option<&AppHandle>,
    lib_state: &LibraryState,
    _enrich_state: &EnrichControlState,
    req: &EnrichAlbumRequest,
    album_key: &str,
    effective_artist: &str,
    source: &str,
    credits: Vec<CreditRecord>,
    hit: Option<MatchedAlbumHit>,
    provider_key: &str,
    tidal_rate_limited: bool,
    wiki_rate_limited: bool,
    mb_rate_limited: bool,
) -> EnrichAlbumResponse {
    let status = AlbumStatusInput {
        album_key: album_key.to_string(),
        source: source.to_string(),
        credit_count: credits.len(),
        album_title: req.title.clone(),
        album_artist: effective_artist.to_string(),
        is_tidal: false,
        tidal_album_id: None,
        year: hit.as_ref().and_then(|h| h.year).or(req.year),
        cover_path: req.cover_path.clone(),
    };
    let saved = lib_state.db.upsert_credits(&credits, &[status]).is_ok();
    if let Some(ref h) = hit {
        remember_album_label(&lib_state.db, album_key, h);
        if patch_tracks_year_if_missing(&lib_state.db, &req.tracks, req.year, h.year) {
            lib_state.invalidate_catalog();
        }
    }
    {
        // Single-key kv_cache update (avoids full credit_miss namespace scan)
        if let Ok(Some(raw)) = lib_state.db.kv_cache_get("credit_miss", album_key) {
            if let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(&raw) {
                let should_delete = if let Some(obj) = parsed.as_object_mut() {
                    obj.remove(provider_key);
                    obj.is_empty()
                } else {
                    true
                };
                if should_delete {
                    let _ = lib_state.db.kv_cache_delete("credit_miss", album_key);
                } else {
                    kv_upsert_entry(
                        &lib_state.db,
                        CREDIT_MISS_CACHE_KEY,
                        album_key,
                        &parsed,
                        now_unix_secs() as i64,
                    );
                }
            } else {
                let _ = lib_state.db.kv_cache_delete("credit_miss", album_key);
            }
        }
    }
    if saved {
        if let Some(app_h) = app {
            let _ = app_h.emit("library:creditsUpdated", serde_json::json!({ "albumKey": album_key }));
        }
    }
    EnrichAlbumResponse {
        aborted: false,
        source: Some(source.to_string()),
        credits,
        hit,
        tidal_rate_limited,
        wiki_rate_limited,
        mb_rate_limited,
        saved,
        network_failed: ProviderSet::default(),
    }
}

pub(crate) async fn enrich_album_credits_core(
    app: Option<&AppHandle>,
    lib_state: &LibraryState,
    tidal_state: &TidalState,
    enrich_state: &EnrichControlState,
    req: &EnrichAlbumRequest,
    seq_guard: Option<u64>,
) -> EnrichAlbumResponse {
    let effective_artist = if !req.album_artist.trim().is_empty() {
        req.album_artist.as_str()
    } else {
        req.artist.as_str()
    };
    let album_key = if !req.album_key.trim().is_empty() {
        req.album_key.trim().to_string()
    } else {
        canonical_album_key(
            req.is_tidal_album,
            req.tidal_album_id.as_deref(),
            &req.title,
            effective_artist,
        )
    };

    let check_aborted = || -> bool {
        if let Some(expected_seq) = seq_guard {
            enrich_state.album_detail_enrich_seq.load(Ordering::SeqCst) != expected_seq
        } else {
            false
        }
    };

    if req.is_tidal_album {
        let Some(tid) = req
            .tidal_album_id
            .as_deref()
            .or_else(|| album_key.strip_prefix("tidal:"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return EnrichAlbumResponse::default();
        };
        let credits = match fetch_tidal_album_credits_internal(
            tidal_state,
            tid,
            &album_key,
            effective_artist,
            req.skip_album_level_tidal,
            TIDAL_ALBUM_CACHE_SECS,
        )
        .await
        {
            Ok(c) => c,
            Err(TidalBgApiError::RateLimited(_)) => {
                return EnrichAlbumResponse {
                    tidal_rate_limited: true,
                    ..Default::default()
                };
            }
            Err(_) => return EnrichAlbumResponse::default(),
        };
        if check_aborted() {
            return EnrichAlbumResponse {
                aborted: true,
                ..Default::default()
            };
        }
        let status = AlbumStatusInput {
            album_key: album_key.clone(),
            source: "tidal".to_string(),
            credit_count: credits.len(),
            album_title: req.title.clone(),
            album_artist: effective_artist.to_string(),
            is_tidal: true,
            tidal_album_id: Some(tid.to_string()),
            year: req.year,
            cover_path: req.cover_path.clone(),
        };
        let saved = lib_state
            .db
            .upsert_credits(&credits, &[status])
            .is_ok();
        if saved {
            if let Some(app_h) = app {
                let _ = app_h.emit("library:creditsUpdated", serde_json::json!({ "albumKey": album_key }));
            }
        }
        return EnrichAlbumResponse {
            aborted: false,
            source: Some("tidal".to_string()),
            credits,
            hit: None,
            tidal_rate_limited: false,
            wiki_rate_limited: false,
            mb_rate_limited: false,
            saved,
            network_failed: ProviderSet::default(),
        };
    }

    let track_ids: Vec<String> = req
        .tracks
        .iter()
        .map(|t| t.id.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let db_credits = lib_state
        .db
        .get_credits_for_album(&album_key, &track_ids)
        .unwrap_or_default();

    let has_tidal_deep = db_credits.iter().any(|c| {
        c.source == "tidal" && !c.role.eq_ignore_ascii_case("artist") && !c.role.is_empty()
    });
    let has_external_deep = db_credits.iter().any(|c| {
        matches!(
            c.source.as_str(),
            "tidal" | "wikipedia" | "musicbrainz" | "baidu" | "netease"
        ) && !c.role.eq_ignore_ascii_case("artist")
            && !c.role.is_empty()
    });

    if req.force_refresh {
        let _ = lib_state.db.kv_cache_delete("credit_miss", &album_key);
    }

    let now = now_unix_secs();
    let miss_entry = lib_state
        .db
        .kv_cache_get("credit_miss", &album_key)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());
    let is_cjk = has_cjk_str(&req.title) || has_cjk_str(effective_artist);

    let mut merged_hit: Option<MatchedAlbumHit> = None;
    let mut tidal_rate_limited = false;
    let mut wiki_rate_limited = false;
    let mut mb_rate_limited = false;
    let mut network_failed = ProviderSet::default();

    let want_tidal = req.allow_tidal
        && tidal_state.has_auth_token().is_some()
        && (req.force_refresh || (!has_tidal_deep && !is_single_miss_fresh(miss_entry.as_ref(), "tidal", now)));
    let want_wiki = req.allow_wiki
        && is_cjk
        && (req.force_refresh || (!has_external_deep && !is_single_miss_fresh(miss_entry.as_ref(), "wiki", now)));

    // Priority 1 & 2: Run TIDAL and ZH Wikipedia concurrently when both are eligible
    // (neither consumes MusicBrainz quota; halves foreground wait on CJK albums).
    if want_tidal && want_wiki {
        if req.interactive {
            if let Some(app_h) = app {
                let _ = app_h.emit(
                    "library:albumEnrichStage",
                    serde_json::json!({ "albumKey": album_key, "stage": "tidal" }),
                );
            }
        }
        let (tidal_res, wiki_res) = tokio::join!(
            enrich_local_album_from_tidal_internal(req, &album_key, tidal_state),
            enrich_local_album_from_wiki_internal(req, &album_key),
        );
        if check_aborted() {
            return EnrichAlbumResponse {
                aborted: true,
                ..Default::default()
            };
        }
        let (t_credits, t_hit, t_transient, t_rl) = tidal_res;
        let (w_credits, w_hit, w_transient, w_rl) = wiki_res;
        if t_rl {
            tidal_rate_limited = true;
        }
        if w_rl {
            wiki_rate_limited = true;
        }
        if t_hit.is_some() {
            merged_hit = t_hit;
        } else if w_hit.is_some() {
            merged_hit = w_hit;
        }
        if !t_transient && !t_rl && has_deep_credit_role(&t_credits) {
            return finalize_enriched_credits(
                app, lib_state, enrich_state, req, &album_key, effective_artist,
                "tidal", t_credits, merged_hit, "tidal",
                tidal_rate_limited, wiki_rate_limited, mb_rate_limited,
            ).await;
        }
        if !t_transient && !t_rl {
            upsert_single_miss_entry(&lib_state.db, &album_key, "tidal", now_unix_secs());
        } else if !req.interactive && !t_rl {
            network_failed.tidal = true;
            upsert_single_miss_entry(&lib_state.db, &album_key, "tidal", short_backoff_miss_ts(now_unix_secs()));
        }
        if !w_transient && !w_rl && has_deep_credit_role(&w_credits) {
            return finalize_enriched_credits(
                app, lib_state, enrich_state, req, &album_key, effective_artist,
                "wikipedia", w_credits, merged_hit, "wiki",
                tidal_rate_limited, wiki_rate_limited, mb_rate_limited,
            ).await;
        }
        if !w_transient && !w_rl {
            upsert_single_miss_entry(&lib_state.db, &album_key, "wiki", now_unix_secs());
        } else if !req.interactive && !w_rl {
            network_failed.wiki = true;
            upsert_single_miss_entry(&lib_state.db, &album_key, "wiki", short_backoff_miss_ts(now_unix_secs()));
        }
    } else if want_tidal {
        if req.interactive {
            if let Some(app_h) = app {
                let _ = app_h.emit(
                    "library:albumEnrichStage",
                    serde_json::json!({ "albumKey": album_key, "stage": "tidal" }),
                );
            }
        }
        let (credits, hit, transient_err, rl) =
            enrich_local_album_from_tidal_internal(req, &album_key, tidal_state).await;
        if check_aborted() {
            return EnrichAlbumResponse {
                aborted: true,
                ..Default::default()
            };
        }
        if hit.is_some() {
            merged_hit = hit;
        }
        if rl {
            tidal_rate_limited = true;
        }
        if !transient_err && !rl {
            if has_deep_credit_role(&credits) {
                return finalize_enriched_credits(
                    app, lib_state, enrich_state, req, &album_key, effective_artist,
                    "tidal", credits, merged_hit, "tidal",
                    tidal_rate_limited, wiki_rate_limited, mb_rate_limited,
                ).await;
            }
            upsert_single_miss_entry(&lib_state.db, &album_key, "tidal", now_unix_secs());
        } else if !req.interactive && !rl {
            network_failed.tidal = true;
            upsert_single_miss_entry(&lib_state.db, &album_key, "tidal", short_backoff_miss_ts(now_unix_secs()));
        }
    } else if want_wiki {
        if req.interactive {
            if let Some(app_h) = app {
                let _ = app_h.emit(
                    "library:albumEnrichStage",
                    serde_json::json!({ "albumKey": album_key, "stage": "wikipedia" }),
                );
            }
        }
        let (credits, hit, transient_err, rl) =
            enrich_local_album_from_wiki_internal(req, &album_key).await;
        if check_aborted() {
            return EnrichAlbumResponse {
                aborted: true,
                ..Default::default()
            };
        }
        if merged_hit.is_none() && hit.is_some() {
            merged_hit = hit;
        }
        if rl {
            wiki_rate_limited = true;
        }
        if !transient_err && !rl {
            if has_deep_credit_role(&credits) {
                return finalize_enriched_credits(
                    app, lib_state, enrich_state, req, &album_key, effective_artist,
                    "wikipedia", credits, merged_hit, "wiki",
                    tidal_rate_limited, wiki_rate_limited, mb_rate_limited,
                ).await;
            }
            upsert_single_miss_entry(&lib_state.db, &album_key, "wiki", now_unix_secs());
        } else if !req.interactive && !rl {
            network_failed.wiki = true;
            upsert_single_miss_entry(&lib_state.db, &album_key, "wiki", short_backoff_miss_ts(now_unix_secs()));
        }
    }

    // Priority 3: MusicBrainz
    if req.allow_musicbrainz
        && (req.force_refresh || (!has_external_deep && !is_single_miss_fresh(miss_entry.as_ref(), "mb", now)))
    {
        if req.interactive {
            if let Some(app_h) = app {
                let _ = app_h.emit(
                    "library:albumEnrichStage",
                    serde_json::json!({ "albumKey": album_key, "stage": "musicbrainz" }),
                );
            }
        }
        let (credits, hit, transient_err, rl) =
            enrich_local_album_from_mb_internal(req, &album_key).await;
        if check_aborted() {
            return EnrichAlbumResponse {
                aborted: true,
                ..Default::default()
            };
        }
        if merged_hit.is_none() && hit.is_some() {
            merged_hit = hit;
        }
        if rl {
            mb_rate_limited = true;
        }
        if !transient_err && !rl {
            if has_deep_credit_role(&credits) {
                return finalize_enriched_credits(
                    app, lib_state, enrich_state, req, &album_key, effective_artist,
                    "musicbrainz", credits, merged_hit, "mb",
                    tidal_rate_limited, wiki_rate_limited, mb_rate_limited,
                ).await;
            }
            upsert_single_miss_entry(&lib_state.db, &album_key, "mb", now_unix_secs());
        } else if !req.interactive && !rl {
            network_failed.mb = true;
            upsert_single_miss_entry(&lib_state.db, &album_key, "mb", short_backoff_miss_ts(now_unix_secs()));
        }
    }

    // Priority 4: Track-level compilation fallback
    if req.allow_track_fallback
        && (req.force_refresh || (!has_external_deep && !is_single_miss_fresh(miss_entry.as_ref(), "trackcred", now)))
    {
        if req.interactive {
            if let Some(app_h) = app {
                let _ = app_h.emit(
                    "library:albumEnrichStage",
                    serde_json::json!({ "albumKey": album_key, "stage": "trackcredits" }),
                );
            }
        }
        let (credits, src, transient_err, rl) =
            enrich_local_album_from_track_fallback_internal(req, &album_key).await;
        if check_aborted() {
            return EnrichAlbumResponse {
                aborted: true,
                ..Default::default()
            };
        }
        if !transient_err && !rl {
            if has_deep_credit_role(&credits) {
                return finalize_enriched_credits(
                    app, lib_state, enrich_state, req, &album_key, effective_artist,
                    &src, credits, merged_hit, "trackcred",
                    tidal_rate_limited, wiki_rate_limited, mb_rate_limited,
                ).await;
            }
            upsert_single_miss_entry(&lib_state.db, &album_key, "trackcred", now_unix_secs());
        } else if !req.interactive && !rl {
            upsert_single_miss_entry(&lib_state.db, &album_key, "trackcred", short_backoff_miss_ts(now_unix_secs()));
        }
    }

    if let Some(ref h) = merged_hit {
        remember_album_label(&lib_state.db, &album_key, h);
    }
    EnrichAlbumResponse {
        aborted: false,
        source: None,
        credits: Vec::new(),
        hit: merged_hit,
        tidal_rate_limited,
        wiki_rate_limited,
        mb_rate_limited,
        saved: false,
        network_failed,
    }
}

#[tauri::command]
pub async fn library_enrich_album_credits(
    app: AppHandle,
    lib_state: State<'_, LibraryState>,
    tidal_state: State<'_, TidalState>,
    enrich_state: State<'_, Arc<EnrichControlState>>,
    req: EnrichAlbumRequest,
) -> Result<EnrichAlbumResponse, String> {
    let seq_guard = if req.interactive {
        Some(
            enrich_state
                .album_detail_enrich_seq
                .fetch_add(1, Ordering::SeqCst)
                + 1,
        )
    } else {
        None
    };
    Ok(enrich_album_credits_core(
        Some(&app),
        &lib_state,
        &tidal_state,
        &enrich_state,
        &req,
        seq_guard,
    )
    .await)
}

#[tauri::command]
pub async fn library_fetch_and_save_tidal_credits(
    app: AppHandle,
    lib_state: State<'_, LibraryState>,
    tidal_state: State<'_, TidalState>,
    tidal_album_id: String,
    album_key: Option<String>,
    title: Option<String>,
    artist: Option<String>,
    year: Option<u32>,
    cover_path: Option<String>,
    skip_album_level: Option<bool>,
) -> Result<Vec<CreditRecord>, String> {
    let clean_id = tidal_album_id
        .trim()
        .trim_start_matches("tidal_album_")
        .trim_start_matches("tidal_");
    if clean_id.is_empty() {
        return Ok(Vec::new());
    }
    let key = album_key
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("tidal:{}", clean_id));
    let artist_str = artist.unwrap_or_default();
    let credits = match fetch_tidal_album_credits_internal(
        &tidal_state,
        clean_id,
        &key,
        &artist_str,
        skip_album_level.unwrap_or(false),
        TIDAL_ALBUM_CACHE_SECS,
    )
    .await
    {
        Ok(c) => c,
        Err(TidalBgApiError::AuthExpired) => return Ok(Vec::new()),
        Err(TidalBgApiError::RateLimited(_)) => return Err("TIDAL rate limited".to_string()),
        Err(_) => return Ok(Vec::new()),
    };

    let status = AlbumStatusInput {
        album_key: key.clone(),
        source: "tidal".to_string(),
        credit_count: credits.len(),
        album_title: title.unwrap_or_default(),
        album_artist: artist_str,
        is_tidal: true,
        tidal_album_id: Some(clean_id.to_string()),
        year,
        cover_path,
    };
    let _ = lib_state.db.upsert_credits(&credits, &[status]);
    let _ = app.emit("library:creditsUpdated", serde_json::json!({ "albumKey": key }));
    Ok(credits)
}

/// Local albums that still need an online credit lookup. Answers from earlier runs, including
/// "no match", are kept in `credit_miss` and `track_credits`, so they are not queued again.
fn build_credit_lookup_queue(
    db: &LibraryDatabase,
    catalog: &roo_library::LibraryCatalog,
    tidal_enabled: bool,
    now: u64,
) -> CreditLookupQueue {
    let misses = load_json_cache_map(db, CREDIT_MISS_CACHE_KEY);
    let mut candidates: Vec<PendingCreditAlbum> = Vec::new();
    let mut flag_queries: Vec<AlbumCreditsLookupInput> = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    for alb in &catalog.payload.albums {
        if alb.is_tidal || alb.title.trim().is_empty() {
            continue;
        }
        if is_generic_local_placeholder(&clean_album_title_for_search(&alb.title), &alb.artist) {
            continue;
        }
        let album_key = canonical_album_key(false, None, &alb.title, &alb.artist);
        let is_cjk = has_cjk_str(&alb.title) || has_cjk_str(&alb.artist);
        let needs = ProviderSet {
            tidal: tidal_enabled && !is_miss_fresh(&misses, &album_key, "tidal", now),
            wiki: is_cjk && !is_miss_fresh(&misses, &album_key, "wiki", now),
            mb: !is_miss_fresh(&misses, &album_key, "mb", now),
        };
        if !needs.any() || !seen_keys.insert(album_key.clone()) {
            continue;
        }
        let tracks: Vec<EnrichTrackInput> = alb
            .track_indices
            .iter()
            .filter_map(|&ti| catalog.track_records.get(ti as usize))
            .map(|tr| EnrichTrackInput {
                id: tr.id.clone(),
                title: tr.title.clone(),
                artist: tr.artist.clone(),
                album_artist: tr.album_artist.clone(),
                track_number: tr.track_number.unwrap_or(0),
                disc_number: tr.disk_number.unwrap_or(1),
            })
            .collect();
        flag_queries.push(AlbumCreditsLookupInput {
            album_key: album_key.clone(),
            track_ids: tracks.iter().map(|t| t.id.clone()).filter(|s| !s.is_empty()).collect(),
        });
        candidates.push(PendingCreditAlbum {
            req: EnrichAlbumRequest {
                album_key,
                title: alb.title.clone(),
                artist: alb.artist.clone(),
                album_artist: alb.artist.clone(),
                year: alb.year,
                cover_path: alb.cover.clone(),
                is_tidal_album: false,
                tidal_album_id: None,
                tracks,
                force_refresh: false,
                allow_tidal: true,
                allow_wiki: true,
                allow_musicbrainz: true,
                allow_track_fallback: false,
                skip_album_level_tidal: false,
                interactive: false,
            },
            needs,
        });
    }

    let items = match db.get_batch_album_credit_flags(&flag_queries) {
        Ok(flags) => candidates
            .into_iter()
            .zip(flags)
            .filter(|(_, f)| !f.has_external_deep)
            .map(|(item, _)| item)
            .collect(),
        Err(_) => VecDeque::new(),
    };
    CreditLookupQueue { items }
}

/// After a timeout, backs off the providers that had not answered yet and returns them.
fn back_off_unanswered_providers(db: &LibraryDatabase, album_key: &str, asked: ProviderSet) -> ProviderSet {
    let now = now_unix_secs();
    let entry = db
        .kv_cache_get("credit_miss", album_key)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());
    let unanswered = |asked: bool, provider: &str| {
        let pending = asked && !is_single_miss_fresh(entry.as_ref(), provider, now);
        if pending {
            upsert_single_miss_entry(db, album_key, provider, short_backoff_miss_ts(now));
        }
        pending
    };
    ProviderSet {
        tidal: unanswered(asked.tidal, "tidal"),
        wiki: unanswered(asked.wiki, "wiki"),
        mb: unanswered(asked.mb, "mb"),
    }
}

#[tauri::command]
pub async fn library_stop_credits_backfill(
    lib_state: State<'_, LibraryState>,
    enrich_state: State<'_, Arc<EnrichControlState>>,
) -> Result<(), String> {
    lib_state.credits_scan_generation.fetch_add(1, Ordering::SeqCst);
    enrich_state.cancel_credits_backfill();
    Ok(())
}

#[tauri::command]
pub async fn library_start_credits_backfill(
    app: AppHandle,
    lib_state: State<'_, LibraryState>,
    tidal_state: State<'_, TidalState>,
    enrich_state: State<'_, Arc<EnrichControlState>>,
    silent: Option<bool>,
) -> Result<serde_json::Value, String> {
    if enrich_state
        .credits_backfill_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        enrich_state.credits_rescan_requested.store(true, Ordering::SeqCst);
        return Ok(serde_json::json!({ "started": false, "alreadyRunning": true }));
    }

    let cancel = Arc::new(AtomicBool::new(false));
    if let Ok(mut guard) = enrich_state.credits_backfill_cancel.lock() {
        if let Some(prev) = guard.replace(cancel.clone()) {
            prev.store(true, Ordering::SeqCst);
        }
    }
    let scan_gen = lib_state.credits_scan_generation.fetch_add(1, Ordering::SeqCst) + 1;

    let app_h = app.clone();
    let db = lib_state.db.clone();
    let catalog_cache = lib_state.catalog_cache.clone();
    let rg_scan = lib_state.rg_scan.clone();
    let covers_dir = lib_state.covers_dir.clone();
    let cred_gen = lib_state.credits_scan_generation.clone();
    let tidal = tidal_state.inner().clone();
    let enrich_ctrl = enrich_state.inner().clone();
    let is_silent = silent.unwrap_or(false);

    tokio::spawn(async move {
        let mut progress_guard = CreditsProgressGuard {
            flag: &enrich_ctrl.credits_backfill_running,
            app: app_h.clone(),
            is_silent,
            completed: false,
        };
        let is_canceled = || {
            cancel.load(Ordering::SeqCst) || cred_gen.load(Ordering::SeqCst) != scan_gen
        };

        let emit_progress = |running: bool, msg: &str, summary: Option<String>| {
            let _ = app_h.emit(
                "library:creditsScanProgress",
                serde_json::json!({
                    "running": running,
                    "message": msg,
                    "summary": summary,
                    "silent": is_silent,
                }),
            );
        };

        emit_progress(true, "正在掃描本機檔案標籤...", None);

        let mut total_local_albums = 0usize;
        let mut total_saved_credits = 0usize;
        let mut tidal_albums_done = 0usize;
        let mut local_tidal_done = 0usize;
        let mut local_wiki_done = 0usize;
        let mut local_mb_done = 0usize;
        let mut tidal_pause = ProviderPause::new(45);
        let mut wiki_pause = ProviderPause::new(62);
        let mut mb_pause = ProviderPause::new(48);
        let rescan_requested = || enrich_ctrl.credits_rescan_requested.load(Ordering::SeqCst);

        // Runs again from the top when new albums arrive during the scan.
        loop {
            enrich_ctrl.credits_rescan_requested.store(false, Ordering::SeqCst);

            for _ in 0..120 {
                if is_canceled() {
                    break;
                }
                let db_c = db.clone();
                let gen_c = cred_gen.clone();
                let targets = match tokio::task::spawn_blocking(move || {
                    db_c.get_unchecked_local_tracks(250, true)
                })
                .await
                {
                    Ok(Ok(v)) => v,
                    _ => break,
                };
                if targets.is_empty() || is_canceled() {
                    break;
                }
                let db_r = db.clone();
                let Ok(Ok((payload, processed_albums))) = tokio::task::spawn_blocking(move || {
                    run_local_credits_backfill_batch(&db_r, targets, true, Some(&gen_c), Some(scan_gen))
                })
                .await
                else {
                    break;
                };
                total_local_albums += processed_albums;
                total_saved_credits += payload.get("savedCredits").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                if processed_albums > 0 {
                    let _ = app_h.emit("library:creditsUpdated", payload.clone());
                    emit_progress(
                        true,
                        &format!("正在掃描本機檔案標籤（已處理 {} 張專輯）...", total_local_albums),
                        None,
                    );
                }
                if payload.get("canceled").and_then(|v| v.as_bool()).unwrap_or(false)
                    || payload.get("remainingUnchecked").and_then(|v| v.as_u64()).unwrap_or(0) == 0
                {
                    break;
                }
            }

            if !is_canceled() && tidal.has_auth_token().is_some() {
                let db_c = db.clone();
                if let Ok(Ok(unchecked_tidal)) =
                    tokio::task::spawn_blocking(move || db_c.get_unchecked_tidal_albums(usize::MAX)).await
                {
                    let total_t = unchecked_tidal.len();
                    for (ti, (album_key, tid, a_title, a_artist)) in unchecked_tidal.into_iter().enumerate() {
                        if is_canceled() {
                            break;
                        }
                        emit_progress(
                            true,
                            &format!("正在掃描 TIDAL 專輯 ({}/{})...", ti + 1, total_t),
                            None,
                        );
                        let fetched = fetch_tidal_album_credits_internal(
                            &tidal,
                            &tid,
                            &album_key,
                            &a_artist,
                            true,
                            0,
                        )
                        .await;
                        if matches!(&fetched, Err(TidalBgApiError::RateLimited(_) | TidalBgApiError::AuthExpired)) {
                            // The unchecked albums stay listed for the next run
                            break;
                        }
                        if let Ok(credits) = fetched {
                            let status = AlbumStatusInput {
                                album_key: album_key.clone(),
                                source: "tidal".to_string(),
                                credit_count: credits.len(),
                                album_title: a_title,
                                album_artist: a_artist,
                                is_tidal: true,
                                tidal_album_id: Some(tid),
                                year: None,
                                cover_path: None,
                            };
                            let db_w = db.clone();
                            let _ = tokio::task::spawn_blocking(move || db_w.upsert_credits(&credits, &[status])).await;
                            tidal_albums_done += 1;
                            let _ = app_h.emit("library:creditsUpdated", serde_json::json!({ "albumKey": album_key }));
                        }
                        tokio::time::sleep(Duration::from_millis(600)).await;
                    }
                }
            }

            if !is_canceled() {
                emit_progress(true, "正在檢查待補齊專輯...", None);
                let lib_state_snap = LibraryState {
                    db: db.clone(),
                    covers_dir: covers_dir.clone(),
                    rg_scan: rg_scan.clone(),
                    credits_scan_generation: cred_gen.clone(),
                    folder_scan: crate::commands::library::FolderScanControl::new(),
                    catalog_cache: catalog_cache.clone(),
                    tracks_cache: Arc::new(std::sync::RwLock::new(None)),
                    boot_preload: Arc::new(tokio::sync::Mutex::new(None)),
                };
                if let Ok(catalog) = lib_state_snap.get_or_build_catalog().await {
                    let now = now_unix_secs();
                    if wiki_is_cooling_down() {
                        wiki_pause.until = wiki_pause.until.max(now + 60);
                    }
                    if mb_is_cooling_down() {
                        mb_pause.until = mb_pause.until.max(now + 45);
                    }
                    let tidal_on = tidal.has_auth_token().is_some();
                    let db_q = db.clone();
                    let mut queue = tokio::task::spawn_blocking(move || {
                        build_credit_lookup_queue(&db_q, &catalog, tidal_on, now)
                    })
                    .await
                    .unwrap_or_else(|_| CreditLookupQueue { items: VecDeque::new() });

                    while queue.len() > 0 && !is_canceled() && !rescan_requested() {
                        if tidal.has_auth_token().is_none() {
                            queue.drop_tidal();
                        }
                        let cur_now = now_unix_secs();
                        // A cooldown started by another feature counts as unavailable too.
                        let tidal_until = tidal_pause.until;
                        let wiki_until = wiki_pause.until.max(if wiki_is_cooling_down() { cur_now + 5 } else { 0 });
                        let mb_until = mb_pause.until.max(if mb_is_cooling_down() { cur_now + 5 } else { 0 });
                        let ready = ProviderSet {
                            tidal: cur_now >= tidal_until,
                            wiki: cur_now >= wiki_until,
                            mb: cur_now >= mb_until,
                        };

                        let Some((idx, eff)) = queue.next(ready) else {
                            // Every remaining album waits for a busy provider.
                            let needed = queue.needed();
                            let next_ready = [
                                (needed.tidal, tidal_until),
                                (needed.wiki, wiki_until),
                                (needed.mb, mb_until),
                            ]
                            .into_iter()
                            .filter(|(need, _)| *need)
                            .map(|(_, until)| until)
                            .min();
                            let Some(next_ready) = next_ready else {
                                break;
                            };
                            let wait_secs = next_ready.saturating_sub(cur_now).max(1);
                            for rem in (1..=wait_secs).rev() {
                                if is_canceled() || rescan_requested() {
                                    break;
                                }
                                emit_progress(
                                    true,
                                    &format!("線上資料庫忙碌中，{} 秒後繼續（剩餘 {} 張專輯）...", rem, queue.len()),
                                    None,
                                );
                                tokio::time::sleep(Duration::from_secs(1)).await;
                            }
                            continue;
                        };

                        let mut req = queue.items[idx].req.clone();
                        req.allow_tidal = eff.tidal;
                        req.allow_wiki = eff.wiki;
                        req.allow_musicbrainz = eff.mb;
                        emit_progress(
                            true,
                            &lookup_progress_message(queue.count_ready(ready), queue.len()),
                            None,
                        );
                        let res = match tokio::time::timeout(
                            Duration::from_secs(60),
                            enrich_album_credits_core(
                                Some(&app_h),
                                &lib_state_snap,
                                &tidal,
                                &enrich_ctrl,
                                &req,
                                None,
                            ),
                        )
                        .await
                        {
                            Ok(r) => r,
                            Err(_) => {
                                tracing::warn!(
                                    "[CreditsBackfill] Per-album timeout (60s) on '{}'; skipping with 6h backoff",
                                    req.title
                                );
                                EnrichAlbumResponse {
                                    network_failed: back_off_unanswered_providers(&db, &req.album_key, eff),
                                    ..Default::default()
                                }
                            }
                        };
                        let found = res.source.is_some() && !res.credits.is_empty();
                        match res.source.as_deref() {
                            Some("tidal") if found => local_tidal_done += 1,
                            Some("wikipedia") if found => local_wiki_done += 1,
                            Some("musicbrainz") if found => local_mb_done += 1,
                            _ => {}
                        }

                        let after_now = now_unix_secs();
                        let busy = ProviderSet {
                            tidal: res.tidal_rate_limited,
                            wiki: res.wiki_rate_limited,
                            mb: res.mb_rate_limited,
                        };
                        // MusicBrainz is skipped when TIDAL or Wikipedia already had a match
                        let mb_asked = eff.mb && (!found || res.source.as_deref() == Some("musicbrainz"));
                        for (used, is_busy, failed, pause) in [
                            (eff.tidal, busy.tidal, res.network_failed.tidal, &mut tidal_pause),
                            (eff.wiki, busy.wiki, res.network_failed.wiki, &mut wiki_pause),
                            (mb_asked, busy.mb, res.network_failed.mb, &mut mb_pause),
                        ] {
                            if is_busy {
                                pause.on_busy(after_now);
                            } else if used && failed {
                                pause.on_network_error(after_now);
                            } else if used {
                                pause.on_ok();
                            }
                        }
                        queue.settle(idx, eff.without(busy), found);

                        let step_ms = if eff.tidal { 1500 } else { 500 };
                        tokio::time::sleep(Duration::from_millis(step_ms)).await;
                    }
                }
            }

            if is_canceled() || !rescan_requested() {
                break;
            }
        }

        let summary = if !is_canceled()
            && (total_local_albums > 0
                || tidal_albums_done > 0
                || local_tidal_done > 0
                || local_wiki_done > 0
                || local_mb_done > 0)
        {
            let mut parts = vec![
                format!("處理 {} 張本機專輯（寫入 {} 筆）", total_local_albums, total_saved_credits),
                format!("{} 張 TIDAL 專輯", tidal_albums_done),
            ];
            if local_tidal_done > 0 {
                parts.push(format!("{} 張本機由 TIDAL 補齊", local_tidal_done));
            }
            if local_wiki_done > 0 {
                parts.push(format!("{} 張本機由維基百科補齊", local_wiki_done));
            }
            if local_mb_done > 0 {
                parts.push(format!("{} 張本機由 MusicBrainz 補齊", local_mb_done));
            }
            Some(format!("✅ 製作人員掃描完成：{}", parts.join(" / ")))
        } else {
            None
        };

        progress_guard.completed = true;
        emit_progress(false, "", summary);
    });

    Ok(serde_json::json!({ "started": true, "scanGen": scan_gen }))
}

#[tauri::command]
pub async fn library_stop_genre_backfill(
    enrich_state: State<'_, Arc<EnrichControlState>>,
) -> Result<(), String> {
    enrich_state.cancel_genre_backfill();
    Ok(())
}

#[tauri::command]
pub async fn library_start_genre_backfill(
    app: AppHandle,
    lib_state: State<'_, LibraryState>,
    enrich_state: State<'_, Arc<EnrichControlState>>,
) -> Result<serde_json::Value, String> {
    if enrich_state
        .genre_backfill_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Ok(serde_json::json!({ "started": false }));
    }

    let cancel = Arc::new(AtomicBool::new(false));
    if let Ok(mut guard) = enrich_state.genre_backfill_cancel.lock() {
        if let Some(prev) = guard.replace(cancel.clone()) {
            prev.store(true, Ordering::SeqCst);
        }
    }

    let app_h = app.clone();
    let db = lib_state.db.clone();
    let catalog_cache = lib_state.catalog_cache.clone();
    let rg_scan = lib_state.rg_scan.clone();
    let cred_gen = lib_state.credits_scan_generation.clone();
    let covers_dir = lib_state.covers_dir.clone();
    let enrich_ctrl = enrich_state.inner().clone();

    tokio::spawn(async move {
        let _guard = FlagGuard {
            flag: &enrich_ctrl.genre_backfill_running,
        };
        let lib_snap = LibraryState {
            db: db.clone(),
            covers_dir,
            rg_scan,
            credits_scan_generation: cred_gen,
            folder_scan: crate::commands::library::FolderScanControl::new(),
            catalog_cache,
            tracks_cache: Arc::new(std::sync::RwLock::new(None)),
            boot_preload: Arc::new(tokio::sync::Mutex::new(None)),
        };
        let Ok(catalog) = lib_snap.get_or_build_catalog().await else {
            return;
        };

        let mut store = load_json_cache_map(&db, ONLINE_GENRE_CACHE_KEY);
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let make_key = |title: &str, artist: &str| -> String {
            let ct = clean_album_title_for_search(title).trim().to_lowercase();
            if ct.is_empty() {
                return String::new();
            }
            let ca = if is_unknown_artist_label(artist) {
                String::new()
            } else {
                artist.trim().to_lowercase()
            };
            format!("{}___{}", ct, ca)
        };

        let mut immediate_patches: Vec<TrackPatch> = Vec::new();
        let mut updated_albums_batch: Vec<serde_json::Value> = Vec::new();
        let mut to_fetch: Vec<(usize, String, String, String, Vec<String>)> = Vec::new();

        let track_needs_genre_lookup = |tr: &roo_library::TrackRecord| -> bool {
            let raw = tr.genre.trim().to_ascii_lowercase();
            matches!(
                raw.as_str(),
                "" | "unknown" | "various" | "other" | "music" | "none" | "test" | "pop/rock"
            ) || (tr.is_tidal && raw == "pop")
        };

        for (a_idx, alb) in catalog.payload.albums.iter().enumerate() {
            let needs = alb
                .track_indices
                .iter()
                .filter_map(|&ti| catalog.track_records.get(ti as usize))
                .any(track_needs_genre_lookup);
            if !needs && !alb.genre.trim().is_empty() && !alb.genre.eq_ignore_ascii_case("unknown") {
                continue;
            }
            let ct = clean_album_title_for_search(&alb.title);
            if ct.chars().count() < 2 {
                continue;
            }
            let key = make_key(&alb.title, &alb.artist);
            if key.is_empty() {
                continue;
            }
            let t_ids: Vec<String> = alb
                .track_indices
                .iter()
                .filter_map(|&ti| catalog.track_records.get(ti as usize))
                .map(|tr| tr.id.clone())
                .filter(|s| !s.is_empty())
                .collect();
            if t_ids.is_empty() {
                continue;
            }

            if let Some(entry) = store.get(&key) {
                let g = entry.get("genre").and_then(|v| v.as_str()).unwrap_or("");
                let ts = entry.get("ts").and_then(|v| v.as_u64()).unwrap_or(0);
                if !g.is_empty() {
                    let canon = canonicalize_genre(g, "", "", &alb.title, &alb.title, &alb.artist, &alb.artist);
                    if !canon.is_empty() {
                        for id in &t_ids {
                            immediate_patches.push(TrackPatch {
                                id: id.clone(),
                                genre: Some(canon.to_string()),
                                artist: None,
                                album_artist: None,
                                album: None,
                                title: None,
                                year: None,
                                sample_rate: None,
                                bits_per_sample: None,
                                format: None,
                                cover_path: None,
                                audio_quality: None,
                                rg_track_gain: None,
                                rg_track_peak: None,
                                rg_album_gain: None,
                                rg_album_peak: None,
                                rg_source: None,
                            });
                        }
                        updated_albums_batch.push(serde_json::json!({
                            "albumId": alb.id,
                            "title": alb.title,
                            "artist": alb.artist,
                            "genre": canon,
                        }));
                        continue;
                    }
                } else if now_ms.saturating_sub(ts) < ONLINE_GENRE_MISS_TTL_SECS * 1000 {
                    continue;
                }
            }
            to_fetch.push((a_idx, key, alb.title.clone(), alb.artist.clone(), t_ids));
        }

        if !immediate_patches.is_empty() {
            let db_p = db.clone();
            let _ = tokio::task::spawn_blocking(move || db_p.update_tracks_partial(&immediate_patches)).await;
            lib_snap.invalidate_catalog();
            let _ = app_h.emit("library:genresUpdated", serde_json::json!({ "albums": updated_albums_batch }));
        }

        let mut net_patches: Vec<TrackPatch> = Vec::new();
        let mut net_albums: Vec<serde_json::Value> = Vec::new();
        let mut store_dirty = false;

        for (_, key, title, artist, t_ids) in to_fetch.into_iter().take(120) {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            if let Ok(Some(res)) = metadata_fetch_online_genre(title.clone(), artist.clone()).await {
                let canon = canonicalize_genre(&res.genre, &res.raw, "", &title, &title, &artist, &artist);
                let now_step = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                if !canon.is_empty() {
                    store.insert(
                        key.clone(),
                        serde_json::json!({ "genre": canon, "raw": res.raw, "source": res.source, "ts": now_step }),
                    );
                    store_dirty = true;
                    for id in t_ids {
                        net_patches.push(TrackPatch {
                            id,
                            genre: Some(canon.to_string()),
                            artist: None,
                            album_artist: None,
                            album: None,
                            title: None,
                            year: None,
                            sample_rate: None,
                            bits_per_sample: None,
                            format: None,
                            cover_path: None,
                            audio_quality: None,
                            rg_track_gain: None,
                            rg_track_peak: None,
                            rg_album_gain: None,
                            rg_album_peak: None,
                            rg_source: None,
                        });
                    }
                    net_albums.push(serde_json::json!({
                        "title": title,
                        "artist": artist,
                        "genre": canon,
                    }));
                } else {
                    store.insert(key.clone(), serde_json::json!({ "genre": null, "raw": "", "source": "", "ts": now_step }));
                    store_dirty = true;
                }
            } else {
                let now_step = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                store.insert(key.clone(), serde_json::json!({ "genre": null, "raw": "", "source": "", "ts": now_step }));
                store_dirty = true;
            }

            if net_patches.len() >= 25 {
                let batch = std::mem::take(&mut net_patches);
                let albs = std::mem::take(&mut net_albums);
                let db_p = db.clone();
                let _ = tokio::task::spawn_blocking(move || db_p.update_tracks_partial(&batch)).await;
                lib_snap.invalidate_catalog();
                if store_dirty {
                    let ts_batch = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as i64;
                    kv_upsert_batch_map(&db, ONLINE_GENRE_CACHE_KEY, &store, ts_batch);
                    store_dirty = false;
                }
                let _ = app_h.emit("library:genresUpdated", serde_json::json!({ "albums": albs }));
            }

            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        if !net_patches.is_empty() {
            let db_p = db.clone();
            let _ = tokio::task::spawn_blocking(move || db_p.update_tracks_partial(&net_patches)).await;
            lib_snap.invalidate_catalog();
            let _ = app_h.emit("library:genresUpdated", serde_json::json!({ "albums": net_albums }));
        }
        if store_dirty {
            let ts_batch = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            kv_upsert_batch_map(&db, ONLINE_GENRE_CACHE_KEY, &store, ts_batch);
        }
    });

    Ok(serde_json::json!({ "started": true }))
}

#[tauri::command]
pub async fn library_start_artist_resolve_backfill(
    app: AppHandle,
    lib_state: State<'_, LibraryState>,
    enrich_state: State<'_, Arc<EnrichControlState>>,
) -> Result<serde_json::Value, String> {
    if enrich_state
        .artist_resolve_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Ok(serde_json::json!({ "started": false }));
    }

    let app_h = app.clone();
    let db = lib_state.db.clone();
    let catalog_cache = lib_state.catalog_cache.clone();
    let rg_scan = lib_state.rg_scan.clone();
    let cred_gen = lib_state.credits_scan_generation.clone();
    let covers_dir = lib_state.covers_dir.clone();
    let enrich_ctrl = enrich_state.inner().clone();

    tokio::spawn(async move {
        let _guard = FlagGuard {
            flag: &enrich_ctrl.artist_resolve_running,
        };
        let lib_snap = LibraryState {
            db: db.clone(),
            covers_dir,
            rg_scan,
            credits_scan_generation: cred_gen,
            folder_scan: crate::commands::library::FolderScanControl::new(),
            catalog_cache,
            tracks_cache: Arc::new(std::sync::RwLock::new(None)),
            boot_preload: Arc::new(tokio::sync::Mutex::new(None)),
        };
        let Ok(catalog) = lib_snap.get_or_build_catalog().await else {
            return;
        };

        let unknown_titles: Vec<String> = catalog
            .payload
            .albums
            .iter()
            .filter(|a| is_unknown_artist_label(&a.artist) && clean_album_title_for_search(&a.title).chars().count() >= 2)
            .map(|a| a.title.clone())
            .collect();
        if unknown_titles.is_empty() {
            return;
        }

        let mut store = load_json_cache_map(&db, RESOLVED_ARTISTS_CACHE_KEY);
        let mut resolved_items: Vec<serde_json::Value> = Vec::new();
        let mut store_dirty = false;

        for title in unknown_titles.into_iter().take(80) {
            let key = clean_album_title_for_search(&title).to_lowercase();
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            let raw_cached = store
                .get(&key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");

            if let Some(miss_ts_str) = raw_cached.strip_prefix("__MISS__:") {
                if let Ok(ts) = miss_ts_str.parse::<u64>() {
                    if now_ms.saturating_sub(ts) < 30 * 86_400 * 1000 {
                        continue;
                    }
                }
            } else if !raw_cached.is_empty() && !is_unknown_artist_label(raw_cached) {
                let db_u = db.clone();
                let t_c = title.clone();
                let a_c = raw_cached.to_string();
                if let Ok(Ok(updated_rows)) =
                    tokio::task::spawn_blocking(move || db_u.update_album_artist(&t_c, &a_c)).await
                {
                    if updated_rows > 0 {
                        resolved_items.push(serde_json::json!({
                            "title": title,
                            "artist": raw_cached,
                        }));
                    }
                }
                continue;
            }

            let resolved = {
                let fetched = metadata_find_artist_by_album(title.clone()).await.ok().flatten();
                if let Some(ref art) = fetched {
                    let trimmed = art.trim();
                    if !trimmed.is_empty() && !is_unknown_artist_label(trimmed) {
                        store.insert(key, serde_json::json!(trimmed));
                        store_dirty = true;
                        Some(trimmed.to_string())
                    } else {
                        store.insert(key, serde_json::json!(format!("__MISS__:{}", now_ms)));
                        store_dirty = true;
                        None
                    }
                } else {
                    store.insert(key, serde_json::json!(format!("__MISS__:{}", now_ms)));
                    store_dirty = true;
                    None
                }
            };

            if let Some(art_name) = resolved {
                let db_u = db.clone();
                let t_c = title.clone();
                let a_c = art_name.clone();
                if let Ok(Ok(updated_rows)) =
                    tokio::task::spawn_blocking(move || db_u.update_album_artist(&t_c, &a_c)).await
                {
                    if updated_rows > 0 {
                        resolved_items.push(serde_json::json!({
                            "title": title,
                            "artist": art_name,
                        }));
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        if store_dirty {
            let ts_batch = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            kv_upsert_batch_map(&db, RESOLVED_ARTISTS_CACHE_KEY, &store, ts_batch);
        }
        if !resolved_items.is_empty() {
            lib_snap.invalidate_catalog();
            let _ = app_h.emit("library:artistsResolved", serde_json::json!({ "albums": resolved_items }));
        }
    });

    Ok(serde_json::json!({ "started": true }))
}

#[tauri::command]
pub async fn library_stop_ratings_backfill(
    enrich_state: State<'_, Arc<EnrichControlState>>,
) -> Result<(), String> {
    enrich_state.cancel_ratings_backfill();
    Ok(())
}

#[tauri::command]
pub async fn library_start_ratings_backfill(
    app: AppHandle,
    lib_state: State<'_, LibraryState>,
    enrich_state: State<'_, Arc<EnrichControlState>>,
) -> Result<serde_json::Value, String> {
    if enrich_state
        .ratings_backfill_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Ok(serde_json::json!({ "started": false }));
    }

    let cancel = Arc::new(AtomicBool::new(false));
    if let Ok(mut guard) = enrich_state.ratings_backfill_cancel.lock() {
        if let Some(prev) = guard.replace(cancel.clone()) {
            prev.store(true, Ordering::SeqCst);
        }
    }

    let app_h = app.clone();
    let db = lib_state.db.clone();
    let catalog_cache = lib_state.catalog_cache.clone();
    let rg_scan = lib_state.rg_scan.clone();
    let cred_gen = lib_state.credits_scan_generation.clone();
    let covers_dir = lib_state.covers_dir.clone();
    let enrich_ctrl = enrich_state.inner().clone();

    tokio::spawn(async move {
        let _guard = FlagGuard {
            flag: &enrich_ctrl.ratings_backfill_running,
        };
        let lib_snap = LibraryState {
            db: db.clone(),
            covers_dir,
            rg_scan,
            credits_scan_generation: cred_gen,
            folder_scan: crate::commands::library::FolderScanControl::new(),
            catalog_cache,
            tracks_cache: Arc::new(std::sync::RwLock::new(None)),
            boot_preload: Arc::new(tokio::sync::Mutex::new(None)),
        };
        let Ok(catalog) = lib_snap.get_or_build_catalog().await else {
            return;
        };

        let existing_ratings = db.get_all_album_ratings().unwrap_or_default();
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let mut queue: Vec<(String, String, String)> = Vec::new();
        for alb in &catalog.payload.albums {
            if alb.is_tidal || alb.title.trim().is_empty() || is_generic_local_placeholder(&alb.title, &alb.artist) {
                continue;
            }
            let key = format!(
                "local:{}||{}",
                alb.title.trim().to_lowercase(),
                alb.artist.trim().to_lowercase()
            );
            if let Some(entry) = existing_ratings.external.get(&key) {
                let ts = entry.ts.max(0) as u64;
                let ttl_ms = if entry.found {
                    EXT_RATING_HIT_TTL_SECS * 1000
                } else {
                    EXT_RATING_MISS_TTL_SECS * 1000
                };
                if now_ms.saturating_sub(ts) < ttl_ms {
                    continue;
                }
            }
            queue.push((key, alb.title.clone(), alb.artist.clone()));
        }

        let total = queue.len();
        if total == 0 {
            let _ = app_h.emit(
                "library:ratingsUpdated",
                serde_json::json!({ "updates": [], "running": false, "processed": 0, "total": 0, "message": "" }),
            );
            return;
        }

        let mut dirty_updates: Vec<serde_json::Value> = Vec::new();
        for (idx, (key, title, artist)) in queue.into_iter().take(120).enumerate() {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            if mb_is_cooling_down() && discogs_is_cooling_down() {
                let _ = app_h.emit(
                    "library:ratingsUpdated",
                    serde_json::json!({
                        "updates": [],
                        "running": true,
                        "processed": idx,
                        "total": total,
                        "message": "線上評分來源限流冷卻中，暫緩補齊..."
                    }),
                );
                break;
            }

            let Ok(res) = metadata_fetch_album_rating(title, Some(artist), Some(true), Some(true)).await else {
                continue;
            };
            let ts_now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;

            let found = res.get("found").and_then(|v| v.as_bool()).unwrap_or(false);
            let status = res.get("status").and_then(|v| v.as_str()).unwrap_or("");
            if found {
                let rating = res.get("rating").and_then(|v| v.as_f64()).unwrap_or(0.0);
                if rating > 0.0 {
                    let votes = res.get("votes").and_then(|v| v.as_u64()).unwrap_or(0);
                    let source = res.get("source").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let _ = db.set_external_album_rating(&key, true, rating, votes, &source, ts_now);
                    let entry = serde_json::json!({
                        "found": true,
                        "rating": rating,
                        "votes": votes,
                        "source": source,
                        "ts": ts_now,
                    });
                    dirty_updates.push(serde_json::json!({ "key": key, "entry": entry }));
                }
            } else if status == "not_found" {
                let _ = db.set_external_album_rating(&key, false, 0.0, 0, "", ts_now);
                let entry = serde_json::json!({ "found": false, "ts": ts_now });
                dirty_updates.push(serde_json::json!({ "key": key, "entry": entry }));
            } else if status == "rate_limited" {
                let _ = app_h.emit(
                    "library:ratingsUpdated",
                    serde_json::json!({
                        "updates": dirty_updates,
                        "running": true,
                        "processed": idx,
                        "total": total,
                        "message": "評分來源限流，等待冷卻..."
                    }),
                );
                dirty_updates.clear();
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }

            if dirty_updates.len() >= 5 {
                let _ = app_h.emit(
                    "library:ratingsUpdated",
                    serde_json::json!({
                        "updates": dirty_updates,
                        "running": true,
                        "processed": idx + 1,
                        "total": total,
                        "message": format!("正在補齊專輯評分 ({}/{})...", idx + 1, total)
                    }),
                );
                dirty_updates.clear();
            }

            tokio::time::sleep(Duration::from_millis(650)).await;
        }

        if !dirty_updates.is_empty() {
            let _ = app_h.emit(
                "library:ratingsUpdated",
                serde_json::json!({
                    "updates": dirty_updates,
                    "running": false,
                    "processed": total,
                    "total": total,
                    "message": ""
                }),
            );
        } else {
            let _ = app_h.emit(
                "library:ratingsUpdated",
                serde_json::json!({
                    "updates": [],
                    "running": false,
                    "processed": total,
                    "total": total,
                    "message": ""
                }),
            );
        }
    });

    Ok(serde_json::json!({ "started": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_short_backoff_miss_ts_is_fresh_for_six_hours_only() {
        let now = 2_000_000_000u64;
        let ts = short_backoff_miss_ts(now);
        let entry = serde_json::json!({ "mb": ts });
        assert!(is_single_miss_fresh(Some(&entry), "mb", now));
        assert!(is_single_miss_fresh(Some(&entry), "mb", now + 5 * 3600));
        assert!(!is_single_miss_fresh(Some(&entry), "mb", now + 6 * 3600 + 1));
    }

    const ALL: ProviderSet = ProviderSet { tidal: true, wiki: true, mb: true };
    const MB: ProviderSet = ProviderSet { tidal: false, wiki: false, mb: true };

    fn queue_from_db(db: &LibraryDatabase, tidal_on: bool, now: u64) -> CreditLookupQueue {
        let mut tracks = db.get_all_tracks().unwrap();
        let catalog = roo_library::LibraryCatalog::build_from_tracks(&mut tracks);
        build_credit_lookup_queue(db, &catalog, tidal_on, now)
    }

    fn library_with_albums(count: usize) -> LibraryDatabase {
        let db = LibraryDatabase::in_memory().unwrap();
        let tracks: Vec<_> = (0..count)
            .map(|i| {
                roo_library::TrackRecord::from_json_value(&serde_json::json!({
                    "id": format!("t{i}"),
                    "filePath": format!("C:\\nonexistent\\{i}.flac"),
                    "title": format!("Song {i}"),
                    "artist": format!("Artist {i}"),
                    "albumArtist": format!("Artist {i}"),
                    "album": format!("Album {i}")
                }))
            })
            .collect();
        db.bulk_upsert_tracks(&tracks).unwrap();
        db
    }

    /// Serves up to `max` albums with the `ready` providers, all answering "no match".
    fn answer_no_match(db: &LibraryDatabase, queue: &mut CreditLookupQueue, ready: ProviderSet, max: usize, now: u64) {
        for _ in 0..max {
            let Some((idx, eff)) = queue.next(ready) else { break };
            let key = queue.items[idx].req.album_key.clone();
            for (used, provider) in [(eff.tidal, "tidal"), (eff.wiki, "wiki"), (eff.mb, "mb")] {
                if used {
                    upsert_single_miss_entry(db, &key, provider, now);
                }
            }
            queue.settle(idx, eff, false);
        }
    }

    #[test]
    fn test_credit_queue_counts_whole_library_and_survives_restart() {
        let now = 2_000_000_000u64;
        let db = library_with_albums(400);
        let mut first = queue_from_db(&db, true, now);
        assert_eq!(first.len(), 400);
        answer_no_match(&db, &mut first, ALL, 170, now);
        assert_eq!(first.len(), 230);

        let mut second = queue_from_db(&db, true, now + 60);
        assert_eq!(second.len(), 230);
        answer_no_match(&db, &mut second, ALL, usize::MAX, now + 60);
        assert_eq!(second.len(), 0);
        assert_eq!(queue_from_db(&db, true, now + 120).len(), 0);
    }

    #[test]
    fn test_busy_provider_does_not_block_other_providers() {
        let now = 2_000_000_000u64;
        let db = library_with_albums(200);
        let mut queue = queue_from_db(&db, true, now);
        let mb_busy = ProviderSet { mb: false, ..ALL };
        answer_no_match(&db, &mut queue, mb_busy, usize::MAX, now);

        // TIDAL was asked for every album; all of them still wait for MusicBrainz only
        assert_eq!(queue.len(), 200);
        assert_eq!(queue.needed(), MB);
        assert!(queue.next(mb_busy).is_none());
        assert_eq!((queue.count_ready(mb_busy), queue.count_ready(ALL)), (0, 200));
        let restarted = queue_from_db(&db, true, now + 60);
        assert_eq!(restarted.len(), 200);
        assert_eq!(restarted.needed(), MB);
    }

    #[test]
    fn test_credit_queue_settle() {
        let now = 2_000_000_000u64;
        let db = library_with_albums(3);
        let mut queue = queue_from_db(&db, true, now);
        // A busy provider keeps its album in the queue
        queue.settle(0, ProviderSet::default(), false);
        assert_eq!(queue.len(), 3);
        // A match ends the lookup even though other providers were not asked
        queue.settle(0, ProviderSet { tidal: true, ..Default::default() }, true);
        assert_eq!(queue.len(), 2);
        queue.drop_tidal();
        assert_eq!(queue.needed(), MB);
    }

    #[test]
    fn test_provider_pause_grows_and_resets() {
        let mut pause = ProviderPause::new(48);
        let waits: Vec<u64> = (0..6)
            .map(|_| {
                pause.on_busy(1000);
                pause.until - 1000
            })
            .collect();
        assert_eq!(waits, [48, 120, 300, 600, 600, 600]);
        pause.on_ok();
        assert_eq!(pause.until, 0);
        pause.on_network_error(1000);
        pause.on_network_error(1000);
        assert_eq!(pause.until, 0);
        pause.on_network_error(1000);
        assert_eq!(pause.until, 1048);
    }

    #[test]
    fn test_timeout_backs_off_only_unanswered_providers() {
        let db = LibraryDatabase::in_memory().unwrap();
        let now = now_unix_secs();
        upsert_single_miss_entry(&db, "local:a||b", "tidal", now);
        let failed = back_off_unanswered_providers(&db, "local:a||b", ProviderSet { wiki: false, ..ALL });
        assert_eq!(failed, MB);
        let misses = load_json_cache_map(&db, CREDIT_MISS_CACHE_KEY);
        assert!(is_miss_fresh(&misses, "local:a||b", "tidal", now + 7 * 3600));
        assert!(is_miss_fresh(&misses, "local:a||b", "mb", now));
        assert!(!is_miss_fresh(&misses, "local:a||b", "mb", now + 7 * 3600));
    }
}
