//! AirPlay 1 (RAOP) Audio Receiver with real-time `roo-dsp` polyphase upsampling.
//!
//! Advertises `_raop._tcp.local.` via pure-Rust mDNS (`receiver_mdns`), accepts RTSP sessions
//! from iPhone / iPad / Mac (`OPTIONS`, `ANNOUNCE`, `SETUP`, `RECORD`, `SET_PARAMETER`,
//! `GET_PARAMETER`, `FLUSH`, `TEARDOWN`), decrypts AES-128-CBC RTP audio packets, decodes
//! ALAC or 16-bit LPCM, upsamples in real time through `roo-dsp` (AVX2 / ARM64 NEON FMA),
//! and broadcasts live 24-bit stereo PCM chunks for local DAC playback.

use crate::receiver_mdns::{detect_lan_ipv4, spawn_raop_mdns_responder, RaopMdnsConfig};
use aes::cipher::{BlockDecryptMut, KeyIvInit};
use anyhow::{anyhow, Result};
use base64::engine::general_purpose::{STANDARD as B64, STANDARD_NO_PAD as B64_NO_PAD};
use base64::Engine;
use roo_dsp::live_bridge::{
    parse_query_rate, register_live_reader_factory, unregister_live_reader_factory, LiveAudioRingFeed,
};
use roo_dsp::{get_dsd_rate, LiveChunk, LiveFormat, RealtimeDspConfig, RealtimeDspPipeline};
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs1v15::Pkcs1v15Sign;
use rsa::{Oaep, RsaPrivateKey};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};
use symphonia::core::audio::{AudioBufferRef, Signal};
use symphonia::core::codecs::{CodecParameters, Decoder, DecoderOptions, CODEC_TYPE_ALAC};
use symphonia::core::formats::Packet;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::broadcast;

type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

/// Decode Base64 strings sent by Apple RAOP clients, which frequently omit trailing `=` padding.
fn decode_b64_flexible(s: &str) -> std::result::Result<Vec<u8>, base64::DecodeError> {
    let clean: String = s.chars().filter(|c| !c.is_whitespace() && *c != '=').collect();
    B64_NO_PAD.decode(clean.as_bytes())
}

/// Parse a PKCS#1 RSA private key PEM by stripping BEGIN/END markers and all whitespace,
/// decoding Base64 into DER, and calling `RsaPrivateKey::from_pkcs1_der` directly so 64-char,
/// 76-char, or single-line PEMs (with optional UTF-8 BOM) all load reliably.
fn parse_pkcs1_key_flexible(contents: &str) -> Option<RsaPrivateKey> {
    let mut s = contents.trim_start_matches('\u{feff}').trim();
    if let Some(begin_pos) = s.find("-----BEGIN") {
        let after_begin = &s[begin_pos + 10..];
        if let Some(end_hdr) = after_begin.find("-----") {
            s = &after_begin[end_hdr + 5..];
        }
    }
    if let Some(end_pos) = s.find("-----END") {
        s = &s[..end_pos];
    }
    let body: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if body.is_empty() {
        return None;
    }
    let der = decode_b64_flexible(&body).ok()?;
    RsaPrivateKey::from_pkcs1_der(&der).ok()
}

/// Load an optional RAOP RSA-1024 private key PEM for encrypted AirPlay 1 (`et=1`) & `Apple-Challenge` responses.
///
/// Lookup order:
/// 1. `ROOPLAYER_RAOP_KEY_PEM` environment variable (inline PKCS#1 PEM or file path)
/// 2. `raop_airport.key` next to the current executable
/// 3. `%LOCALAPPDATA%\rooPlayer\raop_airport.key` (Windows) / `~/Library/Application Support/rooPlayer/raop_airport.key` (macOS)
/// 4. `~/.rooplayer/raop_airport.key`
///
/// When no RSA key is present, the mDNS responder advertises `et=0` (unencrypted RAOP).
fn load_raop_rsa_key() -> Option<RsaPrivateKey> {
    if let Ok(val) = std::env::var("ROOPLAYER_RAOP_KEY_PEM") {
        let trimmed = val.trim();
        if trimmed.contains("BEGIN RSA PRIVATE KEY") {
            if let Some(k) = parse_pkcs1_key_flexible(trimmed) {
                return Some(k);
            }
        } else if let Ok(contents) = std::fs::read_to_string(trimmed) {
            if let Some(k) = parse_pkcs1_key_flexible(&contents) {
                return Some(k);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("raop_airport.key");
            if let Ok(contents) = std::fs::read_to_string(p) {
                if let Some(k) = parse_pkcs1_key_flexible(&contents) {
                    return Some(k);
                }
            }
        }
    }
    #[cfg(target_os = "windows")]
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let p = std::path::PathBuf::from(local_app).join("rooPlayer").join("raop_airport.key");
        if let Ok(contents) = std::fs::read_to_string(p) {
            if let Some(k) = parse_pkcs1_key_flexible(&contents) {
                return Some(k);
            }
        }
    }
    #[cfg(target_os = "macos")]
    if let Ok(home) = std::env::var("HOME") {
        let p = std::path::PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("rooPlayer")
            .join("raop_airport.key");
        if let Ok(contents) = std::fs::read_to_string(p) {
            if let Some(k) = parse_pkcs1_key_flexible(&contents) {
                return Some(k);
            }
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        let p = std::path::PathBuf::from(home).join(".rooplayer").join("raop_airport.key");
        if let Ok(contents) = std::fs::read_to_string(p) {
            if let Some(k) = parse_pkcs1_key_flexible(&contents) {
                return Some(k);
            }
        }
    }
    None
}

fn default_dsd_order() -> u8 {
    5
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AirPlayReceiverDspConfig {
    pub enabled: bool,
    /// Target output sample rate (snapped to 44100 * {1, 2, 4, 8} for phase-coherent upsampling).
    pub target_rate: u32,
    /// Filter profile: `"gauss"`, `"smooth-min"`, `"precise-linear"`, `"poly-ext3"`.
    pub filter_name: String,
    /// Headroom attenuation in dB (typically -3.0 dB when upsampling).
    pub headroom_db: f64,
    /// Optional DSD output mode (`""`, `"dsd64"`, `"dsd128"`, `"dsd256"`, `"dsd512"`).
    #[serde(default)]
    pub dsd_mode: String,
    /// Sigma-Delta modulator order (`5`, `7`, `55`, `75`).
    #[serde(default = "default_dsd_order")]
    pub dsd_order: u8,
    #[serde(default)]
    pub dsd_48k: bool,
    /// Output PCM bit depth (`24` default, or `32` for 32-bit local exclusive/ASIO).
    #[serde(default)]
    pub pcm_bits: u16,
    /// Radio / Lo-Fi audio enhancer mode (`"off"`, `"light"`, `"medium"`, `"strong"`).
    #[serde(default)]
    pub radio_enhance: String,
    /// Analog character mode (`"off"`, `"vinyl"`, `"tape"`, `"cassette"`).
    #[serde(default)]
    pub analog_mode: String,
    /// Analog character intensity (`0.0..=1.0`, default `0.65`).
    #[serde(default = "default_airplay_analog_amount")]
    pub analog_amount: f64,
    /// Optional physical texture (surface noise / crackle / tape hiss / wow & flutter).
    #[serde(default)]
    pub analog_texture: bool,
    #[serde(default)]
    pub analog_core: Option<f64>,
    #[serde(default)]
    pub analog_harmonics: Option<f64>,
    #[serde(default)]
    pub analog_noise: Option<f64>,
    #[serde(default)]
    pub analog_wow: Option<f64>,
    #[serde(default)]
    pub analog_warmth: Option<f64>,
    #[serde(default)]
    pub analog_air: Option<f64>,
    /// Impulse response file for room correction
    #[serde(default)]
    pub ir_path: Option<String>,
    #[serde(default)]
    pub peq: Option<roo_dsp::LivePeqConfig>,
    #[serde(default)]
    pub crossfeed: Option<roo_dsp::LiveCrossfeedConfig>,
    #[serde(default)]
    pub extra: roo_dsp::LiveExtraConfig,
}

fn default_airplay_analog_amount() -> f64 {
    0.65
}

impl Default for AirPlayReceiverDspConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            target_rate: 44100,
            filter_name: "gauss".to_string(),
            headroom_db: 0.0,
            dsd_mode: String::new(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            radio_enhance: String::new(),
            analog_mode: String::new(),
            analog_amount: 0.65,
            analog_texture: false,
            analog_core: None,
            analog_harmonics: None,
            analog_noise: None,
            analog_wow: None,
            analog_warmth: None,
            analog_air: None,
            ir_path: None,
            peq: None,
            crossfeed: None,
            extra: Default::default(),
        }
    }
}

impl AirPlayReceiverDspConfig {
    /// Normalize any requested target rate into an integer multiple of 44,100 Hz (44.1k .. 352.8k).
    pub fn effective_output_rate(&self) -> u32 {
        if self.effective_dsd_rate() > 0 {
            return 352_800;
        }
        if !self.enabled || self.target_rate <= 44100 {
            return 44100;
        }
        let factor = ((self.target_rate as f64) / 44100.0).round() as u32;
        let snapped = if factor >= 8 {
            8
        } else if factor >= 4 {
            4
        } else if factor >= 2 {
            2
        } else {
            1
        };
        44100 * snapped
    }

    /// Return effective PCM bit depth (`32` if requested for PCM output, else `24`).
    pub fn effective_pcm_bits(&self) -> u16 {
        if self.pcm_bits == 32 && self.effective_dsd_rate() == 0 {
            32
        } else {
            24
        }
    }

    /// Return target DSD bit rate in Hz (`2_822_400`..`22_579_200`) when DSD modulation is enabled, else `0`.
    pub fn effective_dsd_rate(&self) -> u32 {
        if !self.enabled || self.dsd_mode.trim().is_empty() {
            return 0;
        }
        get_dsd_rate(self.dsd_mode.trim())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AirPlayReceiverStatus {
    pub enabled: bool,
    pub running: bool,
    pub streaming: bool,
    pub friendly_name: String,
    pub port: u16,
    pub local_ip: String,
    pub input_rate: u32,
    pub output_rate: u32,
    pub dsd_mode: String,
    pub dsd_rate: u32,
    pub codec: String,
    pub client_name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub volume_db: f64,
    pub stream_id: u64,
    pub rsa_key_loaded: bool,
}

impl Default for AirPlayReceiverStatus {
    fn default() -> Self {
        Self {
            enabled: false,
            running: false,
            streaming: false,
            friendly_name: "rooPlayer".to_string(),
            port: 0,
            local_ip: String::new(),
            input_rate: 44100,
            output_rate: 44100,
            dsd_mode: String::new(),
            dsd_rate: 0,
            codec: "ALAC".to_string(),
            client_name: String::new(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            volume_db: 0.0,
            stream_id: 0,
            rsa_key_loaded: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum AirPlayReceiverEvent {
    State {
        status: AirPlayReceiverStatus,
    },
    Metadata {
        title: String,
        artist: String,
        album: String,
    },
    Artwork {
        #[serde(rename = "dataUrl")]
        data_url: String,
    },
    Volume {
        #[serde(rename = "volumeDb")]
        volume_db: f64,
        linear: f64,
    },
}

impl From<&AirPlayReceiverDspConfig> for RealtimeDspConfig {
    fn from(cfg: &AirPlayReceiverDspConfig) -> Self {
        Self {
            enabled: cfg.enabled,
            target_rate: cfg.target_rate,
            filter_name: cfg.filter_name.clone(),
            headroom_db: cfg.headroom_db,
            dsd_mode: cfg.dsd_mode.clone(),
            dsd_order: cfg.dsd_order,
            dsd_48k: cfg.dsd_48k,
            pcm_bits: cfg.pcm_bits,
            radio_enhance: cfg.radio_enhance.clone(),
            analog_mode: cfg.analog_mode.clone(),
            analog_amount: cfg.analog_amount,
            analog_texture: cfg.analog_texture,
            analog_core: cfg.analog_core,
            analog_harmonics: cfg.analog_harmonics,
            analog_noise: cfg.analog_noise,
            analog_wow: cfg.analog_wow,
            analog_warmth: cfg.analog_warmth,
            analog_air: cfg.analog_air,
            ir: cfg
                .ir_path
                .clone()
                .filter(|p| !p.trim().is_empty())
                .map(|p| (p, roo_decoder::read_impulse_response as roo_dsp::IrReader)),
            peq: cfg.peq.clone(),
            crossfeed: cfg.crossfeed.clone(),
            extra: cfg.extra.clone(),
        }
    }
}

/// Real-time polyphase FIR upsampler + optional Sigma-Delta DSD modulator driven by `roo-dsp`
/// (AVX2 / ARM64 NEON FMA). Processes small 352-frame AirPlay RTP packets continuously.
pub struct RealtimeAirPlayDsp(RealtimeDspPipeline);

impl RealtimeAirPlayDsp {
    pub fn new(cfg: &AirPlayReceiverDspConfig) -> Self {
        Self(RealtimeDspPipeline::new(44_100, &RealtimeDspConfig::from(cfg)))
    }

    /// See [`RealtimeDspPipeline::switch_to`].
    pub fn switch_to(&mut self, new: Self) -> bool {
        self.0.switch_to(new.0)
    }

    pub fn output_rate(&self) -> u32 {
        self.0.output_rate()
    }

    pub fn dsd_rate(&self) -> u32 {
        self.0.dsd_rate()
    }

    pub fn pcm_bits(&self) -> u16 {
        self.0.pcm_bits()
    }

    pub fn reset(&mut self) {
        self.0.reset();
    }

    pub fn set_clock_drift_ppm(&mut self, ppm: f64) {
        self.0.set_clock_drift_ppm(ppm);
    }

    /// Process input stereo `f64` frames into `out_bytes` (`out_bytes` is cleared first).
    pub fn process_to_output_into(
        &mut self,
        in_l: &[f64],
        in_r: &[f64],
        volume_gain: f64,
        out_bytes: &mut Vec<u8>,
    ) {
        self.0.process_to_output_into(in_l, in_r, volume_gain, out_bytes);
    }

    /// Process input stereo `f64` frames into either 24-bit PCM or interleaved 4096-byte DSF blocks.
    pub fn process_to_output(&mut self, in_l: &[f64], in_r: &[f64], volume_gain: f64) -> Vec<u8> {
        self.0.process_to_output(in_l, in_r, volume_gain)
    }

    /// Upsample stereo `f64` input frames and pack as 24-bit signed little-endian stereo PCM.
    pub fn process_to_pcm24(&mut self, in_l: &[f64], in_r: &[f64], volume_gain: f64) -> Vec<u8> {
        self.0.process_to_pcm24(in_l, in_r, volume_gain)
    }
}

/// Convert AirPlay volume in dB (`-144.0` = mute, `-30.0..=0.0` = attenuation) to linear amplitude.
pub fn airplay_volume_db_to_linear(db: f64) -> f64 {
    if !db.is_finite() || db <= -140.0 {
        return 0.0;
    }
    if db >= 0.0 {
        return 1.0;
    }
    10.0f64.powf(db / 20.0).clamp(0.0, 1.0)
}

/// Parse RAOP SDP `a=fmtp:96 ...` parameters into the 24-byte ALAC Magic Cookie expected by Symphonia.
pub fn build_alac_magic_cookie_from_fmtp(fmtp: &str) -> Option<Vec<u8>> {
    let nums: Vec<u32> = fmtp
        .split_whitespace()
        .filter_map(|tok| tok.parse::<u32>().ok())
        .collect();
    // Format: [payloadType(96), frameLength, compatVersion, bitDepth, pb, mb, kb, numChannels, maxRun, maxFrameBytes, avgBitRate, sampleRate]
    let offset = if nums.len() >= 12 && nums[0] == 96 { 1 } else { 0 };
    if nums.len() < offset + 11 {
        return None;
    }
    let mut cookie = Vec::with_capacity(24);
    cookie.extend_from_slice(&nums[offset].to_be_bytes()); // frameLength (u32)
    cookie.push(nums[offset + 1] as u8); // compatibleVersion
    cookie.push(nums[offset + 2] as u8); // bitDepth
    cookie.push(nums[offset + 3] as u8); // pb
    cookie.push(nums[offset + 4] as u8); // mb
    cookie.push(nums[offset + 5] as u8); // kb
    cookie.push(nums[offset + 6] as u8); // numChannels
    cookie.extend_from_slice(&(nums[offset + 7] as u16).to_be_bytes()); // maxRun (u16)
    cookie.extend_from_slice(&nums[offset + 8].to_be_bytes()); // maxFrameBytes (u32)
    cookie.extend_from_slice(&nums[offset + 9].to_be_bytes()); // avgBitRate (u32)
    cookie.extend_from_slice(&nums[offset + 10].to_be_bytes()); // sampleRate (u32)
    Some(cookie)
}

/// Parse DMAP (`application/x-dmap-tagged`) body from AirPlay `SET_PARAMETER` for title/artist/album.
pub fn parse_dmap_metadata(data: &[u8]) -> (Option<String>, Option<String>, Option<String>) {
    let mut title = None;
    let mut artist = None;
    let mut album = None;
    parse_dmap_recursive(data, &mut title, &mut artist, &mut album);
    (title, artist, album)
}

fn parse_dmap_recursive(
    data: &[u8],
    title: &mut Option<String>,
    artist: &mut Option<String>,
    album: &mut Option<String>,
) {
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let tag = &data[pos..pos + 4];
        let len = u32::from_be_bytes([
            data[pos + 4],
            data[pos + 5],
            data[pos + 6],
            data[pos + 7],
        ]) as usize;
        pos += 8;
        if pos + len > data.len() {
            break;
        }
        let val = &data[pos..pos + len];
        pos += len;

        match tag {
            b"mlit" | b"mdcl" | b"mlcl" => parse_dmap_recursive(val, title, artist, album),
            b"minm" => {
                if let Ok(s) = std::str::from_utf8(val) {
                    let t = s.trim();
                    if !t.is_empty() {
                        *title = Some(t.to_string());
                    }
                }
            }
            b"asar" => {
                if let Ok(s) = std::str::from_utf8(val) {
                    let t = s.trim();
                    if !t.is_empty() {
                        *artist = Some(t.to_string());
                    }
                }
            }
            b"asal" => {
                if let Ok(s) = std::str::from_utf8(val) {
                    let t = s.trim();
                    if !t.is_empty() {
                        *album = Some(t.to_string());
                    }
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone)]
struct RaopSessionParams {
    aes_key: Option<[u8; 16]>,
    aes_iv: Option<[u8; 16]>,
    alac_cookie: Option<Vec<u8>>,
    is_alac: bool,
    client_name: String,
}

impl Default for RaopSessionParams {
    fn default() -> Self {
        Self {
            aes_key: None,
            aes_iv: None,
            alac_cookie: None,
            is_alac: false,
            client_name: String::new(),
        }
    }
}

/// Controller for the built-in AirPlay 1 (RAOP) receiver.
#[derive(Clone)]
pub struct AirPlayReceiverController {
    running: Arc<AtomicBool>,
    stop_flag: Arc<Mutex<Arc<AtomicBool>>>,
    bound_port: Arc<AtomicU16>,
    output_rate: Arc<AtomicU32>,
    dsd_rate: Arc<AtomicU32>,
    pcm_bits: Arc<AtomicU16>,
    stream_seq: Arc<AtomicU64>,
    client_gen: Arc<AtomicU64>,
    flush_epoch: Arc<AtomicU64>,
    volume_bypass: Arc<AtomicBool>,
    dsp_config: Arc<RwLock<AirPlayReceiverDspConfig>>,
    /// Counts changes of the impulse response
    dsp_gen: Arc<AtomicU64>,
    status: Arc<RwLock<AirPlayReceiverStatus>>,
    volume_linear: Arc<RwLock<f64>>,
    pcm_tx: broadcast::Sender<LiveChunk>,
    live_feed: Arc<LiveAudioRingFeed>,
    event_cb: Arc<Mutex<Option<Arc<dyn Fn(AirPlayReceiverEvent) + Send + Sync>>>>,
}

impl Default for AirPlayReceiverController {
    fn default() -> Self {
        Self::new()
    }
}

impl AirPlayReceiverController {
    pub fn new() -> Self {
        let (pcm_tx, _) = broadcast::channel::<LiveChunk>(1024);
        let live_feed = LiveAudioRingFeed::new(44_100, 44_100 * 6 * 3);
        Self {
            running: Arc::new(AtomicBool::new(false)),
            stop_flag: Arc::new(Mutex::new(Arc::new(AtomicBool::new(false)))),
            bound_port: Arc::new(AtomicU16::new(0)),
            output_rate: Arc::new(AtomicU32::new(44100)),
            dsd_rate: Arc::new(AtomicU32::new(0)),
            pcm_bits: Arc::new(AtomicU16::new(24)),
            stream_seq: Arc::new(AtomicU64::new(0)),
            client_gen: Arc::new(AtomicU64::new(0)),
            flush_epoch: Arc::new(AtomicU64::new(0)),
            volume_bypass: Arc::new(AtomicBool::new(false)),
            dsp_config: Arc::new(RwLock::new(AirPlayReceiverDspConfig::default())),
            dsp_gen: Arc::new(AtomicU64::new(0)),
            status: Arc::new(RwLock::new(AirPlayReceiverStatus::default())),
            volume_linear: Arc::new(RwLock::new(1.0)),
            pcm_tx,
            live_feed,
            event_cb: Arc::new(Mutex::new(None)),
        }
    }

    pub fn live_feed(&self) -> Arc<LiveAudioRingFeed> {
        Arc::clone(&self.live_feed)
    }

    pub fn set_event_callback<F>(&self, cb: F)
    where
        F: Fn(AirPlayReceiverEvent) + Send + Sync + 'static,
    {
        if let Ok(mut guard) = self.event_cb.lock() {
            *guard = Some(Arc::new(cb));
        }
    }

    fn emit(&self, ev: AirPlayReceiverEvent) {
        if let Ok(guard) = self.event_cb.lock() {
            if let Some(cb) = guard.as_ref() {
                cb(ev);
            }
        }
    }

    pub fn subscribe_pcm(&self) -> (u32, broadcast::Receiver<LiveChunk>) {
        let rate = self.output_rate.load(Ordering::Relaxed).max(44100);
        (rate, self.pcm_tx.subscribe())
    }

    pub fn pcm_sender(&self) -> broadcast::Sender<LiveChunk> {
        self.pcm_tx.clone()
    }

    pub fn output_rate_atomic(&self) -> Arc<AtomicU32> {
        self.output_rate.clone()
    }

    pub fn dsd_rate_atomic(&self) -> Arc<AtomicU32> {
        self.dsd_rate.clone()
    }

    pub fn pcm_bits_atomic(&self) -> Arc<AtomicU16> {
        self.pcm_bits.clone()
    }

    pub fn status(&self) -> AirPlayReceiverStatus {
        self.status.read().map(|s| s.clone()).unwrap_or_default()
    }

    fn sync_live_feed_for_rate(
        &self,
        eff_rate: u32,
        eff_dsd_rate: u32,
        eff_bits: u16,
        reset_generation: bool,
    ) {
        self.live_feed.set_bits_per_sample(eff_bits);
        if eff_dsd_rate > 0 {
            self.live_feed.close_stream();
        } else {
            let frame_bytes = if eff_bits == 32 { 8usize } else { 6usize };
            let max_bytes = (eff_rate as usize).saturating_mul(frame_bytes).saturating_mul(3);
            if reset_generation {
                self.live_feed.reset_stream(eff_rate, max_bytes);
            } else {
                self.live_feed.clear_for_rate_change(eff_rate, max_bytes);
            }
        }
    }

    pub fn update_dsp_config(&self, cfg: AirPlayReceiverDspConfig) -> AirPlayReceiverStatus {
        let eff_rate = cfg.effective_output_rate();
        let eff_dsd_rate = cfg.effective_dsd_rate();
        let eff_bits = cfg.effective_pcm_bits();
        let dsd_mode = if eff_dsd_rate > 0 {
            cfg.dsd_mode.trim().to_ascii_lowercase()
        } else {
            String::new()
        };
        if let Ok(mut w) = self.dsp_config.write() {
            // Compared as text because the effect settings hold many nested values
            let changed = format!("{:?}", *w) != format!("{cfg:?}");
            *w = cfg;
            if changed {
                self.dsp_gen.fetch_add(1, Ordering::Release);
            }
        }
        let old_rate = self.output_rate.swap(eff_rate, Ordering::Relaxed);
        let old_dsd = self.dsd_rate.swap(eff_dsd_rate, Ordering::Relaxed);
        let old_bits = self.pcm_bits.swap(eff_bits, Ordering::Relaxed);
        self.sync_live_feed_for_rate(
            eff_rate,
            eff_dsd_rate,
            eff_bits,
            old_rate != eff_rate || old_dsd != eff_dsd_rate || old_bits != eff_bits,
        );
        let st = {
            let mut w = self.status.write().unwrap();
            w.output_rate = eff_rate;
            w.dsd_mode = dsd_mode;
            w.dsd_rate = eff_dsd_rate;
            w.clone()
        };
        self.emit(AirPlayReceiverEvent::State { status: st.clone() });
        st
    }

    pub async fn start(&self, friendly_name: Option<String>, dsp_cfg: Option<AirPlayReceiverDspConfig>) -> Result<AirPlayReceiverStatus> {
        if let Some(cfg) = dsp_cfg {
            let eff_rate = cfg.effective_output_rate();
            let eff_dsd_rate = cfg.effective_dsd_rate();
            let eff_bits = cfg.effective_pcm_bits();
            if let Ok(mut w) = self.dsp_config.write() {
                *w = cfg;
            }
            self.output_rate.store(eff_rate, Ordering::Relaxed);
            self.dsd_rate.store(eff_dsd_rate, Ordering::Relaxed);
            self.pcm_bits.store(eff_bits, Ordering::Relaxed);
        }

        if self.running.load(Ordering::SeqCst) {
            return Ok(self.status());
        }

        let name = friendly_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "rooPlayer".to_string());

        // Bind RTSP TCP listener (prefer standard port 5000, fall back to 5002..5020 to avoid macOS built-in conflict)
        let mut listener_opt = None;
        for port in [5000u16, 5002, 5004, 5006, 5008, 5010, 5012, 0] {
            if let Ok(l) = TcpListener::bind(("0.0.0.0", port)).await {
                listener_opt = Some(l);
                break;
            }
        }
        let listener = listener_opt.ok_or_else(|| anyhow!("無法綁定 AirPlay RTSP 連接埠"))?;
        let actual_port = listener.local_addr()?.port();
        let local_ip = detect_lan_ipv4();
        let (eff_rate, eff_dsd_rate, eff_bits, dsd_mode) = self
            .dsp_config
            .read()
            .map(|c| {
                let dr = c.effective_dsd_rate();
                let dm = if dr > 0 { c.dsd_mode.trim().to_ascii_lowercase() } else { String::new() };
                (c.effective_output_rate(), dr, c.effective_pcm_bits(), dm)
            })
            .unwrap_or((44100, 0, 24, String::new()));

        self.bound_port.store(actual_port, Ordering::SeqCst);
        self.output_rate.store(eff_rate, Ordering::SeqCst);
        self.dsd_rate.store(eff_dsd_rate, Ordering::SeqCst);
        self.pcm_bits.store(eff_bits, Ordering::SeqCst);
        self.sync_live_feed_for_rate(eff_rate, eff_dsd_rate, eff_bits, true);
        let feed_ref = Arc::clone(&self.live_feed);
        register_live_reader_factory(
            "/airplay-receiver/live.wav",
            Arc::new(move |pq| Some(Box::new(feed_ref.open_reader(parse_query_rate(pq))))),
        );
        let session_stop = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.stop_flag.lock() {
            let prev = std::mem::replace(&mut *guard, session_stop.clone());
            prev.store(true, Ordering::SeqCst);
        }
        self.running.store(true, Ordering::SeqCst);

        let rsa_loaded = load_raop_rsa_key().is_some();

        let st = {
            let mut w = self.status.write().unwrap();
            w.enabled = true;
            w.running = true;
            w.streaming = false;
            w.friendly_name = name.clone();
            w.port = actual_port;
            w.local_ip = local_ip.to_string();
            w.input_rate = 44100;
            w.output_rate = eff_rate;
            w.dsd_mode = dsd_mode;
            w.dsd_rate = eff_dsd_rate;
            w.rsa_key_loaded = rsa_loaded;
            w.clone()
        };

        // Start pure-Rust mDNS responder
        let mdns_cfg = RaopMdnsConfig {
            hw_addr_hex: "524F4F504C59".to_string(),
            friendly_name: name.clone(),
            host_label: format!("rooplayer-{}", actual_port),
            port: actual_port,
            local_ip,
            rsa_enabled: rsa_loaded,
        };
        let _mdns_handle = spawn_raop_mdns_responder(mdns_cfg, session_stop.clone());

        // Spawn RTSP accept loop
        let ctrl = self.clone();
        let loop_stop = session_stop.clone();
        tokio::spawn(async move {
            tracing::info!("AirPlay 1 (RAOP) Receiver listening on {}:{}", local_ip, actual_port);
            loop {
                if loop_stop.load(Ordering::Relaxed) {
                    break;
                }
                let accept_res = tokio::time::timeout(
                    std::time::Duration::from_millis(400),
                    listener.accept(),
                )
                .await;
                match accept_res {
                    Ok(Ok((stream, peer))) => {
                        let c = ctrl.clone();
                        let s_stop = loop_stop.clone();
                        tokio::spawn(async move {
                            if let Err(e) = handle_rtsp_connection(c, stream, peer, s_stop).await {
                                tracing::info!("AirPlay RTSP session ended ({}): {}", peer, e);
                            }
                        });
                    }
                    Ok(Err(e)) => {
                        tracing::warn!("AirPlay RTSP accept error: {}", e);
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    }
                    Err(_) => {}
                }
            }
            let is_current_session = ctrl
                .stop_flag
                .lock()
                .map(|g| Arc::ptr_eq(&g, &loop_stop))
                .unwrap_or(true);
            if is_current_session {
                ctrl.running.store(false, Ordering::SeqCst);
            }
            tracing::info!("AirPlay 1 (RAOP) Receiver RTSP loop exited");
        });

        self.emit(AirPlayReceiverEvent::State { status: st.clone() });
        Ok(st)
    }

    pub fn stop(&self) -> AirPlayReceiverStatus {
        if let Ok(guard) = self.stop_flag.lock() {
            guard.store(true, Ordering::SeqCst);
        }
        self.client_gen.fetch_add(1, Ordering::SeqCst);
        self.flush_epoch.fetch_add(1, Ordering::SeqCst);
        unregister_live_reader_factory("/airplay-receiver/live.wav");
        self.live_feed.close_stream();
        self.running.store(false, Ordering::SeqCst);
        let st = {
            let mut w = self.status.write().unwrap();
            w.enabled = false;
            w.running = false;
            w.streaming = false;
            w.client_name.clear();
            w.title.clear();
            w.artist.clear();
            w.album.clear();
            w.clone()
        };
        self.emit(AirPlayReceiverEvent::State { status: st.clone() });
        st
    }

    /// Disconnect the active AirPlay sender while keeping the RTSP server and mDNS responder alive.
    pub fn disconnect_client(&self) -> AirPlayReceiverStatus {
        self.client_gen.fetch_add(1, Ordering::SeqCst);
        self.flush_epoch.fetch_add(1, Ordering::SeqCst);
        self.live_feed.close_stream();
        let st = {
            let mut w = self.status.write().unwrap();
            w.streaming = false;
            w.client_name.clear();
            w.title.clear();
            w.artist.clear();
            w.album.clear();
            w.clone()
        };
        self.emit(AirPlayReceiverEvent::State { status: st.clone() });
        st
    }

    /// Toggle whether software volume scaling is bypassed (enabled when forwarding to DLNA hardware volume).
    pub fn set_volume_bypass(&self, bypass: bool) {
        self.volume_bypass.store(bypass, Ordering::SeqCst);
    }
}

async fn handle_rtsp_connection(
    ctrl: AirPlayReceiverController,
    stream: TcpStream,
    peer: SocketAddr,
    session_stop: Arc<AtomicBool>,
) -> Result<()> {
    let local_ip = match stream.local_addr()?.ip() {
        IpAddr::V4(v4) => v4,
        _ => detect_lan_ipv4(),
    };
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let rsa_key = load_raop_rsa_key();

    let mut session = RaopSessionParams::default();
    let mut rtp_stop: Option<Arc<AtomicBool>> = None;
    let mut audio_port: u16 = 0;
    let mut control_port: u16 = 0;
    let mut timing_port: u16 = 0;
    let my_gen = ctrl.client_gen.load(Ordering::SeqCst);

    loop {
        if session_stop.load(Ordering::Relaxed) || ctrl.client_gen.load(Ordering::Relaxed) != my_gen {
            break;
        }
        let mut req_line = String::new();
        let n = loop {
            if session_stop.load(Ordering::Relaxed) || ctrl.client_gen.load(Ordering::Relaxed) != my_gen {
                break 0;
            }
            match tokio::time::timeout(
                std::time::Duration::from_millis(300),
                reader.read_line(&mut req_line),
            )
            .await
            {
                Ok(res) => break res?,
                Err(_) => continue,
            }
        };
        if n == 0 {
            break;
        }
        let req_line = req_line.trim();
        if req_line.is_empty() {
            continue;
        }
        let mut parts = req_line.split_whitespace();
        let method = parts.next().unwrap_or("").to_ascii_uppercase();
        if matches!(
            method.as_str(),
            // Not OPTIONS, which a phone sends every few seconds to keep the connection
            "ANNOUNCE" | "SETUP" | "RECORD" | "TEARDOWN" | "FLUSH"
        ) {
            tracing::info!("AirPlay RTSP <- {} from {}", method, peer);
        }

        let mut headers: HashMap<String, String> = HashMap::new();
        loop {
            let mut hline = String::new();
            let hn = reader.read_line(&mut hline).await?;
            if hn == 0 || hline == "\r\n" || hline == "\n" {
                break;
            }
            if let Some((k, v)) = hline.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }

        let content_len = headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; content_len.min(8 * 1024 * 1024)];
        if !body.is_empty() {
            reader.read_exact(&mut body).await?;
        }

        let cseq = headers.get("cseq").cloned().unwrap_or_else(|| "1".to_string());
        if let Some(ua) = headers.get("x-apple-client-name").or_else(|| headers.get("user-agent")) {
            if session.client_name.is_empty() {
                session.client_name = ua.clone();
            }
        }

        let mut extra_headers = String::new();
        let mut resp_body = Vec::new();

        match method.as_str() {
            "OPTIONS" => {
                extra_headers.push_str(
                    "Public: ANNOUNCE, SETUP, RECORD, PAUSE, FLUSH, TEARDOWN, OPTIONS, GET_PARAMETER, SET_PARAMETER\r\n",
                );
                if let Some(challenge_b64) = headers.get("apple-challenge") {
                    if let Some(key) = rsa_key.as_ref() {
                        match decode_b64_flexible(challenge_b64) {
                            Ok(challenge) => {
                                let mut msg = Vec::with_capacity(64);
                                msg.extend_from_slice(&challenge);
                                msg.extend_from_slice(&local_ip.octets());
                                msg.extend_from_slice(&[0x52, 0x4F, 0x4F, 0x50, 0x4C, 0x59]);
                                if msg.len() < 32 {
                                    msg.resize(32, 0);
                                }
                                if let Ok(sig) = key.sign(Pkcs1v15Sign::new_unprefixed(), &msg) {
                                    let encoded = B64_NO_PAD.encode(sig);
                                    extra_headers.push_str(&format!("Apple-Response: {}\r\n", encoded));
                                    tracing::info!("AirPlay RTSP -> sent Apple-Response");
                                }
                            }
                            Err(e) => {
                                tracing::warn!("AirPlay Apple-Challenge Base64 decode failed: {}", e);
                            }
                        }
                    } else {
                        tracing::warn!(
                            "AirPlay client sent Apple-Challenge but no raop_airport.key was loaded; iOS/iPadOS may reject connection"
                        );
                    }
                }
            }
            "ANNOUNCE" => {
                let sdp = String::from_utf8_lossy(&body);
                for line in sdp.lines() {
                    let l = line.trim();
                    if let Some(rest) = l.strip_prefix("a=rtpmap:") {
                        if rest.to_ascii_lowercase().contains("applelossless") {
                            session.is_alac = true;
                        }
                    } else if let Some(rest) = l.strip_prefix("a=fmtp:") {
                        if let Some(cookie) = build_alac_magic_cookie_from_fmtp(rest) {
                            session.alac_cookie = Some(cookie);
                            session.is_alac = true;
                        }
                    } else if let Some(rest) = l.strip_prefix("a=rsaaeskey:") {
                        if let Some(key) = rsa_key.as_ref() {
                            match decode_b64_flexible(rest) {
                                Ok(enc) => match key.decrypt(Oaep::new::<Sha1>(), &enc) {
                                    Ok(dec) if dec.len() == 16 => {
                                        let mut k = [0u8; 16];
                                        k.copy_from_slice(&dec);
                                        session.aes_key = Some(k);
                                        tracing::info!("AirPlay ANNOUNCE: decrypted AES-128 key via RSA");
                                    }
                                    Ok(dec) => {
                                        tracing::warn!("AirPlay a=rsaaeskey decrypted unexpected length {}", dec.len());
                                    }
                                    Err(e) => {
                                        tracing::warn!("AirPlay a=rsaaeskey RSA decrypt failed: {}", e);
                                    }
                                },
                                Err(e) => {
                                    tracing::warn!("AirPlay a=rsaaeskey Base64 decode failed: {}", e);
                                }
                            }
                        } else {
                            tracing::warn!(
                                "AirPlay client sent a=rsaaeskey in ANNOUNCE but no raop_airport.key is loaded"
                            );
                        }
                    } else if let Some(rest) = l.strip_prefix("a=aesiv:") {
                        if let Ok(iv_bytes) = decode_b64_flexible(rest) {
                            if iv_bytes.len() == 16 {
                                let mut iv = [0u8; 16];
                                iv.copy_from_slice(&iv_bytes);
                                session.aes_iv = Some(iv);
                            }
                        }
                    }
                }
            }
            "SETUP" => {
                if let Some(prev) = rtp_stop.take() {
                    prev.store(true, Ordering::SeqCst);
                }
                let audio_sock = UdpSocket::bind("0.0.0.0:0").await?;
                let _ = socket2::SockRef::from(&audio_sock).set_recv_buffer_size(512 * 1024);
                let ctrl_sock = UdpSocket::bind("0.0.0.0:0").await?;
                let time_sock = UdpSocket::bind("0.0.0.0:0").await?;
                audio_port = audio_sock.local_addr()?.port();
                control_port = ctrl_sock.local_addr()?.port();
                timing_port = time_sock.local_addr()?.port();

                let stop_tok = Arc::new(AtomicBool::new(false));
                rtp_stop = Some(stop_tok.clone());

                let c_audio = ctrl.clone();
                let sess_clone = session.clone();
                let sess_stop_audio = session_stop.clone();
                tokio::spawn(async move {
                    run_rtp_audio_loop(c_audio, audio_sock, sess_clone, stop_tok, sess_stop_audio, my_gen).await;
                });

                // Keep timing/control sockets alive and answer NTP timing requests
                let stop_time = rtp_stop.clone().unwrap();
                tokio::spawn(async move {
                    run_timing_loop(time_sock, stop_time).await;
                });
                let stop_ctrl = rtp_stop.clone().unwrap();
                tokio::spawn(async move {
                    let mut b = [0u8; 512];
                    while !stop_ctrl.load(Ordering::Relaxed) {
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_millis(300),
                            ctrl_sock.recv_from(&mut b),
                        )
                        .await;
                    }
                });

                extra_headers.push_str(&format!(
                    "Transport: RTP/AVP/UDP;unicast;interleaved=0-1;mode=record;control_port={};timing_port={};server_port={}\r\n",
                    control_port, timing_port, audio_port
                ));
                extra_headers.push_str("Session: 1\r\n");
                extra_headers.push_str("Audio-Jack-Status: connected; type=analog\r\n");
            }
            "RECORD" => {
                let sid = ctrl.stream_seq.fetch_add(1, Ordering::SeqCst) + 1;
                let (eff_rate, eff_dsd_rate, eff_bits, dsd_mode) = ctrl
                    .dsp_config
                    .read()
                    .map(|c| {
                        let dr = c.effective_dsd_rate();
                        let dm = if dr > 0 { c.dsd_mode.trim().to_ascii_lowercase() } else { String::new() };
                        (c.effective_output_rate(), dr, c.effective_pcm_bits(), dm)
                    })
                    .unwrap_or((44100, 0, 24, String::new()));
                ctrl.output_rate.store(eff_rate, Ordering::Relaxed);
                ctrl.dsd_rate.store(eff_dsd_rate, Ordering::Relaxed);
                ctrl.pcm_bits.store(eff_bits, Ordering::Relaxed);
                ctrl.flush_epoch.fetch_add(1, Ordering::SeqCst);
                ctrl.sync_live_feed_for_rate(eff_rate, eff_dsd_rate, eff_bits, true);
                let st = {
                    let mut w = ctrl.status.write().unwrap();
                    w.streaming = true;
                    w.stream_id = sid;
                    w.input_rate = 44100;
                    w.output_rate = eff_rate;
                    w.dsd_mode = dsd_mode;
                    w.dsd_rate = eff_dsd_rate;
                    w.codec = if session.is_alac { "ALAC".to_string() } else { "LPCM".to_string() };
                    w.client_name = if session.client_name.is_empty() {
                        peer.ip().to_string()
                    } else {
                        session.client_name.clone()
                    };
                    w.clone()
                };
                ctrl.emit(AirPlayReceiverEvent::State { status: st });
                extra_headers.push_str("Audio-Latency: 11025\r\n");
            }
            "SET_PARAMETER" => {
                let ctype = headers
                    .get("content-type")
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                if ctype.starts_with("text/parameters") {
                    let text = String::from_utf8_lossy(&body);
                    for line in text.lines() {
                        if let Some(vol_str) = line.trim().strip_prefix("volume:") {
                            if let Ok(db) = vol_str.trim().parse::<f64>() {
                                let lin = airplay_volume_db_to_linear(db);
                                if let Ok(mut vw) = ctrl.volume_linear.write() {
                                    *vw = lin;
                                }
                                if let Ok(mut sw) = ctrl.status.write() {
                                    sw.volume_db = db;
                                }
                                ctrl.emit(AirPlayReceiverEvent::Volume {
                                    volume_db: db,
                                    linear: lin,
                                });
                            }
                        }
                    }
                } else if ctype.starts_with("application/x-dmap-tagged") {
                    let (t, a, al) = parse_dmap_metadata(&body);
                    let (title, artist, album) = {
                        let mut sw = ctrl.status.write().unwrap();
                        if let Some(v) = t {
                            sw.title = v;
                        }
                        if let Some(v) = a {
                            sw.artist = v;
                        }
                        if let Some(v) = al {
                            sw.album = v;
                        }
                        (sw.title.clone(), sw.artist.clone(), sw.album.clone())
                    };
                    ctrl.emit(AirPlayReceiverEvent::Metadata { title, artist, album });
                } else if ctype.starts_with("image/jpeg") || ctype.starts_with("image/png") {
                    let mime = if ctype.starts_with("image/png") {
                        "image/png"
                    } else {
                        "image/jpeg"
                    };
                    let data_url = format!("data:{};base64,{}", mime, B64.encode(&body));
                    ctrl.emit(AirPlayReceiverEvent::Artwork { data_url });
                }
            }
            "GET_PARAMETER" => {
                let cur_db = ctrl.status.read().map(|s| s.volume_db).unwrap_or(0.0);
                resp_body = format!("volume: {:.6}\r\n", cur_db).into_bytes();
                extra_headers.push_str("Content-Type: text/parameters\r\n");
            }
            "FLUSH" => {
                // Client seeks or skips track; discard queued packets and stale buffered audio
                ctrl.flush_epoch.fetch_add(1, Ordering::SeqCst);
                let eff_rate = ctrl.output_rate.load(Ordering::Relaxed).max(44100);
                let eff_dsd_rate = ctrl.dsd_rate.load(Ordering::Relaxed);
                let eff_bits = ctrl.pcm_bits.load(Ordering::Relaxed);
                ctrl.sync_live_feed_for_rate(eff_rate, eff_dsd_rate, eff_bits, false);
            }
            "TEARDOWN" => {
                if let Some(prev) = rtp_stop.take() {
                    prev.store(true, Ordering::SeqCst);
                }
                let st = {
                    let mut w = ctrl.status.write().unwrap();
                    w.streaming = false;
                    w.client_name.clear();
                    w.clone()
                };
                ctrl.emit(AirPlayReceiverEvent::State { status: st });
                let resp = format!(
                    "RTSP/1.0 200 OK\r\nCSeq: {}\r\nServer: AirTunes/130.14\r\nConnection: close\r\n\r\n",
                    cseq
                );
                let _ = write_half.write_all(resp.as_bytes()).await;
                break;
            }
            _ => {}
        }

        let mut resp = format!(
            "RTSP/1.0 200 OK\r\nCSeq: {}\r\nServer: AirTunes/130.14\r\n{}",
            cseq, extra_headers
        );
        if !resp_body.is_empty() {
            resp.push_str(&format!("Content-Length: {}\r\n", resp_body.len()));
        }
        resp.push_str("\r\n");
        write_half.write_all(resp.as_bytes()).await?;
        if !resp_body.is_empty() {
            write_half.write_all(&resp_body).await?;
        }
    }

    if let Some(prev) = rtp_stop.take() {
        prev.store(true, Ordering::SeqCst);
    }
    let st = if ctrl.client_gen.load(Ordering::Relaxed) == my_gen {
        let mut w = ctrl.status.write().unwrap();
        if w.streaming {
            w.streaming = false;
            w.client_name.clear();
            Some(w.clone())
        } else {
            None
        }
    } else {
        None
    };
    if let Some(s) = st {
        ctrl.emit(AirPlayReceiverEvent::State { status: s });
    }
    let _ = (audio_port, control_port, timing_port);
    Ok(())
}

async fn run_timing_loop(sock: UdpSocket, stop: Arc<AtomicBool>) {
    let mut buf = [0u8; 64];
    while !stop.load(Ordering::Relaxed) {
        let res = tokio::time::timeout(std::time::Duration::from_millis(300), sock.recv_from(&mut buf)).await;
        if let Ok(Ok((len, src))) = res {
            if len >= 32 && (buf[1] & 0x7F) == 0x52 {
                let mut reply = [0u8; 32];
                reply[0] = 0x80;
                reply[1] = 0xD3; // Timing response
                reply[2..4].copy_from_slice(&buf[2..4]);
                reply[8..16].copy_from_slice(&buf[24..32]);
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                let ntp_sec = (now.as_secs() + 2_208_988_800) as u32;
                let ntp_frac = ((now.subsec_nanos() as u64) << 32) / 1_000_000_000;
                reply[16..20].copy_from_slice(&ntp_sec.to_be_bytes());
                reply[20..24].copy_from_slice(&(ntp_frac as u32).to_be_bytes());
                reply[24..28].copy_from_slice(&ntp_sec.to_be_bytes());
                reply[28..32].copy_from_slice(&(ntp_frac as u32).to_be_bytes());
                let _ = sock.send_to(&reply, src).await;
            }
        }
    }
}

/// Exponential per-sample gain smoother (~15 ms time constant) to prevent zipper noise / clicks on volume changes.
struct GainSmoother {
    current: f64,
    coeff: f64,
}

impl GainSmoother {
    fn new(initial: f64, sample_rate: f64, tau_secs: f64) -> Self {
        let tau = tau_secs.max(0.001);
        let fs = sample_rate.max(8000.0);
        let coeff = (-1.0 / (tau * fs)).exp();
        Self {
            current: initial,
            coeff,
        }
    }

    fn reset(&mut self, value: f64) {
        self.current = value;
    }

    fn apply_in_place(&mut self, left: &mut [f64], right: &mut [f64], target: f64) {
        let n = left.len().min(right.len());
        if n == 0 {
            return;
        }
        let target = if target.is_finite() { target.clamp(0.0, 2.0) } else { 1.0 };
        if (self.current - target).abs() <= 1e-7 {
            self.current = target;
            if (target - 1.0).abs() <= 1e-9 {
                return;
            }
            for i in 0..n {
                left[i] *= target;
                right[i] *= target;
            }
            return;
        }
        let one_minus = 1.0 - self.coeff;
        for i in 0..n {
            self.current += one_minus * (target - self.current);
            left[i] *= self.current;
            right[i] *= self.current;
        }
        if (self.current - target).abs() <= 1e-7 {
            self.current = target;
        }
    }
}

/// Apply a short raised-cosine crossfade (~3 ms @ 44.1 kHz) after a jitter-buffer packet skip
/// so lost RTP frames bridge smoothly from `(prev_l, prev_r)` without an audible step click.
fn apply_plc_crossfade(
    left: &mut [f64],
    right: &mut [f64],
    prev_l: f64,
    prev_r: f64,
    fade_samples: usize,
) {
    let k = fade_samples.min(left.len()).min(right.len());
    if k == 0 {
        return;
    }
    let denom = k as f64;
    for i in 0..k {
        let alpha = 0.5 * (1.0 - (std::f64::consts::PI * ((i + 1) as f64) / denom).cos());
        let w_prev = 1.0 - alpha;
        left[i] = prev_l * w_prev + left[i] * alpha;
        right[i] = prev_r * w_prev + right[i] * alpha;
    }
}

const JITTER_PREBUFFER_PKTS: usize = 28; // ~224ms at 352 frames / 44.1kHz
const JITTER_PREBUFFER_MAX_WAIT: Duration = Duration::from_millis(320);
const JITTER_GAP_WAIT: Duration = Duration::from_millis(35);
const JITTER_MAX_AHEAD_PKTS: usize = 6;
const JITTER_MAX_QUEUE_PKTS: usize = 160;

/// Sequence-ordered RTP jitter buffer with wrap-around safe `u16` ordering and bounded gap skipping.
struct RtpJitterBuffer {
    packets: BTreeMap<i64, Vec<u8>>,
    ref_seq: Option<u16>,
    ref_ext: i64,
    next_play_ext: Option<i64>,
    prebuffer_pkts: usize,
    prebuffering: bool,
    prebuffer_started: Option<Instant>,
    gap_wait_since: Option<Instant>,
}

impl RtpJitterBuffer {
    fn new(prebuffer_pkts: usize) -> Self {
        Self {
            packets: BTreeMap::new(),
            ref_seq: None,
            ref_ext: 0,
            next_play_ext: None,
            prebuffer_pkts: prebuffer_pkts.max(1),
            prebuffering: true,
            prebuffer_started: None,
            gap_wait_since: None,
        }
    }

    fn unwrap_seq(&mut self, seq: u16) -> i64 {
        match self.ref_seq {
            None => {
                self.ref_seq = Some(seq);
                self.ref_ext = seq as i64;
                self.ref_ext
            }
            Some(prev) => {
                let delta = seq.wrapping_sub(prev) as i16 as i64;
                let ext = self.ref_ext + delta;
                if delta > 0 {
                    self.ref_seq = Some(seq);
                    self.ref_ext = ext;
                }
                ext
            }
        }
    }

    fn clear_into(&mut self, free_bufs: &mut Vec<Vec<u8>>) {
        while let Some((_, buf)) = self.packets.pop_first() {
            if free_bufs.len() < 64 {
                free_bufs.push(buf);
            }
        }
        self.ref_seq = None;
        self.ref_ext = 0;
        self.next_play_ext = None;
        self.prebuffering = true;
        self.prebuffer_started = None;
        self.gap_wait_since = None;
    }

    fn push_at(&mut self, seq: u16, payload: Vec<u8>, now: Instant, free_bufs: &mut Vec<Vec<u8>>) {
        let ext = self.unwrap_seq(seq);
        if let Some(next) = self.next_play_ext {
            if ext < next {
                if free_bufs.len() < 64 {
                    free_bufs.push(payload);
                }
                return;
            }
        }
        if self.packets.is_empty() && self.prebuffering && self.prebuffer_started.is_none() {
            self.prebuffer_started = Some(now);
        }
        if let Some(old) = self.packets.insert(ext, payload) {
            if free_bufs.len() < 64 {
                free_bufs.push(old);
            }
        }
        while self.packets.len() > JITTER_MAX_QUEUE_PKTS {
            if let Some((evicted_ext, buf)) = self.packets.pop_first() {
                if self.next_play_ext.map(|n| n <= evicted_ext).unwrap_or(false) {
                    self.next_play_ext = Some(evicted_ext + 1);
                }
                if free_bufs.len() < 64 {
                    free_bufs.push(buf);
                }
            }
        }
    }

    #[cfg(test)]
    fn pop_ready_batch_at(
        &mut self,
        max_batch: usize,
        now: Instant,
        out: &mut Vec<Vec<u8>>,
    ) {
        let _ = self.pop_ready_batch_with_gap_at(max_batch, now, out);
    }

    fn pop_ready_batch_with_gap_at(
        &mut self,
        max_batch: usize,
        now: Instant,
        out: &mut Vec<Vec<u8>>,
    ) -> usize {
        if self.packets.is_empty() {
            self.gap_wait_since = None;
            return 0;
        }

        if self.prebuffering {
            let started = *self.prebuffer_started.get_or_insert(now);
            let wait_elapsed = now.saturating_duration_since(started);
            if self.packets.len() < self.prebuffer_pkts && wait_elapsed < JITTER_PREBUFFER_MAX_WAIT {
                return 0;
            }
            self.prebuffering = false;
            self.next_play_ext = self.packets.keys().next().copied();
        }

        let mut skipped_pkts = 0usize;
        while out.len() < max_batch {
            let Some(expect) = self.next_play_ext else {
                break;
            };
            if let Some(pkt) = self.packets.remove(&expect) {
                self.next_play_ext = Some(expect + 1);
                self.gap_wait_since = None;
                out.push(pkt);
                continue;
            }
            let Some(&first_avail) = self.packets.keys().next() else {
                self.gap_wait_since = None;
                break;
            };
            if first_avail < expect {
                let _ = self.packets.remove(&first_avail);
                continue;
            }
            let gap_started = *self.gap_wait_since.get_or_insert(now);
            let ahead = self.packets.len();
            if ahead >= JITTER_MAX_AHEAD_PKTS
                || now.saturating_duration_since(gap_started) >= JITTER_GAP_WAIT
                || (first_avail - expect) > 40
            {
                skipped_pkts = skipped_pkts.saturating_add((first_avail - expect).max(0) as usize);
                self.next_play_ext = Some(first_avail);
                self.gap_wait_since = None;
            } else {
                break;
            }
        }
        skipped_pkts
    }
}

struct SharedJitterState {
    queue: RtpJitterBuffer,
    seen_flush_epoch: u64,
    free_bufs: Vec<Vec<u8>>,
    closed: bool,
}

async fn run_rtp_audio_loop(
    ctrl: AirPlayReceiverController,
    sock: UdpSocket,
    session: RaopSessionParams,
    stop: Arc<AtomicBool>,
    session_stop: Arc<AtomicBool>,
    my_gen: u64,
) {
    let init_epoch = ctrl.flush_epoch.load(Ordering::Acquire);
    let shared_jitter = Arc::new((
        Mutex::new(SharedJitterState {
            queue: RtpJitterBuffer::new(JITTER_PREBUFFER_PKTS),
            seen_flush_epoch: init_epoch,
            free_bufs: Vec::with_capacity(32),
            closed: false,
        }),
        Condvar::new(),
    ));

    let worker_handle = std::thread::Builder::new()
        .name("airplay-dsp".to_string())
        .spawn({
            let ctrl_w = ctrl.clone();
            let sess_w = session.clone();
            let stop_w = stop.clone();
            let sess_stop_w = session_stop.clone();
            let jitter_w = Arc::clone(&shared_jitter);
            move || {
                run_rtp_dsp_worker(ctrl_w, sess_w, stop_w, sess_stop_w, my_gen, jitter_w);
            }
        })
        .ok();

    let mut pkt_buf = vec![0u8; 4096];
    let (lock, cvar) = &*shared_jitter;

    while !stop.load(Ordering::Relaxed)
        && !session_stop.load(Ordering::Relaxed)
        && ctrl.client_gen.load(Ordering::Relaxed) == my_gen
    {
        let recv = tokio::time::timeout(
            Duration::from_millis(120),
            sock.recv_from(&mut pkt_buf),
        )
        .await;

        let cur_epoch = ctrl.flush_epoch.load(Ordering::Acquire);
        match recv {
            Ok(Ok((len, _))) => {
                if len <= 12 {
                    continue;
                }
                let payload_type = pkt_buf[1] & 0x7F;
                if payload_type != 0x60 && payload_type != 0x56 {
                    continue;
                }
                let payload_offset = if payload_type == 0x56 { 16 } else { 12 };
                if len <= payload_offset {
                    continue;
                }
                let seq = u16::from_be_bytes([pkt_buf[2], pkt_buf[3]]);
                let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                if cur_epoch != state.seen_flush_epoch {
                    let mut recycled = std::mem::take(&mut state.free_bufs);
                    state.queue.clear_into(&mut recycled);
                    state.free_bufs = recycled;
                    state.seen_flush_epoch = cur_epoch;
                }
                let mut buf = state
                    .free_bufs
                    .pop()
                    .unwrap_or_else(|| Vec::with_capacity(1600));
                buf.clear();
                buf.extend_from_slice(&pkt_buf[payload_offset..len]);
                let mut recycled = std::mem::take(&mut state.free_bufs);
                state
                    .queue
                    .push_at(seq, buf, Instant::now(), &mut recycled);
                state.free_bufs = recycled;
                cvar.notify_one();
            }
            Ok(Err(_)) => continue,
            Err(_) => {
                let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                if cur_epoch != state.seen_flush_epoch {
                    let mut recycled = std::mem::take(&mut state.free_bufs);
                    state.queue.clear_into(&mut recycled);
                    state.free_bufs = recycled;
                    state.seen_flush_epoch = cur_epoch;
                    cvar.notify_one();
                } else if !state.queue.packets.is_empty() {
                    // Poke DSP worker if prebuffer max-wait elapsed during tail packets
                    cvar.notify_one();
                }
            }
        }
    }

    {
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        cvar.notify_all();
    }
    if let Some(h) = worker_handle {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = h.join();
        })
        .await;
    }
}

fn decrypt_and_decode_packet(
    payload: &mut [u8],
    session: &RaopSessionParams,
    decoder: &mut Option<Box<dyn Decoder>>,
    left_f64: &mut Vec<f64>,
    right_f64: &mut Vec<f64>,
) {
    // AES-128-CBC decrypt full 16-byte blocks; trailing < 16 bytes stay plaintext per RAOP spec
    if let (Some(key), Some(iv)) = (session.aes_key, session.aes_iv) {
        let full_len = payload.len() & !15;
        if full_len > 0 {
            let mut decryptor = Aes128CbcDec::new(&key.into(), &iv.into());
            for chunk in payload[..full_len].chunks_exact_mut(16) {
                decryptor.decrypt_block_mut(chunk.into());
            }
        }
    }

    if let Some(dec) = decoder.as_mut() {
        let packet = Packet::new_from_slice(0, 0, 0, payload);
        if let Ok(decoded) = dec.decode(&packet) {
            extract_stereo_f64(&decoded, left_f64, right_f64);
        }
    } else {
        for frame in payload.chunks_exact(4) {
            let l = i16::from_be_bytes([frame[0], frame[1]]) as f64 / 32768.0;
            let r = i16::from_be_bytes([frame[2], frame[3]]) as f64 / 32768.0;
            left_f64.push(l);
            right_f64.push(r);
        }
    }
}

fn run_rtp_dsp_worker(
    ctrl: AirPlayReceiverController,
    session: RaopSessionParams,
    stop: Arc<AtomicBool>,
    session_stop: Arc<AtomicBool>,
    my_gen: u64,
    shared_jitter: Arc<(Mutex<SharedJitterState>, Condvar)>,
) {
    roo_dsp::set_macos_dsp_thread_qos();
    let _timer_guard = crate::raop::RaopTimerGuard::enter_1ms();

    let mut decoder: Option<Box<dyn Decoder>> = if session.is_alac {
        if let Some(cookie) = session.alac_cookie.as_ref() {
            let mut params = CodecParameters::new();
            params
                .for_codec(CODEC_TYPE_ALAC)
                .with_sample_rate(44100)
                .with_extra_data(cookie.clone().into_boxed_slice());
            symphonia::default::get_codecs()
                .make(&params, &DecoderOptions::default())
                .ok()
        } else {
            None
        }
    } else {
        None
    };

    let mut active_gen = ctrl.dsp_gen.load(Ordering::Acquire);
    let init_cfg = ctrl.dsp_config.read().map(|c| c.clone()).unwrap_or_default();
    let mut dsp = RealtimeAirPlayDsp::new(&init_cfg);
    let mut active_out_rate = dsp.output_rate();
    let mut active_dsd_rate = dsp.dsd_rate();
    let mut active_pcm_bits = dsp.pcm_bits();

    let mut batch: Vec<Vec<u8>> = Vec::with_capacity(4);
    let mut left_f64: Vec<f64> = Vec::with_capacity(2048);
    let mut right_f64: Vec<f64> = Vec::with_capacity(2048);
    let mut out_buf: Vec<u8> = Vec::with_capacity(65_536);

    let mut last_packet_at = Instant::now();
    let mut last_keepalive_at = Instant::now();
    let mut last_drift_update = Instant::now();
    let mut drift_integral_ppm = 0.0f64;
    let mut last_applied_ppm = 0.0f64;
    let mut seen_flush_epoch = ctrl.flush_epoch.load(Ordering::Acquire);
    let init_vol = if ctrl.volume_bypass.load(Ordering::Relaxed) {
        1.0
    } else {
        ctrl.volume_linear.read().map(|v| *v).unwrap_or(1.0)
    };
    let mut gain_smoother = GainSmoother::new(init_vol, 44_100.0, 0.015);
    let mut prev_tail_l = 0.0f64;
    let mut prev_tail_r = 0.0f64;

    let (lock, cvar) = &*shared_jitter;

    loop {
        if stop.load(Ordering::Relaxed)
            || session_stop.load(Ordering::Relaxed)
            || ctrl.client_gen.load(Ordering::Relaxed) != my_gen
        {
            break;
        }

        let cur_flush_epoch = ctrl.flush_epoch.load(Ordering::Acquire);
        batch.clear();
        let mut skipped_pkts = 0usize;
        {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            if cur_flush_epoch != seen_flush_epoch {
                seen_flush_epoch = cur_flush_epoch;
                if state.seen_flush_epoch != cur_flush_epoch {
                    let mut recycled = std::mem::take(&mut state.free_bufs);
                    state.queue.clear_into(&mut recycled);
                    state.free_bufs = recycled;
                    state.seen_flush_epoch = cur_flush_epoch;
                }
                dsp.reset();
                drift_integral_ppm = 0.0;
                last_applied_ppm = 0.0;
                prev_tail_l = 0.0;
                prev_tail_r = 0.0;
                let reset_vol = if ctrl.volume_bypass.load(Ordering::Relaxed) {
                    1.0
                } else {
                    ctrl.volume_linear.read().map(|v| *v).unwrap_or(1.0)
                };
                gain_smoother.reset(reset_vol);
            }

            if !state.closed {
                skipped_pkts += state
                    .queue
                    .pop_ready_batch_with_gap_at(4, Instant::now(), &mut batch);
                if batch.is_empty() {
                    let wait_ms = if state.queue.gap_wait_since.is_some() {
                        10
                    } else {
                        25
                    };
                    let (next_state, _) = cvar
                        .wait_timeout(state, Duration::from_millis(wait_ms))
                        .unwrap_or_else(|e| e.into_inner());
                    state = next_state;
                    if state.closed {
                        break;
                    }
                    skipped_pkts += state
                        .queue
                        .pop_ready_batch_with_gap_at(4, Instant::now(), &mut batch);
                }
            } else {
                break;
            }
        }

        // Rebuild upsampler/modulator live if user changes target rate, DSD mode, or bit depth in settings
        let desired_rate = ctrl.output_rate.load(Ordering::Relaxed);
        let desired_dsd = ctrl.dsd_rate.load(Ordering::Relaxed);
        let desired_bits = ctrl.pcm_bits.load(Ordering::Relaxed);
        let desired_gen = ctrl.dsp_gen.load(Ordering::Acquire);
        if desired_rate != active_out_rate
            || desired_dsd != active_dsd_rate
            || desired_bits != active_pcm_bits
            || desired_gen != active_gen
        {
            if let Ok(cfg) = ctrl.dsp_config.read() {
                active_gen = desired_gen;
                let continued = dsp.switch_to(RealtimeAirPlayDsp::new(&cfg));
                active_out_rate = dsp.output_rate();
                active_dsd_rate = dsp.dsd_rate();
                active_pcm_bits = dsp.pcm_bits();
                if !continued {
                    drift_integral_ppm = 0.0;
                    last_applied_ppm = 0.0;
                }
            }
        }

        if batch.is_empty() {
            // Keep external HTTP/DLNA renderers alive with silence frames when sender pauses (`FLUSH`)
            if last_packet_at.elapsed() >= Duration::from_millis(240)
                && last_keepalive_at.elapsed() >= Duration::from_millis(200)
                && ctrl.pcm_tx.receiver_count() > 0
            {
                let is_streaming = ctrl.status.read().map(|s| s.streaming).unwrap_or(false);
                if is_streaming && ctrl.client_gen.load(Ordering::Relaxed) == my_gen {
                    last_keepalive_at = Instant::now();
                    let format = LiveFormat { rate: active_out_rate, dsd_rate: active_dsd_rate, bits: active_pcm_bits };
                    if active_dsd_rate > 0 {
                        let _ = ctrl.pcm_tx.send(LiveChunk { format, data: vec![0x69u8; 8192] });
                    } else {
                        let frame_bytes = if active_pcm_bits == 32 { 8usize } else { 6usize };
                        let silence_bytes = ((active_out_rate as usize) / 10).max(441) * frame_bytes;
                        let _ = ctrl.pcm_tx.send(LiveChunk { format, data: vec![0u8; silence_bytes] });
                    }
                }
            }
            continue;
        }

        last_packet_at = Instant::now();
        left_f64.clear();
        right_f64.clear();
        for pkt in batch.iter_mut() {
            decrypt_and_decode_packet(pkt, &session, &mut decoder, &mut left_f64, &mut right_f64);
        }

        // Return consumed packet buffers to recycle pool
        {
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            for mut pkt in batch.drain(..) {
                pkt.clear();
                if state.free_bufs.len() < 64 {
                    state.free_bufs.push(pkt);
                }
            }
        }

        if left_f64.is_empty() {
            continue;
        }

        if skipped_pkts > 0 {
            apply_plc_crossfade(&mut left_f64, &mut right_f64, prev_tail_l, prev_tail_r, 132);
        }
        if let (Some(&tl), Some(&tr)) = (left_f64.last(), right_f64.last()) {
            prev_tail_l = tl;
            prev_tail_r = tr;
        }

        // Closed-loop ASRC clock-drift compensation using direct WASAPI consumer buffer telemetry
        if active_dsd_rate == 0 && last_drift_update.elapsed() >= Duration::from_millis(120) {
            last_drift_update = Instant::now();
            let next_ppm = if let Some(buf_ms) = ctrl.live_feed.consumer_buffer_ms() {
                const TARGET_MS: f64 = 400.0;
                let err_ms = buf_ms as f64 - TARGET_MS;
                if err_ms.abs() <= 120.0 {
                    drift_integral_ppm
                } else {
                    drift_integral_ppm =
                        (drift_integral_ppm + err_ms * 0.08).clamp(-600.0, 600.0);
                    let p_ppm = (err_ms * 0.6).clamp(-400.0, 400.0);
                    (drift_integral_ppm + p_ppm).clamp(-800.0, 800.0)
                }
            } else {
                drift_integral_ppm = 0.0;
                0.0
            };
            if (next_ppm - last_applied_ppm).abs() >= 10.0 {
                dsp.set_clock_drift_ppm(next_ppm);
                last_applied_ppm = next_ppm;
            }
        }

        let vol = if ctrl.volume_bypass.load(Ordering::Relaxed) {
            1.0
        } else {
            ctrl.volume_linear.read().map(|v| *v).unwrap_or(1.0)
        };
        gain_smoother.apply_in_place(&mut left_f64, &mut right_f64, vol);
        dsp.process_to_output_into(&left_f64, &right_f64, 1.0, &mut out_buf);
        if !out_buf.is_empty() {
            if active_dsd_rate == 0 {
                let feed_gen = ctrl.live_feed.current_generation();
                ctrl.live_feed.push_bytes(feed_gen, &out_buf);
            }
            if ctrl.pcm_tx.receiver_count() > 0 {
                let format = LiveFormat { rate: active_out_rate, dsd_rate: active_dsd_rate, bits: active_pcm_bits };
                let _ = ctrl.pcm_tx.send(LiveChunk { format, data: out_buf.clone() });
            }
        }
    }
}

fn extract_stereo_f64(buf: &AudioBufferRef<'_>, out_l: &mut Vec<f64>, out_r: &mut Vec<f64>) {
    match buf {
        AudioBufferRef::S16(b) => {
            let frames = b.frames();
            let ch0 = b.chan(0);
            let ch1 = if b.spec().channels.count() > 1 { b.chan(1) } else { ch0 };
            for i in 0..frames {
                out_l.push(ch0[i] as f64 / 32768.0);
                out_r.push(ch1[i] as f64 / 32768.0);
            }
        }
        AudioBufferRef::S32(b) => {
            let frames = b.frames();
            let ch0 = b.chan(0);
            let ch1 = if b.spec().channels.count() > 1 { b.chan(1) } else { ch0 };
            for i in 0..frames {
                out_l.push(ch0[i] as f64 / 2_147_483_648.0);
                out_r.push(ch1[i] as f64 / 2_147_483_648.0);
            }
        }
        AudioBufferRef::F32(b) => {
            let frames = b.frames();
            let ch0 = b.chan(0);
            let ch1 = if b.spec().channels.count() > 1 { b.chan(1) } else { ch0 };
            for i in 0..frames {
                out_l.push(ch0[i] as f64);
                out_r.push(ch1[i] as f64);
            }
        }
        AudioBufferRef::F64(b) => {
            let frames = b.frames();
            let ch0 = b.chan(0);
            let ch1 = if b.spec().channels.count() > 1 { b.chan(1) } else { ch0 };
            out_l.extend_from_slice(&ch0[..frames]);
            out_r.extend_from_slice(&ch1[..frames]);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_alac_fmtp_cookie_and_dmap_parsing() {
        let cookie = build_alac_magic_cookie_from_fmtp("96 352 0 16 40 10 14 2 255 0 0 44100")
            .expect("valid fmtp");
        assert_eq!(cookie.len(), 24);
        assert_eq!(u32::from_be_bytes([cookie[0], cookie[1], cookie[2], cookie[3]]), 352);
        assert_eq!(cookie[5], 16);
        assert_eq!(cookie[9], 2);

        // Build minimal DMAP mlit { minm="Test Song", asar="Artist", asal="Album" }
        let mut inner = Vec::new();
        for (tag, val) in [(b"minm", "Test Song"), (b"asar", "Artist"), (b"asal", "Album")] {
            inner.extend_from_slice(tag);
            inner.extend_from_slice(&(val.len() as u32).to_be_bytes());
            inner.extend_from_slice(val.as_bytes());
        }
        let mut dmap = Vec::new();
        dmap.extend_from_slice(b"mlit");
        dmap.extend_from_slice(&(inner.len() as u32).to_be_bytes());
        dmap.extend_from_slice(&inner);

        let (t, a, al) = parse_dmap_metadata(&dmap);
        assert_eq!(t.as_deref(), Some("Test Song"));
        assert_eq!(a.as_deref(), Some("Artist"));
        assert_eq!(al.as_deref(), Some("Album"));
    }

    #[test]
    fn test_realtime_airplay_dsp_4x_upsample() {
        let cfg = AirPlayReceiverDspConfig {
            enabled: true,
            target_rate: 176400,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: String::new(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            ..Default::default()
        };
        assert_eq!(cfg.effective_output_rate(), 176400);
        let mut dsp = RealtimeAirPlayDsp::new(&cfg);
        let in_l: Vec<f64> = (0..352)
            .map(|i| 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 44100.0).sin())
            .collect();
        let pcm24 = dsp.process_to_pcm24(&in_l, &in_l, 1.0);
        // 352 input frames * 4x upsample * 6 bytes/frame (stereo 24-bit)
        assert_eq!(pcm24.len(), 352 * 4 * 6);
        assert!(pcm24.iter().any(|&b| b != 0));
    }

    #[test]
    fn test_receiver_applies_the_effects_of_the_player() {
        let old = r#"{"enabled":false,"targetRate":44100,"filterName":"gauss-long","headroomDb":0,"dsdMode":"","dsdOrder":5,"dsd48k":false,"pcmBits":24}"#;
        let new = r#"{"enabled":false,"targetRate":44100,"filterName":"gauss-long","headroomDb":0,"dsdMode":"","dsdOrder":5,"dsd48k":false,"pcmBits":24,"crossfeed":{"preset":"bauer","level":5},"extra":{"dither":"none","dacBits":0,"declip":false,"loudnessDb":0,"balanceDb":6}}"#;
        let run = |json: &str| {
            let mut dsp = RealtimeAirPlayDsp::new(&serde_json::from_str(json).unwrap());
            let x: Vec<f64> = (0..44_100).map(|i| 0.25 * (i as f64 * 0.05).sin()).collect();
            let silence = vec![0.0; x.len()];
            let out = dsp.process_to_output(&x, &silence, 1.0);
            let rms = |ch: usize| {
                let v: Vec<f64> = out
                    .chunks_exact(6)
                    .map(|f| (i32::from_le_bytes([0, f[ch * 3], f[ch * 3 + 1], f[ch * 3 + 2]]) >> 8) as f64)
                    .collect();
                (v.iter().map(|s| s * s).sum::<f64>() / v.len() as f64).sqrt() / 8_388_608.0
            };
            (rms(0), rms(1))
        };
        let (plain, changed) = (run(old), run(new));
        assert!((plain.0 - 0.25 / 2f64.sqrt()).abs() < 1e-3 && plain.1 == 0.0);
        assert!(changed.0 < 0.6 * plain.0, "balance: {changed:?}");
        assert!(changed.1 > 0.05 * plain.0, "crossfeed: {changed:?}");
    }

    #[test]
    fn test_realtime_airplay_dsp_dsd256() {
        let cfg = AirPlayReceiverDspConfig {
            enabled: true,
            target_rate: 352800,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: "dsd256".to_string(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            ..Default::default()
        };
        assert_eq!(cfg.effective_dsd_rate(), 11_289_600);
        assert_eq!(cfg.effective_output_rate(), 352_800);
        let mut dsp = RealtimeAirPlayDsp::new(&cfg);
        let in_l: Vec<f64> = (0..352)
            .map(|i| 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 44100.0).sin())
            .collect();
        let out = dsp.process_to_output(&in_l, &in_l, 1.0);
        // 352 * 8 = 2816 stage-1 samples; with DSD256 (1024 stage-1 samples/block) and tail pad = 10 -> 2 blocks = 16384 bytes
        assert!(out.len() >= 8192);
        assert_eq!(out.len() % 8192, 0);
    }

    #[test]
    fn test_decode_b64_flexible_unpadded_apple_challenge() {
        // 16-byte nonce encoded without trailing `==` padding (22 chars), as sent by iOS/iPadOS
        let unpadded = "AAECAwQFBgcICQoLDA0ODw";
        let decoded = decode_b64_flexible(unpadded).expect("should decode unpadded base64");
        assert_eq!(decoded, (0u8..16u8).collect::<Vec<u8>>());

        // Padded variant with surrounding whitespace should also decode cleanly
        let padded = "  AAECAwQFBgcICQoLDA0ODw==\r\n";
        let decoded_padded = decode_b64_flexible(padded).expect("should decode padded base64");
        assert_eq!(decoded_padded, decoded);
    }

    #[test]
    fn test_parse_pkcs1_key_flexible_76_char_lines() {
        use rsa::pkcs1::EncodeRsaPrivateKey;
        use rsa::rand_core::OsRng;

        let generated = RsaPrivateKey::new(&mut OsRng, 512).expect("generate test rsa key");
        let der = generated.to_pkcs1_der().expect("encode pkcs1 der");
        let b64 = B64.encode(der.as_bytes());

        for width in [64usize, 76usize] {
            let wrapped: Vec<&str> = b64
                .as_bytes()
                .chunks(width)
                .map(|c| std::str::from_utf8(c).unwrap())
                .collect();
            let pem = format!(
                "-----BEGIN RSA PRIVATE KEY-----\r\n{}\r\n-----END RSA PRIVATE KEY-----\r\n",
                wrapped.join("\r\n")
            );
            let parsed = parse_pkcs1_key_flexible(&pem)
                .unwrap_or_else(|| panic!("parse {}-char wrapped PKCS#1 PEM", width));
            assert_eq!(parsed.to_pkcs1_der().unwrap().as_bytes(), der.as_bytes());
        }

        // Single-line PEM with UTF-8 BOM and no newlines
        let single_line = format!(
            "\u{feff}-----BEGIN RSA PRIVATE KEY-----{}-----END RSA PRIVATE KEY-----",
            b64
        );
        let parsed_single = parse_pkcs1_key_flexible(&single_line).expect("parse single-line PKCS#1 PEM");
        assert_eq!(parsed_single.to_pkcs1_der().unwrap().as_bytes(), der.as_bytes());
    }

    #[test]
    fn test_rtp_jitter_buffer_reordering_wrap_gap_and_flush() {
        let mut free = Vec::new();
        let mut jb = RtpJitterBuffer::new(4);
        let t0 = Instant::now();

        // Out-of-order across u16::MAX -> 0 wrap boundary: 65534, 0, 1, 65535
        jb.push_at(65534, vec![1], t0, &mut free);
        jb.push_at(0, vec![3], t0, &mut free);
        let mut out = Vec::new();
        jb.pop_ready_batch_at(4, t0, &mut out);
        assert!(out.is_empty(), "must hold until prebuffer count or deadline");

        jb.push_at(1, vec![4], t0, &mut free);
        jb.push_at(65535, vec![2], t0, &mut free);
        jb.pop_ready_batch_at(4, t0, &mut out);
        let seqs: Vec<u8> = out.into_iter().map(|v| v[0]).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4]);

        // Gap wait and timeout skip on lost packet seq=2
        jb.push_at(3, vec![30], t0, &mut free);
        let mut out_gap = Vec::new();
        jb.pop_ready_batch_at(4, t0 + Duration::from_millis(10), &mut out_gap);
        assert!(out_gap.is_empty(), "should wait briefly for late seq=2");
        jb.pop_ready_batch_at(4, t0 + Duration::from_millis(60), &mut out_gap);
        assert_eq!(out_gap, vec![vec![30]]);

        // Flush clears queued packets and resets prebuffering
        jb.push_at(4, vec![40], t0, &mut free);
        jb.clear_into(&mut free);
        assert!(jb.packets.is_empty());
        assert!(jb.prebuffering);
    }

    #[test]
    fn test_gain_smoother_exponential_ramp_and_unity_bypass() {
        let mut smoother = GainSmoother::new(1.0, 44_100.0, 0.015);
        let mut l = vec![0.5; 4410]; // 100 ms (~6.67 tau) @ 44.1 kHz
        let mut r = vec![-0.5; 4410];
        smoother.apply_in_place(&mut l, &mut r, 0.25);

        // First sample must not step instantaneously to 0.25 * 0.5 = 0.125
        assert!(l[0] > 0.49 && l[0] < 0.5, "first sample stepped too sharply: {}", l[0]);
        // At 100 ms (> 6 tau), output converges cleanly within < 0.001 of 0.25 * 0.5 = 0.125
        assert!((l[4409] - 0.125).abs() < 0.001, "did not converge: {}", l[4409]);
        assert!((r[4409] + 0.125).abs() < 0.001);

        // Unity bypass test
        let mut unity = GainSmoother::new(1.0, 44_100.0, 0.015);
        let mut l2 = vec![0.123456; 16];
        let mut r2 = vec![-0.654321; 16];
        unity.apply_in_place(&mut l2, &mut r2, 1.0);
        assert_eq!(l2[0], 0.123456);
        assert_eq!(r2[15], -0.654321);
    }

    #[test]
    fn test_plc_crossfade_bridges_gap_without_step_click() {
        let mut l = vec![-0.5; 256];
        let mut r = vec![0.5; 256];
        apply_plc_crossfade(&mut l, &mut r, 0.8, -0.8, 132);
        // First sample must start near previous tail (0.8, -0.8) instead of jumping straight to (-0.5, 0.5)
        assert!(l[0] > 0.78, "expected smooth start from prev tail, got {}", l[0]);
        assert!(r[0] < -0.78, "expected smooth start from prev tail, got {}", r[0]);
        // End of crossfade ramp reaches new packet cleanly
        assert!((l[131] - (-0.5)).abs() < 1e-9);
        assert!((l[200] - (-0.5)).abs() < 1e-9);
    }
}
