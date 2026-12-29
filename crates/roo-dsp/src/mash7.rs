//! Pipelined two-stage MASH 7th-order sigma-delta modulator (`MASH-7`).
//!
//! Architecture (4-thread stereo pipelined: L/R each run Stage 1+FIR concurrently with Stage 2):
//! 1. **Stage 1 (7th-order OSR-adaptive CIFF-7 loop)**: clean 7th-order base modulator
//!    with soft overload guard (`|x| <= 0.72` bit-transparent, asymptotic to `0.80`) and
//!    latch-up-free zero-reset on extreme overflow.
//! 2. **Inter-stage 63-tap symmetric Gaussian-windowed sinc lowpass FIR**: strictly linear
//!    phase (exact 31-sample group delay), unity DC gain, minimal time-domain ringing,
//!    AVX2+FMA 8-wide vectorized over L1-cache-resident tiles.
//! 3. **Delay-aligned Adaptive Error-Feedback (EC) path**: aligns the original input by 31
//!    samples to extract Stage 1's smoothed in-band residual `smoothed_s1 - delayed`, applying
//!    `EC_ALPHA = 0.045` negative feedback below -3 dBFS with smooth taper toward 0 dBFS.
//! 4. **Stage 2 (7th-order dual-band `M=4, L=32` 256-bit AVX2 Trellis + OSR-adaptive HP dither
//!    + per-byte `popcnt` DC balancer)**: runs concurrently on a dedicated companion thread via
//!    double-buffered `16384`-sample ping-pong chunks, hiding Stage 1 + FIR latency behind Stage 2.

use crate::dsd::{
    get_asdm7ec_super512_params_for_osr, isi_trellis_k_for_osr, Ciff7Coeffs, TerminalCost,
    CIFFR_7_C, ISI_MAX_H_TRELLIS, ISI_TARGET_TR_TRELLIS, ISI_TRELLIS_WEIGHT,
};
#[cfg(target_arch = "x86_64")]
use crate::dsd::{
    permute8_pd, select_top4_of_8_fast, select_top8_of_16_fast, BLEND_HI_LUT, LANE_PERM_64,
    Y_BIT_LUT, Y_MASK_LUT,
};
use std::f64::consts::PI;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

/// Number of inter-stage smoothing FIR taps (odd, strictly symmetric).
pub const MASH7_FIR_TAPS: usize = 63;
const MASH7_FIR_HALF: usize = MASH7_FIR_TAPS / 2; // 31 (exact integer group delay)
const MASH7_FIR_OVERLAP: usize = MASH7_FIR_TAPS - 1; // 62
const MASH7_TILE_LEN: usize = 2048; // L1/L2 cache tile size for Stage 1 + FIR

/// Pipeline chunk size for Stage 1+FIR -> Stage 2 double-buffered handoff (16384 samples = 2048 bytes).
pub const MASH7_PIPE_CHUNK: usize = 16_384;

/// Nominal error-feedback coupling weight between Stage 1 smoothed residual and Stage 2.
const EC_ALPHA: f64 = 0.045;

/// Input modulation scale matching SACD standard (0.48 -> -8.19 dBFS at -6 dBFS PCM).
const MASH7_INPUT_SCALE: f64 = 0.48;

/// Stage 2 OSR-adaptive Trellis beam width (`M = 8` at DSD64/128, `M = 4` at DSD256/512) and deep traceback (`L = 63`).
const MASH7_BEAM_WIDTH: usize = 4;
const MASH7_MAX_BEAM: usize = 8;
const MASH7_TRACEBACK: u32 = 63;

/// Output bit-ring capacity in bytes (28 * 8 = 224 bits) for DC-balancer watermark monitoring.
const RING_BYTES: usize = 28;
const DC_LOW: i64 = 32;
const DC_HIGH: i64 = 192;
const DC_INIT: i64 = 112;

/// Default construction seed for Left channel.
pub const MASH7_DEFAULT_SEED_L: u64 = 0x9E37_79B9_7F4A_7C15;
/// Distinct decorrelated seed for Right channel.
pub const MASH7_DEFAULT_SEED_R: u64 = 0xBF58_476D_1CE4_E5B9;

/// OSR-adaptive integrator leak factor preventing DC drift without raising sub-20 Hz noise.
#[inline(always)]
pub fn dsd_integrator_leak_for_osr(osr: f64) -> f64 {
    let delta = (1e-6 * 64.0 / osr.max(64.0)).clamp(6.25e-8, 1e-6);
    1.0 - delta
}

/// Stage 1 OSR-adaptive 7th-order CIFF-7 coefficients (MASH-7 Design Manual Section 4.2).
pub fn get_mash7_stage1_params_for_osr(osr: f64) -> Ciff7Coeffs {
    let leak = dsd_integrator_leak_for_osr(osr);
    if osr >= 384.0 {
        Ciff7Coeffs {
            g1: 1.9437e-5,
            g2: 9.4667e-5,
            g3: 2.9441e-4,
            a: [1.388919, 1.223895, 1.003589, 0.595969, 0.380464, 0.162117, 0.072051],
            leak,
        }
    } else if osr >= 192.0 {
        Ciff7Coeffs {
            g1: 7.7748e-5,
            g2: 3.7867e-4,
            g3: 1.1776e-3,
            a: [1.389009, 1.223628, 1.002543, 0.594685, 0.378470, 0.161060, 0.070423],
            leak,
        }
    } else if osr >= 96.0 {
        Ciff7Coeffs {
            g1: 3.1099e-4,
            g2: 1.5146e-3,
            g3: 4.7103e-3,
            a: [1.389371, 1.222558, 0.998359, 0.589548, 0.370519, 0.156853, 0.064007],
            leak,
        }
    } else {
        Ciff7Coeffs {
            g1: 1.2439e-3,
            g2: 6.0581e-3,
            g3: 1.8839e-2,
            a: [1.390815, 1.218295, 0.981571, 0.568986, 0.339084, 0.140386, 0.039812],
            leak,
        }
    }
}

/// Stage 2 OSR-adaptive 7th-order Trellis coefficients (H_inf = 1.85 + TerminalCost<7>).
pub fn get_mash7_stage2_params_for_osr(osr: f64) -> (Ciff7Coeffs, TerminalCost<7>) {
    let (mut p, terminal) = get_asdm7ec_super512_params_for_osr(osr);
    p.leak = dsd_integrator_leak_for_osr(osr);
    (p, terminal)
}

/// Build the strictly symmetric 63-tap Gaussian-windowed sinc lowpass FIR
/// (`fc = 0.09 * fs`, `sigma = 0.38`, unity DC gain, minimal time-domain ringing).
pub fn mash7_fir_coeffs() -> &'static [f64; MASH7_FIR_TAPS] {
    static COEFFS: OnceLock<[f64; MASH7_FIR_TAPS]> = OnceLock::new();
    COEFFS.get_or_init(|| {
        let mut h = [0.0f64; MASH7_FIR_TAPS];
        let fc = 0.09_f64;
        let sigma = 0.38_f64;
        let half = MASH7_FIR_HALF as f64;
        let mut sum = 0.0;
        for i in 0..MASH7_FIR_TAPS {
            let n = i as f64 - half;
            let sinc = if i == MASH7_FIR_HALF {
                2.0 * fc
            } else {
                (2.0 * PI * fc * n).sin() / (PI * n)
            };
            let u = n / (sigma * half);
            let win = (-0.5 * u * u).exp();
            h[i] = sinc * win;
            sum += h[i];
        }
        for i in 0..=MASH7_FIR_HALF {
            let v = h[i] / sum;
            h[i] = v;
            h[MASH7_FIR_TAPS - 1 - i] = v;
        }
        h
    })
}

#[inline(always)]
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Fast register-local 2nd-order `(1 - z^-1)^2` high-pass triangular dither scaled by `scale`.
#[inline(always)]
fn next_hp_dither(rng: &mut [u64; 2], prev1: &mut f64, prev2: &mut f64, scale: f64) -> f64 {
    let mut s1 = rng[0];
    let s0 = rng[1];
    rng[0] = s0;
    s1 ^= s1 << 23;
    let s_new = s1 ^ s0 ^ (s1 >> 17) ^ (s0 >> 26);
    rng[1] = s_new;
    let r = s_new.wrapping_add(s0);
    let a = ((r >> 40) as i32 - (1 << 23)) as f64;
    let b = (((r >> 16) & 0x00FF_FFFF) as i32 - (1 << 23)) as f64;
    let cur = (a + b) * scale;
    let hp2 = (cur - 2.0 * *prev1 + *prev2) * 0.5773502691896258;
    *prev2 = *prev1;
    *prev1 = cur;
    hp2
}

#[inline(always)]
fn osr_dither_scale(osr: f64) -> f64 {
    let amp = if osr >= 384.0 {
        4.0e-5 // DSD512
    } else if osr >= 192.0 {
        1.0e-4 // DSD256
    } else if osr >= 96.0 {
        3.2e-4 // DSD128
    } else {
        1.1e-3 // DSD64
    };
    amp / (1u64 << 24) as f64
}

/// Soft overload guard dedicated to MASH-7:
/// 100% bit-transparent up to -2.85 dBFS (`|x| <= 0.72`, preserving clip-free -3 dBFS dynamics),
/// smoothly asymptotic to 0.80 for extreme 0 dBFS / inter-sample peaks.
#[inline(always)]
fn soft_knee_mash7(x: f64) -> f64 {
    let ax = x.abs();
    if ax <= 0.72 {
        x
    } else {
        let d = ax - 0.72;
        let out = 0.72 + (0.08 * d) / (0.08 + d);
        out.copysign(x)
    }
}

/// Adaptive error-feedback coupling: full `EC_ALPHA` below -3 dBFS (`|delayed| <= 0.34`),
/// smoothly tapering to 0.0 toward 0 dBFS so extreme peaks never destabilize Stage 2.
#[inline(always)]
fn adaptive_u2(delayed: f64, smoothed: f64) -> f64 {
    let ax = delayed.abs();
    let alpha = if ax <= 0.34 {
        EC_ALPHA
    } else if ax >= 0.44 {
        0.0
    } else {
        EC_ALPHA * (0.44 - ax) * 10.0
    };
    delayed - alpha * (smoothed - delayed)
}

#[derive(Clone, Copy)]
struct Ciff7Stage1 {
    s1: f64,
    s2: f64,
    s3: f64,
    s4: f64,
    s5: f64,
    s6: f64,
    s7: f64,
    y: f64,
}

impl Ciff7Stage1 {
    fn new() -> Self {
        Self {
            s1: 0.0, s2: 0.0, s3: 0.0, s4: 0.0,
            s5: 0.0, s6: 0.0, s7: 0.0, y: 0.0,
        }
    }

    #[inline(always)]
    fn reset_integrators(&mut self) {
        self.s1 = 0.0; self.s2 = 0.0; self.s3 = 0.0; self.s4 = 0.0;
        self.s5 = 0.0; self.s6 = 0.0; self.s7 = 0.0; self.y = 0.0;
    }
}

#[inline(always)]
fn step_ciff7_stage1(st: &mut Ciff7Stage1, u: f64, p: &Ciff7Coeffs) -> f64 {
    let leak = p.leak;
    st.s1 = st.s1.mul_add(leak, CIFFR_7_C[0] * (u - st.y));
    st.s2 = st.s2.mul_add(leak, CIFFR_7_C[1].mul_add(st.s1, -p.g1 * st.s3));
    st.s3 = st.s3.mul_add(leak, CIFFR_7_C[2] * st.s2);
    st.s4 = st.s4.mul_add(leak, CIFFR_7_C[3].mul_add(st.s3, -p.g2 * st.s5));
    st.s5 = st.s5.mul_add(leak, CIFFR_7_C[4] * st.s4);
    st.s6 = st.s6.mul_add(leak, CIFFR_7_C[5].mul_add(st.s5, -p.g3 * st.s7));
    st.s7 = st.s7.mul_add(leak, CIFFR_7_C[6] * st.s6);

    let sigma = p.a[6].mul_add(
        st.s7,
        p.a[5].mul_add(
            st.s6,
            p.a[4].mul_add(
                st.s5,
                p.a[3].mul_add(
                    st.s4,
                    p.a[2].mul_add(st.s3, p.a[1].mul_add(st.s2, p.a[0].mul_add(st.s1, u))),
                ),
            ),
        ),
    );
    let y = if !sigma.is_sign_negative() { 1.0 } else { -1.0 };
    st.y = y;
    y
}

#[inline(always)]
fn guard_ciff7_stage1(st: &mut Ciff7Stage1) {
    // Hard-reset instead of clamping so a 7th-order loop can never latch into limit-cycle hiss.
    const RESET_LIMIT: f64 = 5.5;
    if !(st.s1.abs() <= RESET_LIMIT && st.s7.abs() <= RESET_LIMIT && st.s7.is_finite()) {
        st.reset_integrators();
    }
}

#[derive(Clone, Copy)]
struct BeamPath7 {
    s1: f64,
    s2: f64,
    s3: f64,
    s4: f64,
    s5: f64,
    s6: f64,
    s7: f64,
    y: f64,
    cost: f64,
    bits: u64,
}

impl BeamPath7 {
    fn init_beam() -> [Self; MASH7_MAX_BEAM] {
        let dummy = Self {
            s1: 0.0, s2: 0.0, s3: 0.0, s4: 0.0,
            s5: 0.0, s6: 0.0, s7: 0.0, y: 0.0,
            cost: 1e20,
            bits: 0xAAAA_AAAA_AAAA_AAAA,
        };
        let mut b = [dummy; MASH7_MAX_BEAM];
        b[0].cost = 0.0;
        b
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2", enable = "fma")]
unsafe fn fir63_symmetric_avx2(ext: &[f64], out: &mut [f64], coeffs: &[f64; MASH7_FIR_TAPS]) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    const LAST: usize = MASH7_FIR_TAPS - 1;
    let center_c = _mm256_set1_pd(coeffs[MASH7_FIR_HALF]);
    let n = out.len();
    let ext_ptr = ext.as_ptr();
    let out_ptr = out.as_mut_ptr();
    let mut i = 0usize;

    while i + 8 <= n {
        let mut acc0 = _mm256_mul_pd(center_c, _mm256_loadu_pd(ext_ptr.add(i + MASH7_FIR_HALF)));
        let mut acc1 = _mm256_mul_pd(center_c, _mm256_loadu_pd(ext_ptr.add(i + 4 + MASH7_FIR_HALF)));
        for t in 0..MASH7_FIR_HALF {
            let c = _mm256_set1_pd(coeffs[t]);
            let s0 = _mm256_add_pd(
                _mm256_loadu_pd(ext_ptr.add(i + t)),
                _mm256_loadu_pd(ext_ptr.add(i + LAST - t)),
            );
            let s1 = _mm256_add_pd(
                _mm256_loadu_pd(ext_ptr.add(i + 4 + t)),
                _mm256_loadu_pd(ext_ptr.add(i + 4 + LAST - t)),
            );
            acc0 = _mm256_fmadd_pd(c, s0, acc0);
            acc1 = _mm256_fmadd_pd(c, s1, acc1);
        }
        _mm256_storeu_pd(out_ptr.add(i), acc0);
        _mm256_storeu_pd(out_ptr.add(i + 4), acc1);
        i += 8;
    }

    while i + 4 <= n {
        let mut acc = _mm256_mul_pd(center_c, _mm256_loadu_pd(ext_ptr.add(i + MASH7_FIR_HALF)));
        for t in 0..MASH7_FIR_HALF {
            let c = _mm256_set1_pd(coeffs[t]);
            let s = _mm256_add_pd(
                _mm256_loadu_pd(ext_ptr.add(i + t)),
                _mm256_loadu_pd(ext_ptr.add(i + LAST - t)),
            );
            acc = _mm256_fmadd_pd(c, s, acc);
        }
        _mm256_storeu_pd(out_ptr.add(i), acc);
        i += 4;
    }

    while i < n {
        let mut acc = coeffs[MASH7_FIR_HALF] * ext[i + MASH7_FIR_HALF];
        for t in 0..MASH7_FIR_HALF {
            acc = coeffs[t].mul_add(ext[i + t] + ext[i + LAST - t], acc);
        }
        out[i] = acc;
        i += 1;
    }
}

fn fir63_symmetric_scalar(ext: &[f64], out: &mut [f64], coeffs: &[f64; MASH7_FIR_TAPS]) {
    const LAST: usize = MASH7_FIR_TAPS - 1;
    let center_c = coeffs[MASH7_FIR_HALF];
    for (i, slot) in out.iter_mut().enumerate() {
        let mut acc = center_c * ext[i + MASH7_FIR_HALF];
        for t in 0..MASH7_FIR_HALF {
            acc = coeffs[t].mul_add(ext[i + t] + ext[i + LAST - t], acc);
        }
        *slot = acc;
    }
}

/// Self-contained Stage 2 state (can execute inline or on a dedicated companion thread).
struct Stage2Engine {
    beam2: [BeamPath7; MASH7_MAX_BEAM],
    s2_rng: [u64; 2],
    s2_prev_d: f64,
    s2_prev_d2: f64,
    isi_h: f64,
    ring_ones: [u8; RING_BYTES],
    ring_pos: usize,
    dc_acc: i64,
    acc: u8,
    bit_pos: u8,
    reset_count: u64,
}

impl Stage2Engine {
    fn new(seed: u64) -> Self {
        let mut h2 = seed ^ 0x94D0_49BB_1331_11EB;
        let r0 = splitmix64(&mut h2).max(1);
        let r1 = splitmix64(&mut h2).max(1);
        Self {
            beam2: BeamPath7::init_beam(),
            s2_rng: [r0, r1],
            s2_prev_d: 0.0,
            s2_prev_d2: 0.0,
            isi_h: 0.0,
            ring_ones: [4u8; RING_BYTES],
            ring_pos: 0,
            dc_acc: DC_INIT,
            acc: 0,
            bit_pos: 0,
            reset_count: 0,
        }
    }

    fn reset(&mut self) {
        self.beam2 = BeamPath7::init_beam();
        self.s2_prev_d = 0.0;
        self.s2_prev_d2 = 0.0;
        self.isi_h = 0.0;
        self.dc_acc = DC_INIT;
        self.ring_ones = [4u8; RING_BYTES];
        self.ring_pos = 0;
        self.acc = 0;
        self.bit_pos = 0;
    }

    fn process_u2(
        &mut self,
        u2_slice: &[f64],
        p2: &Ciff7Coeffs,
        terminal: &TerminalCost<7>,
        d_scale: f64,
        k_isi: f64,
        use_m8: bool,
        out_lsb: &mut [u8],
    ) -> usize {
        if !use_m8 {
            for p in self.beam2[MASH7_BEAM_WIDTH..].iter_mut() {
                p.cost = 1e20;
            }
        }
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            return if use_m8 {
                unsafe { self.process_u2_avx2_m8(u2_slice, p2, terminal, d_scale, k_isi, out_lsb) }
            } else {
                unsafe { self.process_u2_avx2(u2_slice, p2, terminal, d_scale, k_isi, out_lsb) }
            };
        }
        if use_m8 {
            self.process_u2_scalar_gen::<MASH7_MAX_BEAM>(u2_slice, p2, terminal, d_scale, k_isi, out_lsb)
        } else {
            self.process_u2_scalar_gen::<MASH7_BEAM_WIDTH>(u2_slice, p2, terminal, d_scale, k_isi, out_lsb)
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn process_u2_avx2(
        &mut self,
        u2_slice: &[f64],
        p2: &Ciff7Coeffs,
        terminal: &TerminalCost<7>,
        d_scale: f64,
        k_isi: f64,
        out_lsb: &mut [u8],
    ) -> usize {
        use std::arch::x86_64::*;

        let mut prev_ymask: usize = ((self.beam2[0].y >= 0.0) as usize)
            | (((self.beam2[1].y >= 0.0) as usize) << 1)
            | (((self.beam2[2].y >= 0.0) as usize) << 2)
            | (((self.beam2[3].y >= 0.0) as usize) << 3);

        let mut vs1 = _mm256_setr_pd(self.beam2[0].s1, self.beam2[1].s1, self.beam2[2].s1, self.beam2[3].s1);
        let mut vs2 = _mm256_setr_pd(self.beam2[0].s2, self.beam2[1].s2, self.beam2[2].s2, self.beam2[3].s2);
        let mut vs3 = _mm256_setr_pd(self.beam2[0].s3, self.beam2[1].s3, self.beam2[2].s3, self.beam2[3].s3);
        let mut vs4 = _mm256_setr_pd(self.beam2[0].s4, self.beam2[1].s4, self.beam2[2].s4, self.beam2[3].s4);
        let mut vs5 = _mm256_setr_pd(self.beam2[0].s5, self.beam2[1].s5, self.beam2[2].s5, self.beam2[3].s5);
        let mut vs6 = _mm256_setr_pd(self.beam2[0].s6, self.beam2[1].s6, self.beam2[2].s6, self.beam2[3].s6);
        let mut vs7 = _mm256_setr_pd(self.beam2[0].s7, self.beam2[1].s7, self.beam2[2].s7, self.beam2[3].s7);
        let mut vy = _mm256_setr_pd(self.beam2[0].y, self.beam2[1].y, self.beam2[2].y, self.beam2[3].y);
        let mut vcost = _mm256_setr_pd(
            self.beam2[0].cost.min(1e20),
            self.beam2[1].cost.min(1e20),
            self.beam2[2].cost.min(1e20),
            self.beam2[3].cost.min(1e20),
        );
        let mut vbits = _mm256_setr_epi64x(
            self.beam2[0].bits as i64,
            self.beam2[1].bits as i64,
            self.beam2[2].bits as i64,
            self.beam2[3].bits as i64,
        );

        let vleak = _mm256_set1_pd(p2.leak);
        let vc1 = _mm256_set1_pd(CIFFR_7_C[0]);
        let vc2 = _mm256_set1_pd(CIFFR_7_C[1]);
        let vc3 = _mm256_set1_pd(CIFFR_7_C[2]);
        let vc4 = _mm256_set1_pd(CIFFR_7_C[3]);
        let vc5 = _mm256_set1_pd(CIFFR_7_C[4]);
        let vc6 = _mm256_set1_pd(CIFFR_7_C[5]);
        let vc7 = _mm256_set1_pd(CIFFR_7_C[6]);
        let vg1 = _mm256_set1_pd(p2.g1);
        let vg2 = _mm256_set1_pd(p2.g2);
        let vg3 = _mm256_set1_pd(p2.g3);
        let va1 = _mm256_set1_pd(p2.a[0]);
        let va2 = _mm256_set1_pd(p2.a[1]);
        let va3 = _mm256_set1_pd(p2.a[2]);
        let va4 = _mm256_set1_pd(p2.a[3]);
        let va5 = _mm256_set1_pd(p2.a[4]);
        let va6 = _mm256_set1_pd(p2.a[5]);
        let va7 = _mm256_set1_pd(p2.a[6]);
        let vt = terminal.w.map(|row| row.map(|w| _mm256_set1_pd(w)));
        let vtb = terminal.b.map(|b| _mm256_set1_pd(b));
        let vfree = terminal.free.map(|v| _mm256_set1_pd(v));
        let vone = _mm256_set1_pd(1.0);
        let vzero = _mm256_setzero_pd();
        let vprune_cost = _mm256_set1_pd(1e20);
        let vsign_mask = _mm256_set1_pd(-0.0);
        let vreset_lim = _mm256_set1_pd(4.0);

        let mut pos_bits = [0u32; 4];
        let mut neg_bits = [0u32; 4];

        let mut rng = self.s2_rng;
        let mut prev_d = self.s2_prev_d;
        let mut prev_d2 = self.s2_prev_d2;
        let mut h_isi = self.isi_h;
        let mut ring_pos = self.ring_pos;
        let mut dc_acc = self.dc_acc;
        let mut acc = self.acc;
        let mut bit_pos = self.bit_pos;
        let mut written = 0usize;

        for &u2 in u2_slice {
            let dither = next_hp_dither(&mut rng, &mut prev_d, &mut prev_d2, d_scale);

            let vu = _mm256_set1_pd(u2);
            let s1_base = _mm256_mul_pd(vs1, vleak);
            let s2_base = _mm256_fnmadd_pd(vg1, vs3, _mm256_mul_pd(vs2, vleak));
            let s3_base = _mm256_mul_pd(vs3, vleak);
            let s4_base = _mm256_fnmadd_pd(vg2, vs5, _mm256_mul_pd(vs4, vleak));
            let s5_base = _mm256_mul_pd(vs5, vleak);
            let s6_base = _mm256_fnmadd_pd(vg3, vs7, _mm256_mul_pd(vs6, vleak));
            let s7_base = _mm256_mul_pd(vs7, vleak);

            let ns1 = _mm256_fmadd_pd(vc1, _mm256_sub_pd(vu, vy), s1_base);
            let ns2 = _mm256_fmadd_pd(vc2, ns1, s2_base);
            let ns3 = _mm256_fmadd_pd(vc3, ns2, s3_base);
            let ns4 = _mm256_fmadd_pd(vc4, ns3, s4_base);
            let ns5 = _mm256_fmadd_pd(vc5, ns4, s5_base);
            let ns6 = _mm256_fmadd_pd(vc6, ns5, s6_base);
            let ns7 = _mm256_fmadd_pd(vc7, ns6, s7_base);

            let sig_a = _mm256_fmadd_pd(va5, ns5, _mm256_fmadd_pd(va3, ns3, _mm256_fmadd_pd(va1, ns1, _mm256_set1_pd(u2 + dither))));
            let sig_b = _mm256_fmadd_pd(va6, ns6, _mm256_fmadd_pd(va4, ns4, _mm256_mul_pd(va2, ns2)));
            let sigma = _mm256_fmadd_pd(va7, ns7, _mm256_add_pd(sig_a, sig_b));

            let e_pos = _mm256_sub_pd(sigma, vone);
            let e_neg = _mm256_add_pd(sigma, vone);
            let vpen = _mm256_mul_pd(_mm256_set1_pd(ISI_TRELLIS_WEIGHT * h_isi), vy);
            let vc_pos = _mm256_add_pd(_mm256_fmadd_pd(e_pos, e_pos, vcost), _mm256_max_pd(_mm256_sub_pd(vzero, vpen), vzero));
            let vc_neg = _mm256_add_pd(_mm256_fmadd_pd(e_neg, e_neg, vcost), _mm256_max_pd(vpen, vzero));

            let mut vr_pos = vc_pos;
            let mut vr_neg = vc_neg;
            for ((w, b), free) in vt.iter().zip(vtb).zip(vfree) {
                let qa = _mm256_fmadd_pd(w[6], ns7, _mm256_fmadd_pd(w[4], ns5, _mm256_fmadd_pd(w[2], ns3, _mm256_fmadd_pd(w[0], ns1, _mm256_mul_pd(b, vu)))));
                let qb = _mm256_fmadd_pd(w[5], ns6, _mm256_fmadd_pd(w[3], ns4, _mm256_mul_pd(w[1], ns2)));
                let q = _mm256_add_pd(qa, qb);
                let q_pos = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_sub_pd(q, b)), free), vzero);
                let q_neg = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_add_pd(q, b)), free), vzero);
                vr_pos = _mm256_fmadd_pd(q_pos, q_pos, vr_pos);
                vr_neg = _mm256_fmadd_pd(q_neg, q_neg, vr_neg);
            }

            _mm_storeu_si128(pos_bits.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_pos)));
            _mm_storeu_si128(neg_bits.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_neg)));

            let w = select_top4_of_8_fast(pos_bits, neg_bits);
            let p0 = w[0] & 3;
            let p1_i = w[1] & 3;
            let p2_i = w[2] & 3;
            let p3_i = w[3] & 3;

            let vperm = _mm256_setr_epi64x(
                LANE_PERM_64[p0],
                LANE_PERM_64[p1_i],
                LANE_PERM_64[p2_i],
                LANE_PERM_64[p3_i],
            );
            vs1 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns1), vperm));
            vs2 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns2), vperm));
            vs3 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns3), vperm));
            vs4 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns4), vperm));
            vs5 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns5), vperm));
            vs6 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns6), vperm));
            vs7 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns7), vperm));

            let b0 = ((w[0] & 4) == 0) as usize;
            let b1 = ((w[1] & 4) == 0) as usize;
            let b2 = ((w[2] & 4) == 0) as usize;
            let b3 = ((w[3] & 4) == 0) as usize;
            let y_mask = b0 | (b1 << 1) | (b2 << 2) | (b3 << 3);
            vy = _mm256_loadu_pd(Y_MASK_LUT[y_mask].as_ptr());

            let head_flip = (b0 ^ ((prev_ymask >> p0) & 1)) as f64;
            prev_ymask = y_mask;
            h_isi = (h_isi + k_isi * (head_flip - ISI_TARGET_TR_TRELLIS))
                .clamp(-ISI_MAX_H_TRELLIS, ISI_MAX_H_TRELLIS);

            let vcp_perm = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(vc_pos), vperm));
            let vcn_perm = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(vc_neg), vperm));
            let vcost_sel = _mm256_blendv_pd(vcp_perm, vcn_perm, vy);

            let vbits_perm = _mm256_permutevar8x32_epi32(vbits, vperm);
            let vnew_bits = _mm256_loadu_si256(Y_BIT_LUT[y_mask].as_ptr() as *const __m256i);
            vbits = _mm256_or_si256(_mm256_add_epi64(vbits_perm, vbits_perm), vnew_bits);

            let vanc_sign = _mm256_castsi256_pd(_mm256_slli_epi64(vbits, (64 - MASH7_TRACEBACK) as i32));
            let out_bit = (_mm256_movemask_pd(vanc_sign) & 1) as u8;

            let vanc0 = _mm256_permute4x64_pd(vanc_sign, 0x00);
            let vprune_mask = _mm256_xor_pd(vanc_sign, vanc0);
            vcost = _mm256_blendv_pd(vcost_sel, vprune_cost, vprune_mask);

            acc |= out_bit << bit_pos;
            bit_pos += 1;
            if bit_pos == 8 {
                if written < out_lsb.len() {
                    out_lsb[written] = acc;
                }
                written += 1;

                let ones = acc.count_ones() as u8;
                dc_acc += ones as i64 - self.ring_ones[ring_pos] as i64;
                self.ring_ones[ring_pos] = ones;
                ring_pos += 1;
                if ring_pos == RING_BYTES {
                    ring_pos = 0;
                }
                if dc_acc > DC_HIGH || dc_acc < DC_LOW {
                    vs1 = vzero; vs2 = vzero; vs3 = vzero; vs4 = vzero;
                    vs5 = vzero; vs6 = vzero; vs7 = vzero; vy = vzero;
                    vcost = _mm256_setr_pd(0.0, 1e20, 1e20, 1e20);
                    self.ring_ones = [4u8; RING_BYTES];
                    dc_acc = DC_INIT;
                    h_isi = 0.0;
                    self.reset_count += 1;
                }

                let m = _mm256_min_pd(vcost, _mm256_permute4x64_pd(vcost, 0x4E));
                let base_c = _mm256_min_pd(m, _mm256_permute_pd(m, 0x5));
                vcost = _mm256_max_pd(_mm256_sub_pd(vcost, base_c), vzero);

                let mut ov = vzero;
                for v in [vs1, vs2, vs3, vs4, vs5, vs6, vs7] {
                    let a = _mm256_andnot_pd(vsign_mask, v);
                    ov = _mm256_or_pd(ov, _mm256_cmp_pd(a, vreset_lim, _CMP_NLE_UQ));
                }
                ov = _mm256_and_pd(ov, _mm256_cmp_pd(vcost, vprune_cost, _CMP_NGE_UQ));
                if _mm256_movemask_pd(ov) != 0 {
                    vs1 = vzero; vs2 = vzero; vs3 = vzero; vs4 = vzero;
                    vs5 = vzero; vs6 = vzero; vs7 = vzero; vy = vzero;
                    vcost = _mm256_setr_pd(0.0, 1e20, 1e20, 1e20);
                    self.ring_ones = [4u8; RING_BYTES];
                    dc_acc = DC_INIT;
                    h_isi = 0.0;
                    self.reset_count += 1;
                }

                acc = 0;
                bit_pos = 0;
            }
        }

        let mut a1 = [0.0f64; 4]; let mut a2 = [0.0f64; 4]; let mut a3 = [0.0f64; 4];
        let mut a4 = [0.0f64; 4]; let mut a5 = [0.0f64; 4]; let mut a6 = [0.0f64; 4];
        let mut a7 = [0.0f64; 4]; let mut ay = [0.0f64; 4]; let mut ac = [0.0f64; 4];
        let mut ab = [0u64; 4];
        _mm256_storeu_pd(a1.as_mut_ptr(), vs1); _mm256_storeu_pd(a2.as_mut_ptr(), vs2);
        _mm256_storeu_pd(a3.as_mut_ptr(), vs3); _mm256_storeu_pd(a4.as_mut_ptr(), vs4);
        _mm256_storeu_pd(a5.as_mut_ptr(), vs5); _mm256_storeu_pd(a6.as_mut_ptr(), vs6);
        _mm256_storeu_pd(a7.as_mut_ptr(), vs7); _mm256_storeu_pd(ay.as_mut_ptr(), vy);
        _mm256_storeu_pd(ac.as_mut_ptr(), vcost);
        _mm256_storeu_si256(ab.as_mut_ptr() as *mut __m256i, vbits);
        for k in 0..MASH7_BEAM_WIDTH {
            self.beam2[k].s1 = a1[k]; self.beam2[k].s2 = a2[k]; self.beam2[k].s3 = a3[k];
            self.beam2[k].s4 = a4[k]; self.beam2[k].s5 = a5[k]; self.beam2[k].s6 = a6[k];
            self.beam2[k].s7 = a7[k]; self.beam2[k].y = ay[k]; self.beam2[k].cost = ac[k];
            self.beam2[k].bits = ab[k];
        }

        self.s2_rng = rng;
        self.s2_prev_d = prev_d;
        self.s2_prev_d2 = prev_d2;
        self.isi_h = h_isi;
        self.ring_pos = ring_pos;
        self.dc_acc = dc_acc;
        self.acc = acc;
        self.bit_pos = bit_pos;
        written
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn process_u2_avx2_m8(
        &mut self,
        u2_slice: &[f64],
        p2: &Ciff7Coeffs,
        terminal: &TerminalCost<7>,
        d_scale: f64,
        k_isi: f64,
        out_lsb: &mut [u8],
    ) -> usize {
        use std::arch::x86_64::*;

        let mut prev_ymask: usize = 0;
        for k in 0..8 {
            prev_ymask |= ((self.beam2[k].y >= 0.0) as usize) << k;
        }

        let mut vs1_0 = _mm256_setr_pd(self.beam2[0].s1, self.beam2[1].s1, self.beam2[2].s1, self.beam2[3].s1);
        let mut vs1_1 = _mm256_setr_pd(self.beam2[4].s1, self.beam2[5].s1, self.beam2[6].s1, self.beam2[7].s1);
        let mut vs2_0 = _mm256_setr_pd(self.beam2[0].s2, self.beam2[1].s2, self.beam2[2].s2, self.beam2[3].s2);
        let mut vs2_1 = _mm256_setr_pd(self.beam2[4].s2, self.beam2[5].s2, self.beam2[6].s2, self.beam2[7].s2);
        let mut vs3_0 = _mm256_setr_pd(self.beam2[0].s3, self.beam2[1].s3, self.beam2[2].s3, self.beam2[3].s3);
        let mut vs3_1 = _mm256_setr_pd(self.beam2[4].s3, self.beam2[5].s3, self.beam2[6].s3, self.beam2[7].s3);
        let mut vs4_0 = _mm256_setr_pd(self.beam2[0].s4, self.beam2[1].s4, self.beam2[2].s4, self.beam2[3].s4);
        let mut vs4_1 = _mm256_setr_pd(self.beam2[4].s4, self.beam2[5].s4, self.beam2[6].s4, self.beam2[7].s4);
        let mut vs5_0 = _mm256_setr_pd(self.beam2[0].s5, self.beam2[1].s5, self.beam2[2].s5, self.beam2[3].s5);
        let mut vs5_1 = _mm256_setr_pd(self.beam2[4].s5, self.beam2[5].s5, self.beam2[6].s5, self.beam2[7].s5);
        let mut vs6_0 = _mm256_setr_pd(self.beam2[0].s6, self.beam2[1].s6, self.beam2[2].s6, self.beam2[3].s6);
        let mut vs6_1 = _mm256_setr_pd(self.beam2[4].s6, self.beam2[5].s6, self.beam2[6].s6, self.beam2[7].s6);
        let mut vs7_0 = _mm256_setr_pd(self.beam2[0].s7, self.beam2[1].s7, self.beam2[2].s7, self.beam2[3].s7);
        let mut vs7_1 = _mm256_setr_pd(self.beam2[4].s7, self.beam2[5].s7, self.beam2[6].s7, self.beam2[7].s7);
        let mut vy_0 = _mm256_setr_pd(self.beam2[0].y, self.beam2[1].y, self.beam2[2].y, self.beam2[3].y);
        let mut vy_1 = _mm256_setr_pd(self.beam2[4].y, self.beam2[5].y, self.beam2[6].y, self.beam2[7].y);
        let mut vcost_0 = _mm256_setr_pd(
            self.beam2[0].cost.min(1e20), self.beam2[1].cost.min(1e20), self.beam2[2].cost.min(1e20), self.beam2[3].cost.min(1e20),
        );
        let mut vcost_1 = _mm256_setr_pd(
            self.beam2[4].cost.min(1e20), self.beam2[5].cost.min(1e20), self.beam2[6].cost.min(1e20), self.beam2[7].cost.min(1e20),
        );
        let mut vbits_0 = _mm256_setr_epi64x(
            self.beam2[0].bits as i64, self.beam2[1].bits as i64, self.beam2[2].bits as i64, self.beam2[3].bits as i64,
        );
        let mut vbits_1 = _mm256_setr_epi64x(
            self.beam2[4].bits as i64, self.beam2[5].bits as i64, self.beam2[6].bits as i64, self.beam2[7].bits as i64,
        );

        let vleak = _mm256_set1_pd(p2.leak);
        let vc1 = _mm256_set1_pd(CIFFR_7_C[0]);
        let vc2 = _mm256_set1_pd(CIFFR_7_C[1]);
        let vc3 = _mm256_set1_pd(CIFFR_7_C[2]);
        let vc4 = _mm256_set1_pd(CIFFR_7_C[3]);
        let vc5 = _mm256_set1_pd(CIFFR_7_C[4]);
        let vc6 = _mm256_set1_pd(CIFFR_7_C[5]);
        let vc7 = _mm256_set1_pd(CIFFR_7_C[6]);
        let vg1 = _mm256_set1_pd(p2.g1);
        let vg2 = _mm256_set1_pd(p2.g2);
        let vg3 = _mm256_set1_pd(p2.g3);
        let va1 = _mm256_set1_pd(p2.a[0]);
        let va2 = _mm256_set1_pd(p2.a[1]);
        let va3 = _mm256_set1_pd(p2.a[2]);
        let va4 = _mm256_set1_pd(p2.a[3]);
        let va5 = _mm256_set1_pd(p2.a[4]);
        let va6 = _mm256_set1_pd(p2.a[5]);
        let va7 = _mm256_set1_pd(p2.a[6]);
        let vt = terminal.w.map(|row| row.map(|w| _mm256_set1_pd(w)));
        let vtb = terminal.b.map(|b| _mm256_set1_pd(b));
        let vfree = terminal.free.map(|v| _mm256_set1_pd(v));
        let vone = _mm256_set1_pd(1.0);
        let vzero = _mm256_setzero_pd();
        let vprune_cost = _mm256_set1_pd(1e20);
        let vsign_mask = _mm256_set1_pd(-0.0);
        let vreset_lim = _mm256_set1_pd(4.0);

        let mut pos_lo = [0u32; 4];
        let mut pos_hi = [0u32; 4];
        let mut neg_lo = [0u32; 4];
        let mut neg_hi = [0u32; 4];

        let mut rng = self.s2_rng;
        let mut prev_d = self.s2_prev_d;
        let mut prev_d2 = self.s2_prev_d2;
        let mut h_isi = self.isi_h;
        let mut ring_pos = self.ring_pos;
        let mut dc_acc = self.dc_acc;
        let mut acc = self.acc;
        let mut bit_pos = self.bit_pos;
        let mut written = 0usize;

        for &u2 in u2_slice {
            let dither = next_hp_dither(&mut rng, &mut prev_d, &mut prev_d2, d_scale);

            let vu = _mm256_set1_pd(u2);
            let vud = _mm256_set1_pd(u2 + dither);
            let vw_isi = _mm256_set1_pd(ISI_TRELLIS_WEIGHT * h_isi);

            let ns1_0 = _mm256_fmadd_pd(vc1, _mm256_sub_pd(vu, vy_0), _mm256_mul_pd(vs1_0, vleak));
            let ns2_0 = _mm256_fmadd_pd(vc2, ns1_0, _mm256_fnmadd_pd(vg1, vs3_0, _mm256_mul_pd(vs2_0, vleak)));
            let ns3_0 = _mm256_fmadd_pd(vc3, ns2_0, _mm256_mul_pd(vs3_0, vleak));
            let ns4_0 = _mm256_fmadd_pd(vc4, ns3_0, _mm256_fnmadd_pd(vg2, vs5_0, _mm256_mul_pd(vs4_0, vleak)));
            let ns5_0 = _mm256_fmadd_pd(vc5, ns4_0, _mm256_mul_pd(vs5_0, vleak));
            let ns6_0 = _mm256_fmadd_pd(vc6, ns5_0, _mm256_fnmadd_pd(vg3, vs7_0, _mm256_mul_pd(vs6_0, vleak)));
            let ns7_0 = _mm256_fmadd_pd(vc7, ns6_0, _mm256_mul_pd(vs7_0, vleak));

            let ns1_1 = _mm256_fmadd_pd(vc1, _mm256_sub_pd(vu, vy_1), _mm256_mul_pd(vs1_1, vleak));
            let ns2_1 = _mm256_fmadd_pd(vc2, ns1_1, _mm256_fnmadd_pd(vg1, vs3_1, _mm256_mul_pd(vs2_1, vleak)));
            let ns3_1 = _mm256_fmadd_pd(vc3, ns2_1, _mm256_mul_pd(vs3_1, vleak));
            let ns4_1 = _mm256_fmadd_pd(vc4, ns3_1, _mm256_fnmadd_pd(vg2, vs5_1, _mm256_mul_pd(vs4_1, vleak)));
            let ns5_1 = _mm256_fmadd_pd(vc5, ns4_1, _mm256_mul_pd(vs5_1, vleak));
            let ns6_1 = _mm256_fmadd_pd(vc6, ns5_1, _mm256_fnmadd_pd(vg3, vs7_1, _mm256_mul_pd(vs6_1, vleak)));
            let ns7_1 = _mm256_fmadd_pd(vc7, ns6_1, _mm256_mul_pd(vs7_1, vleak));

            let sig_a0 = _mm256_fmadd_pd(va5, ns5_0, _mm256_fmadd_pd(va3, ns3_0, _mm256_fmadd_pd(va1, ns1_0, vud)));
            let sig_b0 = _mm256_fmadd_pd(va6, ns6_0, _mm256_fmadd_pd(va4, ns4_0, _mm256_mul_pd(va2, ns2_0)));
            let sigma_0 = _mm256_fmadd_pd(va7, ns7_0, _mm256_add_pd(sig_a0, sig_b0));

            let sig_a1 = _mm256_fmadd_pd(va5, ns5_1, _mm256_fmadd_pd(va3, ns3_1, _mm256_fmadd_pd(va1, ns1_1, vud)));
            let sig_b1 = _mm256_fmadd_pd(va6, ns6_1, _mm256_fmadd_pd(va4, ns4_1, _mm256_mul_pd(va2, ns2_1)));
            let sigma_1 = _mm256_fmadd_pd(va7, ns7_1, _mm256_add_pd(sig_a1, sig_b1));

            let vpen_0 = _mm256_mul_pd(vw_isi, vy_0);
            let vpen_1 = _mm256_mul_pd(vw_isi, vy_1);
            let ep_0 = _mm256_sub_pd(sigma_0, vone);
            let en_0 = _mm256_add_pd(sigma_0, vone);
            let vc_pos_0 = _mm256_add_pd(_mm256_fmadd_pd(ep_0, ep_0, vcost_0), _mm256_max_pd(_mm256_sub_pd(vzero, vpen_0), vzero));
            let vc_neg_0 = _mm256_add_pd(_mm256_fmadd_pd(en_0, en_0, vcost_0), _mm256_max_pd(vpen_0, vzero));

            let ep_1 = _mm256_sub_pd(sigma_1, vone);
            let en_1 = _mm256_add_pd(sigma_1, vone);
            let vc_pos_1 = _mm256_add_pd(_mm256_fmadd_pd(ep_1, ep_1, vcost_1), _mm256_max_pd(_mm256_sub_pd(vzero, vpen_1), vzero));
            let vc_neg_1 = _mm256_add_pd(_mm256_fmadd_pd(en_1, en_1, vcost_1), _mm256_max_pd(vpen_1, vzero));

            let mut vr_pos_0 = vc_pos_0;
            let mut vr_neg_0 = vc_neg_0;
            let mut vr_pos_1 = vc_pos_1;
            let mut vr_neg_1 = vc_neg_1;

            for ((w, b), free) in vt.iter().zip(vtb).zip(vfree) {
                let bvu = _mm256_mul_pd(b, vu);
                let qa0 = _mm256_fmadd_pd(w[6], ns7_0, _mm256_fmadd_pd(w[4], ns5_0, _mm256_fmadd_pd(w[2], ns3_0, _mm256_fmadd_pd(w[0], ns1_0, bvu))));
                let qb0 = _mm256_fmadd_pd(w[5], ns6_0, _mm256_fmadd_pd(w[3], ns4_0, _mm256_mul_pd(w[1], ns2_0)));
                let q0 = _mm256_add_pd(qa0, qb0);
                let qp0 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_sub_pd(q0, b)), free), vzero);
                let qn0 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_add_pd(q0, b)), free), vzero);
                vr_pos_0 = _mm256_fmadd_pd(qp0, qp0, vr_pos_0);
                vr_neg_0 = _mm256_fmadd_pd(qn0, qn0, vr_neg_0);

                let qa1 = _mm256_fmadd_pd(w[6], ns7_1, _mm256_fmadd_pd(w[4], ns5_1, _mm256_fmadd_pd(w[2], ns3_1, _mm256_fmadd_pd(w[0], ns1_1, bvu))));
                let qb1 = _mm256_fmadd_pd(w[5], ns6_1, _mm256_fmadd_pd(w[3], ns4_1, _mm256_mul_pd(w[1], ns2_1)));
                let q1 = _mm256_add_pd(qa1, qb1);
                let qp1 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_sub_pd(q1, b)), free), vzero);
                let qn1 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_add_pd(q1, b)), free), vzero);
                vr_pos_1 = _mm256_fmadd_pd(qp1, qp1, vr_pos_1);
                vr_neg_1 = _mm256_fmadd_pd(qn1, qn1, vr_neg_1);
            }

            _mm_storeu_si128(pos_lo.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_pos_0)));
            _mm_storeu_si128(pos_hi.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_pos_1)));
            _mm_storeu_si128(neg_lo.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_neg_0)));
            _mm_storeu_si128(neg_hi.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_neg_1)));

            let w = select_top8_of_16_fast(pos_lo, pos_hi, neg_lo, neg_hi);
            let perm_lo = _mm256_setr_epi64x(
                LANE_PERM_64[w[0] & 3], LANE_PERM_64[w[1] & 3], LANE_PERM_64[w[2] & 3], LANE_PERM_64[w[3] & 3],
            );
            let perm_hi = _mm256_setr_epi64x(
                LANE_PERM_64[w[4] & 3], LANE_PERM_64[w[5] & 3], LANE_PERM_64[w[6] & 3], LANE_PERM_64[w[7] & 3],
            );
            let hi_lo = (((w[0] >> 2) & 1) | (((w[1] >> 2) & 1) << 1) | (((w[2] >> 2) & 1) << 2) | (((w[3] >> 2) & 1) << 3)) & 15;
            let hi_hi = (((w[4] >> 2) & 1) | (((w[5] >> 2) & 1) << 1) | (((w[6] >> 2) & 1) << 2) | (((w[7] >> 2) & 1) << 3)) & 15;
            let blend_lo = _mm256_loadu_pd(BLEND_HI_LUT[hi_lo].as_ptr());
            let blend_hi = _mm256_loadu_pd(BLEND_HI_LUT[hi_hi].as_ptr());

            (vs1_0, vs1_1) = permute8_pd(ns1_0, ns1_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs2_0, vs2_1) = permute8_pd(ns2_0, ns2_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs3_0, vs3_1) = permute8_pd(ns3_0, ns3_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs4_0, vs4_1) = permute8_pd(ns4_0, ns4_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs5_0, vs5_1) = permute8_pd(ns5_0, ns5_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs6_0, vs6_1) = permute8_pd(ns6_0, ns6_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs7_0, vs7_1) = permute8_pd(ns7_0, ns7_1, perm_lo, perm_hi, blend_lo, blend_hi);

            let y_lo = (((w[0] & 8) == 0) as usize)
                | ((((w[1] & 8) == 0) as usize) << 1)
                | ((((w[2] & 8) == 0) as usize) << 2)
                | ((((w[3] & 8) == 0) as usize) << 3);
            let y_hi = (((w[4] & 8) == 0) as usize)
                | ((((w[5] & 8) == 0) as usize) << 1)
                | ((((w[6] & 8) == 0) as usize) << 2)
                | ((((w[7] & 8) == 0) as usize) << 3);
            vy_0 = _mm256_loadu_pd(Y_MASK_LUT[y_lo].as_ptr());
            vy_1 = _mm256_loadu_pd(Y_MASK_LUT[y_hi].as_ptr());

            let p0_full = w[0] & 7;
            let b0 = y_lo & 1;
            let head_flip = (b0 ^ ((prev_ymask >> p0_full) & 1)) as f64;
            prev_ymask = y_lo | (y_hi << 4);
            h_isi = (h_isi + k_isi * (head_flip - ISI_TARGET_TR_TRELLIS))
                .clamp(-ISI_MAX_H_TRELLIS, ISI_MAX_H_TRELLIS);

            let (vcp_0, vcp_1) = permute8_pd(vc_pos_0, vc_pos_1, perm_lo, perm_hi, blend_lo, blend_hi);
            let (vcn_0, vcn_1) = permute8_pd(vc_neg_0, vc_neg_1, perm_lo, perm_hi, blend_lo, blend_hi);
            let vcsel_0 = _mm256_blendv_pd(vcp_0, vcn_0, vy_0);
            let vcsel_1 = _mm256_blendv_pd(vcp_1, vcn_1, vy_1);

            let (vbp_0, vbp_1) = permute8_pd(
                _mm256_castsi256_pd(vbits_0), _mm256_castsi256_pd(vbits_1),
                perm_lo, perm_hi, blend_lo, blend_hi,
            );
            let vb0 = _mm256_castpd_si256(vbp_0);
            let vb1 = _mm256_castpd_si256(vbp_1);
            vbits_0 = _mm256_or_si256(
                _mm256_add_epi64(vb0, vb0),
                _mm256_loadu_si256(Y_BIT_LUT[y_lo].as_ptr() as *const __m256i),
            );
            vbits_1 = _mm256_or_si256(
                _mm256_add_epi64(vb1, vb1),
                _mm256_loadu_si256(Y_BIT_LUT[y_hi].as_ptr() as *const __m256i),
            );

            let vanc_0 = _mm256_castsi256_pd(_mm256_slli_epi64(vbits_0, (64 - MASH7_TRACEBACK) as i32));
            let vanc_1 = _mm256_castsi256_pd(_mm256_slli_epi64(vbits_1, (64 - MASH7_TRACEBACK) as i32));
            let out_bit = (_mm256_movemask_pd(vanc_0) & 1) as u8;

            let vanc0 = _mm256_permute4x64_pd(vanc_0, 0x00);
            vcost_0 = _mm256_blendv_pd(vcsel_0, vprune_cost, _mm256_xor_pd(vanc_0, vanc0));
            vcost_1 = _mm256_blendv_pd(vcsel_1, vprune_cost, _mm256_xor_pd(vanc_1, vanc0));

            acc |= out_bit << bit_pos;
            bit_pos += 1;
            if bit_pos == 8 {
                if written < out_lsb.len() {
                    out_lsb[written] = acc;
                }
                written += 1;

                let ones = acc.count_ones() as u8;
                dc_acc += ones as i64 - self.ring_ones[ring_pos] as i64;
                self.ring_ones[ring_pos] = ones;
                ring_pos += 1;
                if ring_pos == RING_BYTES {
                    ring_pos = 0;
                }
                if dc_acc > DC_HIGH || dc_acc < DC_LOW {
                    vs1_0 = vzero; vs2_0 = vzero; vs3_0 = vzero; vs4_0 = vzero;
                    vs5_0 = vzero; vs6_0 = vzero; vs7_0 = vzero; vy_0 = vzero;
                    vs1_1 = vzero; vs2_1 = vzero; vs3_1 = vzero; vs4_1 = vzero;
                    vs5_1 = vzero; vs6_1 = vzero; vs7_1 = vzero; vy_1 = vzero;
                    vcost_0 = _mm256_setr_pd(0.0, 1e20, 1e20, 1e20);
                    vcost_1 = vprune_cost;
                    self.ring_ones = [4u8; RING_BYTES];
                    dc_acc = DC_INIT;
                    h_isi = 0.0;
                    self.reset_count += 1;
                }

                let m01 = _mm256_min_pd(vcost_0, vcost_1);
                let m = _mm256_min_pd(m01, _mm256_permute4x64_pd(m01, 0x4E));
                let base_c = _mm256_min_pd(m, _mm256_permute_pd(m, 0x5));
                vcost_0 = _mm256_max_pd(_mm256_sub_pd(vcost_0, base_c), vzero);
                vcost_1 = _mm256_max_pd(_mm256_sub_pd(vcost_1, base_c), vzero);

                let mut ov0 = vzero;
                let mut ov1 = vzero;
                for (v0, v1) in [
                    (vs1_0, vs1_1), (vs2_0, vs2_1), (vs3_0, vs3_1), (vs4_0, vs4_1),
                    (vs5_0, vs5_1), (vs6_0, vs6_1), (vs7_0, vs7_1),
                ] {
                    ov0 = _mm256_or_pd(ov0, _mm256_cmp_pd(_mm256_andnot_pd(vsign_mask, v0), vreset_lim, _CMP_NLE_UQ));
                    ov1 = _mm256_or_pd(ov1, _mm256_cmp_pd(_mm256_andnot_pd(vsign_mask, v1), vreset_lim, _CMP_NLE_UQ));
                }
                ov0 = _mm256_and_pd(ov0, _mm256_cmp_pd(vcost_0, vprune_cost, _CMP_NGE_UQ));
                ov1 = _mm256_and_pd(ov1, _mm256_cmp_pd(vcost_1, vprune_cost, _CMP_NGE_UQ));
                if (_mm256_movemask_pd(ov0) | _mm256_movemask_pd(ov1)) != 0 {
                    vs1_0 = vzero; vs2_0 = vzero; vs3_0 = vzero; vs4_0 = vzero;
                    vs5_0 = vzero; vs6_0 = vzero; vs7_0 = vzero; vy_0 = vzero;
                    vs1_1 = vzero; vs2_1 = vzero; vs3_1 = vzero; vs4_1 = vzero;
                    vs5_1 = vzero; vs6_1 = vzero; vs7_1 = vzero; vy_1 = vzero;
                    vcost_0 = _mm256_setr_pd(0.0, 1e20, 1e20, 1e20);
                    vcost_1 = vprune_cost;
                    self.ring_ones = [4u8; RING_BYTES];
                    dc_acc = DC_INIT;
                    h_isi = 0.0;
                    self.reset_count += 1;
                }

                acc = 0;
                bit_pos = 0;
            }
        }

        let mut a1 = [0.0f64; 8]; let mut a2 = [0.0f64; 8]; let mut a3 = [0.0f64; 8];
        let mut a4 = [0.0f64; 8]; let mut a5 = [0.0f64; 8]; let mut a6 = [0.0f64; 8];
        let mut a7 = [0.0f64; 8]; let mut ay = [0.0f64; 8]; let mut ac = [0.0f64; 8];
        let mut ab = [0u64; 8];
        _mm256_storeu_pd(a1.as_mut_ptr(), vs1_0); _mm256_storeu_pd(a1.as_mut_ptr().add(4), vs1_1);
        _mm256_storeu_pd(a2.as_mut_ptr(), vs2_0); _mm256_storeu_pd(a2.as_mut_ptr().add(4), vs2_1);
        _mm256_storeu_pd(a3.as_mut_ptr(), vs3_0); _mm256_storeu_pd(a3.as_mut_ptr().add(4), vs3_1);
        _mm256_storeu_pd(a4.as_mut_ptr(), vs4_0); _mm256_storeu_pd(a4.as_mut_ptr().add(4), vs4_1);
        _mm256_storeu_pd(a5.as_mut_ptr(), vs5_0); _mm256_storeu_pd(a5.as_mut_ptr().add(4), vs5_1);
        _mm256_storeu_pd(a6.as_mut_ptr(), vs6_0); _mm256_storeu_pd(a6.as_mut_ptr().add(4), vs6_1);
        _mm256_storeu_pd(a7.as_mut_ptr(), vs7_0); _mm256_storeu_pd(a7.as_mut_ptr().add(4), vs7_1);
        _mm256_storeu_pd(ay.as_mut_ptr(), vy_0); _mm256_storeu_pd(ay.as_mut_ptr().add(4), vy_1);
        _mm256_storeu_pd(ac.as_mut_ptr(), vcost_0); _mm256_storeu_pd(ac.as_mut_ptr().add(4), vcost_1);
        _mm256_storeu_si256(ab.as_mut_ptr() as *mut __m256i, vbits_0);
        _mm256_storeu_si256(ab.as_mut_ptr().add(4) as *mut __m256i, vbits_1);
        for k in 0..MASH7_MAX_BEAM {
            self.beam2[k].s1 = a1[k]; self.beam2[k].s2 = a2[k]; self.beam2[k].s3 = a3[k];
            self.beam2[k].s4 = a4[k]; self.beam2[k].s5 = a5[k]; self.beam2[k].s6 = a6[k];
            self.beam2[k].s7 = a7[k]; self.beam2[k].y = ay[k]; self.beam2[k].cost = ac[k];
            self.beam2[k].bits = ab[k];
        }

        self.s2_rng = rng;
        self.s2_prev_d = prev_d;
        self.s2_prev_d2 = prev_d2;
        self.isi_h = h_isi;
        self.ring_pos = ring_pos;
        self.dc_acc = dc_acc;
        self.acc = acc;
        self.bit_pos = bit_pos;
        written
    }

    fn process_u2_scalar_gen<const M: usize>(
        &mut self,
        u2_slice: &[f64],
        p2: &Ciff7Coeffs,
        terminal: &TerminalCost<7>,
        d_scale: f64,
        k_isi: f64,
        out_lsb: &mut [u8],
    ) -> usize {
        let mut beam = self.beam2;
        let mut rng = self.s2_rng;
        let mut prev_d = self.s2_prev_d;
        let mut prev_d2 = self.s2_prev_d2;
        let mut h_isi = self.isi_h;
        let mut ring_pos = self.ring_pos;
        let mut dc_acc = self.dc_acc;
        let mut acc = self.acc;
        let mut bit_pos = self.bit_pos;
        let mut written = 0usize;

        for &u2 in u2_slice {
            let dither = next_hp_dither(&mut rng, &mut prev_d, &mut prev_d2, d_scale);

            let mut ns = [[0.0f64; 7]; MASH7_MAX_BEAM];
            let mut py = [0.0f64; MASH7_MAX_BEAM];
            let mut nbits = [0u64; MASH7_MAX_BEAM];
            let mut costs = [1e30f64; MASH7_MAX_BEAM * 2];
            let mut ranks = [1e30f64; MASH7_MAX_BEAM * 2];
            for k in 0..M {
                let path = &beam[k];
                py[k] = path.y;
                if path.cost >= 1e20 {
                    continue;
                }
                let s1 = path.s1 * p2.leak + CIFFR_7_C[0] * (u2 - path.y);
                let s2 = path.s2 * p2.leak + CIFFR_7_C[1] * s1 - p2.g1 * path.s3;
                let s3 = path.s3 * p2.leak + CIFFR_7_C[2] * s2;
                let s4 = path.s4 * p2.leak + CIFFR_7_C[3] * s3 - p2.g2 * path.s5;
                let s5 = path.s5 * p2.leak + CIFFR_7_C[4] * s4;
                let s6 = path.s6 * p2.leak + CIFFR_7_C[5] * s5 - p2.g3 * path.s7;
                let s7 = path.s7 * p2.leak + CIFFR_7_C[6] * s6;
                let sigma = u2
                    + p2.a[0] * s1 + p2.a[1] * s2 + p2.a[2] * s3 + p2.a[3] * s4
                    + p2.a[4] * s5 + p2.a[5] * s6 + p2.a[6] * s7 + dither;
                let e_pos = sigma - 1.0;
                let e_neg = sigma + 1.0;
                let pen = ISI_TRELLIS_WEIGHT * h_isi * path.y;
                let c_pos = path.cost + e_pos * e_pos + (-pen).max(0.0);
                let c_neg = path.cost + e_neg * e_neg + pen.max(0.0);
                let mut r_pos = c_pos;
                let mut r_neg = c_neg;
                for dir in 0..2 {
                    let w = &terminal.w[dir];
                    let b = terminal.b[dir];
                    let free = terminal.free[dir];
                    let q = w[0] * s1 + w[1] * s2 + w[2] * s3 + w[3] * s4 + w[4] * s5 + w[5] * s6 + w[6] * s7 + b * u2;
                    let qp = ((q - b).abs() - free).max(0.0);
                    let qn = ((q + b).abs() - free).max(0.0);
                    r_pos += qp * qp;
                    r_neg += qn * qn;
                }
                ns[k] = [s1, s2, s3, s4, s5, s6, s7];
                nbits[k] = path.bits << 1;
                costs[2 * k] = c_pos;
                costs[2 * k + 1] = c_neg;
                ranks[2 * k] = r_pos;
                ranks[2 * k + 1] = r_neg;
            }
            let mut head_parent = 0usize;
            for out_i in 0..M {
                let mut best_j = 0;
                let mut best_r = ranks[0];
                for j in 1..(M * 2) {
                    if ranks[j] < best_r {
                        best_r = ranks[j];
                        best_j = j;
                    }
                }
                ranks[best_j] = f64::INFINITY;
                let pk = best_j >> 1;
                if out_i == 0 {
                    head_parent = pk;
                }
                let is_pos = (best_j & 1) == 0;
                beam[out_i] = BeamPath7 {
                    s1: ns[pk][0], s2: ns[pk][1], s3: ns[pk][2], s4: ns[pk][3],
                    s5: ns[pk][4], s6: ns[pk][5], s7: ns[pk][6],
                    y: if is_pos { 1.0 } else { -1.0 },
                    cost: costs[best_j],
                    bits: nbits[pk] | (is_pos as u64),
                };
            }
            let head_flip = if (beam[0].y >= 0.0) != (py[head_parent] >= 0.0) { 1.0 } else { 0.0 };
            h_isi = (h_isi + k_isi * (head_flip - ISI_TARGET_TR_TRELLIS))
                .clamp(-ISI_MAX_H_TRELLIS, ISI_MAX_H_TRELLIS);

            let out_bit = ((beam[0].bits >> (MASH7_TRACEBACK - 1)) & 1) as u8;
            for p in beam[..M].iter_mut().skip(1) {
                if (((p.bits >> (MASH7_TRACEBACK - 1)) & 1) as u8) != out_bit {
                    p.cost = 1e20;
                }
            }

            acc |= out_bit << bit_pos;
            bit_pos += 1;
            if bit_pos == 8 {
                if written < out_lsb.len() {
                    out_lsb[written] = acc;
                }
                written += 1;

                let ones = acc.count_ones() as u8;
                dc_acc += ones as i64 - self.ring_ones[ring_pos] as i64;
                self.ring_ones[ring_pos] = ones;
                ring_pos += 1;
                if ring_pos == RING_BYTES {
                    ring_pos = 0;
                }
                if dc_acc > DC_HIGH || dc_acc < DC_LOW {
                    beam = BeamPath7::init_beam();
                    self.ring_ones = [4u8; RING_BYTES];
                    dc_acc = DC_INIT;
                    h_isi = 0.0;
                    self.reset_count += 1;
                }

                let mut blown = false;
                let base_c = beam[..M].iter().map(|p| p.cost).fold(f64::INFINITY, f64::min);
                for p in beam[..M].iter_mut() {
                    if p.cost < 1e19 {
                        p.cost = (p.cost - base_c).max(0.0);
                        if [p.s1, p.s2, p.s3, p.s4, p.s5, p.s6, p.s7].iter().any(|s| !(s.abs() <= 4.0)) {
                            blown = true;
                        }
                    }
                }
                if blown {
                    beam = BeamPath7::init_beam();
                    self.ring_ones = [4u8; RING_BYTES];
                    dc_acc = DC_INIT;
                    h_isi = 0.0;
                    self.reset_count += 1;
                }
                acc = 0;
                bit_pos = 0;
            }
        }

        self.beam2 = beam;
        self.s2_rng = rng;
        self.s2_prev_d = prev_d;
        self.s2_prev_d2 = prev_d2;
        self.isi_h = h_isi;
        self.ring_pos = ring_pos;
        self.dc_acc = dc_acc;
        self.acc = acc;
        self.bit_pos = bit_pos;
        written
    }
}

struct Stage2Job {
    u2_buf: Vec<f64>,
    len: usize,
    p2: Ciff7Coeffs,
    terminal: TerminalCost<7>,
    d_scale: f64,
    k_isi: f64,
    use_m8: bool,
    out_buf: Vec<u8>,
    out_offset: usize,
    out_len: usize,
}

struct Stage2Result {
    u2_buf: Vec<f64>,
    out_buf: Vec<u8>,
    out_offset: usize,
    written: usize,
    dc_acc: i64,
    reset_count: u64,
}

struct Stage2Shared {
    job: Option<Stage2Job>,
    result: Option<Stage2Result>,
    reset_req: bool,
    shutdown: bool,
}

/// Persistent companion thread that runs Stage 2 (M=4/L=32 7th-order Trellis)
/// concurrently with Stage 1 + 63-tap Gaussian FIR.
struct Stage2Worker {
    shared: Arc<(Mutex<Stage2Shared>, Condvar)>,
    handle: Option<JoinHandle<()>>,
    in_flight: bool,
}

impl Stage2Worker {
    fn spawn(mut engine: Stage2Engine) -> Self {
        let priority = crate::helper_thread_priority();
        let shared = Arc::new((
            Mutex::new(Stage2Shared {
                job: None,
                result: None,
                reset_req: false,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let sh = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("roo-mash7-s2".to_string())
            .spawn(move || {
                crate::set_macos_dsp_thread_qos();
                crate::set_helper_thread_priority(priority);
                let (lock, cvar) = &*sh;
                loop {
                    let job = {
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if guard.reset_req {
                                engine.reset();
                                guard.reset_req = false;
                                cvar.notify_all();
                            }
                            if guard.shutdown {
                                return;
                            }
                            if let Some(j) = guard.job.take() {
                                break j;
                            }
                            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                    };

                    let mut out_buf = job.out_buf;
                    if out_buf.len() < job.out_len {
                        out_buf.resize(job.out_len, 0);
                    }
                    let written = engine.process_u2(
                        &job.u2_buf[..job.len],
                        &job.p2,
                        &job.terminal,
                        job.d_scale,
                        job.k_isi,
                        job.use_m8,
                        &mut out_buf[..job.out_len],
                    );
                    let res = Stage2Result {
                        u2_buf: job.u2_buf,
                        out_buf,
                        out_offset: job.out_offset,
                        written,
                        dc_acc: engine.dc_acc,
                        reset_count: engine.reset_count,
                    };
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    guard.result = Some(res);
                    cvar.notify_all();
                }
            })
            .ok();
        Self {
            shared,
            handle,
            in_flight: false,
        }
    }

    fn submit(&mut self, job: Stage2Job) {
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.job = Some(job);
        self.in_flight = true;
        cvar.notify_all();
    }

    fn collect(&mut self) -> Option<Stage2Result> {
        if !self.in_flight {
            return None;
        }
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while guard.result.is_none() {
            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        self.in_flight = false;
        guard.result.take()
    }

    fn reset(&mut self) {
        let _ = self.collect();
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.reset_req = true;
        cvar.notify_all();
        while guard.reset_req {
            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for Stage2Worker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.shared;
        {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
            cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Pipelined two-stage MASH 7th-order sigma-delta modulator for a single audio channel.
pub struct Mash7Modulator {
    dsd_rate: u32,
    stage1: Ciff7Stage1,
    stage2_inline: Option<Stage2Engine>,
    s2_worker: Option<Stage2Worker>,
    u2_spare: Vec<f64>,
    out_spare: Vec<u8>,
    ec_buf: [f64; MASH7_FIR_HALF],
    ec_head: usize,
    fir_hist: [f64; MASH7_FIR_OVERLAP],
    tile_in: [f64; MASH7_TILE_LEN],
    tile_s1_ext: [f64; MASH7_FIR_OVERLAP + MASH7_TILE_LEN],
    tile_fir_out: [f64; MASH7_TILE_LEN],
    last_dc_acc: i64,
    last_reset_count: u64,
    block_count: u64,
}

impl Mash7Modulator {
    /// Create a modulator with the default seed (defaults to DSD64 rate until `set_dsd_rate`).
    pub fn new() -> Self {
        Self::with_seed(MASH7_DEFAULT_SEED_L)
    }

    /// Create a modulator with an explicit deterministic seed.
    pub fn with_seed(seed: u64) -> Self {
        Self {
            dsd_rate: 2_822_400,
            stage1: Ciff7Stage1::new(),
            stage2_inline: Some(Stage2Engine::new(seed)),
            s2_worker: None,
            u2_spare: Vec::new(),
            out_spare: Vec::new(),
            ec_buf: [0.0; MASH7_FIR_HALF],
            ec_head: 0,
            fir_hist: [0.0; MASH7_FIR_OVERLAP],
            tile_in: [0.0; MASH7_TILE_LEN],
            tile_s1_ext: [0.0; MASH7_FIR_OVERLAP + MASH7_TILE_LEN],
            tile_fir_out: [0.0; MASH7_TILE_LEN],
            last_dc_acc: DC_INIT,
            last_reset_count: 0,
            block_count: 0,
        }
    }

    /// Set the target DSD bit rate so both Stage 1 and Stage 2 select the optimal
    /// OSR-adaptive resonator notches and dither amplitude.
    pub fn set_dsd_rate(&mut self, dsd_rate: u32) {
        self.dsd_rate = dsd_rate.max(2_822_400);
    }

    /// Re-initialise the loop filter integrators and inter-stage delay lines.
    pub fn reset(&mut self) {
        self.stage1.reset_integrators();
        self.ec_buf = [0.0; MASH7_FIR_HALF];
        self.ec_head = 0;
        self.fir_hist = [0.0; MASH7_FIR_OVERLAP];
        if let Some(s2) = self.stage2_inline.as_mut() {
            s2.reset();
        }
        if let Some(w) = self.s2_worker.as_mut() {
            w.reset();
        }
        self.last_dc_acc = DC_INIT;
    }

    fn ensure_worker(&mut self) -> bool {
        if self.s2_worker.is_none() {
            if let Some(eng) = self.stage2_inline.take() {
                let w = Stage2Worker::spawn(eng);
                if w.handle.is_some() {
                    self.s2_worker = Some(w);
                } else {
                    self.stage2_inline = Some(Stage2Engine::new(MASH7_DEFAULT_SEED_L));
                    return false;
                }
            }
        }
        self.s2_worker.is_some()
    }

    fn run_stage1_and_fir(&mut self, input: &[f64], p1: &Ciff7Coeffs, coeffs: &[f64; MASH7_FIR_TAPS], u2_out: &mut [f64]) {
        #[cfg(target_arch = "x86_64")]
        let use_avx2 = std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma");
        #[cfg(not(target_arch = "x86_64"))]
        let use_avx2 = false;

        let mut offset = 0usize;
        for chunk in input.chunks(MASH7_TILE_LEN) {
            let n = chunk.len();
            self.tile_s1_ext[..MASH7_FIR_OVERLAP].copy_from_slice(&self.fir_hist);

            if use_avx2 {
                #[cfg(target_arch = "x86_64")]
                unsafe {
                    self.run_stage1_tile_fma(chunk, p1, coeffs);
                }
            } else {
                let mut st1 = self.stage1;
                for i in 0..n {
                    let u1 = soft_knee_mash7(chunk[i]) * MASH7_INPUT_SCALE;
                    self.tile_in[i] = u1;
                    let y1 = step_ciff7_stage1(&mut st1, u1, p1);
                    self.tile_s1_ext[MASH7_FIR_OVERLAP + i] = y1;
                    if (i & 7) == 7 {
                        guard_ciff7_stage1(&mut st1);
                    }
                }
                guard_ciff7_stage1(&mut st1);
                self.stage1 = st1;
                self.fir_hist.copy_from_slice(&self.tile_s1_ext[n..n + MASH7_FIR_OVERLAP]);
                fir63_symmetric_scalar(
                    &self.tile_s1_ext[..n + MASH7_FIR_OVERLAP],
                    &mut self.tile_fir_out[..n],
                    coeffs,
                );
            }

            let mut ec_head = self.ec_head;
            let dst = &mut u2_out[offset..offset + n];
            for i in 0..n {
                let delayed = self.ec_buf[ec_head];
                self.ec_buf[ec_head] = self.tile_in[i];
                ec_head += 1;
                if ec_head == MASH7_FIR_HALF {
                    ec_head = 0;
                }
                dst[i] = adaptive_u2(delayed, self.tile_fir_out[i]);
            }
            self.ec_head = ec_head;
            offset += n;
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn run_stage1_tile_fma(
        &mut self,
        chunk: &[f64],
        p1: &Ciff7Coeffs,
        coeffs: &[f64; MASH7_FIR_TAPS],
    ) {
        let n = chunk.len();
        let mut st1 = self.stage1;
        for i in 0..n {
            let u1 = soft_knee_mash7(chunk[i]) * MASH7_INPUT_SCALE;
            self.tile_in[i] = u1;
            let y1 = step_ciff7_stage1(&mut st1, u1, p1);
            self.tile_s1_ext[MASH7_FIR_OVERLAP + i] = y1;
            if (i & 7) == 7 {
                guard_ciff7_stage1(&mut st1);
            }
        }
        guard_ciff7_stage1(&mut st1);
        self.stage1 = st1;
        self.fir_hist.copy_from_slice(&self.tile_s1_ext[n..n + MASH7_FIR_OVERLAP]);
        fir63_symmetric_avx2(
            &self.tile_s1_ext[..n + MASH7_FIR_OVERLAP],
            &mut self.tile_fir_out[..n],
            coeffs,
        );
    }

    /// Submit one `MASH7_PIPE_CHUNK`-sized (or smaller) block into the double-buffered
    /// Stage 1+FIR -> Stage 2 pipeline. Copies any completed previous Stage 2 output into `out_lsb`.
    pub fn push_pipelined_chunk(&mut self, input: &[f64], out_offset: usize, out_lsb: &mut [u8]) {
        if input.is_empty() {
            return;
        }
        let osr = self.dsd_rate as f64 / 44_100.0;
        let use_m8 = osr < 192.0;
        let p1 = get_mash7_stage1_params_for_osr(osr);
        let (p2, terminal) = get_mash7_stage2_params_for_osr(osr);
        let d_scale = osr_dither_scale(osr);
        let k_isi = isi_trellis_k_for_osr(osr);
        let coeffs = mash7_fir_coeffs();

        if !self.ensure_worker() {
            let mut u2_buf = std::mem::take(&mut self.u2_spare);
            u2_buf.resize(input.len(), 0.0);
            self.run_stage1_and_fir(input, &p1, coeffs, &mut u2_buf[..input.len()]);
            if let Some(s2) = self.stage2_inline.as_mut() {
                let out_len = input.len() / 8;
                let end = (out_offset + out_len).min(out_lsb.len());
                if out_offset < end {
                    s2.process_u2(&u2_buf[..input.len()], &p2, &terminal, d_scale, k_isi, use_m8, &mut out_lsb[out_offset..end]);
                }
                self.last_dc_acc = s2.dc_acc;
                self.last_reset_count = s2.reset_count;
            }
            self.u2_spare = u2_buf;
            return;
        }

        let mut u2_cur = std::mem::take(&mut self.u2_spare);
        u2_cur.resize(input.len(), 0.0);
        self.run_stage1_and_fir(input, &p1, coeffs, &mut u2_cur[..input.len()]);

        let mut next_out_buf = std::mem::take(&mut self.out_spare);
        if let Some(w) = self.s2_worker.as_mut() {
            if let Some(res) = w.collect() {
                let end = (res.out_offset + res.written).min(out_lsb.len());
                if res.out_offset < end {
                    let copy_n = end - res.out_offset;
                    out_lsb[res.out_offset..end].copy_from_slice(&res.out_buf[..copy_n]);
                }
                self.last_dc_acc = res.dc_acc;
                self.last_reset_count = res.reset_count;
                self.u2_spare = res.u2_buf;
                next_out_buf = res.out_buf;
            }
            let out_len = (input.len() + 7) / 8;
            w.submit(Stage2Job {
                u2_buf: u2_cur,
                len: input.len(),
                p2,
                terminal,
                d_scale,
                k_isi,
                use_m8,
                out_buf: next_out_buf,
                out_offset,
                out_len,
            });
        }
    }

    /// Wait for any in-flight Stage 2 chunk to finish and copy its output into `out_lsb`.
    pub fn flush_pipelined(&mut self, out_lsb: &mut [u8]) {
        if let Some(w) = self.s2_worker.as_mut() {
            if let Some(res) = w.collect() {
                let end = (res.out_offset + res.written).min(out_lsb.len());
                if res.out_offset < end {
                    let copy_n = end - res.out_offset;
                    out_lsb[res.out_offset..end].copy_from_slice(&res.out_buf[..copy_n]);
                }
                self.last_dc_acc = res.dc_acc;
                self.last_reset_count = res.reset_count;
                self.u2_spare = res.u2_buf;
                self.out_spare = res.out_buf;
            }
        }
        self.block_count += 1;
    }

    /// Process one block of `f64` samples at the DSD bit rate, writing packed
    /// Sony DSF **LSB-first** bytes into `out_lsb`.
    pub fn process_f64_lsb_slice(&mut self, input: &[f64], out_lsb: &mut [u8]) -> usize {
        if input.is_empty() {
            return 0;
        }
        if input.len() >= MASH7_PIPE_CHUNK * 2 {
            let mut sample_off = 0usize;
            let mut byte_off = 0usize;
            while sample_off < input.len() {
                let n = (input.len() - sample_off).min(MASH7_PIPE_CHUNK);
                self.push_pipelined_chunk(&input[sample_off..sample_off + n], byte_off, out_lsb);
                sample_off += n;
                byte_off += n / 8;
            }
            self.flush_pipelined(out_lsb);
            return byte_off.min(out_lsb.len());
        }

        let osr = self.dsd_rate as f64 / 44_100.0;
        let use_m8 = osr < 192.0;
        let p1 = get_mash7_stage1_params_for_osr(osr);
        let (p2, terminal) = get_mash7_stage2_params_for_osr(osr);
        let d_scale = osr_dither_scale(osr);
        let k_isi = isi_trellis_k_for_osr(osr);
        let coeffs = mash7_fir_coeffs();

        let mut u2_buf = std::mem::take(&mut self.u2_spare);
        u2_buf.resize(input.len(), 0.0);
        self.run_stage1_and_fir(input, &p1, coeffs, &mut u2_buf[..input.len()]);

        let written = if let Some(s2) = self.stage2_inline.as_mut() {
            let w = s2.process_u2(&u2_buf[..input.len()], &p2, &terminal, d_scale, k_isi, use_m8, out_lsb);
            self.last_dc_acc = s2.dc_acc;
            self.last_reset_count = s2.reset_count;
            self.u2_spare = u2_buf;
            w
        } else if let Some(worker) = self.s2_worker.as_mut() {
            let out_buf = std::mem::take(&mut self.out_spare);
            let out_len = (input.len() + 7) / 8;
            worker.submit(Stage2Job {
                u2_buf,
                len: input.len(),
                p2,
                terminal,
                d_scale,
                k_isi,
                use_m8,
                out_buf,
                out_offset: 0,
                out_len,
            });
            if let Some(res) = worker.collect() {
                let copy_n = res.written.min(out_lsb.len());
                out_lsb[..copy_n].copy_from_slice(&res.out_buf[..copy_n]);
                self.last_dc_acc = res.dc_acc;
                self.last_reset_count = res.reset_count;
                self.u2_spare = res.u2_buf;
                self.out_spare = res.out_buf;
                res.written
            } else {
                0
            }
        } else {
            self.u2_spare = u2_buf;
            0
        };

        self.block_count += 1;
        written
    }

    /// Process one block of `f32` samples, returning MSB-first packed DSD bytes.
    pub fn process(&mut self, input: &[f32]) -> Vec<u8> {
        let mut output = Vec::new();
        self.process_into(input, &mut output);
        output
    }

    /// Process one block of `f32` samples, appending MSB-first packed DSD bytes.
    pub fn process_into(&mut self, input: &[f32], output: &mut Vec<u8>) {
        let count = input.len();
        if count == 0 {
            return;
        }
        let mut f64_buf = Vec::with_capacity(count);
        f64_buf.extend(input.iter().map(|&v| v as f64));
        let max_bytes = (count + 8) / 8;
        let mut lsb_tmp = vec![0u8; max_bytes];
        let written = self.process_f64_lsb_slice(&f64_buf, &mut lsb_tmp);
        output.reserve(written);
        for &b in &lsb_tmp[..written] {
            output.push(b.reverse_bits());
        }
    }

    /// Current DC-balancer statistic (watermark window is `[32, 192]`).
    pub fn dc_level(&self) -> i64 {
        self.last_dc_acc
    }

    /// Number of watermark-triggered resets so far.
    pub fn reset_count(&self) -> u64 {
        self.last_reset_count
    }

    /// Number of blocks processed so far.
    pub fn blocks_processed(&self) -> u64 {
        self.block_count
    }
}

impl Default for Mash7Modulator {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(n: usize, freq: f32, rate: f32, amp: f32) -> Vec<f32> {
        (0..n)
            .map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / rate).sin())
            .collect()
    }

    fn density(bytes: &[u8]) -> f64 {
        let ones: u32 = bytes.iter().map(|&b| b.count_ones()).sum();
        ones as f64 / (bytes.len() * 8) as f64
    }

    #[test]
    fn t1_silence_is_stable() {
        let mut m = Mash7Modulator::new();
        let out = m.process(&vec![0.0f32; 2352]);
        assert!(!out.is_empty());
        assert_eq!(m.reset_count(), 0, "silence triggered a reset");
        assert!((DC_LOW..=DC_HIGH).contains(&m.dc_level()));
    }

    #[test]
    fn t2_tone_is_stable() {
        let mut m = Mash7Modulator::new();
        let input = sine(2352 * 8, 440.0, 44100.0, 0.5);
        let out = m.process(&input);
        assert!(!out.is_empty());
        assert_eq!(m.reset_count(), 0, "tone triggered a reset");
        assert!((DC_LOW..=DC_HIGH).contains(&m.dc_level()));
        let d = density(&out);
        assert!(d > 0.2 && d < 0.8, "density out of range: {d}");
    }

    #[test]
    fn t3_deterministic_for_seed() {
        let input = sine(1024, 440.0, 44100.0, 0.3);
        let a = Mash7Modulator::with_seed(7).process(&input);
        let b = Mash7Modulator::with_seed(7).process(&input);
        assert_eq!(a, b);
    }

    #[test]
    fn t4_different_seeds_diverge() {
        let input = sine(4096, 440.0, 44100.0, 0.3);
        let a = Mash7Modulator::with_seed(MASH7_DEFAULT_SEED_L).process(&input);
        let b = Mash7Modulator::with_seed(MASH7_DEFAULT_SEED_R).process(&input);
        assert_ne!(a, b);
    }

    #[test]
    fn t5_smoothing_filter_is_dc_normalized() {
        let coeffs = mash7_fir_coeffs();
        let s: f64 = coeffs.iter().sum();
        assert!((s - 1.0).abs() < 1e-12);
        for i in 0..MASH7_FIR_TAPS {
            assert_eq!(coeffs[i], coeffs[MASH7_FIR_TAPS - 1 - i]);
        }
    }

    #[test]
    fn t6_recovers_cleanly_after_overload_burst_dsd256() {
        use rustfft::{num_complex::Complex, FftPlanner};

        let dsd256 = 11_289_600u32;
        let mut m = Mash7Modulator::new();
        m.set_dsd_rate(dsd256);

        let burst: Vec<f64> = (0..131_072)
            .map(|i| 1.5 * (2.0 * PI * 1000.0 * i as f64 / dsd256 as f64).sin())
            .collect();
        let mut out_burst = vec![0u8; burst.len() / 8];
        m.process_f64_lsb_slice(&burst, &mut out_burst);

        let silence = vec![0.0f64; 262_144];
        let mut out_sil = vec![0u8; silence.len() / 8];
        m.process_f64_lsb_slice(&silence, &mut out_sil);

        let fft_n = 65_536usize;
        let skip_bytes = 16_384usize;
        let mut planner = FftPlanner::<f64>::new();
        let fft = planner.plan_fft_forward(fft_n);
        let mut win_sum = 0.0;
        let mut buf = vec![Complex::new(0.0, 0.0); fft_n];
        for k in 0..fft_n {
            let b_idx = skip_bytes + (k >> 3);
            let bit = (out_sil[b_idx] >> (k & 7)) & 1;
            let w = 0.5 - 0.5 * (2.0 * PI * k as f64 / fft_n as f64).cos();
            win_sum += w;
            buf[k].re = (if bit == 1 { 1.0 } else { -1.0 }) * w;
        }
        fft.process(&mut buf);

        let bin_hz = dsd256 as f64 / fft_n as f64;
        let bin_20k = (20_000.0 / bin_hz).floor() as usize;
        let scale2 = 4.0 / (win_sum * win_sum);
        let mut inband_pow = 0.0;
        for k in 4..=bin_20k {
            inband_pow += (buf[k].re * buf[k].re + buf[k].im * buf[k].im) * scale2;
        }
        let inband_db = 10.0 * inband_pow.max(1e-30).log10();
        assert!(inband_db < -110.0, "MASH-7 latched into hiss after overload! floor={:.2} dBFS", inband_db);
    }

    #[test]
    fn t7_spectral_benchmarks_dsd64_and_dsd256() {
        use rustfft::{num_complex::Complex, FftPlanner};

        let bh7 = |n: usize| -> Vec<f64> {
            (0..n)
                .map(|i| {
                    let s = (PI * i as f64 / n as f64).sin();
                    let s2 = s * s;
                    let s4 = s2 * s2;
                    s4 * s4 * s4 // sin^12: 7-term exact-zero-endpoint window (<-280 dB sidelobe)
                })
                .collect()
        };

        let measure = |dsd_rate: u32, amp: f64, fft_n: usize| -> (f64, f64) {
            let skip = 65_536usize;
            let total = skip + fft_n;
            let sig_bin = ((1000.0 * fft_n as f64) / dsd_rate as f64).round().max(1.0) as usize;
            let freq = sig_bin as f64 * dsd_rate as f64 / fft_n as f64;
            let input: Vec<f64> = (0..total)
                .map(|i| amp * (2.0 * PI * freq * i as f64 / dsd_rate as f64).sin())
                .collect();
            let mut out = vec![0u8; total / 8];
            let mut m = Mash7Modulator::new();
            m.set_dsd_rate(dsd_rate);
            m.process_f64_lsb_slice(&input, &mut out);

            let win = bh7(fft_n);
            let mut buf: Vec<Complex<f64>> = (0..fft_n)
                .map(|i| {
                    let idx = skip + i;
                    let bit = (out[idx >> 3] >> (idx & 7)) & 1;
                    Complex::new((if bit == 1 { 1.0 } else { -1.0 }) * win[i], 0.0)
                })
                .collect();
            FftPlanner::<f64>::new().plan_fft_forward(fft_n).process(&mut buf);

            let df = dsd_rate as f64 / fft_n as f64;
            let bin_20 = (20.0 / df).ceil() as usize;
            let bin_20k = (20_000.0 / df).floor() as usize;
            let mut sig_p = 0.0;
            let mut harm_p = 0.0;
            let mut noise_p = 0.0;
            for b in bin_20..=bin_20k {
                let p = buf[b].norm_sqr();
                if (b as isize - sig_bin as isize).abs() <= 7 {
                    sig_p += p;
                } else {
                    let mut is_h = false;
                    for h in 2..=19 {
                        let hb = h * sig_bin;
                        if hb <= bin_20k && (b as isize - hb as isize).abs() <= 2 {
                            harm_p += p;
                            is_h = true;
                            break;
                        }
                    }
                    if !is_h {
                        noise_p += p;
                    }
                }
            }
            let snr = 10.0 * (sig_p / noise_p.max(1e-35)).log10();
            let thd = 10.0 * (harm_p / sig_p.max(1e-35)).log10();
            (snr, thd)
        };

        let (snr64, thd64) = measure(2_822_400, 0.501187, 524_288);
        assert!(snr64 >= 153.0, "DSD64 -6 dBFS SNR too low: {snr64:.2} dB");
        assert!(thd64 <= -168.0, "DSD64 -6 dBFS THD too high: {thd64:.2} dB");

        let (snr256, _) = measure(11_289_600, 0.707946, 524_288);
        assert!(snr256 >= 225.0, "DSD256 -3 dBFS SNR too low: {snr256:.2} dB");

        let (snr512, _) = measure(22_579_200, 0.707946, 524_288);
        assert!(snr512 >= 255.0, "DSD512 -3 dBFS SNR too low: {snr512:.2} dB");
    }
}
