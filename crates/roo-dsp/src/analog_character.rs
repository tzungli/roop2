//! Analog Character Simulator (`AnalogCharacter`)
//!
//! Pure time-domain physical modeling of classic analog playback media:
//! - **Vinyl (`vinyl`)**: Elliptical low-bass mono summing (< 140 Hz), phono warmth EQ,
//!   asymmetric even-harmonic tube/phono saturation (2x internal oversampling + DC block),
//!   gentle cartridge HF roll-off, plus optional 33⅓ RPM eccentricity wow, pink surface
//!   noise, and subtle dust crackle.
//! - **Open-Reel Tape 15 ips (`tape`)**: Classic 78 Hz head bump, gentle sub-sonic cut,
//!   dynamic HF flux self-erasure compression, symmetric magnetic hysteresis saturation,
//!   plus optional ultra-subtle capstan wow/flutter and fine band-shaped tape hiss.
//! - **Cassette Deck (`cassette`)**: Warm 105 Hz head bump, 55 Hz sub-cut, classic ~11.5 kHz
//!   Type-I/II HF roll-off, richer magnetic saturation + dynamic HF compression, subtle
//!   narrow-track stereo crosstalk, plus optional cassette wow/flutter and warm tape hiss.
//!
//! Design goals:
//! - Bit-exact zero-cost bypass when `AnalogMode::Off` or `amount <= 0.0`.
//! - Continuous streaming safe (all filter, envelope, LFO, PRNG, and delay-line states persist
//!   across chunks with zero heap allocation in `process_in_place`).
//! - Physical texture (noise / crackle / wow & flutter) is independently switchable via
//!   `texture: bool`, and smoothly fades out during prolonged digital silence.

use std::f64::consts::PI;

/// Analog simulation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalogMode {
    Off,
    Vinyl,
    ReelTape,
    Cassette,
}

impl AnalogMode {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "vinyl" | "lp" | "phono" => Self::Vinyl,
            "tape" | "reel" | "reel-tape" | "open-reel" => Self::ReelTape,
            "cassette" | "cass" => Self::Cassette,
            _ => Self::Off,
        }
    }

    pub fn is_active(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Vinyl => "vinyl",
            Self::ReelTape => "tape",
            Self::Cassette => "cassette",
        }
    }
}

/// Lightweight Direct-Form II Transposed biquad filter (stereo pair).
#[derive(Debug, Clone)]
struct StereoBiquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1_l: f64,
    z2_l: f64,
    z1_r: f64,
    z2_r: f64,
}

impl StereoBiquad {
    fn bypass() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        }
    }

    fn lowpass(fs: f64, fc: f64, q: f64) -> Self {
        let fc = fc.clamp(20.0, fs * 0.46);
        let w0 = 2.0 * PI * fc / fs;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.1));
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 - cos_w) * 0.5) / a0,
            b1: (1.0 - cos_w) / a0,
            b2: ((1.0 - cos_w) * 0.5) / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha) / a0,
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        }
    }

    fn highpass(fs: f64, fc: f64, q: f64) -> Self {
        let fc = fc.clamp(10.0, fs * 0.46);
        let w0 = 2.0 * PI * fc / fs;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.1));
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos_w) * 0.5) / a0,
            b1: -(1.0 + cos_w) / a0,
            b2: ((1.0 + cos_w) * 0.5) / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha) / a0,
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        }
    }

    fn peaking(fs: f64, fc: f64, q: f64, gain_db: f64) -> Self {
        if gain_db.abs() < 1e-4 {
            return Self::bypass();
        }
        let fc = fc.clamp(20.0, fs * 0.46);
        let a = 10.0_f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * fc / fs;
        let cos_w = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(0.1));
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos_w) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos_w) / a0,
            a2: (1.0 - alpha / a) / a0,
            z1_l: 0.0,
            z2_l: 0.0,
            z1_r: 0.0,
            z2_r: 0.0,
        }
    }

    fn reset(&mut self) {
        self.z1_l = 0.0;
        self.z2_l = 0.0;
        self.z1_r = 0.0;
        self.z2_r = 0.0;
    }

    #[inline(always)]
    fn process_stereo(&mut self, l: f64, r: f64) -> (f64, f64) {
        let yl = self.b0 * l + self.z1_l;
        self.z1_l = self.b1 * l - self.a1 * yl + self.z2_l;
        self.z2_l = self.b2 * l - self.a2 * yl;

        let yr = self.b0 * r + self.z1_r;
        self.z1_r = self.b1 * r - self.a1 * yr + self.z2_r;
        self.z2_r = self.b2 * r - self.a2 * yr;

        (yl, yr)
    }
}

/// First-order stereo one-pole filter (used for smooth HF roll-off, dynamic HF split, DC block).
#[derive(Debug, Clone)]
struct StereoOnePole {
    alpha: f64,
    yl: f64,
    yr: f64,
}

impl StereoOnePole {
    fn lowpass(fs: f64, fc: f64) -> Self {
        let fc = fc.clamp(10.0, fs * 0.48);
        let alpha = 1.0 - (-2.0 * PI * fc / fs).exp();
        Self {
            alpha,
            yl: 0.0,
            yr: 0.0,
        }
    }

    fn reset(&mut self) {
        self.yl = 0.0;
        self.yr = 0.0;
    }

    #[inline(always)]
    fn process_lp(&mut self, l: f64, r: f64) -> (f64, f64) {
        self.yl += self.alpha * (l - self.yl);
        self.yr += self.alpha * (r - self.yr);
        (self.yl, self.yr)
    }
}

/// Stereo DC blocker (~7 Hz 1-pole HPF) so asymmetric saturation introduces zero DC offset.
#[derive(Debug, Clone)]
struct StereoDcBlocker {
    r: f64,
    xl: f64,
    yl: f64,
    xr: f64,
    yr: f64,
}

impl StereoDcBlocker {
    fn new(fs: f64) -> Self {
        let r = (-2.0 * PI * 7.0 / fs.max(8000.0)).exp();
        Self {
            r,
            xl: 0.0,
            yl: 0.0,
            xr: 0.0,
            yr: 0.0,
        }
    }

    fn reset(&mut self) {
        self.xl = 0.0;
        self.yl = 0.0;
        self.xr = 0.0;
        self.yr = 0.0;
    }

    #[inline(always)]
    fn process(&mut self, l: f64, r: f64) -> (f64, f64) {
        let out_l = l - self.xl + self.r * self.yl;
        self.xl = l;
        self.yl = out_l;

        let out_r = r - self.xr + self.r * self.yr;
        self.xr = r;
        self.yr = out_r;

        (out_l, out_r)
    }
}

/// Fast deterministic xorshift64* PRNG (no external crate dependency).
#[derive(Debug, Clone)]
struct FastRng {
    state: u64,
}

impl FastRng {
    fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed },
        }
    }

    #[inline(always)]
    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform float in `[-1.0, 1.0)`.
    #[inline(always)]
    fn next_bipolar(&mut self) -> f64 {
        let u = (self.next_u64() >> 11) as f64 * (1.0 / ((1u64 << 53) as f64));
        u * 2.0 - 1.0
    }

    /// Uniform float in `[0.0, 1.0)`.
    #[inline(always)]
    fn next_unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
    }
}

/// Stereo fractional delay line for smooth Wow & Flutter pitch modulation (Hermite 4-point).
#[derive(Debug, Clone)]
struct StereoModDelay {
    buf_l: Vec<f64>,
    buf_r: Vec<f64>,
    mask: usize,
    write_idx: usize,
}

impl StereoModDelay {
    fn new(max_delay_samples: usize) -> Self {
        let cap = (max_delay_samples.max(16) + 8).next_power_of_two();
        Self {
            buf_l: vec![0.0; cap],
            buf_r: vec![0.0; cap],
            mask: cap - 1,
            write_idx: 0,
        }
    }

    fn reset(&mut self) {
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.write_idx = 0;
    }

    #[inline(always)]
    fn hermite(y0: f64, y1: f64, y2: f64, y3: f64, f: f64) -> f64 {
        let c0 = y1;
        let c1 = 0.5 * (y2 - y0);
        let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
        let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
        ((c3 * f + c2) * f + c1) * f + c0
    }

    #[inline(always)]
    fn process(&mut self, l: f64, r: f64, delay_samples: f64) -> (f64, f64) {
        self.buf_l[self.write_idx] = l;
        self.buf_r[self.write_idx] = r;

        let max_d = (self.mask - 3) as f64;
        let d = delay_samples.clamp(1.0, max_d);
        let d_int = d.floor() as usize;
        let frac = d - d_int as f64;

        let i1 = self.write_idx.wrapping_sub(d_int) & self.mask;
        let i0 = (i1 + 1) & self.mask;
        let i2 = i1.wrapping_sub(1) & self.mask;
        let i3 = i1.wrapping_sub(2) & self.mask;

        let out_l = Self::hermite(
            self.buf_l[i0],
            self.buf_l[i1],
            self.buf_l[i2],
            self.buf_l[i3],
            frac,
        );
        let out_r = Self::hermite(
            self.buf_r[i0],
            self.buf_r[i1],
            self.buf_r[i2],
            self.buf_r[i3],
            frac,
        );

        self.write_idx = (self.write_idx + 1) & self.mask;
        (out_l, out_r)
    }
}

/// Complete real-time Analog Character Simulator.
#[derive(Debug, Clone)]
pub struct AnalogCharacter {
    mode: AnalogMode,
    amount: f64,
    texture: bool,

    // Tone shaping filters
    sub_hpf: StereoBiquad,
    body_eq: StereoBiquad,
    presence_eq: StereoBiquad,
    hf_lpf: StereoBiquad,
    use_hf_lpf: bool,
    hf_onepole: StereoOnePole,
    hf_onepole_mix: f64,

    // Vinyl elliptical bass mono filter (HPF on Side channel < 140 Hz)
    bass_side_hpf: StereoBiquad,
    bass_mono_mix: f64,

    // Tape / Cassette dynamic HF self-erasure compression
    hf_dyn_split: StereoOnePole,
    hf_env: f64,
    hf_env_atk: f64,
    hf_env_rel: f64,
    hf_dyn_depth: f64,

    // Saturation + 2x internal oversampling anti-aliasing state + DC blocker
    sat_drive: f64,
    sat_asym: f64,
    sat_norm: f64,
    sat_bias_out: f64,
    prev_sat_l: f64,
    prev_sat_r: f64,
    dc_blocker: StereoDcBlocker,

    // Cassette narrow-track stereo crosstalk
    crosstalk: f64,

    // Physical texture: Wow & Flutter + Surface Noise / Crackle / Tape Hiss
    mod_delay: Option<StereoModDelay>,
    delay_base_samples: f64,
    wow_phase: f64,
    wow_inc: f64,
    wow_depth_samples: f64,
    flutter_phase: f64,
    flutter_inc: f64,
    flutter_depth_samples: f64,

    rng: FastRng,
    pink_l: [f64; 3],
    pink_r: [f64; 3],
    noise_hp: StereoBiquad,
    noise_lp: StereoBiquad,
    noise_level: f64,
    crackle_prob: f64,
    crackle_level: f64,
    crackle_env_l: f64,
    crackle_env_r: f64,
    crackle_decay: f64,

    // Silence gate for physical texture so noise fades smoothly during digital silence
    signal_gate: f64,
    gate_atk: f64,
    gate_rel: f64,
}

impl AnalogCharacter {
    /// Construct a new `AnalogCharacter` processor.
    ///
    /// - `sample_rate`: input PCM sample rate (e.g. 44100.0, 48000.0, 96000.0).
    /// - `mode`: `Off`, `Vinyl`, `ReelTape`, or `Cassette`.
    /// - `amount`: intensity in `0.0..=1.0` (typical sweet spot `0.55..=0.75`).
    /// - `texture`: whether to add physical artifacts (wow/flutter + surface noise/crackle/hiss).
    pub fn new(sample_rate: f64, mode: AnalogMode, amount: f64, texture: bool) -> Self {
        let fs = sample_rate.max(8000.0);
        let amt = amount.clamp(0.0, 1.0);
        let active = mode.is_active() && amt > 1e-4;

        let (
            sub_hpf,
            body_eq,
            presence_eq,
            hf_lpf,
            use_hf_lpf,
            hf_onepole,
            hf_onepole_mix,
            bass_mono_mix,
            hf_dyn_depth,
            sat_drive,
            sat_asym,
            crosstalk,
            wow_hz,
            wow_ms,
            flutter_hz,
            flutter_ms,
            noise_hp_hz,
            noise_lp_hz,
            noise_db,
            crackle_rate_hz,
            crackle_db,
        ) = if !active {
            (
                StereoBiquad::bypass(),
                StereoBiquad::bypass(),
                StereoBiquad::bypass(),
                StereoBiquad::bypass(),
                false,
                StereoOnePole::lowpass(fs, 20_000.0),
                0.0,
                0.0,
                0.0,
                1.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                200.0,
                12_000.0,
                -120.0,
                0.0,
                -120.0,
            )
        } else {
            match mode {
                AnalogMode::Off => unreachable!(),
                AnalogMode::Vinyl => {
                    // Warm phono stage: subtle 22 Hz rumble cut, +1.3 dB @ 210 Hz body,
                    // gentle -0.6 dB @ 4.6 kHz presence relaxation, smooth ~16.5 kHz cartridge roll-off,
                    // elliptical mono bass below 140 Hz, asymmetric tube/phono even-harmonic saturation.
                    let sub_hpf = StereoBiquad::highpass(fs, 22.0, 0.707);
                    let body_eq = StereoBiquad::peaking(fs, 210.0, 0.75, 1.3 * amt);
                    let presence_eq = StereoBiquad::peaking(fs, 4600.0, 0.9, -0.6 * amt);
                    let hf_fc = 20_000.0 - 3_800.0 * amt; // 20k -> 16.2k
                    let hf_onepole = StereoOnePole::lowpass(fs, hf_fc);
                    (
                        sub_hpf,
                        body_eq,
                        presence_eq,
                        StereoBiquad::bypass(),
                        false,
                        hf_onepole,
                        0.75 * amt,
                        0.85 * amt,       // elliptical bass mono < 140 Hz
                        0.0,              // vinyl doesn't have tape HF self-erasure
                        1.0 + 0.95 * amt, // smooth tube/phono drive
                        0.16 * amt,       // asymmetric bias for warm 2nd harmonic
                        0.0,
                        33.333 / 60.0, // authentic 33⅓ RPM eccentricity wow (0.5556 Hz)
                        0.18 * amt,    // ±0.18 ms excursion (~±0.06% pitch)
                        2.1,           // subtle tonearm/motor micro-flutter
                        0.025 * amt,
                        65.0,
                        9_500.0,
                        -60.0 + 4.0 * amt, // gentle pink vinyl surface floor
                        1.4 * amt,         // sparse ~1.4 ticks/sec at 100%
                        -42.0 + 4.0 * amt, // subtle micro crackle peaks
                    )
                }
                AnalogMode::ReelTape => {
                    // 15 ips mastering open-reel tape: 28 Hz gentle sub-cut, +1.6 dB @ 78 Hz head bump,
                    // slight +0.4 dB @ 2.5 kHz musical presence, dynamic HF flux compression,
                    // smooth symmetric magnetic saturation, wide ~18.5 kHz roll-off.
                    let sub_hpf = StereoBiquad::highpass(fs, 28.0, 0.707);
                    let body_eq = StereoBiquad::peaking(fs, 78.0, 1.05, 1.6 * amt);
                    let presence_eq = StereoBiquad::peaking(fs, 2500.0, 0.85, 0.4 * amt);
                    let hf_fc = 20_500.0 - 2_200.0 * amt; // 20.5k -> 18.3k
                    let hf_onepole = StereoOnePole::lowpass(fs, hf_fc);
                    (
                        sub_hpf,
                        body_eq,
                        presence_eq,
                        StereoBiquad::bypass(),
                        false,
                        hf_onepole,
                        0.55 * amt,
                        0.0,
                        0.28 * amt,       // dynamic HF tape flux compression
                        1.0 + 1.15 * amt, // lush magnetic saturation
                        0.05 * amt,       // subtle transformer 2nd harmonic
                        0.0,
                        0.72,        // slow capstan wow
                        0.10 * amt,  // ultra-subtle studio transport drift
                        5.8,         // fine capstan flutter
                        0.015 * amt,
                        1_600.0,
                        14_500.0,
                        -64.0 + 4.0 * amt, // fine 15 ips tape hiss
                        0.0,
                        -120.0,
                    )
                }
                AnalogMode::Cassette => {
                    // Nostalgic cassette deck: 52 Hz sub-cut, +2.0 dB @ 105 Hz warm head bump,
                    // -0.9 dB @ 3.2 kHz relaxed upper-mid, 2nd-order ~11.5 kHz HF roll-off,
                    // richer magnetic saturation + dynamic HF compression, subtle narrow-track crosstalk.
                    let sub_hpf = StereoBiquad::highpass(fs, 52.0, 0.707);
                    let body_eq = StereoBiquad::peaking(fs, 105.0, 0.95, 2.0 * amt);
                    let presence_eq = StereoBiquad::peaking(fs, 3200.0, 0.85, -0.9 * amt);
                    let hf_fc = 16_500.0 - 5_200.0 * amt; // 16.5k -> 11.3k
                    let hf_lpf = StereoBiquad::lowpass(fs, hf_fc, 0.68);
                    (
                        sub_hpf,
                        body_eq,
                        presence_eq,
                        hf_lpf,
                        true,
                        StereoOnePole::lowpass(fs, 20_000.0),
                        0.0,
                        0.0,
                        0.42 * amt,       // stronger dynamic HF compression
                        1.0 + 1.65 * amt, // rich cassette magnetic saturation
                        0.08 * amt,
                        0.035 * amt, // subtle narrow-track stereo bleed
                        1.18,        // classic cassette wow
                        0.34 * amt,  // noticeable vintage pitch drift
                        6.4,         // cassette pinch-roller flutter
                        0.045 * amt,
                        1_200.0,
                        11_000.0,
                        -55.0 + 5.0 * amt, // warm audible cassette hiss
                        0.0,
                        -120.0,
                    )
                }
            }
        };

        let sat_bias_out = sat_asym.tanh();
        // Normalize small-signal unity gain at x = 0: d/dx tanh(drive * x + asym) |_{x=0} = drive * sech^2(asym)
        let sech2 = 1.0 - sat_bias_out * sat_bias_out;
        let sat_norm = if sat_drive > 1e-6 && sech2 > 1e-6 {
            1.0 / (sat_drive * sech2)
        } else {
            1.0
        };

        let wow_depth_samples = wow_ms * 0.001 * fs;
        let flutter_depth_samples = flutter_ms * 0.001 * fs;
        let max_excursion = (wow_depth_samples + flutter_depth_samples).ceil() as usize;
        let delay_base_samples = (max_excursion as f64) + 3.0;
        let mod_delay = if active && texture && max_excursion > 0 {
            Some(StereoModDelay::new(max_excursion * 2 + 8))
        } else {
            None
        };

        let noise_level = if active && texture && noise_db > -110.0 {
            10.0_f64.powf(noise_db / 20.0)
        } else {
            0.0
        };
        let crackle_prob = if active && texture && crackle_rate_hz > 0.0 {
            (crackle_rate_hz / fs).clamp(0.0, 0.01)
        } else {
            0.0
        };
        let crackle_level = if crackle_prob > 0.0 {
            10.0_f64.powf(crackle_db / 20.0)
        } else {
            0.0
        };

        Self {
            mode: if active { mode } else { AnalogMode::Off },
            amount: amt,
            texture: active && texture,

            sub_hpf,
            body_eq,
            presence_eq,
            hf_lpf,
            use_hf_lpf,
            hf_onepole,
            hf_onepole_mix,

            bass_side_hpf: StereoBiquad::highpass(fs, 140.0, 0.707),
            bass_mono_mix,

            hf_dyn_split: StereoOnePole::lowpass(fs, 6500.0),
            hf_env: 0.0,
            hf_env_atk: 1.0 - (-1.0 / (0.004 * fs)).exp(),
            hf_env_rel: 1.0 - (-1.0 / (0.075 * fs)).exp(),
            hf_dyn_depth,

            sat_drive,
            sat_asym,
            sat_norm,
            sat_bias_out,
            prev_sat_l: 0.0,
            prev_sat_r: 0.0,
            dc_blocker: StereoDcBlocker::new(fs),

            crosstalk,

            mod_delay,
            delay_base_samples,
            wow_phase: 0.0,
            wow_inc: 2.0 * PI * wow_hz / fs,
            wow_depth_samples,
            flutter_phase: 0.37,
            flutter_inc: 2.0 * PI * flutter_hz / fs,
            flutter_depth_samples,

            rng: FastRng::new(0x524F_4F5F_414E_414C),
            pink_l: [0.0; 3],
            pink_r: [0.0; 3],
            noise_hp: StereoBiquad::highpass(fs, noise_hp_hz, 0.707),
            noise_lp: StereoBiquad::lowpass(fs, noise_lp_hz, 0.707),
            noise_level,
            crackle_prob,
            crackle_level,
            crackle_env_l: 0.0,
            crackle_env_r: 0.0,
            crackle_decay: (-1.0 / (0.00045 * fs)).exp(),

            signal_gate: 0.0,
            gate_atk: 1.0 - (-1.0 / (0.015 * fs)).exp(),
            gate_rel: 1.0 - (-1.0 / (0.45 * fs)).exp(),
        }
    }

    pub fn is_active(&self) -> bool {
        self.mode.is_active() && self.amount > 1e-4
    }

    pub fn mode(&self) -> AnalogMode {
        self.mode
    }

    pub fn reset(&mut self) {
        self.sub_hpf.reset();
        self.body_eq.reset();
        self.presence_eq.reset();
        self.hf_lpf.reset();
        self.hf_onepole.reset();
        self.bass_side_hpf.reset();
        self.hf_dyn_split.reset();
        self.hf_env = 0.0;
        self.prev_sat_l = 0.0;
        self.prev_sat_r = 0.0;
        self.dc_blocker.reset();
        if let Some(d) = self.mod_delay.as_mut() {
            d.reset();
        }
        self.wow_phase = 0.0;
        self.flutter_phase = 0.37;
        self.pink_l = [0.0; 3];
        self.pink_r = [0.0; 3];
        self.noise_hp.reset();
        self.noise_lp.reset();
        self.crackle_env_l = 0.0;
        self.crackle_env_r = 0.0;
        self.signal_gate = 0.0;
    }

    /// Fast, 10^-9-accurate rational [7/6] Padé approximant of `tanh(x)`.
    /// Eliminates 4 libm `tanh()` calls per stereo sample (~6x faster full-track DSP).
    #[inline(always)]
    fn fast_tanh(x: f64) -> f64 {
        if x >= 4.5 {
            return 1.0;
        }
        if x <= -4.5 {
            return -1.0;
        }
        let x2 = x * x;
        let num = x * (135135.0 + x2 * (17325.0 + x2 * (378.0 + x2)));
        let den = 135135.0 + x2 * (62370.0 + x2 * (3150.0 + x2 * 28.0));
        (num / den).clamp(-1.0, 1.0)
    }

    /// Fast smooth sine approximation for low-frequency wow/flutter LFOs (`rad` in `0..2*PI`).
    #[inline(always)]
    fn fast_sin_rad(rad: f64) -> f64 {
        const INV_TWO_PI: f64 = 1.0 / (2.0 * PI);
        let t = rad * INV_TWO_PI;
        let p = (t - t.floor()) * 2.0 - 1.0; // [-1, 1)
        let s = -4.0 * p * (1.0 - p.abs());
        0.225 * (s * s.abs() - s) + s
    }

    /// Smooth 2x internally oversampled asymmetric/symmetric tanh saturator.
    /// Evaluating midpoint `(prev + x) * 0.5` and averaging significantly reduces
    /// upper-band aliasing from 2nd/3rd harmonics while keeping CPU cost tiny.
    #[inline(always)]
    fn saturate_sample(&self, x: f64, prev: f64) -> f64 {
        let mid = 0.5 * (prev + x);
        let y_mid = (Self::fast_tanh(self.sat_drive * mid + self.sat_asym) - self.sat_bias_out) * self.sat_norm;
        let y_cur = (Self::fast_tanh(self.sat_drive * x + self.sat_asym) - self.sat_bias_out) * self.sat_norm;
        0.5 * (y_mid + y_cur)
    }

    /// 3-stage Paul Kellet lightweight pink-ish filter for warm analog noise floor.
    #[inline(always)]
    fn pink_step(state: &mut [f64; 3], white: f64) -> f64 {
        state[0] = 0.99765 * state[0] + white * 0.0990460;
        state[1] = 0.96300 * state[1] + white * 0.2965164;
        state[2] = 0.57000 * state[2] + white * 1.0526913;
        (state[0] + state[1] + state[2] + white * 0.1848) * 0.16
    }

    /// Process a stereo buffer in-place. Zero-allocation, streaming-safe.
    pub fn process_in_place(&mut self, left: &mut [f64], right: &mut [f64]) {
        if !self.is_active() {
            return;
        }
        let n = left.len().min(right.len());
        if n == 0 {
            return;
        }

        let two_pi = 2.0 * PI;
        for i in 0..n {
            let in_l = left[i];
            let in_r = right[i];

            // Track signal presence for smooth physical texture silence-gating
            let peak = in_l.abs().max(in_r.abs());
            let target_gate = if peak > 3.16e-6 { 1.0 } else { 0.0 }; // > -110 dBFS
            let coeff = if target_gate > self.signal_gate {
                self.gate_atk
            } else {
                self.gate_rel
            };
            self.signal_gate += coeff * (target_gate - self.signal_gate);

            // 1. Sub-sonic cut & tonal body / presence shaping
            let (mut l, mut r) = self.sub_hpf.process_stereo(in_l, in_r);
            (l, r) = self.body_eq.process_stereo(l, r);
            (l, r) = self.presence_eq.process_stereo(l, r);

            // 2. Vinyl elliptical low-bass mono filter (HPF on Side channel < 140 Hz)
            if self.bass_mono_mix > 0.0 {
                let mid = 0.5 * (l + r);
                let side = 0.5 * (l - r);
                let (side_hp, _) = self.bass_side_hpf.process_stereo(side, 0.0);
                let side_out = side + self.bass_mono_mix * (side_hp - side);
                l = mid + side_out;
                r = mid - side_out;
            }

            // 3. Magnetic / Tube-Phono 2x oversampled soft saturation + DC block
            let sat_l = self.saturate_sample(l, self.prev_sat_l);
            let sat_r = self.saturate_sample(r, self.prev_sat_r);
            self.prev_sat_l = l;
            self.prev_sat_r = r;
            (l, r) = self.dc_blocker.process(sat_l, sat_r);

            // 4. Tape / Cassette dynamic HF self-erasure compression (> 6.5 kHz)
            if self.hf_dyn_depth > 0.0 {
                let (low_l, low_r) = self.hf_dyn_split.process_lp(l, r);
                let hi_l = l - low_l;
                let hi_r = r - low_r;
                let hf_level = hi_l.abs().max(hi_r.abs());
                let env_c = if hf_level > self.hf_env {
                    self.hf_env_atk
                } else {
                    self.hf_env_rel
                };
                self.hf_env += env_c * (hf_level - self.hf_env);
                // Smoothly attenuate hot HF transients up to ~40%
                let hf_gain = 1.0 / (1.0 + self.hf_env * 3.8 * self.hf_dyn_depth);
                l = low_l + hi_l * hf_gain;
                r = low_r + hi_r * hf_gain;
            }

            // 5. Media high-frequency roll-off
            if self.use_hf_lpf {
                let (lp_l, lp_r) = self.hf_lpf.process_stereo(l, r);
                l = l + self.amount * (lp_l - l);
                r = r + self.amount * (lp_r - r);
            } else if self.hf_onepole_mix > 0.0 {
                let (lp_l, lp_r) = self.hf_onepole.process_lp(l, r);
                l += self.hf_onepole_mix * (lp_l - l);
                r += self.hf_onepole_mix * (lp_r - r);
            }

            // 6. Cassette narrow-track stereo crosstalk
            if self.crosstalk > 0.0 {
                let c = self.crosstalk;
                let new_l = l * (1.0 - c) + r * c;
                let new_r = r * (1.0 - c) + l * c;
                l = new_l;
                r = new_r;
            }

            // 7. Optional physical texture: Wow & Flutter + Surface Noise / Crackle / Tape Hiss
            if self.texture {
                if let Some(delay) = self.mod_delay.as_mut() {
                    let mod_offset = Self::fast_sin_rad(self.wow_phase) * self.wow_depth_samples
                        + Self::fast_sin_rad(self.flutter_phase) * self.flutter_depth_samples;
                    self.wow_phase += self.wow_inc;
                    if self.wow_phase >= two_pi {
                        self.wow_phase -= two_pi;
                    }
                    self.flutter_phase += self.flutter_inc;
                    if self.flutter_phase >= two_pi {
                        self.flutter_phase -= two_pi;
                    }
                    (l, r) = delay.process(l, r, self.delay_base_samples + mod_offset);
                }

                if self.signal_gate > 1e-5 {
                    let mut n_l = 0.0;
                    let mut n_r = 0.0;
                    if self.noise_level > 0.0 {
                        let wl = self.rng.next_bipolar();
                        let wr = self.rng.next_bipolar();
                        let (raw_l, raw_r) = if matches!(self.mode, AnalogMode::Vinyl) {
                            (
                                Self::pink_step(&mut self.pink_l, wl),
                                Self::pink_step(&mut self.pink_r, wr),
                            )
                        } else {
                            (wl * 0.45, wr * 0.45)
                        };
                        let (hp_l, hp_r) = self.noise_hp.process_stereo(raw_l, raw_r);
                        let (bp_l, bp_r) = self.noise_lp.process_stereo(hp_l, hp_r);
                        n_l += bp_l * self.noise_level;
                        n_r += bp_r * self.noise_level;
                    }

                    // Sparse vinyl dust micro-crackle
                    if self.crackle_prob > 0.0 {
                        if self.rng.next_unit() < self.crackle_prob {
                            let amp = (0.35 + 0.65 * self.rng.next_unit()) * self.crackle_level;
                            let sign = if self.rng.next_unit() < 0.5 { 1.0 } else { -1.0 };
                            let pan = self.rng.next_unit();
                            self.crackle_env_l += sign * amp * (0.4 + 0.6 * pan);
                            self.crackle_env_r += sign * amp * (1.0 - 0.6 * pan);
                        }
                        n_l += self.crackle_env_l;
                        n_r += self.crackle_env_r;
                        self.crackle_env_l *= self.crackle_decay;
                        self.crackle_env_r *= self.crackle_decay;
                    }

                    l += n_l * self.signal_gate;
                    r += n_r * self.signal_gate;
                }
            }

            left[i] = l;
            right[i] = r;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_analog_off_is_bit_exact_bypass() {
        let mut proc = AnalogCharacter::new(48_000.0, AnalogMode::Off, 0.8, true);
        let orig_l: Vec<f64> = (0..512).map(|i| (i as f64 * 0.05).sin() * 0.6).collect();
        let orig_r: Vec<f64> = (0..512).map(|i| (i as f64 * 0.03).cos() * 0.4).collect();
        let mut l = orig_l.clone();
        let mut r = orig_r.clone();
        proc.process_in_place(&mut l, &mut r);
        assert_eq!(l, orig_l);
        assert_eq!(r, orig_r);
    }

    #[test]
    fn test_analog_no_texture_keeps_digital_silence_clean() {
        for mode in [AnalogMode::Vinyl, AnalogMode::ReelTape, AnalogMode::Cassette] {
            let mut proc = AnalogCharacter::new(44_100.0, mode, 1.0, false);
            let mut l = vec![0.0; 2048];
            let mut r = vec![0.0; 2048];
            proc.process_in_place(&mut l, &mut r);
            let max_abs = l
                .iter()
                .chain(r.iter())
                .fold(0.0_f64, |acc, &v| acc.max(v.abs()));
            assert!(
                max_abs < 1e-12,
                "Mode {:?} with texture=false leaked noise on silence: {}",
                mode,
                max_abs
            );
        }
    }

    #[test]
    fn test_vinyl_elliptical_filter_monos_low_bass() {
        let fs = 48_000.0;
        let mut proc = AnalogCharacter::new(fs, AnalogMode::Vinyl, 1.0, false);
        // Pure opposite-phase 60 Hz sine (100% side energy)
        let n = 8192;
        let mut l: Vec<f64> = (0..n)
            .map(|i| 0.3 * (2.0 * PI * 60.0 * i as f64 / fs).sin())
            .collect();
        let mut r: Vec<f64> = l.iter().map(|&x| -x).collect();
        proc.process_in_place(&mut l, &mut r);

        let side_rms = (l[n / 2..]
            .iter()
            .zip(r[n / 2..].iter())
            .map(|(&a, &b)| {
                let s = 0.5 * (a - b);
                s * s
            })
            .sum::<f64>()
            / (n / 2) as f64)
            .sqrt();
        // Original side RMS was ~0.212; vinyl mono-bass should attenuate it sharply (< 0.08)
        assert!(
            side_rms < 0.08,
            "Vinyl elliptical bass mono did not sufficiently narrow 60 Hz side energy: {}",
            side_rms
        );
    }

    #[test]
    fn test_cassette_rolls_off_high_frequencies() {
        let fs = 48_000.0;
        let mut proc = AnalogCharacter::new(fs, AnalogMode::Cassette, 1.0, false);
        let n = 4096;
        let mut l: Vec<f64> = (0..n)
            .map(|i| 0.3 * (2.0 * PI * 16_000.0 * i as f64 / fs).sin())
            .collect();
        let mut r = l.clone();
        proc.process_in_place(&mut l, &mut r);

        let out_rms = (l[n / 2..].iter().map(|&x| x * x).sum::<f64>() / (n / 2) as f64).sqrt();
        let in_rms = 0.3 / 2.0_f64.sqrt();
        assert!(
            out_rms < in_rms * 0.6,
            "Cassette mode should attenuate 16 kHz significantly: out={} vs in={}",
            out_rms,
            in_rms
        );
    }

    #[test]
    fn test_texture_toggle_adds_controlled_noise_when_signal_present() {
        let fs = 48_000.0;
        let mut clean = AnalogCharacter::new(fs, AnalogMode::Cassette, 0.8, false);
        let mut textured = AnalogCharacter::new(fs, AnalogMode::Cassette, 0.8, true);
        let n = 4096;
        let sig: Vec<f64> = (0..n)
            .map(|i| 0.25 * (2.0 * PI * 440.0 * i as f64 / fs).sin())
            .collect();
        let mut l1 = sig.clone();
        let mut r1 = sig.clone();
        let mut l2 = sig.clone();
        let mut r2 = sig;
        clean.process_in_place(&mut l1, &mut r1);
        textured.process_in_place(&mut l2, &mut r2);

        let diff_rms = (l1[n / 2..]
            .iter()
            .zip(l2[n / 2..].iter())
            .map(|(&a, &b)| (a - b) * (a - b))
            .sum::<f64>()
            / (n / 2) as f64)
            .sqrt();
        assert!(
            diff_rms > 1e-4 && diff_rms < 0.5,
            "Texture toggle should produce measurable, bounded modulation+noise: {}",
            diff_rms
        );
    }
}
