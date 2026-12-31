use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use axum::{
    extract::{ConnectInfo, Path, Query, State},
    http::{header, HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get, post},
    Router,
};
use tower_http::cors::CorsLayer;
use crate::session::{
    generate_audio_stream, get_progressive_session, DspStreamOptions, GeneratedStream, ProgressiveSession,
};
use anyhow::Result;
use roo_dsp::{LiveChunk, LiveFormat};

pub static STREAM_CACHE: std::sync::LazyLock<RwLock<HashMap<String, Arc<GeneratedStream>>>> =
    std::sync::LazyLock::new(|| RwLock::new(HashMap::new()));

static COVER_TOKEN_REGISTRY: std::sync::LazyLock<RwLock<HashMap<String, (Option<String>, Option<String>)>>> =
    std::sync::LazyLock::new(|| RwLock::new(HashMap::new()));

static EMBEDDED_COVER_CACHE: std::sync::LazyLock<RwLock<HashMap<String, Vec<u8>>>> =
    std::sync::LazyLock::new(|| RwLock::new(HashMap::new()));

static COVER_HTTP_CLIENT: std::sync::LazyLock<reqwest::Client> =
    std::sync::LazyLock::new(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .pool_max_idle_per_host(4)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    });

/// Origin of the app's own window, the only page that may use `/cover`.
const APP_ORIGIN: &str = if cfg!(any(windows, target_os = "android")) {
    "http://tauri.localhost"
} else {
    "tauri://localhost"
};

const MAX_COVER_BYTES: usize = 32 * 1024 * 1024;

/// Folders of the app itself that hold cover images and artist portraits.
static COVER_DIRS: std::sync::LazyLock<RwLock<Vec<std::path::PathBuf>>> =
    std::sync::LazyLock::new(|| RwLock::new(Vec::new()));

pub fn register_cover_dirs(dirs: Vec<std::path::PathBuf>) {
    if let Ok(mut w) = COVER_DIRS.write() {
        *w = dirs;
    }
}

/// Changes on every start. `/sox-stream` and `/dsd-stream` play any local file by path (imported
/// playlists may point outside the library), so only the app's own window, which knows it, may use them.
static APP_STREAM_KEY: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    use rand::RngCore;
    let mut key = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut key);
    key.iter().map(|b| format!("{b:02x}")).collect()
});

pub fn app_stream_key() -> &'static str {
    &APP_STREAM_KEY
}

#[derive(Clone)]
struct AirPlayRxLiveSource {
    pcm_tx: tokio::sync::broadcast::Sender<LiveChunk>,
    output_rate: Arc<std::sync::atomic::AtomicU32>,
    dsd_rate: Arc<std::sync::atomic::AtomicU32>,
    pcm_bits: Arc<std::sync::atomic::AtomicU16>,
    preroll: Arc<std::sync::Mutex<LivePrerollRing>>,
    active_clients: Arc<std::sync::atomic::AtomicUsize>,
    tap_running: Arc<std::sync::atomic::AtomicBool>,
}

const PREROLL_MAX_AGE_MS: u64 = 2500;
const PREROLL_MAX_BYTES: usize = 16 * 1024 * 1024;
/// How far back a player can start for the beginning of a song; DSD512 needs 5.6 MB per second.
const SONG_START_MAX_AGE_MS: u64 = 8000;
const SONG_START_MAX_BYTES: usize = 48 * 1024 * 1024;
/// Silence before a song, during which a DAC locks on and unmutes.
const SONG_LEAD_IN_MS: u64 = 600;
const SONG_LEAD_IN_MAX_MS: u64 = 8000;
/// Live audio younger than this means that the stream is flowing.
const FLOWING_MS: u128 = 300;

struct LivePrerollRing {
    format: LiveFormat,
    total_bytes: usize,
    chunks: std::collections::VecDeque<(std::time::Instant, Vec<u8>)>,
    max_age_ms: u64,
    max_bytes: usize,
    song_start: Option<std::time::Instant>,
    /// The song was chosen and did not follow the one before by itself
    song_chosen: bool,
    last_open: Option<std::time::Instant>,
}

impl LivePrerollRing {
    fn new() -> Self {
        Self {
            format: LiveFormat::default(),
            total_bytes: 0,
            chunks: std::collections::VecDeque::new(),
            max_age_ms: PREROLL_MAX_AGE_MS,
            max_bytes: PREROLL_MAX_BYTES,
            song_start: None,
            song_chosen: false,
            last_open: None,
        }
    }

    fn for_songs() -> Self {
        Self { max_age_ms: SONG_START_MAX_AGE_MS, max_bytes: SONG_START_MAX_BYTES, ..Self::new() }
    }

    fn clear(&mut self) {
        self.chunks.clear();
        self.total_bytes = 0;
    }

    /// Age of the current song's beginning, while the ring still holds it.
    fn song_age_ms(&self, now: std::time::Instant) -> Option<u64> {
        let age = now.saturating_duration_since(self.song_start?).as_millis() as u64;
        (age <= self.max_age_ms).then_some(age)
    }

    fn push(&mut self, format: LiveFormat, data: Vec<u8>, now: std::time::Instant) {
        if data.is_empty() {
            return;
        }
        if self.format != format {
            self.chunks.clear();
            self.total_bytes = 0;
            self.format = format;
        }
        self.total_bytes += data.len();
        self.chunks.push_back((now, data));
        while let Some((ts, _)) = self.chunks.front() {
            let expired = now.duration_since(*ts).as_millis() as u64 > self.max_age_ms;
            if expired || self.total_bytes > self.max_bytes {
                if let Some((_, old)) = self.chunks.pop_front() {
                    self.total_bytes = self.total_bytes.saturating_sub(old.len());
                }
            } else {
                break;
            }
        }
    }

    fn snapshot_aligned(
        &self,
        format: LiveFormat,
        preroll_ms: u64,
        align: usize,
        now: std::time::Instant,
    ) -> Vec<u8> {
        if preroll_ms == 0 || self.format != format || self.chunks.is_empty() {
            return Vec::new();
        }
        let max_age = std::time::Duration::from_millis(preroll_ms.min(self.max_age_ms));
        let mut out = Vec::new();
        for (ts, chunk) in &self.chunks {
            if now.duration_since(*ts) <= max_age && align > 0 && chunk.len() % align == 0 {
                out.extend_from_slice(chunk);
            }
        }
        out
    }
}

fn ensure_capture_preroll_tap(src: &AirPlayRxLiveSource) {
    if src
        .tap_running
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Relaxed,
        )
        .is_err()
    {
        return;
    }
    let mut rx = src.pcm_tx.subscribe();
    let preroll = Arc::clone(&src.preroll);
    let active_clients = Arc::clone(&src.active_clients);
    let tap_running = Arc::clone(&src.tap_running);

    tokio::spawn(async move {
        let mut idle_since: Option<std::time::Instant> = None;
        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await {
                Ok(Ok(chunk)) => {
                    if let Ok(mut guard) = preroll.lock() {
                        guard.push(chunk.format, chunk.data, std::time::Instant::now());
                    }
                    if active_clients.load(std::sync::atomic::Ordering::Relaxed) > 0 {
                        idle_since = None;
                    } else if let Some(since) = idle_since {
                        if since.elapsed() >= std::time::Duration::from_secs(10) {
                            break;
                        }
                    } else {
                        idle_since = Some(std::time::Instant::now());
                    }
                }
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => break,
                Err(_) => {
                    if active_clients.load(std::sync::atomic::Ordering::Relaxed) > 0 {
                        idle_since = None;
                    } else {
                        let since = idle_since.get_or_insert_with(std::time::Instant::now);
                        if since.elapsed() >= std::time::Duration::from_secs(10) {
                            break;
                        }
                    }
                }
            }
        }
        if let Ok(mut guard) = preroll.lock() {
            guard.clear();
        }
        tap_running.store(false, std::sync::atomic::Ordering::Release);
    });
}

static AIRPLAY_RX_SOURCE: std::sync::LazyLock<RwLock<Option<AirPlayRxLiveSource>>> =
    std::sync::LazyLock::new(|| RwLock::new(None));

pub fn register_airplay_receiver_source(
    pcm_tx: tokio::sync::broadcast::Sender<LiveChunk>,
    output_rate: Arc<std::sync::atomic::AtomicU32>,
    dsd_rate: Arc<std::sync::atomic::AtomicU32>,
    pcm_bits: Arc<std::sync::atomic::AtomicU16>,
) {
    if let Ok(mut w) = AIRPLAY_RX_SOURCE.write() {
        *w = Some(AirPlayRxLiveSource {
            pcm_tx,
            output_rate,
            dsd_rate,
            pcm_bits,
            preroll: Arc::new(std::sync::Mutex::new(LivePrerollRing::new())),
            active_clients: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            tap_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
    }
}

static CAPTURE_RX_SOURCE: std::sync::LazyLock<RwLock<Option<AirPlayRxLiveSource>>> =
    std::sync::LazyLock::new(|| RwLock::new(None));

pub fn register_audio_capture_source(
    pcm_tx: tokio::sync::broadcast::Sender<LiveChunk>,
    output_rate: Arc<std::sync::atomic::AtomicU32>,
    dsd_rate: Arc<std::sync::atomic::AtomicU32>,
    pcm_bits: Arc<std::sync::atomic::AtomicU16>,
) {
    if let Ok(mut w) = CAPTURE_RX_SOURCE.write() {
        *w = Some(AirPlayRxLiveSource {
            pcm_tx,
            output_rate,
            dsd_rate,
            pcm_bits,
            preroll: Arc::new(std::sync::Mutex::new(LivePrerollRing::for_songs())),
            active_clients: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            tap_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
    }
}

static RADIO_RX_SOURCE: std::sync::LazyLock<RwLock<Option<AirPlayRxLiveSource>>> =
    std::sync::LazyLock::new(|| RwLock::new(None));

pub fn register_radio_live_source(
    pcm_tx: tokio::sync::broadcast::Sender<LiveChunk>,
    output_rate: Arc<std::sync::atomic::AtomicU32>,
    dsd_rate: Arc<std::sync::atomic::AtomicU32>,
    pcm_bits: Arc<std::sync::atomic::AtomicU16>,
) {
    if let Ok(mut w) = RADIO_RX_SOURCE.write() {
        *w = Some(AirPlayRxLiveSource {
            pcm_tx,
            output_rate,
            dsd_rate,
            pcm_bits,
            preroll: Arc::new(std::sync::Mutex::new(LivePrerollRing::new())),
            active_clients: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            tap_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
    }
}

pub type DlnaRxHttpHandler =
    Arc<dyn Fn(&str, Option<&str>, &str) -> (u16, &'static str, String) + Send + Sync>;

static DLNA_RX_HANDLER: std::sync::LazyLock<RwLock<Option<DlnaRxHttpHandler>>> =
    std::sync::LazyLock::new(|| RwLock::new(None));

pub fn register_dlna_receiver_handler(handler: DlnaRxHttpHandler) {
    if let Ok(mut w) = DLNA_RX_HANDLER.write() {
        *w = Some(handler);
    }
}

pub fn register_cover_for_token(token: &str, cover_path: Option<String>, file_path: Option<String>) {
    let mut write = COVER_TOKEN_REGISTRY.write().unwrap();
    if write.len() > 200 {
        write.clear();
    }
    write.insert(token.to_string(), (cover_path, file_path));
}

/// Covers for a receiver with a screen of its own, which are larger than those for other devices.
const SCREEN_COVER: &str = "screen-";

/// Makes a cover available to a receiver with a screen. Returns the path of its address, which stays
/// the same for the same cover.
pub fn register_screen_cover(cover: Option<String>, file_path: Option<String>) -> Option<String> {
    use std::hash::{Hash, Hasher};
    let cover = cover.filter(|c| !c.trim().is_empty());
    if cover.is_none() && file_path.is_none() {
        return None;
    }
    let mut h = std::hash::DefaultHasher::new();
    (&cover, &file_path).hash(&mut h);
    let token = format!("{SCREEN_COVER}{:016x}", h.finish());
    register_cover_for_token(&token, cover, file_path);
    Some(format!("/cover/{token}/cover.jpg"))
}

pub struct StreamServerState;

pub struct StreamServer {
    port: u16,
    state: Arc<StreamServerState>,
}

impl StreamServer {
    pub fn new(port: u16) -> Self {
        Self {
            port,
            state: Arc::new(StreamServerState),
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub async fn run(&self) -> Result<()> {
        let app = build_router(self.state.clone());

        let addr = SocketAddr::from(([0, 0, 0, 0], self.port));
        let listener = tokio::net::TcpListener::bind(addr).await?;
        tracing::info!("Audio stream server listening on http://{} (TCP_NODELAY enabled)", addr);

        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
            .tcp_nodelay(true)
            .await?;
        Ok(())
    }
}

/// Notes who fetches audio. A device that stays silent often never came for the stream, or left early.
async fn log_audio_request(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let path = req.uri().path();
    let is_live = path.contains("/live.");
    if !is_live && !path.starts_with("/stream/") && !path.ends_with("-stream") {
        return next.run(req).await;
    }
    let what = match req.uri().query().filter(|_| is_live) {
        Some(query) => format!("{} {path}?{query}", req.method()),
        None => format!("{} {path}", req.method()),
    };
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip().to_canonical().to_string());
    let header = |headers: &HeaderMap, name| headers.get(name).and_then(|v: &header::HeaderValue| v.to_str().ok()).unwrap_or("-").to_string();
    let (range, agent) = (header(req.headers(), header::RANGE), header(req.headers(), header::USER_AGENT));
    let resp = next.run(req).await;
    let (status, peer) = (resp.status(), peer.unwrap_or_default());
    // The window's own player always names the same browser
    let agent = if peer == "127.0.0.1" { "" } else { agent.as_str() };
    if status.is_client_error() || status.is_server_error() {
        tracing::warn!("[Stream] {peer} {what} range {range} -> {status} {agent}");
    } else {
        tracing::info!("[Stream] {peer} {what} range {range} -> {} {agent}", status.as_u16());
    }
    resp
}

fn build_router(state: Arc<StreamServerState>) -> Router {
    let app_streams = Router::new()
        .route("/sox-stream", get(handle_stream))
        .route("/dsd-stream", get(handle_dsd_stream))
        .route_layer(axum::middleware::from_fn(require_app_stream_key));
    Router::new()
        .route("/display", get(crate::display::handle_display_page))
        .route("/display/", get(crate::display::handle_display_page))
        .route("/display/lyrics-backdrop.js", get(crate::display::handle_display_backdrop_js))
        .route("/display/zh-hant.js", get(crate::display::handle_display_zh_hant_js))
        .route("/display/state", get(crate::display::handle_display_state))
        .route("/stream/:token/:filename", get(handle_stream_token))
        .route("/stream/:token", get(handle_stream_token_simple))
        .route("/cover/:token/:filename", get(handle_cover_token))
        .route("/cover/:token", get(handle_cover_token_simple))
        .route("/airplay-receiver/live.wav", get(handle_airplay_receiver_live_wav))
        .route("/airplay-receiver/live.dsf", get(handle_airplay_receiver_live_dsf))
        .route("/airplay-receiver/live.dff", get(handle_airplay_receiver_live_dff))
        .route("/airplay-receiver/q/:qs/live.dff", get(handle_airplay_receiver_live_dff_path))
        .route("/capture-rx/live.wav", get(handle_capture_live_wav))
        .route("/capture-rx/live.dsf", get(handle_capture_live_dsf))
        .route("/capture-rx/live.dff", get(handle_capture_live_dff))
        .route("/capture-rx/q/:qs/live.dff", get(handle_capture_live_dff_path))
        .route("/radio-rx/live.wav", get(handle_radio_live_wav))
        .route("/radio-rx/live.dsf", get(handle_radio_live_dsf))
        .route("/radio-rx/live.dff", get(handle_radio_live_dff))
        .route("/radio-rx/q/:qs/live.dff", get(handle_radio_live_dff_path))
        .route("/dlna-rx/device.xml", get(handle_dlna_rx_device_xml))
        .route("/dlna-rx/scpd/:name", get(handle_dlna_rx_scpd))
        .route("/dlna-rx/control/:svc", post(handle_dlna_rx_control))
        .route("/dlna-rx/event/:svc", any(handle_dlna_rx_event))
        .route("/app-icon.jpg", get(handle_app_icon))
        .route(
            "/rest/:method",
            get(crate::subsonic::handle_subsonic_rest).post(crate::subsonic::handle_subsonic_rest),
        )
        .layer(axum::middleware::from_fn(log_audio_request))
        .layer(CorsLayer::permissive())
        // Added after the CORS layer on purpose: other websites must not be able to read these
        .route("/cover", get(handle_cover))
        .merge(app_streams)
        .with_state(state)
}

const FALLBACK_JPEG: &[u8] = &[
    0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x01, 0x00, 0x48,
    0x00, 0x48, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06, 0x05, 0x08,
    0x07, 0x07, 0x07, 0x09, 0x09, 0x08, 0x0a, 0x0c, 0x14, 0x0d, 0x0c, 0x0b, 0x0b, 0x0c, 0x19, 0x12,
    0x13, 0x0f, 0x14, 0x1d, 0x1a, 0x1f, 0x1e, 0x1d, 0x1a, 0x1c, 0x1c, 0x20, 0x24, 0x2e, 0x27, 0x20,
    0x22, 0x2c, 0x23, 0x1c, 0x1c, 0x28, 0x37, 0x29, 0x2c, 0x30, 0x31, 0x34, 0x34, 0x34, 0x1f, 0x27,
    0x39, 0x3d, 0x38, 0x32, 0x3c, 0x2e, 0x33, 0x34, 0x32, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x01,
    0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xff, 0xc4, 0x00, 0x1f, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01,
    0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04,
    0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3f,
    0x00, 0xbf, 0x80, 0xff, 0xd9,
];

const APP_ICON_PNG: &[u8] = include_bytes!("../../../frontend/icon.png");

static APP_ICON_JPEG: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
    let Ok(img) = image::load_from_memory(APP_ICON_PNG) else {
        return FALLBACK_JPEG.to_vec();
    };
    let resized = img
        .resize_exact(360, 360, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let mut rgb = image::RgbImage::from_pixel(360, 360, image::Rgb([0x12, 0x12, 0x1a]));
    for (x, y, px) in resized.enumerate_pixels() {
        let a = px[3] as f32 / 255.0;
        let inv = 1.0 - a;
        let bg = rgb.get_pixel(x, y);
        let r = (px[0] as f32 * a + bg[0] as f32 * inv).round().clamp(0.0, 255.0) as u8;
        let g = (px[1] as f32 * a + bg[1] as f32 * inv).round().clamp(0.0, 255.0) as u8;
        let b = (px[2] as f32 * a + bg[2] as f32 * inv).round().clamp(0.0, 255.0) as u8;
        rgb.put_pixel(x, y, image::Rgb([r, g, b]));
    }
    let dyn_rgb = image::DynamicImage::ImageRgb8(rgb);
    let mut out = Vec::new();
    if dyn_rgb
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Jpeg)
        .is_ok()
        && !out.is_empty()
    {
        out
    } else {
        FALLBACK_JPEG.to_vec()
    }
});

async fn handle_app_icon() -> Response {
    dlna_image_response(StatusCode::OK, "image/jpeg", APP_ICON_JPEG.clone())
}

fn dlna_image_response(status: StatusCode, mime: &str, data: Vec<u8>) -> Response {
    let mut resp = (status, data).into_response();
    let headers = resp.headers_mut();
    if let Ok(hv) = mime.parse() {
        headers.insert(header::CONTENT_TYPE, hv);
    } else {
        headers.insert(header::CONTENT_TYPE, "image/jpeg".parse().unwrap());
    }
    headers.insert(header::CACHE_CONTROL, "public, max-age=2592000, immutable".parse().unwrap());
    headers.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    headers.insert("transferMode.dlna.org", "Interactive".parse().unwrap());
    let dlna_pn = if mime.contains("png") {
        "PNG_LRG"
    } else {
        "JPEG_LRG"
    };
    let dlna_features = format!("DLNA.ORG_PN={};DLNA.ORG_OP=00;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=00900000000000000000000000000000", dlna_pn);
    if let Ok(val) = dlna_features.parse() {
        headers.insert("contentFeatures.dlna.org", val);
    }
    resp
}

#[derive(serde::Deserialize)]
struct CoverQuery {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    file_path: Option<String>,
    #[serde(default)]
    size: Option<u32>,
}

/// Covers for the app's own window. Other devices use `/cover/<token>`, which only serves
/// what the app registered for them.
async fn handle_cover(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<CoverQuery>,
) -> Response {
    let fetches_remote_url = q.url.is_some()
        || q.path
            .as_deref()
            .is_some_and(|p| p.starts_with("http://") || p.starts_with("https://"));
    // The app always loads remote images in CORS mode, so those requests must carry its origin
    if !is_app_request(peer, &headers) || (fetches_remote_url && !headers.contains_key(header::ORIGIN)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut resp = resolve_cover_response(CoverQuery { file_path: None, ..q }).await;
    resp.headers_mut()
        .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, header::HeaderValue::from_static(APP_ORIGIN));
    resp
}

#[derive(serde::Deserialize)]
struct StreamKeyQuery {
    key: Option<String>,
}

/// Local files for the app's own window. Other devices use `/stream/<token>`.
async fn require_app_stream_key(
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Query(q): Query<StreamKeyQuery>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if !is_app_request(peer, req.headers()) || q.key.as_deref() != Some(app_stream_key()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut resp = next.run(req).await;
    resp.headers_mut()
        .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, header::HeaderValue::from_static(APP_ORIGIN));
    resp
}

/// Whether a request comes from this computer and not from a foreign website.
fn is_app_request(peer: SocketAddr, headers: &HeaderMap) -> bool {
    if !peer.ip().to_canonical().is_loopback() {
        return false;
    }
    // A website whose domain is made to resolve to 127.0.0.1 still sends its own host name
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let host_name = host.rsplit_once(':').map(|(name, _)| name).unwrap_or(host);
    if host_name != "127.0.0.1" && !host_name.eq_ignore_ascii_case("localhost") {
        return false;
    }
    // Plain <img> and <audio> requests carry no origin
    headers
        .get(header::ORIGIN)
        .map_or(true, |origin| origin.as_bytes() == APP_ORIGIN.as_bytes())
}

/// Lexical check that `path` is below `root`; it never touches the disk, because merely looking up
/// a path on a foreign network share would already send the user's Windows credentials there.
fn is_path_within(root: &str, path: &str) -> bool {
    let normalize = |raw: &str| {
        let unified = raw.replace('\\', "/");
        if cfg!(windows) {
            unified.to_lowercase()
        } else {
            unified
        }
    };
    let (root, path) = (normalize(root), normalize(path));
    let root = root.trim_end_matches('/');
    !root.is_empty()
        && !path.split('/').any(|part| part == "..")
        && path.strip_prefix(root).is_some_and(|rest| rest.starts_with('/'))
}

/// Local covers may only come from the app's own cover folders or from the music library.
fn is_allowed_cover_path(path: &str) -> bool {
    let in_app_dirs = COVER_DIRS
        .read()
        .map(|dirs| dirs.iter().any(|d| is_path_within(&d.to_string_lossy(), path)))
        .unwrap_or(false);
    in_app_dirs || crate::subsonic::library_folders().iter().any(|f| is_path_within(f, path))
}

/// MIME type according to the file contents; `None` when the data is not an image.
fn sniff_image_mime(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if data.starts_with(b"BM") && data.get(6..10) == Some(&[0, 0, 0, 0]) {
        Some("image/bmp")
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if matches!(data.get(4..12), Some(b"ftypavif" | b"ftypavis")) {
        Some("image/avif")
    } else {
        None
    }
}

async fn handle_cover_token(
    axum::extract::Path((token, _filename)): axum::extract::Path<(String, String)>,
) -> Response {
    serve_cover_for_token(&token).await
}

async fn handle_cover_token_simple(
    axum::extract::Path(token): axum::extract::Path<String>,
) -> Response {
    serve_cover_for_token(&token).await
}

async fn serve_cover_for_token(token: &str) -> Response {
    let pair = {
        let read = COVER_TOKEN_REGISTRY.read().unwrap();
        read.get(token).cloned()
    };
    let for_screen = token.starts_with(SCREEN_COVER);
    let (cover_path, file_path) = pair.unwrap_or((None, None));
    let is_remote = cover_path.as_deref().is_some_and(|p| p.starts_with("http://") || p.starts_with("https://"));
    let q = CoverQuery {
        path: cover_path,
        url: None,
        file_path,
        size: Some(if for_screen { 0 } else { 360 }),
    };
    let resp = resolve_cover_response(q).await;
    if for_screen {
        return fit_cover_for_screen(resp).await;
    }
    if is_remote {
        fit_cover_for_device(resp).await
    } else {
        resp
    }
}

/// Without a cover there is no answer, so that the receiver shows its own placeholder.
async fn fit_cover_for_screen(resp: Response) -> Response {
    const MAX_SIDE: u32 = 1200;
    const MAX_BYTES: usize = 600 * 1024;
    let data = axum::body::to_bytes(resp.into_body(), MAX_COVER_BYTES).await.unwrap_or_default();
    let Some(mime) = sniff_image_mime(&data).filter(|_| data.as_ref() != FALLBACK_JPEG) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if mime == "image/jpeg" && data.len() <= MAX_BYTES {
        return dlna_image_response(StatusCode::OK, mime, data.to_vec());
    }
    let jpeg = tokio::task::spawn_blocking(move || {
        let mut img = image::load_from_memory(&data).ok()?;
        if img.width().max(img.height()) > MAX_SIDE {
            img = img.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::CatmullRom);
        }
        let mut out = Vec::new();
        // JPEG has no transparency
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90);
        img.to_rgb8().write_with_encoder(encoder).ok()?;
        Some(out)
    });
    match jpeg.await.ok().flatten() {
        Some(jpeg) => dlna_image_response(StatusCode::OK, "image/jpeg", jpeg),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Podcast artwork is often a 3000 px PNG; many players show only JPEG of a moderate size.
async fn fit_cover_for_device(resp: Response) -> Response {
    const MAX_SIDE: u32 = 800;
    const MAX_BYTES: usize = 300 * 1024;
    let Ok(data) = axum::body::to_bytes(resp.into_body(), MAX_COVER_BYTES).await else {
        return dlna_image_response(StatusCode::OK, "image/jpeg", FALLBACK_JPEG.to_vec());
    };
    let mime = sniff_image_mime(&data).unwrap_or("image/jpeg");
    if mime == "image/jpeg" && data.len() <= MAX_BYTES {
        return dlna_image_response(StatusCode::OK, mime, data.to_vec());
    }
    let source = data.clone();
    let jpeg = tokio::task::spawn_blocking(move || {
        let mut img = image::load_from_memory(&source).ok()?;
        if img.width().max(img.height()) > MAX_SIDE {
            img = img.thumbnail(MAX_SIDE, MAX_SIDE);
        }
        let mut out = Vec::new();
        // JPEG has no transparency
        image::DynamicImage::ImageRgb8(img.to_rgb8())
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Jpeg)
            .ok()?;
        Some(out)
    })
    .await
    .ok()
    .flatten();
    match jpeg {
        Some(jpeg) => dlna_image_response(StatusCode::OK, "image/jpeg", jpeg),
        None => dlna_image_response(StatusCode::OK, mime, data.to_vec()),
    }
}

pub(crate) async fn resolve_cover_for_subsonic(
    cover_path: Option<String>,
    file_path: Option<String>,
    size: Option<u32>,
) -> Response {
    resolve_cover_response(CoverQuery {
        path: cover_path,
        url: None,
        file_path,
        size,
    })
    .await
}

/// Resolve album artwork bytes & MIME type (`image/jpeg` or `image/png`) for AirPlay RAOP
/// `SET_PARAMETER` artwork push. Supports remote URLs, local image files, folder covers,
/// and embedded audio file tags.
pub async fn resolve_cover_bytes(
    cover_path: Option<String>,
    file_path: Option<String>,
    size: Option<u32>,
) -> Option<(String, Vec<u8>)> {
    let resp = resolve_cover_response(CoverQuery {
        path: cover_path,
        url: None,
        file_path,
        size,
    })
    .await;
    if !resp.status().is_success() {
        return None;
    }
    let raw_mime = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("image/jpeg")
        .to_ascii_lowercase();
    let mime = if raw_mime.contains("png") {
        "image/png".to_string()
    } else if raw_mime.contains("jpeg") || raw_mime.contains("jpg") {
        "image/jpeg".to_string()
    } else {
        // AirPlay 1 receivers primarily accept image/jpeg or image/png; skip SVG placeholders
        return None;
    };
    let body = axum::body::to_bytes(resp.into_body(), 2 * 1024 * 1024).await.ok()?;
    if body.is_empty() {
        return None;
    }
    Some((mime, body.to_vec()))
}

async fn resolve_cover_response(q: CoverQuery) -> Response {
    let target_size = q.size.unwrap_or(360);
    let use_app_icon_fallback = q.path.as_deref() == Some("__rooplayer_app_icon__");

    // 1. Remote HTTP/HTTPS URL proxy for DLNA devices
    let remote_url = q.url.as_deref().or_else(|| {
        q.path
            .as_deref()
            .filter(|p| !use_app_icon_fallback && (p.starts_with("http://") || p.starts_with("https://")))
    });

    if let Some(url) = remote_url {
        if let Ok(resp) = COVER_HTTP_CLIENT.get(url).send().await {
            if resp.status().is_success() {
                let ctype = resp.headers().get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("image/jpeg")
                    .to_string();
                let too_large = resp.content_length().is_some_and(|n| n > MAX_COVER_BYTES as u64);
                if !too_large {
                    if let Ok(bytes) = resp.bytes().await {
                        let declared = ctype.to_ascii_lowercase().starts_with("image/").then_some(ctype.as_str());
                        if let Some(mime) = declared.or_else(|| sniff_image_mime(&bytes)) {
                            return dlna_image_response(StatusCode::OK, mime, bytes.to_vec());
                        }
                    }
                }
            }
        }
    }

    // 2. Resolve local file path
    let mut resolved_image_path = None;

    if let Some(raw_path) = q.path.as_deref().filter(|_| !use_app_icon_fallback) {
        let clean = raw_path
            .trim_start_matches("media://")
            .trim_start_matches("file:///")
            .trim_start_matches("file://");
        let candidate = clean.to_string();
        resolved_image_path = tokio::task::spawn_blocking(move || {
            let p = std::path::PathBuf::from(&candidate);
            (is_allowed_cover_path(&candidate) && p.is_file()).then_some(p)
        })
        .await
        .ok()
        .flatten();
    }

    // 3. Fallback: check track folder or embedded picture in audio file (with in-memory cache)
    if resolved_image_path.is_none() {
        if let Some(track_path_str) = q.file_path.as_deref() {
            if let Ok(cache_read) = EMBEDDED_COVER_CACHE.read() {
                if let Some(cached_bytes) = cache_read.get(track_path_str) {
                    return dlna_image_response(StatusCode::OK, "image/jpeg", cached_bytes.clone());
                }
            }

            // Offload folder cover stat + lofty embedded cover extraction to blocking pool
            // so Tokio async HTTP threads never stall on local or NAS/SMB disk I/O.
            let tp_owned = track_path_str.to_string();
            let probed = tokio::task::spawn_blocking(move || -> (Option<std::path::PathBuf>, Option<Vec<u8>>) {
                let tp = std::path::Path::new(&tp_owned);
                if let Some(parent) = tp.parent() {
                    let candidates = ["cover.jpg", "folder.jpg", "front.jpg", "Cover.jpg", "Folder.jpg", "cover.png", "folder.png"];
                    for c in candidates {
                        let cand_path = parent.join(c);
                        if cand_path.exists() && cand_path.is_file() {
                            return (Some(cand_path), None);
                        }
                    }
                }
                if tp.exists() && tp.is_file() {
                    use lofty::file::TaggedFileExt;
                    if let Ok(tagged_file) = roo_library::read_tagged_file(tp) {
                        let tag = tagged_file.primary_tag().or_else(|| tagged_file.first_tag());
                        if let Some(t) = tag {
                            if let Some(pic) = t.pictures().first() {
                                return (None, Some(pic.data().to_vec()));
                            }
                        }
                    }
                }
                (None, None)
            }).await.ok();

            if let Some((cand_opt, embedded_opt)) = probed {
                if let Some(cand_path) = cand_opt {
                    resolved_image_path = Some(cand_path);
                } else if let Some(data) = embedded_opt.filter(|d| sniff_image_mime(d).is_some()) {
                    if let Ok(mut cache_write) = EMBEDDED_COVER_CACHE.write() {
                        if cache_write.len() >= 32 {
                            cache_write.clear();
                        }
                        cache_write.insert(track_path_str.to_string(), data.clone());
                    }
                    return dlna_image_response(StatusCode::OK, "image/jpeg", data);
                }
            }
        }
    }

    let Some(p) = resolved_image_path else {
        if use_app_icon_fallback {
            return dlna_image_response(StatusCode::OK, "image/jpeg", APP_ICON_JPEG.clone());
        }
        return dlna_image_response(StatusCode::OK, "image/jpeg", FALLBACK_JPEG.to_vec());
    };

    // Offload blocking disk I/O and thumbnail downscaling off Tokio async worker threads
    let thumb_res = tokio::task::spawn_blocking(move || {
        let app_dirs = COVER_DIRS.read().map(|d| d.clone()).unwrap_or_default();
        crate::thumbs::cover_image(&p, target_size, &app_dirs, crate::thumbs::thumbs_dir().as_deref())
    })
    .await
    .ok()
    .flatten();

    // Never hand out a file that is not an image, whatever its name says
    if let Some((mime, data)) = thumb_res.and_then(|data| Some((sniff_image_mime(&data)?, data))) {
        return dlna_image_response(StatusCode::OK, mime, data);
    }
    dlna_image_response(StatusCode::OK, "image/jpeg", FALLBACK_JPEG.to_vec())
}

async fn handle_stream_token(
    axum::extract::Path((token, _filename)): axum::extract::Path<(String, String)>,
    method: axum::http::Method,
    headers: HeaderMap,
    State(_state): State<Arc<StreamServerState>>,
) -> Response {
    handle_stream_for_token(&token, method, headers).await
}

async fn handle_stream_token_simple(
    axum::extract::Path(token): axum::extract::Path<String>,
    method: axum::http::Method,
    headers: HeaderMap,
    State(_state): State<Arc<StreamServerState>>,
) -> Response {
    handle_stream_for_token(&token, method, headers).await
}

async fn handle_stream_for_token(token: &str, method: axum::http::Method, headers: HeaderMap) -> Response {
    if let Some(session) = get_progressive_session(token) {
        return serve_progressive_stream(&session, method, &headers).await;
    }
    if let Some(file) = crate::dsd_file_stream::get(token) {
        return crate::dsd_file_stream::serve(token, file);
    }
    if crate::online_stream::exists(token) {
        return crate::online_stream::serve(token, method);
    }

    let stream = {
        let read = STREAM_CACHE.read().unwrap();
        read.get(token).cloned()
    };
    match stream {
        Some(s) => serve_stream_data(&s, &headers),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(crate) async fn serve_progressive_stream(
    session: &Arc<ProgressiveSession>,
    method: axum::http::Method,
    headers: &HeaderMap,
) -> Response {
    let total_len = session.total_bytes;
    let range_header = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let is_dsd = session.mime_type.contains("dsf") || session.mime_type.contains("dsd");
    let mime_type = if is_dsd {
        let accept = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()).unwrap_or("");
        if accept.contains("audio/dsf") && !accept.contains("audio/x-dsf") {
            "audio/dsf"
        } else {
            "audio/x-dsf"
        }
    } else {
        session.mime_type
    };
    let dlna_features = "DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000";

    if method == axum::http::Method::HEAD {
        let mut resp = StatusCode::OK.into_response();
        let headers_mut = resp.headers_mut();
        headers_mut.insert(header::CONTENT_TYPE, mime_type.parse().unwrap());
        headers_mut.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
        headers_mut.insert(header::CONTENT_LENGTH, total_len.to_string().parse().unwrap());
        headers_mut.insert("transferMode.dlna.org", "Streaming".parse().unwrap());
        headers_mut.insert("contentFeatures.dlna.org", dlna_features.parse().unwrap());
        headers_mut.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
        return resp;
    }

    let (status, start, end) = if let Some(range_str) = range_header {
        if let Some((s, e)) = parse_range_header(range_str, total_len) {
            (StatusCode::PARTIAL_CONTENT, s, e)
        } else {
            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        }
    } else {
        (StatusCode::OK, 0, total_len.saturating_sub(1))
    };

    let content_len = if end >= start { end - start + 1 } else { 0 };

    struct ReaderState {
        session: Arc<ProgressiveSession>,
        file_path: std::path::PathBuf,
        file: Option<tokio::fs::File>,
        file_pos: u64,
        current_pos: u64,
        end_pos: u64,
        bytes_sent: u64,
        stream_start: std::time::Instant,
        bytes_written: Arc<std::sync::atomic::AtomicU64>,
        is_completed: Arc<std::sync::atomic::AtomicBool>,
        is_cancelled: Arc<std::sync::atomic::AtomicBool>,
        notify: Arc<tokio::sync::Notify>,
        is_tail_probe: bool,
    }

    let initial_state = ReaderState {
        session: Arc::clone(session),
        file_path: session.temp_file_path.clone(),
        file: None,
        file_pos: u64::MAX,
        current_pos: start,
        end_pos: end,
        bytes_sent: 0,
        stream_start: std::time::Instant::now(),
        bytes_written: session.bytes_written.clone(),
        is_completed: session.is_completed.clone(),
        is_cancelled: session.is_cancelled.clone(),
        notify: session.notify.clone(),
        // Renderers that look at the end of the file before they play must not wait for it. A player
        // that arrives there while playing must, or it misses the end when the DSP is slower.
        is_tail_probe: start > 44 && start >= total_len.saturating_sub(256 * 1024),
    };

    let stream = futures_util::stream::unfold(initial_state, |mut state| async move {
        if state.current_pos > state.end_pos || state.is_cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }

        let is_tail_probe = state.is_tail_probe;

        // After initial renderer pre-fill burst (16 MiB for Native DSD / 4 MiB for PCM/DoP),
        // smooth traffic to 64 KiB paced chunks so DLNA FIFOs fill immediately without LAN spikes.
        let prefill_burst_bytes: u64 =
            if state.session.mime_type == "audio/x-dsf" || state.session.mime_type == "audio/x-dff" {
                16 * 1024 * 1024
            } else {
                4 * 1024 * 1024
            };
        const PACED_MAX_BPS: u64 = 20 * 1024 * 1024;
        if !is_tail_probe && state.bytes_sent > prefill_burst_bytes {
            let sent_after_prefill = state.bytes_sent - prefill_burst_bytes;
            let expected_elapsed_ms = (sent_after_prefill * 1000) / PACED_MAX_BPS;
            let actual_elapsed_ms = state.stream_start.elapsed().as_millis() as u64;
            if expected_elapsed_ms > actual_elapsed_ms {
                let lag_ms = (expected_elapsed_ms - actual_elapsed_ms).min(15);
                if lag_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(lag_ms)).await;
                }
            }
        }

        if !is_tail_probe {
            loop {
                if state.is_cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                    return None;
                }
                let written = state.bytes_written.load(std::sync::atomic::Ordering::Acquire);
                if state.current_pos < written {
                    break;
                }
                if state.is_completed.load(std::sync::atomic::Ordering::Acquire) {
                    // The last part may have been written since `written` was read
                    if state.current_pos >= state.bytes_written.load(std::sync::atomic::Ordering::Acquire) {
                        return None;
                    }
                    break;
                }
                let _ = tokio::time::timeout(
                    std::time::Duration::from_millis(500),
                    state.notify.notified(),
                ).await;
            }
        }

        let written = state.bytes_written.load(std::sync::atomic::Ordering::Acquire);
        let available = if is_tail_probe {
            state.end_pos + 1 - state.current_pos
        } else {
            written.saturating_sub(state.current_pos)
        };
        let chunk_cap = if !is_tail_probe && state.bytes_sent >= prefill_burst_bytes {
            64 * 1024
        } else {
            256 * 1024
        };
        let to_read = (state.end_pos + 1 - state.current_pos).min(available).min(chunk_cap) as usize;

        if to_read == 0 {
            return None;
        }

        let curr_pos = state.current_pos;
        if !is_tail_probe {
            if let Some(bytes) = state.session.try_read_ram_vec(curr_pos, to_read) {
                let bytes_len = bytes.len() as u64;
                state.current_pos += bytes_len;
                state.bytes_sent += bytes_len;
                return Some((Ok::<bytes::Bytes, std::io::Error>(bytes::Bytes::from(bytes)), state));
            }
        }

        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        if state.file.is_none() {
            match tokio::fs::File::open(&state.file_path).await {
                Ok(f) => {
                    state.file = Some(f);
                    state.file_pos = 0;
                }
                Err(e) => {
                    tracing::warn!("Progressive stream open error at pos {}: {}", curr_pos, e);
                    return None;
                }
            }
        }
        let f = state.file.as_mut().unwrap();
        if state.file_pos != curr_pos {
            if let Err(e) = f.seek(std::io::SeekFrom::Start(curr_pos)).await {
                tracing::warn!("Progressive stream seek error at pos {}: {}", curr_pos, e);
                return None;
            }
            state.file_pos = curr_pos;
        }
        let mut buf = vec![0u8; to_read];
        match f.read_exact(&mut buf).await {
            Ok(_) => {
                let bytes_len = buf.len() as u64;
                state.file_pos += bytes_len;
                state.current_pos += bytes_len;
                state.bytes_sent += bytes_len;
                if !is_tail_probe {
                    state.session.record_external_read(state.current_pos);
                }
                Some((Ok::<bytes::Bytes, std::io::Error>(bytes::Bytes::from(buf)), state))
            }
            Err(e) => {
                tracing::warn!("Progressive stream read error at pos {}: {}", curr_pos, e);
                None
            }
        }
    });

    let body = axum::body::Body::from_stream(stream);
    let mut resp = (status, body).into_response();
    let headers_mut = resp.headers_mut();
    headers_mut.insert(header::CONTENT_TYPE, mime_type.parse().unwrap());
    headers_mut.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
    headers_mut.insert(header::CONTENT_LENGTH, content_len.to_string().parse().unwrap());
    if status == StatusCode::PARTIAL_CONTENT {
        headers_mut.insert(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{}", start, end, total_len).parse().unwrap(),
        );
    }
    headers_mut.insert("transferMode.dlna.org", "Streaming".parse().unwrap());
    headers_mut.insert("contentFeatures.dlna.org", dlna_features.parse().unwrap());
    headers_mut.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    resp
}

async fn handle_dsd_stream(
    Query(mut opts): Query<DspStreamOptions>,
    headers: HeaderMap,
    State(state): State<Arc<StreamServerState>>,
) -> Response {
    if opts.dop == Some(true) {
        if opts.dsd_mode.is_none() {
            opts.dsd_mode = Some("dsd64".to_string());
        }
    } else {
        opts.dop = Some(false);
        opts.dsd_mode = None;
        if opts.target_rate == 0 {
            opts.target_rate = 88200;
        }
    }
    handle_stream(Query(opts), headers, State(state)).await
}

/// `(sample_rate, frames)` of a track that is too long to be rendered into RAM, for unprocessed playback.
fn long_passthrough_source(opts: &DspStreamOptions) -> Option<(u32, u64)> {
    type Probed = HashMap<(String, u64, Option<std::time::SystemTime>), (u32, u64)>;
    static PROBED: std::sync::LazyLock<std::sync::Mutex<Probed>> = std::sync::LazyLock::new(Default::default);

    let opts = &*crate::session::without_idle_dac_bits(opts);
    let is_dsd_out = opts.dsd_mode.as_deref().is_some_and(|m| !m.trim().is_empty());
    if opts.start_sec > 0.0
        || opts.target_rate != 0
        || is_dsd_out
        || opts.dop == Some(true)
        || opts.pcm_bits.unwrap_or(24) != 24
        || crate::session::has_active_dsp_or_gain(opts)
    {
        return None;
    }
    let meta = std::fs::metadata(&opts.file_path).ok()?;
    let key = (opts.file_path.clone(), meta.len(), meta.modified().ok());
    let cached = PROBED.lock().ok()?.get(&key).copied();
    let (rate, frames) = match cached {
        Some(v) => v,
        None => {
            let v = roo_decoder::probe_pcm_frames(&opts.file_path).ok()?;
            let mut map = PROBED.lock().ok()?;
            if map.len() >= 64 {
                map.clear();
            }
            map.insert(key, v);
            v
        }
    };
    (frames as f64 > roo_decoder::MAX_IN_RAM_SECS * rate as f64).then_some((rate, frames))
}

/// Serve an unprocessed 24-bit WAV of any length by decoding only the requested byte range.
fn serve_long_passthrough(file_path: String, rate: u32, frames: u64, headers: &HeaderMap) -> Response {
    const FRAME_BYTES: u64 = 6;
    let data_size = frames * FRAME_BYTES;
    let total_len = 44 + data_size;

    let mut wav_header = Vec::with_capacity(44);
    wav_header.extend_from_slice(b"RIFF");
    wav_header.extend_from_slice(&crate::session::wav_size_field(36 + data_size).to_le_bytes());
    wav_header.extend_from_slice(b"WAVEfmt ");
    wav_header.extend_from_slice(&16u32.to_le_bytes());
    wav_header.extend_from_slice(&1u16.to_le_bytes());
    wav_header.extend_from_slice(&2u16.to_le_bytes());
    wav_header.extend_from_slice(&rate.to_le_bytes());
    wav_header.extend_from_slice(&(rate * FRAME_BYTES as u32).to_le_bytes());
    wav_header.extend_from_slice(&(FRAME_BYTES as u16).to_le_bytes());
    wav_header.extend_from_slice(&24u16.to_le_bytes());
    wav_header.extend_from_slice(b"data");
    wav_header.extend_from_slice(&crate::session::wav_size_field(data_size).to_le_bytes());

    let (status, start, end) = match headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        Some(range) => match parse_range_header(range, total_len) {
            Some((s, e)) => (StatusCode::PARTIAL_CONTENT, s, e),
            None => return StatusCode::RANGE_NOT_SATISFIABLE.into_response(),
        },
        None => (StatusCode::OK, 0, total_len - 1),
    };

    let (tx, rx) = tokio::sync::mpsc::channel::<bytes::Bytes>(8);
    tokio::task::spawn_blocking(move || {
        let mut remaining = end + 1 - start;
        // Returns false once the range is complete or the client has gone away.
        let mut send = |bytes: &[u8]| {
            let n = remaining.min(bytes.len() as u64) as usize;
            remaining -= n as u64;
            (n == 0 || tx.blocking_send(bytes::Bytes::copy_from_slice(&bytes[..n])).is_ok()) && remaining > 0
        };
        if start < 44 && !send(&wav_header[start as usize..]) {
            return;
        }
        let data_start = start.saturating_sub(44);
        let first_frame = data_start / FRAME_BYTES;
        let mut skip = (data_start % FRAME_BYTES) as usize;
        let mut ditherer = roo_dsp::StereoPcmDitherer::with_sample_rate(rate as f64);
        let mut buf = Vec::new();
        let mut open = true;
        let res = roo_decoder::stream_pcm_chunks_from(&file_path, first_frame as f64 / rate as f64, |_, l, r| {
            buf.resize(l.len() * FRAME_BYTES as usize, 0);
            ditherer.quantize_pcm_into_le_slice(l, r, 24, 0, roo_dsp::DitherType::None, &mut buf);
            open = send(&buf[std::mem::take(&mut skip).min(buf.len())..]);
            open
        });
        if let Err(e) = res {
            tracing::warn!("Long track streaming failed for {}: {}", file_path, e);
        }
        // Keep the announced length if the file ends early.
        let silence = [0u8; 65_536];
        while open {
            open = send(&silence);
        }
    });

    let body = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|b| (Ok::<bytes::Bytes, std::io::Error>(b), rx))
    });
    let mut resp = (status, axum::body::Body::from_stream(body)).into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_TYPE, "audio/wav".parse().unwrap());
    h.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
    h.insert(header::CONTENT_LENGTH, (end + 1 - start).to_string().parse().unwrap());
    if status == StatusCode::PARTIAL_CONTENT {
        h.insert(header::CONTENT_RANGE, format!("bytes {}-{}/{}", start, end, total_len).parse().unwrap());
    }
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    resp
}

async fn handle_stream(
    Query(opts): Query<DspStreamOptions>,
    headers: HeaderMap,
    State(_state): State<Arc<StreamServerState>>,
) -> Response {
    let probe_opts = opts.clone();
    if let Ok(Some((rate, frames))) =
        tokio::task::spawn_blocking(move || long_passthrough_source(&probe_opts)).await
    {
        return serve_long_passthrough(opts.file_path, rate, frames, &headers);
    }

    let cache_key = opts.cache_key();

    let stream = {
        let read_cache = STREAM_CACHE.read().unwrap();
        read_cache.get(&cache_key).cloned()
    };

    let stream = match stream {
        Some(s) => s,
        None => {
            let opts_clone = opts.clone();
            let gen_res = tokio::task::spawn_blocking(move || generate_audio_stream(&opts_clone))
                .await
                .map_err(|e| anyhow::anyhow!("DSP worker join error: {}", e))
                .and_then(|r| r);
            match gen_res {
                Ok(gen) => {
                    let arc_s = Arc::new(gen);
                    let mut write_cache = STREAM_CACHE.write().unwrap();
                    if write_cache.len() > 6 {
                        write_cache.clear();
                    }
                    write_cache.insert(cache_key, arc_s.clone());
                    arc_s
                }
                Err(e) => {
                    tracing::error!("DSP streaming generation failed for {}: {}", opts.file_path, e);
                    return (StatusCode::INTERNAL_SERVER_ERROR, format!("DSP processing error: {}", e)).into_response();
                }
            }
        }
    };

    serve_stream_data(&stream, &headers)
}

fn serve_stream_data(stream: &GeneratedStream, headers: &HeaderMap) -> Response {
    let total_len = stream.total_bytes;
    let range_header = headers.get(header::RANGE).and_then(|v| v.to_str().ok());

    let is_dsd = stream.mime_type.contains("dsf") || stream.mime_type.contains("dsd");
    let mime_type = if is_dsd {
        let accept = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()).unwrap_or("");
        if accept.contains("audio/dsf") && !accept.contains("audio/x-dsf") {
            "audio/dsf"
        } else {
            "audio/x-dsf"
        }
    } else {
        stream.mime_type
    };

    let dlna_features = "DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000";

    let (status, start, end) = if let Some(range_str) = range_header {
        if let Some((start_u64, end_u64)) = parse_range_header(range_str, total_len) {
            let start = start_u64 as usize;
            let end = end_u64 as usize;
            if start >= stream.data.len() || end >= stream.data.len() || start > end {
                return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            }
            (StatusCode::PARTIAL_CONTENT, start, end)
        } else {
            return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        }
    } else {
        (StatusCode::OK, 0, stream.data.len().saturating_sub(1))
    };

    let slice_len = if end >= start && !stream.data.is_empty() {
        end - start + 1
    } else {
        0
    };
    let data_arc = Arc::clone(&stream.data);
    let body_stream = futures_util::stream::unfold((data_arc, start, end, false), |(data, pos, end_idx, done)| async move {
        if done || pos > end_idx || pos >= data.len() {
            return None;
        }
        let chunk_end = (pos + 65_536 - 1).min(end_idx).min(data.len().saturating_sub(1));
        let bytes = bytes::Bytes::copy_from_slice(&data[pos..=chunk_end]);
        let next_pos = chunk_end + 1;
        let next_done = next_pos > end_idx;
        Some((Ok::<bytes::Bytes, std::io::Error>(bytes), (data, next_pos, end_idx, next_done)))
    });

    let mut resp = (status, axum::body::Body::from_stream(body_stream)).into_response();
    let headers_mut = resp.headers_mut();
    headers_mut.insert(header::CONTENT_TYPE, mime_type.parse().unwrap());
    headers_mut.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
    headers_mut.insert(header::CONTENT_LENGTH, slice_len.to_string().parse().unwrap());
    if status == StatusCode::PARTIAL_CONTENT {
        headers_mut.insert(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{}", start, end, total_len).parse().unwrap(),
        );
    }
    headers_mut.insert("transferMode.dlna.org", "Streaming".parse().unwrap());
    headers_mut.insert(
        "contentFeatures.dlna.org",
        dlna_features.parse().unwrap(),
    );
    headers_mut.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    resp
}

pub(crate) fn parse_range_header(s: &str, total: u64) -> Option<(u64, u64)> {
    if !s.starts_with("bytes=") {
        return None;
    }
    let s = s[6..].trim();
    if let Some(suffix) = s.strip_prefix('-') {
        let n: u64 = suffix.trim().parse().ok()?;
        let start = total.saturating_sub(n);
        let end = total.saturating_sub(1);
        return Some((start, end));
    }
    let parts: Vec<&str> = s.split('-').collect();
    if parts.is_empty() {
        return None;
    }

    let start = parts[0].trim().parse::<u64>().ok()?;
    let end = if parts.len() > 1 && !parts[1].trim().is_empty() {
        parts[1].trim().parse::<u64>().ok()?.min(total.saturating_sub(1))
    } else {
        total.saturating_sub(1)
    };

    if start > end || start >= total {
        return None;
    }

    Some((start, end))
}

#[derive(serde::Deserialize)]
struct AirPlayLiveQuery {
    #[serde(default)]
    rate: Option<u32>,
    #[serde(default)]
    bits: Option<u16>,
    #[serde(default)]
    preroll_ms: Option<u64>,
    /// 1: begin with the current song's first moment when that is recent
    #[serde(default)]
    song: Option<u8>,
    /// Silence before a chosen song, for players that swallow the beginning of a stream
    #[serde(default)]
    lead_ms: Option<u64>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    artist: Option<String>,
    #[serde(default)]
    album: Option<String>,
    /// 1: only the samples, for players that would play the header
    #[serde(default)]
    raw: Option<u8>,
}

fn build_streaming_wav24_header(sample_rate: u32) -> Vec<u8> {
    roo_dsp::live_bridge::build_streaming_wav24_header(sample_rate).to_vec()
}

fn build_streaming_wav32_header(sample_rate: u32) -> Vec<u8> {
    roo_dsp::live_bridge::build_streaming_wav32_header(sample_rate).to_vec()
}

struct LiveClientGuard(Arc<std::sync::atomic::AtomicUsize>);
impl Drop for LiveClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// For a player that cannot keep up: one jump to the newest audio. Reading on from the oldest chunk
/// would lose a piece again and again, which sounds sped up and noisy.
fn skip_to_live(
    rx: tokio::sync::broadcast::Receiver<LiveChunk>,
    missed: u64,
) -> tokio::sync::broadcast::Receiver<LiveChunk> {
    tracing::warn!("Live stream client is too slow, {missed} chunks behind; skipping to live audio");
    rx.resubscribe()
}

/// What a player that opened a live stream can take. Everything else is noise to it.
#[derive(Clone, Copy)]
enum Accepts {
    Dsd,
    Pcm { bits: u16 },
}

impl Accepts {
    fn takes(self, format: &LiveFormat) -> bool {
        match self {
            Self::Dsd => format.dsd_rate > 0,
            Self::Pcm { bits } => format.dsd_rate == 0 && format.bits == bits,
        }
    }
}

fn build_airplay_live_stream_response(
    header: Option<bytes::Bytes>,
    preroll_bytes: Option<bytes::Bytes>,
    rx: tokio::sync::broadcast::Receiver<LiveChunk>,
    active_clients: Arc<std::sync::atomic::AtomicUsize>,
    accepts: Accepts,
    content_type: &'static str,
) -> Response {
    build_airplay_live_stream_response_ex(
        header,
        preroll_bytes,
        rx,
        active_clients,
        accepts,
        content_type,
        None,
        None,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_airplay_live_stream_response_ex(
    header: Option<bytes::Bytes>,
    preroll_bytes: Option<bytes::Bytes>,
    rx: tokio::sync::broadcast::Receiver<LiveChunk>,
    active_clients: Arc<std::sync::atomic::AtomicUsize>,
    accepts: Accepts,
    content_type: &'static str,
    virtual_total: Option<u64>,
    range_start: Option<u64>,
    convert_dsf_to_dff: bool,
) -> Response {
    let sliced_header = match (header, range_start) {
        (Some(h), Some(start)) if start > 0 => {
            if (start as usize) < h.len() {
                Some(h.slice(start as usize..))
            } else {
                None
            }
        }
        (h, _) => h,
    };
    active_clients.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let client_guard = LiveClientGuard(active_clients);
    let stream = futures_util::stream::unfold(
        (sliced_header, preroll_bytes, rx, false, client_guard),
        move |(mut pending_header, mut pending_preroll, mut rx, mut ended, guard)| async move {
            if let Some(h) = pending_header.take() {
                return Some((Ok::<bytes::Bytes, std::io::Error>(h), (None, pending_preroll, rx, false, guard)));
            }
            if let Some(pre) = pending_preroll.take() {
                if !pre.is_empty() {
                    let pre_out = if convert_dsf_to_dff {
                        bytes::Bytes::from(roo_dsp::dsf_blocks_to_dff(&pre))
                    } else {
                        pre
                    };
                    return Some((Ok::<bytes::Bytes, std::io::Error>(pre_out), (None, None, rx, false, guard)));
                }
            }
            // An empty chunk marks the end of the source's stream. After a change of the format the
            // player gets nothing until it opens the stream for the new one.
            while !ended {
                match rx.recv().await {
                    Ok(chunk) => {
                        if chunk.data.is_empty() {
                            return None;
                        }
                        if !accepts.takes(&chunk.format) {
                            continue;
                        }
                        let mut chunk = chunk.data;
                        while chunk.len() < 65_536 {
                            match rx.try_recv() {
                                Ok(next) if next.data.is_empty() => {
                                    ended = true;
                                    break;
                                }
                                Ok(next) if accepts.takes(&next.format) => chunk.extend_from_slice(&next.data),
                                Ok(_) => {}
                                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(n)) => {
                                    rx = skip_to_live(rx, n);
                                    break;
                                }
                                Err(_) => break,
                            }
                        }
                        let out = if convert_dsf_to_dff {
                            roo_dsp::dsf_blocks_to_dff(&chunk)
                        } else {
                            chunk
                        };
                        return Some((Ok(bytes::Bytes::from(out)), (None, None, rx, ended, guard)));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => rx = skip_to_live(rx, n),
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
            None
        },
    );

    let mut resp = Response::new(axum::body::Body::from_stream(stream));
    *resp.status_mut() = if virtual_total.is_some() && range_start.is_some() {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let headers = resp.headers_mut();
    if let Some(total) = virtual_total {
        if let Some(start) = range_start {
            let content_len = total.saturating_sub(start);
            headers.insert(
                header::CONTENT_RANGE,
                format!("bytes {start}-{}/{total}", total.saturating_sub(1)).parse().unwrap(),
            );
            headers.insert(header::CONTENT_LENGTH, content_len.to_string().parse().unwrap());
        } else {
            headers.insert(header::CONTENT_LENGTH, total.to_string().parse().unwrap());
        }
        headers.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
    } else {
        headers.insert(header::ACCEPT_RANGES, "none".parse().unwrap());
    }
    headers.insert(header::CONTENT_TYPE, content_type.parse().unwrap());
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    headers.insert("transferMode.dlna.org", "Streaming".parse().unwrap());
    headers.insert(
        "contentFeatures.dlna.org",
        "DLNA.ORG_OP=00;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000"
            .parse()
            .unwrap(),
    );
    resp
}

/// Joins the live audio, preceded by what the request asks for from the past.
fn subscribe_with_preroll(
    src: &AirPlayRxLiveSource,
    q: &AirPlayLiveQuery,
    accepts: Accepts,
    align: usize,
    bytes_per_ms: usize,
    silence: u8,
) -> (Option<bytes::Bytes>, tokio::sync::broadcast::Receiver<LiveChunk>) {
    let format = LiveFormat {
        rate: src.output_rate.load(std::sync::atomic::Ordering::Relaxed),
        dsd_rate: src.dsd_rate.load(std::sync::atomic::Ordering::Relaxed),
        bits: src.pcm_bits.load(std::sync::atomic::Ordering::Relaxed),
    };
    let mut rx = src.pcm_tx.subscribe();
    let Ok(mut ring) = src.preroll.lock() else {
        return (None, rx);
    };
    let now = std::time::Instant::now();
    ring.last_open = Some(now);
    let song_age = if q.song == Some(1) { ring.song_age_ms(now) } else { None };
    let age = song_age.unwrap_or_else(|| q.preroll_ms.unwrap_or(0).min(PREROLL_MAX_AGE_MS));
    let lead_ms = match (song_age, q.lead_ms) {
        (None, _) => 0,
        (Some(_), Some(ms)) if ring.song_chosen => ms.min(SONG_LEAD_IN_MAX_MS),
        _ => SONG_LEAD_IN_MS,
    };
    let past = if accepts.takes(&format) { ring.snapshot_aligned(format, age, align, now) } else { Vec::new() };
    tracing::info!(target: "live_audio", "Player opened a live stream; song age {song_age:?} ms, {lead_ms} ms of silence, {} ms from the past", past.len() / bytes_per_ms.max(1));
    if past.is_empty() {
        return (None, rx);
    }
    let newest = ring.chunks.back().map(|(_, c)| c.clone()).unwrap_or_default();
    drop(ring);

    let mut out = Vec::new();
    let lead_in = lead_ms as usize * bytes_per_ms;
    out.resize(lead_in - lead_in % align, silence);
    out.extend_from_slice(&past);
    // Chunks sent since subscribing may be in the ring already
    let mut waiting = Vec::new();
    while let Ok(chunk) = rx.try_recv() {
        if accepts.takes(&chunk.format) {
            waiting.push(chunk.data);
        }
    }
    let known = waiting.iter().rposition(|c| *c == newest).map_or(0, |i| i + 1);
    for chunk in &waiting[known..] {
        out.extend_from_slice(chunk);
    }
    (Some(bytes::Bytes::from(out)), rx)
}

/// Players that are reading the captured audio now.
pub fn capture_client_count() -> usize {
    CAPTURE_RX_SOURCE
        .read()
        .ok()
        .and_then(|s| s.as_ref().map(|s| s.active_clients.load(std::sync::atomic::Ordering::Relaxed)))
        .unwrap_or(0)
}

/// Whether a player has been reading the captured audio for `run_in` and gets it without a hold-up.
/// Players open a stream several times before they play it, so the latest opening counts.
pub fn capture_player_settled(run_in: std::time::Duration) -> bool {
    CAPTURE_RX_SOURCE.read().ok().and_then(|s| s.clone()).is_some_and(|s| is_player_settled(&s, run_in))
}

fn is_player_settled(src: &AirPlayRxLiveSource, run_in: std::time::Duration) -> bool {
    src.active_clients.load(std::sync::atomic::Ordering::Relaxed) > 0
        && src.preroll.lock().is_ok_and(|ring| {
            ring.last_open.is_some_and(|t| t.elapsed() >= run_in)
                && ring.chunks.back().is_some_and(|(t, _)| t.elapsed().as_millis() < FLOWING_MS)
        })
}

/// The captured audio reached the beginning of a song `ago` before now. `chosen` is false for a
/// song that followed the one before by itself.
pub fn mark_capture_song_start(ago: std::time::Duration, chosen: bool) {
    if let Ok(guard) = CAPTURE_RX_SOURCE.read() {
        if let Some(mut ring) = guard.as_ref().and_then(|s| s.preroll.lock().ok()) {
            ring.song_start = std::time::Instant::now().checked_sub(ago);
            ring.song_chosen = chosen;
        }
    }
}

/// Live streams cannot seek to an arbitrary mid-stream offset, but DLNA renderers routinely
/// probe headers (`Range: bytes=0-0` on Eversolo T8 okhttp) or near-EOF ID3 regions (`>= 64 MB`
/// on MPD / Aurender). Handle those probes cleanly without subscribing to `pcm_tx` or resetting
/// `ring.last_open`, while streaming full live audio on no-Range or `Range: bytes=0-`.
enum LiveRangeAction {
    /// Stream live audio; `range_start` is `None` for 200 OK or `Some(start)` (`0..=header.len()`) for 206 Partial Content.
    StreamFull { range_start: Option<u64> },
    Immediate(Response),
}

fn evaluate_live_range(
    req_headers: &HeaderMap,
    header_bytes: &[u8],
    virtual_total: u64,
    content_type: &'static str,
    silence_byte: u8,
) -> LiveRangeAction {
    let Some(raw) = req_headers.get(header::RANGE).and_then(|v| v.to_str().ok()) else {
        return LiveRangeAction::StreamFull { range_start: None };
    };
    let Some((start, end)) = parse_range_header(raw.trim(), virtual_total) else {
        let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
        resp.headers_mut()
            .insert(header::CONTENT_RANGE, format!("bytes */{virtual_total}").parse().unwrap());
        resp.headers_mut()
            .insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
        return LiveRangeAction::Immediate(resp);
    };

    let len = end.saturating_sub(start).saturating_add(1);
    // Tiny probe (e.g. T8 okhttp `bytes=0-0` or header read): answer immediately without opening live tap
    if start <= header_bytes.len() as u64 && len <= 65_536 {
        let mut body = Vec::with_capacity(len as usize);
        if (start as usize) < header_bytes.len() {
            let avail = &header_bytes[start as usize..];
            let hdr_take = avail.len().min(len as usize);
            body.extend_from_slice(&avail[..hdr_take]);
        }
        if body.len() < len as usize {
            body.resize(len as usize, silence_byte);
        }
        let mut resp = (StatusCode::PARTIAL_CONTENT, body).into_response();
        let h = resp.headers_mut();
        h.insert(header::CONTENT_TYPE, content_type.parse().unwrap());
        h.insert(header::CONTENT_LENGTH, len.to_string().parse().unwrap());
        h.insert(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{virtual_total}").parse().unwrap(),
        );
        h.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
        h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
        return LiveRangeAction::Immediate(resp);
    }

    // Near-EOF probe (e.g. MPD / Aurender checking for trailing ID3 tags): return zeros cleanly
    if start >= 64_000_000 {
        let cap_len = len.min(65_536);
        let cap_end = start + cap_len - 1;
        let body = vec![0u8; cap_len as usize];
        let mut resp = (StatusCode::PARTIAL_CONTENT, body).into_response();
        let h = resp.headers_mut();
        h.insert(header::CONTENT_TYPE, content_type.parse().unwrap());
        h.insert(header::CONTENT_LENGTH, cap_len.to_string().parse().unwrap());
        h.insert(
            header::CONTENT_RANGE,
            format!("bytes {start}-{cap_end}/{virtual_total}").parse().unwrap(),
        );
        h.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
        h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
        return LiveRangeAction::Immediate(resp);
    }

    // MPD (Aurender ACS10) opens connection #1 to parse the header, then opens playback
    // connection #2 with `Range: bytes=<header.len()>-` (44 for WAV, 92 for DSF, 130 for DFF)
    // to skip past the header straight into the audio payload.
    if start <= header_bytes.len() as u64 {
        return LiveRangeAction::StreamFull { range_start: Some(start) };
    }

    let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    resp.headers_mut()
        .insert(header::CONTENT_RANGE, format!("bytes */{virtual_total}").parse().unwrap());
    resp.headers_mut()
        .insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
    LiveRangeAction::Immediate(resp)
}

fn is_nonzero_range_request(headers: &HeaderMap) -> bool {
    let Some(raw) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let s = raw.trim();
    let Some(rest) = s.strip_prefix("bytes=").or_else(|| s.strip_prefix("BYTES=")) else {
        return false;
    };
    let first = rest.split(',').next().unwrap_or("").trim();
    if first.starts_with('-') {
        return true;
    }
    let start_str = first.split('-').next().unwrap_or("").trim();
    matches!(start_str.parse::<u64>(), Ok(start) if start > 0)
}

fn live_range_not_satisfiable() -> Response {
    let mut resp = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    resp.headers_mut()
        .insert(header::ACCEPT_RANGES, "none".parse().unwrap());
    resp
}

fn serve_live_wav(
    src_lock: &RwLock<Option<AirPlayRxLiveSource>>,
    q: AirPlayLiveQuery,
    req_headers: &HeaderMap,
    min_rate: u32,
    uninit_msg: &'static str,
) -> Response {
    let src = src_lock.read().unwrap().clone();
    let Some(src) = src else {
        return (StatusCode::SERVICE_UNAVAILABLE, uninit_msg).into_response();
    };
    let sample_rate = q
        .rate
        .filter(|&r| r >= min_rate && r <= 768_000)
        .unwrap_or_else(|| src.output_rate.load(std::sync::atomic::Ordering::Relaxed).max(44100));
    let bits = q
        .bits
        .filter(|&b| b == 32 || b == 24)
        .unwrap_or_else(|| src.pcm_bits.load(std::sync::atomic::Ordering::Relaxed));
    let has_meta = q.title.as_deref().is_some_and(|s| !s.trim().is_empty())
        || q.artist.as_deref().is_some_and(|s| !s.trim().is_empty())
        || q.album.as_deref().is_some_and(|s| !s.trim().is_empty());
    let header_vec = if has_meta {
        let meta = crate::wav_id3::WavMetadata {
            title: q.title.as_deref().unwrap_or(""),
            artist: q.artist.as_deref().unwrap_or(""),
            album: q.album.as_deref().unwrap_or(""),
            cover_bytes: None,
            cover_mime: "",
        };
        crate::wav_id3::build_wav_header_with_metadata(
            sample_rate,
            2,
            if bits == 32 { 32 } else { 24 },
            None,
            Some(&meta),
        )
    } else if bits == 32 {
        build_streaming_wav32_header(sample_rate)
    } else {
        build_streaming_wav24_header(sample_rate)
    };

    let (virtual_total, range_start) = if q.raw == Some(1) {
        if is_nonzero_range_request(req_headers) {
            return live_range_not_satisfiable();
        }
        (None, None)
    } else {
        // Exact match to WAV placeholder `data_sz = 0x7FFF_F000` so MPD / Aurender sees EOF right
        // after `data` and never loops trying to seek past the data chunk.
        let total = header_vec.len() as u64 + 0x7FFF_F000u64;
        match evaluate_live_range(req_headers, &header_vec, total, "audio/wav", 0x00) {
            LiveRangeAction::Immediate(resp) => return resp,
            LiveRangeAction::StreamFull { range_start } => (Some(total), range_start),
        }
    };

    let header = bytes::Bytes::from(header_vec);
    ensure_capture_preroll_tap(&src);
    let align = if bits == 32 { 8usize } else { 6usize };
    let accepts = Accepts::Pcm { bits: if bits == 32 { 32 } else { 24 } };
    let (preroll_bytes, rx) = subscribe_with_preroll(&src, &q, accepts, align, sample_rate as usize * align / 1000, 0);
    let header = (q.raw != Some(1)).then_some(header);
    build_airplay_live_stream_response_ex(
        header,
        preroll_bytes,
        rx,
        Arc::clone(&src.active_clients),
        accepts,
        "audio/wav",
        virtual_total,
        range_start,
        false,
    )
}

fn serve_live_dsf(
    src_lock: &RwLock<Option<AirPlayRxLiveSource>>,
    q: AirPlayLiveQuery,
    req_headers: &HeaderMap,
    uninit_msg: &'static str,
) -> Response {
    serve_live_dsd_inner(src_lock, q, req_headers, uninit_msg, false)
}

fn serve_live_dff(
    src_lock: &RwLock<Option<AirPlayRxLiveSource>>,
    q: AirPlayLiveQuery,
    req_headers: &HeaderMap,
    uninit_msg: &'static str,
) -> Response {
    serve_live_dsd_inner(src_lock, q, req_headers, uninit_msg, true)
}

fn serve_live_dsd_inner(
    src_lock: &RwLock<Option<AirPlayRxLiveSource>>,
    q: AirPlayLiveQuery,
    req_headers: &HeaderMap,
    uninit_msg: &'static str,
    as_dff: bool,
) -> Response {
    let src = src_lock.read().unwrap().clone();
    let Some(src) = src else {
        return (StatusCode::SERVICE_UNAVAILABLE, uninit_msg).into_response();
    };
    let dsd_rate = q
        .rate
        .filter(|&r| r >= 2_822_400)
        .unwrap_or_else(|| {
            let active = src.dsd_rate.load(std::sync::atomic::Ordering::Relaxed);
            if active >= 2_822_400 { active } else { 11_289_600 }
        });
    // 12-hour streaming placeholder aligned to 4096-byte/ch (32768-bit) blocks
    let num_blocks = ((dsd_rate as u64) * 3600 * 12) / 32_768;
    let data_bytes = num_blocks * 8192;
    let (header_vec, content_type) = if as_dff {
        (roo_dsp::build_dff_header(dsd_rate, data_bytes), "audio/x-dff")
    } else {
        let total_samples_per_ch = num_blocks * 32_768;
        let total_file_bytes = 92 + data_bytes;
        (
            roo_dsp::build_dsf_header(total_file_bytes, dsd_rate, total_samples_per_ch, 4096),
            "audio/x-dsf",
        )
    };
    let virtual_total = header_vec.len() as u64 + data_bytes;
    let range_start = match evaluate_live_range(req_headers, &header_vec, virtual_total, content_type, 0x69) {
        LiveRangeAction::Immediate(resp) => return resp,
        LiveRangeAction::StreamFull { range_start } => range_start,
    };

    let header = bytes::Bytes::from(header_vec);
    ensure_capture_preroll_tap(&src);
    let (preroll_bytes, rx) = subscribe_with_preroll(&src, &q, Accepts::Dsd, 8192, dsd_rate as usize / 4000, 0x69);
    build_airplay_live_stream_response_ex(
        Some(header),
        preroll_bytes,
        rx,
        Arc::clone(&src.active_clients),
        Accepts::Dsd,
        content_type,
        Some(virtual_total),
        range_start,
        as_dff,
    )
}

async fn handle_airplay_receiver_live_wav(
    Query(q): Query<AirPlayLiveQuery>,
    req_headers: HeaderMap,
) -> Response {
    serve_live_wav(&AIRPLAY_RX_SOURCE, q, &req_headers, 44100, "AirPlay receiver not initialized")
}

async fn handle_airplay_receiver_live_dsf(
    Query(q): Query<AirPlayLiveQuery>,
    req_headers: HeaderMap,
) -> Response {
    serve_live_dsf(&AIRPLAY_RX_SOURCE, q, &req_headers, "AirPlay receiver not initialized")
}

async fn handle_airplay_receiver_live_dff(
    Query(q): Query<AirPlayLiveQuery>,
    req_headers: HeaderMap,
) -> Response {
    serve_live_dff(&AIRPLAY_RX_SOURCE, q, &req_headers, "AirPlay receiver not initialized")
}

async fn handle_capture_live_wav(
    Query(q): Query<AirPlayLiveQuery>,
    req_headers: HeaderMap,
) -> Response {
    serve_live_wav(&CAPTURE_RX_SOURCE, q, &req_headers, 8000, "Audio capture not initialized")
}

async fn handle_capture_live_dsf(
    Query(q): Query<AirPlayLiveQuery>,
    req_headers: HeaderMap,
) -> Response {
    serve_live_dsf(&CAPTURE_RX_SOURCE, q, &req_headers, "Audio capture not initialized")
}

async fn handle_capture_live_dff(
    Query(q): Query<AirPlayLiveQuery>,
    req_headers: HeaderMap,
) -> Response {
    serve_live_dff(&CAPTURE_RX_SOURCE, q, &req_headers, "Audio capture not initialized")
}

async fn handle_radio_live_wav(
    Query(q): Query<AirPlayLiveQuery>,
    req_headers: HeaderMap,
) -> Response {
    serve_live_wav(&RADIO_RX_SOURCE, q, &req_headers, 8000, "Internet radio not initialized")
}

async fn handle_radio_live_dsf(
    Query(q): Query<AirPlayLiveQuery>,
    req_headers: HeaderMap,
) -> Response {
    serve_live_dsf(&RADIO_RX_SOURCE, q, &req_headers, "Internet radio not initialized")
}

fn parse_live_query_from_path(qs: &str) -> AirPlayLiveQuery {
    let mut q = AirPlayLiveQuery {
        rate: None,
        bits: None,
        preroll_ms: None,
        song: None,
        lead_ms: None,
        title: None,
        artist: None,
        album: None,
        raw: None,
    };
    for pair in qs.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k {
                "rate" => q.rate = v.parse().ok(),
                "bits" => q.bits = v.parse().ok(),
                "preroll_ms" => q.preroll_ms = v.parse().ok(),
                "song" => q.song = v.parse().ok(),
                "lead_ms" => q.lead_ms = v.parse().ok(),
                "raw" => q.raw = v.parse().ok(),
                _ => {}
            }
        }
    }
    q
}

async fn handle_airplay_receiver_live_dff_path(
    Path(qs): Path<String>,
    req_headers: HeaderMap,
) -> Response {
    serve_live_dff(&AIRPLAY_RX_SOURCE, parse_live_query_from_path(&qs), &req_headers, "AirPlay receiver not initialized")
}

async fn handle_capture_live_dff_path(
    Path(qs): Path<String>,
    req_headers: HeaderMap,
) -> Response {
    serve_live_dff(&CAPTURE_RX_SOURCE, parse_live_query_from_path(&qs), &req_headers, "Audio capture not initialized")
}

async fn handle_radio_live_dff_path(
    Path(qs): Path<String>,
    req_headers: HeaderMap,
) -> Response {
    serve_live_dff(&RADIO_RX_SOURCE, parse_live_query_from_path(&qs), &req_headers, "Internet radio not initialized")
}

async fn handle_radio_live_dff(
    Query(q): Query<AirPlayLiveQuery>,
    req_headers: HeaderMap,
) -> Response {
    serve_live_dff(&RADIO_RX_SOURCE, q, &req_headers, "Internet radio not initialized")
}

fn dispatch_dlna_rx_http(path: &str, soap_action: Option<&str>, body: &str) -> Response {
    let handler = DLNA_RX_HANDLER.read().ok().and_then(|g| g.clone());
    let Some(h) = handler else {
        return (StatusCode::SERVICE_UNAVAILABLE, "DLNA receiver not initialized").into_response();
    };
    let (code, ctype, resp_body) = h(path, soap_action, body);
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut resp = (status, resp_body).into_response();
    let headers = resp.headers_mut();
    if let Ok(hv) = ctype.parse() {
        headers.insert(header::CONTENT_TYPE, hv);
    }
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    resp
}

async fn handle_dlna_rx_device_xml() -> Response {
    dispatch_dlna_rx_http("/dlna-rx/device.xml", None, "")
}

async fn handle_dlna_rx_scpd(Path(name): Path<String>) -> Response {
    let path = format!("/dlna-rx/scpd/{}", name);
    dispatch_dlna_rx_http(&path, None, "")
}

async fn handle_dlna_rx_control(
    Path(svc): Path<String>,
    req_headers: HeaderMap,
    body: String,
) -> Response {
    let path = format!("/dlna-rx/control/{}", svc);
    let soap_action = req_headers
        .get("soapaction")
        .or_else(|| req_headers.get("SOAPACTION"))
        .and_then(|v| v.to_str().ok());
    dispatch_dlna_rx_http(&path, soap_action, &body)
}

static GENA_SUB_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn extract_gena_callback_url(hdr: &str) -> Option<String> {
    let start = hdr.find('<')? + 1;
    let end = hdr[start..].find('>')?;
    let url = hdr[start..start + end].trim();
    if url.starts_with("http://") || url.starts_with("https://") {
        Some(url.to_string())
    } else {
        None
    }
}

async fn handle_dlna_rx_event(
    Path(svc): Path<String>,
    method: Method,
    req_headers: HeaderMap,
) -> Response {
    let handler = DLNA_RX_HANDLER.read().ok().and_then(|g| g.clone());
    let Some(h) = handler else {
        return (StatusCode::SERVICE_UNAVAILABLE, "DLNA receiver not initialized").into_response();
    };
    let path = format!("/dlna-rx/event/{}", svc);
    let method_str = method.as_str();
    let (code, _, notify_xml) = h(&path, Some(method_str), "");
    if code != 200 {
        let status = StatusCode::from_u16(code).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
        return (status, notify_xml).into_response();
    }

    if method_str.eq_ignore_ascii_case("UNSUBSCRIBE") {
        return (StatusCode::OK, "").into_response();
    }

    let sid = req_headers
        .get("sid")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let n = GENA_SUB_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            format!("uuid:rooplayer-sub-{:08x}", n)
        });

    if let Some(cb_url) = req_headers
        .get("callback")
        .and_then(|v| v.to_str().ok())
        .and_then(extract_gena_callback_url)
    {
        if !notify_xml.is_empty() {
            let sid_for_notify = sid.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(30)).await;
                if let Ok(m) = reqwest::Method::from_bytes(b"NOTIFY") {
                    let _ = COVER_HTTP_CLIENT
                        .request(m, &cb_url)
                        .header("NT", "upnp:event")
                        .header("NTS", "upnp:propchange")
                        .header("SID", &sid_for_notify)
                        .header("SEQ", "0")
                        .header(header::CONTENT_TYPE, "text/xml; charset=\"utf-8\"")
                        .body(notify_xml)
                        .send()
                        .await;
                }
            });
        }
    }

    let mut resp = (StatusCode::OK, "").into_response();
    let headers = resp.headers_mut();
    headers.insert(header::SERVER, "rooPlayer/1.0 UPnP/1.0 DLNA/1.5".parse().unwrap());
    if let Ok(hv) = sid.parse() {
        headers.insert("SID", hv);
    }
    headers.insert("TIMEOUT", "Second-1800".parse().unwrap());
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dlna_image_response() {
        let resp = dlna_image_response(StatusCode::OK, "image/jpeg", vec![1, 2, 3]);
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_live_stream_skips_once_when_slow_and_ends_with_its_source() {
        use futures_util::StreamExt;
        let (tx, rx) = tokio::sync::broadcast::channel::<LiveChunk>(4);
        const DSD: LiveFormat = LiveFormat { rate: 352_800, dsd_rate: 2_822_400, bits: 24 };
        const PCM: LiveFormat = LiveFormat { rate: 176_400, dsd_rate: 0, bits: 24 };
        let part = |format, v| LiveChunk { format, data: vec![v; 8] };
        let resp = build_airplay_live_stream_response(
            Some(bytes::Bytes::from_static(b"H")),
            None,
            rx,
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            Accepts::Dsd,
            "audio/x-dsf",
        );
        let mut body = resp.into_body().into_data_stream();
        assert_eq!(&body.next().await.unwrap().unwrap()[..], b"H");
        for k in 0..20u8 {
            tx.send(part(DSD, k)).unwrap();
        }
        // Too far behind: everything buffered is skipped, then the stream goes on without gaps
        let sender = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            tx.send(part(DSD, 100)).unwrap();
            tx.send(part(PCM, 7)).unwrap();
            tx.send(part(DSD, 101)).unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            tx.send(part(PCM, 8)).unwrap();
            tx.send(part(DSD, 102)).unwrap();
            tx.send(LiveChunk::default()).unwrap();
            tx
        });
        let mut got = Vec::new();
        while let Some(chunk) = body.next().await {
            got.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(got, [[100u8; 8], [101; 8], [102; 8]].concat());
        drop(sender.await.unwrap());
    }

    #[test]
    fn test_app_icon_jpeg_encoded() {
        let bytes = &*APP_ICON_JPEG;
        assert!(bytes.len() > 1024, "expected encoded JPEG > 1KB, got {}", bytes.len());
        assert_eq!(&bytes[..2], &[0xff, 0xd8], "expected valid JPEG SOI header");
    }

    #[tokio::test]
    async fn test_dlna_rx_gena_subscribe_method() {
        register_dlna_receiver_handler(Arc::new(|path, action, _| {
            if path == "/dlna-rx/event/avtransport" && action == Some("SUBSCRIBE") {
                (
                    200,
                    "text/xml; charset=utf-8",
                    "<e:propertyset xmlns:e=\"urn:schemas-upnp-org:event-1-0\"></e:propertyset>"
                        .to_string(),
                )
            } else if path == "/dlna-rx/event/avtransport" && action == Some("UNSUBSCRIBE") {
                (200, "text/plain; charset=utf-8", String::new())
            } else {
                (404, "text/plain; charset=utf-8", "Not Found".to_string())
            }
        }));

        let app = Router::new()
            .route("/dlna-rx/event/:svc", any(handle_dlna_rx_event))
            .with_state(Arc::new(StreamServerState));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::new();
        let url = format!("http://{}/dlna-rx/event/avtransport", addr);
        let sub_method = reqwest::Method::from_bytes(b"SUBSCRIBE").unwrap();
        let resp = client
            .request(sub_method, &url)
            .header("NT", "upnp:event")
            .header("TIMEOUT", "Second-1800")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let sid = resp
            .headers()
            .get("sid")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(sid.starts_with("uuid:rooplayer-sub-"), "got sid={}", sid);

        let unsub_method = reqwest::Method::from_bytes(b"UNSUBSCRIBE").unwrap();
        let resp2 = client
            .request(unsub_method, &url)
            .header("SID", &sid)
            .send()
            .await
            .unwrap();
        assert_eq!(resp2.status(), reqwest::StatusCode::OK);

        srv.abort();
    }

    #[tokio::test]
    async fn test_chunked_serve_stream_data_and_nodelay_listener() {
        let payload: Vec<u8> = (0..(140_000usize)).map(|i| (i & 0xFF) as u8).collect();
        let gen = Arc::new(GeneratedStream {
            data: Arc::new(payload.clone()),
            mime_type: "audio/wav",
            total_bytes: payload.len() as u64,
        });

        let g_full = Arc::clone(&gen);
        let app = Router::new().route(
            "/test.wav",
            get(move |headers: HeaderMap| {
                let gs = Arc::clone(&g_full);
                async move { serve_stream_data(&gs, &headers) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).tcp_nodelay(true).await;
        });

        let client = reqwest::Client::new();
        let url = format!("http://{}/test.wav", addr);

        // Full chunked response
        let r1 = client.get(&url).send().await.unwrap();
        assert_eq!(r1.status(), reqwest::StatusCode::OK);
        let body1 = r1.bytes().await.unwrap();
        assert_eq!(body1.as_ref(), payload.as_slice());

        // Range 206 chunked response across 64 KiB boundary
        let r2 = client
            .get(&url)
            .header(header::RANGE, "bytes=1000-79999")
            .send()
            .await
            .unwrap();
        assert_eq!(r2.status(), reqwest::StatusCode::PARTIAL_CONTENT);
        let body2 = r2.bytes().await.unwrap();
        assert_eq!(body2.as_ref(), &payload[1000..=79999]);

        srv.abort();
    }

    #[test]
    fn test_build_streaming_wav32_header() {
        let hdr = build_streaming_wav32_header(352_800);
        assert_eq!(hdr.len(), 44);
        assert_eq!(&hdr[0..4], b"RIFF");
        assert_eq!(&hdr[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]), 352_800);
        assert_eq!(u32::from_le_bytes([hdr[28], hdr[29], hdr[30], hdr[31]]), 352_800 * 8);
        assert_eq!(u16::from_le_bytes([hdr[32], hdr[33]]), 8);
        assert_eq!(u16::from_le_bytes([hdr[34], hdr[35]]), 32);
    }

    #[test]
    fn test_live_preroll_ring_alignment_and_format_reset() {
        let mut ring = LivePrerollRing::new();
        let now = std::time::Instant::now();
        let sig_pcm = LiveFormat { rate: 192_000, dsd_rate: 0, bits: 24 };
        // Push 2 aligned 24-bit stereo chunks (600 bytes each) and 1 misaligned chunk (5 bytes)
        ring.push(sig_pcm, vec![1u8; 600], now);
        ring.push(sig_pcm, vec![2u8; 5], now);
        ring.push(sig_pcm, vec![3u8; 600], now);

        let snap = ring.snapshot_aligned(sig_pcm, 1300, 6, now);
        assert_eq!(snap.len(), 1200);
        assert_eq!(snap[0], 1);
        assert_eq!(snap[600], 3);

        // Format mismatch must return empty
        assert!(ring.snapshot_aligned(LiveFormat { rate: 352_800, dsd_rate: 11_289_600, bits: 24 }, 1300, 8192, now).is_empty());

        // Pushing a new format clears old chunks cleanly
        let sig_dsd = LiveFormat { rate: 352_800, dsd_rate: 11_289_600, bits: 24 };
        ring.push(sig_dsd, vec![0x69u8; 8192], now);
        let dsd_snap = ring.snapshot_aligned(sig_dsd, 1300, 8192, now);
        assert_eq!(dsd_snap.len(), 8192);
        assert!(ring.snapshot_aligned(sig_pcm, 1300, 6, now).is_empty());
    }

    #[tokio::test]
    async fn test_remote_cover_reaches_devices_as_moderate_jpeg() {
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(1500, 1500, |x, y| {
            image::Rgba([x as u8, y as u8, (x ^ y) as u8, 200])
        }))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/art.png", listener.local_addr().unwrap());
        let app = axum::Router::new().route(
            "/art.png",
            axum::routing::get(move || async move { ([(header::CONTENT_TYPE, "image/png")], png) }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await });

        register_cover_for_token("cover_test_remote", Some(url), None);
        let resp = serve_cover_for_token("cover_test_remote").await;
        assert_eq!(resp.headers()[header::CONTENT_TYPE], "image/jpeg");
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let img = image::load_from_memory_with_format(&body, image::ImageFormat::Jpeg).unwrap();
        assert_eq!((img.width(), img.height()), (800, 800));
    }

    #[tokio::test]
    async fn test_display_page_gets_every_cover_from_the_player() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(Arc::new(StreamServerState));
        tokio::spawn(async move {
            axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
        });
        let get = |path: String| async move { reqwest::get(format!("http://{addr}{path}")).await.unwrap() };
        let play = |cover: String, dynamic: bool| {
            crate::display::update_web_display_state(
                serde_json::from_value(serde_json::json!({
                    "title": "Song", "coverSrc": cover, "dynamicBackdrop": dynamic,
                }))
                .unwrap(),
            );
        };

        // An online cover: the page never sees the address behind it
        play(format!("http://{addr}/app-icon.jpg"), true);
        let state: serde_json::Value = get("/display/state".into()).await.json().await.unwrap();
        let first = state["coverUrl"].as_str().unwrap().to_string();
        assert!(first.starts_with("/cover/web_display/cover.jpg?v="), "{first}");
        assert_eq!(state["dynamicBackdrop"], true);
        assert_eq!(get(first.clone()).await.bytes().await.unwrap().len(), APP_ICON_JPEG.len());
        // The page cannot name a picture of its own
        let other = get("/cover/web_display/cover.jpg?url=http://127.0.0.1:1/x.jpg&path=C:/x.jpg".into()).await;
        assert_eq!(other.bytes().await.unwrap().len(), APP_ICON_JPEG.len());

        // Another cover gets another address, because browsers keep the picture
        play("C:/missing/cover.jpg".into(), false);
        let state: serde_json::Value = get("/display/state".into()).await.json().await.unwrap();
        assert_ne!(state["coverUrl"], first.as_str());
        assert_eq!(state["dynamicBackdrop"], false);

        let script = get("/display/lyrics-backdrop.js".into()).await;
        assert!(script.headers()["content-type"].to_str().unwrap().starts_with("text/javascript"));
        assert!(script.text().await.unwrap().contains("window.RooLyricsBackdrop"));
        let script = get("/display/zh-hant.js".into()).await.text().await.unwrap();
        assert!(script.contains("ROO_ZH_HANT_DICT") && script.contains("root.RooZhHant"));
    }

    #[test]
    fn test_song_start_preroll_reaches_back_to_the_first_moment_without_repeats() {
        let (tx, _keep) = tokio::sync::broadcast::channel::<LiveChunk>(16);
        let src = AirPlayRxLiveSource {
            pcm_tx: tx,
            output_rate: Arc::new(std::sync::atomic::AtomicU32::new(48_000)),
            dsd_rate: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            pcm_bits: Arc::new(std::sync::atomic::AtomicU16::new(24)),
            preroll: Arc::new(std::sync::Mutex::new(LivePrerollRing::for_songs())),
            active_clients: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            tap_running: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let now = std::time::Instant::now();
        let ago = |ms| now - std::time::Duration::from_millis(ms);
        {
            let mut ring = src.preroll.lock().unwrap();
            for (ms, v) in [(5000, 1u8), (3900, 2), (2000, 3), (10, 4)] {
                ring.push(LiveFormat { rate: 48_000, dsd_rate: 0, bits: 24 }, vec![v; 6], ago(ms));
            }
            ring.song_start = Some(ago(4000));
        }
        assert!(!is_player_settled(&src, std::time::Duration::ZERO));
        let query = |song| AirPlayLiveQuery {
            rate: None,
            bits: None,
            preroll_ms: Some(1300),
            song,
            lead_ms: Some(4500),
            raw: None,
            title: None,
            artist: None,
            album: None,
        };
        let lead_in = 600 * 288;
        let (pre, _) = subscribe_with_preroll(&src, &query(Some(1)), Accepts::Pcm { bits: 24 }, 6, 288, 0);
        let pre = pre.unwrap();
        assert!(pre[..lead_in].iter().all(|&b| b == 0));
        assert_eq!(&pre[lead_in..], [[2u8; 6], [3; 6], [4; 6]].concat());

        // A chosen song gets the silence that the player asked for
        src.preroll.lock().unwrap().song_chosen = true;
        let (pre, _) = subscribe_with_preroll(&src, &query(Some(1)), Accepts::Pcm { bits: 24 }, 6, 288, 0);
        let (silence, song) = pre.as_ref().unwrap().split_at(4500 * 288);
        assert!(silence.iter().all(|&b| b == 0));
        assert_eq!(song, [[2u8; 6], [3; 6], [4; 6]].concat());

        // Settled: a player reads, its latest opening is long enough ago and audio arrives
        let settled = |ms| is_player_settled(&src, std::time::Duration::from_millis(ms));
        assert!(!settled(0));
        src.active_clients.store(1, std::sync::atomic::Ordering::Relaxed);
        assert!(settled(0));
        assert!(!settled(60_000));
        let chunks = std::mem::take(&mut src.preroll.lock().unwrap().chunks);
        assert!(!settled(0));
        src.preroll.lock().unwrap().chunks = chunks;

        let (pre, _) = subscribe_with_preroll(&src, &query(None), Accepts::Pcm { bits: 24 }, 6, 288, 0);
        assert_eq!(&pre.unwrap()[..], [4u8; 6]);

        // A song that began long ago counts as ordinary live audio
        src.preroll.lock().unwrap().song_start = now.checked_sub(std::time::Duration::from_secs(20));
        let (pre, _) = subscribe_with_preroll(&src, &query(Some(1)), Accepts::Pcm { bits: 24 }, 6, 288, 0);
        assert_eq!(&pre.unwrap()[..], [4u8; 6]);
    }

    #[test]
    fn test_cover_path_must_stay_inside_root() {
        assert!(is_path_within("C:/data/covers", "C:/data/covers/a.jpg"));
        assert!(is_path_within("C:/data/covers/", "C:/data/covers/sub/a.jpg"));
        assert!(!is_path_within("C:/data/covers", "C:/data/covers2/a.jpg"));
        assert!(!is_path_within("C:/data/covers", "C:/data/covers/../tidal-auth.json"));
        assert!(!is_path_within("C:/data/covers", "C:/data/covers"));
        assert!(!is_path_within("", "/etc/passwd"));
        assert!(!is_path_within("/", "/etc/passwd"));
        assert!(!is_path_within("C:/data/covers", "//evil/share/a.jpg"));
        if cfg!(windows) {
            assert!(is_path_within("Z:\\Music", "z:/music\\A\\cover.jpg"));
            assert!(is_path_within("\\\\nas\\music", "\\\\NAS\\music\\cover.jpg"));
            assert!(!is_path_within("C:\\data\\covers", "C:\\data\\covers\\..\\secret.json"));
        }
    }

    #[test]
    fn test_app_requests_only_from_app_window() {
        let local: SocketAddr = "127.0.0.1:5000".parse().unwrap();
        let mapped: SocketAddr = "[::ffff:127.0.0.1]:5000".parse().unwrap();
        let lan: SocketAddr = "192.168.1.20:5000".parse().unwrap();
        let headers = |host: &str, origin: Option<&str>| {
            let mut h = HeaderMap::new();
            h.insert(header::HOST, host.parse().unwrap());
            if let Some(o) = origin {
                h.insert(header::ORIGIN, o.parse().unwrap());
            }
            h
        };
        let app_img = headers("127.0.0.1:39840", None);
        let app_cors = headers("127.0.0.1:39840", Some(APP_ORIGIN));
        assert!(is_app_request(local, &app_img));
        assert!(is_app_request(mapped, &app_img));
        assert!(is_app_request(local, &app_cors));
        assert!(!is_app_request(lan, &app_img));
        assert!(!is_app_request(lan, &app_cors));
        assert!(!is_app_request(local, &headers("127.0.0.1:39840", Some("https://evil.example"))));
        assert!(!is_app_request(local, &headers("127.0.0.1:39840", Some("null"))));
        assert!(!is_app_request(local, &headers("evil.example:39840", None)));
        assert!(!is_app_request(local, &HeaderMap::new()));
    }

    #[tokio::test]
    async fn test_cover_endpoint_serves_only_images_from_allowed_folders() {
        let base = std::env::temp_dir().join(format!("roo_cover_access_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let covers = base.join("covers");
        std::fs::create_dir_all(&covers).unwrap();
        // Large enough to be resized
        let mut big = image::RgbImage::new(700, 700);
        for (x, y, px) in big.enumerate_pixels_mut() {
            *px = image::Rgb([(x * 7 + y * 3) as u8, (x * y) as u8, (x ^ y) as u8]);
        }
        big.save(covers.join("ok.png")).unwrap();
        std::fs::write(covers.join("fake.jpg"), "SECRET-TOKEN").unwrap();
        std::fs::write(covers.join("bigfake.jpg"), "SECRET-TOKEN".repeat(8000)).unwrap();
        std::fs::write(base.join("secret.json"), "SECRET-TOKEN").unwrap();
        std::fs::copy(covers.join("ok.png"), base.join("outside.png")).unwrap();
        register_cover_dirs(vec![covers.clone()]);
        register_cover_for_token("cover_test_ok", Some(covers.join("ok.png").to_string_lossy().into()), None);
        register_cover_for_token("cover_test_secret", Some(base.join("secret.json").to_string_lossy().into()), None);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(Arc::new(StreamServerState));
        tokio::spawn(async move {
            axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
        });
        let client = reqwest::Client::new();
        let get = |path: std::path::PathBuf, size: u32| {
            client
                .get(format!("http://{addr}/cover"))
                .query(&[("path", path.to_string_lossy().to_string()), ("size", size.to_string())])
        };

        for size in [0, 64] {
            let resp = get(covers.join("ok.png"), size).send().await.unwrap();
            assert_eq!(resp.status(), 200);
            assert_eq!(resp.headers()["access-control-allow-origin"], APP_ORIGIN);
            let mime = resp.headers()["content-type"].to_str().unwrap().to_string();
            assert_eq!(mime, if size == 0 { "image/png" } else { "image/jpeg" });
            let img = image::load_from_memory(&resp.bytes().await.unwrap()).unwrap();
            assert_eq!(img.width(), if size == 0 { 700 } else { 64 });
        }
        // Everything else gets the same placeholder as a missing file
        for path in [
            covers.join("fake.jpg"),
            covers.join("bigfake.jpg"),
            covers.join("missing.jpg"),
            covers.join("..").join("secret.json"),
            base.join("secret.json"),
            base.join("outside.png"),
        ] {
            for size in [0, 64] {
                let resp = get(path.clone(), size).send().await.unwrap();
                assert_eq!(resp.bytes().await.unwrap().as_ref(), FALLBACK_JPEG, "{path:?} size {size}");
            }
        }
        let foreign = get(covers.join("ok.png"), 0).header("Origin", "https://evil.example").send().await.unwrap();
        assert_eq!(foreign.status(), 403);
        assert!(foreign.headers().get("access-control-allow-origin").is_none());
        for key in ["url", "path"] {
            let remote = client
                .get(format!("http://{addr}/cover"))
                .query(&[(key, format!("http://{addr}/app-icon.jpg"))]);
            assert_eq!(remote.try_clone().unwrap().send().await.unwrap().status(), 403);
            let resp = remote.header("Origin", APP_ORIGIN).send().await.unwrap();
            assert_eq!((resp.status().as_u16(), resp.bytes().await.unwrap().len()), (200, APP_ICON_JPEG.len()));
        }

        // Devices on the network keep getting covers the app registered, but only images
        let token = |t: &str| client.get(format!("http://{addr}/cover/{t}/cover.jpg")).send();
        let ok = token("cover_test_ok").await.unwrap().bytes().await.unwrap();
        assert_eq!(image::load_from_memory(&ok).unwrap().width(), 360);
        let secret = token("cover_test_secret").await.unwrap().bytes().await.unwrap();
        assert_eq!(secret.as_ref(), FALLBACK_JPEG);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn test_local_file_streams_need_app_key() {
        let file = std::env::temp_dir().join(format!("roo_stream_key_test_{}.wav", std::process::id()));
        let samples: Vec<u8> = (0..44_100i32).flat_map(|i| ((i % 200 * 50) as i16).to_le_bytes()).collect();
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + samples.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
        wav.extend_from_slice(&44_100u32.to_le_bytes());
        wav.extend_from_slice(&176_400u32.to_le_bytes());
        wav.extend_from_slice(b"\x04\0\x10\0data");
        wav.extend_from_slice(&(samples.len() as u32).to_le_bytes());
        wav.extend_from_slice(&samples);
        std::fs::write(&file, wav).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_router(Arc::new(StreamServerState));
        tokio::spawn(async move {
            axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
        });
        let client = reqwest::Client::new();
        let get = |route: &str, key: Option<&str>| {
            let req = client
                .get(format!("http://{addr}{route}"))
                .query(&[("file_path", file.to_string_lossy().to_string())]);
            match key {
                Some(k) => req.query(&[("key", k)]),
                None => req,
            }
        };
        let key = app_stream_key();
        assert_eq!(key.len(), 32);

        for route in ["/sox-stream", "/dsd-stream"] {
            for bad in [None, Some(""), Some("0123456789abcdef0123456789abcdef")] {
                let resp = get(route, bad).send().await.unwrap();
                assert_eq!(resp.status(), 403, "{route} {bad:?}");
                assert!(resp.headers().get("access-control-allow-origin").is_none());
                assert!(resp.bytes().await.unwrap().is_empty());
            }
            let foreign = get(route, Some(key)).header("Origin", "https://evil.example").send().await.unwrap();
            assert_eq!(foreign.status(), 403);
            let rebound = get(route, Some(key)).header("Host", "evil.example").send().await.unwrap();
            assert_eq!(rebound.status(), 403);
        }
        let ok = get("/sox-stream", Some(key)).send().await.unwrap();
        assert_eq!(ok.status(), 200);
        assert_eq!(ok.headers()["access-control-allow-origin"], APP_ORIGIN);
        assert!(ok.bytes().await.unwrap().starts_with(b"RIFF"));
        let part = get("/sox-stream", Some(key)).header("Range", "bytes=0-99").send().await.unwrap();
        assert_eq!((part.status().as_u16(), part.bytes().await.unwrap().len()), (206, 100));

        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn test_live_stream_rejects_nonzero_range_requests() {
        let mut h = HeaderMap::new();
        assert!(!is_nonzero_range_request(&h));

        h.insert(header::RANGE, "bytes=0-".parse().unwrap());
        assert!(!is_nonzero_range_request(&h));

        h.insert(header::RANGE, "bytes=0-65535".parse().unwrap());
        assert!(!is_nonzero_range_request(&h));

        h.insert(header::RANGE, "bytes=2147479772-".parse().unwrap());
        assert!(is_nonzero_range_request(&h));

        h.insert(header::RANGE, "bytes=-128".parse().unwrap());
        assert!(is_nonzero_range_request(&h));

        // MPD (Aurender ACS10) skips right past the 130-byte DFF header (or 44-byte WAV header)
        let dff_hdr = roo_dsp::build_dff_header(22_579_200, 8192 * 1000);
        assert_eq!(dff_hdr.len(), 130);
        let mut h_dff = HeaderMap::new();
        h_dff.insert(header::RANGE, "bytes=130-".parse().unwrap());
        assert!(matches!(
            evaluate_live_range(&h_dff, &dff_hdr, 130 + 8192 * 1000, "audio/x-dff", 0x69),
            LiveRangeAction::StreamFull { range_start: Some(130) }
        ));
    }
}
