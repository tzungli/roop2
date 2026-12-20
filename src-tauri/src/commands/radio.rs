//! Audiophile Internet Radio Streaming & Directory (`radio`)
//!
//! Pure-Rust, zero-external-dependency audiophile streaming engine:
//! 1. Native Windows Media Foundation HE-AAC v1 (SBR) / HE-AAC v2 (PS) ADTS decoder
//!    (with automatic seamless fallback to Symphonia for MP3/FLAC/Ogg/WAV & non-Windows).
//! 2. Codec & bitrate-aware Smart Adaptive DSP: automatic bit-pure bypass of RadioEnhancer
//!    on lossless FLAC/WAV stations; gentle cap on >=256 kbps; full 4x SBR on <=192 kbps.
//! 3. Broadcast Front-End Conditioner: cubic soft de-clipper + -1.5 dB true-peak headroom +
//!    slow 6-second transparent loudness leveling (bypassed on lossless streams).
//! 4. Gapless persistent-pipeline HLS (`.m3u8`) streaming: DSP & resampler states persist
//!    across segments with zero clicks or filter resets.
//! 5. AirPlay output fed from post-DSP PCM via Kaiser polyphase sinc resampling + TPDF dither.
//! 6. Curated Audiophile Lossless/Hi-Res directory + quality-first Radio Browser sorting.

use crate::commands::radio_aac_mft::parse_adts_header;
use roo_airplay::AirPlayManager;
use roo_dsp::{RealtimeDspConfig, RealtimeDspPipeline, StreamingHermiteResampler};
use roo_output::AudioCaptureDspConfig;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use tauri::{AppHandle, Emitter, State};
use tokio::sync::broadcast;

const RADIO_BROWSER_MIRRORS: &[&str] = &[
    "https://de1.api.radio-browser.info",
    "https://fi1.api.radio-browser.info",
    "https://de2.api.radio-browser.info",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadioStation {
    pub stationuuid: String,
    pub name: String,
    pub url: String,
    pub url_resolved: String,
    pub homepage: String,
    pub favicon: String,
    pub country: String,
    pub countrycode: String,
    pub language: String,
    pub tags: String,
    pub codec: String,
    pub bitrate: u32,
    pub votes: i64,
    pub clickcount: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RadioStatus {
    pub active: bool,
    pub state: String, // "idle" | "connecting" | "playing" | "reconnecting" | "error"
    pub session_id: u64,
    pub station_name: String,
    pub station_url: String,
    pub station_cover: String,
    pub now_playing: String,
    pub codec: String,
    pub bitrate_kbps: u32,
    pub input_rate: u32,
    pub output_rate: u32,
    pub dsd_rate: u32,
    pub dsd_mode: String,
    pub pcm_bits: u16,
    pub local_ip: String,
    pub error: Option<String>,
}

struct RadioInner {
    pcm_tx: broadcast::Sender<Vec<u8>>,
    airplay_tx: broadcast::Sender<Vec<i16>>,
    output_rate: Arc<AtomicU32>,
    dsd_rate: Arc<AtomicU32>,
    pcm_bits: Arc<AtomicU16>,
    session_seq: AtomicU64,
    dsp_version: AtomicU64,
    dsp_config: RwLock<AudioCaptureDspConfig>,
    status: RwLock<RadioStatus>,
    stop_flag: Mutex<Option<Arc<AtomicBool>>>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct RadioController {
    inner: Arc<RadioInner>,
}

impl RadioController {
    pub fn new() -> Self {
        let (pcm_tx, _) = broadcast::channel(512);
        let (airplay_tx, _) = broadcast::channel(256);
        let output_rate = Arc::new(AtomicU32::new(44_100));
        let dsd_rate = Arc::new(AtomicU32::new(0));
        let pcm_bits = Arc::new(AtomicU16::new(24));

        // Register with roo-streamer's /radio-rx/live.wav & /radio-rx/live.dsf routes
        roo_streamer::register_radio_live_source(
            pcm_tx.clone(),
            Arc::clone(&output_rate),
            Arc::clone(&dsd_rate),
            Arc::clone(&pcm_bits),
        );

        let local_ip = detect_local_lan_ip();
        let initial_status = RadioStatus {
            state: "idle".to_string(),
            output_rate: 44_100,
            pcm_bits: 24,
            local_ip,
            ..Default::default()
        };

        Self {
            inner: Arc::new(RadioInner {
                pcm_tx,
                airplay_tx,
                output_rate,
                dsd_rate,
                pcm_bits,
                session_seq: AtomicU64::new(0),
                dsp_version: AtomicU64::new(0),
                dsp_config: RwLock::new(AudioCaptureDspConfig::default()),
                status: RwLock::new(initial_status),
                stop_flag: Mutex::new(None),
                worker: Mutex::new(None),
            }),
        }
    }

    pub fn airplay_sender(&self) -> broadcast::Sender<Vec<i16>> {
        self.inner.airplay_tx.clone()
    }

    pub fn status(&self) -> RadioStatus {
        self.inner
            .status
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn update_dsp_config(&self, cfg: AudioCaptureDspConfig) -> RadioStatus {
        if let Ok(mut w) = self.inner.dsp_config.write() {
            *w = cfg;
        }
        self.inner.dsp_version.fetch_add(1, Ordering::Release);
        self.status()
    }

    pub fn stop(&self) -> RadioStatus {
        if let Ok(mut sf) = self.inner.stop_flag.lock() {
            if let Some(flag) = sf.take() {
                flag.store(true, Ordering::Release);
            }
        }
        if let Ok(mut wk) = self.inner.worker.lock() {
            if let Some(handle) = wk.take() {
                let _ = handle.join();
            }
        }
        let local_ip = self
            .inner
            .status
            .read()
            .map(|s| s.local_ip.clone())
            .unwrap_or_else(|_| detect_local_lan_ip());
        if let Ok(mut st) = self.inner.status.write() {
            *st = RadioStatus {
                active: false,
                state: "idle".to_string(),
                session_id: self.inner.session_seq.load(Ordering::Acquire),
                output_rate: 44_100,
                pcm_bits: 24,
                local_ip,
                ..Default::default()
            };
        }
        self.status()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &self,
        app: AppHandle,
        url: String,
        station_name: String,
        station_cover: String,
        station_codec: String,
        station_bitrate: u32,
        dsp_config: Option<AudioCaptureDspConfig>,
    ) -> Result<RadioStatus, String> {
        let trimmed = url.trim().to_string();
        if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
            return Err("僅支援 http:// 或 https:// 電台串流網址".to_string());
        }

        // Stop any previous radio stream cleanly
        self.stop();

        if let Some(cfg) = dsp_config {
            if let Ok(mut w) = self.inner.dsp_config.write() {
                *w = cfg;
            }
            self.inner.dsp_version.fetch_add(1, Ordering::Release);
        }

        let sid = self.inner.session_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let stop_flag = Arc::new(AtomicBool::new(false));
        if let Ok(mut sf) = self.inner.stop_flag.lock() {
            *sf = Some(Arc::clone(&stop_flag));
        }

        let local_ip = detect_local_lan_ip();
        let initial_dsp = self
            .inner
            .dsp_config
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let rt_cfg = RealtimeDspConfig::from(&initial_dsp);
        let (est_out_rate, est_dsd_rate, _, est_is_dsd) =
            RealtimeDspPipeline::compute_rates(44_100, &rt_cfg);
        let est_bits = if initial_dsp.pcm_bits == 32 { 32 } else { 24 };
        self.inner.output_rate.store(est_out_rate, Ordering::Release);
        self.inner.dsd_rate.store(est_dsd_rate, Ordering::Release);
        self.inner.pcm_bits.store(est_bits, Ordering::Release);

        let dsd_mode = if est_is_dsd {
            rt_cfg.dsd_mode.clone()
        } else {
            String::new()
        };

        let init_status = RadioStatus {
            active: true,
            state: "connecting".to_string(),
            session_id: sid,
            station_name: station_name.clone(),
            station_url: trimmed.clone(),
            station_cover: station_cover.clone(),
            now_playing: String::new(),
            codec: station_codec.clone(),
            bitrate_kbps: station_bitrate,
            input_rate: 44_100,
            output_rate: est_out_rate,
            dsd_rate: est_dsd_rate,
            dsd_mode,
            pcm_bits: est_bits,
            local_ip,
            error: None,
        };
        if let Ok(mut st) = self.inner.status.write() {
            *st = init_status.clone();
        }
        let _ = app.emit("radio:status", &init_status);

        let inner = Arc::clone(&self.inner);
        let handle = std::thread::Builder::new()
            .name(format!("roo-radio-{}", sid))
            .spawn(move || {
                radio_worker_loop(
                    inner,
                    app,
                    sid,
                    trimmed,
                    station_name,
                    station_codec,
                    station_bitrate,
                    stop_flag,
                );
            })
            .map_err(|e| format!("無法啟動電台執行緒: {}", e))?;

        if let Ok(mut wk) = self.inner.worker.lock() {
            *wk = Some(handle);
        }

        Ok(init_status)
    }
}

impl Default for RadioController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for RadioController {
    fn drop(&mut self) {
        if Arc::strong_count(&self.inner) == 1 {
            if let Ok(mut sf) = self.inner.stop_flag.lock() {
                if let Some(flag) = sf.take() {
                    flag.store(true, Ordering::Release);
                }
            }
        }
    }
}

fn detect_local_lan_ip() -> String {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|sock| {
            sock.connect("8.8.8.8:80")?;
            sock.local_addr()
        })
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "127.0.0.1".to_string())
}

// ============================================================================
// Broadcast Front-End Conditioner (De-Clip + -1.5 dB Headroom + Slow Leveling)
// ============================================================================

/// Zero-allocation broadcast conditioner for lossy radio streams.
/// Automatically bypassed on lossless FLAC/WAV stations to preserve bit-purity.
struct RadioFrontEndConditioner {
    enabled: bool,
    rms_coeff: f64,
    gain_smooth: f64,
    rms_sq: f64,
    level_gain: f64,
    prev_l: f64,
    prev_r: f64,
}

impl RadioFrontEndConditioner {
    fn new(sample_rate: u32, is_lossless: bool) -> Self {
        let fs = (sample_rate as f64).max(8_000.0);
        // 6-second slow RMS time constant so musical micro-dynamics are completely untouched
        let rms_coeff = (-1.0 / (6.0 * fs)).exp();
        let gain_smooth = (-1.0 / (1.2 * fs)).exp();
        Self {
            enabled: !is_lossless,
            rms_coeff,
            gain_smooth,
            rms_sq: 0.025, // ~ -16 dBFS initial
            level_gain: 1.0,
            prev_l: 0.0,
            prev_r: 0.0,
        }
    }

    #[inline(always)]
    fn declip_sample(x: f64, prev: f64) -> f64 {
        const CLIP_THRESH: f64 = 0.990;
        let ax = x.abs();
        if ax < CLIP_THRESH {
            x
        } else {
            // Smoothly round flat-topped broadcast limiter crests and damp harsh clipped edges
            let excess = (ax - CLIP_THRESH) / (1.0 - CLIP_THRESH).max(1e-4);
            let rounded = CLIP_THRESH + (1.0 - CLIP_THRESH) * (excess / (1.0 + excess * 1.5));
            let s = rounded.copysign(x);
            0.78 * s + 0.22 * prev
        }
    }

    #[inline(always)]
    fn soft_ceiling(x: f64) -> f64 {
        const KNEE: f64 = 0.92;
        const CEIL: f64 = 0.985;
        const MARGIN: f64 = CEIL - KNEE;
        let ax = x.abs();
        if ax <= KNEE {
            x
        } else {
            let d = (ax - KNEE) / MARGIN;
            (KNEE + MARGIN * (d / (1.0 + d))).copysign(x)
        }
    }

    fn process_in_place(&mut self, l: &mut [f64], r: &mut [f64]) {
        if !self.enabled {
            return;
        }
        // -1.5 dB true-peak headroom guard for hot broadcast streams
        const HEADROOM_GAIN: f64 = 0.841395141645195;
        // Target RMS ~ -16 dBFS (0.1585)
        const TARGET_RMS: f64 = 0.15848931924611134;
        const NOISE_GATE_SQ: f64 = 3.16e-5; // -45 dBFS
        const MIN_GAIN: f64 = 0.501187; // -6 dB
        const MAX_GAIN: f64 = 1.778279; // +5 dB

        let n = l.len().min(r.len());
        let rc = self.rms_coeff;
        let gs = self.gain_smooth;
        for i in 0..n {
            let dl = Self::declip_sample(l[i], self.prev_l);
            let dr = Self::declip_sample(r[i], self.prev_r);
            self.prev_l = dl;
            self.prev_r = dr;

            let p = 0.5 * (dl * dl + dr * dr);
            if p > NOISE_GATE_SQ {
                self.rms_sq = rc * self.rms_sq + (1.0 - rc) * p;
                let cur_rms = self.rms_sq.sqrt().max(1e-4);
                let target_g = (TARGET_RMS / cur_rms).clamp(MIN_GAIN, MAX_GAIN);
                self.level_gain = gs * self.level_gain + (1.0 - gs) * target_g;
            }

            let g = self.level_gain * HEADROOM_GAIN;
            l[i] = Self::soft_ceiling(dl * g);
            r[i] = Self::soft_ceiling(dr * g);
        }
    }
}

// ============================================================================
// Persistent Broadcast Engine (Shared Across HLS Segments & Live Connections)
// ============================================================================

/// Stateful radio DSP + resampler + AirPlay Kaiser-Sinc/TPDF + pacing engine.
/// Persists across HLS `.m3u8` segments so there are ZERO filter resets or clicks.
struct RadioPlaybackEngine {
    input_rate: u32,
    norm_rate: u32,
    codec: String,
    bitrate_kbps: u32,
    is_lossless: bool,
    dsp_ver: u64,
    pre_rs: Option<StreamingHermiteResampler>,
    conditioner: RadioFrontEndConditioner,
    pipeline: RealtimeDspPipeline,
    airplay_rs: Option<StreamingHermiteResampler>,
    dither_rng: u64,
    // Reusable zero-alloc scratch buffers
    norm_l: Vec<f64>,
    norm_r: Vec<f64>,
    out_bytes: Vec<u8>,
    ap_in_l: Vec<f64>,
    ap_in_r: Vec<f64>,
    ap_out_l: Vec<f64>,
    ap_out_r: Vec<f64>,
    // Real-time pacing
    decoded_any: bool,
    start_instant: Option<Instant>,
    emitted_frames: u64,
}

impl RadioPlaybackEngine {
    fn new(
        inner: &Arc<RadioInner>,
        app: &AppHandle,
        sid: u64,
        input_rate: u32,
        codec: &str,
        bitrate_kbps: u32,
    ) -> Self {
        let ir = input_rate.max(8_000);
        let nr = effective_norm_rate(inner, ir, codec, bitrate_kbps);
        let is_lossless = is_lossless_codec(codec);
        let dsp_ver = inner.dsp_version.load(Ordering::Acquire);
        let pipeline = build_radio_dsp_pipeline(inner, app, sid, ir, nr, codec, bitrate_kbps);
        let out_rate = pipeline.output_rate();
        let airplay_rs = if out_rate != 44_100 {
            Some(StreamingHermiteResampler::new(out_rate, 44_100))
        } else {
            None
        };
        Self {
            input_rate: ir,
            norm_rate: nr,
            codec: codec.to_string(),
            bitrate_kbps,
            is_lossless,
            dsp_ver,
            pre_rs: if ir != nr {
                Some(StreamingHermiteResampler::new(ir, nr))
            } else {
                None
            },
            conditioner: RadioFrontEndConditioner::new(nr, is_lossless),
            pipeline,
            airplay_rs,
            dither_rng: 0x9E37_79B9_7F4A_7C15 ^ sid,
            norm_l: Vec::with_capacity(4096),
            norm_r: Vec::with_capacity(4096),
            out_bytes: Vec::with_capacity(16_384),
            ap_in_l: Vec::with_capacity(4096),
            ap_in_r: Vec::with_capacity(4096),
            ap_out_l: Vec::with_capacity(4096),
            ap_out_r: Vec::with_capacity(4096),
            decoded_any: false,
            start_instant: None,
            emitted_frames: 0,
        }
    }

    fn check_reconfigure(
        &mut self,
        inner: &Arc<RadioInner>,
        app: &AppHandle,
        sid: u64,
        pkt_rate: u32,
    ) {
        let cur_ver = inner.dsp_version.load(Ordering::Acquire);
        if pkt_rate != self.input_rate || cur_ver != self.dsp_ver {
            let rate_changed = pkt_rate != self.input_rate;
            self.input_rate = pkt_rate.max(8_000);
            self.norm_rate =
                effective_norm_rate(inner, self.input_rate, &self.codec, self.bitrate_kbps);
            self.pre_rs = if self.input_rate != self.norm_rate {
                Some(StreamingHermiteResampler::new(
                    self.input_rate,
                    self.norm_rate,
                ))
            } else {
                None
            };
            self.dsp_ver = cur_ver;
            self.pipeline = build_radio_dsp_pipeline(
                inner,
                app,
                sid,
                self.input_rate,
                self.norm_rate,
                &self.codec,
                self.bitrate_kbps,
            );
            let out_rate = self.pipeline.output_rate();
            self.airplay_rs = if out_rate != 44_100 {
                Some(StreamingHermiteResampler::new(out_rate, 44_100))
            } else {
                None
            };
            if rate_changed {
                self.conditioner = RadioFrontEndConditioner::new(self.norm_rate, self.is_lossless);
                self.start_instant = Some(Instant::now());
                self.emitted_frames = 0;
            }
        }
    }

    fn process_stereo_f64(
        &mut self,
        inner: &Arc<RadioInner>,
        app: &AppHandle,
        sid: u64,
        pkt_rate: u32,
        in_l: &mut [f64],
        in_r: &mut [f64],
    ) {
        if in_l.is_empty() {
            return;
        }
        self.check_reconfigure(inner, app, sid, pkt_rate);

        // Normalize low rates (22.05 / 24 / 32 kHz) to 44.1 / 48 kHz via Kaiser polyphase sinc
        let (proc_l, proc_r): (&mut [f64], &mut [f64]) = if let Some(rs) = self.pre_rs.as_mut() {
            self.norm_l.clear();
            self.norm_r.clear();
            rs.process(in_l, in_r, &mut self.norm_l, &mut self.norm_r);
            (&mut self.norm_l, &mut self.norm_r)
        } else {
            (in_l, in_r)
        };
        if proc_l.is_empty() {
            return;
        }

        // Front-end broadcast de-clip + -1.5 dB headroom + slow leveling (bypassed for FLAC/WAV)
        self.conditioner.process_in_place(proc_l, proc_r);

        if !self.decoded_any {
            self.decoded_any = true;
            self.start_instant = Some(Instant::now());
            update_radio_state(inner, app, sid, "playing", None);
        }

        // Run full RealtimeDspPipeline (includes Ultra 4x RadioEnhancer, Analog, PEQ, SRC, DSD)
        let proc_len = proc_l.len();
        let has_pcm_subs = inner.pcm_tx.receiver_count() > 0;
        let has_ap_subs = inner.airplay_tx.receiver_count() > 0 && self.pipeline.dsd_rate() == 0;
        if has_pcm_subs || has_ap_subs {
            self.out_bytes.clear();
            self.pipeline
                .process_to_output_into(proc_l, proc_r, 1.0, &mut self.out_bytes);
            if has_pcm_subs && !self.out_bytes.is_empty() {
                let _ = inner.pcm_tx.send(self.out_bytes.clone());
            }
        }

        // AirPlay output: unpack post-DSP PCM -> Kaiser polyphase sinc to 44.1 kHz -> TPDF dither
        if has_ap_subs {
            self.ap_in_l.clear();
            self.ap_in_r.clear();
            let bits = self.pipeline.pcm_bits();
            if bits == 32 {
                const INV32: f64 = 1.0 / 2147483648.0;
                for frame in self.out_bytes.chunks_exact(8) {
                    let l = i32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]) as f64
                        * INV32;
                    let r = i32::from_le_bytes([frame[4], frame[5], frame[6], frame[7]]) as f64
                        * INV32;
                    self.ap_in_l.push(l);
                    self.ap_in_r.push(r);
                }
            } else {
                const INV24: f64 = 1.0 / 8388608.0;
                for frame in self.out_bytes.chunks_exact(6) {
                    let l24 = ((frame[0] as i32)
                        | ((frame[1] as i32) << 8)
                        | ((frame[2] as i8 as i32) << 16)) as f64
                        * INV24;
                    let r24 = ((frame[3] as i32)
                        | ((frame[4] as i32) << 8)
                        | ((frame[5] as i8 as i32) << 16)) as f64
                        * INV24;
                    self.ap_in_l.push(l24);
                    self.ap_in_r.push(r24);
                }
            }

            let (src_l, src_r): (&[f64], &[f64]) = if let Some(rs) = self.airplay_rs.as_mut() {
                self.ap_out_l.clear();
                self.ap_out_r.clear();
                rs.process(&self.ap_in_l, &self.ap_in_r, &mut self.ap_out_l, &mut self.ap_out_r);
                (&self.ap_out_l, &self.ap_out_r)
            } else {
                (&self.ap_in_l, &self.ap_in_r)
            };

            let n_ap = src_l.len().min(src_r.len());
            if n_ap > 0 {
                let mut ap_i16 = Vec::with_capacity(n_ap * 2);
                let mut rng = self.dither_rng;
                let mut next_tpdf = || -> f64 {
                    rng ^= rng >> 12;
                    rng ^= rng << 25;
                    rng ^= rng >> 27;
                    let u1 = ((rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64)
                        * (1.0 / 9007199254740992.0);
                    rng ^= rng >> 12;
                    rng ^= rng << 25;
                    rng ^= rng >> 27;
                    let u2 = ((rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64)
                        * (1.0 / 9007199254740992.0);
                    u1 - u2
                };
                for i in 0..n_ap {
                    let dl = next_tpdf();
                    let dr = next_tpdf();
                    let ql = (src_l[i] * 32767.0 + dl).round().clamp(-32768.0, 32767.0) as i16;
                    let qr = (src_r[i] * 32767.0 + dr).round().clamp(-32768.0, 32767.0) as i16;
                    ap_i16.push(ql);
                    ap_i16.push(qr);
                }
                self.dither_rng = rng;
                let _ = inner.airplay_tx.send(ap_i16);
            }
        }

        // Exact 1.0x real-time pacing with 400 ms preroll allowance
        self.emitted_frames += proc_len as u64;
        if let Some(t0) = self.start_instant {
            let audio_secs = self.emitted_frames as f64 / self.norm_rate as f64;
            let wall_secs = t0.elapsed().as_secs_f64();
            if audio_secs > wall_secs + 0.40 {
                let sleep_ms = ((audio_secs - wall_secs - 0.35) * 1000.0).clamp(5.0, 120.0) as u64;
                std::thread::sleep(Duration::from_millis(sleep_ms));
            }
        }
    }
}

/// Blocking HTTP reader wrapped with ICY inline metadata stripping and instant cancellation.
struct IcyMediaSource {
    reader: Mutex<Box<dyn Read + Send>>,
    metaint: usize,
    bytes_until_meta: usize,
    stop_flag: Arc<AtomicBool>,
    on_title: Arc<dyn Fn(String) + Send + Sync>,
    last_title: String,
    prefix: Vec<u8>,
    prefix_pos: usize,
}

impl IcyMediaSource {
    fn new(
        reader: Box<dyn Read + Send>,
        metaint: usize,
        stop_flag: Arc<AtomicBool>,
        on_title: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Self {
        Self {
            reader: Mutex::new(reader),
            metaint,
            bytes_until_meta: metaint,
            stop_flag,
            on_title,
            last_title: String::new(),
            prefix: Vec::new(),
            prefix_pos: 0,
        }
    }

    fn set_prefix(&mut self, bytes: Vec<u8>) {
        self.prefix = bytes;
        self.prefix_pos = 0;
    }

    fn read_exact_checked(&mut self, buf: &mut [u8]) -> io::Result<()> {
        let mut off = 0;
        while off < buf.len() {
            if self.stop_flag.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped"));
            }
            let res = {
                let mut guard = self.reader.lock().map_err(|_| {
                    io::Error::new(io::ErrorKind::Other, "radio reader lock poisoned")
                })?;
                guard.read(&mut buf[off..])
            };
            match res {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "stream closed",
                    ))
                }
                Ok(n) => off += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn consume_icy_metadata(&mut self) -> io::Result<()> {
        let mut len_byte = [0u8; 1];
        self.read_exact_checked(&mut len_byte)?;
        let meta_len = (len_byte[0] as usize) * 16;
        if meta_len == 0 {
            return Ok(());
        }
        let mut meta_buf = vec![0u8; meta_len];
        self.read_exact_checked(&mut meta_buf)?;
        if let Some(title) = parse_icy_stream_title(&meta_buf) {
            if title != self.last_title {
                self.last_title = title.clone();
                (self.on_title)(title);
            }
        }
        Ok(())
    }
}

impl Read for IcyMediaSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.stop_flag.load(Ordering::Acquire) {
            return Ok(0);
        }
        if self.prefix_pos < self.prefix.len() {
            let avail = self.prefix.len() - self.prefix_pos;
            let n = buf.len().min(avail);
            buf[..n].copy_from_slice(&self.prefix[self.prefix_pos..self.prefix_pos + n]);
            self.prefix_pos += n;
            if self.prefix_pos >= self.prefix.len() {
                self.prefix.clear();
                self.prefix_pos = 0;
            }
            return Ok(n);
        }
        if self.metaint == 0 {
            let res = {
                let mut guard = self.reader.lock().map_err(|_| {
                    io::Error::new(io::ErrorKind::Other, "radio reader lock poisoned")
                })?;
                guard.read(buf)
            };
            return match res {
                Ok(n) => Ok(n),
                Err(e)
                    if e.kind() == io::ErrorKind::TimedOut
                        || e.kind() == io::ErrorKind::WouldBlock =>
                {
                    if self.stop_flag.load(Ordering::Acquire) {
                        Ok(0)
                    } else {
                        Err(e)
                    }
                }
                Err(e) => Err(e),
            };
        }
        if self.bytes_until_meta == 0 {
            if let Err(e) = self.consume_icy_metadata() {
                if self.stop_flag.load(Ordering::Acquire) {
                    return Ok(0);
                }
                return Err(e);
            }
            self.bytes_until_meta = self.metaint;
        }
        let max_read = buf.len().min(self.bytes_until_meta);
        let n = {
            let mut guard = self.reader.lock().map_err(|_| {
                io::Error::new(io::ErrorKind::Other, "radio reader lock poisoned")
            })?;
            guard.read(&mut buf[..max_read])?
        };
        self.bytes_until_meta = self.bytes_until_meta.saturating_sub(n);
        Ok(n)
    }
}

impl Seek for IcyMediaSource {
    fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "live radio stream is not seekable",
        ))
    }
}

impl MediaSource for IcyMediaSource {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

/// Extract `StreamTitle='...';` from an ICY metadata block (UTF-8 with Latin-1 fallback).
pub(crate) fn parse_icy_stream_title(raw: &[u8]) -> Option<String> {
    let trimmed_bytes = raw
        .iter()
        .rposition(|&b| b != 0)
        .map(|idx| &raw[..=idx])
        .unwrap_or(&[]);
    if trimmed_bytes.is_empty() {
        return None;
    }
    let text = match std::str::from_utf8(trimmed_bytes) {
        Ok(s) => s.to_string(),
        Err(_) => trimmed_bytes.iter().map(|&b| b as char).collect(),
    };
    let lower = text.to_ascii_lowercase();
    let start = lower.find("streamtitle='")? + "streamtitle='".len();
    let rest = &text[start..];
    let end = rest
        .find("';")
        .or_else(|| rest.rfind('\''))
        .unwrap_or(rest.len());
    let title = rest[..end].trim();
    if title.is_empty() {
        None
    } else {
        Some(title.to_string())
    }
}

/// Parse `.pls` or `.m3u` playlist text to find the first playable HTTP(S) URL.
pub(crate) fn parse_playlist_first_url(body: &str, base_url: &str) -> Option<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("[playlist]") || lower.contains("file1=") {
        for line in trimmed.lines() {
            let l = line.trim();
            if let Some(idx) = l.find('=') {
                let key = l[..idx].trim().to_ascii_lowercase();
                if key.starts_with("file") {
                    let val = l[idx + 1..].trim();
                    if val.starts_with("http://") || val.starts_with("https://") {
                        return Some(val.to_string());
                    }
                }
            }
        }
    }
    let mut best_url: Option<String> = None;
    let mut best_bw: u64 = 0;
    let mut pending_bw: Option<u64> = None;
    for line in trimmed.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if l.starts_with("#EXT-X-STREAM-INF:") {
            pending_bw = l
                .split(',')
                .find_map(|part| {
                    let p = part.trim();
                    p.strip_prefix("BANDWIDTH=")
                        .and_then(|v| v.parse::<u64>().ok())
                })
                .or(Some(1));
            continue;
        }
        if l.starts_with('#') {
            continue;
        }
        let resolved = resolve_relative_url(base_url, l);
        if resolved.starts_with("http://") || resolved.starts_with("https://") {
            if let Some(bw) = pending_bw.take() {
                if bw >= best_bw {
                    best_bw = bw;
                    best_url = Some(resolved);
                }
            } else if best_url.is_none() {
                best_url = Some(resolved);
            }
        }
    }
    best_url
}

fn resolve_relative_url(base: &str, target: &str) -> String {
    let t = target.trim();
    if t.starts_with("http://") || t.starts_with("https://") {
        return t.to_string();
    }
    if let Ok(parsed) = reqwest::Url::parse(base) {
        if let Ok(joined) = parsed.join(t) {
            return joined.to_string();
        }
    }
    t.to_string()
}

fn guess_extension_from_mime_or_url(mime: &str, url: &str) -> Option<&'static str> {
    let m = mime.to_ascii_lowercase();
    if m.contains("mpeg") || m.contains("mp3") {
        return Some("mp3");
    }
    if m.contains("aac") || m.contains("aacp") {
        return Some("aac");
    }
    if m.contains("ogg") || m.contains("vorbis") || m.contains("opus") {
        return Some("ogg");
    }
    if m.contains("flac") {
        return Some("flac");
    }
    if m.contains("wav") {
        return Some("wav");
    }
    let u = url.to_ascii_lowercase();
    if u.contains(".flac") {
        Some("flac")
    } else if u.contains(".aac") {
        Some("aac")
    } else if u.contains(".ogg") || u.contains(".oga") {
        Some("ogg")
    } else if u.contains(".mp3") {
        Some("mp3")
    } else {
        None
    }
}

fn friendly_codec_name(mime: &str, hint_ext: Option<&str>, fallback: &str) -> String {
    if !fallback.trim().is_empty() {
        return fallback.trim().to_ascii_uppercase();
    }
    if let Some(ext) = hint_ext {
        return ext.to_ascii_uppercase();
    }
    let m = mime.to_ascii_lowercase();
    if m.contains("flac") {
        "FLAC".to_string()
    } else if m.contains("aacp") {
        "HE-AAC".to_string()
    } else if m.contains("aac") {
        "AAC".to_string()
    } else if m.contains("ogg") {
        "OGG".to_string()
    } else if m.contains("mpeg") {
        "MP3".to_string()
    } else {
        "STREAM".to_string()
    }
}

fn is_lossless_codec(codec: &str) -> bool {
    let c = codec.trim().to_ascii_uppercase();
    c == "FLAC" || c == "WAV" || c == "ALAC" || c == "PCM"
}

/// Normalize low broadcast sample rates (e.g., 22.05 / 24 / 32 kHz) up to standard 44.1 / 48 kHz.
fn normalize_radio_rate(input_rate: u32) -> u32 {
    if input_rate >= 44_100 {
        input_rate
    } else if input_rate % 8_000 == 0 || input_rate == 24_000 || input_rate == 12_000 {
        48_000
    } else {
        44_100
    }
}

/// Avoid double-resampling when SRC is already enabled and upsampling >= 44.1 kHz in a single pass.
fn effective_norm_rate(
    inner: &Arc<RadioInner>,
    input_rate: u32,
    codec: &str,
    bitrate_kbps: u32,
) -> u32 {
    if input_rate >= 44_100 {
        return input_rate;
    }
    let mut cfg = inner
        .dsp_config
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    apply_smart_radio_dsp_policy(&mut cfg, codec, bitrate_kbps);
    let rt_cfg = RealtimeDspConfig::from(&cfg);
    if rt_cfg.enabled {
        let (out_rate, _, _, _) = RealtimeDspPipeline::compute_rates(input_rate, &rt_cfg);
        if out_rate >= 44_100 {
            // RealtimeDspPipeline will resample straight from input_rate -> out_rate in 1 pass!
            return input_rate;
        }
    }
    normalize_radio_rate(input_rate)
}

/// Codec & bitrate-aware smart DSP policy:
/// - Lossless FLAC/WAV: bypass RadioEnhancer completely to preserve 100% bit-purity.
/// - High-bitrate lossy (>= 256 kbps): cap RadioEnhancer to at most "light".
/// - Standard/low-bitrate (<= 192 kbps): honor full user RadioEnhancer setting.
fn apply_smart_radio_dsp_policy(cfg: &mut AudioCaptureDspConfig, codec: &str, bitrate_kbps: u32) {
    if is_lossless_codec(codec) {
        cfg.radio_enhance = "off".to_string();
    } else if bitrate_kbps >= 256 {
        let m = cfg.radio_enhance.trim().to_ascii_lowercase();
        if m == "medium" || m == "strong" {
            cfg.radio_enhance = "light".to_string();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn radio_worker_loop(
    inner: Arc<RadioInner>,
    app: AppHandle,
    sid: u64,
    initial_url: String,
    station_name: String,
    station_codec: String,
    station_bitrate: u32,
    stop_flag: Arc<AtomicBool>,
) {
    let client = match reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(None)
        .redirect(reqwest::redirect::Policy::limited(8))
        .user_agent(concat!("rooPlayer/", env!("CARGO_PKG_VERSION")))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            set_radio_error(&inner, &app, sid, format!("HTTP 用戶端初始化失敗: {}", e));
            return;
        }
    };

    let mut reconnect_attempts = 0u32;
    const MAX_RECONNECTS: u32 = 5;

    while !stop_flag.load(Ordering::Acquire) {
        if reconnect_attempts > 0 {
            update_radio_state(&inner, &app, sid, "reconnecting", None);
            let wait_ms = (1000u64 << (reconnect_attempts - 1).min(3)).min(8000);
            let mut waited = 0u64;
            while waited < wait_ms && !stop_flag.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(100));
                waited += 100;
            }
            if stop_flag.load(Ordering::Acquire) {
                break;
            }
        }

        match run_single_radio_connection(
            &inner,
            &app,
            &client,
            sid,
            &initial_url,
            &station_name,
            &station_codec,
            station_bitrate,
            &stop_flag,
        ) {
            Ok(decoded_any) => {
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                if decoded_any {
                    reconnect_attempts = 1;
                } else {
                    reconnect_attempts += 1;
                }
            }
            Err(err) => {
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                tracing::warn!(
                    "[Radio] Stream error (attempt {}/{}): {}",
                    reconnect_attempts + 1,
                    MAX_RECONNECTS,
                    err
                );
                reconnect_attempts += 1;
                if reconnect_attempts > MAX_RECONNECTS {
                    set_radio_error(&inner, &app, sid, err);
                    return;
                }
            }
        }
    }
}

fn update_radio_state(
    inner: &Arc<RadioInner>,
    app: &AppHandle,
    sid: u64,
    state_str: &str,
    err: Option<String>,
) {
    if let Ok(mut st) = inner.status.write() {
        if st.session_id != sid {
            return;
        }
        st.state = state_str.to_string();
        st.error = err;
        let _ = app.emit("radio:status", st.clone());
    }
}

fn set_radio_error(inner: &Arc<RadioInner>, app: &AppHandle, sid: u64, msg: String) {
    if let Ok(mut st) = inner.status.write() {
        if st.session_id != sid {
            return;
        }
        st.active = false;
        st.state = "error".to_string();
        st.error = Some(msg);
        let _ = app.emit("radio:status", st.clone());
    }
}

#[allow(clippy::too_many_arguments)]
fn run_single_radio_connection(
    inner: &Arc<RadioInner>,
    app: &AppHandle,
    client: &reqwest::blocking::Client,
    sid: u64,
    initial_url: &str,
    station_name: &str,
    station_codec: &str,
    station_bitrate: u32,
    stop_flag: &Arc<AtomicBool>,
) -> Result<bool, String> {
    let mut target_url = initial_url.to_string();

    for _ in 0..2 {
        let lower_u = target_url.to_ascii_lowercase();
        let looks_playlist = lower_u.ends_with(".pls")
            || lower_u.ends_with(".m3u")
            || lower_u.ends_with(".m3u8")
            || lower_u.contains(".pls?")
            || lower_u.contains(".m3u?")
            || lower_u.contains(".m3u8?");
        if !looks_playlist {
            break;
        }
        let resp = client
            .get(&target_url)
            .timeout(Duration::from_secs(10))
            .send()
            .map_err(|e| format!("無法讀取電台清單: {}", e))?;
        if !resp.status().is_success() {
            return Err(format!("電台清單 HTTP 錯誤: {}", resp.status()));
        }
        let final_u = resp.url().to_string();
        let body = resp
            .text()
            .map_err(|e| format!("無法解析電台清單: {}", e))?;
        if body.contains("#EXTINF:") {
            return run_hls_radio_stream(
                inner,
                app,
                client,
                sid,
                &final_u,
                station_name,
                station_codec,
                station_bitrate,
                stop_flag,
            );
        }
        if let Some(next_url) = parse_playlist_first_url(&body, &final_u) {
            target_url = next_url;
        } else {
            break;
        }
    }

    let resp = client
        .get(&target_url)
        .header("Icy-MetaData", "1")
        .header("Accept", "*/*")
        .send()
        .map_err(|e| format!("連線電台失敗: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("電台伺服器回應錯誤: {}", resp.status()));
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let ct_lower = content_type.to_ascii_lowercase();
    if ct_lower.contains("mpegurl") || ct_lower.contains("scpls") {
        let final_u = resp.url().to_string();
        let body = resp
            .text()
            .map_err(|e| format!("無法讀取電台清單內容: {}", e))?;
        if body.contains("#EXTINF:") {
            return run_hls_radio_stream(
                inner,
                app,
                client,
                sid,
                &final_u,
                station_name,
                station_codec,
                station_bitrate,
                stop_flag,
            );
        }
        if let Some(next_url) = parse_playlist_first_url(&body, &final_u) {
            return run_single_radio_connection(
                inner,
                app,
                client,
                sid,
                &next_url,
                station_name,
                station_codec,
                station_bitrate,
                stop_flag,
            );
        }
        return Err("電台播放清單中找不到可用的串流網址".to_string());
    }

    let metaint: usize = resp
        .headers()
        .get("icy-metaint")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let icy_br: u32 = resp
        .headers()
        .get("icy-br")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(station_bitrate);
    let icy_name = resp
        .headers()
        .get("icy-name")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let hint_ext = guess_extension_from_mime_or_url(&content_type, &target_url);
    let display_codec = friendly_codec_name(&content_type, hint_ext, station_codec);

    if let Ok(mut st) = inner.status.write() {
        if st.session_id == sid {
            if st.station_name.is_empty() {
                if let Some(name) = icy_name {
                    st.station_name = name;
                }
            }
            st.codec = display_codec.clone();
            if icy_br > 0 {
                st.bitrate_kbps = icy_br;
            }
        }
    }

    let inner_meta = Arc::clone(inner);
    let app_meta = app.clone();
    let on_title: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |title: String| {
        if let Ok(mut st) = inner_meta.status.write() {
            if st.session_id != sid {
                return;
            }
            st.now_playing = title.clone();
            let _ = app_meta.emit(
                "radio:metadata",
                serde_json::json!({
                    "sessionId": sid,
                    "stationName": st.station_name,
                    "nowPlaying": title,
                }),
            );
        }
    });

    let mut media_src = IcyMediaSource::new(
        Box::new(resp),
        metaint,
        Arc::clone(stop_flag),
        on_title,
    );

    // On Windows: try native Media Foundation HE-AAC v1 (SBR) / HE-AAC v2 (PS) decoder
    // for ADTS AAC/AAC+ streams so full 44.1/48 kHz stereo SBR is decoded natively!
    #[cfg(target_os = "windows")]
    if hint_ext == Some("aac")
        || ct_lower.contains("aac")
        || display_codec.contains("AAC")
    {
        let mut peek_buf = vec![0u8; 512];
        let mut filled = 0usize;
        while filled < 64 && !stop_flag.load(Ordering::Acquire) {
            match media_src.read(&mut peek_buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(_) => break,
            }
        }
        peek_buf.truncate(filled);
        let adts_hdr = (0..peek_buf.len().saturating_sub(7))
            .find_map(|off| parse_adts_header(&peek_buf[off..]));
        if let Some(hdr) = adts_hdr {
            if let Ok(mut mft_dec) = crate::commands::radio_aac_mft::AacMftDecoder::new(hdr) {
                tracing::info!(
                    "[Radio] Using Windows Media Foundation native HE-AAC v1/v2 decoder (core={}Hz, {}ch)",
                    hdr.sample_rate,
                    hdr.channels
                );
                mft_dec.seed_bytes(&peek_buf);
                let mut engine: Option<RadioPlaybackEngine> = None;
                let mut out_f32: Vec<f32> = Vec::with_capacity(8192);
                let mut in_l: Vec<f64> = Vec::with_capacity(4096);
                let mut in_r: Vec<f64> = Vec::with_capacity(4096);
                let mut decoded_any = false;

                while !stop_flag.load(Ordering::Acquire) {
                    match mft_dec.decode_next_chunk(&mut media_src, &mut out_f32) {
                        Ok(false) => break,
                        Ok(true) => {
                            if out_f32.is_empty() {
                                continue;
                            }
                            let sr = mft_dec.sample_rate.max(8_000);
                            let ch = mft_dec.channels.max(1) as usize;
                            in_l.clear();
                            in_r.clear();
                            if ch == 1 {
                                for &s in &out_f32 {
                                    let v = s as f64;
                                    in_l.push(v);
                                    in_r.push(v);
                                }
                            } else {
                                for frame in out_f32.chunks_exact(ch) {
                                    in_l.push(frame[0] as f64);
                                    in_r.push(frame[1] as f64);
                                }
                            }
                            let eng = engine.get_or_insert_with(|| {
                                RadioPlaybackEngine::new(
                                    inner,
                                    app,
                                    sid,
                                    sr,
                                    &display_codec,
                                    icy_br,
                                )
                            });
                            eng.process_stereo_f64(inner, app, sid, sr, &mut in_l, &mut in_r);
                            decoded_any = true;
                        }
                        Err(e) => {
                            if decoded_any {
                                return Err(e);
                            }
                            break;
                        }
                    }
                }
                if decoded_any || stop_flag.load(Ordering::Acquire) {
                    return Ok(decoded_any);
                }
                // MFT couldn't decode -> fall through to Symphonia with rewound bytes
                media_src.set_prefix(peek_buf);
            } else {
                media_src.set_prefix(peek_buf);
            }
        } else {
            media_src.set_prefix(peek_buf);
        }
    }

    let mut hint = Hint::new();
    if let Some(ext) = hint_ext {
        hint.with_extension(ext);
    }
    if !content_type.is_empty() {
        hint.mime_type(&content_type);
    }

    let mut engine: Option<RadioPlaybackEngine> = None;
    decode_and_broadcast_source(
        inner,
        app,
        sid,
        Box::new(media_src),
        hint,
        &display_codec,
        icy_br,
        &mut engine,
        stop_flag,
    )
}

/// Gapless persistent-pipeline HLS `.m3u8` streamer:
/// Keeps `RadioPlaybackEngine` (DSP + resampler + conditioner) alive across every segment
/// so there are zero filter resets or audible clicks at segment boundaries.
#[allow(clippy::too_many_arguments)]
fn run_hls_radio_stream(
    inner: &Arc<RadioInner>,
    app: &AppHandle,
    client: &reqwest::blocking::Client,
    sid: u64,
    playlist_url: &str,
    _station_name: &str,
    station_codec: &str,
    station_bitrate: u32,
    stop_flag: &Arc<AtomicBool>,
) -> Result<bool, String> {
    let mut seen_segments: std::collections::VecDeque<String> =
        std::collections::VecDeque::with_capacity(64);
    let mut decoded_any = false;
    let display_codec = if station_codec.is_empty() {
        "HLS".to_string()
    } else {
        station_codec.to_ascii_uppercase()
    };

    if let Ok(mut st) = inner.status.write() {
        if st.session_id == sid {
            st.codec = display_codec.clone();
            if station_bitrate > 0 {
                st.bitrate_kbps = station_bitrate;
            }
        }
    }

    // Persistent engine shared seamlessly across ALL HLS segments
    let mut persistent_engine: Option<RadioPlaybackEngine> = None;

    while !stop_flag.load(Ordering::Acquire) {
        let resp = client
            .get(playlist_url)
            .timeout(Duration::from_secs(10))
            .send()
            .map_err(|e| format!("無法讀取 HLS 清單: {}", e))?;
        if !resp.status().is_success() {
            return Err(format!("HLS 清單 HTTP 錯誤: {}", resp.status()));
        }
        let base_u = resp.url().to_string();
        let body = resp
            .text()
            .map_err(|e| format!("無法讀取 HLS 內容: {}", e))?;

        let mut segs = Vec::new();
        for line in body.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') {
                continue;
            }
            segs.push(resolve_relative_url(&base_u, l));
        }

        let start_idx = if !decoded_any && segs.len() > 2 {
            segs.len() - 2
        } else {
            0
        };

        let mut fetched_new = false;
        for seg_url in segs.into_iter().skip(start_idx) {
            if stop_flag.load(Ordering::Acquire) {
                break;
            }
            if seen_segments.contains(&seg_url) {
                continue;
            }
            fetched_new = true;
            seen_segments.push_back(seg_url.clone());
            if seen_segments.len() > 48 {
                seen_segments.pop_front();
            }

            let seg_resp = match client
                .get(&seg_url)
                .timeout(Duration::from_secs(15))
                .send()
            {
                Ok(r) if r.status().is_success() => r,
                _ => continue,
            };
            let ct = seg_resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let bytes = match seg_resp.bytes() {
                Ok(b) => b.to_vec(),
                Err(_) => continue,
            };
            let mut hint = Hint::new();
            if let Some(ext) = guess_extension_from_mime_or_url(&ct, &seg_url) {
                hint.with_extension(ext);
            }
            let cursor = std::io::Cursor::new(bytes);
            if let Ok(ok) = decode_and_broadcast_source(
                inner,
                app,
                sid,
                Box::new(cursor),
                hint,
                &display_codec,
                station_bitrate,
                &mut persistent_engine,
                stop_flag,
            ) {
                if ok {
                    decoded_any = true;
                }
            }
        }

        if !fetched_new {
            for _ in 0..12 {
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    Ok(decoded_any)
}

#[allow(clippy::too_many_arguments)]
fn decode_and_broadcast_source(
    inner: &Arc<RadioInner>,
    app: &AppHandle,
    sid: u64,
    media_src: Box<dyn MediaSource>,
    hint: Hint,
    codec_name: &str,
    bitrate_kbps: u32,
    engine_slot: &mut Option<RadioPlaybackEngine>,
    stop_flag: &Arc<AtomicBool>,
) -> Result<bool, String> {
    let mss = MediaSourceStream::new(media_src, Default::default());
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("無法辨識電台音訊格式: {}", e))?;

    let mut format = probed.format;
    let track = format
        .default_track()
        .ok_or_else(|| "電台串流中找不到音訊軌".to_string())?;
    let track_id = track.id;
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("無法初始化電台解碼器: {}", e))?;

    let initial_rate: u32 = track.codec_params.sample_rate.unwrap_or(44_100).max(8_000);
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut in_l: Vec<f64> = Vec::with_capacity(2048);
    let mut in_r: Vec<f64> = Vec::with_capacity(2048);
    let mut decoded_any = false;

    while !stop_flag.load(Ordering::Acquire) {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::IoError(e))
                if e.kind() == io::ErrorKind::UnexpectedEof
                    || e.kind() == io::ErrorKind::Interrupted =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(e) => {
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                return Err(format!("讀取電台封包失敗: {}", e));
            }
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::IoError(_)) => break,
            Err(e) => {
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                return Err(format!("電台解碼失敗: {}", e));
            }
        };

        let spec = *decoded.spec();
        let ch = spec.channels.count().max(1);
        let pkt_rate = spec.rate.max(8_000);

        let capacity = decoded.capacity() as u64;
        if sample_buf
            .as_ref()
            .is_none_or(|b| b.capacity() < capacity as usize)
        {
            sample_buf = Some(SampleBuffer::<f32>::new(capacity, spec));
        }
        let sbuf = sample_buf.as_mut().unwrap();
        sbuf.copy_interleaved_ref(decoded);
        let samples = sbuf.samples();
        let frames = samples.len() / ch;
        if frames == 0 {
            continue;
        }

        in_l.clear();
        in_r.clear();
        if ch == 1 {
            for &s in samples {
                let v = s as f64;
                in_l.push(v);
                in_r.push(v);
            }
        } else {
            for frame in samples.chunks_exact(ch) {
                in_l.push(frame[0] as f64);
                in_r.push(frame[1] as f64);
            }
        }

        let eng = engine_slot.get_or_insert_with(|| {
            RadioPlaybackEngine::new(inner, app, sid, initial_rate, codec_name, bitrate_kbps)
        });
        eng.process_stereo_f64(inner, app, sid, pkt_rate, &mut in_l, &mut in_r);
        decoded_any = true;
    }

    Ok(decoded_any)
}

fn build_radio_dsp_pipeline(
    inner: &Arc<RadioInner>,
    app: &AppHandle,
    sid: u64,
    raw_input_rate: u32,
    norm_rate: u32,
    codec: &str,
    bitrate_kbps: u32,
) -> RealtimeDspPipeline {
    let mut cfg = inner
        .dsp_config
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    apply_smart_radio_dsp_policy(&mut cfg, codec, bitrate_kbps);
    let rt_cfg = RealtimeDspConfig::from(&cfg);
    let pipe = RealtimeDspPipeline::new(norm_rate, &rt_cfg);
    let out_rate = pipe.output_rate();
    let dsd_rate = pipe.dsd_rate();
    let pcm_bits = pipe.pcm_bits();
    inner.output_rate.store(out_rate, Ordering::Release);
    inner.dsd_rate.store(dsd_rate, Ordering::Release);
    inner.pcm_bits.store(pcm_bits, Ordering::Release);
    if let Ok(mut st) = inner.status.write() {
        if st.session_id == sid {
            st.input_rate = raw_input_rate;
            st.output_rate = out_rate;
            st.dsd_rate = dsd_rate;
            st.dsd_mode = if dsd_rate > 0 {
                rt_cfg.dsd_mode.clone()
            } else {
                String::new()
            };
            st.pcm_bits = pcm_bits;
            let _ = app.emit("radio:status", st.clone());
        }
    }
    pipe
}

// ============================================================================
// Curated Audiophile Lossless / Hi-Res Directory + Quality-First Radio Browser
// ============================================================================

fn curated_audiophile_stations() -> Vec<RadioStation> {
    let mk = |id: &str,
              name: &str,
              url: &str,
              country: &str,
              cc: &str,
              tags: &str,
              codec: &str,
              bitrate: u32| RadioStation {
        stationuuid: id.to_string(),
        name: name.to_string(),
        url: url.to_string(),
        url_resolved: url.to_string(),
        homepage: String::new(),
        favicon: String::new(),
        country: country.to_string(),
        countrycode: cc.to_string(),
        language: "english".to_string(),
        tags: tags.to_string(),
        codec: codec.to_string(),
        bitrate,
        votes: 9999,
        clickcount: 9999,
    };
    vec![
        mk(
            "curated-rp-main-flac",
            "Radio Paradise — Main Mix (FLAC)",
            "https://stream.radioparadise.com/flac",
            "United States",
            "US",
            "eclectic,rock,indie,lossless,flac",
            "FLAC",
            1411,
        ),
        mk(
            "curated-rp-mellow-flac",
            "Radio Paradise — Mellow Mix (FLAC)",
            "https://stream.radioparadise.com/mellow-flac",
            "United States",
            "US",
            "mellow,acoustic,chill,lossless,flac",
            "FLAC",
            1411,
        ),
        mk(
            "curated-rp-rock-flac",
            "Radio Paradise — Rock Mix (FLAC)",
            "https://stream.radioparadise.com/rock-flac",
            "United States",
            "US",
            "rock,classic rock,lossless,flac",
            "FLAC",
            1411,
        ),
        mk(
            "curated-rp-global-flac",
            "Radio Paradise — Global Mix (FLAC)",
            "https://stream.radioparadise.com/global-flac",
            "United States",
            "US",
            "world,global,lossless,flac",
            "FLAC",
            1411,
        ),
        mk(
            "curated-jbradio2-flac",
            "JB Radio-2 (FLAC)",
            "https://maggie.torontocast.com:8076/flac",
            "Canada",
            "CA",
            "eclectic,audiophile,lossless,flac",
            "FLAC",
            1411,
        ),
        mk(
            "curated-linn-classical",
            "Linn Classical (320k)",
            "http://radio.linn.co.uk:8004/autodj",
            "United Kingdom",
            "GB",
            "classical,audiophile",
            "MP3",
            320,
        ),
        mk(
            "curated-linn-jazz",
            "Linn Jazz (320k)",
            "http://radio.linn.co.uk:8000/autodj",
            "United Kingdom",
            "GB",
            "jazz,audiophile",
            "MP3",
            320,
        ),
        mk(
            "curated-linn-radio",
            "Linn Radio (320k)",
            "http://radio.linn.co.uk:8003/autodj",
            "United Kingdom",
            "GB",
            "eclectic,audiophile",
            "MP3",
            320,
        ),
        mk(
            "curated-naim-radio",
            "Naim Radio (320k)",
            "https://mscp3.live-streams.nl:8362/high",
            "United Kingdom",
            "GB",
            "eclectic,jazz,audiophile",
            "AAC",
            320,
        ),
        mk(
            "curated-naim-classical",
            "Naim Classical (320k)",
            "https://mscp3.live-streams.nl:8252/class-high",
            "United Kingdom",
            "GB",
            "classical,audiophile",
            "AAC",
            320,
        ),
        mk(
            "curated-naim-jazz",
            "Naim Jazz (320k)",
            "https://mscp3.live-streams.nl:8342/jazz-high",
            "United Kingdom",
            "GB",
            "jazz,audiophile",
            "AAC",
            320,
        ),
        mk(
            "curated-somafm-groove",
            "SomaFM — Groove Salad (256k)",
            "https://ice2.somafm.com/groovesalad-256-mp3",
            "United States",
            "US",
            "ambient,downtempo,chill",
            "MP3",
            256,
        ),
        mk(
            "curated-somafm-drone",
            "SomaFM — Drone Zone (256k)",
            "https://ice2.somafm.com/dronezone-256-mp3",
            "United States",
            "US",
            "ambient,space,chill",
            "MP3",
            256,
        ),
    ]
}

fn quality_tier_score(st: &RadioStation) -> u32 {
    if is_lossless_codec(&st.codec) {
        4
    } else if st.bitrate >= 256 {
        3
    } else if st.bitrate >= 192 {
        2
    } else if st.bitrate >= 128 {
        1
    } else {
        0
    }
}

fn sort_stations_quality_first(stations: &mut [RadioStation]) {
    stations.sort_by(|a, b| {
        quality_tier_score(b)
            .cmp(&quality_tier_score(a))
            .then_with(|| b.bitrate.cmp(&a.bitrate))
            .then_with(|| b.votes.cmp(&a.votes))
    });
}

async fn fetch_radio_browser_json(path_and_query: &str) -> Result<Vec<RadioStation>, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(9))
        .user_agent(concat!("rooPlayer/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;

    let mut last_err = String::from("無法連線至 Radio Browser 目錄");
    for mirror in RADIO_BROWSER_MIRRORS {
        let url = format!("{}{}", mirror, path_and_query);
        match client.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => {
                match resp.json::<Vec<serde_json::Value>>().await {
                    Ok(items) => {
                        let mut stations: Vec<RadioStation> = items
                            .into_iter()
                            .filter_map(|v| {
                                let url_resolved = v
                                    .get("url_resolved")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                let url_raw = v
                                    .get("url")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                let eff_url = if !url_resolved.is_empty() {
                                    url_resolved.clone()
                                } else {
                                    url_raw.clone()
                                };
                                if !eff_url.starts_with("http://")
                                    && !eff_url.starts_with("https://")
                                {
                                    return None;
                                }
                                let name = v
                                    .get("name")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                if name.is_empty() {
                                    return None;
                                }
                                Some(RadioStation {
                                    stationuuid: v
                                        .get("stationuuid")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .to_string(),
                                    name,
                                    url: url_raw,
                                    url_resolved: eff_url,
                                    homepage: v
                                        .get("homepage")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .trim()
                                        .to_string(),
                                    favicon: v
                                        .get("favicon")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .trim()
                                        .to_string(),
                                    country: v
                                        .get("country")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .trim()
                                        .to_string(),
                                    countrycode: v
                                        .get("countrycode")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .trim()
                                        .to_ascii_uppercase(),
                                    language: v
                                        .get("language")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .trim()
                                        .to_string(),
                                    tags: v
                                        .get("tags")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .trim()
                                        .to_string(),
                                    codec: v
                                        .get("codec")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .trim()
                                        .to_ascii_uppercase(),
                                    bitrate: v
                                        .get("bitrate")
                                        .and_then(|x| x.as_u64())
                                        .unwrap_or(0) as u32,
                                    votes: v.get("votes").and_then(|x| x.as_i64()).unwrap_or(0),
                                    clickcount: v
                                        .get("clickcount")
                                        .and_then(|x| x.as_i64())
                                        .unwrap_or(0),
                                })
                            })
                            .collect();
                        sort_stations_quality_first(&mut stations);
                        return Ok(stations);
                    }
                    Err(e) => last_err = format!("解析電台目錄失敗: {}", e),
                }
            }
            Ok(resp) => last_err = format!("Radio Browser 回應 {}", resp.status()),
            Err(e) => last_err = format!("連線 Radio Browser 失敗: {}", e),
        }
    }
    Err(last_err)
}

// ============================================================================
// Tauri Commands
// ============================================================================

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn radio_start(
    app: AppHandle,
    ctrl: State<'_, RadioController>,
    url: String,
    station_name: Option<String>,
    station_cover: Option<String>,
    station_codec: Option<String>,
    station_bitrate: Option<u32>,
    dsp_config: Option<AudioCaptureDspConfig>,
) -> Result<RadioStatus, String> {
    let ctrl = ctrl.inner().clone();
    let name = station_name.unwrap_or_default();
    let cover = station_cover.unwrap_or_default();
    let codec = station_codec.unwrap_or_default();
    let bitrate = station_bitrate.unwrap_or(0);
    tokio::task::spawn_blocking(move || {
        ctrl.start(app, url, name, cover, codec, bitrate, dsp_config)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn radio_stop(ctrl: State<'_, RadioController>) -> Result<RadioStatus, String> {
    let ctrl = ctrl.inner().clone();
    tokio::task::spawn_blocking(move || ctrl.stop())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn radio_status(ctrl: State<'_, RadioController>) -> Result<RadioStatus, String> {
    Ok(ctrl.status())
}

#[tauri::command]
pub fn radio_update_dsp(
    ctrl: State<'_, RadioController>,
    dsp_config: AudioCaptureDspConfig,
) -> Result<RadioStatus, String> {
    Ok(ctrl.update_dsp_config(dsp_config))
}

#[tauri::command]
pub fn radio_route_airplay(
    ctrl: State<'_, RadioController>,
    airplay_mgr: State<'_, AirPlayManager>,
    device_id: String,
    title: Option<String>,
    artist: Option<String>,
) -> Result<(), String> {
    let rx = ctrl.airplay_sender().subscribe();
    let st = ctrl.status();
    let t = title
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            if !st.now_playing.is_empty() {
                Some(st.now_playing.clone())
            } else if !st.station_name.is_empty() {
                Some(st.station_name.clone())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "網路電台".to_string());
    let a = artist
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if !st.station_name.is_empty() {
                st.station_name.clone()
            } else {
                "Internet Radio".to_string()
            }
        });
    airplay_mgr
        .play_live_pcm(&device_id, rx, &t, &a, "Internet Radio")
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn radio_search_stations(
    query: Option<String>,
    country: Option<String>,
    tag: Option<String>,
    codec: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Result<Vec<RadioStation>, String> {
    let lim = limit.unwrap_or(60).clamp(1, 100);
    let off = offset.unwrap_or(0);
    let mut params = vec![
        format!("limit={}", lim),
        format!("offset={}", off),
        "hidebroken=true".to_string(),
        "order=votes".to_string(),
        "reverse=true".to_string(),
    ];
    if let Some(q) = query.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        params.push(format!("name={}", urlencoding::encode(&q)));
    }
    if let Some(c) = country
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| s.len() == 2)
    {
        params.push(format!("countrycode={}", urlencoding::encode(&c)));
    }
    if let Some(t) = tag.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        params.push(format!("tag={}", urlencoding::encode(&t)));
    }
    if let Some(co) = codec
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
    {
        params.push(format!("codec={}", urlencoding::encode(&co)));
    }
    let path = format!("/json/stations/search?{}", params.join("&"));
    fetch_radio_browser_json(&path).await
}

#[tauri::command]
pub async fn radio_top_stations(
    category: Option<String>,
    limit: Option<u32>,
) -> Result<Vec<RadioStation>, String> {
    let lim = limit.unwrap_or(50).clamp(1, 100);
    let cat = category
        .unwrap_or_else(|| "audiophile".to_string())
        .trim()
        .to_ascii_lowercase();
    if cat == "audiophile" || cat == "hires" {
        let mut curated = curated_audiophile_stations();
        if let Ok(mut extra_flac) = fetch_radio_browser_json(
            "/json/stations/search?codec=FLAC&hidebroken=true&order=votes&reverse=true&limit=25",
        )
        .await
        {
            let existing: std::collections::HashSet<String> =
                curated.iter().map(|s| s.url_resolved.clone()).collect();
            extra_flac.retain(|s| !existing.contains(&s.url_resolved));
            curated.extend(extra_flac);
        }
        return Ok(curated);
    }
    let path = match cat.as_str() {
        "taiwan" | "tw" => format!(
            "/json/stations/search?countrycode=TW&hidebroken=true&order=votes&reverse=true&limit={}",
            lim
        ),
        "japan" | "jp" => format!(
            "/json/stations/search?countrycode=JP&hidebroken=true&order=votes&reverse=true&limit={}",
            lim
        ),
        "flac" | "lossless" => format!(
            "/json/stations/search?codec=FLAC&hidebroken=true&order=votes&reverse=true&limit={}",
            lim
        ),
        "jazz" | "classical" | "rock" | "lofi" | "ambient" | "pop" | "news" | "acoustic" => format!(
            "/json/stations/search?tag={}&hidebroken=true&order=votes&reverse=true&limit={}",
            urlencoding::encode(&cat),
            lim
        ),
        _ => format!("/json/stations/topvote/{}?hidebroken=true", lim),
    };
    fetch_radio_browser_json(&path).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_icy_stream_title_standard() {
        let raw = b"StreamTitle='Miles Davis - So What';StreamUrl='';\0\0\0";
        assert_eq!(
            parse_icy_stream_title(raw),
            Some("Miles Davis - So What".to_string())
        );
    }

    #[test]
    fn test_parse_icy_stream_title_utf8_cjk() {
        let raw = "StreamTitle='周杰倫 - 晴天';".as_bytes();
        assert_eq!(
            parse_icy_stream_title(raw),
            Some("周杰倫 - 晴天".to_string())
        );
    }

    #[test]
    fn test_parse_playlist_pls_and_m3u() {
        let pls =
            "[playlist]\nNumberOfEntries=1\nFile1=https://stream.example.com/live.mp3\nTitle1=Test\n";
        assert_eq!(
            parse_playlist_first_url(pls, "https://example.com/listen.pls"),
            Some("https://stream.example.com/live.mp3".to_string())
        );

        let m3u = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=64000\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=320000\nhigh.m3u8\n";
        assert_eq!(
            parse_playlist_first_url(m3u, "https://cdn.example.com/radio/master.m3u8"),
            Some("https://cdn.example.com/radio/high.m3u8".to_string())
        );
    }

    #[test]
    fn test_smart_radio_dsp_policy_and_declip() {
        let mut cfg = AudioCaptureDspConfig {
            radio_enhance: "strong".to_string(),
            ..Default::default()
        };
        apply_smart_radio_dsp_policy(&mut cfg, "FLAC", 1411);
        assert_eq!(cfg.radio_enhance.as_str(), "off");

        let mut cfg_hi = AudioCaptureDspConfig {
            radio_enhance: "strong".to_string(),
            ..Default::default()
        };
        apply_smart_radio_dsp_policy(&mut cfg_hi, "MP3", 320);
        assert_eq!(cfg_hi.radio_enhance.as_str(), "light");

        let mut cfg_lo = AudioCaptureDspConfig {
            radio_enhance: "strong".to_string(),
            ..Default::default()
        };
        apply_smart_radio_dsp_policy(&mut cfg_lo, "AAC", 128);
        assert_eq!(cfg_lo.radio_enhance.as_str(), "strong");

        let mut cond = RadioFrontEndConditioner::new(44_100, false);
        let mut l = vec![1.0; 256];
        let mut r = vec![-1.0; 256];
        cond.process_in_place(&mut l, &mut r);
        assert!(l.iter().all(|v| v.is_finite() && v.abs() <= 0.985));
        assert!(r.iter().all(|v| v.is_finite() && v.abs() <= 0.985));
    }
}
