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
use roo_dsp::{
    build_fir_phases, build_gauss_filter, build_poly_ext2_filter, build_precise_linear_filter,
    build_smooth_min_filter, get_dsd_rate, polyphase_dot_product, DitherType, DsdModulator,
    PolyphaseBank,
};
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs1v15::Pkcs1v15Sign;
use rsa::{Oaep, RsaPrivateKey};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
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
    /// Filter profile: `"gauss"`, `"smooth-min"`, `"precise-linear"`, `"poly-ext2"`.
    pub filter_name: String,
    /// Headroom attenuation in dB (typically -3.0 dB when upsampling).
    pub headroom_db: f64,
    /// Optional DSD output mode (`""`, `"dsd64"`, `"dsd128"`, `"dsd256"`, `"dsd512"`).
    #[serde(default)]
    pub dsd_mode: String,
    /// Sigma-Delta modulator order (`5`, `7`, `50`, `55`, `70`, `75`).
    #[serde(default = "default_dsd_order")]
    pub dsd_order: u8,
}

impl Default for AirPlayReceiverDspConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            target_rate: 44100,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: String::new(),
            dsd_order: 5,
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

const DSD_LEAD_PAD: usize = 8;
const DSD_TAIL_PAD: usize = 10;

/// Real-time polyphase FIR upsampler + optional Sigma-Delta DSD modulator driven by `roo-dsp`
/// (AVX2 / ARM64 NEON FMA). Processes small 352-frame AirPlay RTP packets continuously.
pub struct RealtimeAirPlayDsp {
    factor: usize,
    output_rate: u32,
    dsd_rate: u32,
    headroom_gain: f64,
    bank: Option<PolyphaseBank>,
    hist_l: Vec<f64>,
    hist_r: Vec<f64>,
    max_taps: usize,
    dsd_mod: Option<DsdModulator>,
    dsd_stage2_ratio: usize,
    dsd_samples_per_block: usize,
    s1_buf_l: Vec<f64>,
    s1_buf_r: Vec<f64>,
}

impl RealtimeAirPlayDsp {
    pub fn new(cfg: &AirPlayReceiverDspConfig) -> Self {
        let dsd_rate = cfg.effective_dsd_rate();
        let output_rate = if dsd_rate > 0 { 352_800 } else { cfg.effective_output_rate() };
        let factor = (output_rate / 44100).max(1) as usize;
        let headroom_gain = if cfg.enabled {
            10.0f64.powf(cfg.headroom_db.clamp(-12.0, 0.0) / 20.0)
        } else {
            1.0
        };

        let (dsd_mod, dsd_stage2_ratio, dsd_samples_per_block, s1_buf_l, s1_buf_r) = if dsd_rate > 0 {
            let mut m = DsdModulator::new(cfg.dsd_order, &cfg.filter_name, DitherType::Tpdf, None);
            m.set_dsd_rate(dsd_rate);
            let s2_ratio = (dsd_rate / output_rate).max(1) as usize;
            let spb = (32_768 / s2_ratio).max(1);
            (
                Some(m),
                s2_ratio,
                spb,
                vec![0.0f64; DSD_LEAD_PAD],
                vec![0.0f64; DSD_LEAD_PAD],
            )
        } else {
            (None, 0, 0, Vec::new(), Vec::new())
        };

        if factor <= 1 {
            return Self {
                factor: 1,
                output_rate: 44100,
                dsd_rate: 0,
                headroom_gain,
                bank: None,
                hist_l: Vec::new(),
                hist_r: Vec::new(),
                max_taps: 0,
                dsd_mod: None,
                dsd_stage2_ratio: 0,
                dsd_samples_per_block: 0,
                s1_buf_l: Vec::new(),
                s1_buf_r: Vec::new(),
            };
        }

        let fs_out = output_rate as f64;
        let fir = match cfg.filter_name.to_ascii_lowercase().as_str() {
            s if s.contains("ext2") || s.contains("ext3") => build_poly_ext2_filter(fs_out, 44100.0),
            s if s.contains("precise") || s.contains("linear") => build_precise_linear_filter(fs_out, 44100.0),
            s if s.contains("smooth") => build_smooth_min_filter(fs_out, 44100.0),
            _ => build_gauss_filter(fs_out, 44100.0, true),
        };
        let bank = build_fir_phases(&fir);
        let max_taps = bank
            .as_ref()
            .map(|b| b.entries.iter().map(|e| e.t).max().unwrap_or(0))
            .unwrap_or(0);

        Self {
            factor,
            output_rate,
            dsd_rate,
            headroom_gain,
            bank,
            hist_l: vec![0.0f64; max_taps],
            hist_r: vec![0.0f64; max_taps],
            max_taps,
            dsd_mod,
            dsd_stage2_ratio,
            dsd_samples_per_block,
            s1_buf_l,
            s1_buf_r,
        }
    }

    pub fn output_rate(&self) -> u32 {
        self.output_rate
    }

    pub fn dsd_rate(&self) -> u32 {
        self.dsd_rate
    }

    pub fn reset(&mut self) {
        self.hist_l.fill(0.0);
        self.hist_r.fill(0.0);
        if let Some(m) = self.dsd_mod.as_mut() {
            m.reset_state();
            self.s1_buf_l.clear();
            self.s1_buf_l.resize(DSD_LEAD_PAD, 0.0);
            self.s1_buf_r.clear();
            self.s1_buf_r.resize(DSD_LEAD_PAD, 0.0);
        }
    }

    fn upsample_stage1_f64(&mut self, in_l: &[f64], in_r: &[f64], total_gain: f64, out_l: &mut Vec<f64>, out_r: &mut Vec<f64>) {
        let n = in_l.len().min(in_r.len());
        if n == 0 {
            return;
        }
        if self.factor <= 1 || self.bank.is_none() || self.max_taps == 0 {
            for i in 0..n {
                out_l.push(in_l[i] * total_gain);
                out_r.push(in_r[i] * total_gain);
            }
            return;
        }
        let bank = self.bank.as_ref().unwrap();
        let pad = self.max_taps;
        let mut buf_l = Vec::with_capacity(pad + n);
        let mut buf_r = Vec::with_capacity(pad + n);
        buf_l.extend_from_slice(&self.hist_l);
        buf_l.extend_from_slice(&in_l[..n]);
        buf_r.extend_from_slice(&self.hist_r);
        buf_r.extend_from_slice(&in_r[..n]);

        for i in 0..n {
            let base = pad + i;
            for phi in 0..self.factor {
                let entry = &bank.entries[phi];
                let t = entry.t;
                if t == 0 || base + 1 < t {
                    out_l.push(0.0);
                    out_r.push(0.0);
                    continue;
                }
                let start = base + 1 - t;
                let sl = polyphase_dot_product(&buf_l[start..start + t], &entry.g) * total_gain;
                let sr = polyphase_dot_product(&buf_r[start..start + t], &entry.g) * total_gain;
                out_l.push(sl);
                out_r.push(sr);
            }
        }

        let keep_start = buf_l.len() - pad;
        self.hist_l.copy_from_slice(&buf_l[keep_start..]);
        self.hist_r.copy_from_slice(&buf_r[keep_start..]);
    }

    /// Process input stereo `f64` frames into either 24-bit PCM or interleaved 4096-byte DSF blocks.
    pub fn process_to_output(&mut self, in_l: &[f64], in_r: &[f64], volume_gain: f64) -> Vec<u8> {
        if self.dsd_mod.is_none() || self.dsd_rate == 0 {
            return self.process_to_pcm24(in_l, in_r, volume_gain);
        }
        let n = in_l.len().min(in_r.len());
        if n == 0 {
            return Vec::new();
        }
        let total_gain = self.headroom_gain * volume_gain;
        let mut stage1_l = Vec::with_capacity(n * self.factor);
        let mut stage1_r = Vec::with_capacity(n * self.factor);
        self.upsample_stage1_f64(&in_l[..n], &in_r[..n], total_gain, &mut stage1_l, &mut stage1_r);
        self.s1_buf_l.extend_from_slice(&stage1_l);
        self.s1_buf_r.extend_from_slice(&stage1_r);

        let avail = self.s1_buf_l.len().saturating_sub(DSD_LEAD_PAD + DSD_TAIL_PAD);
        let n_blocks = avail / self.dsd_samples_per_block;
        if n_blocks == 0 {
            return Vec::new();
        }

        let mut out_bytes = vec![0u8; n_blocks * 8192];
        let s2_ratio = self.dsd_stage2_ratio;
        let inv_ratio = 1.0 / s2_ratio as f64;
        if let Some(m) = self.dsd_mod.as_mut() {
            m.run_blocks(
                &self.s1_buf_l,
                &self.s1_buf_r,
                self.s1_buf_l.len(),
                DSD_LEAD_PAD * s2_ratio,
                n_blocks,
                inv_ratio,
                &mut out_bytes,
            );
        }
        let consumed = n_blocks * self.dsd_samples_per_block;
        self.s1_buf_l.drain(..consumed);
        self.s1_buf_r.drain(..consumed);
        out_bytes
    }

    /// Upsample stereo `f64` input frames and pack as 24-bit signed little-endian stereo PCM.
    pub fn process_to_pcm24(&mut self, in_l: &[f64], in_r: &[f64], volume_gain: f64) -> Vec<u8> {
        let n = in_l.len().min(in_r.len());
        if n == 0 {
            return Vec::new();
        }
        let total_gain = self.headroom_gain * volume_gain;
        let out_frames = n * self.factor;
        let mut out_l = Vec::with_capacity(out_frames);
        let mut out_r = Vec::with_capacity(out_frames);
        self.upsample_stage1_f64(&in_l[..n], &in_r[..n], total_gain, &mut out_l, &mut out_r);
        let mut out_bytes = Vec::with_capacity(out_l.len() * 6);
        for i in 0..out_l.len() {
            push_pcm24_sample(&mut out_bytes, out_l[i]);
            push_pcm24_sample(&mut out_bytes, out_r[i]);
        }
        out_bytes
    }
}

#[inline(always)]
fn push_pcm24_sample(out: &mut Vec<u8>, v: f64) {
    let clamped = v.clamp(-1.0, 0.99999988);
    let q = (clamped * 8_388_607.0).round() as i32;
    let b = q.to_le_bytes();
    out.push(b[0]);
    out.push(b[1]);
    out.push(b[2]);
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
    stop_flag: Arc<AtomicBool>,
    bound_port: Arc<AtomicU16>,
    output_rate: Arc<AtomicU32>,
    dsd_rate: Arc<AtomicU32>,
    stream_seq: Arc<AtomicU64>,
    client_gen: Arc<AtomicU64>,
    volume_bypass: Arc<AtomicBool>,
    dsp_config: Arc<RwLock<AirPlayReceiverDspConfig>>,
    status: Arc<RwLock<AirPlayReceiverStatus>>,
    volume_linear: Arc<RwLock<f64>>,
    pcm_tx: broadcast::Sender<Vec<u8>>,
    event_cb: Arc<Mutex<Option<Arc<dyn Fn(AirPlayReceiverEvent) + Send + Sync>>>>,
}

impl Default for AirPlayReceiverController {
    fn default() -> Self {
        Self::new()
    }
}

impl AirPlayReceiverController {
    pub fn new() -> Self {
        let (pcm_tx, _) = broadcast::channel::<Vec<u8>>(256);
        Self {
            running: Arc::new(AtomicBool::new(false)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            bound_port: Arc::new(AtomicU16::new(0)),
            output_rate: Arc::new(AtomicU32::new(44100)),
            dsd_rate: Arc::new(AtomicU32::new(0)),
            stream_seq: Arc::new(AtomicU64::new(0)),
            client_gen: Arc::new(AtomicU64::new(0)),
            volume_bypass: Arc::new(AtomicBool::new(false)),
            dsp_config: Arc::new(RwLock::new(AirPlayReceiverDspConfig::default())),
            status: Arc::new(RwLock::new(AirPlayReceiverStatus::default())),
            volume_linear: Arc::new(RwLock::new(1.0)),
            pcm_tx,
            event_cb: Arc::new(Mutex::new(None)),
        }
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

    pub fn subscribe_pcm(&self) -> (u32, broadcast::Receiver<Vec<u8>>) {
        let rate = self.output_rate.load(Ordering::Relaxed).max(44100);
        (rate, self.pcm_tx.subscribe())
    }

    pub fn pcm_sender(&self) -> broadcast::Sender<Vec<u8>> {
        self.pcm_tx.clone()
    }

    pub fn output_rate_atomic(&self) -> Arc<AtomicU32> {
        self.output_rate.clone()
    }

    pub fn dsd_rate_atomic(&self) -> Arc<AtomicU32> {
        self.dsd_rate.clone()
    }

    pub fn status(&self) -> AirPlayReceiverStatus {
        self.status.read().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn update_dsp_config(&self, cfg: AirPlayReceiverDspConfig) -> AirPlayReceiverStatus {
        let eff_rate = cfg.effective_output_rate();
        let eff_dsd_rate = cfg.effective_dsd_rate();
        let dsd_mode = if eff_dsd_rate > 0 {
            cfg.dsd_mode.trim().to_ascii_lowercase()
        } else {
            String::new()
        };
        if let Ok(mut w) = self.dsp_config.write() {
            *w = cfg;
        }
        self.output_rate.store(eff_rate, Ordering::Relaxed);
        self.dsd_rate.store(eff_dsd_rate, Ordering::Relaxed);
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
            if let Ok(mut w) = self.dsp_config.write() {
                *w = cfg;
            }
            self.output_rate.store(eff_rate, Ordering::Relaxed);
            self.dsd_rate.store(eff_dsd_rate, Ordering::Relaxed);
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
        let (eff_rate, eff_dsd_rate, dsd_mode) = self
            .dsp_config
            .read()
            .map(|c| {
                let dr = c.effective_dsd_rate();
                let dm = if dr > 0 { c.dsd_mode.trim().to_ascii_lowercase() } else { String::new() };
                (c.effective_output_rate(), dr, dm)
            })
            .unwrap_or((44100, 0, String::new()));

        self.bound_port.store(actual_port, Ordering::SeqCst);
        self.output_rate.store(eff_rate, Ordering::SeqCst);
        self.dsd_rate.store(eff_dsd_rate, Ordering::SeqCst);
        self.stop_flag.store(false, Ordering::SeqCst);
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
        let _mdns_handle = spawn_raop_mdns_responder(mdns_cfg, self.stop_flag.clone());

        // Spawn RTSP accept loop
        let ctrl = self.clone();
        tokio::spawn(async move {
            tracing::info!("AirPlay 1 (RAOP) Receiver listening on {}:{}", local_ip, actual_port);
            loop {
                if ctrl.stop_flag.load(Ordering::Relaxed) {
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
                        tokio::spawn(async move {
                            if let Err(e) = handle_rtsp_connection(c, stream, peer).await {
                                tracing::debug!("AirPlay RTSP session ended ({}): {}", peer, e);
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
            ctrl.running.store(false, Ordering::SeqCst);
            tracing::info!("AirPlay 1 (RAOP) Receiver RTSP loop exited");
        });

        self.emit(AirPlayReceiverEvent::State { status: st.clone() });
        Ok(st)
    }

    pub fn stop(&self) -> AirPlayReceiverStatus {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.client_gen.fetch_add(1, Ordering::SeqCst);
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
        if ctrl.stop_flag.load(Ordering::Relaxed) || ctrl.client_gen.load(Ordering::Relaxed) != my_gen {
            break;
        }
        let mut req_line = String::new();
        let n = loop {
            if ctrl.stop_flag.load(Ordering::Relaxed) || ctrl.client_gen.load(Ordering::Relaxed) != my_gen {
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
            "OPTIONS" | "ANNOUNCE" | "SETUP" | "RECORD" | "TEARDOWN" | "FLUSH"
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
                let ctrl_sock = UdpSocket::bind("0.0.0.0:0").await?;
                let time_sock = UdpSocket::bind("0.0.0.0:0").await?;
                audio_port = audio_sock.local_addr()?.port();
                control_port = ctrl_sock.local_addr()?.port();
                timing_port = time_sock.local_addr()?.port();

                let stop_tok = Arc::new(AtomicBool::new(false));
                rtp_stop = Some(stop_tok.clone());

                let c_audio = ctrl.clone();
                let sess_clone = session.clone();
                tokio::spawn(async move {
                    run_rtp_audio_loop(c_audio, audio_sock, sess_clone, stop_tok, my_gen).await;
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
                let (eff_rate, eff_dsd_rate, dsd_mode) = ctrl
                    .dsp_config
                    .read()
                    .map(|c| {
                        let dr = c.effective_dsd_rate();
                        let dm = if dr > 0 { c.dsd_mode.trim().to_ascii_lowercase() } else { String::new() };
                        (c.effective_output_rate(), dr, dm)
                    })
                    .unwrap_or((44100, 0, String::new()));
                ctrl.output_rate.store(eff_rate, Ordering::Relaxed);
                ctrl.dsd_rate.store(eff_dsd_rate, Ordering::Relaxed);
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
                // Client seeks or skips track; keep session alive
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

async fn run_rtp_audio_loop(
    ctrl: AirPlayReceiverController,
    sock: UdpSocket,
    session: RaopSessionParams,
    stop: Arc<AtomicBool>,
    my_gen: u64,
) {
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

    let init_cfg = ctrl.dsp_config.read().map(|c| c.clone()).unwrap_or_default();
    let mut dsp = RealtimeAirPlayDsp::new(&init_cfg);
    let mut active_out_rate = dsp.output_rate();
    let mut active_dsd_rate = dsp.dsd_rate();

    let mut pkt_buf = vec![0u8; 4096];
    let mut left_f64: Vec<f64> = Vec::with_capacity(512);
    let mut right_f64: Vec<f64> = Vec::with_capacity(512);

    while !stop.load(Ordering::Relaxed)
        && !ctrl.stop_flag.load(Ordering::Relaxed)
        && ctrl.client_gen.load(Ordering::Relaxed) == my_gen
    {
        let recv = tokio::time::timeout(
            std::time::Duration::from_millis(200),
            sock.recv_from(&mut pkt_buf),
        )
        .await;
        let len = match recv {
            Ok(Ok((len, _))) => len,
            Ok(Err(_)) => continue,
            Err(_) => {
                // Keep DLNA renderers alive with silence frames when sender pauses (`FLUSH`)
                let is_streaming = ctrl.status.read().map(|s| s.streaming).unwrap_or(false);
                if is_streaming && ctrl.client_gen.load(Ordering::Relaxed) == my_gen {
                    let desired_rate = ctrl.output_rate.load(Ordering::Relaxed).max(44100);
                    let desired_dsd = ctrl.dsd_rate.load(Ordering::Relaxed);
                    if desired_rate != active_out_rate || desired_dsd != active_dsd_rate {
                        if let Ok(cfg) = ctrl.dsp_config.read() {
                            dsp = RealtimeAirPlayDsp::new(&cfg);
                            active_out_rate = dsp.output_rate();
                            active_dsd_rate = dsp.dsd_rate();
                        }
                    }
                    if active_dsd_rate > 0 {
                        let _ = ctrl.pcm_tx.send(vec![0x69u8; 8192]);
                    } else {
                        let silence_bytes = ((active_out_rate as usize) / 10).max(441) * 6;
                        let _ = ctrl.pcm_tx.send(vec![0u8; silence_bytes]);
                    }
                }
                continue;
            }
        };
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

        let mut payload = pkt_buf[payload_offset..len].to_vec();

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

        left_f64.clear();
        right_f64.clear();

        if let Some(dec) = decoder.as_mut() {
            let packet = Packet::new_from_slice(0, 0, 0, &payload);
            if let Ok(decoded) = dec.decode(&packet) {
                extract_stereo_f64(&decoded, &mut left_f64, &mut right_f64);
            }
        } else {
            // Raw 16-bit big-endian stereo LPCM fallback
            for frame in payload.chunks_exact(4) {
                let l = i16::from_be_bytes([frame[0], frame[1]]) as f64 / 32768.0;
                let r = i16::from_be_bytes([frame[2], frame[3]]) as f64 / 32768.0;
                left_f64.push(l);
                right_f64.push(r);
            }
        }

        if left_f64.is_empty() {
            continue;
        }

        // Rebuild upsampler/modulator live if user changes target rate or DSD mode in settings
        let desired_rate = ctrl.output_rate.load(Ordering::Relaxed);
        let desired_dsd = ctrl.dsd_rate.load(Ordering::Relaxed);
        if desired_rate != active_out_rate || desired_dsd != active_dsd_rate {
            if let Ok(cfg) = ctrl.dsp_config.read() {
                dsp = RealtimeAirPlayDsp::new(&cfg);
                active_out_rate = dsp.output_rate();
                active_dsd_rate = dsp.dsd_rate();
            }
        }

        let vol = if ctrl.volume_bypass.load(Ordering::Relaxed) {
            1.0
        } else {
            ctrl.volume_linear.read().map(|v| *v).unwrap_or(1.0)
        };
        let out_chunk = dsp.process_to_output(&left_f64, &right_f64, vol);
        if !out_chunk.is_empty() {
            let _ = ctrl.pcm_tx.send(out_chunk);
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
    fn test_realtime_airplay_dsp_dsd256() {
        let cfg = AirPlayReceiverDspConfig {
            enabled: true,
            target_rate: 352800,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: "dsd256".to_string(),
            dsd_order: 5,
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
}
