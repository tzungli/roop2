//! Quantization Dither & Noise Shaping Subsystem
//!
//! Provides mathematically rigorous, audiophile-grade quantization dither and noise shaping
//! for both high-precision PCM wordlength reduction (64-bit float -> 24-bit / 16-bit) and
//! 1-bit DSD Delta-Sigma modulation:
//!
//! 1. **TPDF (Triangular Probability Density Function)**:
//!    Formed by the difference of two independent uniform random variables (2 LSB peak-to-peak).
//!    Conforms to Lipshitz & Vanderkooy's Theorem: completely decorrelates both the first and
//!    second moments of quantization error from the input audio signal, eliminating harmonic
//!    distortion, intermodulation spurs, and signal-dependent noise modulation.
//!
//! 2. **HP-TPDF (High-Pass Filtered TPDF)**:
//!    Applies a differentiating filter H(z) = 1 - z^-1 to the triangular dither sequence.
//!    Shapes dither energy with a +6 dB/octave tilt, depressing noise in the ear's most sensitive
//!    frequency range (100 Hz - 4 kHz) by ~3.5 dB while tilting it towards high frequencies.
//!
//! 3. **Noise Shaped (Psychoacoustically Weighted Noise Shaping)**:
//!    Lipshitz-Vanderkooy / F-weighted 3rd-order error-feedback loop. Places a spectral notch
//!    at 3.5 kHz - 4 kHz (minimum audible threshold of human hearing, ISO 226), yielding
//!    an effective subjective noise floor reduction of 12 dB to 15 dB.
//!
//! 4. **Gaussian Dither (Box-Muller Normal Distribution)**:
//!    Generates true unbounded Gaussian noise N(0, sigma^2). Particularly vital for high-order
//!    Delta-Sigma modulators (DSD), completely disrupting internal integrator limit cycles and
//!    idle tones even during digital silence and DC offsets.
//!
//! 5. **None (Bit-Exact Truncation)**:
//!    Pass-through rounding without dither for measurement or bit-perfect testing.

use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

/// Quantization Dither Strategy
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DitherType {
    None,
    #[serde(alias = "tpdf")]
    Tpdf,
    #[serde(alias = "hp-tpdf", alias = "hptpdf")]
    HpTpdf,
    #[serde(alias = "shaped", alias = "noise-shaped", alias = "f-weighted")]
    NoiseShaped,
    #[serde(alias = "shibata", alias = "lns15", alias = "lns")]
    Shibata,
    #[serde(alias = "gauss", alias = "gauss1", alias = "gaussian")]
    Gauss,
}

impl Default for DitherType {
    fn default() -> Self {
        DitherType::Gauss
    }
}

impl DitherType {
    #[allow(non_upper_case_globals)]
    pub const Gauss1: DitherType = DitherType::Gauss;
    #[allow(non_upper_case_globals)]
    pub const Shaped: DitherType = DitherType::NoiseShaped;
    pub const GAUSS1: DitherType = DitherType::Gauss;
    pub const SHAPED: DitherType = DitherType::NoiseShaped;

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s.to_lowercase().trim() {
            "tpdf" => Some(DitherType::Tpdf),
            "hp-tpdf" | "hptpdf" => Some(DitherType::HpTpdf),
            "shaped" | "noise-shaped" | "f-weighted" | "psychoacoustic" => Some(DitherType::NoiseShaped),
            "shibata" | "lns15" | "lns" => Some(DitherType::Shibata),
            "gauss" | "gauss1" | "gaussian" => Some(DitherType::Gauss),
            "none" | "off" => Some(DitherType::None),
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            DitherType::Tpdf => "TPDF (標準三角形分佈 - 錄音室無失真線性)",
            DitherType::HpTpdf => "HP-TPDF (高頻加權三角形 - 聽覺感度最佳化)",
            DitherType::NoiseShaped => "Noise-Shaped (人耳等響度權衡噪聲整形 - 極致漆黑背景)",
            DitherType::Shibata => "Shibata (9階心理聲學噪聲整形 - 推向高頻無損感解析)",
            DitherType::Gauss => "Gauss (高斯溫潤分佈 - 徹底打散極限環與閒置雜音)",
            DitherType::None => "關閉 (None - 直通截斷)",
        }
    }
}

/// Fast, lock-free 64-bit SplitMix64 Pseudo-Random Number Generator
/// Eliminates low-bit linear correlation of XorShift across both PCM and 4-way DSD Gauss slicing.
#[inline(always)]
pub fn xorshift64(state: &mut u64) -> u64 {
    let s = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    *state = s;
    let mut z = s;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Uniform floating point in [0, 1) with 53 bits of precision
#[inline(always)]
pub fn rand_u01(state: &mut u64) -> f64 {
    (xorshift64(state) >> 11) as f64 * (1.0 / 9007199254740992.0)
}

/// Uniform floating point in (-1, 1)
#[inline(always)]
pub fn rand_sym(state: &mut u64) -> f64 {
    rand_u01(state) * 2.0 - 1.0
}

/// Single channel PCM Dither State
#[derive(Debug, Clone)]
pub struct PcmChannelDither {
    pub prng1: u64,
    pub prng2: u64,
    pub prev_tpdf: f64,
    pub err_history: [f64; 9],
    pub gauss_spare: Option<f64>,
    pub sample_rate: f64,
}

impl PcmChannelDither {
    pub fn new(seed1: u64, seed2: u64) -> Self {
        Self::with_sample_rate(seed1, seed2, 44100.0)
    }

    pub fn with_sample_rate(seed1: u64, seed2: u64, sample_rate: f64) -> Self {
        Self {
            prng1: if seed1 == 0 { 0x5a17_1932_74a8_b3c1 } else { seed1 },
            prng2: if seed2 == 0 { 0x3f98_2c41_d7e0_95a2 } else { seed2 },
            prev_tpdf: 0.0,
            err_history: [0.0; 9],
            gauss_spare: None,
            sample_rate: if sample_rate > 0.0 { sample_rate } else { 44100.0 },
        }
    }

    pub fn reset(&mut self) {
        self.prev_tpdf = 0.0;
        self.err_history = [0.0; 9];
        self.gauss_spare = None;
    }

    /// Generate raw dither sample in LSB units (+-1.0 LSB for TPDF)
    #[inline]
    pub fn next_dither_lsb(&mut self, dither: DitherType) -> f64 {
        match dither {
            DitherType::None => 0.0,
            DitherType::Tpdf => {
                // Difference of two independent uniform random variables
                rand_u01(&mut self.prng1) - rand_u01(&mut self.prng2)
            }
            DitherType::HpTpdf => {
                let cur = rand_u01(&mut self.prng1) - rand_u01(&mut self.prng2);
                let hp = cur - self.prev_tpdf;
                self.prev_tpdf = cur;
                hp * 0.5
            }
            DitherType::NoiseShaped | DitherType::Shibata => {
                // TPDF base dither for error-feedback loop
                rand_u01(&mut self.prng1) - rand_u01(&mut self.prng2)
            }
            DitherType::Gauss => {
                // Box-Muller transform caching both sin & cos samples (50% fewer transcendental calls)
                if let Some(spare) = self.gauss_spare.take() {
                    return spare;
                }
                let u1 = rand_u01(&mut self.prng1).max(1e-15);
                let u2 = rand_u01(&mut self.prng2);
                let r = (-2.0 * u1.ln()).sqrt() * 0.5;
                let (s, c) = (2.0 * PI * u2).sin_cos();
                self.gauss_spare = Some(r * s);
                r * c
            }
        }
    }

    #[inline(always)]
    fn noise_shaping_feedback(&self) -> f64 {
        if self.sample_rate <= 50_000.0 {
            // 44.1 / 48 kHz: Wannamaker / Lipshitz-Vanderkooy 5th-order F-weighted psychoacoustic shaper
            2.033 * self.err_history[0]
                - 2.165 * self.err_history[1]
                + 1.959 * self.err_history[2]
                - 1.590 * self.err_history[3]
                + 0.6149 * self.err_history[4]
        } else {
            // High-rate PCM (>= 88.2 kHz): 3rd-order monotonic high-pass error feedback
            1.80 * self.err_history[0] - 1.05 * self.err_history[1] + 0.22 * self.err_history[2]
        }
    }

    #[inline(always)]
    fn shibata_feedback(&self) -> f64 {
        if self.sample_rate <= 50_000.0 {
            // 9-tap psychoacoustic Shibata-style NTF tuned for 44.1 / 48 kHz:
            // Deep notch in 1–5 kHz ear-sensitivity region; pushes quantization noise cleanly above 16 kHz.
            2.412 * self.err_history[0]
                - 2.911 * self.err_history[1]
                + 2.418 * self.err_history[2]
                - 1.656 * self.err_history[3]
                + 0.946 * self.err_history[4]
                - 0.431 * self.err_history[5]
                + 0.148 * self.err_history[6]
                - 0.036 * self.err_history[7]
                + 0.005 * self.err_history[8]
        } else {
            // High-rate PCM (>= 88.2 kHz): 5th-order ultra-low-audible-noise feedback
            2.40 * self.err_history[0]
                - 2.45 * self.err_history[1]
                + 1.38 * self.err_history[2]
                - 0.43 * self.err_history[3]
                + 0.06 * self.err_history[4]
        }
    }

    #[inline(always)]
    fn push_err(&mut self, err: f64) {
        self.err_history[8] = self.err_history[7];
        self.err_history[7] = self.err_history[6];
        self.err_history[6] = self.err_history[5];
        self.err_history[5] = self.err_history[4];
        self.err_history[4] = self.err_history[3];
        self.err_history[3] = self.err_history[2];
        self.err_history[2] = self.err_history[1];
        self.err_history[1] = self.err_history[0];
        self.err_history[0] = err;
    }

    /// Transparent Inter-Sample Peak (ISP) soft-knee protection:
    /// Bit-identical linear pass-through for `|x| <= 0.995` (-0.043 dBFS);
    /// smoothly compresses transient overs above 0.995 towards ±1.0 via C¹ algebraic soft-knee
    /// `d / (1 + d)` to keep digital peaks strictly `< 1.0` after oversampling reconstruction.
    #[inline(always)]
    pub fn soft_clip_isp(x: f64) -> f64 {
        const KNEE: f64 = 0.995;
        const MARGIN: f64 = 1.0 - KNEE;
        let ax = x.abs();
        if ax <= KNEE {
            x
        } else {
            let d = (ax - KNEE) / MARGIN;
            let y = KNEE + MARGIN * (d / (1.0 + d));
            y.copysign(x)
        }
    }

    /// Quantize a normalized sample [-1.0, 1.0] to 24-bit integer [-8388608, 8388607]
    #[inline]
    pub fn quantize_24bit(&mut self, sample: f64, dither: DitherType) -> i32 {
        const SCALE: f64 = 8_388_608.0;
        let clamped = if dither == DitherType::None {
            sample.clamp(-1.0, 1.0)
        } else {
            Self::soft_clip_isp(sample)
        };
        let x = clamped * SCALE;

        match dither {
            DitherType::None => (x.round() as i64).clamp(-8388608, 8388607) as i32,
            DitherType::Tpdf | DitherType::HpTpdf | DitherType::Gauss => {
                let d = self.next_dither_lsb(dither);
                ((x + d).round() as i64).clamp(-8388608, 8388607) as i32
            }
            DitherType::NoiseShaped | DitherType::Shibata => {
                let feedback = if dither == DitherType::Shibata {
                    self.shibata_feedback()
                } else {
                    self.noise_shaping_feedback()
                };
                let d = self.next_dither_lsb(DitherType::Tpdf);
                let input_with_fb = x - feedback;
                let target = input_with_fb + d;
                let q = (target.round() as i64).clamp(-8388608, 8388607);
                let err = (q as f64) - input_with_fb;
                self.push_err(err);
                q as i32
            }
        }
    }

    /// Quantize a normalized sample [-1.0, 1.0] to 32-bit signed integer [-2147483647, 2147483647]
    #[inline]
    pub fn quantize_32bit(&mut self, sample: f64, dither: DitherType) -> i32 {
        const SCALE: f64 = 2_147_483_648.0;
        let clamped = if dither == DitherType::None {
            sample.clamp(-1.0, 1.0)
        } else {
            Self::soft_clip_isp(sample)
        };
        let x = clamped * SCALE;

        match dither {
            DitherType::None => (x.round() as i64).clamp(-2_147_483_648, 2_147_483_647) as i32,
            DitherType::Tpdf | DitherType::HpTpdf | DitherType::Gauss => {
                let d = self.next_dither_lsb(dither);
                ((x + d).round() as i64).clamp(-2_147_483_647, 2_147_483_647) as i32
            }
            DitherType::NoiseShaped | DitherType::Shibata => {
                let feedback = if dither == DitherType::Shibata {
                    self.shibata_feedback()
                } else {
                    self.noise_shaping_feedback()
                };
                let d = self.next_dither_lsb(DitherType::Tpdf);
                let input_with_fb = x - feedback;
                let target = input_with_fb + d;
                let q = (target.round() as i64).clamp(-2_147_483_647, 2_147_483_647);
                let err = (q as f64) - input_with_fb;
                self.push_err(err);
                q as i32
            }
        }
    }

    /// Quantize a normalized sample [-1.0, 1.0] to 16-bit integer [-32768, 32767]
    #[inline]
    pub fn quantize_16bit(&mut self, sample: f64, dither: DitherType) -> i16 {
        const SCALE: f64 = 32767.0;
        let clamped = if dither == DitherType::None {
            sample.clamp(-1.0, 1.0)
        } else {
            Self::soft_clip_isp(sample)
        };
        let x = clamped * SCALE;

        match dither {
            DitherType::None => (x.round() as i64).clamp(-32768, 32767) as i16,
            DitherType::Tpdf | DitherType::HpTpdf | DitherType::Gauss => {
                let d = self.next_dither_lsb(dither);
                ((x + d).round() as i64).clamp(-32768, 32767) as i16
            }
            DitherType::NoiseShaped | DitherType::Shibata => {
                let feedback = if dither == DitherType::Shibata {
                    self.shibata_feedback()
                } else {
                    self.noise_shaping_feedback()
                };
                let d = self.next_dither_lsb(DitherType::Tpdf);
                let input_with_fb = x - feedback;
                let target = input_with_fb + d;
                let q = (target.round() as i64).clamp(-32768, 32767);
                let err = (q as f64) - input_with_fb;
                self.push_err(err);
                q as i16
            }
        }
    }
}

/// Stereo PCM Ditherer Engine
#[derive(Debug, Clone)]
pub struct StereoPcmDitherer {
    pub left: PcmChannelDither,
    pub right: PcmChannelDither,
}

impl Default for StereoPcmDitherer {
    fn default() -> Self {
        Self::with_sample_rate(44100.0)
    }
}

impl StereoPcmDitherer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_sample_rate(sample_rate: f64) -> Self {
        Self {
            left: PcmChannelDither::with_sample_rate(0x1234_5678_9abc_def0, 0xfedc_ba98_7654_3210, sample_rate),
            right: PcmChannelDither::with_sample_rate(0x0123_4567_89ab_cdef, 0x9876_5432_10fe_dcba, sample_rate),
        }
    }

    pub fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
    }

    #[inline]
    pub fn quantize_32bit(&mut self, l: f64, r: f64, dither: DitherType) -> (i32, i32) {
        (
            self.left.quantize_32bit(l, dither),
            self.right.quantize_32bit(r, dither),
        )
    }

    #[inline]
    pub fn quantize_24bit(&mut self, l: f64, r: f64, dither: DitherType) -> (i32, i32) {
        (
            self.left.quantize_24bit(l, dither),
            self.right.quantize_24bit(r, dither),
        )
    }

    #[inline]
    pub fn quantize_16bit(&mut self, l: f64, r: f64, dither: DitherType) -> (i16, i16) {
        (
            self.left.quantize_16bit(l, dither),
            self.right.quantize_16bit(r, dither),
        )
    }
}

/// Single-channel DSD Modulator Ditherer State (allows lock-free parallel L/R modulation)
#[derive(Debug, Clone)]
pub struct DsdChannelDither {
    pub prng1: u64,
    pub prng2: u64,
    pub prev_tpdf: f64,
    pub err_history: [f64; 2],
}

impl DsdChannelDither {
    pub fn new(seed1: u64, seed2: u64) -> Self {
        Self {
            prng1: seed1,
            prng2: seed2,
            prev_tpdf: 0.0,
            err_history: [0.0; 2],
        }
    }

    /// Generate single-channel dither value for 1-bit Delta-Sigma comparator input.
    #[inline(always)]
    pub fn next_dither(&mut self, dither: DitherType) -> f64 {
        const DSD_DITHER_AMP: f64 = 0.0125;
        // Scale factor for 4-way 16-bit CLT Gaussian: (0.0125 * 0.707) / (32768 * sqrt(4/3))
        const GAUSS_CLT_SCALE: f64 = (DSD_DITHER_AMP * 0.707) / 37837.22;

        match dither {
            DitherType::None => 0.0,
            DitherType::Tpdf => {
                (rand_u01(&mut self.prng1) - rand_u01(&mut self.prng2)) * DSD_DITHER_AMP
            }
            DitherType::HpTpdf => {
                let cur = (rand_u01(&mut self.prng1) - rand_u01(&mut self.prng2)) * DSD_DITHER_AMP;
                let hp = cur - self.prev_tpdf;
                self.prev_tpdf = cur;
                hp * 0.5
            }
            DitherType::NoiseShaped | DitherType::Shibata => {
                let base = (rand_u01(&mut self.prng1) - rand_u01(&mut self.prng2)) * DSD_DITHER_AMP;
                let d = base - 1.5 * self.err_history[0] + 0.56 * self.err_history[1];
                self.err_history[1] = self.err_history[0];
                self.err_history[0] = base;
                d * 0.5
            }
            DitherType::Gauss => {
                // Ultra-fast 4-way 16-bit Irwin-Hall (CLT) Gaussian approximation from one xorshift64.
                // Eliminates ln/sqrt/sin_cos overhead at 22.58 MHz (DSD512) while completely breaking limit cycles.
                let r = xorshift64(&mut self.prng1);
                let sum = (r as i16 as i32)
                    + ((r >> 16) as i16 as i32)
                    + ((r >> 32) as i16 as i32)
                    + ((r >> 48) as i16 as i32);
                (sum as f64) * GAUSS_CLT_SCALE
            }
        }
    }
}

/// Stereo DSD Modulator Ditherer Engine
///
/// Injects precision dither into 1-bit Delta-Sigma comparator inputs with optimal scaling,
/// breaking up non-linear limit cycles and eliminating audible DC idle tones.
#[derive(Debug, Clone)]
pub struct DsdDitherer {
    pub left: DsdChannelDither,
    pub right: DsdChannelDither,
}

impl Default for DsdDitherer {
    fn default() -> Self {
        Self {
            left: DsdChannelDither::new(0x9e37_79b9_7f4a_7c15, 0xbf58_476d_1ce4_e5b9),
            right: DsdChannelDither::new(0x94d0_49bb_1331_11eb, 0x673c_9b65_708f_680b),
        }
    }
}

impl DsdDitherer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Generate stereo dither values for 1-bit Delta-Sigma comparator input.
    /// Scaled optimally for 1-bit unit feedback (comparator threshold ~ 0.0).
    #[inline]
    pub fn next_stereo_dither(&mut self, dither: DitherType) -> (f64, f64) {
        (self.left.next_dither(dither), self.right.next_dither(dither))
    }
}

/// Estimate the 4x oversampled stereo True-Peak magnitude via Catmull-Rom cubic interpolation
/// so hot mastered tracks (+1 to +4 dBTP inter-sample peaks) can receive exact linear headroom
/// before high-order FIR upsampling or quantization, avoiding soft-clipping harmonic distortion.
pub fn estimate_stereo_true_peak_4x(left: &[f64], right: &[f64]) -> f64 {
    let n = left.len().min(right.len());
    if n == 0 {
        return 0.0;
    }

    let mut raw_peak = 0.0f64;
    for i in 0..n {
        let al = left[i].abs();
        let ar = right[i].abs();
        if al > raw_peak {
            raw_peak = al;
        }
        if ar > raw_peak {
            raw_peak = ar;
        }
    }
    if n < 4 || raw_peak <= 0.65 {
        return raw_peak;
    }

    let scan_channel = |ch: &[f64], mut peak: f64| -> f64 {
        for i in 1..(n - 2) {
            let p0 = ch[i - 1];
            let p1 = ch[i];
            let p2 = ch[i + 1];
            let p3 = ch[i + 2];
            // Only inspect intervals near high amplitude where ISP could exceed raw_peak
            if p1.abs() < 0.50 && p2.abs() < 0.50 {
                continue;
            }
            let y25 = (-0.0703125 * p0 + 0.8671875 * p1 + 0.2265625 * p2 - 0.0234375 * p3).abs();
            let y50 = (-0.0625 * p0 + 0.5625 * p1 + 0.5625 * p2 - 0.0625 * p3).abs();
            let y75 = (-0.0234375 * p0 + 0.2265625 * p1 + 0.8671875 * p2 - 0.0703125 * p3).abs();
            if y25 > peak { peak = y25; }
            if y50 > peak { peak = y50; }
            if y75 > peak { peak = y75; }
        }
        peak
    };

    let p_l = scan_channel(left, raw_peak);
    scan_channel(right, p_l)
}

/// Estimate the 8x oversampled stereo True-Peak magnitude using a 12-tap Kaiser-windowed sinc
/// polyphase bank (`half_len = 6`, `beta = 6.5`) per ITU-R BS.1770-4 style inter-sample peak detection.
/// Accurately catches steep brickwall Gibbs overshoots before DSD modulation or high-order FIR upsampling.
pub fn estimate_stereo_true_peak_8x(left: &[f64], right: &[f64]) -> f64 {
    let n = left.len().min(right.len());
    if n == 0 {
        return 0.0;
    }

    let mut raw_peak = 0.0f64;
    for i in 0..n {
        let al = left[i].abs();
        let ar = right[i].abs();
        if al > raw_peak {
            raw_peak = al;
        }
        if ar > raw_peak {
            raw_peak = ar;
        }
    }
    if n < 16 || raw_peak <= 0.60 {
        return raw_peak;
    }

    // Build 7 fractional phase kernels (k/8 for k=1..=7), 12 taps covering [-5 .. +6] relative to i
    const HALF: isize = 6;
    const TAPS: usize = 12;
    const BETA: f64 = 6.5;
    let i0_beta = crate::fir::bessel_i0(BETA);
    let mut phases = [[0.0f64; TAPS]; 7];
    for p in 0..7 {
        let frac = (p + 1) as f64 / 8.0;
        let mut sum = 0.0f64;
        for (idx, m) in (-5isize..=6isize).enumerate() {
            let x = frac - m as f64;
            let s = if x.abs() < 1e-12 {
                1.0
            } else {
                let arg = PI * x;
                arg.sin() / arg
            };
            let u = x / (HALF as f64);
            let w = if u.abs() >= 1.0 {
                0.0
            } else {
                crate::fir::bessel_i0(BETA * (1.0 - u * u).max(0.0).sqrt()) / i0_beta
            };
            let c = s * w;
            phases[p][idx] = c;
            sum += c;
        }
        if sum.abs() > 1e-12 {
            let inv = 1.0 / sum;
            for c in &mut phases[p] {
                *c *= inv;
            }
        }
    }

    let scan_channel = |ch: &[f64], mut peak: f64| -> f64 {
        for i in 5..(n - 7) {
            if ch[i].abs() < 0.45 && ch[i + 1].abs() < 0.45 {
                continue;
            }
            let win = &ch[i - 5..i + 7];
            for k_row in &phases {
                let mut acc = 0.0f64;
                for j in 0..TAPS {
                    acc += win[j] * k_row[j];
                }
                let a = acc.abs();
                if a > peak {
                    peak = a;
                }
            }
        }
        peak
    };

    let p_l = scan_channel(left, raw_peak);
    scan_channel(right, p_l)
}

/// Stateful smooth stereo True-Peak limiter using 8x ITU-R BS.1770-4 inter-sample peak
/// detection, smooth pre-peak attack ramp, and ~80 ms exponential release so adjacent blocks
/// never exhibit hard step gain discontinuities.
#[derive(Debug, Clone)]
pub struct StereoTruePeakLimiter {
    ceiling: f64,
    current_gain: f64,
    release_coeff: f64,
}

impl StereoTruePeakLimiter {
    pub fn new(ceiling: f64, sample_rate: f64) -> Self {
        let fs = sample_rate.max(8000.0);
        Self {
            ceiling: ceiling.clamp(0.1, 1.0),
            current_gain: 1.0,
            release_coeff: (-1.0 / (0.080 * fs)).exp(),
        }
    }

    pub fn reset(&mut self) {
        self.current_gain = 1.0;
    }

    pub fn current_gain(&self) -> f64 {
        self.current_gain
    }

    pub fn process_block(&mut self, left: &mut [f64], right: &mut [f64]) {
        let n = left.len().min(right.len());
        if n == 0 {
            return;
        }
        let tp = estimate_stereo_true_peak_8x(&left[..n], &right[..n]);
        let target_gain = if tp > self.ceiling && tp.is_finite() {
            (self.ceiling / tp).clamp(0.05, 1.0)
        } else {
            1.0
        };

        // Fast unity pass-through when limiter is idle and block is cleanly below ceiling
        if target_gain >= 1.0 - 1e-7 && (self.current_gain - 1.0).abs() <= 1e-7 {
            self.current_gain = 1.0;
            return;
        }

        if target_gain < self.current_gain {
            // Smooth attack reaching target_gain before the first hot excursion inside the block
            let pre_thresh = self.ceiling * 0.90;
            let first_hot = (0..n)
                .find(|&i| left[i].abs().max(right[i].abs()) > pre_thresh)
                .unwrap_or_else(|| n.min(16));
            let ramp_n = first_hot.clamp(1, 32).min(n);
            let start_g = self.current_gain;
            let delta = target_gain - start_g;
            let denom = ramp_n as f64;
            for i in 0..ramp_n {
                let alpha = 0.5 * (1.0 - (PI * ((i + 1) as f64) / denom).cos());
                let g = start_g + delta * alpha;
                left[i] *= g;
                right[i] *= g;
            }
            for i in ramp_n..n {
                left[i] *= target_gain;
                right[i] *= target_gain;
            }
            self.current_gain = target_gain;
        } else {
            // Exponential release toward target_gain
            let one_minus = 1.0 - self.release_coeff;
            for i in 0..n {
                self.current_gain += one_minus * (target_gain - self.current_gain);
                left[i] *= self.current_gain;
                right[i] *= self.current_gain;
            }
            if target_gain >= 1.0 && (1.0 - self.current_gain).abs() <= 1e-7 {
                self.current_gain = 1.0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_estimate_stereo_true_peak_8x_detects_isp() {
        // Worst-case fs/4 sequence [+0.95, +0.95, -0.95, -0.95] -> theoretical ISP ~ +3.0 dB (~1.34)
        let mut l = vec![0.0f64; 64];
        let r = vec![0.0f64; 64];
        for i in 16..48 {
            l[i] = match i % 4 {
                0 | 1 => 0.95,
                _ => -0.95,
            };
        }
        let tp = estimate_stereo_true_peak_8x(&l, &r);
        assert!(tp > 1.19, "Expected > +1.5 dBTP ISP on fs/4 burst, got {}", tp);
    }

    #[test]
    fn test_stereo_true_peak_limiter_smooth_attack_and_release() {
        let mut lim = StereoTruePeakLimiter::new(0.94406, 44_100.0);
        // Block 1: hot burst starting after 16 samples -> clamps smoothly before peak
        let mut l1 = vec![0.2f64; 512];
        let mut r1 = vec![-0.2f64; 512];
        for i in 16..512 {
            l1[i] = 1.25 * (2.0 * PI * 997.0 * i as f64 / 44_100.0).sin();
            r1[i] = -l1[i];
        }
        lim.process_block(&mut l1, &mut r1);
        assert!(lim.current_gain() < 0.80, "expected limiter attenuation, got {}", lim.current_gain());
        let max_l1 = l1.iter().map(|v| v.abs()).fold(0.0f64, f64::max);
        assert!(max_l1 <= 0.95, "expected clamped peak <= 0.95, got {}", max_l1);

        // Block 2: quiet DC=0.5 block immediately after hot block -> sample 0 starts from previous gain (~0.75), NO step jump to 1.0
        let g_before_b2 = lim.current_gain();
        let mut l2 = vec![0.5f64; 4096];
        let mut r2 = vec![-0.5f64; 4096];
        lim.process_block(&mut l2, &mut r2);
        assert!(
            (l2[0] / 0.5 - g_before_b2).abs() < 0.01,
            "Block 2 sample 0 must release continuously from {}, got ratio {}",
            g_before_b2,
            l2[0] / 0.5
        );
        // After ~93ms @ 44.1kHz, gain releases noticeably toward 1.0
        assert!(lim.current_gain() > g_before_b2 + 0.15);
    }
}
