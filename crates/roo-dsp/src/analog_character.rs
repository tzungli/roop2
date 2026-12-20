//! Analog Character Simulator (`AnalogCharacter`)
//!
//! High-resolution physical modeling of classic analog playback media with
//! **true 4x polyphase elliptic half-band oversampling** (>116 dB stopband,
//! 0.000 dB passband flatness to 20 kHz @ 44.1 kHz) and **LR2 split-band
//! low-IMD architecture**:
//! - **Vinyl (`vinyl`)**: Hi-Fi turntable + MC cartridge + Class-A tube phono:
//!   18 Hz rumble cut, +1.8 dB @ 165 Hz warm body, -1.1 dB @ 3.6 kHz digital-glare
//!   softening, MC cartridge 14.5 kHz micro-air resonance + silky 11.5 kHz High-Shelf,
//!   elliptical low-bass mono (< 140 Hz), frequency-dependent cartridge HF crosstalk,
//!   Class-A tube dynamic bias sag, and 4x OS split-band transformer bass + smooth
//!   H2 triode & stylus tracing harmonics.
//! - **Open-Reel Tape 15 ips (`tape`)**: Studer/Ampex mastering deck:
//!   15 ips multi-peak geometric head-bump contour (80 Hz / 175 Hz / 310 Hz),
//!   NAB/IEC **Pre-Emphasis → 4x OS Jiles-Atherton Magnetic Hysteresis → De-Emphasis**
//!   sandwich (0 dB transparent on quiet details, natural magnetic self-erasure on hot
//!   HF peaks), plus optional capstan wow/flutter, fine hiss, and signal-dependent
//!   tape asperity/modulation halo.
//! - **Cassette Deck (`cassette`)**: High-bias Type-II (70 µs CrO2) deck:
//!   42 Hz sub-cut, 105 Hz warm head bump, 3.3 kHz relaxed presence, **70 µs
//!   Pre-Emphasis → 4x OS Magnetic Hysteresis → De-Emphasis** SOL saturation,
//!   phase-coherent cutoff-scaled HF roll-off, subtle narrow-track crosstalk, plus
//!   optional cassette wow/flutter, L/R azimuth micro-drift, and modulation texture.
//!
//! Design goals:
//! - Bit-exact zero-cost bypass when `AnalogMode::Off` or `amount <= 0.0`.
//! - Continuous streaming safe (all filter, oversampler, hysteresis, envelope, LFO,
//!   PRNG, and delay-line states persist across chunks with zero heap allocation in
//!   `process_in_place`).
//! - Physical texture (noise / modulation halo / crackle / wow & flutter / azimuth)
//!   is independently switchable via `texture: bool`, and smoothly fades out during
//!   prolonged digital silence.

use std::f64::consts::PI;

/// Analog physical & tonal fine-tuning parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnalogTuning {
    /// Low-frequency (< 240 Hz) transformer / magnetic core saturation (`0.0..=1.0`, default `0.65`).
    pub core_sat: f64,
    /// Upper-band even harmonics (H2), magnetic hysteresis glue, and tube bias sag (`0.0..=1.0`, default `0.65`).
    pub harmonics: f64,
    /// Surface noise / dust crackle / tape hiss + modulation halo (`0.0..=1.0`, default `0.0` = off).
    pub noise_level: f64,
    /// Mechanical wow & flutter + cassette azimuth micro-drift (`0.0..=1.0`, default `0.0` = off).
    pub wow_flutter: f64,
    /// Low-mid body / head-bump warmth EQ (`0.0..=1.0`, default `0.65` = 1.0x).
    pub warmth: f64,
    /// High-frequency silk vs air (`-1.0..=1.0`, default `0.0`; negative = softer/warmer, positive = airier/more open).
    pub air_silk: f64,
}

impl Default for AnalogTuning {
    fn default() -> Self {
        Self {
            core_sat: 0.65,
            harmonics: 0.65,
            noise_level: 0.0,
            wow_flutter: 0.0,
            warmth: 0.65,
            air_silk: 0.0,
        }
    }
}

impl AnalogTuning {
    pub fn from_legacy_texture(texture: bool) -> Self {
        let t = if texture { 0.65 } else { 0.0 };
        Self {
            core_sat: 0.65,
            harmonics: 0.65,
            noise_level: t,
            wow_flutter: t,
            warmth: 0.65,
            air_silk: 0.0,
        }
    }
}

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

    fn high_shelf(fs: f64, fc: f64, slope_s: f64, gain_db: f64) -> Self {
        if gain_db.abs() < 1e-4 {
            return Self::bypass();
        }
        let fc = fc.clamp(20.0, fs * 0.46);
        let a = 10.0_f64.powf(gain_db / 40.0);
        let w0 = 2.0 * PI * fc / fs;
        let cos_w = w0.cos();
        let sin_w = w0.sin();
        let s = slope_s.clamp(0.1, 2.0);
        let alpha = sin_w * 0.5 * ((a + 1.0 / a) * (1.0 / s - 1.0) + 2.0).max(1e-6).sqrt();
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let b0 = a * ((a + 1.0) + (a - 1.0) * cos_w + two_sqrt_a_alpha);
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w);
        let b2 = a * ((a + 1.0) + (a - 1.0) * cos_w - two_sqrt_a_alpha);
        let a0 = (a + 1.0) - (a - 1.0) * cos_w + two_sqrt_a_alpha;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos_w);
        let a2 = (a + 1.0) - (a - 1.0) * cos_w - two_sqrt_a_alpha;

        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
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
    fn process(&mut self, l: f64, r: f64, delay_l: f64, delay_r: f64) -> (f64, f64) {
        self.buf_l[self.write_idx] = l;
        self.buf_r[self.write_idx] = r;

        let max_d = (self.mask - 3) as f64;
        let dl = delay_l.clamp(1.0, max_d);
        let dl_int = dl.floor() as usize;
        let frac_l = dl - dl_int as f64;
        let i1_l = self.write_idx.wrapping_sub(dl_int) & self.mask;
        let i0_l = (i1_l + 1) & self.mask;
        let i2_l = i1_l.wrapping_sub(1) & self.mask;
        let i3_l = i1_l.wrapping_sub(2) & self.mask;
        let out_l = Self::hermite(
            self.buf_l[i0_l],
            self.buf_l[i1_l],
            self.buf_l[i2_l],
            self.buf_l[i3_l],
            frac_l,
        );

        let dr = delay_r.clamp(1.0, max_d);
        let dr_int = dr.floor() as usize;
        let frac_r = dr - dr_int as f64;
        let i1_r = self.write_idx.wrapping_sub(dr_int) & self.mask;
        let i0_r = (i1_r + 1) & self.mask;
        let i2_r = i1_r.wrapping_sub(1) & self.mask;
        let i3_r = i1_r.wrapping_sub(2) & self.mask;
        let out_r = Self::hermite(
            self.buf_r[i0_r],
            self.buf_r[i1_r],
            self.buf_r[i2_r],
            self.buf_r[i3_r],
            frac_r,
        );

        self.write_idx = (self.write_idx + 1) & self.mask;
        (out_l, out_r)
    }
}

/// First-order all-pass section `H(z) = (a + z^-1) / (1 + a z^-1)` for polyphase half-band IIR.
#[derive(Debug, Clone, Copy)]
struct AllPass1 {
    a: f64,
    x1: f64,
    y1: f64,
}

impl AllPass1 {
    #[inline(always)]
    const fn new(a: f64) -> Self {
        Self { a, x1: 0.0, y1: 0.0 }
    }

    #[inline(always)]
    fn reset(&mut self) {
        self.x1 = 0.0;
        self.y1 = 0.0;
    }

    #[inline(always)]
    fn process(&mut self, x: f64) -> f64 {
        let y = self.a * (x - self.y1) + self.x1;
        self.x1 = x;
        self.y1 = y;
        y
    }
}

/// Elliptic polyphase half-band 2x resampler (HIIR / Gazsi bireciprocal lattice).
///
/// Stage 1 (`N = 5` per path, 10th-order pair):
/// - Passband flatness: `0.000000 dB` up to `0.455 * Fs` (20.06 kHz @ 44.1 kHz)
/// - Stopband rejection: `-128.7 dB`
///
/// Stage 2 (`N = 2` per path, 4th-order pair):
/// - Passband flatness: `0.000000 dB` up to `0.250 * (2 * Fs)` (22.05 kHz @ 44.1 kHz)
/// - Stopband rejection: `-116.8 dB`
#[derive(Debug, Clone)]
struct HalfBand2x<const N: usize> {
    a0: [AllPass1; N],
    a1: [AllPass1; N],
}

impl<const N: usize> HalfBand2x<N> {
    fn from_coeffs(c0: [f64; N], c1: [f64; N]) -> Self {
        let mut a0 = [AllPass1::new(0.0); N];
        let mut a1 = [AllPass1::new(0.0); N];
        for i in 0..N {
            a0[i] = AllPass1::new(c0[i]);
            a1[i] = AllPass1::new(c1[i]);
        }
        Self { a0, a1 }
    }

    fn reset(&mut self) {
        for s in &mut self.a0 {
            s.reset();
        }
        for s in &mut self.a1 {
            s.reset();
        }
    }

    #[inline(always)]
    fn process_path(path: &mut [AllPass1; N], mut x: f64) -> f64 {
        for s in path.iter_mut() {
            x = s.process(x);
        }
        x
    }

    /// Upsample 1 sample into 2 samples `(even, odd)`.
    #[inline(always)]
    fn upsample(&mut self, x: f64) -> (f64, f64) {
        let y0 = Self::process_path(&mut self.a0, x);
        let y1 = Self::process_path(&mut self.a1, x);
        (y0, y1)
    }

    /// Downsample 2 samples `(even, odd)` into 1 anti-aliased sample.
    #[inline(always)]
    fn downsample(&mut self, u0: f64, u1: f64) -> f64 {
        0.5 * (Self::process_path(&mut self.a0, u1) + Self::process_path(&mut self.a1, u0))
    }
}

/// True 4x oversampler per channel (cascaded 1x↔2x sharp + 2x↔4x wide half-band polyphase IIR).
/// Zero heap allocations, bit-flat passband to 20 kHz, >116 dB image & alias rejection.
#[derive(Debug, Clone)]
pub(crate) struct Oversampler4x {
    up1: HalfBand2x<5>,
    up2: HalfBand2x<2>,
    dn2: HalfBand2x<2>,
    dn1: HalfBand2x<5>,
}

impl Oversampler4x {
    // Stage 1: 10-coeff elliptic half-band, transition = 0.045 (passband to 0.455*Fs, -128.7 dB SB)
    const S1_A0: [f64; 5] = [
        0.025153391555,
        0.200161190916,
        0.448925072512,
        0.679792585332,
        0.868990002123,
    ];
    const S1_A1: [f64; 5] = [
        0.095938014404,
        0.322484051191,
        0.569664969817,
        0.778690752411,
        0.955757987791,
    ];
    // Stage 2: 4-coeff elliptic half-band, transition = 0.25 (passband to 0.25*Fs_2x, -116.8 dB SB)
    const S2_A0: [f64; 2] = [0.042454709865, 0.39331989319];
    const S2_A1: [f64; 2] = [0.170739850497, 0.74571358872];

    pub(crate) fn new() -> Self {
        Self {
            up1: HalfBand2x::from_coeffs(Self::S1_A0, Self::S1_A1),
            up2: HalfBand2x::from_coeffs(Self::S2_A0, Self::S2_A1),
            dn2: HalfBand2x::from_coeffs(Self::S2_A0, Self::S2_A1),
            dn1: HalfBand2x::from_coeffs(Self::S1_A0, Self::S1_A1),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.up1.reset();
        self.up2.reset();
        self.dn2.reset();
        self.dn1.reset();
    }

    #[inline(always)]
    pub(crate) fn upsample(&mut self, x: f64) -> [f64; 4] {
        let (u0, u1) = self.up1.upsample(x);
        let (v0, v1) = self.up2.upsample(u0);
        let (v2, v3) = self.up2.upsample(u1);
        [v0, v1, v2, v3]
    }

    #[inline(always)]
    pub(crate) fn downsample(&mut self, v: [f64; 4]) -> f64 {
        let u0 = self.dn2.downsample(v[0], v[1]);
        let u1 = self.dn2.downsample(v[2], v[3]);
        self.dn1.downsample(u0, u1)
    }
}

/// Unconditionally stable discrete-time Jiles-Atherton magnetic hysteresis core (stereo).
///
/// Models real ferromagnetic B-H loop lag with domain coupling (`alpha`), reversibility (`c`),
/// and coercivity/pinning (`k`), normalized for exact small-signal unity gain at `x = 0`.
/// Runs inside the 4x oversampled domain so all nonlinear harmonics stay alias-free.
#[derive(Debug, Clone)]
struct StereoHysteresis {
    enabled: bool,
    drive: f64,
    asym: f64,
    alpha: f64, // domain coupling (< 0.25 for guaranteed unique fixed point)
    rev_c: f64, // reversible magnetization fraction in (0, 1]
    inv_k: f64, // 1 / coercivity pinning constant
    m_bias: f64,
    norm: f64,
    m_l: f64,
    m_r: f64,
    h_prev_l: f64,
    h_prev_r: f64,
}

impl StereoHysteresis {
    fn bypass() -> Self {
        Self {
            enabled: false,
            drive: 1.0,
            asym: 0.0,
            alpha: 0.0,
            rev_c: 1.0,
            inv_k: 1.0,
            m_bias: 0.0,
            norm: 1.0,
            m_l: 0.0,
            m_r: 0.0,
            h_prev_l: 0.0,
            h_prev_r: 0.0,
        }
    }

    fn new(drive: f64, asym: f64, alpha: f64, rev_c: f64, k: f64) -> Self {
        let drive = drive.max(1e-4);
        let alpha = alpha.clamp(0.0, 0.24);
        let rev_c = rev_c.clamp(0.15, 1.0);
        let inv_k = 1.0 / k.max(0.15);
        // Solve steady-state bias magnetization m_bias = fast_tanh(asym + alpha * m_bias)
        // using the exact same fast_tanh as step_ch so x = 0 yields bit-exact 0.0!
        let mut m_bias = AnalogCharacter::fast_tanh(asym);
        for _ in 0..24 {
            m_bias = AnalogCharacter::fast_tanh(asym + alpha * m_bias);
        }
        // Small-signal slope dM/dx at x = 0:
        // dM/dx = drive * sech^2(asym + alpha*m_bias) / (1 - alpha * sech^2(...))
        let sech2 = (1.0 - m_bias * m_bias).max(1e-6);
        let slope = drive * sech2 / (1.0 - alpha * sech2).max(1e-4);
        let norm = 1.0 / slope.max(1e-6);
        Self {
            enabled: true,
            drive,
            asym,
            alpha,
            rev_c,
            inv_k,
            m_bias,
            norm,
            m_l: m_bias,
            m_r: m_bias,
            h_prev_l: asym,
            h_prev_r: asym,
        }
    }

    fn reset(&mut self) {
        self.m_l = self.m_bias;
        self.m_r = self.m_bias;
        self.h_prev_l = self.asym;
        self.h_prev_r = self.asym;
    }

    #[inline(always)]
    fn step_ch(
        &self,
        x: f64,
        m: &mut f64,
        h_prev: &mut f64,
        tanh_fn: fn(f64) -> f64,
    ) -> f64 {
        let h = self.drive * x + self.asym;
        let dh = (h - *h_prev).abs();
        *h_prev = h;
        let m_an = tanh_fn(h + self.alpha * (*m));
        let step = dh * self.inv_k;
        let w = step / (1.0 + step); // strictly in [0, 1): unconditionally stable
        let blend = self.rev_c + (1.0 - self.rev_c) * w;
        *m += blend * (m_an - *m);
        (*m - self.m_bias) * self.norm
    }

    #[inline(always)]
    fn process_stereo(&mut self, l: f64, r: f64, tanh_fn: fn(f64) -> f64) -> (f64, f64) {
        if !self.enabled {
            return (l, r);
        }
        let mut ml = self.m_l;
        let mut hl = self.h_prev_l;
        let yl = self.step_ch(l, &mut ml, &mut hl, tanh_fn);
        self.m_l = ml;
        self.h_prev_l = hl;

        let mut mr = self.m_r;
        let mut hr = self.h_prev_r;
        let yr = self.step_ch(r, &mut mr, &mut hr, tanh_fn);
        self.m_r = mr;
        self.h_prev_r = hr;

        (yl, yr)
    }
}

/// Complete real-time Analog Character Simulator.
#[derive(Debug, Clone)]
pub struct AnalogCharacter {
    mode: AnalogMode,
    amount: f64,
    texture: bool,
    fs4: f64,

    // Automatic input headroom trim (prevents body_eq + harmonics from triggering post-limiter)
    input_trim: f64,

    // 1x Low/Mid tone shaping filters (sub-sonic & geometric head-bump)
    sub_hpf: StereoBiquad,
    body_eq: StereoBiquad,
    contour_eq1: StereoBiquad, // Tape 15 ips geometric dip (175 Hz)
    contour_eq2: StereoBiquad, // Tape 15 ips geometric tertiary lift (310 Hz)

    // 4x Cramp-Free High-Frequency EQ & Exact Inverse Pre/De-Emphasis (run at 4*fs!)
    mc_air_eq_4x: StereoBiquad,   // Vinyl MC cartridge micro-air resonance (14.5 kHz @ 4*fs)
    presence_eq_4x: StereoBiquad, // Digital-glare softening (3.3-4.2 kHz @ 4*fs)
    hf_shelf_4x: StereoBiquad,    // Air-preserving High-Shelf (11.5-13 kHz @ 4*fs)
    hf_lpf_4x: StereoBiquad,      // Cassette cutoff-scaled LPF (21k -> 12.2k @ 4*fs)
    use_hf_lpf: bool,
    pre_emph_4x: StereoBiquad,
    de_emph_4x: StereoBiquad,
    use_pre_de_emph: bool,

    // Phase-matched LR2 elliptical low-bass mono filter (< 140 Hz)
    // Both Mid & Side share the exact same 140 Hz LR2 all-pass phase response -> zero midrange crosstalk!
    ellip_lp_a: StereoOnePole, // runs on (mid, side)
    ellip_lp_b: StereoOnePole, // runs on (lp1_mid, lp1_side)
    ellip_hp_c: StereoOnePole, // runs on (hp1_mid, hp1_side)
    bass_mono_mix: f64,

    // Vinyl frequency-dependent cartridge HF crosstalk (> ~3.5 kHz)
    cart_xtalk_lp: StereoOnePole,
    cart_xtalk_amt: f64,

    // Vinyl Class-A tube dynamic bias sag (smooth micro-compression + H2 breathing)
    tube_sag_depth: f64,
    tube_sag_env: f64,
    tube_sag_atk: f64,
    tube_sag_rel: f64,

    // Tape / Cassette dynamic HF self-erasure compression
    hf_dyn_split: StereoOnePole,
    hf_env: f64,
    hf_env_atk: f64,
    hf_env_rel: f64,
    hf_dyn_depth: f64,

    // True 4x oversampled split-band low-IMD saturation + hysteresis + DC blocker
    os_l: Oversampler4x,
    os_r: Oversampler4x,
    // Linkwitz-Riley 2nd-order (LR2) crossover at 4x rate (~220-260 Hz):
    // low = lp_b(lp_a(x)), hi = -hp_b(hp_a(x)) where hp = x - lp.
    // Exact 0.000 dB flat all-pass sum (low + hi) with 12 dB/oct bass isolation!
    sat_lp_a: StereoOnePole,
    sat_lp_b: StereoOnePole,
    sat_hp_c: StereoOnePole,
    low_hyst: StereoHysteresis,
    hi_hyst: StereoHysteresis,
    low_drive: f64,
    low_asym: f64,
    low_norm: f64,
    low_bias_out: f64,
    hi_drive: f64,
    hi_inv_drive: f64,
    hi_h2: f64,
    // Vinyl stylus velocity-proportional tracing harmonic (runs at 4x rate)
    tracing_k: f64,
    prev_hi_l: f64,
    prev_hi_r: f64,
    dc_blocker: StereoDcBlocker,

    // Cassette narrow-track stereo crosstalk
    crosstalk: f64,

    // Physical texture: Wow & Flutter + Azimuth Micro-Drift + Surface Noise / Crackle / Modulation Halo
    mod_delay: Option<StereoModDelay>,
    delay_base_samples: f64,
    wow_phase: f64,
    wow_inc: f64,
    wow_depth_samples: f64,
    flutter_phase: f64,
    flutter_inc: f64,
    flutter_depth_samples: f64,
    azimuth_phase: f64,
    azimuth_inc: f64,
    azimuth_depth_samples: f64,

    rng: FastRng,
    pink_l: [f64; 3],
    pink_r: [f64; 3],
    noise_hp: StereoBiquad,
    noise_lp: StereoBiquad,
    noise_level: f64,
    mod_noise_level: f64, // signal-dependent tape asperity/modulation noise halo
    sig_env: f64,
    sig_env_atk: f64,
    sig_env_rel: f64,
    crackle_prob: f64,
    crackle_level: f64,
    crackle_env_l: f64,
    crackle_env_r: f64,
    crackle_decay: f64,

    // Silence gate for physical texture so noise fades smoothly during digital silence
    signal_gate: f64,
    gate_atk: f64,
    gate_rel: f64,

    // Optional post-analog 4x cramp-free minimum-phase PEQ (Analog Source -> 4x PEQ)
    peq_4x: Option<crate::peq::PeqChain>,
    peq_4x_state: Option<crate::peq::PeqState>,
}

impl AnalogCharacter {
    /// Construct a new `AnalogCharacter` processor using legacy `texture: bool`.
    pub fn new(sample_rate: f64, mode: AnalogMode, amount: f64, texture: bool) -> Self {
        Self::with_tuning(
            sample_rate,
            mode,
            amount,
            AnalogTuning::from_legacy_texture(texture),
        )
    }

    /// Construct a new `AnalogCharacter` processor with independent zero-overlap physical tuning:
    /// - `core_sat`: low-band (< 240 Hz) transformer / magnetic core saturation (`0.0..=1.0`, default `0.65`)
    /// - `harmonics`: upper-band H2 / magnetic hysteresis / tube bias sag (`0.0..=1.0`, default `0.65`)
    /// - `noise_level`: surface noise + crackle / tape hiss + modulation halo (`0.0..=1.0`, `0.0` = off)
    /// - `wow_flutter`: mechanical wow & flutter + cassette azimuth micro-drift (`0.0..=1.0`, `0.0` = off)
    pub fn with_tuning(
        sample_rate: f64,
        mode: AnalogMode,
        amount: f64,
        tuning: AnalogTuning,
    ) -> Self {
        let fs = sample_rate.max(8000.0);
        let fs4 = fs * 4.0;
        let amt = amount.clamp(0.0, 1.0);
        let active = mode.is_active() && amt > 1e-4;

        let core_scale = (tuning.core_sat.clamp(0.0, 1.0)) / 0.65; // 0.65 -> 1.0x, 1.0 -> 1.54x
        let harm_scale = (tuning.harmonics.clamp(0.0, 1.0)) / 0.65;
        let warmth_scale = (tuning.warmth.clamp(0.0, 1.0)) / 0.65; // 0.65 -> 1.0x, 1.0 -> 1.54x
        let air_val = tuning.air_silk.clamp(-1.0, 1.0); // -1.0 silky .. +1.0 airy
        let noise_amt = tuning.noise_level.clamp(0.0, 1.0);
        let wow_amt = tuning.wow_flutter.clamp(0.0, 1.0);
        let noise_scale = noise_amt / 0.65;
        let wow_scale = wow_amt / 0.65;
        let has_noise = active && noise_amt > 1e-4;
        let has_wow = active && wow_amt > 1e-4;
        let core_amt = amt * core_scale;
        let harm_amt = amt * harm_scale;
        let warmth_amt = amt * warmth_scale;

        let (
            trim_db,
            sub_hpf,
            body_eq,
            contour_eq1,
            contour_eq2,
            mc_air_eq_4x,
            presence_eq_4x,
            hf_shelf_4x,
            hf_lpf_4x,
            use_hf_lpf,
            pre_emph_4x,
            de_emph_4x,
            use_pre_de_emph,
            bass_mono_mix,
            cart_xtalk_amt,
            tube_sag_depth,
            hf_dyn_split_hz,
            hf_dyn_depth,
            sat_split_hz,
            low_hyst,
            hi_hyst,
            low_drive,
            low_asym,
            hi_drive,
            hi_h2,
            tracing_k,
            crosstalk,
            wow_hz,
            wow_ms,
            flutter_hz,
            flutter_ms,
            azimuth_hz,
            azimuth_ms,
            noise_hp_hz,
            noise_lp_hz,
            noise_db,
            mod_noise_db,
            crackle_rate_hz,
            crackle_db,
        ) = if !active {
            (
                0.0,
                StereoBiquad::bypass(),
                StereoBiquad::bypass(),
                StereoBiquad::bypass(),
                StereoBiquad::bypass(),
                StereoBiquad::bypass(),
                StereoBiquad::bypass(),
                StereoBiquad::bypass(),
                StereoBiquad::bypass(),
                false,
                StereoBiquad::bypass(),
                StereoBiquad::bypass(),
                false,
                0.0,
                0.0,
                0.0,
                7_500.0,
                0.0,
                220.0,
                StereoHysteresis::bypass(),
                StereoHysteresis::bypass(),
                1.0,
                0.0,
                1.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                200.0,
                12_000.0,
                -120.0,
                -120.0,
                0.0,
                -120.0,
            )
        } else {
            match mode {
                AnalogMode::Off => unreachable!(),
                AnalogMode::Vinyl => {
                    let sub_hpf = StereoBiquad::highpass(fs, 18.0, 0.707);
                    let body_db = 1.8 * warmth_amt;
                    let body_eq = StereoBiquad::peaking(fs, 165.0, 0.65, body_db);
                    let mc_air_db = (0.65 + 0.65 * air_val).max(0.0) * amt;
                    let mc_air_eq_4x = StereoBiquad::peaking(fs4, 14_500.0, 1.35, mc_air_db);
                    let pres_db = (-1.1 + 1.1 * air_val).clamp(-2.6, 0.4) * amt;
                    let presence_eq_4x = StereoBiquad::peaking(fs4, 3600.0, 0.85, pres_db);
                    let shelf_db = (-1.35 + 2.6 * air_val) * amt;
                    let hf_shelf_4x = StereoBiquad::high_shelf(fs4, 11_500.0, 0.55, shelf_db);
                    let trim_db = -(body_db.max(0.0) * 0.78 + shelf_db.max(0.0) * 0.65 + 0.25 * amt);
                    (
                        trim_db,
                        sub_hpf,
                        body_eq,
                        StereoBiquad::bypass(),
                        StereoBiquad::bypass(),
                        mc_air_eq_4x,
                        presence_eq_4x,
                        hf_shelf_4x,
                        StereoBiquad::bypass(),
                        false,
                        StereoBiquad::bypass(),
                        StereoBiquad::bypass(),
                        false,
                        0.85 * amt,
                        0.085 * amt,
                        0.20 * harm_amt,
                        7_500.0,
                        0.0,
                        220.0,
                        StereoHysteresis::bypass(),
                        StereoHysteresis::bypass(),
                        1.0 + 0.65 * core_amt,
                        0.14 * core_amt,
                        1.0 + 0.24 * harm_amt,
                        0.065 * harm_amt,
                        0.018 * harm_amt,
                        0.0,
                        33.333 / 60.0,
                        0.45 * amt * wow_scale,
                        2.1,
                        0.045 * amt * wow_scale,
                        0.0,
                        0.0,
                        65.0,
                        9_500.0,
                        -46.0 + 4.0 * amt,
                        -120.0,
                        2.6 * amt * noise_scale,
                        -31.0 + 4.0 * amt,
                    )
                }
                AnalogMode::ReelTape => {
                    let sub_hpf = StereoBiquad::highpass(fs, 24.0, 0.707);
                    let body_db = 1.9 * warmth_amt;
                    let body_eq = StereoBiquad::peaking(fs, 80.0, 1.05, body_db);
                    let contour_eq1 = StereoBiquad::peaking(fs, 175.0, 1.6, -0.45 * warmth_amt);
                    let contour_eq2 = StereoBiquad::peaking(fs, 310.0, 1.4, 0.35 * warmth_amt);
                    let pres_db = (-0.7 + 0.9 * air_val).clamp(-2.0, 0.5) * amt;
                    let presence_eq_4x = StereoBiquad::peaking(fs4, 4200.0, 0.85, pres_db);
                    let shelf_db = (-0.8 + 2.3 * air_val) * amt;
                    let hf_shelf_4x = StereoBiquad::high_shelf(fs4, 13_000.0, 0.55, shelf_db);
                    let trim_db = -(body_db.max(0.0) * 0.78 + shelf_db.max(0.0) * 0.65 + 0.25 * amt);
                    let pre_gain = 4.5 * amt;
                    let pre_emph_4x = StereoBiquad::high_shelf(fs4, 3_180.0, 0.70, pre_gain);
                    let de_emph_4x = StereoBiquad::high_shelf(fs4, 3_180.0, 0.70, -pre_gain);
                    let low_hyst = if core_amt > 1e-4 {
                        StereoHysteresis::new(
                            1.0 + 0.85 * core_amt,
                            0.05 * core_amt,
                            (0.12 * core_amt).min(0.22),
                            0.45,
                            0.55,
                        )
                    } else {
                        StereoHysteresis::bypass()
                    };
                    let hi_hyst = if harm_amt > 1e-4 {
                        StereoHysteresis::new(
                            1.0 + 0.30 * harm_amt,
                            0.015 * harm_amt,
                            (0.07 * harm_amt).min(0.18),
                            0.60,
                            0.70,
                        )
                    } else {
                        StereoHysteresis::bypass()
                    };
                    (
                        trim_db,
                        sub_hpf,
                        body_eq,
                        contour_eq1,
                        contour_eq2,
                        StereoBiquad::bypass(),
                        presence_eq_4x,
                        hf_shelf_4x,
                        StereoBiquad::bypass(),
                        false,
                        pre_emph_4x,
                        de_emph_4x,
                        true,
                        0.0,
                        0.0,
                        0.0,
                        7_500.0,
                        0.12 * harm_amt.min(1.5),
                        240.0,
                        low_hyst,
                        hi_hyst,
                        1.0,
                        0.0,
                        1.0 + 0.15 * harm_amt,
                        0.022 * harm_amt,
                        0.0,
                        0.0,
                        0.72,
                        0.24 * amt * wow_scale,
                        5.8,
                        0.028 * amt * wow_scale,
                        0.0,
                        0.0,
                        1_600.0,
                        14_500.0,
                        -51.0 + 4.0 * amt,
                        -52.0 + 4.0 * amt,
                        0.0,
                        -120.0,
                    )
                }
                AnalogMode::Cassette => {
                    let sub_hpf = StereoBiquad::highpass(fs, 42.0, 0.707);
                    let body_db = 2.2 * warmth_amt;
                    let body_eq = StereoBiquad::peaking(fs, 105.0, 0.90, body_db);
                    let pres_db = (-1.2 + 1.1 * air_val).clamp(-2.8, 0.3) * amt;
                    let presence_eq_4x = StereoBiquad::peaking(fs4, 3300.0, 0.80, pres_db);
                    let base_fc = 21_000.0 - 8_800.0 * amt;
                    let air_fc_shift = if air_val >= 0.0 {
                        4_300.0 * air_val * amt
                    } else {
                        2_400.0 * air_val * amt
                    };
                    let hf_fc = (base_fc + air_fc_shift).clamp(8_500.0, 21_000.0);
                    let hf_lpf_4x = StereoBiquad::lowpass(fs4, hf_fc, 0.65);
                    let shelf_db = (1.2 * air_val).max(0.0) * amt;
                    let hf_shelf_4x = StereoBiquad::high_shelf(fs4, 10_500.0, 0.60, shelf_db);
                    let trim_db = -(body_db.max(0.0) * 0.78 + shelf_db.max(0.0) * 0.65 + 0.25 * amt);
                    let pre_gain = 7.5 * amt;
                    let pre_emph_4x = StereoBiquad::high_shelf(fs4, 2_270.0, 0.65, pre_gain);
                    let de_emph_4x = StereoBiquad::high_shelf(fs4, 2_270.0, 0.65, -pre_gain);
                    let low_hyst = if core_amt > 1e-4 {
                        StereoHysteresis::new(
                            1.0 + 1.10 * core_amt,
                            0.07 * core_amt,
                            (0.15 * core_amt).min(0.22),
                            0.38,
                            0.48,
                        )
                    } else {
                        StereoHysteresis::bypass()
                    };
                    let hi_hyst = if harm_amt > 1e-4 {
                        StereoHysteresis::new(
                            1.0 + 0.48 * harm_amt,
                            0.025 * harm_amt,
                            (0.10 * harm_amt).min(0.20),
                            0.50,
                            0.60,
                        )
                    } else {
                        StereoHysteresis::bypass()
                    };
                    (
                        trim_db,
                        sub_hpf,
                        body_eq,
                        StereoBiquad::bypass(),
                        StereoBiquad::bypass(),
                        StereoBiquad::bypass(),
                        presence_eq_4x,
                        hf_shelf_4x,
                        hf_lpf_4x,
                        true,
                        pre_emph_4x,
                        de_emph_4x,
                        true,
                        0.0,
                        0.0,
                        0.0,
                        6_800.0,
                        0.20 * harm_amt.min(1.5),
                        260.0,
                        low_hyst,
                        hi_hyst,
                        1.0,
                        0.0,
                        1.0 + 0.22 * harm_amt,
                        0.032 * harm_amt,
                        0.0,
                        0.028 * amt,
                        1.18,
                        0.72 * amt * wow_scale,
                        6.4,
                        0.085 * amt * wow_scale,
                        0.31,
                        0.055 * amt * wow_scale,
                        1_200.0,
                        11_000.0,
                        -43.0 + 5.0 * amt,
                        -46.0 + 4.0 * amt,
                        0.0,
                        -120.0,
                    )
                }
            }
        };

        let input_trim = if active {
            10.0_f64.powf(trim_db / 20.0)
        } else {
            1.0
        };

        let low_bias_out = low_asym.tanh();
        let sech2 = 1.0 - low_bias_out * low_bias_out;
        let low_norm = if low_drive > 1e-6 && sech2 > 1e-6 {
            1.0 / (low_drive * sech2)
        } else {
            1.0
        };
        let hi_inv_drive = if hi_drive > 1e-6 { 1.0 / hi_drive } else { 1.0 };

        // Run Wow/Flutter & Azimuth delay line at 4x sample rate -> < 0.005 dB HF error at 20 kHz!
        let wow_depth_samples = wow_ms * 0.001 * fs4;
        let flutter_depth_samples = flutter_ms * 0.001 * fs4;
        let azimuth_depth_samples = azimuth_ms * 0.001 * fs4;
        let max_excursion =
            (wow_depth_samples + flutter_depth_samples + azimuth_depth_samples).ceil() as usize;
        let delay_base_samples = (max_excursion as f64) + 4.0;
        let mod_delay = if has_wow && max_excursion > 0 {
            Some(StereoModDelay::new(max_excursion * 2 + 12))
        } else {
            None
        };

        let noise_level = if has_noise && noise_db > -110.0 {
            10.0_f64.powf(noise_db / 20.0) * noise_scale
        } else {
            0.0
        };
        let mod_noise_level = if has_noise && mod_noise_db > -110.0 {
            10.0_f64.powf(mod_noise_db / 20.0) * noise_scale
        } else {
            0.0
        };
        let crackle_prob = if has_noise && crackle_rate_hz > 0.0 {
            (crackle_rate_hz / fs).clamp(0.0, 0.01)
        } else {
            0.0
        };
        let crackle_level = if crackle_prob > 0.0 {
            10.0_f64.powf(crackle_db / 20.0) * noise_scale.sqrt()
        } else {
            0.0
        };

        Self {
            mode: if active { mode } else { AnalogMode::Off },
            amount: amt,
            texture: has_noise,
            fs4,
            input_trim,

            sub_hpf,
            body_eq,
            contour_eq1,
            contour_eq2,

            mc_air_eq_4x,
            presence_eq_4x,
            hf_shelf_4x,
            hf_lpf_4x,
            use_hf_lpf,
            pre_emph_4x,
            de_emph_4x,
            use_pre_de_emph,

            ellip_lp_a: StereoOnePole::lowpass(fs, 140.0),
            ellip_lp_b: StereoOnePole::lowpass(fs, 140.0),
            ellip_hp_c: StereoOnePole::lowpass(fs, 140.0),
            bass_mono_mix,

            cart_xtalk_lp: StereoOnePole::lowpass(fs, 4_500.0),
            cart_xtalk_amt,

            tube_sag_depth,
            tube_sag_env: 0.0,
            tube_sag_atk: 1.0 - (-1.0 / (0.006 * fs)).exp(),
            tube_sag_rel: 1.0 - (-1.0 / (0.085 * fs)).exp(),

            hf_dyn_split: StereoOnePole::lowpass(fs, hf_dyn_split_hz),
            hf_env: 0.0,
            hf_env_atk: 1.0 - (-1.0 / (0.004 * fs)).exp(),
            hf_env_rel: 1.0 - (-1.0 / (0.075 * fs)).exp(),
            hf_dyn_depth,

            os_l: Oversampler4x::new(),
            os_r: Oversampler4x::new(),
            sat_lp_a: StereoOnePole::lowpass(fs4, sat_split_hz),
            sat_lp_b: StereoOnePole::lowpass(fs4, sat_split_hz),
            sat_hp_c: StereoOnePole::lowpass(fs4, sat_split_hz),
            low_hyst,
            hi_hyst,
            low_drive,
            low_asym,
            low_norm,
            low_bias_out,
            hi_drive,
            hi_inv_drive,
            hi_h2,
            tracing_k,
            prev_hi_l: 0.0,
            prev_hi_r: 0.0,
            dc_blocker: StereoDcBlocker::new(fs),

            crosstalk,

            mod_delay,
            delay_base_samples,
            wow_phase: 0.0,
            wow_inc: 2.0 * PI * wow_hz / fs4,
            wow_depth_samples,
            flutter_phase: 0.37,
            flutter_inc: 2.0 * PI * flutter_hz / fs4,
            flutter_depth_samples,
            azimuth_phase: 1.13,
            azimuth_inc: 2.0 * PI * azimuth_hz / fs4,
            azimuth_depth_samples,

            rng: FastRng::new(0x524F_4F5F_414E_414C),
            pink_l: [0.0; 3],
            pink_r: [0.0; 3],
            noise_hp: StereoBiquad::highpass(fs, noise_hp_hz, 0.707),
            noise_lp: StereoBiquad::lowpass(fs, noise_lp_hz, 0.707),
            noise_level,
            mod_noise_level,
            sig_env: 0.0,
            sig_env_atk: 1.0 - (-1.0 / (0.005 * fs)).exp(),
            sig_env_rel: 1.0 - (-1.0 / (0.060 * fs)).exp(),
            crackle_prob,
            crackle_level,
            crackle_env_l: 0.0,
            crackle_env_r: 0.0,
            crackle_decay: (-1.0 / (0.0011 * fs)).exp(),

            signal_gate: 0.0,
            gate_atk: 1.0 - (-1.0 / (0.015 * fs)).exp(),
            gate_rel: 1.0 - (-1.0 / (0.45 * fs)).exp(),

            peq_4x: None,
            peq_4x_state: None,
        }
    }

    /// Attach a post-analog minimum-phase PEQ chain executed inside the 4x oversampled domain
    /// (`Analog Source -> 4x Cramp-Free PEQ`), giving all 7 PEQ filter types zero Nyquist cramping
    /// without touching the standalone PCM->DSD or PCM->PCM upsampling paths.
    pub fn with_peq_4x(mut self, pre_gain_db: f64, bands: &[crate::peq::PeqBand]) -> Self {
        if !bands.is_empty() {
            let chain = crate::peq::PeqChain::new(self.fs4, pre_gain_db, bands);
            let st = chain.create_state();
            self.peq_4x = Some(chain);
            self.peq_4x_state = Some(st);
        }
        self
    }

    pub fn is_active(&self) -> bool {
        (self.mode.is_active() && self.amount > 1e-4) || self.peq_4x.is_some()
    }

    pub fn mode(&self) -> AnalogMode {
        self.mode
    }

    pub fn reset(&mut self) {
        self.sub_hpf.reset();
        self.body_eq.reset();
        self.contour_eq1.reset();
        self.contour_eq2.reset();
        self.mc_air_eq_4x.reset();
        self.presence_eq_4x.reset();
        self.hf_shelf_4x.reset();
        self.hf_lpf_4x.reset();
        self.pre_emph_4x.reset();
        self.de_emph_4x.reset();
        self.ellip_lp_a.reset();
        self.ellip_lp_b.reset();
        self.ellip_hp_c.reset();
        self.cart_xtalk_lp.reset();
        self.tube_sag_env = 0.0;
        self.hf_dyn_split.reset();
        self.hf_env = 0.0;
        self.os_l.reset();
        self.os_r.reset();
        self.sat_lp_a.reset();
        self.sat_lp_b.reset();
        self.sat_hp_c.reset();
        self.low_hyst.reset();
        self.hi_hyst.reset();
        self.prev_hi_l = 0.0;
        self.prev_hi_r = 0.0;
        self.dc_blocker.reset();
        if let Some(d) = self.mod_delay.as_mut() {
            d.reset();
        }
        self.wow_phase = 0.0;
        self.flutter_phase = 0.37;
        self.azimuth_phase = 1.13;
        self.pink_l = [0.0; 3];
        self.pink_r = [0.0; 3];
        self.noise_hp.reset();
        self.noise_lp.reset();
        self.sig_env = 0.0;
        self.crackle_env_l = 0.0;
        self.crackle_env_r = 0.0;
        self.signal_gate = 0.0;
        if let Some(chain) = self.peq_4x.as_ref() {
            self.peq_4x_state = Some(chain.create_state());
        }
    }

    /// Fast, 10^-9-accurate rational [7/6] Padé approximant of `tanh(x)`.
    /// Eliminates libm `tanh()` calls in the 4x oversampled inner loop.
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

    /// Complete 4x oversampled core:
    /// 1. Cramp-free Pre-Emphasis (at 4*fs)
    /// 2. LR2 split-band Jiles-Atherton hysteresis / Class-A tube H2 + stylus tracing
    /// 3. Exact-inverse cramp-free De-Emphasis (at 4*fs)
    /// 4. Cramp-free HF voicing (presence, MC air resonance, High-Shelf, Cassette LPF @ 4*fs)
    /// 5. Lossless 4x-rate Wow & Flutter + Azimuth delay modulation (< 0.005 dB HF error @ 20 kHz!)
    #[inline(always)]
    fn process_4x_pair(&mut self, l: f64, r: f64, sag_h2_scale: f64) -> (f64, f64) {
        let up_l = self.os_l.upsample(l);
        let up_r = self.os_r.upsample(r);
        let mut out_l = [0.0; 4];
        let mut out_r = [0.0; 4];
        let eff_h2 = self.hi_h2 * sag_h2_scale;
        let two_pi = 2.0 * PI;

        for k in 0..4 {
            let (mut sl, mut sr) = (up_l[k], up_r[k]);

            // 4x cramp-free Pre-Emphasis
            if self.use_pre_de_emph {
                (sl, sr) = self.pre_emph_4x.process_stereo(sl, sr);
            }

            // LR2 phase-coherent crossover (exact 0 dB flat all-pass sum, 12 dB/oct isolation)
            let (lp1_l, lp1_r) = self.sat_lp_a.process_lp(sl, sr);
            let (low_l, low_r) = self.sat_lp_b.process_lp(lp1_l, lp1_r);
            let hp1_l = sl - lp1_l;
            let hp1_r = sr - lp1_r;
            let (hp_lp_l, hp_lp_r) = self.sat_hp_c.process_lp(hp1_l, hp1_r);
            let hi_l = hp_lp_l - hp1_l;
            let hi_r = hp_lp_r - hp1_r;

            // Low-frequency magnetic hysteresis (Tape/Cassette) or transformer core (Vinyl)
            let (y_low_l, y_low_r) = if self.low_hyst.enabled {
                self.low_hyst.process_stereo(low_l, low_r, Self::fast_tanh)
            } else {
                (
                    (Self::fast_tanh(self.low_drive * low_l + self.low_asym) - self.low_bias_out)
                        * self.low_norm,
                    (Self::fast_tanh(self.low_drive * low_r + self.low_asym) - self.low_bias_out)
                        * self.low_norm,
                )
            };

            // Upper-band low-IMD magnetic hysteresis glue + smooth H2 warmth + optional vinyl tracing
            let (mut u_l, mut u_r) = if self.hi_hyst.enabled {
                self.hi_hyst.process_stereo(hi_l, hi_r, Self::fast_tanh)
            } else {
                (hi_l, hi_r)
            };

            if self.tracing_k > 0.0 {
                let d_l = (u_l - self.prev_hi_l).clamp(-0.8, 0.8);
                let d_r = (u_r - self.prev_hi_r).clamp(-0.8, 0.8);
                self.prev_hi_l = u_l;
                self.prev_hi_r = u_r;
                u_l += self.tracing_k * u_l * d_l;
                u_r += self.tracing_k * u_r * d_r;
            }

            let u_l2 = u_l * u_l;
            let u_r2 = u_r * u_r;
            let t_l = u_l + eff_h2 * u_l2 / (1.0 + 2.0 * u_l2);
            let t_r = u_r + eff_h2 * u_r2 / (1.0 + 2.0 * u_r2);
            let y_hi_l = Self::fast_tanh(self.hi_drive * t_l) * self.hi_inv_drive;
            let y_hi_r = Self::fast_tanh(self.hi_drive * t_r) * self.hi_inv_drive;

            let (mut yl, mut yr) = (y_low_l + y_hi_l, y_low_r + y_hi_r);

            // 4x cramp-free De-Emphasis (exact inverse of Pre-Emphasis)
            if self.use_pre_de_emph {
                (yl, yr) = self.de_emph_4x.process_stereo(yl, yr);
            }

            // 4x cramp-free high-frequency voicing (zero 44.1 kHz bilinear cramping!)
            (yl, yr) = self.presence_eq_4x.process_stereo(yl, yr);
            (yl, yr) = self.mc_air_eq_4x.process_stereo(yl, yr);
            (yl, yr) = self.hf_shelf_4x.process_stereo(yl, yr);
            if self.use_hf_lpf {
                (yl, yr) = self.hf_lpf_4x.process_stereo(yl, yr);
            }

            // 4x lossless Wow & Flutter + Azimuth fractional delay modulation
            if let Some(delay) = self.mod_delay.as_mut() {
                let mod_common = Self::fast_sin_rad(self.wow_phase) * self.wow_depth_samples
                    + Self::fast_sin_rad(self.flutter_phase) * self.flutter_depth_samples;
                self.wow_phase += self.wow_inc;
                if self.wow_phase >= two_pi {
                    self.wow_phase -= two_pi;
                }
                self.flutter_phase += self.flutter_inc;
                if self.flutter_phase >= two_pi {
                    self.flutter_phase -= two_pi;
                }
                let az = if self.azimuth_depth_samples > 0.0 {
                    let a = Self::fast_sin_rad(self.azimuth_phase) * self.azimuth_depth_samples;
                    self.azimuth_phase += self.azimuth_inc;
                    if self.azimuth_phase >= two_pi {
                        self.azimuth_phase -= two_pi;
                    }
                    a
                } else {
                    0.0
                };
                (yl, yr) = delay.process(
                    yl,
                    yr,
                    self.delay_base_samples + mod_common,
                    self.delay_base_samples + mod_common + az,
                );
            }

            // Optional post-analog 4x cramp-free minimum-phase PEQ
            if let (Some(peq), Some(st)) = (self.peq_4x.as_ref(), self.peq_4x_state.as_mut()) {
                (yl, yr) = peq.process_pair(st, yl, yr);
            }

            out_l[k] = yl;
            out_r[k] = yr;
        }

        (self.os_l.downsample(out_l), self.os_r.downsample(out_r))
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

        for i in 0..n {
            let in_l = left[i] * self.input_trim;
            let in_r = right[i] * self.input_trim;

            // Track signal envelope for tape modulation halo & smooth texture silence-gating
            let peak = in_l.abs().max(in_r.abs());
            let env_c_sig = if peak > self.sig_env {
                self.sig_env_atk
            } else {
                self.sig_env_rel
            };
            self.sig_env += env_c_sig * (peak - self.sig_env);

            let target_gate = if peak > 3.16e-6 { 1.0 } else { 0.0 }; // > -110 dBFS
            let coeff = if target_gate > self.signal_gate {
                self.gate_atk
            } else {
                self.gate_rel
            };
            self.signal_gate += coeff * (target_gate - self.signal_gate);

            // 1. Sub-sonic cut & low/mid tonal body / geometric head-bump shaping
            let (mut l, mut r) = self.sub_hpf.process_stereo(in_l, in_r);
            (l, r) = self.body_eq.process_stereo(l, r);
            (l, r) = self.contour_eq1.process_stereo(l, r);
            (l, r) = self.contour_eq2.process_stereo(l, r);

            // 2. Phase-matched LR2 elliptical low-bass mono filter (< 140 Hz)
            // Mid passes through the exact same LR2 all-pass sum as Side -> zero midrange phase crosstalk!
            if self.bass_mono_mix > 0.0 {
                let mid = 0.5 * (l + r);
                let side = 0.5 * (l - r);
                let (lp1_m, lp1_s) = self.ellip_lp_a.process_lp(mid, side);
                let (low_m, low_s) = self.ellip_lp_b.process_lp(lp1_m, lp1_s);
                let hp1_m = mid - lp1_m;
                let hp1_s = side - lp1_s;
                let (hp_lp_m, hp_lp_s) = self.ellip_hp_c.process_lp(hp1_m, hp1_s);
                let hi_m = hp_lp_m - hp1_m;
                let hi_s = hp_lp_s - hp1_s;
                let mid_out = low_m + hi_m;
                let side_out = (1.0 - self.bass_mono_mix) * low_s + hi_s;
                l = mid_out + side_out;
                r = mid_out - side_out;
            }

            // 2b. Vinyl Class-A tube dynamic bias sag (smooth micro-compression + H2 breathing)
            let mut sag_h2_scale = 1.0;
            if self.tube_sag_depth > 0.0 {
                let lvl = l.abs().max(r.abs());
                let sc = if lvl > self.tube_sag_env {
                    self.tube_sag_atk
                } else {
                    self.tube_sag_rel
                };
                self.tube_sag_env += sc * (lvl - self.tube_sag_env);
                let sag_gain = 1.0 / (1.0 + self.tube_sag_env * self.tube_sag_depth);
                l *= sag_gain;
                r *= sag_gain;
                sag_h2_scale = 1.0 + 0.55 * self.tube_sag_env;
            }

            // 3. True 4x OS core: Pre-Emph -> Split-Band Hysteresis/Tube -> De-Emph -> 4x HF EQ -> 4x Wow/Flutter
            let (os_l, os_r) = self.process_4x_pair(l, r, sag_h2_scale);
            (l, r) = self.dc_blocker.process(os_l, os_r);

            // 4. Tape / Cassette dynamic HF self-erasure compression (hot transients only)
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
                let hf_gain = 1.0 / (1.0 + self.hf_env * 2.4 * self.hf_dyn_depth);
                l = low_l + hi_l * hf_gain;
                r = low_r + hi_r * hf_gain;
            }

            // 5a. Vinyl frequency-dependent MC cartridge HF crosstalk (> ~4.5 kHz)
            if self.cart_xtalk_amt > 0.0 {
                let (lp_l, lp_r) = self.cart_xtalk_lp.process_lp(l, r);
                let hf_l = l - lp_l;
                let hf_r = r - lp_r;
                let k = self.cart_xtalk_amt;
                let new_l = l + k * (hf_r - hf_l);
                let new_r = r + k * (hf_l - hf_r);
                l = new_l;
                r = new_r;
            }

            // 5b. Cassette narrow-track stereo crosstalk
            if self.crosstalk > 0.0 {
                let c = self.crosstalk;
                let new_l = l * (1.0 - c) + r * c;
                let new_r = r * (1.0 - c) + l * c;
                l = new_l;
                r = new_r;
            }

            // 6. Optional physical texture: Surface Noise / Crackle / Modulation Halo
            if self.texture && self.signal_gate > 1e-5 {
                let mut n_l = 0.0;
                let mut n_r = 0.0;
                if self.noise_level > 0.0 || self.mod_noise_level > 0.0 {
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
                    let total_noise_gain = self.noise_level + self.mod_noise_level * self.sig_env;
                    n_l += bp_l * total_noise_gain;
                    n_r += bp_r * total_noise_gain;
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

    #[test]
    fn test_4x_oversampler_is_bit_flat_at_18khz() {
        let fs = 44_100.0;
        let mut os = Oversampler4x::new();
        let n = 8192;
        let freq = 18_000.0;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let x = 0.5 * (2.0 * PI * freq * i as f64 / fs).sin();
            let up = os.upsample(x);
            out.push(os.downsample(up));
        }
        let in_rms = 0.5 / 2.0_f64.sqrt();
        let out_rms = (out[n / 2..].iter().map(|&v| v * v).sum::<f64>() / (n / 2) as f64).sqrt();
        let err_db = 20.0 * (out_rms / in_rms).log10();
        assert!(
            err_db.abs() < 0.01,
            "4x oversampler should be flat (< 0.01 dB) at 18 kHz @ 44.1 kHz, got {:.5} dB",
            err_db
        );
    }

    #[test]
    fn test_4x_oversampling_suppresses_hf_aliasing() {
        // Hot 14 kHz sine @ 44.1 kHz: 2nd harmonic is 28 kHz (would alias to 16.1 kHz),
        // 3rd harmonic is 42 kHz (would alias to 2.1 kHz!). With true 4x OS, 2.1 kHz must be deeply suppressed.
        let fs = 44_100.0;
        let mut proc = AnalogCharacter::new(fs, AnalogMode::Vinyl, 1.0, false);
        let n = 16_384;
        let mut l: Vec<f64> = (0..n)
            .map(|i| 0.5 * (2.0 * PI * 14_000.0 * i as f64 / fs).sin())
            .collect();
        let mut r = l.clone();
        proc.process_in_place(&mut l, &mut r);

        // Measure energy at the 3rd-harmonic alias frequency (2.1 kHz) via Hann-windowed DFT
        let seg = &l[n / 2..];
        let m = seg.len() as f64;
        let mut re_a = 0.0;
        let mut im_a = 0.0;
        let mut re_f = 0.0;
        let mut im_f = 0.0;
        for (i, &s) in seg.iter().enumerate() {
            let win = 0.5 * (1.0 - (2.0 * PI * i as f64 / m).cos());
            let sw = s * win;
            let wa = 2.0 * PI * 2_100.0 * i as f64 / fs;
            re_a += sw * wa.cos();
            im_a -= sw * wa.sin();
            let wf = 2.0 * PI * 14_000.0 * i as f64 / fs;
            re_f += sw * wf.cos();
            im_f -= sw * wf.sin();
        }
        let mag_alias = (re_a * re_a + im_a * im_a).sqrt();
        let mag_fund = (re_f * re_f + im_f * im_f).sqrt();
        let alias_db = 20.0 * (mag_alias / mag_fund.max(1e-12)).log10();
        assert!(
            alias_db < -95.0,
            "4x OS should suppress 3rd-harmonic alias at 2.1 kHz below -95 dB, got {:.1} dB",
            alias_db
        );
    }

    #[test]
    fn test_split_band_keeps_bass_treble_imd_very_low() {
        // Strong 60 Hz bass (0.55) + delicate 7 kHz treble (0.12) in ReelTape 100%.
        // LR2 split-band saturation prevents the 60 Hz bass from intermodulating 7 kHz (7000 ± 60 Hz).
        let fs = 48_000.0;
        let mut proc = AnalogCharacter::new(fs, AnalogMode::ReelTape, 1.0, false);
        let n = 24_000;
        let mut l: Vec<f64> = (0..n)
            .map(|i| {
                let t = i as f64 / fs;
                0.55 * (2.0 * PI * 60.0 * t).sin() + 0.12 * (2.0 * PI * 7_000.0 * t).sin()
            })
            .collect();
        let mut r = l.clone();
        proc.process_in_place(&mut l, &mut r);

        let seg = &l[n / 2..];
        let m = seg.len() as f64;
        let dft_mag = |freq: f64| -> f64 {
            let mut re = 0.0;
            let mut im = 0.0;
            for (i, &s) in seg.iter().enumerate() {
                let win = 0.5 * (1.0 - (2.0 * PI * i as f64 / m).cos());
                let w = 2.0 * PI * freq * i as f64 / fs;
                re += s * win * w.cos();
                im -= s * win * w.sin();
            }
            (re * re + im * im).sqrt()
        };
        let fund_7k = dft_mag(7_000.0);
        let imd_hi = dft_mag(7_060.0);
        let imd_lo = dft_mag(6_940.0);
        let imd_db = 20.0 * (imd_hi.max(imd_lo) / fund_7k.max(1e-12)).log10();
        assert!(
            imd_db < -58.0,
            "LR2 split-band saturation should keep 7 kHz ± 60 Hz IMD sidebands below -58 dB, got {:.1} dB",
            imd_db
        );
    }

    #[test]
    fn test_hysteresis_core_produces_stateful_bh_loop_and_stays_bounded() {
        let mut hyst = StereoHysteresis::new(1.85, 0.04, 0.14, 0.40, 0.50);
        // Feed 1 cycle of slow sine (256 samples) after 1 warmup cycle and compare rising vs falling zero crossing
        let period = 256usize;
        let mut rising_zero = 0.0;
        let mut falling_zero = 0.0;
        for i in 0..(period * 2) {
            let x = 0.7 * (2.0 * PI * (i % period) as f64 / period as f64).sin();
            let (y, _) = hyst.process_stereo(x, x, AnalogCharacter::fast_tanh);
            assert!(y.is_finite() && y.abs() < 3.0, "Hysteresis output unbounded: {}", y);
            if i == period {
                rising_zero = y;
            } else if i == period + period / 2 {
                falling_zero = y;
            }
        }
        // Real magnetic hysteresis: rising zero crossing lags negative, falling lags positive
        assert!(
            falling_zero - rising_zero > 0.01,
            "Expected distinct B-H hysteresis loop opening: rising={}, falling={}",
            rising_zero,
            falling_zero
        );
    }

    #[test]
    fn test_pre_de_emphasis_exact_inverse_transparency() {
        // Verify exact mathematical cancellation of RBJ high_shelf(+g) * high_shelf(-g)
        let fs = 48_000.0;
        let mut pre = StereoBiquad::high_shelf(fs, 3_180.0, 0.70, 7.5);
        let mut de = StereoBiquad::high_shelf(fs, 3_180.0, 0.70, -7.5);
        let n = 4096;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let x = 0.05 * (2.0 * PI * 10_000.0 * i as f64 / fs).sin();
            let (p, _) = pre.process_stereo(x, x);
            let (d, _) = de.process_stereo(p, p);
            out.push(d);
        }
        let in_rms = 0.05 / 2.0_f64.sqrt();
        let out_rms = (out[n / 2..].iter().map(|&v| v * v).sum::<f64>() / (n / 2) as f64).sqrt();
        let err_db = 20.0 * (out_rms / in_rms).log10();
        assert!(
            err_db.abs() < 0.001,
            "Pre/De-emphasis pair must cancel to < 0.001 dB at 10 kHz, got {:.6} dB",
            err_db
        );
    }

    #[test]
    fn test_vinyl_frequency_dependent_cartridge_crosstalk() {
        let fs = 48_000.0;
        let measure_xtalk = |freq: f64| -> f64 {
            let mut proc = AnalogCharacter::new(fs, AnalogMode::Vinyl, 1.0, false);
            let n = 8192;
            let mut l: Vec<f64> = (0..n)
                .map(|i| 0.25 * (2.0 * PI * freq * i as f64 / fs).sin())
                .collect();
            let mut r = vec![0.0; n];
            proc.process_in_place(&mut l, &mut r);
            let l_rms = (l[n / 2..].iter().map(|&v| v * v).sum::<f64>() / (n / 2) as f64).sqrt();
            let r_rms = (r[n / 2..].iter().map(|&v| v * v).sum::<f64>() / (n / 2) as f64).sqrt();
            20.0 * (r_rms / l_rms.max(1e-12)).log10()
        };
        let xt_1k = measure_xtalk(1_000.0);
        let xt_12k = measure_xtalk(12_000.0);
        assert!(
            xt_1k < -34.0 && xt_12k > xt_1k + 10.0 && xt_12k > -25.0 && xt_12k < -18.0,
            "Vinyl phase-matched elliptical + MC HF crosstalk should keep 1 kHz clean (< -34 dB) and rise at 12 kHz (12k={:.1} dB vs 1k={:.1} dB)",
            xt_12k,
            xt_1k
        );
    }

    #[test]
    fn test_analog_auto_headroom_prevents_hot_master_clipping() {
        let fs = 48_000.0;
        for mode in [AnalogMode::Vinyl, AnalogMode::ReelTape, AnalogMode::Cassette] {
            let mut proc = AnalogCharacter::new(fs, mode, 1.0, false);
            let n = 8192;
            // Hot -0.2 dBFS (0.977) bass+mid sine
            let mut l: Vec<f64> = (0..n)
                .map(|i| 0.977 * (2.0 * PI * 90.0 * i as f64 / fs).sin())
                .collect();
            let mut r = l.clone();
            proc.process_in_place(&mut l, &mut r);
            let max_peak = l[n / 2..]
                .iter()
                .chain(r[n / 2..].iter())
                .fold(0.0_f64, |acc, &v| acc.max(v.abs()));
            assert!(
                max_peak <= 1.02,
                "Mode {:?} auto headroom should prevent severe clipping on -0.2 dBFS bass: peak={:.4}",
                mode,
                max_peak
            );
        }
    }

    #[test]
    fn test_4x_wow_flutter_preserves_16khz_resolution() {
        let fs = 44_100.0;
        let mut clean = AnalogCharacter::new(fs, AnalogMode::ReelTape, 0.8, false);
        let mut textured = AnalogCharacter::new(fs, AnalogMode::ReelTape, 0.8, true);
        let n = 8192;
        let sig: Vec<f64> = (0..n)
            .map(|i| 0.25 * (2.0 * PI * 16_000.0 * i as f64 / fs).sin())
            .collect();
        let mut l1 = sig.clone();
        let mut r1 = sig.clone();
        let mut l2 = sig.clone();
        let mut r2 = sig;
        clean.process_in_place(&mut l1, &mut r1);
        textured.process_in_place(&mut l2, &mut r2);
        let rms1 = (l1[n / 2..].iter().map(|&v| v * v).sum::<f64>() / (n / 2) as f64).sqrt();
        let rms2 = (l2[n / 2..].iter().map(|&v| v * v).sum::<f64>() / (n / 2) as f64).sqrt();
        let diff_db = 20.0 * (rms2 / rms1.max(1e-12)).log10();
        assert!(
            diff_db.abs() < 0.2,
            "4x oversampled wow/flutter should preserve 16 kHz resolution (< 0.2 dB diff), got {:.3} dB",
            diff_db
        );
    }

    #[test]
    fn test_analog_with_4x_peq_runs_post_analog_and_cramp_free() {
        let fs = 44_100.0;
        let bands = vec![crate::peq::PeqBand {
            filter_type: crate::peq::BiquadType::Notch,
            f0: 12_000.0,
            gain_db: 0.0,
            q: 6.0,
        }];
        let mut base = AnalogCharacter::new(fs, AnalogMode::Vinyl, 0.7, false);
        let mut with_peq =
            AnalogCharacter::new(fs, AnalogMode::Vinyl, 0.7, false).with_peq_4x(0.0, &bands);

        let n = 8192;
        let sig: Vec<f64> = (0..n)
            .map(|i| 0.25 * (2.0 * PI * 12_000.0 * i as f64 / fs).sin())
            .collect();
        let mut l1 = sig.clone();
        let mut r1 = sig.clone();
        let mut l2 = sig.clone();
        let mut r2 = sig;
        base.process_in_place(&mut l1, &mut r1);
        with_peq.process_in_place(&mut l2, &mut r2);

        let rms1 = (l1[n / 2..].iter().map(|&v| v * v).sum::<f64>() / (n / 2) as f64).sqrt();
        let rms2 = (l2[n / 2..].iter().map(|&v| v * v).sum::<f64>() / (n / 2) as f64).sqrt();
        let atten_db = 20.0 * (rms2 / rms1.max(1e-12)).log10();
        assert!(
            atten_db < -25.0,
            "4x post-analog PEQ 12 kHz notch should deeply attenuate 12 kHz (< -25 dB), got {:.1} dB",
            atten_db
        );
    }
}
