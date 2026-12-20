//! Ultra Radio / Broadcast Audio Enhancer (`RadioEnhancer`)
//!
//! Audiophile-grade, stateful, zero-allocation stereo DSP engine designed to restore
//! CD-like air, micro-dynamics, and natural stereo focus to band-limited or heavily
//! compressed broadcast sources (FM radio, 48–192 kbps internet radio, external capture):
//!
//! 1. **19 kHz FM Pilot Notch** (Q=22 when `fs >= 42 kHz`): transparently strips FM pilot tone.
//! 2. **Phase-Coherent LR4 Complementary De-Hiss (7.5 kHz)**: true 4th-order Linkwitz-Riley
//!    split (0.000 dB flat sum, zero comb-filtering) with adaptive stereo-linked static gating.
//! 3. **Phase-Coherent 3-Band LR4 Micro-Dynamic Transient Expander** (0–180 Hz / 180 Hz–3.5 kHz /
//!    3.5 kHz+ with matched 2nd-order all-pass alignment): independently restores kick punch,
//!    vocal articulation, and cymbal transients crushed by broadcast multiband processors
//!    without cross-band pumping.
//! 4. **Broadcast Tonal Sculpting & Sub-Bass Restoration**: 24 Hz subsonic guard + subtle 55 Hz
//!    foundation warmth + 250 Hz broadcast mud cleanup + gentle 10.5 kHz air contour.
//! 5. **Adaptive Spectral Roll-off / Cutoff Estimator**: continuously compares 5.5–9.5 kHz vs
//!    10.5–13.5 kHz vs 13.5–17.5 kHz energy to detect the stream's true bandwidth cliff
//!    (64 kbps AAC vs 128 kbps MP3 vs FM 15 kHz vs lossless) and only synthesizes missing air.
//! 6. **M/S Stereo Hygiene**: tightens sub-120 Hz bass to center and gently gates quiet >6 kHz
//!    Side-only codec swirl artifacts.
//! 7. **True 4x Polyphase Oversampled Dual-Band SBR + 4x True-Peak Soft Limiter**: runs
//!    envelope-matched harmonic bandwidth extension and inter-sample-safe ceiling protection
//!    at 4x (`176.4 / 192 kHz`) via `Oversampler4x` (-128.7 dB stopband) for zero aliasing.

use crate::analog_character::Oversampler4x;
use serde::{Deserialize, Serialize};
use std::f64::consts::{FRAC_1_SQRT_2, PI};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RadioEnhancerMode {
    #[default]
    Off,
    Light,
    Medium,
    Strong,
}

impl RadioEnhancerMode {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "light" | "subtle" | "low" | "1" => Self::Light,
            "medium" | "standard" | "mid" | "2" | "on" | "true" => Self::Medium,
            "strong" | "vivid" | "high" | "3" => Self::Strong,
            _ => Self::Off,
        }
    }

    pub fn is_active(self) -> bool {
        self != Self::Off
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Light => "light",
            Self::Medium => "medium",
            Self::Strong => "strong",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn bypass() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    #[inline(always)]
    fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    fn notch(fs: f64, freq: f64, q: f64) -> Self {
        if freq <= 0.0 || freq >= 0.49 * fs {
            return Self::bypass();
        }
        let w0 = 2.0 * PI * freq / fs;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.1));
        let a0 = 1.0 + alpha;
        Self {
            b0: 1.0 / a0,
            b1: (-2.0 * cos_w0) / a0,
            b2: 1.0 / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn highpass(fs: f64, freq: f64, q: f64) -> Self {
        if freq <= 0.0 || freq >= 0.49 * fs {
            return Self::bypass();
        }
        let w0 = 2.0 * PI * freq / fs;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.1));
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos_w0) * 0.5) / a0,
            b1: -(1.0 + cos_w0) / a0,
            b2: ((1.0 + cos_w0) * 0.5) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn lowpass(fs: f64, freq: f64, q: f64) -> Self {
        if freq <= 0.0 || freq >= 0.49 * fs {
            return Self::bypass();
        }
        let w0 = 2.0 * PI * freq / fs;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.1));
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - cos_w0) * 0.5) / a0,
            b1: (1.0 - cos_w0) / a0,
            b2: ((1.0 - cos_w0) * 0.5) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// 2nd-order all-pass matching an LR4 crossover's phase response (exact unity magnitude).
    fn allpass(fs: f64, freq: f64, q: f64) -> Self {
        if freq <= 0.0 || freq >= 0.49 * fs {
            return Self::bypass();
        }
        let w0 = 2.0 * PI * freq / fs;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.1));
        let a0 = 1.0 + alpha;
        Self {
            b0: (1.0 - alpha) / a0,
            b1: (-2.0 * cos_w0) / a0,
            b2: (1.0 + alpha) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn bandpass(fs: f64, freq: f64, q: f64) -> Self {
        if freq <= 0.0 || freq >= 0.49 * fs {
            return Self::bypass();
        }
        let w0 = 2.0 * PI * freq / fs;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.1));
        let a0 = 1.0 + alpha;
        Self {
            b0: alpha / a0,
            b1: 0.0,
            b2: -alpha / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn peaking(fs: f64, freq: f64, q: f64, gain_db: f64) -> Self {
        if freq <= 0.0 || freq >= 0.49 * fs || gain_db.abs() < 1e-4 {
            return Self::bypass();
        }
        let a = 10.0f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq / fs;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.1));
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos_w0) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha / a) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn high_shelf(fs: f64, freq: f64, slope: f64, gain_db: f64) -> Self {
        if freq <= 0.0 || freq >= 0.49 * fs || gain_db.abs() < 1e-4 {
            return Self::bypass();
        }
        let a = 10.0f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * freq / fs;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = (sin_w0 * 0.5)
            * ((a + 1.0 / a) * (1.0 / slope.max(0.1) - 1.0) + 2.0)
                .max(0.0)
                .sqrt();
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        let a0 = (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha;
        Self {
            b0: (a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha)) / a0,
            b1: (-2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0)) / a0,
            b2: (a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha)) / a0,
            a1: (2.0 * ((a - 1.0) - (a + 1.0) * cos_w0)) / a0,
            a2: ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }
}

/// Phase-coherent 4th-order Linkwitz-Riley (LR4) complementary 2-band splitter.
/// `low + high` sums to exact 0.000 dB flat magnitude across the entire spectrum.
#[derive(Debug, Clone, Copy)]
struct Lr4Split {
    lp1: Biquad,
    lp2: Biquad,
    hp1: Biquad,
    hp2: Biquad,
}

impl Lr4Split {
    fn new(fs: f64, freq: f64) -> Self {
        let clamped = freq.min(fs * 0.45);
        Self {
            lp1: Biquad::lowpass(fs, clamped, FRAC_1_SQRT_2),
            lp2: Biquad::lowpass(fs, clamped, FRAC_1_SQRT_2),
            hp1: Biquad::highpass(fs, clamped, FRAC_1_SQRT_2),
            hp2: Biquad::highpass(fs, clamped, FRAC_1_SQRT_2),
        }
    }

    fn reset(&mut self) {
        self.lp1.reset();
        self.lp2.reset();
        self.hp1.reset();
        self.hp2.reset();
    }

    #[inline(always)]
    fn split(&mut self, x: f64) -> (f64, f64) {
        let low = self.lp2.process(self.lp1.process(x));
        let high = self.hp2.process(self.hp1.process(x));
        (low, high)
    }
}

/// Stereo-linked dual-speed transient expander for one frequency band.
#[derive(Debug, Clone, Copy)]
struct BandExpander {
    fast_atk: f64,
    fast_rel: f64,
    slow_atk: f64,
    slow_rel: f64,
    gain_smooth: f64,
    max_boost: f64,
    fast_env: f64,
    slow_env: f64,
    gain: f64,
}

impl BandExpander {
    fn new(
        fs: f64,
        fast_atk_ms: f64,
        fast_rel_ms: f64,
        slow_atk_ms: f64,
        slow_rel_ms: f64,
        smooth_ms: f64,
        max_boost_db: f64,
    ) -> Self {
        let coeff = |ms: f64| -> f64 { (-1.0 / ((ms * 0.001) * fs).max(1.0)).exp() };
        Self {
            fast_atk: coeff(fast_atk_ms),
            fast_rel: coeff(fast_rel_ms),
            slow_atk: coeff(slow_atk_ms),
            slow_rel: coeff(slow_rel_ms),
            gain_smooth: coeff(smooth_ms),
            max_boost: 10.0f64.powf(max_boost_db / 20.0),
            fast_env: 0.0,
            slow_env: 0.0,
            gain: 1.0,
        }
    }

    fn reset(&mut self) {
        self.fast_env = 0.0;
        self.slow_env = 0.0;
        self.gain = 1.0;
    }

    #[inline(always)]
    fn process_gain(&mut self, l: f64, r: f64) -> f64 {
        let peak = l.abs().max(r.abs());
        let fc = if peak > self.fast_env {
            self.fast_atk
        } else {
            self.fast_rel
        };
        let sc = if peak > self.slow_env {
            self.slow_atk
        } else {
            self.slow_rel
        };
        self.fast_env = fc * self.fast_env + (1.0 - fc) * peak;
        self.slow_env = sc * self.slow_env + (1.0 - sc) * peak;

        let target = if self.fast_env > self.slow_env + 1e-4 && self.slow_env > 1e-4 {
            let ratio = (self.fast_env / (self.slow_env + 1e-6) - 1.0).clamp(0.0, 1.5);
            1.0 + (self.max_boost - 1.0) * (ratio / 1.5)
        } else {
            1.0
        };
        self.gain = self.gain_smooth * self.gain + (1.0 - self.gain_smooth) * target;
        self.gain
    }
}

#[derive(Debug, Clone)]
struct ChannelState {
    // 1x domain
    pilot_notch: Biquad,
    hiss_split: Lr4Split,
    // Phase-coherent 3-band transient crossover (180 Hz / 3.5 kHz)
    xo_low: Lr4Split,
    xo_high: Lr4Split,
    low_phase_ap: Biquad,
    // Broadcast tonal sculpting
    subsonic_hpf: Biquad,
    sub_warmth: Biquad,
    mud_dip: Biquad,
    air_shelf: Biquad,
    // 4x oversampling domain
    os4x: Oversampler4x,
    // Lower SBR band: 5.0–7.5 kHz -> 10.5–14.8 kHz
    sbr_lo_in_hp: Biquad,
    sbr_lo_in_lp: Biquad,
    sbr_lo_out_hp: Biquad,
    sbr_lo_out_lp: Biquad,
    sbr_lo_dc_x1: f64,
    sbr_lo_dc_y1: f64,
    // Upper SBR band: 6.5–9.8 kHz -> 13.5–19.5 kHz
    sbr_hi_in_hp: Biquad,
    sbr_hi_in_lp: Biquad,
    sbr_hi_out_hp: Biquad,
    sbr_hi_out_lp: Biquad,
    sbr_hi_dc_x1: f64,
    sbr_hi_dc_y1: f64,
}

impl ChannelState {
    fn new(fs: f64, sub_db: f64, mud_db: f64, shelf_db: f64) -> Self {
        let nyq = fs * 0.5;
        let fs4 = fs * 4.0;
        let pilot_notch = if fs >= 42_000.0 {
            Biquad::notch(fs, 19_000.0, 22.0)
        } else {
            Biquad::bypass()
        };
        let hiss_fc = 7_500.0f64.min(nyq * 0.72);
        let xo_lo_fc = 180.0f64.min(nyq * 0.15);
        let xo_hi_fc = 3_500.0f64.min(nyq * 0.45);

        // 4x SBR bands (safe even if fs < 44.1 kHz)
        let lo_in_lo = 5_000.0f64.min(nyq * 0.42);
        let lo_in_hi = 7_500.0f64.min(nyq * 0.62);
        let lo_out_lo = 10_500.0f64.min(nyq * 0.72);
        let lo_out_hi = 14_800.0f64.min(nyq * 0.90);

        let hi_in_lo = 6_500.0f64.min(nyq * 0.52);
        let hi_in_hi = 9_800.0f64.min(nyq * 0.78);
        let hi_out_lo = 13_500.0f64.min(nyq * 0.80);
        let hi_out_hi = 19_500.0f64.min(nyq * 0.95);

        Self {
            pilot_notch,
            hiss_split: Lr4Split::new(fs, hiss_fc),
            xo_low: Lr4Split::new(fs, xo_lo_fc),
            xo_high: Lr4Split::new(fs, xo_hi_fc),
            low_phase_ap: Biquad::allpass(fs, xo_hi_fc, FRAC_1_SQRT_2),
            subsonic_hpf: Biquad::highpass(fs, 24.0, FRAC_1_SQRT_2),
            sub_warmth: Biquad::peaking(fs, 55.0, 0.75, sub_db),
            mud_dip: Biquad::peaking(fs, 250.0, 0.9, mud_db),
            air_shelf: Biquad::high_shelf(fs, 10_500.0f64.min(nyq * 0.78), 0.7, shelf_db),
            os4x: Oversampler4x::new(),
            sbr_lo_in_hp: Biquad::highpass(fs4, lo_in_lo, FRAC_1_SQRT_2),
            sbr_lo_in_lp: Biquad::lowpass(fs4, lo_in_hi, FRAC_1_SQRT_2),
            sbr_lo_out_hp: Biquad::highpass(fs4, lo_out_lo, FRAC_1_SQRT_2),
            sbr_lo_out_lp: Biquad::lowpass(fs4, lo_out_hi, FRAC_1_SQRT_2),
            sbr_lo_dc_x1: 0.0,
            sbr_lo_dc_y1: 0.0,
            sbr_hi_in_hp: Biquad::highpass(fs4, hi_in_lo, FRAC_1_SQRT_2),
            sbr_hi_in_lp: Biquad::lowpass(fs4, hi_in_hi, FRAC_1_SQRT_2),
            sbr_hi_out_hp: Biquad::highpass(fs4, hi_out_lo, FRAC_1_SQRT_2),
            sbr_hi_out_lp: Biquad::lowpass(fs4, hi_out_hi, FRAC_1_SQRT_2),
            sbr_hi_dc_x1: 0.0,
            sbr_hi_dc_y1: 0.0,
        }
    }

    fn reset(&mut self) {
        self.pilot_notch.reset();
        self.hiss_split.reset();
        self.xo_low.reset();
        self.xo_high.reset();
        self.low_phase_ap.reset();
        self.subsonic_hpf.reset();
        self.sub_warmth.reset();
        self.mud_dip.reset();
        self.air_shelf.reset();
        self.os4x.reset();
        self.sbr_lo_in_hp.reset();
        self.sbr_lo_in_lp.reset();
        self.sbr_lo_out_hp.reset();
        self.sbr_lo_out_lp.reset();
        self.sbr_lo_dc_x1 = 0.0;
        self.sbr_lo_dc_y1 = 0.0;
        self.sbr_hi_in_hp.reset();
        self.sbr_hi_in_lp.reset();
        self.sbr_hi_out_hp.reset();
        self.sbr_hi_out_lp.reset();
        self.sbr_hi_dc_x1 = 0.0;
        self.sbr_hi_dc_y1 = 0.0;
    }
}

/// Stateful stereo Ultra Radio / Broadcast Audio Enhancer.
#[derive(Debug, Clone)]
pub struct RadioEnhancer {
    mode: RadioEnhancerMode,
    left: ChannelState,
    right: ChannelState,
    // Mode-tuned parameters
    harmonic_mix: f64,
    hiss_thresh: f64,
    hiss_max_atten: f64,
    sub_mono_blend: f64,
    air_stereo_width: f64,
    // De-hiss envelope follower (1x)
    hiss_atk: f64,
    hiss_rel: f64,
    gain_smooth: f64,
    hiss_env: f64,
    hiss_gain: f64,
    // 3-band independent micro-dynamic transient expanders
    exp_low: BandExpander,
    exp_mid: BandExpander,
    exp_high: BandExpander,
    // Adaptive spectral roll-off / cutoff estimator (1x mono)
    spec_ref_bp: Biquad,
    spec_mid_hi_bp: Biquad,
    spec_top_bp: Biquad,
    spec_env_coeff: f64,
    spec_weight_smooth: f64,
    spec_ref_env: f64,
    spec_mid_hi_env: f64,
    spec_top_env: f64,
    sbr_lo_weight: f64,
    sbr_hi_weight: f64,
    // M/S stereo hygiene (1x)
    side_low_hpf: Biquad,
    side_swirl_split: Lr4Split,
    side_swirl_env: f64,
    side_swirl_gain: f64,
    // 4x SBR envelope-matched harmonic tracking
    sbr_env_atk_4x: f64,
    sbr_env_rel_4x: f64,
    sbr_lo_env: f64,
    sbr_hi_env: f64,
    dc_r_4x: f64,
}

impl RadioEnhancer {
    pub fn new(sample_rate: f64, mode: RadioEnhancerMode) -> Self {
        let fs = sample_rate.max(8_000.0);
        let nyq = fs * 0.5;
        let fs4 = fs * 4.0;

        let (
            harmonic_mix,
            hiss_thresh_db,
            hiss_atten_db,
            transient_boost_db,
            sub_db,
            mud_db,
            shelf_db,
            sub_mono_blend,
            air_stereo_width,
        ) = match mode {
            RadioEnhancerMode::Off => (0.0, -60.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
            RadioEnhancerMode::Light => (0.18, -46.0, -4.5, 1.1, 0.5, -0.6, 0.5, 0.35, 0.08),
            RadioEnhancerMode::Medium => (0.30, -43.0, -6.0, 2.0, 0.9, -1.1, 1.0, 0.55, 0.12),
            RadioEnhancerMode::Strong => (0.44, -40.0, -7.5, 2.9, 1.3, -1.6, 1.5, 0.70, 0.16),
        };

        let coeff_1x = |ms: f64| -> f64 { (-1.0 / ((ms * 0.001) * fs).max(1.0)).exp() };
        let coeff_4x = |ms: f64| -> f64 { (-1.0 / ((ms * 0.001) * fs4).max(1.0)).exp() };

        Self {
            mode,
            left: ChannelState::new(fs, sub_db, mud_db, shelf_db),
            right: ChannelState::new(fs, sub_db, mud_db, shelf_db),
            harmonic_mix,
            hiss_thresh: 10.0f64.powf(hiss_thresh_db / 20.0),
            hiss_max_atten: 10.0f64.powf(hiss_atten_db / 20.0),
            sub_mono_blend,
            air_stereo_width,
            hiss_atk: coeff_1x(3.0),
            hiss_rel: coeff_1x(60.0),
            gain_smooth: coeff_1x(4.0),
            hiss_env: 0.0,
            hiss_gain: 1.0,
            exp_low: BandExpander::new(fs, 4.0, 45.0, 60.0, 220.0, 5.0, transient_boost_db),
            exp_mid: BandExpander::new(fs, 2.0, 25.0, 40.0, 160.0, 4.0, transient_boost_db * 0.72),
            exp_high: BandExpander::new(fs, 1.0, 15.0, 25.0, 110.0, 3.0, transient_boost_db * 0.85),
            spec_ref_bp: Biquad::bandpass(fs, 7_200.0f64.min(nyq * 0.60), 1.8),
            spec_mid_hi_bp: Biquad::bandpass(fs, 12_000.0f64.min(nyq * 0.78), 3.0),
            spec_top_bp: Biquad::bandpass(fs, 15_500.0f64.min(nyq * 0.88), 3.2),
            spec_env_coeff: coeff_1x(220.0),
            spec_weight_smooth: coeff_1x(350.0),
            spec_ref_env: 0.0,
            spec_mid_hi_env: 0.0,
            spec_top_env: 0.0,
            sbr_lo_weight: 0.55,
            sbr_hi_weight: 0.85,
            side_low_hpf: Biquad::highpass(fs, 120.0, FRAC_1_SQRT_2),
            side_swirl_split: Lr4Split::new(fs, 6_000.0f64.min(nyq * 0.65)),
            side_swirl_env: 0.0,
            side_swirl_gain: 1.0,
            sbr_env_atk_4x: coeff_4x(2.0),
            sbr_env_rel_4x: coeff_4x(35.0),
            sbr_lo_env: 0.0,
            sbr_hi_env: 0.0,
            dc_r_4x: (1.0 - (2.0 * PI * 30.0 / fs4)).clamp(0.95, 0.99985),
        }
    }

    pub fn mode(&self) -> RadioEnhancerMode {
        self.mode
    }

    pub fn is_active(&self) -> bool {
        self.mode.is_active()
    }

    pub fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
        self.hiss_env = 0.0;
        self.hiss_gain = 1.0;
        self.exp_low.reset();
        self.exp_mid.reset();
        self.exp_high.reset();
        self.spec_ref_bp.reset();
        self.spec_mid_hi_bp.reset();
        self.spec_top_bp.reset();
        self.spec_ref_env = 0.0;
        self.spec_mid_hi_env = 0.0;
        self.spec_top_env = 0.0;
        self.sbr_lo_weight = 0.55;
        self.sbr_hi_weight = 0.85;
        self.side_low_hpf.reset();
        self.side_swirl_split.reset();
        self.side_swirl_env = 0.0;
        self.side_swirl_gain = 1.0;
        self.sbr_lo_env = 0.0;
        self.sbr_hi_env = 0.0;
    }

    /// C1-continuous true-peak soft ceiling limiter (runs in 4x oversampled domain).
    #[inline(always)]
    fn soft_guard(x: f64) -> f64 {
        const KNEE: f64 = 0.94;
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

    /// Envelope-matched even+odd harmonic synthesizer (runs at 4x -> zero aliasing).
    /// Scaling by `env` keeps harmonic proportion musical across both soft and loud passages.
    #[inline(always)]
    fn synthesize_harmonic(x: f64, env: f64) -> f64 {
        let norm = env + 0.04;
        let d = (x / norm).clamp(-1.0, 1.0);
        // 78% silky 2nd harmonic + 22% gentle odd air sparkle
        let shaped = (d * d) * 0.78 + ((1.8 * d).tanh() - d) * 0.22;
        shaped * env
    }

    pub fn process_in_place(&mut self, left: &mut [f64], right: &mut [f64]) {
        if !self.mode.is_active() {
            return;
        }
        let n = left.len().min(right.len());
        if n == 0 {
            return;
        }

        let harmonic_mix = self.harmonic_mix;
        let hiss_thresh = self.hiss_thresh;
        let hiss_max_atten = self.hiss_max_atten;
        let sub_mono_blend = self.sub_mono_blend;
        let air_stereo_width = self.air_stereo_width;
        let hiss_atk = self.hiss_atk;
        let hiss_rel = self.hiss_rel;
        let gain_smooth = self.gain_smooth;
        let spec_c = self.spec_env_coeff;
        let spec_ws = self.spec_weight_smooth;
        let sbr_atk = self.sbr_env_atk_4x;
        let sbr_rel = self.sbr_env_rel_4x;
        let dc_r = self.dc_r_4x;

        for i in 0..n {
            // 1. 19 kHz FM pilot suppression
            let xl = self.left.pilot_notch.process(left[i]);
            let xr = self.right.pilot_notch.process(right[i]);

            // 2. Phase-coherent LR4 complementary De-Hiss (7.5 kHz split)
            let (low_l, hi_l) = self.left.hiss_split.split(xl);
            let (low_r, hi_r) = self.right.hiss_split.split(xr);
            let hi_peak = hi_l.abs().max(hi_r.abs());
            let hc = if hi_peak > self.hiss_env {
                hiss_atk
            } else {
                hiss_rel
            };
            self.hiss_env = hc * self.hiss_env + (1.0 - hc) * hi_peak;

            let target_hiss_g = if self.hiss_env < hiss_thresh {
                let ratio = (self.hiss_env / hiss_thresh).clamp(0.0, 1.0);
                hiss_max_atten + (1.0 - hiss_max_atten) * (ratio * ratio)
            } else {
                1.0
            };
            self.hiss_gain = gain_smooth * self.hiss_gain + (1.0 - gain_smooth) * target_hiss_g;

            let xl_clean = low_l + hi_l * self.hiss_gain;
            let xr_clean = low_r + hi_r * self.hiss_gain;

            // 3. Adaptive spectral roll-off / cutoff estimation (on clean mono sum)
            let mono_clean = 0.5 * (xl_clean + xr_clean);
            let e_ref = self.spec_ref_bp.process(mono_clean).abs();
            let e_mhi = self.spec_mid_hi_bp.process(mono_clean).abs();
            let e_top = self.spec_top_bp.process(mono_clean).abs();
            self.spec_ref_env = spec_c * self.spec_ref_env + (1.0 - spec_c) * e_ref;
            self.spec_mid_hi_env = spec_c * self.spec_mid_hi_env + (1.0 - spec_c) * e_mhi;
            self.spec_top_env = spec_c * self.spec_top_env + (1.0 - spec_c) * e_top;

            if self.spec_ref_env > 1.8e-3 {
                // High ratio => real HF content already exists => dial back synthetic SBR
                let ratio_mhi = (self.spec_mid_hi_env / (self.spec_ref_env + 1e-6)).clamp(0.0, 1.0);
                let ratio_top = (self.spec_top_env / (self.spec_ref_env + 1e-6)).clamp(0.0, 1.0);
                let target_lo_w = (1.0 - ratio_mhi * 1.45).clamp(0.15, 1.0);
                let target_hi_w = (1.0 - ratio_top * 1.55).clamp(0.25, 1.0);
                self.sbr_lo_weight = spec_ws * self.sbr_lo_weight + (1.0 - spec_ws) * target_lo_w;
                self.sbr_hi_weight = spec_ws * self.sbr_hi_weight + (1.0 - spec_ws) * target_hi_w;
            }

            // 4. Phase-coherent 3-band LR4 micro-dynamic transient expander
            let (b_lo_l_raw, b_mh_l) = self.left.xo_low.split(xl_clean);
            let (b_lo_r_raw, b_mh_r) = self.right.xo_low.split(xr_clean);
            let b_lo_l = self.left.low_phase_ap.process(b_lo_l_raw);
            let b_lo_r = self.right.low_phase_ap.process(b_lo_r_raw);
            let (b_mid_l, b_hi_l) = self.left.xo_high.split(b_mh_l);
            let (b_mid_r, b_hi_r) = self.right.xo_high.split(b_mh_r);

            let g_lo = self.exp_low.process_gain(b_lo_l, b_lo_r);
            let g_mid = self.exp_mid.process_gain(b_mid_l, b_mid_r);
            let g_hi = self.exp_high.process_gain(b_hi_l, b_hi_r);

            let mut yl = b_lo_l * g_lo + b_mid_l * g_mid + b_hi_l * g_hi;
            let mut yr = b_lo_r * g_lo + b_mid_r * g_mid + b_hi_r * g_hi;

            // 5. Broadcast tonal sculpting & sub-bass restoration
            yl = self
                .left
                .air_shelf
                .process(self.left.mud_dip.process(self.left.sub_warmth.process(
                    self.left.subsonic_hpf.process(yl),
                )));
            yr = self
                .right
                .air_shelf
                .process(self.right.mud_dip.process(self.right.sub_warmth.process(
                    self.right.subsonic_hpf.process(yr),
                )));

            // 6. M/S stereo hygiene: tighten sub-120 Hz bass & gate quiet >6 kHz side codec swirl
            let mid = 0.5 * (yl + yr);
            let side_raw = 0.5 * (yl - yr);
            let side_hp = self.side_low_hpf.process(side_raw);
            let side_tight = side_raw * (1.0 - sub_mono_blend) + side_hp * sub_mono_blend;
            let (side_lo, side_hi) = self.side_swirl_split.split(side_tight);
            let s_abs = side_hi.abs();
            let sc = if s_abs > self.side_swirl_env {
                hiss_atk
            } else {
                hiss_rel
            };
            self.side_swirl_env = sc * self.side_swirl_env + (1.0 - sc) * s_abs;
            let side_thresh = hiss_thresh * 0.85;
            let target_side_g = if self.side_swirl_env < side_thresh {
                let r = (self.side_swirl_env / side_thresh).clamp(0.0, 1.0);
                0.55 + 0.45 * (r * r)
            } else {
                1.0
            };
            self.side_swirl_gain =
                gain_smooth * self.side_swirl_gain + (1.0 - gain_smooth) * target_side_g;
            let side_clean = side_lo + side_hi * self.side_swirl_gain;

            yl = mid + side_clean;
            yr = mid - side_clean;

            // 7. True 4x polyphase oversampled dual-band SBR + 4x true-peak soft limiter
            let up_l = self.left.os4x.upsample(yl);
            let up_r = self.right.os4x.upsample(yr);
            let mut out_l4 = [0.0f64; 4];
            let mut out_r4 = [0.0f64; 4];

            let synth_lo_scale = harmonic_mix * self.hiss_gain * self.sbr_lo_weight * 0.72;
            let synth_hi_scale = harmonic_mix * self.hiss_gain * self.sbr_hi_weight * 1.15;

            for k in 0..4 {
                let sl = up_l[k];
                let sr = up_r[k];

                // Lower SBR driver (5.0–7.5 kHz -> 10.5–14.8 kHz)
                let drv_lo_l = self
                    .left
                    .sbr_lo_in_lp
                    .process(self.left.sbr_lo_in_hp.process(sl));
                let drv_lo_r = self
                    .right
                    .sbr_lo_in_lp
                    .process(self.right.sbr_lo_in_hp.process(sr));
                let pk_lo = drv_lo_l.abs().max(drv_lo_r.abs());
                let c_lo = if pk_lo > self.sbr_lo_env {
                    sbr_atk
                } else {
                    sbr_rel
                };
                self.sbr_lo_env = c_lo * self.sbr_lo_env + (1.0 - c_lo) * pk_lo;

                let raw_lo_l = Self::synthesize_harmonic(drv_lo_l, self.sbr_lo_env);
                let raw_lo_r = Self::synthesize_harmonic(drv_lo_r, self.sbr_lo_env);
                let dc_lo_l = raw_lo_l - self.left.sbr_lo_dc_x1 + dc_r * self.left.sbr_lo_dc_y1;
                self.left.sbr_lo_dc_x1 = raw_lo_l;
                self.left.sbr_lo_dc_y1 = dc_lo_l;
                let dc_lo_r = raw_lo_r - self.right.sbr_lo_dc_x1 + dc_r * self.right.sbr_lo_dc_y1;
                self.right.sbr_lo_dc_x1 = raw_lo_r;
                self.right.sbr_lo_dc_y1 = dc_lo_r;

                let air_lo_l = self
                    .left
                    .sbr_lo_out_lp
                    .process(self.left.sbr_lo_out_hp.process(dc_lo_l));
                let air_lo_r = self
                    .right
                    .sbr_lo_out_lp
                    .process(self.right.sbr_lo_out_hp.process(dc_lo_r));

                // Upper SBR driver (6.5–9.8 kHz -> 13.5–19.5 kHz)
                let drv_hi_l = self
                    .left
                    .sbr_hi_in_lp
                    .process(self.left.sbr_hi_in_hp.process(sl));
                let drv_hi_r = self
                    .right
                    .sbr_hi_in_lp
                    .process(self.right.sbr_hi_in_hp.process(sr));
                let pk_hi = drv_hi_l.abs().max(drv_hi_r.abs());
                let c_hi = if pk_hi > self.sbr_hi_env {
                    sbr_atk
                } else {
                    sbr_rel
                };
                self.sbr_hi_env = c_hi * self.sbr_hi_env + (1.0 - c_hi) * pk_hi;

                let raw_hi_l = Self::synthesize_harmonic(drv_hi_l, self.sbr_hi_env);
                let raw_hi_r = Self::synthesize_harmonic(drv_hi_r, self.sbr_hi_env);
                let dc_hi_l = raw_hi_l - self.left.sbr_hi_dc_x1 + dc_r * self.left.sbr_hi_dc_y1;
                self.left.sbr_hi_dc_x1 = raw_hi_l;
                self.left.sbr_hi_dc_y1 = dc_hi_l;
                let dc_hi_r = raw_hi_r - self.right.sbr_hi_dc_x1 + dc_r * self.right.sbr_hi_dc_y1;
                self.right.sbr_hi_dc_x1 = raw_hi_r;
                self.right.sbr_hi_dc_y1 = dc_hi_r;

                let air_hi_l = self
                    .left
                    .sbr_hi_out_lp
                    .process(self.left.sbr_hi_out_hp.process(dc_hi_l));
                let air_hi_r = self
                    .right
                    .sbr_hi_out_lp
                    .process(self.right.sbr_hi_out_hp.process(dc_hi_r));

                let mut air_l = air_lo_l * synth_lo_scale + air_hi_l * synth_hi_scale;
                let mut air_r = air_lo_r * synth_lo_scale + air_hi_r * synth_hi_scale;

                // Gentle natural stereo air spread on synthesized top-octave air only
                if air_stereo_width > 0.0 {
                    let am = 0.5 * (air_l + air_r);
                    let as_ = 0.5 * (air_l - air_r) * (1.0 + air_stereo_width);
                    air_l = am + as_;
                    air_r = am - as_;
                }

                // 4x True-Peak safe soft ceiling limiter
                out_l4[k] = Self::soft_guard(sl + air_l);
                out_r4[k] = Self::soft_guard(sr + air_r);
            }

            left[i] = self.left.os4x.downsample(out_l4);
            right[i] = self.right.os4x.downsample(out_r4);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dft_mag(buf: &[f64], fs: f64, freq: f64) -> f64 {
        let len = buf.len() as f64;
        let mut re = 0.0;
        let mut im = 0.0;
        for (i, &v) in buf.iter().enumerate() {
            let ph = 2.0 * PI * freq * i as f64 / fs;
            re += v * ph.cos();
            im -= v * ph.sin();
        }
        (re * re + im * im).sqrt() * 2.0 / len
    }

    #[test]
    fn test_radio_enhancer_off_is_bit_exact_bypass() {
        let mut enh = RadioEnhancer::new(48_000.0, RadioEnhancerMode::Off);
        let orig_l: Vec<f64> = (0..512).map(|i| (i as f64 * 0.1).sin() * 0.5).collect();
        let orig_r: Vec<f64> = (0..512).map(|i| (i as f64 * 0.13).cos() * 0.4).collect();
        let mut l = orig_l.clone();
        let mut r = orig_r.clone();
        enh.process_in_place(&mut l, &mut r);
        assert_eq!(l, orig_l);
        assert_eq!(r, orig_r);
    }

    #[test]
    fn test_radio_enhancer_synthesizes_hf_harmonics_above_12khz() {
        // Feed a pure 7.5 kHz tone (simulating band-limited FM/radio); 2nd harmonic = 15 kHz
        let fs = 48_000.0;
        let n = 16_384usize;
        let mut l: Vec<f64> = (0..n)
            .map(|i| 0.35 * (2.0 * PI * 7_500.0 * i as f64 / fs).sin())
            .collect();
        let mut r = l.clone();

        let mut enh = RadioEnhancer::new(fs, RadioEnhancerMode::Medium);
        enh.process_in_place(&mut l, &mut r);

        let mag_15k = dft_mag(&l[n / 2..], fs, 15_000.0);
        assert!(
            mag_15k > 0.005,
            "Expected reconstructed 15 kHz 2nd harmonic energy, got mag_15k={:.6}",
            mag_15k
        );
        assert!(l.iter().all(|v| v.is_finite() && v.abs() <= 0.99));
    }

    #[test]
    fn test_radio_enhancer_4x_sbr_eliminates_aliasing() {
        // Feed a 9.0 kHz tone at 44.1 kHz.
        // Without 4x oversampling, 3rd harmonic (27 kHz) aliases straight to 44.1 - 27 = 17.1 kHz
        // and 5th harmonic (45 kHz) aliases straight to 0.9 kHz.
        let fs = 44_100.0;
        let n = 16_384usize;
        let mut l: Vec<f64> = (0..n)
            .map(|i| 0.35 * (2.0 * PI * 9_000.0 * i as f64 / fs).sin())
            .collect();
        let mut r = l.clone();

        let mut enh = RadioEnhancer::new(fs, RadioEnhancerMode::Strong);
        enh.process_in_place(&mut l, &mut r);

        let steady = &l[n / 2..];
        let mag_18k = dft_mag(steady, fs, 18_000.0); // true 2nd harmonic (desired!)
        let alias_17_1k = dft_mag(steady, fs, 17_100.0); // folded 3rd harmonic (must be ~0)
        let alias_900 = dft_mag(steady, fs, 900.0); // folded 5th harmonic (must be ~0)

        assert!(
            mag_18k > 0.004,
            "Expected true 18 kHz 2nd harmonic, got {:.6}",
            mag_18k
        );
        assert!(
            alias_17_1k < 1e-4,
            "Expected 17.1 kHz alias < -80 dB, got {:.6}",
            alias_17_1k
        );
        assert!(
            alias_900 < 1e-4,
            "Expected 900 Hz alias < -80 dB, got {:.6}",
            alias_900
        );
    }

    #[test]
    fn test_radio_enhancer_lr4_crossover_is_flat() {
        let fs = 48_000.0;
        let mut split = Lr4Split::new(fs, 7_500.0);
        let n = 8192usize;
        let freq = 7_500.0;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let x = (2.0 * PI * freq * i as f64 / fs).sin();
            let (lo, hi) = split.split(x);
            out.push(lo + hi);
        }
        let mag = dft_mag(&out[n / 2..], fs, freq);
        assert!(
            (mag - 1.0).abs() < 1e-3,
            "LR4 sum at crossover should be 1.000 (0 dB), got {:.6}",
            mag
        );
    }

    #[test]
    fn test_radio_enhancer_suppresses_19khz_fm_pilot() {
        let fs = 48_000.0;
        let n = 8192usize;
        let mut l: Vec<f64> = (0..n)
            .map(|i| 0.25 * (2.0 * PI * 19_000.0 * i as f64 / fs).sin())
            .collect();
        let mut r = l.clone();

        let mut enh = RadioEnhancer::new(fs, RadioEnhancerMode::Medium);
        enh.process_in_place(&mut l, &mut r);

        let rms_out: f64 =
            (l[n / 2..].iter().map(|v| v * v).sum::<f64>() / (n / 2) as f64).sqrt();
        let rms_in: f64 = 0.25 / std::f64::consts::SQRT_2;
        assert!(
            rms_out < rms_in * 0.15,
            "Expected 19 kHz FM pilot to be strongly attenuated: in={:.4}, out={:.4}",
            rms_in,
            rms_out
        );
    }

    #[test]
    fn test_radio_enhancer_keeps_silence_clean() {
        let mut enh = RadioEnhancer::new(44_100.0, RadioEnhancerMode::Strong);
        let mut l = vec![0.0; 2048];
        let mut r = vec![0.0; 2048];
        enh.process_in_place(&mut l, &mut r);
        assert!(l.iter().all(|&v| v == 0.0));
        assert!(r.iter().all(|&v| v == 0.0));
    }
}
