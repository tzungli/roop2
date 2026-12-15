//! Radio / Lo-Fi Audio Enhancer (`RadioEnhancer`)
//!
//! Stateful, zero-allocation stereo DSP enhancer designed to restore CD-like air,
//! clarity, and micro-dynamics to band-limited or heavily compressed broadcast sources
//! (FM radio, 48–128 kbps internet radio streams, external audio capture):
//!
//! 1. **19 kHz FM Pilot Notch** (when `fs >= 44.1 kHz`, Q=22): suppresses residual FM stereo pilot tone.
//! 2. **Adaptive High-Band De-Hiss Gate**: attenuates >7.5 kHz noise floor during quiet passages so
//!    harmonic synthesis never amplifies broadcast static.
//! 3. **Psychoacoustic Harmonic Bandwidth Extension (SBR / Exciter)**: extracts 5–11.5 kHz musical
//!    content, generates warm 2nd + 3rd harmonics, high-passes above 11.5 kHz (with anti-alias cap),
//!    and blends smoothly to reconstruct 12–20 kHz air and cymbal sheen.
//! 4. **Stereo-Linked Micro-Dynamic Transient Expander**: uses dual-speed envelopes (fast vs. slow)
//!    to gently restore percussion and vocal articulation crushed by broadcast loudness processors.
//! 5. **Broadcast Mud Cleanup & Gentle Air Shelf**: subtle 250 Hz de-mudding dip + 10.5 kHz shelf
//!    with C1 soft-knee ceiling guard.

use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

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
        let alpha = (sin_w0 * 0.5) * ((a + 1.0 / a) * (1.0 / slope.max(0.1) - 1.0) + 2.0).max(0.0).sqrt();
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

#[derive(Debug, Clone)]
struct ChannelState {
    pilot_notch: Biquad,
    hiss_hpf: Biquad,
    exc_in_hpf: Biquad,
    exc_in_lpf: Biquad,
    exc_out_hpf: Biquad,
    exc_out_lpf: Biquad,
    mud_dip: Biquad,
    air_shelf: Biquad,
    dc_x1: f64,
    dc_y1: f64,
}

impl ChannelState {
    fn new(fs: f64, mud_db: f64, shelf_db: f64) -> Self {
        let nyq = fs * 0.5;
        let pilot_notch = if fs >= 42_000.0 {
            Biquad::notch(fs, 19_000.0, 22.0)
        } else {
            Biquad::bypass()
        };
        let exc_in_hi = (11_500.0f64).min(nyq * 0.85);
        let exc_out_lo = (11_500.0f64).min(nyq * 0.80);
        let exc_out_hi = (19_500.0f64).min(nyq * 0.92);
        Self {
            pilot_notch,
            hiss_hpf: Biquad::highpass(fs, (7_500.0f64).min(nyq * 0.75), 0.7071),
            exc_in_hpf: Biquad::highpass(fs, (5_000.0f64).min(nyq * 0.55), 0.7071),
            exc_in_lpf: Biquad::lowpass(fs, exc_in_hi, 0.7071),
            exc_out_hpf: Biquad::highpass(fs, exc_out_lo, 0.7071),
            exc_out_lpf: Biquad::lowpass(fs, exc_out_hi, 0.7071),
            mud_dip: Biquad::peaking(fs, 250.0, 0.9, mud_db),
            air_shelf: Biquad::high_shelf(fs, (10_500.0f64).min(nyq * 0.78), 0.7, shelf_db),
            dc_x1: 0.0,
            dc_y1: 0.0,
        }
    }

    fn reset(&mut self) {
        self.pilot_notch.reset();
        self.hiss_hpf.reset();
        self.exc_in_hpf.reset();
        self.exc_in_lpf.reset();
        self.exc_out_hpf.reset();
        self.exc_out_lpf.reset();
        self.mud_dip.reset();
        self.air_shelf.reset();
        self.dc_x1 = 0.0;
        self.dc_y1 = 0.0;
    }
}

/// Stateful stereo Radio / Lo-Fi Audio Enhancer.
#[derive(Debug, Clone)]
pub struct RadioEnhancer {
    mode: RadioEnhancerMode,
    left: ChannelState,
    right: ChannelState,
    // Mode-tuned parameters
    harmonic_mix: f64,
    hiss_thresh: f64,
    hiss_max_atten: f64,
    transient_max_boost: f64,
    // Envelope follower coefficients
    hiss_atk: f64,
    hiss_rel: f64,
    fast_atk: f64,
    fast_rel: f64,
    slow_atk: f64,
    slow_rel: f64,
    gain_smooth: f64,
    // Stereo-linked envelope states
    hiss_env: f64,
    hiss_gain: f64,
    fast_env: f64,
    slow_env: f64,
    dyn_gain: f64,
    dc_r: f64,
}

impl RadioEnhancer {
    pub fn new(sample_rate: f64, mode: RadioEnhancerMode) -> Self {
        let fs = sample_rate.max(8_000.0);
        let (harmonic_mix, hiss_thresh_db, hiss_atten_db, transient_boost_db, mud_db, shelf_db) =
            match mode {
                RadioEnhancerMode::Off => (0.0, -60.0, 0.0, 0.0, 0.0, 0.0),
                RadioEnhancerMode::Light => (0.14, -46.0, -4.5, 1.2, -0.7, 0.8),
                RadioEnhancerMode::Medium => (0.24, -43.0, -6.0, 2.2, -1.2, 1.5),
                RadioEnhancerMode::Strong => (0.36, -40.0, -7.5, 3.2, -1.8, 2.2),
            };

        let coeff = |ms: f64| -> f64 { (-1.0 / ((ms * 0.001) * fs).max(1.0)).exp() };

        Self {
            mode,
            left: ChannelState::new(fs, mud_db, shelf_db),
            right: ChannelState::new(fs, mud_db, shelf_db),
            harmonic_mix,
            hiss_thresh: 10.0f64.powf(hiss_thresh_db / 20.0),
            hiss_max_atten: 10.0f64.powf(hiss_atten_db / 20.0),
            transient_max_boost: 10.0f64.powf(transient_boost_db / 20.0),
            hiss_atk: coeff(3.0),
            hiss_rel: coeff(60.0),
            fast_atk: coeff(1.5),
            fast_rel: coeff(18.0),
            slow_atk: coeff(35.0),
            slow_rel: coeff(140.0),
            gain_smooth: coeff(4.0),
            hiss_env: 0.0,
            hiss_gain: 1.0,
            fast_env: 0.0,
            slow_env: 0.0,
            dyn_gain: 1.0,
            dc_r: (1.0 - (2.0 * PI * 30.0 / fs)).clamp(0.95, 0.9995),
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
        self.fast_env = 0.0;
        self.slow_env = 0.0;
        self.dyn_gain = 1.0;
    }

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
        let transient_max_boost = self.transient_max_boost;
        let hiss_atk = self.hiss_atk;
        let hiss_rel = self.hiss_rel;
        let fast_atk = self.fast_atk;
        let fast_rel = self.fast_rel;
        let slow_atk = self.slow_atk;
        let slow_rel = self.slow_rel;
        let gain_smooth = self.gain_smooth;
        let dc_r = self.dc_r;

        for i in 0..n {
            // 1. 19 kHz FM pilot suppression
            let xl = self.left.pilot_notch.process(left[i]);
            let xr = self.right.pilot_notch.process(right[i]);

            // 2. Adaptive High-Band De-Hiss (> 7.5 kHz)
            let hl = self.left.hiss_hpf.process(xl);
            let hr = self.right.hiss_hpf.process(xr);
            let hi_peak = hl.abs().max(hr.abs());
            let hc = if hi_peak > self.hiss_env { hiss_atk } else { hiss_rel };
            self.hiss_env = hc * self.hiss_env + (1.0 - hc) * hi_peak;

            let target_hiss_g = if self.hiss_env < hiss_thresh {
                let ratio = (self.hiss_env / hiss_thresh).clamp(0.0, 1.0);
                // Smooth quadratic curve from hiss_max_atten (at silence) up to 1.0 (at threshold)
                hiss_max_atten + (1.0 - hiss_max_atten) * (ratio * ratio)
            } else {
                1.0
            };
            self.hiss_gain = gain_smooth * self.hiss_gain + (1.0 - gain_smooth) * target_hiss_g;

            // Attenuate only the >7.5 kHz noise band while preserving full low/mid signal
            let xl_clean = (xl - hl) + hl * self.hiss_gain;
            let xr_clean = (xr - hr) + hr * self.hiss_gain;

            // 3. Psychoacoustic Harmonic Bandwidth Extension (5-11.5 kHz -> 11.5-19.5 kHz)
            let mid_hi_l = self.left.exc_in_lpf.process(self.left.exc_in_hpf.process(xl_clean));
            let mid_hi_r = self.right.exc_in_lpf.process(self.right.exc_in_hpf.process(xr_clean));

            // Normalize drive gently so quiet passages still get air while loud cymbals stay smooth
            let drive_l = (mid_hi_l * 2.5).clamp(-1.0, 1.0);
            let drive_r = (mid_hi_r * 2.5).clamp(-1.0, 1.0);

            // Asymmetric 2nd + 3rd harmonic synthesis
            let raw_harm_l = (drive_l * drive_l) * 0.65 + ((2.2 * drive_l).tanh() - drive_l) * 0.35;
            let raw_harm_r = (drive_r * drive_r) * 0.65 + ((2.2 * drive_r).tanh() - drive_r) * 0.35;

            // Remove DC offset introduced by x^2 even-harmonic rectification
            let dc_l = raw_harm_l - self.left.dc_x1 + dc_r * self.left.dc_y1;
            self.left.dc_x1 = raw_harm_l;
            self.left.dc_y1 = dc_l;
            let dc_r_out = raw_harm_r - self.right.dc_x1 + dc_r * self.right.dc_y1;
            self.right.dc_x1 = raw_harm_r;
            self.right.dc_y1 = dc_r_out;

            let air_l = self.left.exc_out_lpf.process(self.left.exc_out_hpf.process(dc_l));
            let air_r = self.right.exc_out_lpf.process(self.right.exc_out_hpf.process(dc_r_out));

            // Gate synthesized air by hiss_gain so silence/static stays pitch-black
            let synth_scale = harmonic_mix * self.hiss_gain;
            let mut yl = xl_clean + air_l * synth_scale;
            let mut yr = xr_clean + air_r * synth_scale;

            // 4. Stereo-Linked Micro-Dynamic Transient Expander
            let stereo_abs = yl.abs().max(yr.abs());
            let fc = if stereo_abs > self.fast_env { fast_atk } else { fast_rel };
            let sc = if stereo_abs > self.slow_env { slow_atk } else { slow_rel };
            self.fast_env = fc * self.fast_env + (1.0 - fc) * stereo_abs;
            self.slow_env = sc * self.slow_env + (1.0 - sc) * stereo_abs;

            let target_dyn_g = if self.fast_env > self.slow_env + 1e-4 && self.slow_env > 1e-4 {
                let ratio = (self.fast_env / (self.slow_env + 1e-6) - 1.0).clamp(0.0, 1.5);
                1.0 + (transient_max_boost - 1.0) * (ratio / 1.5)
            } else {
                1.0
            };
            self.dyn_gain = gain_smooth * self.dyn_gain + (1.0 - gain_smooth) * target_dyn_g;
            yl *= self.dyn_gain;
            yr *= self.dyn_gain;

            // 5. Broadcast 250 Hz mud cleanup + gentle 10.5 kHz air shelf + soft ceiling guard
            yl = self.left.air_shelf.process(self.left.mud_dip.process(yl));
            yr = self.right.air_shelf.process(self.right.mud_dip.process(yr));

            left[i] = Self::soft_guard(yl);
            right[i] = Self::soft_guard(yr);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let n = 8192usize;
        let mut l: Vec<f64> = (0..n)
            .map(|i| 0.35 * (2.0 * PI * 7_500.0 * i as f64 / fs).sin())
            .collect();
        let mut r = l.clone();

        let mut enh = RadioEnhancer::new(fs, RadioEnhancerMode::Medium);
        enh.process_in_place(&mut l, &mut r);

        // Measure 15 kHz (2nd harmonic) DFT magnitude in the steady-state second half
        let start = n / 2;
        let len = (n - start) as f64;
        let mut re = 0.0;
        let mut im = 0.0;
        for i in start..n {
            let ph = 2.0 * PI * 15_000.0 * i as f64 / fs;
            re += l[i] * ph.cos();
            im -= l[i] * ph.sin();
        }
        let mag_15k = (re * re + im * im).sqrt() * 2.0 / len;
        assert!(
            mag_15k > 0.005,
            "Expected reconstructed 15 kHz 2nd harmonic energy, got mag_15k={:.6}",
            mag_15k
        );
        // Ensure output stays cleanly bounded and finite
        assert!(l.iter().all(|v| v.is_finite() && v.abs() <= 0.99));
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

        let rms_out: f64 = (l[n / 2..].iter().map(|v| v * v).sum::<f64>() / (n / 2) as f64).sqrt();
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
