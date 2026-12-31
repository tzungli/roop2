use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use serde::{Deserialize, Serialize};

use crate::acoustics::{Crossfeed, LiveDeclipper, LiveLoudness, LiveTimeAlign};
use crate::convolution::{IrReader, LiveConvolver, PreparedIr};
use crate::dither::{DitherType, StereoPcmDitherer};
use crate::dsd::{get_dsd_rate_for_family, DsdModulator};
use crate::fir::{
    bessel_i0, build_fir_phases, build_gauss_filter, polyphase_dot_product,
    polyphase_dot_product_stereo, FirFilter, PolyphaseBank,
};
use crate::peq::{PeqBand, PeqChain, PeqState};
use crate::registry::REGISTRY;
use crate::sinc_m::{LiveFftUpsampler, SincLongPreset};

const DSD_LEAD_PAD: usize = 32;
const DSD_TAIL_PAD: usize = 34;
const ASRC_HALF_TAPS: usize = 80;
const ASRC_TAPS: usize = ASRC_HALF_TAPS * 2;
const ASRC_PHASES: usize = 2048;
const ASRC_BETA: f64 = 15.5;

/// 64-bit floating-point 1st-order ~2.5 Hz high-pass DC blocker for analog / ADC inputs.
/// Eliminates sub-Hz DC offsets from phono preamps or USB ADCs before upsampling or DSD modulation.
#[derive(Debug, Clone)]
pub struct StereoDcBlocker {
    r: f64,
    x1_l: f64,
    y1_l: f64,
    x1_r: f64,
    y1_r: f64,
}

impl StereoDcBlocker {
    pub fn new(sample_rate: f64) -> Self {
        let fs = sample_rate.max(8000.0);
        let r = (1.0 - (2.0 * std::f64::consts::PI * 2.5 / fs)).clamp(0.99, 0.99999);
        Self {
            r,
            x1_l: 0.0,
            y1_l: 0.0,
            x1_r: 0.0,
            y1_r: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.x1_l = 0.0;
        self.y1_l = 0.0;
        self.x1_r = 0.0;
        self.y1_r = 0.0;
    }

    pub fn process_in_place(&mut self, l: &mut [f64], r: &mut [f64]) {
        let n = l.len().min(r.len());
        let coef = self.r;
        for i in 0..n {
            let xl = l[i];
            let yl = xl - self.x1_l + coef * self.y1_l;
            self.x1_l = xl;
            self.y1_l = yl;
            l[i] = yl;

            let xr = r[i];
            let yr = xr - self.x1_r + coef * self.y1_r;
            self.x1_r = xr;
            self.y1_r = yr;
            r[i] = yr;
        }
    }
}

fn default_dsd_order() -> u8 {
    5
}

fn default_analog_amount() -> f64 {
    0.65
}

/// Shared configuration for real-time streaming DSP (AirPlay receiver, WASAPI capture, etc.).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeDspConfig {
    pub enabled: bool,
    pub target_rate: u32,
    pub filter_name: String,
    pub headroom_db: f64,
    #[serde(default)]
    pub dsd_mode: String,
    #[serde(default = "default_dsd_order")]
    pub dsd_order: u8,
    #[serde(default)]
    pub dsd_48k: bool,
    #[serde(default)]
    pub pcm_bits: u16,
    /// Radio / Lo-Fi audio enhancer mode (`"off"`, `"light"`, `"medium"`, `"strong"`).
    #[serde(default)]
    pub radio_enhance: String,
    /// Analog character mode (`"off"`, `"vinyl"`, `"tape"`, `"cassette"`).
    #[serde(default)]
    pub analog_mode: String,
    /// Analog character intensity (`0.0..=1.0`, default `0.65`).
    #[serde(default = "default_analog_amount")]
    pub analog_amount: f64,
    /// Optional physical texture (legacy fallback when analog_noise/analog_wow are omitted).
    #[serde(default)]
    pub analog_texture: bool,
    /// Optional zero-overlap analog fine-tuning (`0.0..=1.0`).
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
    /// Impulse response file and the function that reads it.
    #[serde(skip)]
    pub ir: Option<(String, IrReader)>,
    #[serde(default)]
    pub peq: Option<LivePeqConfig>,
    #[serde(default)]
    pub crossfeed: Option<LiveCrossfeedConfig>,
    #[serde(default)]
    pub extra: LiveExtraConfig,
}

/// Remaining effects for live sources. The default is everything off.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LiveExtraConfig {
    /// Name of the dither; empty selects the default.
    pub dither: String,
    /// Resolution of the DAC, `0` for that of the output format
    pub dac_bits: u8,
    pub declip: bool,
    /// Headroom kept while de-clipping, because the limiter would cut the rebuilt peaks off again
    pub declip_headroom_db: f64,
    /// Listening level below 80 phon for the loudness compensation, `0.0` when off
    pub loudness_db: f64,
    pub delay_l_ms: f64,
    pub delay_r_ms: f64,
    pub balance_db: f64,
    pub invert_l: bool,
    pub invert_r: bool,
}

impl LiveExtraConfig {
    /// `headroom_db`, or more when de-clipping needs it.
    pub fn headroom_with_declip(&self, headroom_db: f64) -> f64 {
        if self.declip { headroom_db.min(self.declip_headroom_db) } else { headroom_db }
    }

    fn time_align(&self, fs: f64) -> Option<LiveTimeAlign> {
        let on = self.delay_l_ms.abs() >= 1e-4
            || self.delay_r_ms.abs() >= 1e-4
            || self.balance_db.abs() >= 1e-4
            || self.invert_l
            || self.invert_r;
        on.then(|| {
            LiveTimeAlign::new(fs, self.delay_l_ms, self.delay_r_ms, self.balance_db, self.invert_l, self.invert_r)
        })
    }
}

/// Minimum-phase PEQ for live sources.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LivePeqConfig {
    #[serde(default)]
    pub pre_gain_db: f64,
    pub bands: Vec<PeqBand>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveCrossfeedConfig {
    pub preset: String,
    pub level: f64,
}

impl Default for RealtimeDspConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            target_rate: 44_100,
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
            ir: None,
            peq: None,
            crossfeed: None,
            extra: LiveExtraConfig::default(),
        }
    }
}

impl RealtimeDspConfig {
    pub fn analog_tuning(&self) -> crate::analog_character::AnalogTuning {
        let fb_tex = if self.analog_texture { 0.65 } else { 0.0 };
        crate::analog_character::AnalogTuning {
            core_sat: self.analog_core.unwrap_or(0.65).clamp(0.0, 1.0),
            harmonics: self.analog_harmonics.unwrap_or(0.65).clamp(0.0, 1.0),
            noise_level: self.analog_noise.unwrap_or(fb_tex).clamp(0.0, 1.0),
            wow_flutter: self.analog_wow.unwrap_or(fb_tex).clamp(0.0, 1.0),
            warmth: self.analog_warmth.unwrap_or(0.65).clamp(0.0, 1.0),
            air_silk: self.analog_air.unwrap_or(0.0).clamp(-1.0, 1.0),
        }
    }

    fn same_analog(&self, other: &Self) -> bool {
        let key = |c: &Self| {
            let tuning = [c.analog_core, c.analog_harmonics, c.analog_noise, c.analog_wow, c.analog_warmth, c.analog_air];
            (c.analog_amount, c.analog_texture, tuning)
        };
        self.analog_mode == other.analog_mode && key(self) == key(other)
    }

    fn same_time_align(&self, other: &Self) -> bool {
        let key = |c: &Self| {
            let e = &c.extra;
            (e.delay_l_ms, e.delay_r_ms, e.balance_db, e.invert_l, e.invert_r)
        };
        key(self) == key(other)
    }
}

/// Stateful 96-tap Kaiser-windowed sinc polyphase ASRC resampler for continuous stereo `f64` chunks.
pub struct StreamingHermiteResampler {
    in_rate: u32,
    out_rate: u32,
    base_step: f64,
    step: f64,
    pos: f64,
    allow_fractional_at_unity: bool,
    table: Arc<[f64]>,
    hist_l: Vec<f64>,
    hist_r: Vec<f64>,
}

impl StreamingHermiteResampler {
    fn build_kaiser_sinc_table(base_step: f64) -> Vec<f64> {
        let cutoff = if base_step > 1.0 {
            (0.930 / base_step).min(0.930)
        } else {
            0.930
        };
        let inv_i0_beta = 1.0 / bessel_i0(ASRC_BETA);
        let half_f = ASRC_HALF_TAPS as f64;
        let center_idx = (ASRC_HALF_TAPS - 1) as f64;
        let mut table = vec![0.0f64; (ASRC_PHASES + 1) * ASRC_TAPS];

        for p in 0..=ASRC_PHASES {
            let mu = p as f64 / ASRC_PHASES as f64;
            let row_off = p * ASRC_TAPS;
            let mut sum = 0.0;
            for k in 0..ASRC_TAPS {
                let d = center_idx + mu - k as f64;
                let norm = d / half_f;
                let w = if norm.abs() >= 1.0 {
                    0.0
                } else {
                    let arg = ASRC_BETA * (1.0 - norm * norm).max(0.0).sqrt();
                    bessel_i0(arg) * inv_i0_beta
                };
                let s = if d.abs() < 1e-12 {
                    cutoff
                } else {
                    let x = std::f64::consts::PI * d * cutoff;
                    x.sin() / (std::f64::consts::PI * d)
                };
                let tap = s * w;
                table[row_off + k] = tap;
                sum += tap;
            }
            if sum.abs() > 1e-12 {
                let inv_sum = 1.0 / sum;
                for k in 0..ASRC_TAPS {
                    table[row_off + k] *= inv_sum;
                }
            }
        }
        table
    }

    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        let ir = in_rate.max(8000);
        let or = out_rate.max(8000);
        let base_step = ir as f64 / or as f64;
        let table: Arc<[f64]> = if (base_step - 1.0).abs() < 1e-12 {
            static UNITY_ASRC_TABLE: std::sync::OnceLock<Arc<[f64]>> = std::sync::OnceLock::new();
            Arc::clone(UNITY_ASRC_TABLE.get_or_init(|| Arc::from(Self::build_kaiser_sinc_table(1.0))))
        } else {
            static ASRC_TABLE_CACHE: std::sync::LazyLock<
                std::sync::RwLock<std::collections::HashMap<(u32, u32), Arc<[f64]>>>,
            > = std::sync::LazyLock::new(|| std::sync::RwLock::new(std::collections::HashMap::new()));
            let key = (ir, or);
            if let Some(cached) = ASRC_TABLE_CACHE.read().ok().and_then(|r| r.get(&key).cloned()) {
                cached
            } else {
                let built: Arc<[f64]> = Arc::from(Self::build_kaiser_sinc_table(base_step));
                if let Ok(mut w) = ASRC_TABLE_CACHE.write() {
                    if w.len() >= 16 {
                        w.clear();
                    }
                    w.insert(key, Arc::clone(&built));
                }
                built
            }
        };
        Self {
            in_rate: ir,
            out_rate: or,
            base_step,
            step: base_step,
            pos: ASRC_HALF_TAPS as f64,
            allow_fractional_at_unity: false,
            table,
            hist_l: vec![0.0; ASRC_TAPS],
            hist_r: vec![0.0; ASRC_TAPS],
        }
    }

    pub fn new_drift_compensator(sample_rate: u32) -> Self {
        let mut r = Self::new(sample_rate, sample_rate);
        r.allow_fractional_at_unity = true;
        r
    }

    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }

    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    /// Fine-tune step ratio (`trim > 1.0` consumes input faster / emits fewer output samples;
    /// `trim < 1.0` consumes input slower / emits more output samples) without resetting filter history.
    pub fn set_step_trim(&mut self, trim: f64) {
        self.step = self.base_step * trim.clamp(0.997, 1.003);
        if (trim - 1.0).abs() >= 1e-9 {
            self.allow_fractional_at_unity = true;
        }
    }

    pub fn step(&self) -> f64 {
        self.step
    }

    pub fn reset(&mut self) {
        self.pos = ASRC_HALF_TAPS as f64;
        self.step = self.base_step;
        self.hist_l.resize(ASRC_TAPS, 0.0);
        self.hist_l.fill(0.0);
        self.hist_r.resize(ASRC_TAPS, 0.0);
        self.hist_r.fill(0.0);
    }

    pub fn process(&mut self, in_l: &[f64], in_r: &[f64], out_l: &mut Vec<f64>, out_r: &mut Vec<f64>) {
        let n = in_l.len().min(in_r.len());
        if n == 0 {
            return;
        }
        if self.in_rate == self.out_rate && !self.allow_fractional_at_unity {
            out_l.extend_from_slice(&in_l[..n]);
            out_r.extend_from_slice(&in_r[..n]);
            return;
        }

        self.hist_l.extend_from_slice(&in_l[..n]);
        self.hist_r.extend_from_slice(&in_r[..n]);

        let len = self.hist_l.len();
        let est_out = ((len as f64) / self.step).ceil() as usize;
        out_l.reserve(est_out);
        out_r.reserve(est_out);

        while self.pos + (ASRC_HALF_TAPS as f64) < len as f64 {
            let idx = self.pos.floor() as usize;
            let mu = self.pos - idx as f64;
            let p_f = mu * (ASRC_PHASES as f64);
            let p0 = (p_f.floor() as usize).min(ASRC_PHASES - 1);
            let frac = p_f - p0 as f64;

            let start = idx + 1 - ASRC_HALF_TAPS;
            let xl = &self.hist_l[start..start + ASRC_TAPS];
            let xr = &self.hist_r[start..start + ASRC_TAPS];
            let row0 = &self.table[p0 * ASRC_TAPS..(p0 + 1) * ASRC_TAPS];
            let row1 = &self.table[(p0 + 1) * ASRC_TAPS..(p0 + 2) * ASRC_TAPS];

            let (l0, r0) = polyphase_dot_product_stereo(xl, xr, row0);
            let (l1, r1) = polyphase_dot_product_stereo(xl, xr, row1);

            out_l.push(l0 + frac * (l1 - l0));
            out_r.push(r0 + frac * (r1 - r0));
            self.pos += self.step;
        }

        let consumed = (self.pos.floor() as usize).saturating_sub(ASRC_HALF_TAPS - 1);
        if consumed > 0 && consumed < len {
            self.hist_l.drain(..consumed);
            self.hist_r.drain(..consumed);
            self.pos -= consumed as f64;
        }
    }
}

#[derive(Clone)]
enum WorkerBank {
    FromFilter(Arc<FirFilter>),
    Standalone(Arc<PolyphaseBank>),
}

impl WorkerBank {
    #[inline]
    fn as_bank(&self) -> Option<&PolyphaseBank> {
        match self {
            Self::FromFilter(f) => f.poly_phases.as_ref(),
            Self::Standalone(b) => Some(b.as_ref()),
        }
    }
}

struct StereoJob {
    bank: WorkerBank,
    factor: usize,
    pad: usize,
    n: usize,
    total_gain: f64,
    pad_buf: Vec<f64>,
    out_buf: Vec<f64>,
}

struct StereoWorkerState {
    pending: Option<StereoJob>,
    done: Option<(Vec<f64>, Vec<f64>)>,
    shutdown: bool,
}

struct StereoConvolveWorker {
    state: Arc<(Mutex<StereoWorkerState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl StereoConvolveWorker {
    fn spawn() -> Self {
        let state = Arc::new((
            Mutex::new(StereoWorkerState {
                pending: None,
                done: None,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let worker_state = Arc::clone(&state);
        let priority = crate::helper_thread_priority();
        let handle = thread::Builder::new()
            .name("roo-dsp-ch-l".to_string())
            .spawn(move || {
                crate::set_macos_dsp_thread_qos();
                crate::set_helper_thread_priority(priority);
                let (lock, cvar) = &*worker_state;
                loop {
                    let job = {
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while guard.pending.is_none() && !guard.shutdown {
                            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                        if guard.shutdown {
                            break;
                        }
                        guard.pending.take()
                    };
                    if let Some(mut job) = job {
                        job.out_buf.clear();
                        if let Some(bank) = job.bank.as_bank() {
                            convolve_channel(
                                bank,
                                job.factor,
                                job.pad,
                                job.n,
                                job.total_gain,
                                &job.pad_buf,
                                &mut job.out_buf,
                            );
                        }
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        guard.done = Some((job.pad_buf, job.out_buf));
                        cvar.notify_all();
                    }
                }
            })
            .ok();

        Self { state, handle }
    }

    fn dispatch(&self, job: StereoJob) -> Result<(), StereoJob> {
        if self.handle.is_none() {
            return Err(job);
        }
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.shutdown {
            return Err(job);
        }
        guard.done = None;
        guard.pending = Some(job);
        cvar.notify_all();
        Ok(())
    }

    fn wait_done(&self) -> (Vec<f64>, Vec<f64>) {
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(res) = guard.done.take() {
                return res;
            }
            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for StereoConvolveWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Resolve user/UI filter names into canonical FIR filter IDs safe for real-time polyphase DSP.
/// The long filters of [`live_long_preset`] do not get here.
pub fn resolve_realtime_filter_id(filter_name: &str) -> &str {
    let trimmed = filter_name.trim();
    if trimmed.starts_with("uf-") {
        return trimmed;
    }
    match trimmed.to_ascii_lowercase().as_str() {
        // Retired filters migrate seamlessly to their canonical replacements
        "roo-gauss-pro"
        | "gauss-pro"
        | "precise-linear"
        | "linear"
        | "pure-flat"
        | "gauss-hires-lp"
        | "poly-sinc-gauss-hires-lp"
        | "hqp-gauss-hires-lp"
        | "gauss-long"
        | "poly-sinc-gauss-long"
        | "roo-ps-gauss-long" => "roo-gauss-pro",
        "roo-gauss-pro-mid" | "gauss-pro-mid" | "roo-gauss-mid" | "hqp-psg-long-ip" => {
            "roo-gauss-pro-mid"
        }
        "roo-gauss-short-mid" | "gauss-short-mid" | "roo-gauss-short" => "roo-gauss-short-mid",
        "hqp-psg-long-mp" | "hqp-psg-mp" | "roo-gauss-pro-mp" | "precise-min" | "minimum" => {
            "hqp-psg-long-mp"
        }
        "smooth-linear" | "intermediate" => "smooth-linear",
        "smooth-min" | "gauss-min" => "smooth-min",
        "gauss" | "" => "gauss",
        s if s.contains("roo-gauss-short") || s.contains("gauss-short") => "roo-gauss-short-mid",
        s if s.contains("roo-gauss-pro-mid") || s.contains("gauss-pro-mid") || s.contains("roo-gauss-mid") => "roo-gauss-pro-mid",
        s if s.contains("hqp-psg-long-mp") || s.contains("hqp-psg-mp") || s.contains("roo-gauss-pro-mp") => "hqp-psg-long-mp",
        s if s.contains("roo-gauss-pro") || s.contains("gauss-pro") || s.contains("gauss-long") => "roo-gauss-pro",
        s if s.contains("smooth") && s.contains("linear") => "smooth-linear",
        s if s.contains("smooth") => "smooth-min",
        s if s.contains("precise") && s.contains("min") => "hqp-psg-long-mp",
        s if s.contains("precise") || s.contains("linear") => "roo-gauss-pro",
        _ => "gauss",
    }
}

/// Long filters that live sources run by FFT. sinc-M would delay live audio by 0.7 seconds;
/// poly-ext3 is the nearest filter without that. sinc-L, poly-ext2 and gauss-xla only occur in
/// older settings.
fn live_long_preset(filter_name: &str) -> Option<SincLongPreset> {
    let name = filter_name.trim().to_ascii_lowercase();
    if name.starts_with("uf-") {
        None
    } else if ["ext3", "sinc-m", "sinc-l", "ext2", "gauss-xla"].iter().any(|s| name.contains(s)) {
        Some(SincLongPreset::PolyExt3)
    } else {
        None
    }
}

static GAUSS_REALTIME_CACHE: std::sync::LazyLock<
    std::sync::RwLock<std::collections::HashMap<(u64, u64), Arc<FirFilter>>>,
> = std::sync::LazyLock::new(|| std::sync::RwLock::new(std::collections::HashMap::new()));

fn get_or_build_realtime_bank(fs_out: f64, fs_in: f64, filter_name: &str) -> Option<(WorkerBank, usize)> {
    let resolved = resolve_realtime_filter_id(filter_name);
    let filter_arc = if resolved == "gauss" {
        let key = (fs_out.round() as u64, fs_in.round() as u64);
        let cached = GAUSS_REALTIME_CACHE
            .read()
            .ok()
            .and_then(|r| r.get(&key).cloned());
        if let Some(f) = cached {
            f
        } else {
            let built = Arc::new(build_gauss_filter(fs_out, fs_in, true));
            if let Ok(mut w) = GAUSS_REALTIME_CACHE.write() {
                if w.len() >= 16 {
                    w.clear();
                }
                w.insert(key, Arc::clone(&built));
            }
            built
        }
    } else {
        REGISTRY
            .build_filter_arc(fs_out, fs_in, resolved)
            .unwrap_or_else(|| Arc::new(build_gauss_filter(fs_out, fs_in, true)))
    };

    let worker_bank = if filter_arc.poly_phases.is_some() {
        WorkerBank::FromFilter(filter_arc)
    } else {
        let built_bank = build_fir_phases(&filter_arc)?;
        WorkerBank::Standalone(Arc::new(built_bank))
    };

    let max_taps = worker_bank
        .as_bank()
        .map(|b| b.entries.iter().map(|e| e.t).max().unwrap_or(0))
        .unwrap_or(0);
    Some((worker_bank, max_taps))
}

/// The effects from before a change of settings, faded out while the new ones take over.
struct EffectFade {
    old: Box<RealtimeDspPipeline>,
    /// Frames before the fade starts, while delays in the new effects fill up
    hold: usize,
    len: usize,
    pos: usize,
}

/// Unified real-time polyphase FIR upsampler + optional Sigma-Delta DSD modulator.
///
/// Reuses `Arc`-cached FIR polyphase banks directly, runs heavy FIR L/R convolution in parallel,
/// supports dynamic clock-drift trim (ASRC), and maintains internal scratch buffers so continuous
/// packet processing avoids per-packet heap allocations.
pub struct RealtimeDspPipeline {
    cfg: RealtimeDspConfig,
    fade: Option<EffectFade>,
    /// Applied after the effects: how the headroom differs from `headroom_gain` since `switch_to`
    effect_gain: f64,
    factor: usize,
    input_rate: u32,
    output_rate: u32,
    dsd_rate: u32,
    headroom_gain: f64,
    pre_resampler: Option<StreamingHermiteResampler>,
    drift_resampler: Option<StreamingHermiteResampler>,
    drift_ppm: f64,
    bank: Option<WorkerBank>,
    hist_l: Vec<f64>,
    hist_r: Vec<f64>,
    max_taps: usize,
    dsd_mod: Option<DsdModulator>,
    dsd_stage2_ratio: usize,
    dsd_samples_per_block: usize,
    s1_buf_l: Vec<f64>,
    s1_buf_r: Vec<f64>,
    scratch_pre_l: Vec<f64>,
    scratch_pre_r: Vec<f64>,
    scratch_dc_l: Vec<f64>,
    scratch_dc_r: Vec<f64>,
    scratch_pad_l: Vec<f64>,
    scratch_pad_r: Vec<f64>,
    scratch_s1_l: Vec<f64>,
    scratch_s1_r: Vec<f64>,
    scratch_hb_l: Vec<f64>,
    scratch_hb_r: Vec<f64>,
    scratch_worker_out_l: Vec<f64>,
    stereo_worker: Option<StereoConvolveWorker>,
    pcm_bits: u16,
    pcm_dither: StereoPcmDitherer,
    tp_limiter: crate::dither::StereoTruePeakLimiter,
    dc_blocker: StereoDcBlocker,
    dc_block_enabled: bool,
    radio_enhancer: crate::radio_enhancer::RadioEnhancer,
    analog_character: crate::analog_character::AnalogCharacter,
    peq: Option<(PeqChain, PeqState)>,
    crossfeed: Option<Crossfeed>,
    convolver: Option<LiveConvolver>,
    declipper: Option<LiveDeclipper>,
    loudness: Option<LiveLoudness>,
    time_align: Option<LiveTimeAlign>,
    /// Replaces `bank` for the long filters
    fft_upsampler: Option<LiveFftUpsampler>,
    dither: DitherType,
    dac_bits: u8,
    dsp_enabled: bool,
    input_scaled: bool,
}

impl RealtimeDspPipeline {
    #[inline]
    fn compute_pre_rate(base_in: u32, stage1_target: u32) -> u32 {
        if stage1_target == 705_600 {
            if base_in >= 352_800 {
                352_800
            } else if base_in >= 176_400 {
                176_400
            } else if base_in > 44_100 {
                88_200
            } else {
                44_100
            }
        } else if stage1_target == 768_000 {
            if base_in >= 384_000 {
                384_000
            } else if base_in >= 192_000 {
                192_000
            } else if base_in > 48_000 {
                96_000
            } else {
                48_000
            }
        } else if stage1_target == 352_800 {
            if base_in >= 176_400 {
                176_400
            } else if base_in > 44_100 {
                88_200
            } else {
                44_100
            }
        } else if stage1_target == 384_000 {
            if base_in >= 192_000 {
                192_000
            } else if base_in > 48_000 {
                96_000
            } else {
                48_000
            }
        } else {
            44_100
        }
    }

    /// Compute `(output_rate, dsd_rate, stage1_factor, need_pre_resample)` for a given input rate.
    pub fn compute_rates(input_rate: u32, cfg: &RealtimeDspConfig) -> (u32, u32, usize, bool) {
        let base_in = input_rate.max(8000);
        let dsd_mode_trimmed = cfg.dsd_mode.trim();
        let use_48k_dsd = cfg.enabled && !dsd_mode_trimmed.is_empty() && cfg.dsd_48k && (base_in % 48_000 == 0);
        let dsd_rate = if cfg.enabled && !dsd_mode_trimmed.is_empty() {
            get_dsd_rate_for_family(dsd_mode_trimmed, use_48k_dsd)
        } else {
            0
        };
        if dsd_rate > 0 {
            let is_dual_16x = crate::uses_dual_path_gauss_16x(resolve_realtime_filter_id(&cfg.filter_name));
            let stage1_target = if is_dual_16x {
                if use_48k_dsd { 768_000 } else { 705_600 }
            } else if use_48k_dsd {
                384_000
            } else {
                352_800
            };
            let direct_factor = if stage1_target % base_in == 0 {
                stage1_target / base_in
            } else {
                0
            };
            if matches!(direct_factor, 1 | 2 | 4 | 8 | 16) && (is_dual_16x || direct_factor <= 8) {
                return (stage1_target, dsd_rate, direct_factor as usize, false);
            }
            let pre_rate = Self::compute_pre_rate(base_in, stage1_target);
            let factor = (stage1_target / pre_rate).max(1) as usize;
            return (stage1_target, dsd_rate, factor, true);
        }

        if !cfg.enabled || cfg.target_rate <= base_in {
            return (base_in, 0, 1, false);
        }

        let target = cfg.target_rate.min(768_000);
        let raw_factor = ((target as f64) / (base_in as f64)).round() as u32;
        let candidates = [16u32, 8, 4, 2, 1];
        let mut chosen = 1u32;
        for f in candidates {
            if raw_factor >= f && base_in.saturating_mul(f) <= 768_000 {
                chosen = f;
                break;
            }
        }
        (base_in.saturating_mul(chosen), 0, chosen as usize, false)
    }

    pub fn new(input_rate: u32, cfg: &RealtimeDspConfig) -> Self {
        let base_in = input_rate.max(8000);
        let (output_rate, dsd_rate, factor, need_pre_resample) = Self::compute_rates(base_in, cfg);
        let convolver = cfg
            .ir
            .as_ref()
            .and_then(|(path, read)| PreparedIr::load(path, base_in, *read))
            .and_then(|ir| LiveConvolver::new(ir, base_in as f64));
        let peq = cfg.peq.as_ref().filter(|p| !p.bands.is_empty()).map(|p| {
            let chain = PeqChain::new(base_in as f64, p.pre_gain_db, &p.bands);
            let state = chain.create_state();
            (chain, state)
        });
        let crossfeed = cfg
            .crossfeed
            .as_ref()
            .map(|c| Crossfeed::new(base_in as f64, &c.preset, c.level));
        let headroom_gain = 10.0f64.powf(cfg.extra.headroom_with_declip(cfg.headroom_db).clamp(-12.0, 0.0) / 20.0);

        let stage1_in_rate = if need_pre_resample {
            Self::compute_pre_rate(base_in, output_rate)
        } else {
            base_in
        };
        let pre_resampler = if need_pre_resample {
            Some(StreamingHermiteResampler::new(base_in, stage1_in_rate))
        } else {
            None
        };

        let (dsd_mod, dsd_stage2_ratio, dsd_samples_per_block, s1_buf_l, s1_buf_r) = if dsd_rate > 0 {
            let mut m = DsdModulator::new(cfg.dsd_order, &cfg.filter_name, DitherType::Gauss, None);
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

        let declipper = cfg.extra.declip.then(LiveDeclipper::new);
        let loudness = LiveLoudness::new(base_in as f64, cfg.extra.loudness_db);
        let time_align = cfg.extra.time_align(base_in as f64);
        let dither = DitherType::from_str_opt(&cfg.extra.dither).unwrap_or(DitherType::Shibata);
        let pcm_bits: u16 = if cfg.pcm_bits == 32 { 32 } else { 24 };
        let dac_bits = match cfg.extra.dac_bits {
            bits if bits >= 8 && (bits as u16) < pcm_bits => bits,
            _ => 0,
        };

        let dual_gauss_pcm_1x = cfg.enabled
            && dsd_rate == 0
            && factor == 1
            && crate::uses_dual_path_gauss_16x(resolve_realtime_filter_id(&cfg.filter_name));

        if factor <= 1 && !dual_gauss_pcm_1x {
            return Self {
                cfg: cfg.clone(),
                fade: None,
                effect_gain: 1.0,
                factor: 1,
                input_rate: base_in,
                output_rate,
                dsd_rate,
                headroom_gain,
                pre_resampler,
                drift_resampler: None,
                drift_ppm: 0.0,
                bank: None,
                hist_l: Vec::new(),
                hist_r: Vec::new(),
                max_taps: 0,
                dsd_mod,
                dsd_stage2_ratio,
                dsd_samples_per_block,
                s1_buf_l,
                s1_buf_r,
                scratch_pre_l: Vec::with_capacity(2048),
                scratch_pre_r: Vec::with_capacity(2048),
                scratch_dc_l: Vec::new(),
                scratch_dc_r: Vec::new(),
                scratch_pad_l: Vec::new(),
                scratch_pad_r: Vec::new(),
                scratch_s1_l: Vec::with_capacity(2048),
                scratch_s1_r: Vec::with_capacity(2048),
                scratch_hb_l: Vec::new(),
                scratch_hb_r: Vec::new(),
                scratch_worker_out_l: Vec::new(),
                stereo_worker: None,
                pcm_bits,
                pcm_dither: StereoPcmDitherer::with_sample_rate(output_rate as f64),
                tp_limiter: crate::dither::StereoTruePeakLimiter::new(0.94406, output_rate as f64),
                dc_blocker: StereoDcBlocker::new(base_in as f64),
                dc_block_enabled: false,
                radio_enhancer: crate::radio_enhancer::RadioEnhancer::new(
                    base_in as f64,
                    crate::radio_enhancer::RadioEnhancerMode::from_str_lossy(&cfg.radio_enhance),
                ),
                analog_character: crate::analog_character::AnalogCharacter::with_tuning(
                    base_in as f64,
                    crate::analog_character::AnalogMode::from_str_lossy(&cfg.analog_mode),
                    cfg.analog_amount,
                    cfg.analog_tuning(),
                ),
                peq,
                crossfeed,
                convolver,
                declipper,
                loudness,
                time_align,
                fft_upsampler: None,
                dither,
                dac_bits,
                dsp_enabled: cfg.enabled,
                input_scaled: false,
            };
        }

        let fs_out = output_rate as f64;
        let fs_in = stage1_in_rate as f64;
        let fft_upsampler =
            live_long_preset(&cfg.filter_name).and_then(|preset| LiveFftUpsampler::new(factor, preset));
        let (bank, max_taps) = if fft_upsampler.is_some() {
            (None, 0)
        } else {
            get_or_build_realtime_bank(fs_out, fs_in, &cfg.filter_name)
                .map(|(b, t)| (Some(b), t))
                .unwrap_or((None, 0))
        };

        Self {
            cfg: cfg.clone(),
            fade: None,
            effect_gain: 1.0,
            factor,
            input_rate: base_in,
            output_rate,
            dsd_rate,
            headroom_gain,
            pre_resampler,
            drift_resampler: None,
            drift_ppm: 0.0,
            bank,
            hist_l: vec![0.0f64; max_taps],
            hist_r: vec![0.0f64; max_taps],
            max_taps,
            dsd_mod,
            dsd_stage2_ratio,
            dsd_samples_per_block,
            s1_buf_l,
            s1_buf_r,
            scratch_pre_l: Vec::with_capacity(2048),
            scratch_pre_r: Vec::with_capacity(2048),
            scratch_dc_l: Vec::new(),
            scratch_dc_r: Vec::new(),
            scratch_pad_l: Vec::with_capacity(max_taps + 2048),
            scratch_pad_r: Vec::with_capacity(max_taps + 2048),
            scratch_s1_l: Vec::with_capacity(if dsd_rate == 0 { 4096 } else { 0 }),
            scratch_s1_r: Vec::with_capacity(if dsd_rate == 0 { 4096 } else { 0 }),
            scratch_hb_l: Vec::new(),
            scratch_hb_r: Vec::new(),
            scratch_worker_out_l: Vec::with_capacity(if dsd_rate == 0 { 4096 } else { 4096 }),
            stereo_worker: None,
            pcm_bits,
            pcm_dither: StereoPcmDitherer::with_sample_rate(output_rate as f64),
            tp_limiter: crate::dither::StereoTruePeakLimiter::new(0.94406, output_rate as f64),
            dc_blocker: StereoDcBlocker::new(base_in as f64),
            dc_block_enabled: false,
            radio_enhancer: crate::radio_enhancer::RadioEnhancer::new(
                base_in as f64,
                crate::radio_enhancer::RadioEnhancerMode::from_str_lossy(&cfg.radio_enhance),
            ),
            analog_character: crate::analog_character::AnalogCharacter::with_tuning(
                base_in as f64,
                crate::analog_character::AnalogMode::from_str_lossy(&cfg.analog_mode),
                cfg.analog_amount,
                cfg.analog_tuning(),
            ),
            peq,
            crossfeed,
            convolver,
            declipper,
            loudness,
            time_align,
            fft_upsampler,
            dither,
            dac_bits,
            dsp_enabled: cfg.enabled,
            input_scaled: false,
        }
    }

    /// Replace this pipeline by `new` in the middle of a stream. With the same output format and
    /// filter the stream goes on without a gap, and the new effects fade in over 0.3 seconds.
    /// Otherwise `new` starts afresh and the result is `false`.
    pub fn switch_to(&mut self, new: Self) -> bool {
        let old = std::mem::replace(self, new);
        let same_filter = (self.factor <= 1 && self.dsd_rate == 0) || self.cfg.filter_name == old.cfg.filter_name;
        let same_stream = (self.input_rate, self.output_rate, self.dsd_rate, self.factor, self.pcm_bits)
            == (old.input_rate, old.output_rate, old.dsd_rate, old.factor, old.pcm_bits);
        if !same_filter || !same_stream {
            return false;
        }
        self.continue_from(old);
        true
    }

    fn continue_from(&mut self, mut old: Self) {
        use std::mem::swap;
        // Everything after the effects goes on as it was.
        swap(&mut self.hist_l, &mut old.hist_l);
        swap(&mut self.hist_r, &mut old.hist_r);
        swap(&mut self.pre_resampler, &mut old.pre_resampler);
        swap(&mut self.drift_resampler, &mut old.drift_resampler);
        self.drift_ppm = old.drift_ppm;
        swap(&mut self.fft_upsampler, &mut old.fft_upsampler);
        swap(&mut self.stereo_worker, &mut old.stereo_worker);
        swap(&mut self.tp_limiter, &mut old.tp_limiter);
        swap(&mut self.s1_buf_l, &mut old.s1_buf_l);
        swap(&mut self.s1_buf_r, &mut old.s1_buf_r);
        let order = self.dsd_order();
        swap(&mut self.dsd_mod, &mut old.dsd_mod);
        if let Some(order) = order {
            self.set_dsd_order(order);
        }
        if self.dither == old.dither && self.dac_bits == old.dac_bits {
            swap(&mut self.pcm_dither, &mut old.pcm_dither);
        }
        // The upsampler applies `headroom_gain` to its past input too, so a new value would jump.
        self.effect_gain = self.headroom_gain / old.headroom_gain;
        self.headroom_gain = old.headroom_gain;

        // Effects with the same settings go on, the others start with empty filters.
        let mut hold = self.input_rate as usize / 100;
        self.dc_blocker = old.dc_blocker.clone();
        if self.cfg.radio_enhance == old.cfg.radio_enhance {
            self.radio_enhancer = old.radio_enhancer.clone();
        }
        if self.cfg.same_analog(&old.cfg) {
            self.analog_character = old.analog_character.clone();
        }
        if let (Some((_, state)), Some((_, before))) = (self.peq.as_mut(), old.peq.as_ref()) {
            if self.cfg.peq == old.cfg.peq {
                state.clone_from(before);
            }
        }
        if self.cfg.extra.loudness_db == old.cfg.extra.loudness_db {
            self.loudness = old.loudness.clone();
        }
        if self.cfg.crossfeed == old.cfg.crossfeed {
            self.crossfeed = old.crossfeed.clone();
        }
        if self.cfg.same_time_align(&old.cfg) {
            self.time_align = old.time_align.clone();
        } else {
            hold += self.time_align.as_ref().map_or(0, |t| t.lag());
        }
        if self.declipper.is_some() {
            if old.declipper.is_some() {
                self.declipper = old.declipper.clone();
            } else {
                hold += LiveDeclipper::LATENCY;
            }
        }
        if let Some(c) = self.convolver.as_mut() {
            if !old.convolver.as_ref().is_some_and(|before| c.continue_from(before)) {
                hold += c.lag();
            }
        }
        let len = self.input_rate as usize * 3 / 10;
        self.fade = Some(EffectFade { old: Box::new(old), hold, len, pos: 0 });
    }

    pub fn input_rate(&self) -> u32 {
        self.input_rate
    }

    pub fn output_rate(&self) -> u32 {
        self.output_rate
    }

    pub fn dsd_rate(&self) -> u32 {
        self.dsd_rate
    }

    pub fn pcm_bits(&self) -> u16 {
        self.pcm_bits
    }

    pub fn dsd_order(&self) -> Option<u8> {
        self.dsd_mod.as_ref().map(|m| m.order)
    }

    /// Swap the DSD modulator while the stream goes on; the output format stays the same.
    pub fn set_dsd_order(&mut self, order: u8) {
        if let Some(m) = self.dsd_mod.as_mut() {
            m.switch_order(order);
        }
    }

    pub fn headroom_gain(&self) -> f64 {
        self.headroom_gain
    }

    pub fn max_taps(&self) -> usize {
        self.max_taps
    }

    pub fn clock_drift_ppm(&self) -> f64 {
        self.drift_ppm
    }

    pub fn set_dc_blocker(&mut self, enabled: bool) {
        self.dc_block_enabled = enabled;
    }

    /// Tell the pipeline that the caller has scaled the input, so that the output gets dithered.
    pub fn set_input_scaled(&mut self, scaled: bool) {
        self.input_scaled = scaled;
    }

    /// Apply smooth adaptive clock-drift trim (ASRC) in parts-per-million (`-1500..=1500`).
    /// `+ppm` consumes input slightly faster (fewer output frames when downstream queue fills);
    /// `-ppm` consumes input slightly slower (more output frames when downstream queue drains).
    pub fn set_clock_drift_ppm(&mut self, ppm: f64) {
        let clamped = ppm.clamp(-1500.0, 1500.0);
        self.drift_ppm = clamped;
        let trim = 1.0 + clamped * 1e-6;
        if let Some(pre) = self.pre_resampler.as_mut() {
            pre.set_step_trim(trim);
            return;
        }
        if let Some(drift) = self.drift_resampler.as_mut() {
            drift.set_step_trim(trim);
        } else if clamped.abs() >= 5.0 {
            let mut drift = StreamingHermiteResampler::new_drift_compensator(self.input_rate);
            drift.set_step_trim(trim);
            self.drift_resampler = Some(drift);
        }
    }

    pub fn reset(&mut self) {
        self.fade = None;
        self.hist_l.fill(0.0);
        self.hist_r.fill(0.0);
        self.drift_ppm = 0.0;
        self.pcm_dither.reset();
        self.tp_limiter.reset();
        self.dc_blocker.reset();
        self.radio_enhancer.reset();
        self.analog_character.reset();
        if let Some((chain, state)) = self.peq.as_mut() {
            *state = chain.create_state();
        }
        if let Some(c) = self.crossfeed.as_mut() {
            c.reset();
        }
        if let Some(c) = self.convolver.as_mut() {
            c.reset();
        }
        if let Some(d) = self.declipper.as_mut() {
            d.reset();
        }
        if let Some(l) = self.loudness.as_mut() {
            l.reset();
        }
        if let Some(t) = self.time_align.as_mut() {
            t.reset();
        }
        if let Some(u) = self.fft_upsampler.as_mut() {
            u.reset();
        }
        if let Some(pre) = self.pre_resampler.as_mut() {
            pre.reset();
        }
        if let Some(drift) = self.drift_resampler.as_mut() {
            drift.reset();
        }
        if let Some(m) = self.dsd_mod.as_mut() {
            m.reset_state();
            self.s1_buf_l.clear();
            self.s1_buf_l.resize(DSD_LEAD_PAD, 0.0);
            self.s1_buf_r.clear();
            self.s1_buf_r.resize(DSD_LEAD_PAD, 0.0);
        }
    }

    /// Whether any effect ahead of the upsampler is on.
    fn has_effects(&self) -> bool {
        self.dc_block_enabled
            || self.radio_enhancer.is_active()
            || self.analog_character.is_active()
            || self.peq.is_some()
            || self.crossfeed.is_some()
            || self.convolver.is_some()
            || self.declipper.is_some()
            || self.loudness.is_some()
            || self.time_align.is_some()
    }

    /// Run the effects at the input rate. The result, before headroom and upsampling, is returned and
    /// kept for [`Self::output_effects_into`].
    pub fn process_effects(&mut self, in_l: &[f64], in_r: &[f64]) -> (&[f64], &[f64]) {
        let n = in_l.len().min(in_r.len());
        self.scratch_dc_l.clear();
        self.scratch_dc_r.clear();
        self.scratch_dc_l.extend_from_slice(&in_l[..n]);
        self.scratch_dc_r.extend_from_slice(&in_r[..n]);
        if n > 0 && self.has_effects() {
            // On untouched samples, because it recognises clipping by its shape
            if let Some(d) = self.declipper.as_mut() {
                d.process_in_place(&mut self.scratch_dc_l, &mut self.scratch_dc_r);
            }
            if self.dc_block_enabled {
                self.dc_blocker
                    .process_in_place(&mut self.scratch_dc_l, &mut self.scratch_dc_r);
            }
            if self.radio_enhancer.is_active() {
                self.radio_enhancer
                    .process_in_place(&mut self.scratch_dc_l, &mut self.scratch_dc_r);
            }
            if self.analog_character.is_active() {
                self.analog_character
                    .process_in_place(&mut self.scratch_dc_l, &mut self.scratch_dc_r);
            }
            if let Some((chain, state)) = self.peq.as_mut() {
                for (l, r) in self.scratch_dc_l.iter_mut().zip(self.scratch_dc_r.iter_mut()) {
                    (*l, *r) = chain.process_pair(state, *l, *r);
                }
            }
            if let Some(l) = self.loudness.as_mut() {
                l.process_in_place(&mut self.scratch_dc_l, &mut self.scratch_dc_r);
            }
            if let Some(c) = self.crossfeed.as_mut() {
                c.process_in_place(&mut self.scratch_dc_l, &mut self.scratch_dc_r);
            }
            if let Some(c) = self.convolver.as_mut() {
                c.process_in_place(&mut self.scratch_dc_l, &mut self.scratch_dc_r);
            }
            if let Some(t) = self.time_align.as_mut() {
                t.process_in_place(&mut self.scratch_dc_l, &mut self.scratch_dc_r);
            }
        }
        if self.effect_gain != 1.0 {
            for x in self.scratch_dc_l.iter_mut().chain(self.scratch_dc_r.iter_mut()) {
                *x *= self.effect_gain;
            }
        }
        if let Some(mut fade) = self.fade.take() {
            let (old_l, old_r) = fade.old.process_effects(in_l, in_r);
            for i in 0..n {
                let part = ((fade.pos + i).saturating_sub(fade.hold) as f64 / fade.len as f64).min(1.0);
                let (l, r) = (&mut self.scratch_dc_l[i], &mut self.scratch_dc_r[i]);
                *l = old_l[i] + (*l - old_l[i]) * part;
                *r = old_r[i] + (*r - old_r[i]) * part;
            }
            fade.pos += n;
            if fade.pos < fade.hold + fade.len {
                self.fade = Some(fade);
            }
        }
        (&self.scratch_dc_l, &self.scratch_dc_r)
    }

    /// Upsample the result of the last `process_effects`.
    fn run_stage1(&mut self, total_gain: f64, into_dsd_buf: bool) -> bool {
        if self.scratch_dc_l.is_empty() {
            return false;
        }
        let (clean_l, clean_r) = (&self.scratch_dc_l[..], &self.scratch_dc_r[..]);
        let resampler = self.pre_resampler.as_mut().or(self.drift_resampler.as_mut());
        let (stage_l, stage_r): (&[f64], &[f64]) = if let Some(r) = resampler {
            self.scratch_pre_l.clear();
            self.scratch_pre_r.clear();
            r.process(clean_l, clean_r, &mut self.scratch_pre_l, &mut self.scratch_pre_r);
            if self.scratch_pre_l.is_empty() {
                return false;
            }
            (&self.scratch_pre_l, &self.scratch_pre_r)
        } else {
            (clean_l, clean_r)
        };

        let (out_l, out_r) = if into_dsd_buf {
            (&mut self.s1_buf_l, &mut self.s1_buf_r)
        } else {
            self.scratch_s1_l.clear();
            self.scratch_s1_r.clear();
            (&mut self.scratch_s1_l, &mut self.scratch_s1_r)
        };

        if let Some(u) = self.fft_upsampler.as_mut() {
            let from = out_l.len();
            u.process(stage_l, stage_r, total_gain, out_l, out_r);
            crate::vu_meter::feed_stereo(&out_l[from..], &out_r[from..]);
            return out_l.len() > from;
        }
        upsample_stage1_f64(
            self.factor,
            self.bank.as_ref(),
            self.max_taps,
            &mut self.hist_l,
            &mut self.hist_r,
            &mut self.scratch_pad_l,
            &mut self.scratch_pad_r,
            &mut self.scratch_worker_out_l,
            &mut self.stereo_worker,
            stage_l,
            stage_r,
            total_gain,
            out_l,
            out_r,
        );
        crate::vu_meter::feed_stereo(out_l, out_r);
        true
    }

    /// Process input stereo `f64` frames into an existing buffer (`out_bytes` is cleared first).
    pub fn process_to_output_into(
        &mut self,
        in_l: &[f64],
        in_r: &[f64],
        volume_gain: f64,
        out_bytes: &mut Vec<u8>,
    ) {
        self.process_effects(in_l, in_r);
        self.output_effects_into(volume_gain, out_bytes);
    }

    /// Turn the result of the last `process_effects` into output (`out_bytes` is cleared first).
    pub fn output_effects_into(&mut self, volume_gain: f64, out_bytes: &mut Vec<u8>) {
        out_bytes.clear();
        if self.dsd_mod.is_none() || self.dsd_rate == 0 {
            self.output_pcm_into(self.pcm_bits, volume_gain, out_bytes);
            return;
        }

        let total_gain = self.headroom_gain * volume_gain;
        if !self.run_stage1(total_gain, true) {
            return;
        }

        let avail = self.s1_buf_l.len().saturating_sub(DSD_LEAD_PAD + DSD_TAIL_PAD);
        let n_blocks = avail / self.dsd_samples_per_block;
        if n_blocks == 0 {
            return;
        }

        let consumed = n_blocks * self.dsd_samples_per_block;
        let needed_s1 = (DSD_LEAD_PAD + consumed + DSD_TAIL_PAD).min(self.s1_buf_l.len());
        out_bytes.resize(n_blocks * 8192, 0);
        let s2_ratio = self.dsd_stage2_ratio;
        if let Some(m) = self.dsd_mod.as_mut() {
            if s2_ratio >= 16 && s2_ratio % 2 == 0 {
                crate::fir::upsample_halfband_2x_stereo_into(
                    &self.s1_buf_l[..needed_s1],
                    &self.s1_buf_r[..needed_s1],
                    47,
                    &mut self.scratch_hb_l,
                    &mut self.scratch_hb_r,
                );
                let s2_eff = s2_ratio / 2;
                let inv_ratio = 1.0 / s2_eff as f64;
                m.run_blocks(
                    &self.scratch_hb_l,
                    &self.scratch_hb_r,
                    self.scratch_hb_l.len(),
                    DSD_LEAD_PAD * s2_ratio,
                    n_blocks,
                    inv_ratio,
                    out_bytes,
                );
            } else {
                let inv_ratio = 1.0 / s2_ratio as f64;
                m.run_blocks(
                    &self.s1_buf_l[..needed_s1],
                    &self.s1_buf_r[..needed_s1],
                    needed_s1,
                    DSD_LEAD_PAD * s2_ratio,
                    n_blocks,
                    inv_ratio,
                    out_bytes,
                );
            }
        }
        self.s1_buf_l.drain(..consumed);
        self.s1_buf_r.drain(..consumed);
    }

    /// Process input stereo `f64` frames into either 24-bit PCM or interleaved 4096-byte DSF blocks.
    pub fn process_to_output(&mut self, in_l: &[f64], in_r: &[f64], volume_gain: f64) -> Vec<u8> {
        let mut out = Vec::new();
        self.process_to_output_into(in_l, in_r, volume_gain, &mut out);
        out
    }

    fn is_bit_perfect(&self, total_gain: f64) -> bool {
        let fits = || {
            let scale = 2f64.powi(self.dac_bits as i32 - 1);
            self.scratch_s1_l.iter().chain(&self.scratch_s1_r).all(|v| {
                // `effect_gain` can leave rounding errors
                let x = v * scale;
                (x - x.round()).abs() < 1e-6
            })
        };
        !self.dsp_enabled
            && !self.input_scaled
            && !self.has_effects()
            && self.fade.is_none()
            && self.factor <= 1
            && self.pre_resampler.is_none()
            && self.drift_resampler.is_none()
            && (total_gain * self.effect_gain - 1.0).abs() < 1e-9
            && (self.dac_bits == 0 || fits())
    }

    /// Bit-exact output passes with the same delay, so that switching modes leaves no gap.
    fn apply_true_peak_guard_s1(&mut self, bit_perfect: bool) {
        let out_n = self.scratch_s1_l.len().min(self.scratch_s1_r.len());
        if out_n == 0 {
            return;
        }
        let (l, r) = (&mut self.scratch_s1_l[..out_n], &mut self.scratch_s1_r[..out_n]);
        if bit_perfect {
            self.tp_limiter.pass_block(l, r);
        } else {
            self.tp_limiter.process_block(l, r);
        }
    }

    /// Upsample stereo `f64` input frames and pack into `out_bytes` (`out_bytes` is cleared first).
    pub fn process_to_pcm24_into(
        &mut self,
        in_l: &[f64],
        in_r: &[f64],
        volume_gain: f64,
        out_bytes: &mut Vec<u8>,
    ) {
        self.process_effects(in_l, in_r);
        self.output_pcm_into(24, volume_gain, out_bytes);
    }

    fn output_pcm_into(&mut self, bits: u16, volume_gain: f64, out_bytes: &mut Vec<u8>) {
        out_bytes.clear();
        let total_gain = self.headroom_gain * volume_gain;
        if !self.run_stage1(total_gain, false) {
            return;
        }
        let bit_perfect = self.is_bit_perfect(total_gain);
        self.apply_true_peak_guard_s1(bit_perfect);

        let dither = if bit_perfect { DitherType::None } else { self.dither };
        let dac_bits = if bit_perfect { 0 } else { self.dac_bits };
        let (l, r) = (&self.scratch_s1_l, &self.scratch_s1_r);
        if bits == 32 {
            self.pcm_dither.quantize_32bit_with_dac_bits_to_le_bytes(l, r, dither, dac_bits, out_bytes);
        } else {
            self.pcm_dither.quantize_24bit_with_dac_bits_to_le_bytes(l, r, dither, dac_bits, out_bytes);
        }
    }

    /// Upsample stereo `f64` input frames and pack as 24-bit signed little-endian stereo PCM.
    pub fn process_to_pcm24(&mut self, in_l: &[f64], in_r: &[f64], volume_gain: f64) -> Vec<u8> {
        let mut out = Vec::with_capacity(in_l.len().min(in_r.len()) * self.factor * 6);
        self.process_to_pcm24_into(in_l, in_r, volume_gain, &mut out);
        out
    }

    /// Upsample stereo `f64` input frames and pack as 32-bit signed little-endian stereo PCM into `out_bytes`
    /// (`out_bytes` is cleared first; `8 bytes/frame`).
    pub fn process_to_pcm32_into(
        &mut self,
        in_l: &[f64],
        in_r: &[f64],
        volume_gain: f64,
        out_bytes: &mut Vec<u8>,
    ) {
        self.process_effects(in_l, in_r);
        self.output_pcm_into(32, volume_gain, out_bytes);
    }

    /// Upsample stereo `f64` input frames and pack as 32-bit signed little-endian stereo PCM (`8 bytes/frame`).
    pub fn process_to_pcm32(&mut self, in_l: &[f64], in_r: &[f64], volume_gain: f64) -> Vec<u8> {
        let mut out = Vec::with_capacity(in_l.len().min(in_r.len()) * self.factor * 8);
        self.process_to_pcm32_into(in_l, in_r, volume_gain, &mut out);
        out
    }
}

#[inline]
fn convolve_channel(
    bank: &PolyphaseBank,
    factor: usize,
    pad: usize,
    n: usize,
    total_gain: f64,
    pad_in: &[f64],
    out: &mut Vec<f64>,
) {
    out.reserve(n * factor);
    for i in 0..n {
        let base = pad + i;
        for phi in 0..factor {
            let entry = &bank.entries[phi];
            let t = entry.t;
            if t == 0 || base + 1 < t {
                out.push(0.0);
                continue;
            }
            let start = base + 1 - t;
            out.push(polyphase_dot_product(&pad_in[start..start + t], &entry.g) * total_gain);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn upsample_stage1_f64(
    factor: usize,
    bank: Option<&WorkerBank>,
    max_taps: usize,
    hist_l: &mut [f64],
    hist_r: &mut [f64],
    pad_l: &mut Vec<f64>,
    pad_r: &mut Vec<f64>,
    worker_out_l: &mut Vec<f64>,
    stereo_worker: &mut Option<StereoConvolveWorker>,
    in_l: &[f64],
    in_r: &[f64],
    total_gain: f64,
    out_l: &mut Vec<f64>,
    out_r: &mut Vec<f64>,
) {
    let n = in_l.len().min(in_r.len());
    if n == 0 {
        return;
    }
    let Some(worker_bank) = bank.filter(|b| factor >= 1 && max_taps > 0 && b.as_bank().is_some()) else {
        out_l.reserve(n);
        out_r.reserve(n);
        for i in 0..n {
            out_l.push(in_l[i] * total_gain);
            out_r.push(in_r[i] * total_gain);
        }
        return;
    };
    let poly_bank = worker_bank.as_bank().unwrap();

    let pad = max_taps;
    pad_l.clear();
    pad_r.clear();
    pad_l.reserve(pad + n);
    pad_r.reserve(pad + n);
    pad_l.extend_from_slice(hist_l);
    pad_l.extend_from_slice(&in_l[..n]);
    pad_r.extend_from_slice(hist_r);
    pad_r.extend_from_slice(&in_r[..n]);

    // Parallelize Left/Right convolution on heavy FIR filters (>= 128 taps)
    if max_taps >= 128 && n >= 256 {
        let worker = stereo_worker.get_or_insert_with(StereoConvolveWorker::spawn);
        let pad_job = std::mem::take(pad_l);
        let out_job = std::mem::take(worker_out_l);
        match worker.dispatch(StereoJob {
            bank: worker_bank.clone(),
            factor,
            pad,
            n,
            total_gain,
            pad_buf: pad_job,
            out_buf: out_job,
        }) {
            Ok(()) => {
                convolve_channel(poly_bank, factor, pad, n, total_gain, pad_r, out_r);
                let (done_pad_l, mut done_out_l) = worker.wait_done();
                *pad_l = done_pad_l;
                if out_l.is_empty() {
                    std::mem::swap(out_l, &mut done_out_l);
                } else {
                    out_l.extend_from_slice(&done_out_l);
                }
                *worker_out_l = done_out_l;
                let keep_start = pad_l.len() - pad;
                hist_l.copy_from_slice(&pad_l[keep_start..]);
                hist_r.copy_from_slice(&pad_r[keep_start..]);
                return;
            }
            Err(rejected) => {
                *pad_l = rejected.pad_buf;
                *worker_out_l = rejected.out_buf;
            }
        }
    }

    // Single-threaded fused stereo pass: loads filter taps `&entry.g` once for both L and R
    out_l.reserve(n * factor);
    out_r.reserve(n * factor);
    for i in 0..n {
        let base_idx = pad + i;
        for ph in 0..factor {
            let entry = &poly_bank.entries[ph];
            let t = entry.t;
            let start = base_idx + 1 - t;
            let (l, r) = crate::fir::polyphase_dot_product_stereo(
                &pad_l[start..start + t],
                &pad_r[start..start + t],
                &entry.g,
            );
            out_l.push(l * total_gain);
            out_r.push(r * total_gain);
        }
    }

    let keep_start = pad_l.len() - pad;
    hist_l.copy_from_slice(&pad_l[keep_start..]);
    hist_r.copy_from_slice(&pad_r[keep_start..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_impulse_response_applies_with_and_without_upsampling() {
        fn half_level_mono(_: &str) -> Option<(u32, Vec<Vec<f64>>)> {
            let mut ir = vec![0.0; 256];
            ir[0] = 0.5;
            Some((44_100, vec![ir]))
        }
        let sine: Vec<f64> = (0..22_050)
            .map(|i| 0.4 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 48_000.0).sin())
            .collect();
        for (enabled, target_rate) in [(false, 48_000), (true, 96_000)] {
            let level = |ir: Option<(String, IrReader)>| {
                let cfg = RealtimeDspConfig { enabled, target_rate, headroom_db: 0.0, ir, ..Default::default() };
                let mut dsp = RealtimeDspPipeline::new(48_000, &cfg);
                let mut out = Vec::new();
                for part in sine.chunks(480) {
                    dsp.process_to_pcm32_into(part, part, 1.0, &mut out);
                }
                let side = |at: usize| {
                    let frames = out[out.len() / 2 / 8 * 8..].chunks_exact(8);
                    let sum: f64 = frames
                        .map(|f| i32::from_le_bytes(f[at..at + 4].try_into().unwrap()) as f64 / 2f64.powi(31))
                        .map(|v| v * v)
                        .sum();
                    (sum / (out.len() / 2 / 8) as f64).sqrt()
                };
                (side(0), side(4))
            };
            let plain = level(None);
            let corrected = level(Some(("test".into(), half_level_mono)));
            assert!((corrected.0 / plain.0 - 0.5).abs() < 0.005, "{enabled}: {corrected:?} {plain:?}");
            assert!((corrected.1 / plain.1 - 0.5).abs() < 0.005, "{enabled}: {corrected:?} {plain:?}");
        }
    }

    #[test]
    fn test_live_headroom_works_without_upsampling() {
        let input: Vec<f64> = (0..44_100).map(|i| 0.5 * (i as f64 * 0.05).sin()).collect();
        let peak = |headroom_db: f64| {
            let cfg = RealtimeDspConfig { headroom_db, ..Default::default() };
            let out = RealtimeDspPipeline::new(44_100, &cfg).process_to_pcm24(&input, &input, 1.0);
            let max = out
                .chunks_exact(3)
                .map(|b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8).unsigned_abs())
                .max()
                .unwrap();
            20.0 * (max as f64 / 8_388_608.0).log10()
        };
        assert!((peak(0.0) + 6.02).abs() < 0.01);
        assert!((peak(-6.0) + 12.02).abs() < 0.01);
    }

    #[test]
    fn test_live_declip_keeps_headroom_for_rebuilt_peaks() {
        let fs = 44_100;
        let tone = |i: usize| {
            let t = 2.0 * std::f64::consts::PI * i as f64 / fs as f64;
            // The level moves, as a limiter merely turns a steady tone down
            let level = 1.0 + 0.4 * (t * 9.0).sin();
            level * (0.65 * (t * 440.0).sin() + 0.35 * (t * 1130.0 + 0.4).sin())
        };
        let n = 2 * fs;
        let clipped: Vec<f64> = (0..n).map(|i| tone(i).clamp(-1.0, 1.0)).collect();
        // Error against the unclipped tone at the best delay and level
        let error = |declip: bool, declip_headroom_db: f64| {
            let cfg = RealtimeDspConfig {
                extra: LiveExtraConfig { declip, declip_headroom_db, ..Default::default() },
                ..Default::default()
            };
            let mut dsp = RealtimeDspPipeline::new(fs as u32, &cfg);
            let mut out: Vec<f64> = Vec::new();
            for chunk in clipped.chunks(441) {
                out.extend(dsp.process_to_pcm24(chunk, chunk, 1.0).chunks_exact(6).map(|b| {
                    (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f64 / 8_388_608.0
                }));
            }
            (0..3000usize)
                .map(|lag| {
                    let pairs = (30_000..40_000).map(|i| (tone(i), out[i + lag]));
                    let (mut tt, mut to, mut oo) = (0.0, 0.0, 0.0);
                    pairs.for_each(|(t, o)| {
                        tt += t * t;
                        to += t * o;
                        oo += o * o;
                    });
                    1.0 - to * to / (tt * oo)
                })
                .fold(f64::MAX, f64::min)
        };
        let (off, tight, roomy) = (error(false, -4.0), error(true, 0.0), error(true, -4.0));
        println!("live declip error: off {off:.2e}, no headroom {tight:.2e}, -4 dB {roomy:.2e}");
        assert!(roomy < 0.1 * off && roomy < 0.1 * tight);

        let gain = |declip| {
            let extra = LiveExtraConfig { declip, declip_headroom_db: -4.0, ..Default::default() };
            let cfg = RealtimeDspConfig { headroom_db: -3.0, extra, ..Default::default() };
            20.0 * RealtimeDspPipeline::new(44_100, &cfg).headroom_gain().log10()
        };
        assert!((gain(false) + 3.0).abs() < 1e-9 && (gain(true) + 4.0).abs() < 1e-9);
    }

    #[test]
    fn test_live_peq_and_crossfeed_match_whole_track_processing() {
        use crate::peq::BiquadType;
        let fs = 44_100;
        let bands = vec![
            PeqBand { filter_type: BiquadType::Lowshelf, f0: 110.0, gain_db: 4.5, q: 0.707 },
            PeqBand { filter_type: BiquadType::Peaking, f0: 3000.0, gain_db: -3.0, q: 1.4 },
        ];
        let n = 8820;
        let tone = |f: f64| -> Vec<f64> {
            (0..n).map(|i| 0.3 * (2.0 * std::f64::consts::PI * f * i as f64 / fs as f64).sin()).collect()
        };
        let (in_l, in_r) = (tone(80.0), tone(2500.0));

        let (mut want_l, mut want_r) = (in_l.clone(), in_r.clone());
        PeqChain::new(fs as f64, -5.0, &bands).apply_in_place(&mut want_l, &mut want_r);
        crate::apply_crossfeed_stereo(&mut want_l, &mut want_r, fs as f64, "meier", 5.0);

        let cfg = RealtimeDspConfig {
            peq: Some(LivePeqConfig { pre_gain_db: -5.0, bands }),
            crossfeed: Some(LiveCrossfeedConfig { preset: "meier".into(), level: 5.0 }),
            ..Default::default()
        };
        let mut dsp = RealtimeDspPipeline::new(fs, &cfg);
        assert!(!dsp.is_bit_perfect(1.0));
        let mut pos = 0;
        for len in [441, 7, 1024].into_iter().cycle() {
            let end = (pos + len).min(n);
            dsp.process_effects(&in_l[pos..end], &in_r[pos..end]);
            assert!(dsp.run_stage1(1.0, false));
            for i in pos..end {
                assert!((dsp.scratch_s1_l[i - pos] - want_l[i]).abs() < 1e-9, "left {i}");
                assert!((dsp.scratch_s1_r[i - pos] - want_r[i]).abs() < 1e-9, "right {i}");
            }
            pos = end;
            if pos == n {
                break;
            }
        }
    }

    fn with_crossfeed(preset: &str, level: f64) -> RealtimeDspConfig {
        RealtimeDspConfig {
            enabled: true,
            target_rate: 176_400,
            crossfeed: Some(LiveCrossfeedConfig { preset: preset.into(), level }),
            ..Default::default()
        }
    }

    /// Play a 200 Hz tone, left only, for a second and a half, changing the settings at the given
    /// packets of 10 ms. Returns the left output ahead of the limiter.
    fn play_with_changes(cfg: &RealtimeDspConfig, changes: &[(usize, &RealtimeDspConfig)]) -> Vec<f64> {
        let mut dsp = RealtimeDspPipeline::new(44_100, cfg);
        let mut out = Vec::new();
        for packet in 0..150 {
            for (_, next) in changes.iter().filter(|c| c.0 == packet) {
                assert!(dsp.switch_to(RealtimeDspPipeline::new(44_100, next)));
            }
            let l: Vec<f64> = (packet * 441..(packet + 1) * 441)
                .map(|i| 0.5 * (2.0 * std::f64::consts::PI * 200.0 * i as f64 / 44_100.0).sin())
                .collect();
            dsp.process_effects(&l, &vec![0.0; 441]);
            assert!(dsp.run_stage1(dsp.headroom_gain, false));
            out.extend_from_slice(&dsp.scratch_s1_l);
        }
        assert!(dsp.fade.is_none());
        out
    }

    fn largest_step(x: &[f64]) -> f64 {
        x.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f64::max)
    }

    #[test]
    fn test_changing_settings_fades_without_click_or_delay() {
        let old = with_crossfeed("meier", 1.0);
        let new = RealtimeDspConfig { headroom_db: -3.0, ..with_crossfeed("bauer", 10.0) };
        let (all_old, all_new) = (play_with_changes(&old, &[]), play_with_changes(&new, &[]));
        let out = play_with_changes(&old, &[(50, &new)]);
        assert_eq!(out.len(), all_old.len());

        let at = 50 * 441 * 4;
        // The upsampler still plays earlier input, so nothing changes at once.
        assert!(out[..at + 1000].iter().zip(&all_old).all(|(a, b)| (a - b).abs() < 1e-12));
        let end = at + 44_100 * 4 * 4 / 10;
        assert!(out[end..].iter().zip(&all_new[end..]).all(|(a, b)| (a - b).abs() < 1e-9));
        let steady = largest_step(&all_old[44_100..]).max(largest_step(&all_new[44_100..]));
        assert!(largest_step(&out[44_100..]) < steady * 1.01);

        // Never louder or quieter than both settings, per period of the tone
        let peak = |x: &[f64]| x.iter().fold(0.0f64, |m, v| m.max(v.abs()));
        let (a, b) = (peak(&all_old[44_100..]), peak(&all_new[44_100..]));
        for period in out[44_100..].chunks_exact(882) {
            assert!((a.min(b) * 0.99..=a.max(b) * 1.01).contains(&peak(period)));
        }
    }

    #[test]
    fn test_quick_changes_in_a_row_stay_smooth() {
        let (a, b, c) = (with_crossfeed("meier", 1.0), with_crossfeed("bauer", 10.0), with_crossfeed("chumoy", 5.0));
        let steady = largest_step(&play_with_changes(&a, &[])[44_100..]);
        let out = play_with_changes(&a, &[(50, &b), (60, &c), (70, &a)]);
        assert!(largest_step(&out[44_100..]) < steady * 1.01);
    }

    #[test]
    fn test_effects_with_delay_leave_no_gap_when_switched_on() {
        let off = RealtimeDspConfig { enabled: true, target_rate: 176_400, ..Default::default() };
        let read: IrReader = |_| {
            let mut ir = vec![0.0; 6000];
            ir[3000] = 1.0;
            Some((44_100, vec![ir]))
        };
        let conv = RealtimeDspConfig { ir: Some(("switch-test.wav".into(), read)), ..off.clone() };
        let conv_crossfeed = RealtimeDspConfig { ir: conv.ir.clone(), ..with_crossfeed("meier", 1.0) };
        let aligned = RealtimeDspConfig {
            extra: LiveExtraConfig { declip: true, delay_l_ms: 10.0, ..Default::default() },
            ..off.clone()
        };
        let steady = largest_step(&play_with_changes(&off, &[])[44_100..]);
        for (from, to) in [(&off, &conv), (&conv, &conv_crossfeed), (&off, &aligned), (&conv, &off)] {
            let out = play_with_changes(from, &[(50, to)]);
            assert!(largest_step(&out[70_000..]) < steady * 1.05);
        }
        // An unchanged convolution goes on playing the audio it has received.
        let out = play_with_changes(&conv, &[(50, &conv_crossfeed)]);
        let want = play_with_changes(&conv_crossfeed, &[]);
        let end = (50 + 32) * 441 * 4;
        assert!(out[end..].iter().zip(&want[end..]).all(|(a, b)| (a - b).abs() < 1e-9));
    }

    #[test]
    fn test_switching_back_to_no_processing_is_bit_exact_again() {
        for (pcm_bits, dac_bits) in [(24, 0), (32, 24)] {
            let extra = LiveExtraConfig { dac_bits, ..Default::default() };
            let off = RealtimeDspConfig { pcm_bits, extra, ..Default::default() };
            let on = RealtimeDspConfig { headroom_db: -4.0, crossfeed: with_crossfeed("bauer", 5.0).crossfeed, ..off.clone() };
            let input: Vec<f64> = (0..441).map(|i| ((i * 7919) % 100_000) as f64 / 8_388_608.0).collect();
            let mut plain = RealtimeDspPipeline::new(44_100, &off);
            let mut dsp = RealtimeDspPipeline::new(44_100, &on);
            for packet in 0..60 {
                if packet == 10 {
                    assert!(dsp.switch_to(RealtimeDspPipeline::new(44_100, &off)));
                }
                let (a, b) = (dsp.process_to_output(&input, &input, 1.0), plain.process_to_output(&input, &input, 1.0));
                assert_eq!(a.len(), b.len());
                assert!(packet < 45 || a == b, "packet {packet}");
            }
        }
    }

    #[test]
    fn test_switching_keeps_dsd_stream_going_and_restarts_other_formats() {
        let dsd = |level| RealtimeDspConfig { dsd_mode: "dsd64".into(), ..with_crossfeed("bauer", level) };
        let mut steady = RealtimeDspPipeline::new(44_100, &dsd(2.0));
        let mut dsp = RealtimeDspPipeline::new(44_100, &dsd(2.0));
        let input = vec![0.1; 441];
        for packet in 0..60 {
            if packet == 20 {
                assert!(dsp.switch_to(RealtimeDspPipeline::new(44_100, &dsd(9.0))));
            }
            let (a, b) = (dsp.process_to_output(&input, &input, 1.0), steady.process_to_output(&input, &input, 1.0));
            assert_eq!(a.len(), b.len(), "packet {packet}");
        }
        assert!(!dsp.switch_to(RealtimeDspPipeline::new(44_100, &with_crossfeed("bauer", 9.0))));
        assert_eq!(dsp.dsd_rate(), 0);
        let other_filter = RealtimeDspConfig { filter_name: "precise-linear".into(), ..with_crossfeed("bauer", 9.0) };
        assert!(!dsp.switch_to(RealtimeDspPipeline::new(44_100, &other_filter)));
    }

    #[test]
    fn test_realtime_pipeline_44k1_to_176k4_pcm() {
        let cfg = RealtimeDspConfig {
            enabled: true,
            target_rate: 176_400,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: String::new(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            ..Default::default()
        };
        let mut dsp = RealtimeDspPipeline::new(44_100, &cfg);
        assert_eq!(dsp.input_rate(), 44_100);
        assert_eq!(dsp.output_rate(), 176_400);
        assert_eq!(dsp.dsd_rate(), 0);
        let in_l: Vec<f64> = (0..352)
            .map(|i| 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 44_100.0).sin())
            .collect();
        let pcm24 = dsp.process_to_pcm24(&in_l, &in_l, 1.0);
        assert_eq!(pcm24.len(), 352 * 4 * 6);
        assert!(pcm24.iter().any(|&b| b != 0));
    }

    #[test]
    fn test_realtime_pipeline_48k_to_192k_pcm() {
        let cfg = RealtimeDspConfig {
            enabled: true,
            target_rate: 192_000,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: String::new(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            ..Default::default()
        };
        let mut dsp = RealtimeDspPipeline::new(48_000, &cfg);
        assert_eq!(dsp.input_rate(), 48_000);
        assert_eq!(dsp.output_rate(), 192_000);
        let in_l = vec![0.25f64; 480];
        let in_r = vec![-0.25f64; 480];
        let out = dsp.process_to_output(&in_l, &in_r, 1.0);
        assert_eq!(out.len(), 1920 * 6);
    }

    #[test]
    fn test_realtime_pipeline_48k_to_dsd64() {
        let cfg = RealtimeDspConfig {
            enabled: true,
            target_rate: 352_800,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: "dsd64".to_string(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            ..Default::default()
        };
        let mut dsp = RealtimeDspPipeline::new(48_000, &cfg);
        assert_eq!(dsp.output_rate(), 352_800);
        assert_eq!(dsp.dsd_rate(), 2_822_400);

        let mut total_bytes = 0usize;
        for _ in 0..15 {
            let in_l = vec![0.2f64; 480];
            let in_r = vec![-0.2f64; 480];
            let out = dsp.process_to_output(&in_l, &in_r, 1.0);
            assert_eq!(out.len() % 8192, 0);
            total_bytes += out.len();
        }
        assert!(total_bytes >= 8192);
    }

    #[test]
    fn test_realtime_pipeline_44k1_to_dsd256_and_reset() {
        let cfg = RealtimeDspConfig {
            enabled: true,
            target_rate: 352_800,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: "dsd256".to_string(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            ..Default::default()
        };
        let mut dsp = RealtimeDspPipeline::new(44_100, &cfg);
        assert_eq!(dsp.dsd_rate(), 11_289_600);
        let in_l: Vec<f64> = (0..352)
            .map(|i| 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 44_100.0).sin())
            .collect();
        let out = dsp.process_to_output(&in_l, &in_l, 1.0);
        assert!(out.len() >= 8192);
        assert_eq!(out.len() % 8192, 0);

        dsp.reset();
        let out_after_reset = dsp.process_to_output(&in_l, &in_l, 1.0);
        assert!(out_after_reset.len() >= 8192);
        assert_eq!(out_after_reset.len() % 8192, 0);
    }

    fn pcm24_to_f64(bytes: &[u8]) -> (Vec<f64>, Vec<f64>) {
        let v = |b: &[u8]| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f64 / 8_388_608.0;
        bytes.chunks_exact(6).map(|f| (v(&f[..3]), v(&f[3..]))).unzip()
    }

    fn run_pcm(cfg: &RealtimeDspConfig, l: &[f64], r: &[f64]) -> (Vec<f64>, Vec<f64>) {
        let mut dsp = RealtimeDspPipeline::new(44_100, cfg);
        let (mut all, mut out) = (Vec::new(), Vec::new());
        for (a, b) in l.chunks(1408).zip(r.chunks(1408)) {
            dsp.process_to_pcm24_into(a, b, 1.0, &mut out);
            all.extend_from_slice(&out);
        }
        pcm24_to_f64(&all)
    }

    fn loud_mix(n: usize) -> Vec<f64> {
        let s: Vec<f64> = (0..n)
            .map(|i| {
                let t = 2.0 * std::f64::consts::PI * i as f64 / 44_100.0;
                (t * 80.0).sin() * 0.5 + (t * 997.0).sin() * 0.35 + (t * 6100.0).sin() * 0.2 + (t * 9300.0).sin() * 0.15
            })
            .collect();
        let max = s.iter().fold(0.0f64, |m, v| m.max(v.abs()));
        s.iter().map(|v| v / max * 0.98).collect()
    }

    #[test]
    fn test_loud_live_audio_with_enhancer_or_analog_does_not_clip() {
        let mix = loud_mix(88_200);
        for (enhance, analog) in [("light", ""), ("medium", ""), ("strong", ""), ("", "vinyl"), ("", "tape"), ("", "cassette")] {
            let cfg = RealtimeDspConfig {
                radio_enhance: enhance.into(),
                analog_mode: analog.into(),
                analog_amount: 1.0,
                ..Default::default()
            };
            let (l, r) = run_pcm(&cfg, &mix, &mix);
            let peak = crate::dither::estimate_stereo_true_peak_8x(&l, &r);
            println!("{enhance}{analog}: true peak {:.2} dBTP", 20.0 * peak.log10());
            assert!(peak < 0.95, "{enhance}{analog}: {peak}");
        }
    }

    #[test]
    fn test_live_output_is_bit_exact_with_everything_off() {
        let q = |v: f64| (v * 8_388_607.0).round() / 8_388_608.0;
        let l: Vec<f64> = loud_mix(20_000).iter().map(|v| q(*v)).collect();
        let r: Vec<f64> = l.iter().map(|v| -v).collect();
        // Settings that change nothing: they leave the output alone as well
        for extra in [
            LiveExtraConfig::default(),
            LiveExtraConfig { dither: "shaped".into(), dac_bits: 24, loudness_db: -0.2, ..Default::default() },
        ] {
            let (a, b) = run_pcm(&RealtimeDspConfig { extra, ..Default::default() }, &l, &r);
            let lag = crate::dither::StereoTruePeakLimiter::new(0.9, 44_100.0).latency();
            assert!(a[lag..] == l[..l.len() - lag] && b[lag..] == r[..r.len() - lag]);
        }

        // A source with no more bits than the DAC
        let cd: Vec<f64> = l.iter().map(|v| (v * 32_767.0).round() / 32_768.0).collect();
        for (pcm_bits, dac_bits, x) in [(24, 16, &cd), (32, 18, &cd), (32, 24, &l)] {
            let run = |dac_bits| {
                let extra = LiveExtraConfig { dac_bits, ..Default::default() };
                let mut dsp = RealtimeDspPipeline::new(44_100, &RealtimeDspConfig { pcm_bits, extra, ..Default::default() });
                x.chunks(441).flat_map(|c| dsp.process_to_output(c, c, 1.0)).collect::<Vec<u8>>()
            };
            assert!(run(dac_bits) == run(0), "{pcm_bits} {dac_bits}");
        }
    }

    #[test]
    fn test_live_extras_reach_the_output() {
        let mix: Vec<f64> = loud_mix(44_100).iter().map(|v| v * 0.3).collect();
        let run = |extra| run_pcm(&RealtimeDspConfig { extra, ..Default::default() }, &mix, &mix);
        let rms = |x: &[f64]| (x[4000..].iter().map(|v| v * v).sum::<f64>() / (x.len() - 4000) as f64).sqrt();
        let (l0, _) = run(LiveExtraConfig::default());

        let (l, r) = run(LiveExtraConfig { balance_db: 6.0, invert_r: true, ..Default::default() });
        assert!((20.0 * (rms(&l) / rms(&l0)).log10() + 6.0).abs() < 0.01);
        assert!(r.iter().zip(&l0).all(|(a, b)| (a + b).abs() < 1e-6));
        let (l, r) = run(LiveExtraConfig { delay_l_ms: 10.0, ..Default::default() });
        assert!((441..44_100).all(|i| (l[i] - r[i - 441]).abs() < 5e-6));

        let (l, _) = run(LiveExtraConfig { dac_bits: 16, ..Default::default() });
        assert!(l.iter().all(|v| (v * 32_768.0).fract() == 0.0));
        // Shaped dither has more noise in total, no dither the least
        let noise = |dither: &str| {
            let (l, _) = run(LiveExtraConfig { dac_bits: 16, dither: dither.into(), ..Default::default() });
            rms(&l.iter().zip(&l0).map(|(a, b)| a - b).collect::<Vec<_>>())
        };
        let (none, tpdf, shaped) = (noise("none"), noise("tpdf"), noise("shibata"));
        assert!(1.5 * none < tpdf && 1.5 * tpdf < shaped, "{none} {tpdf} {shaped}");
        assert!(rms(&run(LiveExtraConfig { loudness_db: -20.0, ..Default::default() }).0) != rms(&l0));
    }

    #[test]
    fn test_live_long_filters_match_file_playback() {
        let mix: Vec<f64> = loud_mix(30_000).iter().map(|v| v * 0.5).collect();
        let neg: Vec<f64> = mix.iter().map(|v| -0.5 * v).collect();
        for (name, preset) in [
            ("poly-ext3", SincLongPreset::PolyExt3),
            ("sinc-m", SincLongPreset::PolyExt3),
            ("sinc-l", SincLongPreset::PolyExt3),
            ("poly-ext2", SincLongPreset::PolyExt3),
            ("gauss-xla", SincLongPreset::PolyExt3),
        ] {
            let cfg = RealtimeDspConfig {
                enabled: true,
                target_rate: 176_400,
                filter_name: name.into(),
                ..Default::default()
            };
            let mut dsp = RealtimeDspPipeline::new(44_100, &cfg);
            let (mut l, mut r) = (Vec::new(), Vec::new());
            for (a, b) in mix.chunks(352).zip(neg.chunks(352)) {
                dsp.process_effects(a, b);
                if dsp.run_stage1(1.0, false) {
                    l.extend_from_slice(&dsp.scratch_s1_l);
                    r.extend_from_slice(&dsp.scratch_s1_r);
                }
            }
            let lag = preset.half_in() as usize * 4;
            let stage = crate::sinc_m::SincMIntegerStage::new_with_preset(4, preset);
            let (wl, wr) = stage.upsample_range_stereo(&mix, &neg, 0, l.len() - lag);
            assert!(l.len() > 100_000);
            for i in 0..wl.len() {
                assert!((l[i + lag] - wl[i]).abs() < 1e-9 && (r[i + lag] - wr[i]).abs() < 1e-9, "{name}: {i}");
            }
        }
    }

    #[test]
    fn test_resolve_realtime_filter_id_bugfixes() {
        assert_eq!(resolve_realtime_filter_id("smooth-linear"), "smooth-linear");
        assert_eq!(resolve_realtime_filter_id("smooth-min"), "smooth-min");
        assert_eq!(resolve_realtime_filter_id("precise-min"), "hqp-psg-long-mp");
        assert_eq!(resolve_realtime_filter_id("minimum"), "hqp-psg-long-mp");
        assert_eq!(resolve_realtime_filter_id("precise-linear"), "roo-gauss-pro");
        assert_eq!(resolve_realtime_filter_id("gauss-long"), "roo-gauss-pro");
        assert_eq!(resolve_realtime_filter_id("poly-sinc-gauss-long"), "roo-gauss-pro");
        assert_eq!(resolve_realtime_filter_id("roo-ps-gauss-long"), "roo-gauss-pro");
        assert_eq!(resolve_realtime_filter_id("roo-gauss-pro"), "roo-gauss-pro");
        assert_eq!(resolve_realtime_filter_id("roo-gauss-pro-mid"), "roo-gauss-pro-mid");
        assert_eq!(resolve_realtime_filter_id("roo-gauss-short-mid"), "roo-gauss-short-mid");
        assert_eq!(resolve_realtime_filter_id("hqp-psg-long-mp"), "hqp-psg-long-mp");
        assert_eq!(resolve_realtime_filter_id("gauss-hires-lp"), "roo-gauss-pro");
        assert_eq!(resolve_realtime_filter_id("poly-sinc-gauss-hires-lp"), "roo-gauss-pro");
        assert_eq!(resolve_realtime_filter_id("uf-slot1"), "uf-slot1");
        assert_eq!(resolve_realtime_filter_id("gauss"), "gauss");
    }

    #[test]
    fn test_realtime_pipeline_heavy_fir_parallel_lr() {
        let cfg = RealtimeDspConfig {
            enabled: true,
            target_rate: 176_400,
            filter_name: "gauss-long".to_string(),
            headroom_db: -3.0,
            dsd_mode: String::new(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            ..Default::default()
        };
        let mut dsp = RealtimeDspPipeline::new(44_100, &cfg);
        assert!(dsp.max_taps() >= 128);
        let in_l: Vec<f64> = (0..352)
            .map(|i| 0.4 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 44_100.0).sin())
            .collect();
        let mut out_buf = Vec::new();
        dsp.process_to_output_into(&in_l, &in_l, 1.0, &mut out_buf);
        assert_eq!(out_buf.len(), 352 * 4 * 6);
        // Verify Left and Right companion threads produced matched PCM24 output within decorrelated Shibata noise-shaping dither bounds
        let decode_i24 = |b: &[u8]| -> i32 {
            let raw = (b[0] as i32) | ((b[1] as i32) << 8) | ((b[2] as i32) << 16);
            (raw << 8) >> 8
        };
        let mut sum_diff: i64 = 0;
        let mut n_frames: usize = 0;
        for frame in out_buf.chunks_exact(6) {
            let l_i24 = decode_i24(&frame[0..3]);
            let r_i24 = decode_i24(&frame[3..6]);
            let diff = l_i24 - r_i24;
            assert!(diff.abs() <= 32, "L/R parallel mismatch: {} vs {}", l_i24, r_i24);
            sum_diff += diff as i64;
            n_frames += 1;
        }
        assert!(n_frames > 0);
        let mean_diff = (sum_diff as f64) / (n_frames as f64);
        assert!(mean_diff.abs() < 2.0, "L/R parallel mean drift too large: {}", mean_diff);
    }

    #[test]
    fn test_realtime_pipeline_clock_drift_asrc() {
        let cfg = RealtimeDspConfig {
            enabled: true,
            target_rate: 176_400,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: String::new(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            ..Default::default()
        };
        let in_sig: Vec<f64> = (0..4410)
            .map(|i| 0.3 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 44_100.0).sin())
            .collect();

        let mut dsp_fast = RealtimeDspPipeline::new(44_100, &cfg);
        dsp_fast.set_clock_drift_ppm(1000.0);
        let out_fewer = dsp_fast.process_to_output(&in_sig, &in_sig, 1.0);

        let mut dsp_slow = RealtimeDspPipeline::new(44_100, &cfg);
        dsp_slow.set_clock_drift_ppm(-1000.0);
        let out_more = dsp_slow.process_to_output(&in_sig, &in_sig, 1.0);

        assert!(out_more.len() > out_fewer.len());
        assert_eq!(out_more.len() % 6, 0);
        assert_eq!(out_fewer.len() % 6, 0);
    }

    #[test]
    fn test_dc_blocker_strips_dc_and_preserves_audio() {
        let mut dc = StereoDcBlocker::new(48_000.0);
        let n = 24_000usize; // 0.5 s
        let mut l = Vec::with_capacity(n);
        let mut r = Vec::with_capacity(n);
        for i in 0..n {
            let s = 0.4 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 48_000.0).sin();
            l.push(0.25 + s);
            r.push(-0.35 + s);
        }
        dc.process_in_place(&mut l, &mut r);

        let mean_l: f64 = l[n / 2..].iter().sum::<f64>() / (n / 2) as f64;
        let mean_r: f64 = r[n / 2..].iter().sum::<f64>() / (n / 2) as f64;
        assert!(mean_l.abs() < 0.005, "DC offset remained in L: {}", mean_l);
        assert!(mean_r.abs() < 0.005, "DC offset remained in R: {}", mean_r);

        let rms_l = (l[n / 2..].iter().map(|v| v * v).sum::<f64>() / (n / 2) as f64).sqrt();
        let expected_rms = 0.4 / std::f64::consts::SQRT_2;
        assert!((rms_l - expected_rms).abs() < 0.01, "1kHz gain shifted: {} vs {}", rms_l, expected_rms);
    }

    #[test]
    fn test_realtime_asrc96_true_peak_and_pcm32() {
        let mut asrc = StreamingHermiteResampler::new(96_000, 44_100);
        let n = 8192usize;
        let in_l: Vec<f64> = (0..n)
            .map(|i| 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 96_000.0).sin())
            .collect();
        let in_r: Vec<f64> = (0..n)
            .map(|i| 0.5 * (2.0 * std::f64::consts::PI * 30_000.0 * i as f64 / 96_000.0).sin())
            .collect();
        let (mut ol, mut or) = (Vec::new(), Vec::new());
        asrc.process(&in_l, &in_r, &mut ol, &mut or);
        let trim = 128usize;
        let rms_l = (ol[trim..ol.len() - trim].iter().map(|v| v * v).sum::<f64>() / (ol.len() - 2 * trim) as f64).sqrt();
        let rms_r = (or[trim..or.len() - trim].iter().map(|v| v * v).sum::<f64>() / (or.len() - 2 * trim) as f64).sqrt();
        assert!(rms_l > 0.30, "1kHz passband too quiet: {}", rms_l);
        assert!(rms_r < 0.001, "30kHz alias exceeded -60 dB: {}", rms_r);

        // Verify True-Peak guard & 32-bit PCM output
        let cfg = RealtimeDspConfig {
            enabled: true,
            target_rate: 96_000,
            filter_name: "gauss".to_string(),
            headroom_db: 0.0,
            dsd_mode: String::new(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            ..Default::default()
        };
        let mut dsp = RealtimeDspPipeline::new(48_000, &cfg);
        dsp.set_dc_blocker(true);
        let hot: Vec<f64> = (0..512)
            .map(|i| 1.04 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 48_000.0).sin())
            .collect();
        let pcm32 = dsp.process_to_pcm32(&hot, &hot, 1.0);
        assert_eq!(pcm32.len(), 512 * 2 * 8);
        let peak_i32 = pcm32
            .chunks_exact(4)
            .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]).unsigned_abs())
            .max()
            .unwrap_or(0) as f64
            / 2_147_483_648.0;
        assert!(peak_i32 <= 0.955, "True-Peak protection failed in pcm32: {}", peak_i32);

        // Verify E4: pcm_bits == 32 dispatches 8-byte stereo frames through process_to_output_into
        let cfg32 = RealtimeDspConfig {
            pcm_bits: 32,
            ..cfg
        };
        let mut dsp32 = RealtimeDspPipeline::new(48_000, &cfg32);
        assert_eq!(dsp32.pcm_bits(), 32);
        let mut out32 = Vec::new();
        dsp32.process_to_output_into(&hot[..256], &hot[..256], 1.0, &mut out32);
        assert_eq!(out32.len(), 256 * 2 * 8);
    }

    #[test]
    fn test_upgraded_asrc_stopband_and_16x_pcm_cap() {
        // 1. Verify 16x live PCM support (48k -> 768k, 44.1k -> 705.6k)
        let cfg_768 = RealtimeDspConfig {
            enabled: true,
            target_rate: 768_000,
            filter_name: "gauss-long".to_string(),
            headroom_db: -3.0,
            ..Default::default()
        };
        let dsp_768 = RealtimeDspPipeline::new(48_000, &cfg_768);
        assert_eq!(dsp_768.output_rate(), 768_000);
        let dsp_705 = RealtimeDspPipeline::new(44_100, &cfg_768);
        assert_eq!(dsp_705.output_rate(), 705_600);

        // 2. Verify upgraded 160-tap / 2048-phase ASRC stopband at 96k -> 44.1k
        let mut asrc = StreamingHermiteResampler::new(96_000, 44_100);
        let n = 16_384usize;
        let in_pass: Vec<f64> = (0..n)
            .map(|i| 0.5 * (2.0 * std::f64::consts::PI * 18_000.0 * i as f64 / 96_000.0).sin())
            .collect();
        let in_stop: Vec<f64> = (0..n)
            .map(|i| 0.5 * (2.0 * std::f64::consts::PI * 24_000.0 * i as f64 / 96_000.0).sin())
            .collect();
        let (mut ol, mut or) = (Vec::new(), Vec::new());
        asrc.process(&in_pass, &in_stop, &mut ol, &mut or);
        let trim = 256usize;
        let rms = |s: &[f64]| -> f64 {
            (s.iter().map(|v| v * v).sum::<f64>() / s.len() as f64).sqrt()
        };
        let ref_rms = 0.5 / std::f64::consts::SQRT_2;
        let pass_db = 20.0 * (rms(&ol[trim..ol.len() - trim]) / ref_rms).max(1e-18).log10();
        let stop_db = 20.0 * (rms(&or[trim..or.len() - trim]) / ref_rms).max(1e-18).log10();
        println!("ASRC 96k->44.1k: 18kHz={pass_db:+.4}dB, 24kHz_alias={stop_db:.1}dB");
        assert!(pass_db.abs() < 0.05, "ASRC 18kHz passband droop: {pass_db:.4} dB");
        assert!(stop_db < -130.0, "ASRC 24kHz stopband alias too high: {stop_db:.1} dB");
    }
}
