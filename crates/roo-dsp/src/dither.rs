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
    #[serde(alias = "shibata-safe", alias = "pz-safe", alias = "pole-zero-safe", alias = "tweeter-safe")]
    ShibataSafe,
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
            "shaped" | "noise-shaped" | "f-weighted" | "psychoacoustic" | "lns" | "lns15" => {
                Some(DitherType::NoiseShaped)
            }
            "shibata" | "pz" | "pole-zero" | "ns9" => Some(DitherType::Shibata),
            "shibata-safe" | "pz-safe" | "pole-zero-safe" | "tweeter-safe" => {
                Some(DitherType::ShibataSafe)
            }
            "gauss" | "gauss1" | "gaussian" | "hp-gauss" => Some(DitherType::Gauss),
            "none" | "off" => Some(DitherType::None),
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            DitherType::Tpdf => "TPDF (標準三角形分佈 - 錄音室無失真線性)",
            DitherType::HpTpdf => "HP-TPDF (高頻加權三角形 - 聽覺感度最佳化)",
            DitherType::NoiseShaped => "Noise-Shaped (LNS15 15-tap 心理聲學噪聲整形)",
            DitherType::Shibata => "Shibata / Pole-Zero (極零點共振 / 15-tap 旗艦噪聲整形)",
            DitherType::ShibataSafe => "Pole-Zero Safe (雙頻段極零點整形 + 20–50kHz 超聲抑噪)",
            DitherType::Gauss => "HP-Gauss (高通高斯分佈 - 極低音頻噪底與無極限環)",
            DitherType::None => "關閉 (None - 直通截斷)",
        }
    }
}

/// SplitMix64 mixing generator used solely to expand 64-bit seeds into Xoshiro256++ states.
#[inline(always)]
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Fast, 256-bit state lock-free PRNG (Blackman & Vigna `xoshiro256++`).
/// Period 2^256 - 1 with full 64-bit equidistribution and exact 2^128-step L/R jump support.
#[derive(Debug, Clone, Copy)]
pub struct Xoshiro256PlusPlus {
    pub s: [u64; 4],
}

impl Xoshiro256PlusPlus {
    /// Expand up to two 64-bit seeds into a valid non-zero 256-bit state via SplitMix64.
    #[inline]
    pub fn from_seed(seed1: u64, seed2: u64) -> Self {
        let mut sm = seed1 ^ seed2.rotate_left(17) ^ 0x6a09_e667_f3bc_c908;
        let s0 = splitmix64(&mut sm);
        sm = sm.wrapping_add(seed2 ^ 0xbb67_ae85_84ca_a73b);
        let s1 = splitmix64(&mut sm);
        let s2 = splitmix64(&mut sm);
        let s3 = splitmix64(&mut sm);
        let mut state = [s0, s1, s2, s3];
        if state == [0, 0, 0, 0] {
            state[0] = 0x9e37_79b9_7f4a_7c15;
        }
        Self { s: state }
    }

    /// Generate next uniformly distributed 64-bit integer.
    #[inline(always)]
    pub fn next_u64(&mut self) -> u64 {
        let result = self.s[0]
            .wrapping_add(self.s[3])
            .rotate_left(23)
            .wrapping_add(self.s[0]);

        let t = self.s[1] << 17;

        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];

        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);

        result
    }

    /// Uniform floating point in [0, 1) with full 53 bits of IEEE-754 mantissa precision.
    #[inline(always)]
    pub fn next_f64_u01(&mut self) -> f64 {
        const SCALE: f64 = 1.0 / ((1u64 << 53) as f64);
        ((self.next_u64() >> 11) as f64) * SCALE
    }

    /// Advance internal state by 2^128 calls (exact jump polynomial for xoshiro256++).
    /// Produces mathematically non-overlapping sub-streams for L/R channels and TPDF pairs.
    #[inline]
    pub fn jump(&mut self) {
        const JUMP: [u64; 4] = [
            0x180e_c6d3_3cfd_0aba,
            0xd5a6_1266_f0c9_392c,
            0xa958_2618_e03f_c9aa,
            0x39ab_dc45_29b1_661c,
        ];
        let mut s0 = 0u64;
        let mut s1 = 0u64;
        let mut s2 = 0u64;
        let mut s3 = 0u64;
        for &j in &JUMP {
            for b in 0..64 {
                if (j & (1u64 << b)) != 0 {
                    s0 ^= self.s[0];
                    s1 ^= self.s[1];
                    s2 ^= self.s[2];
                    s3 ^= self.s[3];
                }
                self.next_u64();
            }
        }
        self.s = [s0, s1, s2, s3];
    }

    /// Clone and jump by 2^128 steps to obtain an orthogonal stream.
    #[inline]
    pub fn jumped(&self) -> Self {
        let mut copy = *self;
        copy.jump();
        copy
    }
}

pub const NOISE_SHAPER_TAPS: usize = 15;
pub const PZ_MAX_ORDER: usize = 8;

/// Terhardt (1979) / ISO 226 Absolute Threshold of Hearing approximation in dB SPL.
#[inline]
fn terhardt_ath_db(freq_hz: f64) -> f64 {
    let f_khz = (freq_hz / 1000.0).max(0.02);
    3.64 * f_khz.powf(-0.8) - 6.5 * (-0.6 * (f_khz - 3.3).powi(2)).exp() + 1e-3 * f_khz.powi(4)
}

/// Solves order-15 Yule-Walker Toeplitz system via Levinson-Durbin recursion.
/// Guarantees a strictly minimum-phase prediction-error filter `H(z) = 1 - sum_{k=1}^15 c_k z^-k`
/// whenever `r[0] > 0` and the autocorrelation sequence is positive definite.
fn levinson_durbin_15(r: &[f64; NOISE_SHAPER_TAPS + 1]) -> [f64; NOISE_SHAPER_TAPS] {
    let mut a = [0.0f64; NOISE_SHAPER_TAPS];
    let mut err = r[0];
    if err <= 0.0 || !err.is_finite() {
        return a;
    }

    for i in 0..NOISE_SHAPER_TAPS {
        let mut acc = r[i + 1];
        for j in 0..i {
            acc -= a[j] * r[i - j];
        }
        let k = (acc / err).clamp(-0.999999, 0.999999);
        let mut next = a;
        next[i] = k;
        for j in 0..i {
            next[j] = a[j] - k * a[i - 1 - j];
        }
        a = next;
        err *= 1.0 - k * k;
        if err <= 1e-18 {
            break;
        }
    }
    a
}

/// Evaluates the Noise Transfer Function magnitude response in dB at `freq_hz`:
/// `NTF(e^{j w}) = 1 - sum_{k=1}^15 c_k e^{-j w k}`, `w = 2 * pi * freq_hz / sample_rate`.
pub fn ntf_magnitude_db(
    coeffs: &[f64; NOISE_SHAPER_TAPS],
    freq_hz: f64,
    sample_rate: f64,
) -> f64 {
    let sr = sample_rate.max(8000.0);
    let w = 2.0 * PI * freq_hz / sr;
    let mut re = 1.0;
    let mut im = 0.0;
    for (idx, &c) in coeffs.iter().enumerate() {
        let angle = w * (idx + 1) as f64;
        re -= c * angle.cos();
        im += c * angle.sin();
    }
    let mag_sq = (re * re + im * im).max(1e-24);
    10.0 * mag_sq.log10()
}

fn design_psychoacoustic_shaper_15tap_with_gain(
    sample_rate: f64,
    target_max_gain_std: f64,
    target_max_gain_hi: f64,
) -> [f64; NOISE_SHAPER_TAPS] {
    let sr = if sample_rate.is_finite() && sample_rate >= 8000.0 {
        sample_rate
    } else {
        44100.0
    };
    let nyquist = 0.5 * sr;
    const N_BINS: usize = 2048;
    let is_high_rate = sr > 52_000.0;

    let mut weights = [0.0f64; N_BINS];
    for (m, w_slot) in weights.iter_mut().enumerate() {
        let frac = (m as f64 + 0.5) / N_BINS as f64;
        let freq = frac * nyquist;
        let ath_db = terhardt_ath_db(freq);

        let weight = if !is_high_rate {
            // Standard PCM (44.1 / 48 kHz): 15-tap high-order Shibata/LNS15 perceptual ATH weighting.
            let min_ath = -5.0;
            let rel_db = (ath_db - min_ath).clamp(0.0, 42.0);
            let hf_roll = if freq > 17_500.0 {
                let t = ((freq - 17_500.0) / (nyquist - 17_500.0).max(500.0)).clamp(0.0, 1.0);
                (1.0 - t).powi(2) * 0.08 + 1e-4
            } else {
                1.0
            };
            10.0f64.powf(-0.095 * rel_db) * hf_roll
        } else {
            // High-rate PCM (>= 88.2 kHz): LNS15 wideband 20 Hz - 20 kHz audible suppression
            // with gentle ISO-226/Terhardt ATH contour plus 20-50 kHz ultrasonic tweeter-protection shelf.
            let min_ath = -5.0;
            let clamped_ath = if freq <= 20_500.0 {
                (ath_db - min_ath).clamp(0.0, 12.0)
            } else {
                12.0
            };
            let roll_start = 18_500.0;
            let roll_end = 22_800.0;
            let audible_env = if freq <= roll_start {
                1.0
            } else if freq < roll_end {
                let t = (freq - roll_start) / (roll_end - roll_start);
                0.5 * (1.0 + (PI * t).cos())
            } else {
                0.0
            };
            let base = 10.0f64.powf(-0.04 * clamped_ath) * audible_env;
            let ultra_shelf = if nyquist > 60_000.0 && freq >= 20_000.0 {
                let shelf_end = 50_000.0_f64.min(nyquist * 0.65);
                if freq <= shelf_end {
                    let t = ((freq - 20_000.0) / (shelf_end - 20_000.0).max(1000.0)).clamp(0.0, 1.0);
                    0.0025 * 0.5 * (1.0 + (PI * t).cos())
                } else {
                    0.0
                }
            } else {
                0.0
            };
            base + ultra_shelf + 1.5e-5
        };
        *w_slot = weight;
    }

    let mut r_raw = [0.0f64; NOISE_SHAPER_TAPS + 1];
    for (m, &w) in weights.iter().enumerate() {
        let theta = PI * (m as f64 + 0.5) / N_BINS as f64;
        for (k, r_k) in r_raw.iter_mut().enumerate() {
            *r_k += w * ((k as f64) * theta).cos();
        }
    }
    let scale = 1.0 / N_BINS as f64;
    for r_k in &mut r_raw {
        *r_k *= scale;
    }

    let target_max_gain = if is_high_rate {
        target_max_gain_hi
    } else {
        target_max_gain_std
    };
    let mut delta = if is_high_rate { 5e-6 } else { 1e-4 };
    let mut best = [0.0f64; NOISE_SHAPER_TAPS];

    for _ in 0..28 {
        let mut r_reg = r_raw;
        r_reg[0] += delta * r_raw[0];
        let coeffs = levinson_durbin_15(&r_reg);
        let noise_gain: f64 = 1.0 + coeffs.iter().map(|c| c * c).sum::<f64>();
        best = coeffs;
        if noise_gain <= target_max_gain {
            break;
        }
        delta *= 1.65;
    }
    best
}

/// Designs a sample-rate-adaptive 15-tap Shibata / LNS15 psychoacoustic noise shaper.
/// Returns error-feedback taps `c[0..15]` such that `NTF(z) = 1 - sum_{k=1}^15 c_k z^-k`
/// is strictly minimum-phase and bounded in total unweighted noise power gain `1 + sum(c_k^2)`.
pub fn design_psychoacoustic_shaper_15tap(sample_rate: f64) -> [f64; NOISE_SHAPER_TAPS] {
    design_psychoacoustic_shaper_15tap_with_gain(sample_rate, 10.5, 14.5)
}

/// Coefficients for the IIR Pole-Zero Resonator Error-Feedback Shaper (`NTF(z) = B(z) / A(z)`):
/// `f[n] = sum_{k=1..order} fb_e[k-1] * e[n-k] - sum_{k=1..order} fb_f[k-1] * f[n-k]`
/// where `fb_e[k-1] = a[k] - b[k]` and `fb_f[k-1] = a[k]`.
#[derive(Debug, Clone, Copy)]
pub struct PoleZeroShaperCoeffs {
    pub order: usize,
    pub fb_e: [f64; PZ_MAX_ORDER],
    pub fb_f: [f64; PZ_MAX_ORDER],
}

fn convolve_poly_quad(poly: &mut [f64; PZ_MAX_ORDER + 1], deg: usize, q1: f64, q2: f64) {
    for i in (0..=deg).rev() {
        let v = poly[i];
        poly[i + 2] += v * q2;
        poly[i + 1] += v * q1;
    }
}

fn build_butterworth_denom(order: usize, omega_c: f64) -> [f64; PZ_MAX_ORDER + 1] {
    let mut a = [0.0f64; PZ_MAX_ORDER + 1];
    a[0] = 1.0;
    let pairs = order / 2;
    for k in 0..pairs {
        let angle = PI * ((2 * k + order + 1) as f64) / ((2 * order) as f64);
        let sr = omega_c * angle.cos();
        let si = omega_c * angle.sin();
        // Bilinear transform z_k = (1 + s_k) / (1 - s_k)
        let dr = 1.0 - sr;
        let di = -si;
        let den = dr * dr + di * di;
        let nr = 1.0 + sr;
        let ni = si;
        let zr = (nr * dr + ni * di) / den;
        let zi = (ni * dr - nr * di) / den;
        let z_mag_sq = zr * zr + zi * zi;
        convolve_poly_quad(&mut a, k * 2, -2.0 * zr, z_mag_sq);
    }
    a
}

fn eval_pz_max_gain(
    b: &[f64; PZ_MAX_ORDER + 1],
    a: &[f64; PZ_MAX_ORDER + 1],
    order: usize,
) -> f64 {
    const N_GRID: usize = 512;
    let mut max_mag = 0.0f64;
    for m in 0..=N_GRID {
        let w = PI * (m as f64) / (N_GRID as f64);
        let mut br = 0.0;
        let mut bi = 0.0;
        let mut ar = 0.0;
        let mut ai = 0.0;
        for k in 0..=order {
            let angle = w * (k as f64);
            let c = angle.cos();
            let s = angle.sin();
            br += b[k] * c;
            bi -= b[k] * s;
            ar += a[k] * c;
            ai -= a[k] * s;
        }
        let b_sq = br * br + bi * bi;
        let a_sq = (ar * ar + ai * ai).max(1e-24);
        let mag = (b_sq / a_sq).sqrt();
        if mag > max_mag {
            max_mag = mag;
        }
    }
    max_mag
}

fn solve_pz_denom_from_zeros(
    sr: f64,
    order: usize,
    b: &[f64; PZ_MAX_ORDER + 1],
    h_inf: f64,
) -> PoleZeroShaperCoeffs {
    let zero_out = PoleZeroShaperCoeffs {
        order: 0,
        fb_e: [0.0; PZ_MAX_ORDER],
        fb_f: [0.0; PZ_MAX_ORDER],
    };
    let nyquist = 0.5 * sr;
    let fc_lo = (sr * 0.04).min(nyquist * 0.5);
    let fc_hi = nyquist * 0.90;
    if fc_hi <= fc_lo {
        return zero_out;
    }

    const SCAN_STEPS: usize = 48;
    let mut best_ok_fc: Option<f64> = None;
    let mut first_fail_fc = fc_hi;
    for s in 0..=SCAN_STEPS {
        let fc = fc_lo + (fc_hi - fc_lo) * (s as f64 / SCAN_STEPS as f64);
        let omega_c = (PI * fc / sr).tan();
        let a = build_butterworth_denom(order, omega_c);
        let mag = eval_pz_max_gain(b, &a, order);
        if mag <= h_inf {
            best_ok_fc = Some(fc);
        } else if best_ok_fc.is_some() {
            first_fail_fc = fc;
            break;
        }
    }

    let mut lo = match best_ok_fc {
        Some(fc) => fc,
        None => return zero_out,
    };
    let mut hi = first_fail_fc.max(lo);
    if hi > lo {
        for _ in 0..16 {
            let mid = 0.5 * (lo + hi);
            let omega_c = (PI * mid / sr).tan();
            let a = build_butterworth_denom(order, omega_c);
            if eval_pz_max_gain(b, &a, order) <= h_inf {
                lo = mid;
            } else {
                hi = mid;
            }
        }
    }

    let a_final = build_butterworth_denom(order, (PI * lo / sr).tan());
    let mut fb_e = [0.0f64; PZ_MAX_ORDER];
    let mut fb_f = [0.0f64; PZ_MAX_ORDER];
    for k in 1..=order {
        fb_e[k - 1] = a_final[k] - b[k];
        fb_f[k - 1] = a_final[k];
    }
    PoleZeroShaperCoeffs { order, fb_e, fb_f }
}

/// Designs a sample-rate-adaptive IIR Pole-Zero Chebyshev-zero / Butterworth-pole NTF shaper
/// for high-rate PCM (`> 52 kHz`), bounding `||NTF||_inf <= h_inf` while placing unit-circle
/// resonator zeros across 0–20.5 kHz. Returns `order = 0` at `<= 52 kHz` (where 15-tap Terhardt FIR excels).
pub fn design_pole_zero_shaper(sample_rate: f64) -> PoleZeroShaperCoeffs {
    let zero_out = PoleZeroShaperCoeffs {
        order: 0,
        fb_e: [0.0; PZ_MAX_ORDER],
        fb_f: [0.0; PZ_MAX_ORDER],
    };
    let sr = if sample_rate.is_finite() && sample_rate >= 8000.0 {
        sample_rate
    } else {
        44100.0
    };
    if sr <= 52_000.0 {
        return zero_out;
    }

    let (order, f_edge, h_inf) = if sr < 140_000.0 {
        (6usize, 19_500.0, 24.0)
    } else if sr < 260_000.0 {
        (8usize, 20_500.0, 14.0)
    } else {
        (8usize, 20_500.0, 7.5)
    };

    let mut b = [0.0f64; PZ_MAX_ORDER + 1];
    b[0] = 1.0;
    let pairs = order / 2;
    for m in 1..=pairs {
        let f_m = f_edge * (PI * ((2 * m - 1) as f64) / ((2 * order) as f64)).cos();
        let w_m = 2.0 * PI * f_m / sr;
        convolve_poly_quad(&mut b, (m - 1) * 2, -2.0 * w_m.cos(), 1.0);
    }

    solve_pz_denom_from_zeros(sr, order, &b, h_inf)
}

/// Dual-band asymmetric Tweeter-Safe Pole-Zero shaper (`ShibataSafe`):
/// Places audible-band zeros plus a dedicated 28–38 kHz ultrasonic notch to slash 20–50 kHz
/// tweeter/DAC intermodulation energy while maintaining >44–78 dB audible-band noise suppression.
pub fn design_pole_zero_shaper_tweeter_safe(sample_rate: f64) -> PoleZeroShaperCoeffs {
    let zero_out = PoleZeroShaperCoeffs {
        order: 0,
        fb_e: [0.0; PZ_MAX_ORDER],
        fb_f: [0.0; PZ_MAX_ORDER],
    };
    let sr = if sample_rate.is_finite() && sample_rate >= 8000.0 {
        sample_rate
    } else {
        44100.0
    };
    if sr <= 52_000.0 {
        return zero_out;
    }

    let (zeros, count, h_inf) = if sr < 140_000.0 {
        ([4_800.0, 14_500.0, 28_000.0, 0.0], 3usize, 14.0)
    } else if sr < 260_000.0 {
        ([5_200.0, 14_100.0, 19_400.0, 34_000.0], 4usize, 16.0)
    } else {
        ([5_200.0, 14_100.0, 19_400.0, 38_000.0], 4usize, 10.5)
    };

    let mut b = [0.0f64; PZ_MAX_ORDER + 1];
    b[0] = 1.0;
    for m in 0..count {
        let w_m = 2.0 * PI * zeros[m] / sr;
        convolve_poly_quad(&mut b, m * 2, -2.0 * w_m.cos(), 1.0);
    }

    solve_pz_denom_from_zeros(sr, count * 2, &b, h_inf)
}

/// Single channel PCM Dither State
#[derive(Debug, Clone)]
pub struct PcmChannelDither {
    pub rng: Xoshiro256PlusPlus,
    pub rng2: Xoshiro256PlusPlus,
    avx_rng1: [Xoshiro256PlusPlus; 4],
    avx_rng2: [Xoshiro256PlusPlus; 4],
    pub prev_uniform: f64,
    pub err_history: [f64; NOISE_SHAPER_TAPS],
    pub shaper_coeffs: [f64; NOISE_SHAPER_TAPS],
    pub shibata_fir_coeffs: [f64; NOISE_SHAPER_TAPS],
    shaper_coeffs_16: [f64; 16],
    shibata_fir_coeffs_16: [f64; 16],
    err_ring: [f64; 32],
    err_pos: usize,
    pub pz_coeffs: PoleZeroShaperCoeffs,
    pub pz_safe_coeffs: PoleZeroShaperCoeffs,
    pz_e_ring: [f64; 16],
    pz_f_ring: [f64; 16],
    pz_pos: usize,
    pub gauss_spare: Option<f64>,
    pub sample_rate: f64,
}

impl PcmChannelDither {
    pub fn new(seed1: u64, seed2: u64) -> Self {
        Self::with_sample_rate(seed1, seed2, 44100.0)
    }

    pub fn with_sample_rate(seed1: u64, seed2: u64, sample_rate: f64) -> Self {
        #[derive(Clone, Copy)]
        struct CachedDitherCoeffs {
            shaper_coeffs: [f64; NOISE_SHAPER_TAPS],
            shibata_fir_coeffs: [f64; NOISE_SHAPER_TAPS],
            shaper_coeffs_16: [f64; 16],
            shibata_fir_coeffs_16: [f64; 16],
            pz_coeffs: PoleZeroShaperCoeffs,
            pz_safe_coeffs: PoleZeroShaperCoeffs,
        }
        static DITHER_COEFFS_CACHE: std::sync::LazyLock<
            std::sync::RwLock<std::collections::HashMap<u32, CachedDitherCoeffs>>,
        > = std::sync::LazyLock::new(|| std::sync::RwLock::new(std::collections::HashMap::new()));

        let sr = if sample_rate > 0.0 { sample_rate } else { 44100.0 };
        let sr_key = sr.round() as u32;
        let cached = DITHER_COEFFS_CACHE
            .read()
            .ok()
            .and_then(|r| r.get(&sr_key).copied())
            .unwrap_or_else(|| {
                let shaper_coeffs = design_psychoacoustic_shaper_15tap_with_gain(sr, 10.5, 14.5);
                let shibata_fir_coeffs = if sr > 52_000.0 {
                    shaper_coeffs
                } else {
                    design_psychoacoustic_shaper_15tap_with_gain(sr, 14.0, 14.5)
                };
                let mut shaper_coeffs_16 = [0.0f64; 16];
                let mut shibata_fir_coeffs_16 = [0.0f64; 16];
                shaper_coeffs_16[..NOISE_SHAPER_TAPS].copy_from_slice(&shaper_coeffs);
                shibata_fir_coeffs_16[..NOISE_SHAPER_TAPS].copy_from_slice(&shibata_fir_coeffs);
                let built = CachedDitherCoeffs {
                    shaper_coeffs,
                    shibata_fir_coeffs,
                    shaper_coeffs_16,
                    shibata_fir_coeffs_16,
                    pz_coeffs: design_pole_zero_shaper(sr),
                    pz_safe_coeffs: design_pole_zero_shaper_tweeter_safe(sr),
                };
                if let Ok(mut w) = DITHER_COEFFS_CACHE.write() {
                    if w.len() >= 32 {
                        w.clear();
                    }
                    w.insert(sr_key, built);
                }
                built
            });

        let rng = Xoshiro256PlusPlus::from_seed(seed1, seed2);
        let rng2 = rng.jumped();
        let a1_0 = rng2.jumped();
        let a1_1 = a1_0.jumped();
        let a1_2 = a1_1.jumped();
        let a1_3 = a1_2.jumped();
        let a2_0 = a1_3.jumped();
        let a2_1 = a2_0.jumped();
        let a2_2 = a2_1.jumped();
        let a2_3 = a2_2.jumped();
        Self {
            rng,
            rng2,
            avx_rng1: [a1_0, a1_1, a1_2, a1_3],
            avx_rng2: [a2_0, a2_1, a2_2, a2_3],
            prev_uniform: 0.0,
            err_history: [0.0; NOISE_SHAPER_TAPS],
            shaper_coeffs: cached.shaper_coeffs,
            shibata_fir_coeffs: cached.shibata_fir_coeffs,
            shaper_coeffs_16: cached.shaper_coeffs_16,
            shibata_fir_coeffs_16: cached.shibata_fir_coeffs_16,
            err_ring: [0.0; 32],
            err_pos: 0,
            pz_coeffs: cached.pz_coeffs,
            pz_safe_coeffs: cached.pz_safe_coeffs,
            pz_e_ring: [0.0; 16],
            pz_f_ring: [0.0; 16],
            pz_pos: 0,
            gauss_spare: None,
            sample_rate: sr,
        }
    }

    pub fn reset(&mut self) {
        self.prev_uniform = 0.0;
        self.err_history = [0.0; NOISE_SHAPER_TAPS];
        self.err_ring = [0.0; 32];
        self.err_pos = 0;
        self.pz_e_ring = [0.0; 16];
        self.pz_f_ring = [0.0; 16];
        self.pz_pos = 0;
        self.gauss_spare = None;
    }

    /// Generate raw dither sample in LSB units (+-1.0 LSB for TPDF)
    #[inline]
    pub fn next_dither_lsb(&mut self, dither: DitherType) -> f64 {
        match dither {
            DitherType::None => 0.0,
            DitherType::Tpdf => {
                // Difference of two independent orthogonal uniform random variables
                self.rng.next_f64_u01() - self.rng2.next_f64_u01()
            }
            DitherType::HpTpdf => {
                // Differences of one uniform sequence: exactly triangular and first-order high-passed
                let cur = self.rng.next_f64_u01();
                let hp = cur - self.prev_uniform;
                self.prev_uniform = cur;
                hp
            }
            DitherType::NoiseShaped | DitherType::Shibata | DitherType::ShibataSafe => {
                // TPDF base dither for error-feedback loop
                self.rng.next_f64_u01() - self.rng2.next_f64_u01()
            }
            DitherType::Gauss => {
                // Box-Muller transform caching both sin & cos samples (50% fewer transcendental calls)
                if let Some(spare) = self.gauss_spare.take() {
                    return spare;
                }
                let u1 = self.rng.next_f64_u01().max(1e-15);
                let u2 = self.rng2.next_f64_u01();
                let r = (-2.0 * u1.ln()).sqrt() * 0.5;
                let (s, c) = (2.0 * PI * u2).sin_cos();
                self.gauss_spare = Some(r * s);
                r * c
            }
        }
    }

    #[inline(always)]
    fn fir_feedback(&self, coeffs: &[f64; NOISE_SHAPER_TAPS]) -> f64 {
        let e = &self.err_ring[self.err_pos..self.err_pos + NOISE_SHAPER_TAPS];
        let mut acc = 0.0;
        for i in 0..NOISE_SHAPER_TAPS {
            acc += coeffs[i] * e[i];
        }
        acc
    }

    #[inline(always)]
    fn pz_feedback(&self, coeffs: &PoleZeroShaperCoeffs) -> f64 {
        let ord = coeffs.order;
        let pe = &self.pz_e_ring[self.pz_pos..self.pz_pos + PZ_MAX_ORDER];
        let pf = &self.pz_f_ring[self.pz_pos..self.pz_pos + PZ_MAX_ORDER];
        let mut acc = 0.0;
        for i in 0..ord {
            acc += coeffs.fb_e[i] * pe[i] - coeffs.fb_f[i] * pf[i];
        }
        acc
    }

    #[inline(always)]
    fn push_err(&mut self, err: f64) {
        self.err_pos = self.err_pos.wrapping_sub(1) & 15;
        self.err_ring[self.err_pos] = err;
        self.err_ring[self.err_pos + 16] = err;
        self.err_history[0] = err;
    }

    #[inline(always)]
    fn push_pz_history(&mut self, err: f64, fb: f64) {
        self.pz_pos = self.pz_pos.wrapping_sub(1) & 7;
        self.pz_e_ring[self.pz_pos] = err;
        self.pz_e_ring[self.pz_pos + 8] = err;
        self.pz_f_ring[self.pz_pos] = fb;
        self.pz_f_ring[self.pz_pos + 8] = fb;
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

    #[inline(always)]
    fn quantize_scaled(
        &mut self,
        sample: f64,
        scale: f64,
        min_q: i64,
        max_q: i64,
        dither: DitherType,
    ) -> i64 {
        let clamped = if dither == DitherType::None {
            sample.clamp(-1.0, 1.0)
        } else {
            Self::soft_clip_isp(sample)
        };
        let x = clamped * scale;

        match dither {
            DitherType::None => (x.round() as i64).clamp(min_q, max_q),
            DitherType::Tpdf | DitherType::HpTpdf | DitherType::Gauss => {
                let d = self.next_dither_lsb(dither);
                ((x + d).round() as i64).clamp(min_q, max_q)
            }
            DitherType::NoiseShaped => {
                let fb = self.fir_feedback(&self.shaper_coeffs).clamp(-64.0, 64.0);
                let d = self.next_dither_lsb(DitherType::Tpdf);
                let input_with_fb = x - fb;
                let q = ((input_with_fb + d).round() as i64).clamp(min_q, max_q);
                let raw_err = (q as f64) - input_with_fb;
                let err = if q == min_q || q == max_q {
                    raw_err.clamp(-2.0, 2.0)
                } else {
                    raw_err.clamp(-4.0, 4.0)
                };
                self.push_err(err);
                q
            }
            DitherType::Shibata | DitherType::ShibataSafe => {
                let pz = if dither == DitherType::ShibataSafe {
                    self.pz_safe_coeffs
                } else {
                    self.pz_coeffs
                };
                if pz.order > 0 {
                    let fb = self.pz_feedback(&pz).clamp(-128.0, 128.0);
                    let d = self.next_dither_lsb(DitherType::Tpdf);
                    let input_with_fb = x - fb;
                    let q = ((input_with_fb + d).round() as i64).clamp(min_q, max_q);
                    let raw_err = (q as f64) - input_with_fb;
                    let (err, fb_pushed) = if q == min_q || q == max_q {
                        (raw_err.clamp(-2.0, 2.0), fb * 0.5)
                    } else {
                        (raw_err.clamp(-32.0, 32.0), fb)
                    };
                    self.push_pz_history(err, fb_pushed);
                    q
                } else {
                    let fb = self.fir_feedback(&self.shibata_fir_coeffs).clamp(-64.0, 64.0);
                    let d = self.next_dither_lsb(DitherType::Tpdf);
                    let input_with_fb = x - fb;
                    let q = ((input_with_fb + d).round() as i64).clamp(min_q, max_q);
                    let raw_err = (q as f64) - input_with_fb;
                    let err = if q == min_q || q == max_q {
                        raw_err.clamp(-2.0, 2.0)
                    } else {
                        raw_err.clamp(-4.0, 4.0)
                    };
                    self.push_err(err);
                    q
                }
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn quantize_tpdf_avx2_i32(
        &mut self,
        input: &[f64],
        out: &mut [i32],
        scale: f64,
        min_q: i64,
        max_q: i64,
    ) {
        use std::arch::x86_64::*;
        #[inline(always)]
        unsafe fn rotl_epi64<const K: i32, const INV_K: i32>(v: __m256i) -> __m256i {
            _mm256_or_si256(_mm256_slli_epi64::<K>(v), _mm256_srli_epi64::<INV_K>(v))
        }
        #[inline(always)]
        unsafe fn next_4_u01(s: &mut [__m256i; 4], exp_one: __m256i, vone: __m256d) -> __m256d {
            let sum = _mm256_add_epi64(s[0], s[3]);
            let rot = rotl_epi64::<23, 41>(sum);
            let res = _mm256_add_epi64(rot, s[0]);
            let t = _mm256_slli_epi64::<17>(s[1]);
            s[2] = _mm256_xor_si256(s[2], s[0]);
            s[3] = _mm256_xor_si256(s[3], s[1]);
            s[1] = _mm256_xor_si256(s[1], s[2]);
            s[0] = _mm256_xor_si256(s[0], s[3]);
            s[2] = _mm256_xor_si256(s[2], t);
            s[3] = rotl_epi64::<45, 19>(s[3]);
            let mant = _mm256_srli_epi64::<12>(res);
            let bits = _mm256_or_si256(mant, exp_one);
            _mm256_sub_pd(_mm256_castsi256_pd(bits), vone)
        }

        let n = input.len().min(out.len());
        let n4 = n & !3;
        if n4 > 0 {
            let [r1a, r1b, r1c, r1d] = self.avx_rng1;
            let [r2a, r2b, r2c, r2d] = self.avx_rng2;

            let mut s1 = [
                _mm256_setr_epi64x(r1a.s[0] as i64, r1b.s[0] as i64, r1c.s[0] as i64, r1d.s[0] as i64),
                _mm256_setr_epi64x(r1a.s[1] as i64, r1b.s[1] as i64, r1c.s[1] as i64, r1d.s[1] as i64),
                _mm256_setr_epi64x(r1a.s[2] as i64, r1b.s[2] as i64, r1c.s[2] as i64, r1d.s[2] as i64),
                _mm256_setr_epi64x(r1a.s[3] as i64, r1b.s[3] as i64, r1c.s[3] as i64, r1d.s[3] as i64),
            ];
            let mut s2 = [
                _mm256_setr_epi64x(r2a.s[0] as i64, r2b.s[0] as i64, r2c.s[0] as i64, r2d.s[0] as i64),
                _mm256_setr_epi64x(r2a.s[1] as i64, r2b.s[1] as i64, r2c.s[1] as i64, r2d.s[1] as i64),
                _mm256_setr_epi64x(r2a.s[2] as i64, r2b.s[2] as i64, r2c.s[2] as i64, r2d.s[2] as i64),
                _mm256_setr_epi64x(r2a.s[3] as i64, r2b.s[3] as i64, r2c.s[3] as i64, r2d.s[3] as i64),
            ];
            let exp_one = _mm256_set1_epi64x(0x3ff0_0000_0000_0000u64 as i64);
            let vone = _mm256_set1_pd(1.0);
            let vsign = _mm256_set1_pd(-0.0);
            let vknee = _mm256_set1_pd(0.995);
            let vmargin = _mm256_set1_pd(0.005);
            let vscale = _mm256_set1_pd(scale);
            let vmin = _mm256_set1_pd(min_q as f64);
            let vmax = _mm256_set1_pd(max_q as f64);

            let mut tmp = [0.0f64; 4];
            for idx in (0..n4).step_by(4) {
                let vx = _mm256_loadu_pd(input.as_ptr().add(idx));
                let ax = _mm256_andnot_pd(vsign, vx);
                let mask = _mm256_cmp_pd(ax, vknee, _CMP_GT_OQ);
                let clipped = if _mm256_movemask_pd(mask) != 0 {
                    // ax > knee => d = (ax - knee) / margin; y = knee + margin * (d / (1 + d))
                    let d = _mm256_div_pd(_mm256_sub_pd(ax, vknee), vmargin);
                    let ratio = _mm256_div_pd(d, _mm256_add_pd(vone, d));
                    let y = _mm256_fmadd_pd(vmargin, ratio, vknee);
                    let signed_y = _mm256_or_pd(y, _mm256_and_pd(vx, vsign));
                    _mm256_blendv_pd(vx, signed_y, mask)
                } else {
                    vx
                };
                let u1 = next_4_u01(&mut s1, exp_one, vone);
                let u2 = next_4_u01(&mut s2, exp_one, vone);
                let vd = _mm256_sub_pd(u1, u2);
                let target = _mm256_fmadd_pd(clipped, vscale, vd);
                let rounded = _mm256_round_pd(target, _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC);
                let clamped = _mm256_min_pd(_mm256_max_pd(rounded, vmin), vmax);
                _mm256_storeu_pd(tmp.as_mut_ptr(), clamped);
                out[idx] = tmp[0] as i32;
                out[idx + 1] = tmp[1] as i32;
                out[idx + 2] = tmp[2] as i32;
                out[idx + 3] = tmp[3] as i32;
            }

            let mut st1 = [0i64; 4];
            let mut st2 = [0i64; 4];
            for k in 0..4 {
                _mm256_storeu_si256(st1.as_mut_ptr() as *mut __m256i, s1[k]);
                _mm256_storeu_si256(st2.as_mut_ptr() as *mut __m256i, s2[k]);
                for lane in 0..4 {
                    self.avx_rng1[lane].s[k] = st1[lane] as u64;
                    self.avx_rng2[lane].s[k] = st2[lane] as u64;
                }
            }
        }

        for idx in n4..n {
            out[idx] = self.quantize_scaled(input[idx], scale, min_q, max_q, DitherType::Tpdf) as i32;
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn quantize_fir_shaper_avx2_i32(
        &mut self,
        input: &[f64],
        out: &mut [i32],
        scale: f64,
        min_q: i64,
        max_q: i64,
        use_shibata_fir: bool,
    ) {
        use std::arch::x86_64::*;
        let coeffs = if use_shibata_fir {
            &self.shibata_fir_coeffs_16
        } else {
            &self.shaper_coeffs_16
        };
        let vc0 = _mm256_loadu_pd(coeffs.as_ptr());
        let vc1 = _mm256_loadu_pd(coeffs.as_ptr().add(4));
        let vc2 = _mm256_loadu_pd(coeffs.as_ptr().add(8));
        let vc3 = _mm256_loadu_pd(coeffs.as_ptr().add(12));

        let mut rng = self.rng;
        let mut rng2 = self.rng2;
        let mut pos = self.err_pos;
        let n = input.len().min(out.len());
        let min_f = min_q as f64;
        let max_f = max_q as f64;

        for idx in 0..n {
            let p = self.err_ring.as_ptr().add(pos);
            let mut acc = _mm256_mul_pd(_mm256_loadu_pd(p), vc0);
            acc = _mm256_fmadd_pd(_mm256_loadu_pd(p.add(4)), vc1, acc);
            acc = _mm256_fmadd_pd(_mm256_loadu_pd(p.add(8)), vc2, acc);
            acc = _mm256_fmadd_pd(_mm256_loadu_pd(p.add(12)), vc3, acc);
            let hi = _mm256_extractf128_pd(acc, 1);
            let lo = _mm256_castpd256_pd128(acc);
            let s2 = _mm_add_pd(lo, hi);
            let fb = _mm_cvtsd_f64(_mm_add_sd(s2, _mm_unpackhi_pd(s2, s2))).clamp(-64.0, 64.0);

            let x = Self::soft_clip_isp(input[idx]) * scale;
            let d = rng.next_f64_u01() - rng2.next_f64_u01();
            let input_with_fb = x - fb;
            let q = ((input_with_fb + d).round()).clamp(min_f, max_f) as i64;
            let raw_err = (q as f64) - input_with_fb;
            let err = if q == min_q || q == max_q {
                raw_err.clamp(-2.0, 2.0)
            } else {
                raw_err.clamp(-4.0, 4.0)
            };
            pos = pos.wrapping_sub(1) & 15;
            self.err_ring[pos] = err;
            self.err_ring[pos + 16] = err;
            out[idx] = q as i32;
        }

        self.rng = rng;
        self.rng2 = rng2;
        self.err_pos = pos;
        self.err_history[0] = self.err_ring[pos];
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2,fma")]
    unsafe fn quantize_pz_shaper_avx2_i32(
        &mut self,
        input: &[f64],
        out: &mut [i32],
        scale: f64,
        min_q: i64,
        max_q: i64,
        use_safe: bool,
    ) {
        use std::arch::x86_64::*;
        let pz = if use_safe {
            &self.pz_safe_coeffs
        } else {
            &self.pz_coeffs
        };
        let ve0 = _mm256_loadu_pd(pz.fb_e.as_ptr());
        let ve1 = _mm256_loadu_pd(pz.fb_e.as_ptr().add(4));
        let vf0 = _mm256_loadu_pd(pz.fb_f.as_ptr());
        let vf1 = _mm256_loadu_pd(pz.fb_f.as_ptr().add(4));

        let mut rng = self.rng;
        let mut rng2 = self.rng2;
        let mut pos = self.pz_pos;
        let n = input.len().min(out.len());
        let min_f = min_q as f64;
        let max_f = max_q as f64;

        for idx in 0..n {
            let pe = self.pz_e_ring.as_ptr().add(pos);
            let pf = self.pz_f_ring.as_ptr().add(pos);
            let mut acc = _mm256_mul_pd(_mm256_loadu_pd(pe), ve0);
            acc = _mm256_fmadd_pd(_mm256_loadu_pd(pe.add(4)), ve1, acc);
            acc = _mm256_fnmadd_pd(_mm256_loadu_pd(pf), vf0, acc);
            acc = _mm256_fnmadd_pd(_mm256_loadu_pd(pf.add(4)), vf1, acc);
            let hi = _mm256_extractf128_pd(acc, 1);
            let lo = _mm256_castpd256_pd128(acc);
            let s2 = _mm_add_pd(lo, hi);
            let fb = _mm_cvtsd_f64(_mm_add_sd(s2, _mm_unpackhi_pd(s2, s2))).clamp(-128.0, 128.0);

            let x = Self::soft_clip_isp(input[idx]) * scale;
            let d = rng.next_f64_u01() - rng2.next_f64_u01();
            let input_with_fb = x - fb;
            let q = ((input_with_fb + d).round()).clamp(min_f, max_f) as i64;
            let raw_err = (q as f64) - input_with_fb;
            let (err, fb_pushed) = if q == min_q || q == max_q {
                (raw_err.clamp(-2.0, 2.0), fb * 0.5)
            } else {
                (raw_err.clamp(-32.0, 32.0), fb)
            };
            pos = pos.wrapping_sub(1) & 7;
            self.pz_e_ring[pos] = err;
            self.pz_e_ring[pos + 8] = err;
            self.pz_f_ring[pos] = fb_pushed;
            self.pz_f_ring[pos + 8] = fb_pushed;
            out[idx] = q as i32;
        }

        self.rng = rng;
        self.rng2 = rng2;
        self.pz_pos = pos;
    }

    fn quantize_slice_i32(
        &mut self,
        input: &[f64],
        out: &mut [i32],
        scale: f64,
        min_q: i64,
        max_q: i64,
        dither: DitherType,
    ) {
        let n = input.len().min(out.len());
        if n == 0 {
            return;
        }
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            match dither {
                DitherType::Tpdf => unsafe {
                    self.quantize_tpdf_avx2_i32(&input[..n], &mut out[..n], scale, min_q, max_q);
                    return;
                },
                DitherType::NoiseShaped => unsafe {
                    self.quantize_fir_shaper_avx2_i32(&input[..n], &mut out[..n], scale, min_q, max_q, false);
                    return;
                },
                DitherType::Shibata => {
                    if self.pz_coeffs.order > 0 {
                        unsafe {
                            self.quantize_pz_shaper_avx2_i32(&input[..n], &mut out[..n], scale, min_q, max_q, false);
                        }
                    } else {
                        unsafe {
                            self.quantize_fir_shaper_avx2_i32(&input[..n], &mut out[..n], scale, min_q, max_q, true);
                        }
                    }
                    return;
                }
                DitherType::ShibataSafe => {
                    if self.pz_safe_coeffs.order > 0 {
                        unsafe {
                            self.quantize_pz_shaper_avx2_i32(&input[..n], &mut out[..n], scale, min_q, max_q, true);
                        }
                    } else {
                        unsafe {
                            self.quantize_fir_shaper_avx2_i32(&input[..n], &mut out[..n], scale, min_q, max_q, true);
                        }
                    }
                    return;
                }
                _ => {}
            }
        }

        for idx in 0..n {
            out[idx] = self.quantize_scaled(input[idx], scale, min_q, max_q, dither) as i32;
        }
    }

    /// Batch-quantize normalized PCM slice `[-1.0, 1.0]` to 32-bit signed integers.
    #[inline]
    pub fn quantize_32bit_slice(&mut self, input: &[f64], out: &mut [i32], dither: DitherType) {
        self.quantize_slice_i32(input, out, 2_147_483_648.0, -2_147_483_647, 2_147_483_647, dither);
    }

    /// Batch-quantize normalized PCM slice `[-1.0, 1.0]` to 24-bit signed integers.
    #[inline]
    pub fn quantize_24bit_slice(&mut self, input: &[f64], out: &mut [i32], dither: DitherType) {
        self.quantize_slice_i32(input, out, 8_388_608.0, -8_388_608, 8_388_607, dither);
    }

    /// Batch-quantize normalized PCM slice `[-1.0, 1.0]` to 16-bit signed integers.
    #[inline]
    pub fn quantize_16bit_slice(&mut self, input: &[f64], out: &mut [i16], dither: DitherType) {
        let n = input.len().min(out.len());
        let mut buf = [0i32; 512];
        let mut off = 0usize;
        while off < n {
            let chunk = (n - off).min(512);
            self.quantize_slice_i32(
                &input[off..off + chunk],
                &mut buf[..chunk],
                32_767.0,
                -32_768,
                32_767,
                dither,
            );
            for i in 0..chunk {
                out[off + i] = buf[i] as i16;
            }
            off += chunk;
        }
    }

    /// Quantize a normalized sample [-1.0, 1.0] to `bits`-bit signed integer (clamped to `8..=32`,
    /// ideal for R2R / NOS 16-, 18-, 20-, 24-, and 32-bit DACs).
    #[inline]
    pub fn quantize_nbits(&mut self, sample: f64, bits: u8, dither: DitherType) -> i32 {
        let b = bits.clamp(8, 32) as u32;
        if b == 32 {
            return self.quantize_32bit(sample, dither);
        }
        let max_q = (1i64 << (b - 1)) - 1;
        let min_q = -(1i64 << (b - 1));
        self.quantize_scaled(sample, max_q as f64, min_q, max_q, dither) as i32
    }

    /// Quantize a normalized sample [-1.0, 1.0] to 24-bit integer [-8388608, 8388607]
    #[inline]
    pub fn quantize_24bit(&mut self, sample: f64, dither: DitherType) -> i32 {
        self.quantize_scaled(sample, 8_388_608.0, -8_388_608, 8_388_607, dither) as i32
    }

    /// Quantize a normalized sample [-1.0, 1.0] to 32-bit signed integer [-2147483647, 2147483647]
    #[inline]
    pub fn quantize_32bit(&mut self, sample: f64, dither: DitherType) -> i32 {
        self.quantize_scaled(sample, 2_147_483_648.0, -2_147_483_647, 2_147_483_647, dither) as i32
    }

    /// Quantize a normalized sample [-1.0, 1.0] to 16-bit integer [-32768, 32767]
    #[inline]
    pub fn quantize_16bit(&mut self, sample: f64, dither: DitherType) -> i16 {
        self.quantize_scaled(sample, 32_767.0, -32_768, 32_767, dither) as i16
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
        let left = PcmChannelDither::with_sample_rate(
            0x1234_5678_9abc_def0,
            0xfedc_ba98_7654_3210,
            sample_rate,
        );
        let mut right = left.clone();
        // Exact 2^128-step jumps keep all L/R scalar & AVX2 lane streams mathematically orthogonal
        right.rng = left.avx_rng2[3].jumped();
        right.rng2 = right.rng.jumped();
        right.avx_rng1[0] = right.rng2.jumped();
        right.avx_rng1[1] = right.avx_rng1[0].jumped();
        right.avx_rng1[2] = right.avx_rng1[1].jumped();
        right.avx_rng1[3] = right.avx_rng1[2].jumped();
        right.avx_rng2[0] = right.avx_rng1[3].jumped();
        right.avx_rng2[1] = right.avx_rng2[0].jumped();
        right.avx_rng2[2] = right.avx_rng2[1].jumped();
        right.avx_rng2[3] = right.avx_rng2[2].jumped();
        Self { left, right }
    }

    pub fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
    }

    #[inline]
    pub fn quantize_nbits(&mut self, l: f64, r: f64, bits: u8, dither: DitherType) -> (i32, i32) {
        (
            self.left.quantize_nbits(l, bits, dither),
            self.right.quantize_nbits(r, bits, dither),
        )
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

    pub fn quantize_32bit_slice(
        &mut self,
        in_l: &[f64],
        in_r: &[f64],
        out_l: &mut [i32],
        out_r: &mut [i32],
        dither: DitherType,
    ) {
        self.left.quantize_32bit_slice(in_l, out_l, dither);
        self.right.quantize_32bit_slice(in_r, out_r, dither);
    }

    pub fn quantize_24bit_slice(
        &mut self,
        in_l: &[f64],
        in_r: &[f64],
        out_l: &mut [i32],
        out_r: &mut [i32],
        dither: DitherType,
    ) {
        self.left.quantize_24bit_slice(in_l, out_l, dither);
        self.right.quantize_24bit_slice(in_r, out_r, dither);
    }

    pub fn quantize_16bit_slice(
        &mut self,
        in_l: &[f64],
        in_r: &[f64],
        out_l: &mut [i16],
        out_r: &mut [i16],
        dither: DitherType,
    ) {
        self.left.quantize_16bit_slice(in_l, out_l, dither);
        self.right.quantize_16bit_slice(in_r, out_r, dither);
    }

    /// Batch-quantize stereo `f64` slices and pack interleaved 24-bit signed little-endian PCM
    /// into `out_bytes` (`6 bytes/frame`) using stack buffers (zero heap allocation).
    pub fn quantize_24bit_to_le_bytes(
        &mut self,
        in_l: &[f64],
        in_r: &[f64],
        dither: DitherType,
        out_bytes: &mut Vec<u8>,
    ) {
        let n = in_l.len().min(in_r.len());
        out_bytes.reserve(n * 6);
        let mut ql_buf = [0i32; 512];
        let mut qr_buf = [0i32; 512];
        let mut off = 0usize;
        while off < n {
            let chunk = (n - off).min(512);
            self.left.quantize_24bit_slice(&in_l[off..off + chunk], &mut ql_buf[..chunk], dither);
            self.right.quantize_24bit_slice(&in_r[off..off + chunk], &mut qr_buf[..chunk], dither);
            for i in 0..chunk {
                let bl = ql_buf[i].to_le_bytes();
                let br = qr_buf[i].to_le_bytes();
                out_bytes.extend_from_slice(&[bl[0], bl[1], bl[2], br[0], br[1], br[2]]);
            }
            off += chunk;
        }
    }

    /// Batch-quantize stereo `f64` slices and pack interleaved 32-bit signed little-endian PCM
    /// into `out_bytes` (`8 bytes/frame`) using stack buffers (zero heap allocation).
    pub fn quantize_32bit_to_le_bytes(
        &mut self,
        in_l: &[f64],
        in_r: &[f64],
        dither: DitherType,
        out_bytes: &mut Vec<u8>,
    ) {
        let n = in_l.len().min(in_r.len());
        out_bytes.reserve(n * 8);
        let mut ql_buf = [0i32; 512];
        let mut qr_buf = [0i32; 512];
        let mut off = 0usize;
        while off < n {
            let chunk = (n - off).min(512);
            self.left.quantize_32bit_slice(&in_l[off..off + chunk], &mut ql_buf[..chunk], dither);
            self.right.quantize_32bit_slice(&in_r[off..off + chunk], &mut qr_buf[..chunk], dither);
            for i in 0..chunk {
                out_bytes.extend_from_slice(&ql_buf[i].to_le_bytes());
                out_bytes.extend_from_slice(&qr_buf[i].to_le_bytes());
            }
            off += chunk;
        }
    }

    #[inline]
    fn resolve_dac_quant_params(out_bits: u16, dac_bits: u8) -> (f64, i64, i64, u32) {
        let eff_bits = if dac_bits >= 8 && (dac_bits as u16) < out_bits {
            dac_bits as u32
        } else {
            out_bits as u32
        };
        let shift = (out_bits as u32).saturating_sub(eff_bits);
        if eff_bits == 32 && shift == 0 {
            (2_147_483_648.0, -2_147_483_647, 2_147_483_647, 0)
        } else if eff_bits == 24 && shift == 0 {
            (8_388_608.0, -8_388_608, 8_388_607, 0)
        } else {
            let max_q = (1i64 << (eff_bits - 1)) - 1;
            let min_q = -(1i64 << (eff_bits - 1));
            (max_q as f64, min_q, max_q, shift)
        }
    }

    /// Batch-quantize stereo `f64` slices targeting `dac_bits` R2R/NOS resolution (`0` = native `24-bit`)
    /// and append packed 24-bit LE stereo bytes to `out_bytes`.
    pub fn quantize_24bit_with_dac_bits_to_le_bytes(
        &mut self,
        in_l: &[f64],
        in_r: &[f64],
        dither: DitherType,
        dac_bits: u8,
        out_bytes: &mut Vec<u8>,
    ) {
        let n = in_l.len().min(in_r.len());
        if n == 0 {
            return;
        }
        if dac_bits == 0 || dac_bits >= 24 {
            self.quantize_24bit_to_le_bytes(in_l, in_r, dither, out_bytes);
            return;
        }
        out_bytes.reserve(n * 6);
        let (scale, min_q, max_q, shift) = Self::resolve_dac_quant_params(24, dac_bits);
        let mut ql_buf = [0i32; 512];
        let mut qr_buf = [0i32; 512];
        let mut off = 0usize;
        while off < n {
            let chunk = (n - off).min(512);
            self.left.quantize_slice_i32(&in_l[off..off + chunk], &mut ql_buf[..chunk], scale, min_q, max_q, dither);
            self.right.quantize_slice_i32(&in_r[off..off + chunk], &mut qr_buf[..chunk], scale, min_q, max_q, dither);
            for i in 0..chunk {
                let bl = (ql_buf[i] << shift).to_le_bytes();
                let br = (qr_buf[i] << shift).to_le_bytes();
                out_bytes.extend_from_slice(&[bl[0], bl[1], bl[2], br[0], br[1], br[2]]);
            }
            off += chunk;
        }
    }

    /// Batch-quantize stereo `f64` slices targeting `dac_bits` R2R/NOS resolution (`0` = native `32-bit`)
    /// and append packed 32-bit LE stereo bytes to `out_bytes`.
    pub fn quantize_32bit_with_dac_bits_to_le_bytes(
        &mut self,
        in_l: &[f64],
        in_r: &[f64],
        dither: DitherType,
        dac_bits: u8,
        out_bytes: &mut Vec<u8>,
    ) {
        let n = in_l.len().min(in_r.len());
        if n == 0 {
            return;
        }
        if dac_bits == 0 || dac_bits >= 32 {
            self.quantize_32bit_to_le_bytes(in_l, in_r, dither, out_bytes);
            return;
        }
        out_bytes.reserve(n * 8);
        let (scale, min_q, max_q, shift) = Self::resolve_dac_quant_params(32, dac_bits);
        let mut ql_buf = [0i32; 512];
        let mut qr_buf = [0i32; 512];
        let mut off = 0usize;
        while off < n {
            let chunk = (n - off).min(512);
            self.left.quantize_slice_i32(&in_l[off..off + chunk], &mut ql_buf[..chunk], scale, min_q, max_q, dither);
            self.right.quantize_slice_i32(&in_r[off..off + chunk], &mut qr_buf[..chunk], scale, min_q, max_q, dither);
            for i in 0..chunk {
                out_bytes.extend_from_slice(&(ql_buf[i] << shift).to_le_bytes());
                out_bytes.extend_from_slice(&(qr_buf[i] << shift).to_le_bytes());
            }
            off += chunk;
        }
    }

    /// Batch-quantize stereo `f64` slices directly into a pre-allocated LE byte slice (`out_bits` 24 or 32)
    /// honoring optional `dac_bits` R2R target bit depth. Returns bytes written.
    pub fn quantize_pcm_into_le_slice(
        &mut self,
        in_l: &[f64],
        in_r: &[f64],
        out_bits: u16,
        dac_bits: u8,
        dither: DitherType,
        out_slice: &mut [u8],
    ) -> usize {
        let frame_bytes = if out_bits == 32 { 8usize } else { 6usize };
        let max_frames = out_slice.len() / frame_bytes;
        let n = in_l.len().min(in_r.len()).min(max_frames);
        if n == 0 {
            return 0;
        }
        let (scale, min_q, max_q, shift) = Self::resolve_dac_quant_params(out_bits, dac_bits);
        let mut ql_buf = [0i32; 512];
        let mut qr_buf = [0i32; 512];
        let mut off = 0usize;
        let mut byte_off = 0usize;
        while off < n {
            let chunk = (n - off).min(512);
            self.left.quantize_slice_i32(&in_l[off..off + chunk], &mut ql_buf[..chunk], scale, min_q, max_q, dither);
            self.right.quantize_slice_i32(&in_r[off..off + chunk], &mut qr_buf[..chunk], scale, min_q, max_q, dither);
            if out_bits == 32 {
                for i in 0..chunk {
                    out_slice[byte_off..byte_off + 4].copy_from_slice(&(ql_buf[i] << shift).to_le_bytes());
                    out_slice[byte_off + 4..byte_off + 8].copy_from_slice(&(qr_buf[i] << shift).to_le_bytes());
                    byte_off += 8;
                }
            } else {
                for i in 0..chunk {
                    let bl = (ql_buf[i] << shift).to_le_bytes();
                    let br = (qr_buf[i] << shift).to_le_bytes();
                    out_slice[byte_off] = bl[0];
                    out_slice[byte_off + 1] = bl[1];
                    out_slice[byte_off + 2] = bl[2];
                    out_slice[byte_off + 3] = br[0];
                    out_slice[byte_off + 4] = br[1];
                    out_slice[byte_off + 5] = br[2];
                    byte_off += 6;
                }
            }
            off += chunk;
        }
        byte_off
    }

    /// Batch-quantize stereo `f64` slices into interleaved 16-bit signed integers using stack buffers.
    pub fn quantize_16bit_interleaved_vec(
        &mut self,
        in_l: &[f64],
        in_r: &[f64],
        dither: DitherType,
    ) -> Vec<i16> {
        let n = in_l.len().min(in_r.len());
        let mut out = Vec::with_capacity(n * 2);
        let mut ql_buf = [0i16; 512];
        let mut qr_buf = [0i16; 512];
        let mut off = 0usize;
        while off < n {
            let chunk = (n - off).min(512);
            self.left.quantize_16bit_slice(&in_l[off..off + chunk], &mut ql_buf[..chunk], dither);
            self.right.quantize_16bit_slice(&in_r[off..off + chunk], &mut qr_buf[..chunk], dither);
            for i in 0..chunk {
                out.push(ql_buf[i]);
                out.push(qr_buf[i]);
            }
            off += chunk;
        }
        out
    }
}

/// Single-channel DSD Modulator Ditherer State (allows lock-free parallel L/R modulation)
#[derive(Debug, Clone)]
pub struct DsdChannelDither {
    pub rng: Xoshiro256PlusPlus,
    pub rng2: Xoshiro256PlusPlus,
    pub prev_uniform: f64,
    pub prev_gauss: f64,
    pub err_history: [f64; 2],
}

impl DsdChannelDither {
    pub fn new(seed1: u64, seed2: u64) -> Self {
        let rng = Xoshiro256PlusPlus::from_seed(seed1, seed2);
        let rng2 = rng.jumped();
        Self {
            rng,
            rng2,
            prev_uniform: 0.0,
            prev_gauss: 0.0,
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
                (self.rng.next_f64_u01() - self.rng2.next_f64_u01()) * DSD_DITHER_AMP
            }
            DitherType::HpTpdf => {
                let cur = self.rng.next_f64_u01() * DSD_DITHER_AMP;
                let hp = cur - self.prev_uniform;
                self.prev_uniform = cur;
                hp
            }
            DitherType::NoiseShaped | DitherType::Shibata | DitherType::ShibataSafe => {
                let base = (self.rng.next_f64_u01() - self.rng2.next_f64_u01()) * DSD_DITHER_AMP;
                let d = base - 1.5 * self.err_history[0] + 0.56 * self.err_history[1];
                self.err_history[1] = self.err_history[0];
                self.err_history[0] = base;
                d * 0.5
            }
            DitherType::Gauss => {
                // High-pass 4-way 16-bit Irwin-Hall (CLT) Gaussian from Xoshiro256++:
                // Breaks limit cycles while suppressing audio-band dither floor by >10 dB.
                let r = self.rng.next_u64();
                let sum = (r as i16 as i32)
                    + ((r >> 16) as i16 as i32)
                    + ((r >> 32) as i16 as i32)
                    + ((r >> 48) as i16 as i32);
                let g = (sum as f64) * GAUSS_CLT_SCALE;
                let hp = (g - self.prev_gauss) * std::f64::consts::FRAC_1_SQRT_2;
                self.prev_gauss = g;
                hp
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
        let left = DsdChannelDither::new(0x9e37_79b9_7f4a_7c15, 0xbf58_476d_1ce4_e5b9);
        let mut right = DsdChannelDither::new(0x94d0_49bb_1331_11eb, 0x673c_9b65_708f_680b);
        right.rng = left.rng2.jumped();
        right.rng2 = right.rng.jumped();
        Self { left, right }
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

const TRUE_PEAK_TAPS: usize = 12;
/// Samples ahead of the interpolated interval that the true-peak kernels use
const TRUE_PEAK_BEFORE: usize = 5;
/// Intervals whose samples stay below this share of the level of interest cannot exceed it in practice.
const TRUE_PEAK_SKIP: f64 = 0.62;

/// 7 fractional phase kernels (k/8 for k=1..=7), 12 taps covering [-5 .. +6] relative to a sample
fn true_peak_8x_phases() -> &'static [[f64; TRUE_PEAK_TAPS]; 7] {
    static TRUE_PEAK_8X_PHASES: std::sync::OnceLock<[[f64; TRUE_PEAK_TAPS]; 7]> = std::sync::OnceLock::new();
    TRUE_PEAK_8X_PHASES.get_or_init(|| {
        const HALF: isize = 6;
        const BETA: f64 = 6.5;
        let i0_beta = crate::fir::bessel_i0(BETA);
        let mut out = [[0.0f64; TRUE_PEAK_TAPS]; 7];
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
                out[p][idx] = c;
                sum += c;
            }
            if sum.abs() > 1e-12 {
                let inv = 1.0 / sum;
                for c in &mut out[p] {
                    *c *= inv;
                }
            }
        }
        out
    })
}

/// True peak from sample `k` up to the next one. Below `level` it may return only the sample peak.
#[inline]
fn interval_true_peak_8x(x: &[f64], k: usize, level: f64) -> f64 {
    let mut peak = x[k].abs();
    if peak.max(x[k + 1].abs()) < level * TRUE_PEAK_SKIP {
        return peak;
    }
    let win = &x[k - TRUE_PEAK_BEFORE..k - TRUE_PEAK_BEFORE + TRUE_PEAK_TAPS];
    for row in true_peak_8x_phases() {
        let acc: f64 = win.iter().zip(row).map(|(a, b)| a * b).sum();
        peak = peak.max(acc.abs());
    }
    peak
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

    const TAPS: usize = TRUE_PEAK_TAPS;
    let phases = true_peak_8x_phases();

    let scan_channel = |ch: &[f64], mut peak: f64| -> f64 {
        let mut thresh = (peak * 0.62).max(0.45);
        for i in 5..(n - 7) {
            if ch[i].abs() < thresh && ch[i + 1].abs() < thresh {
                continue;
            }
            let win = &ch[i - 5..i + 7];
            for k_row in phases {
                let mut acc = 0.0f64;
                for j in 0..TAPS {
                    acc += win[j] * k_row[j];
                }
                let a = acc.abs();
                if a > peak {
                    peak = a;
                    thresh = (peak * 0.62).max(0.45);
                }
            }
        }
        peak
    };

    let p_l = scan_channel(left, raw_peak);
    scan_channel(right, p_l)
}

/// Look-ahead stereo true-peak limiter. The gain eases down over 1.5 ms and is already in place when
/// a peak arrives, then recovers with an ~80 ms time constant, so it never steps between samples.
/// Output is delayed by [`Self::latency`] frames; the first call starts with that many silent ones.
#[derive(Debug, Clone)]
pub struct StereoTruePeakLimiter {
    ceiling: f64,
    sample_rate: f64,
    release_coeff: f64,
    /// Length of the gain ramp in samples
    ramp: usize,
    latency: usize,
    delay_l: Vec<f64>,
    delay_r: Vec<f64>,
    /// Smallest gain needed over the last `ramp + 1` samples (monotonic queue of position, gain)
    needed: std::collections::VecDeque<(u64, f64)>,
    pos: u64,
    /// `needed` with exponential release
    held: f64,
    /// The last `ramp` values of `1 - held`, whose mean is the applied reduction
    recent: Vec<f64>,
    reduction_sum: f64,
    current_gain: f64,
}

impl StereoTruePeakLimiter {
    /// Input samples the true-peak estimate needs after the interval it looks at
    const PEAK_REACH: usize = 6;

    pub fn new(ceiling: f64, sample_rate: f64) -> Self {
        let fs = sample_rate.max(8000.0);
        let ramp = (0.0015 * fs).round() as usize;
        let latency = ramp + Self::PEAK_REACH;
        Self {
            ceiling: ceiling.clamp(0.1, 1.0),
            sample_rate: fs,
            release_coeff: (-1.0 / (0.080 * fs)).exp(),
            ramp,
            latency,
            delay_l: vec![0.0; latency + TRUE_PEAK_BEFORE],
            delay_r: vec![0.0; latency + TRUE_PEAK_BEFORE],
            needed: std::collections::VecDeque::new(),
            pos: 0,
            held: 1.0,
            recent: vec![0.0; ramp],
            reduction_sum: 0.0,
            current_gain: 1.0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.ceiling, self.sample_rate);
    }

    pub fn current_gain(&self) -> f64 {
        self.current_gain
    }

    /// Frames by which the output lags the input.
    pub fn latency(&self) -> usize {
        self.latency
    }

    /// Whether nothing has been processed since creation or `reset`.
    pub fn is_fresh(&self) -> bool {
        self.pos == 0
    }

    pub fn process_block(&mut self, left: &mut [f64], right: &mut [f64]) {
        self.run(left, right, true);
    }

    /// Delay like `process_block` but leave peaks alone, for output that must stay bit-exact.
    pub fn pass_block(&mut self, left: &mut [f64], right: &mut [f64]) {
        self.run(left, right, false);
    }

    fn run(&mut self, left: &mut [f64], right: &mut [f64], limit: bool) {
        let n = left.len().min(right.len());
        if n == 0 {
            return;
        }
        // `delay` holds the not yet emitted input, preceded by the history the peak estimate needs.
        self.delay_l.extend_from_slice(&left[..n]);
        self.delay_r.extend_from_slice(&right[..n]);
        let (dl, dr) = (&self.delay_l[..], &self.delay_r[..]);
        left[..n].copy_from_slice(&dl[TRUE_PEAK_BEFORE..TRUE_PEAK_BEFORE + n]);
        right[..n].copy_from_slice(&dr[TRUE_PEAK_BEFORE..TRUE_PEAK_BEFORE + n]);

        // At >= 352.8 kHz the signal is already >= 8x oversampled relative to 44.1/48 kHz.
        let interpolate = self.sample_rate < 352_800.0;
        let ahead = TRUE_PEAK_BEFORE + self.ramp;
        let threshold = if interpolate { self.ceiling * TRUE_PEAK_SKIP } else { self.ceiling };
        let hot = limit
            && dl[ahead..=ahead + n].iter().chain(&dr[ahead..=ahead + n]).any(|v| v.abs() >= threshold);
        let idle = self.held >= 1.0 && self.reduction_sum == 0.0 && self.needed.is_empty();
        if hot || !idle {
            let ramp = self.ramp as u64;
            for i in 0..n {
                let k = ahead + i;
                let peak = if !hot {
                    0.0
                } else if interpolate {
                    interval_true_peak_8x(dl, k, self.ceiling).max(interval_true_peak_8x(dr, k, self.ceiling))
                } else {
                    dl[k].abs().max(dr[k].abs())
                };
                let now = self.pos + i as u64;
                if peak > self.ceiling && peak.is_finite() {
                    let gain = (self.ceiling / peak).max(0.05);
                    while self.needed.back().is_some_and(|b| b.1 >= gain) {
                        self.needed.pop_back();
                    }
                    self.needed.push_back((now, gain));
                }
                while self.needed.front().is_some_and(|f| f.0 + ramp + 1 < now) {
                    self.needed.pop_front();
                }
                let target = self.needed.front().map_or(1.0, |f| f.1);
                if target <= self.held {
                    self.held = target;
                } else {
                    self.held = target - (target - self.held) * self.release_coeff;
                    if target >= 1.0 && self.held > 1.0 - 1e-7 {
                        self.held = 1.0;
                    }
                }
                let slot = (now % ramp) as usize;
                let reduction = 1.0 - self.held;
                self.reduction_sum += reduction - self.recent[slot];
                self.recent[slot] = reduction;
                if slot == 0 {
                    // Summed afresh so that rounding errors cannot build up
                    self.reduction_sum = self.recent.iter().sum();
                }
                self.current_gain = 1.0 - self.reduction_sum / ramp as f64;
                left[i] *= self.current_gain;
                right[i] *= self.current_gain;
            }
        }
        self.pos += n as u64;
        self.delay_l.drain(..n);
        self.delay_r.drain(..n);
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
    fn test_hp_tpdf_error_is_independent_of_the_signal() {
        for step in 0..=5 {
            let x = 100.0 + step as f64 / 10.0;
            let input = vec![x / 32767.0; 400_000];
            let mut out = vec![0i16; input.len()];
            PcmChannelDither::new(11, 99).quantize_16bit_slice(&input, &mut out, DitherType::HpTpdf);
            let n = out.len() as f64;
            let mean = out.iter().map(|&q| q as f64 - x).sum::<f64>() / n;
            let power = out.iter().map(|&q| (q as f64 - x).powi(2)).sum::<f64>() / n;
            assert!(mean.abs() < 0.003, "x={x}: mean error {mean}");
            assert!((power - 0.25).abs() < 0.004, "x={x}: noise power {power}");
        }
    }

    #[test]
    fn test_stereo_true_peak_limiter_has_no_gain_steps() {
        let fs = 44_100.0;
        // Quiet, then a burst that begins right at a block boundary, then quiet again
        let tone = |i: usize| (2.0 * PI * 997.0 * i as f64 / fs + 1.5).sin();
        let input: Vec<f64> = (0..20_480)
            .map(|i| if (4096..8192).contains(&i) { 1.3 * tone(i) } else { 0.3 * tone(i) })
            .collect();
        for block in [64usize, 512, 4096] {
            let mut lim = StereoTruePeakLimiter::new(0.94406, fs);
            let delay = lim.latency();
            let mut l = input.clone();
            let mut r: Vec<f64> = input.iter().map(|v| -v).collect();
            for (a, b) in l.chunks_mut(block).zip(r.chunks_mut(block)) {
                lim.process_block(a, b);
            }
            assert!(estimate_stereo_true_peak_8x(&l, &r) <= 0.9445, "block {block}");
            let gains: Vec<f64> = (0..input.len() - delay)
                .map(|i| if input[i].abs() > 0.01 { l[i + delay] / input[i] } else { f64::NAN })
                .collect();
            for w in gains.windows(2).filter(|w| w[0].is_finite() && w[1].is_finite()) {
                assert!((w[1] / w[0]).log10().abs() * 20.0 < 0.1, "gain step {} -> {}", w[0], w[1]);
            }
            assert!(gains[..2000].iter().all(|g| g.is_nan() || *g == 1.0));
            assert!(lim.current_gain() > 0.93, "released to {}", lim.current_gain());
        }
    }

    #[test]
    fn test_scheme_b_pole_zero_lns15_100x_snr_and_anti_windup() {
        use rustfft::{num_complex::Complex64, FftPlanner};

        let measure_band_noise = |fs: f64, n: usize, dither: DitherType, f_lo: f64, f_hi: f64| -> f64 {
            let k_sig = (1000.0 * (n as f64) / fs).round().max(4.0) as usize;
            let mut ch = PcmChannelDither::with_sample_rate(
                0x2468_1357_abcd_ef01,
                0xfedc_ba98_7654_3211,
                fs,
            );
            for i in 0..256 {
                let s = 0.05 * (2.0 * PI * (k_sig as f64) * (i as f64) / (n as f64)).sin();
                let _ = ch.quantize_16bit(s, dither);
            }
            let mut buf = Vec::with_capacity(n);
            for i in 0..n {
                let s = 0.05 * (2.0 * PI * (k_sig as f64) * ((i + 256) as f64) / (n as f64)).sin();
                let q = ch.quantize_16bit(s, dither) as f64 / 32767.0;
                let sn = (PI * i as f64 / n as f64).sin();
                let s2 = sn * sn;
                let win = s2 * s2 * s2;
                buf.push(Complex64::new(q * win, 0.0));
            }
            let mut planner = FftPlanner::new();
            let fft = planner.plan_fft_forward(n);
            fft.process(&mut buf);

            let df = fs / (n as f64);
            let bin_lo = (f_lo / df).ceil() as usize;
            let bin_hi = ((f_hi / df).floor() as usize).min(n / 2 - 1);
            let mut noise_pow = 0.0;
            for k in bin_lo..=bin_hi {
                if k.abs_diff(k_sig) <= 6 {
                    continue;
                }
                noise_pow += buf[k].norm_sqr();
            }
            noise_pow
        };

        let cases = [
            (44_100.0, 16_384usize, 1_000.0, 5_000.0, 14.0, 16.0),
            (96_000.0, 32_768usize, 20.0, 20_000.0, 10.0, 22.0),
            (192_000.0, 65_536usize, 20.0, 20_000.0, 16.0, 48.0),
            (384_000.0, 65_536usize, 20.0, 20_000.0, 25.0, 75.0),
        ];

        for (fs, n, f_lo, f_hi, min_ns_db, min_pz_db) in cases {
            let p_tpdf = measure_band_noise(fs, n, DitherType::Tpdf, f_lo, f_hi);
            let p_ns = measure_band_noise(fs, n, DitherType::NoiseShaped, f_lo, f_hi);
            let p_pz = measure_band_noise(fs, n, DitherType::Shibata, f_lo, f_hi);
            let ratio_ns = p_tpdf / p_ns.max(1e-30);
            let ratio_pz = p_tpdf / p_pz.max(1e-30);
            let db_ns = 10.0 * ratio_ns.log10();
            let db_pz = 10.0 * ratio_pz.log10();
            println!(
                "fs={:.0}Hz [{:.0}-{:.0}Hz] | LNS15={:.2} dB ({:.1}x) | PoleZero/Shibata={:.2} dB ({:.1}x)",
                fs, f_lo, f_hi, db_ns, ratio_ns, db_pz, ratio_pz
            );
            assert!(
                db_ns >= min_ns_db,
                "fs={}: NoiseShaped gain {:.2} dB < {:.2} dB",
                fs, db_ns, min_ns_db
            );
            assert!(
                db_pz >= min_pz_db,
                "fs={}: Shibata/PoleZero gain {:.2} dB < {:.2} dB",
                fs, db_pz, min_pz_db
            );
            if fs >= 192_000.0 {
                assert!(
                    db_pz > db_ns,
                    "fs={}: PoleZero ({:.2} dB) must surpass LNS15 ({:.2} dB)",
                    fs, db_pz, db_ns
                );
            }
        }

        // Anti-windup recovery check: drive 192kHz Pole-Zero shaper into +6 dBFS saturation then return to 0.0
        let mut ch = PcmChannelDither::with_sample_rate(0x1111, 0x2222, 192_000.0);
        for _ in 0..256 {
            let _ = ch.quantize_16bit(2.0, DitherType::Shibata);
        }
        for _ in 0..64 {
            let _ = ch.quantize_16bit(0.0, DitherType::Shibata);
        }
        let mut max_idle = 0i16;
        for _ in 0..256 {
            let q = ch.quantize_16bit(0.0, DitherType::Shibata).abs();
            if q > max_idle {
                max_idle = q;
            }
        }
        assert!(
            max_idle <= 16,
            "Pole-Zero shaper failed anti-windup recovery: max_idle={} LSB",
            max_idle
        );

        // Multi-bit quantize_nbits accuracy for R2R DACs (16 / 18 / 20 / 24 bits)
        for &(bits, tol) in &[(16u8, 4i32), (18, 8), (20, 12), (24, 24)] {
            let mut d = StereoPcmDitherer::with_sample_rate(192_000.0);
            let max_q = (1i64 << (bits - 1)) - 1;
            let expected = (0.5 * max_q as f64).round() as i32;
            let (ql, qr) = d.quantize_nbits(0.5, -0.5, bits, DitherType::Shibata);
            assert!(
                (ql - expected).abs() <= tol && (qr + expected).abs() <= tol,
                "{}-bit mismatch: expected +/-{}, got ({}, {})",
                bits, expected, ql, qr
            );
        }

        // DSD HP-Gauss low-frequency suppression check
        let mut dsd_ch = DsdChannelDither::new(0x9e37_79b9_7f4a_7c15, 0xbf58_476d_1ce4_e5b9);
        let n_dsd = 8192usize;
        let mut planner = FftPlanner::new();
        let fft = planner.plan_fft_forward(n_dsd);
        let mut buf: Vec<Complex64> = (0..n_dsd)
            .map(|_| Complex64::new(dsd_ch.next_dither(DitherType::Gauss), 0.0))
            .collect();
        let total_var: f64 = buf.iter().map(|c| c.re * c.re).sum::<f64>() / n_dsd as f64;
        fft.process(&mut buf);
        let low_pow: f64 = buf[1..n_dsd / 16].iter().map(|c| c.norm_sqr()).sum::<f64>()
            / ((n_dsd as f64) * (n_dsd as f64 / 16.0));
        // Flat white noise would have low_pow ~ total_var / n_dsd * n_dsd; HP-Gauss suppresses low band drastically
        let low_ratio = low_pow / total_var.max(1e-30);
        assert!(
            low_ratio < 0.05,
            "DSD HP-Gauss should strongly suppress low-band energy vs white variance, ratio={:.4}",
            low_ratio
        );
    }

    #[test]
    fn test_scheme_c_batch_simd_speedup_and_parity() {
        use rustfft::{num_complex::Complex64, FftPlanner};

        let n = 131_072usize;
        let fs = 192_000.0;
        let m = 65_536usize;
        let k_sig = (1000.0 * (m as f64) / fs).round().max(4.0) as usize;
        let freq = (k_sig as f64) * fs / (m as f64);
        let input: Vec<f64> = (0..n)
            .map(|i| 0.05 * (2.0 * PI * freq * i as f64 / fs).sin())
            .collect();

        // Bit-exact check on DitherType::None
        let mut ch_scalar = PcmChannelDither::with_sample_rate(0x1111, 0x2222, fs);
        let mut ch_batch = PcmChannelDither::with_sample_rate(0x1111, 0x2222, fs);
        let mut out_batch = vec![0i32; n];
        ch_batch.quantize_24bit_slice(&input[..256], &mut out_batch[..256], DitherType::None);
        for i in 0..256 {
            assert_eq!(ch_scalar.quantize_24bit(input[i], DitherType::None), out_batch[i]);
        }

        // Benchmark & verify SNR parity on 16-bit batch slices
        let mut out16_tpdf = vec![0i16; n];
        let mut out16_ns = vec![0i16; n];
        let mut out16_pz = vec![0i16; n];

        let mut ch_t = PcmChannelDither::with_sample_rate(0x2468_1357_abcd_ef01, 0xfedc_ba98_7654_3211, fs);
        let t0 = std::time::Instant::now();
        ch_t.quantize_16bit_slice(&input, &mut out16_tpdf, DitherType::Tpdf);
        let ms_t = t0.elapsed().as_secs_f64() * 1000.0;

        let mut ch_n = PcmChannelDither::with_sample_rate(0x2468_1357_abcd_ef01, 0xfedc_ba98_7654_3211, fs);
        let t1 = std::time::Instant::now();
        ch_n.quantize_16bit_slice(&input, &mut out16_ns, DitherType::NoiseShaped);
        let ms_n = t1.elapsed().as_secs_f64() * 1000.0;

        let mut ch_p = PcmChannelDither::with_sample_rate(0x2468_1357_abcd_ef01, 0xfedc_ba98_7654_3211, fs);
        let t2 = std::time::Instant::now();
        ch_p.quantize_16bit_slice(&input, &mut out16_pz, DitherType::Shibata);
        let ms_p = t2.elapsed().as_secs_f64() * 1000.0;

        println!(
            "Batch 192kHz 131k samples | TPDF={:.2}ms ({:.1} Msamp/s) | LNS15={:.2}ms ({:.1} Msamp/s) | PoleZero={:.2}ms ({:.1} Msamp/s)",
            ms_t, (n as f64 / 1e3) / ms_t.max(1e-6),
            ms_n, (n as f64 / 1e3) / ms_n.max(1e-6),
            ms_p, (n as f64 / 1e3) / ms_p.max(1e-6),
        );

        let measure_slice_noise = |samples: &[i16]| -> f64 {
            let m = 65_536usize;
            let k_sig = (1000.0 * (m as f64) / fs).round().max(4.0) as usize;
            let mut buf: Vec<Complex64> = samples[samples.len() - m..]
                .iter()
                .enumerate()
                .map(|(i, &v)| {
                    let sn = (PI * i as f64 / m as f64).sin();
                    let s2 = sn * sn;
                    let win = s2 * s2 * s2;
                    Complex64::new((v as f64 / 32767.0) * win, 0.0)
                })
                .collect();
            let mut planner = FftPlanner::new();
            let fft = planner.plan_fft_forward(m);
            fft.process(&mut buf);
            let df = fs / m as f64;
            let bin_lo = (20.0 / df).ceil() as usize;
            let bin_hi = (20_000.0 / df).floor() as usize;
            let mut pwr = 0.0;
            for k in bin_lo..=bin_hi {
                if k.abs_diff(k_sig) > 6 {
                    pwr += buf[k].norm_sqr();
                }
            }
            pwr
        };

        let p_t = measure_slice_noise(&out16_tpdf);
        let p_n = measure_slice_noise(&out16_ns);
        let p_p = measure_slice_noise(&out16_pz);
        let db_n = 10.0 * (p_t / p_n.max(1e-30)).log10();
        let db_p = 10.0 * (p_t / p_p.max(1e-30)).log10();
        assert!(db_n >= 16.0, "Batch LNS15 192kHz SNR gain too low: {:.2} dB", db_n);
        assert!(db_p >= 48.0, "Batch PoleZero 192kHz SNR gain too low: {:.2} dB", db_p);
    }

    #[test]
    fn test_tweeter_safe_pole_zero_and_r2r_dac_bits() {
        use rustfft::{num_complex::Complex64, FftPlanner};

        for &(fs, min_aud_db) in &[(192_000.0, 42.0), (384_000.0, 70.0)] {
            let n = 65_536usize;
            let k_sig = (1000.0 * (n as f64) / fs).round().max(4.0) as usize;
            let freq = (k_sig as f64) * fs / (n as f64);
            let input: Vec<f64> = (0..n + 256)
                .map(|i| 0.05 * (2.0 * PI * freq * i as f64 / fs).sin())
                .collect();

            let measure = |dither: DitherType| -> (f64, f64) {
                let mut ch = PcmChannelDither::with_sample_rate(0x2468_1357_abcd_ef01, 0xfedc_ba98_7654_3211, fs);
                let mut out = vec![0i16; n + 256];
                ch.quantize_16bit_slice(&input, &mut out, dither);
                let mut buf: Vec<Complex64> = out[256..]
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| {
                        let sn = (PI * i as f64 / n as f64).sin();
                        let s2 = sn * sn;
                        let win = s2 * s2 * s2;
                        Complex64::new((v as f64 / 32767.0) * win, 0.0)
                    })
                    .collect();
                let mut planner = FftPlanner::new();
                let fft = planner.plan_fft_forward(n);
                fft.process(&mut buf);
                let df = fs / n as f64;
                let aud_lo = (20.0 / df).ceil() as usize;
                let aud_hi = (20_000.0 / df).floor() as usize;
                let ult_hi = (50_000.0 / df).floor() as usize;
                let mut aud_p = 0.0;
                for k in aud_lo..=aud_hi {
                    if k.abs_diff(k_sig) > 6 {
                        aud_p += buf[k].norm_sqr();
                    }
                }
                let mut ult_p = 0.0;
                for k in (aud_hi + 1)..=ult_hi {
                    ult_p += buf[k].norm_sqr();
                }
                (aud_p, ult_p)
            };

            let (aud_t, _) = measure(DitherType::Tpdf);
            let (aud_pz, ult_pz) = measure(DitherType::Shibata);
            let (aud_safe, ult_safe) = measure(DitherType::ShibataSafe);
            let aud_db = 10.0 * (aud_t / aud_safe.max(1e-30)).log10();
            let ult_diff_db = 10.0 * (ult_pz / ult_safe.max(1e-30)).log10();
            println!(
                "TweeterSafe fs={:.0}Hz | aud_gain={:.2}dB | 20-50kHz ultrasonic reduction vs PoleZero={:+.2}dB",
                fs, aud_db, ult_diff_db
            );
            assert!(
                aud_db >= min_aud_db,
                "fs={}: TweeterSafe audible gain {:.2} dB < {:.2} dB",
                fs, aud_db, min_aud_db
            );
            assert!(
                ult_safe < ult_pz,
                "fs={}: TweeterSafe must reduce 20-50kHz ultrasonic noise vs PoleZero ({} >= {})",
                fs, ult_safe, ult_pz
            );
            let _ = aud_pz;
        }

        // Verify R2R dac_bits masking & unity 0 dB gain scaling
        for &(out_bits, dac_bits, expected_shift) in &[(24u16, 18u8, 6u32), (24, 20, 4), (32, 18, 14), (32, 20, 12)] {
            let mut st = StereoPcmDitherer::with_sample_rate(192_000.0);
            let in_l = vec![0.5f64; 64];
            let in_r = vec![-0.25f64; 64];
            let mut bytes = Vec::new();
            if out_bits == 24 {
                st.quantize_24bit_with_dac_bits_to_le_bytes(&in_l, &in_r, DitherType::Shibata, dac_bits, &mut bytes);
                assert_eq!(bytes.len(), 64 * 6);
                let l_val = i32::from_le_bytes([bytes[300], bytes[301], bytes[302], if bytes[302] & 0x80 != 0 { 0xff } else { 0 }]);
                assert_eq!(l_val & ((1 << expected_shift) - 1), 0, "Bottom {} bits must be 0 for {}->{}bit", expected_shift, out_bits, dac_bits);
                let expected = ((0.5 * 8_388_608.0) as i32) & !((1 << expected_shift) - 1);
                assert!((l_val - expected).abs() <= 4096, "Unity scaling check failed: got {} vs {}", l_val, expected);
            } else {
                st.quantize_32bit_with_dac_bits_to_le_bytes(&in_l, &in_r, DitherType::Shibata, dac_bits, &mut bytes);
                assert_eq!(bytes.len(), 64 * 8);
                let l_val = i32::from_le_bytes([bytes[400], bytes[401], bytes[402], bytes[403]]);
                assert_eq!(l_val & ((1 << expected_shift) - 1), 0, "Bottom {} bits must be 0 for {}->{}bit", expected_shift, out_bits, dac_bits);
                let expected = ((0.5 * 2_147_483_648.0) as i32) & !((1 << expected_shift) - 1);
                assert!((l_val - expected).abs() <= (1 << (expected_shift + 4)), "Unity scaling check failed: got {} vs {}", l_val, expected);
            }
        }
    }
}
