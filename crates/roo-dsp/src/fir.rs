use std::f64::consts::PI;
use serde::{Deserialize, Serialize};

#[inline]
pub fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let half_x = x / 2.0;
    for k in 1..=60 {
        term *= half_x / k as f64;
        let t2 = term * term;
        sum += t2;
        if t2 < sum * 1e-17 {
            break;
        }
    }
    sum
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InterpolatePhase {
    Linear,
    Minimum,
    Intermediate,
}

#[inline]
pub fn interpolate_sample(p0: f64, p1: f64, p2: f64, p3: f64, t: f64, phase: InterpolatePhase) -> f64 {
    match phase {
        InterpolatePhase::Minimum => interpolate_minimum(p0, p1, p2, p3, t),
        InterpolatePhase::Linear => interpolate_linear(p0, p1, p2, p3, t),
        InterpolatePhase::Intermediate => interpolate_intermediate(p0, p1, p2, p3, t),
    }
}

#[inline]
pub fn interpolate_linear(p0: f64, p1: f64, p2: f64, p3: f64, t: f64) -> f64 {
    let t2 = t * t;
    let t3 = t2 * t;
    let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
    let h10 = t3 - 2.0 * t2 + t;
    let h01 = -2.0 * t3 + 3.0 * t2;
    let h11 = t3 - t2;
    let m1 = 0.5 * (p2 - p0);
    let m2 = 0.5 * (p3 - p1);
    let y = h00 * p1 + h10 * m1 + h01 * p2 + h11 * m2;
    y.clamp(-1.0, 1.0)
}

#[inline]
pub fn interpolate_minimum(p0: f64, p1: f64, p2: f64, _p3: f64, t: f64) -> f64 {
    let d0 = p1 - p0;
    let d1 = p2 - p1;
    // Exact Newton backward quadratic interpolation using 2nd difference (d1 - d0)
    let y = p1 + t * d1 + 0.5 * t * (t - 1.0) * (d1 - d0);
    y.clamp(-1.0, 1.0)
}

#[inline]
pub fn interpolate_intermediate(p0: f64, p1: f64, p2: f64, p3: f64, t: f64) -> f64 {
    let t2 = t * t;
    let t3 = t2 * t;
    let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
    let h10 = t3 - 2.0 * t2 + t;
    let h01 = -2.0 * t3 + 3.0 * t2;
    let h11 = t3 - t2;
    let m1 = 0.5 * (p2 - p0);
    let m2 = 0.5 * (p3 - p1);
    let y_lin = h00 * p1 + h10 * m1 + h01 * p2 + h11 * m2;
    let d0 = p1 - p0;
    let d1 = p2 - p1;
    let y_min = p1 + t * d1 + 0.5 * t * (t - 1.0) * (d1 - d0);
    let y = 0.35 * y_lin + 0.65 * y_min;
    y.clamp(-1.0, 1.0)
}

pub fn get_hermite_tab(period: usize) -> Vec<f64> {
    let mut tab = vec![0.0; period * 4];
    for k in 0..period {
        let t = k as f64 / period as f64;
        let t2 = t * t;
        let t3 = t2 * t;
        let o = k * 4;
        tab[o] = 2.0 * t3 - 3.0 * t2 + 1.0;
        tab[o + 1] = t3 - 2.0 * t2 + t;
        tab[o + 2] = -2.0 * t3 + 3.0 * t2;
        tab[o + 3] = t3 - t2;
    }
    tab
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhaseEntry {
    pub k0: i32,
    pub t: usize,
    pub g: Vec<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolyphaseBank {
    pub p: usize,
    pub q: usize,
    pub entries: Vec<PhaseEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FirFilter {
    pub h: Vec<f64>,
    pub s: usize,
    pub lo: i32,
    pub hi: i32,
    pub ratio: f64,
    pub integer_ratio: bool,
    pub fs_out: f64,
    pub src_rate: f64,
    pub minimum_phase: bool,
    pub taps: usize,
    pub poly_phases: Option<PolyphaseBank>,
}

pub fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a
}

#[inline(always)]
fn catmull_rom4(y0: f64, y1: f64, y2: f64, y3: f64, mu: f64) -> f64 {
    let mu2 = mu * mu;
    let a0 = -0.5 * y0 + 1.5 * y1 - 1.5 * y2 + 0.5 * y3;
    let a1 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let a2 = -0.5 * y0 + 0.5 * y2;
    ((a0 * mu + a1) * mu2) + (a2 * mu + y1)
}

/// Build an exact analytic rational polyphase bank (`P / Q`) directly from `tap_fn(t)` in 64-bit float,
/// completely eliminating sub-sample table interpolation error (`s = 32` linear interpolation ceiling)
/// and normalizing each phase row to exact 0 dB DC gain.
pub fn build_fir_phases_exact<F: Fn(f64) -> f64>(
    fs_out: f64,
    src_rate: f64,
    lo: i32,
    hi: i32,
    tap_fn: &F,
) -> Option<PolyphaseBank> {
    let fs_u = fs_out.round() as usize;
    let src_u = src_rate.round() as usize;
    if fs_u == 0 || src_u == 0 {
        return None;
    }
    let g = gcd(fs_u, src_u);
    let p = fs_u / g;
    let q = src_u / g;

    if p < 1 || p > 4096 {
        return None;
    }

    let lo_i64 = lo as i64;
    let hi_i64 = hi as i64;
    let p_i64 = p as i64;
    let q_i64 = q as i64;
    let inv_q = 1.0 / (q as f64);

    let mut entries = Vec::with_capacity(p);

    for phi in 0..p {
        let phi_i64 = phi as i64;
        let k0 = (((phi_i64 - hi_i64) * q_i64) as f64 / p_i64 as f64).ceil() as i64;
        let a = phi_i64 * q_i64 - k0 * p_i64 - lo_i64 * q_i64;
        let t = (a / p_i64) + 1;

        if t < 1 || t > 8192 {
            entries.push(PhaseEntry {
                k0: 0,
                t: 0,
                g: Vec::new(),
            });
            continue;
        }

        let t_usize = t as usize;
        let mut g_vec = vec![0.0f64; t_usize];
        let mut row_sum = 0.0;

        for j in 0..t_usize {
            let t_eval = (phi_i64 * q_i64 - (k0 + j as i64) * p_i64) as f64 * inv_q;
            let v = tap_fn(t_eval);
            g_vec[j] = v;
            row_sum += v;
        }

        if row_sum.abs() > 1e-12 {
            let inv_sum = 1.0 / row_sum;
            for v in &mut g_vec {
                *v *= inv_sum;
            }
        }

        entries.push(PhaseEntry {
            k0: k0 as i32,
            t: t_usize,
            g: g_vec,
        });
    }

    Some(PolyphaseBank { p, q, entries })
}

pub fn build_fir_phases(gf: &FirFilter) -> Option<PolyphaseBank> {
    let fs_out = gf.fs_out.round() as usize;
    let src_rate = gf.src_rate.round() as usize;
    if fs_out == 0 || src_rate == 0 {
        return None;
    }
    let g = gcd(fs_out, src_rate);
    let p = fs_out / g;
    let q = src_rate / g;

    if p < 1 || p > 4096 {
        return None;
    }

    let h = &gf.h;
    let s = gf.s as i64;
    let lo = gf.lo as i64;
    let hi = gf.hi as i64;
    let max_j = (hi - lo) * s;
    let p_i64 = p as i64;
    let q_i64 = q as i64;

    let mut entries = Vec::with_capacity(p);

    for phi in 0..p {
        let phi_i64 = phi as i64;
        let k0 = (((phi_i64 - hi) * q_i64) as f64 / p_i64 as f64).ceil() as i64;
        let a = phi_i64 * q_i64 - k0 * p_i64 - lo * q_i64; // exact integer = (t0 - lo) * Q
        let t = (a / p_i64) + 1;

        if t < 1 || t > 8192 {
            entries.push(PhaseEntry {
                k0: 0,
                t: 0,
                g: Vec::new(),
            });
            continue;
        }

        let n0 = s * a;
        let sp = s * p_i64;
        let t_usize = t as usize;
        let mut g_vec = vec![0.0f64; t_usize];

        for j in 0..t_usize {
            let num = n0 - (j as i64) * sp;
            let mut j0 = num / q_i64;
            if j0 < 0 {
                j0 = 0;
            } else if j0 > max_j {
                j0 = max_j;
            }
            let rem = num - j0 * q_i64;
            let j0_u = j0 as usize;
            if rem <= 0 {
                g_vec[j] = if j0_u < h.len() { h[j0_u] } else { 0.0 };
            } else {
                let y0 = if j0_u > 0 && j0_u - 1 < h.len() { h[j0_u - 1] } else { 0.0 };
                let y1 = if j0_u < h.len() { h[j0_u] } else { 0.0 };
                let y2 = if j0_u + 1 < h.len() { h[j0_u + 1] } else { 0.0 };
                let y3 = if j0_u + 2 < h.len() { h[j0_u + 2] } else { 0.0 };
                g_vec[j] = catmull_rom4(y0, y1, y2, y3, rem as f64 / q as f64);
            }
        }

        let row_sum: f64 = g_vec.iter().sum();
        if row_sum.abs() > 1e-12 {
            let inv_sum = 1.0 / row_sum;
            for v in &mut g_vec {
                *v *= inv_sum;
            }
        }

        entries.push(PhaseEntry {
            k0: k0 as i32,
            t: t_usize,
            g: g_vec,
        });
    }

    Some(PolyphaseBank {
        p,
        q,
        entries,
    })
}

#[cfg(target_arch = "x86_64")]
#[cfg_attr(all(target_feature = "avx2", target_feature = "fma"), inline(always))]
#[cfg_attr(not(all(target_feature = "avx2", target_feature = "fma")), target_feature(enable = "avx2,fma"))]
unsafe fn dot_product_avx2_fma(x: &[f64], g: &[f64]) -> f64 {
    use std::arch::x86_64::*;
    let len = x.len().min(g.len());
    let px = x.as_ptr();
    let pg = g.as_ptr();

    let mut acc0 = _mm256_setzero_pd();
    let mut acc1 = _mm256_setzero_pd();
    let mut acc2 = _mm256_setzero_pd();
    let mut acc3 = _mm256_setzero_pd();
    let mut j = 0usize;

    while j + 16 <= len {
        let vx0 = _mm256_loadu_pd(px.add(j));
        let vg0 = _mm256_loadu_pd(pg.add(j));
        acc0 = _mm256_fmadd_pd(vx0, vg0, acc0);

        let vx1 = _mm256_loadu_pd(px.add(j + 4));
        let vg1 = _mm256_loadu_pd(pg.add(j + 4));
        acc1 = _mm256_fmadd_pd(vx1, vg1, acc1);

        let vx2 = _mm256_loadu_pd(px.add(j + 8));
        let vg2 = _mm256_loadu_pd(pg.add(j + 8));
        acc2 = _mm256_fmadd_pd(vx2, vg2, acc2);

        let vx3 = _mm256_loadu_pd(px.add(j + 12));
        let vg3 = _mm256_loadu_pd(pg.add(j + 12));
        acc3 = _mm256_fmadd_pd(vx3, vg3, acc3);

        j += 16;
    }

    if j + 8 <= len {
        let vx0 = _mm256_loadu_pd(px.add(j));
        let vg0 = _mm256_loadu_pd(pg.add(j));
        acc0 = _mm256_fmadd_pd(vx0, vg0, acc0);

        let vx1 = _mm256_loadu_pd(px.add(j + 4));
        let vg1 = _mm256_loadu_pd(pg.add(j + 4));
        acc1 = _mm256_fmadd_pd(vx1, vg1, acc1);
        j += 8;
    }

    let mut sum256 = _mm256_add_pd(_mm256_add_pd(acc0, acc1), _mm256_add_pd(acc2, acc3));
    if j + 4 <= len {
        let vx = _mm256_loadu_pd(px.add(j));
        let vg = _mm256_loadu_pd(pg.add(j));
        sum256 = _mm256_fmadd_pd(vx, vg, sum256);
        j += 4;
    }

    let hi128 = _mm256_extractf128_pd::<1>(sum256);
    let lo128 = _mm256_castpd256_pd128(sum256);
    let s128 = _mm_add_pd(lo128, hi128);
    let shuf = _mm_unpackhi_pd(s128, s128);
    let s64 = _mm_add_sd(s128, shuf);
    let mut acc = _mm_cvtsd_f64(s64);

    while j < len {
        acc += *px.add(j) * *pg.add(j);
        j += 1;
    }
    acc
}

/// Fused stereo AVX2+FMA 64-bit dot product: loads filter kernel taps once for both
/// channels across 4 independent 256-bit FMA accumulators (8 taps/iter stereo).
#[cfg(target_arch = "x86_64")]
#[cfg_attr(all(target_feature = "avx2", target_feature = "fma"), inline(always))]
#[cfg_attr(not(all(target_feature = "avx2", target_feature = "fma")), target_feature(enable = "avx2,fma"))]
unsafe fn dot_product_stereo_avx2_fma(xl: &[f64], xr: &[f64], g: &[f64]) -> (f64, f64) {
    use std::arch::x86_64::*;
    let len = xl.len().min(xr.len()).min(g.len());
    let pxl = xl.as_ptr();
    let pxr = xr.as_ptr();
    let pg = g.as_ptr();

    let mut l0 = _mm256_setzero_pd();
    let mut l1 = _mm256_setzero_pd();
    let mut r0 = _mm256_setzero_pd();
    let mut r1 = _mm256_setzero_pd();
    let mut j = 0usize;

    while j + 8 <= len {
        let vg0 = _mm256_loadu_pd(pg.add(j));
        let vg1 = _mm256_loadu_pd(pg.add(j + 4));

        l0 = _mm256_fmadd_pd(_mm256_loadu_pd(pxl.add(j)), vg0, l0);
        r0 = _mm256_fmadd_pd(_mm256_loadu_pd(pxr.add(j)), vg0, r0);

        l1 = _mm256_fmadd_pd(_mm256_loadu_pd(pxl.add(j + 4)), vg1, l1);
        r1 = _mm256_fmadd_pd(_mm256_loadu_pd(pxr.add(j + 4)), vg1, r1);
        j += 8;
    }

    let mut sum_l256 = _mm256_add_pd(l0, l1);
    let mut sum_r256 = _mm256_add_pd(r0, r1);
    if j + 4 <= len {
        let vg = _mm256_loadu_pd(pg.add(j));
        sum_l256 = _mm256_fmadd_pd(_mm256_loadu_pd(pxl.add(j)), vg, sum_l256);
        sum_r256 = _mm256_fmadd_pd(_mm256_loadu_pd(pxr.add(j)), vg, sum_r256);
        j += 4;
    }

    #[inline(always)]
    unsafe fn hsum256(v: __m256d) -> f64 {
        let hi128 = _mm256_extractf128_pd::<1>(v);
        let lo128 = _mm256_castpd256_pd128(v);
        let s128 = _mm_add_pd(lo128, hi128);
        let shuf = _mm_unpackhi_pd(s128, s128);
        _mm_cvtsd_f64(_mm_add_sd(s128, shuf))
    }

    let mut acc_l = hsum256(sum_l256);
    let mut acc_r = hsum256(sum_r256);
    while j < len {
        let gval = *pg.add(j);
        acc_l += *pxl.add(j) * gval;
        acc_r += *pxr.add(j) * gval;
        j += 1;
    }
    (acc_l, acc_r)
}

/// ARM64 NEON + FMA 64-bit dot product (4 independent `float64x2_t` accumulators = 8 f64/iter,
/// saturating all 4 of Apple Silicon's 128-bit NEON FMA pipelines).
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn dot_product_neon_fma(x: &[f64], g: &[f64]) -> f64 {
    use std::arch::aarch64::*;
    let n = x.len().min(g.len());
    let px = x.as_ptr();
    let pg = g.as_ptr();

    let mut v0 = vdupq_n_f64(0.0);
    let mut v1 = vdupq_n_f64(0.0);
    let mut v2 = vdupq_n_f64(0.0);
    let mut v3 = vdupq_n_f64(0.0);

    let mut i = 0usize;
    let n8 = n & !7;
    while i < n8 {
        v0 = vfmaq_f64(v0, vld1q_f64(px.add(i)), vld1q_f64(pg.add(i)));
        v1 = vfmaq_f64(v1, vld1q_f64(px.add(i + 2)), vld1q_f64(pg.add(i + 2)));
        v2 = vfmaq_f64(v2, vld1q_f64(px.add(i + 4)), vld1q_f64(pg.add(i + 4)));
        v3 = vfmaq_f64(v3, vld1q_f64(px.add(i + 6)), vld1q_f64(pg.add(i + 6)));
        i += 8;
    }
    let n2 = n & !1;
    while i < n2 {
        v0 = vfmaq_f64(v0, vld1q_f64(px.add(i)), vld1q_f64(pg.add(i)));
        i += 2;
    }

    let sum01 = vaddq_f64(v0, v1);
    let sum23 = vaddq_f64(v2, v3);
    let mut acc = vaddvq_f64(vaddq_f64(sum01, sum23));
    if i < n {
        acc += *px.add(i) * *pg.add(i);
    }
    acc
}

/// Fused stereo ARM64 NEON+FMA 64-bit dot product: shares kernel loads across L/R.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn dot_product_stereo_neon_fma(xl: &[f64], xr: &[f64], g: &[f64]) -> (f64, f64) {
    use std::arch::aarch64::*;
    let n = xl.len().min(xr.len()).min(g.len());
    let pxl = xl.as_ptr();
    let pxr = xr.as_ptr();
    let pg = g.as_ptr();

    let mut l0 = vdupq_n_f64(0.0);
    let mut l1 = vdupq_n_f64(0.0);
    let mut r0 = vdupq_n_f64(0.0);
    let mut r1 = vdupq_n_f64(0.0);

    let mut i = 0usize;
    let n4 = n & !3;
    while i < n4 {
        let g0 = vld1q_f64(pg.add(i));
        let g1 = vld1q_f64(pg.add(i + 2));
        l0 = vfmaq_f64(l0, vld1q_f64(pxl.add(i)), g0);
        r0 = vfmaq_f64(r0, vld1q_f64(pxr.add(i)), g0);
        l1 = vfmaq_f64(l1, vld1q_f64(pxl.add(i + 2)), g1);
        r1 = vfmaq_f64(r1, vld1q_f64(pxr.add(i + 2)), g1);
        i += 4;
    }
    let n2 = n & !1;
    while i < n2 {
        let g0 = vld1q_f64(pg.add(i));
        l0 = vfmaq_f64(l0, vld1q_f64(pxl.add(i)), g0);
        r0 = vfmaq_f64(r0, vld1q_f64(pxr.add(i)), g0);
        i += 2;
    }

    let mut acc_l = vaddvq_f64(vaddq_f64(l0, l1));
    let mut acc_r = vaddvq_f64(vaddq_f64(r0, r1));
    if i < n {
        let gv = *pg.add(i);
        acc_l += *pxl.add(i) * gv;
        acc_r += *pxr.add(i) * gv;
    }
    (acc_l, acc_r)
}

/// Vectorized 64-bit dot product with compile-time AVX2+FMA (x86_64) or NEON+FMA (aarch64).
#[inline(always)]
pub fn polyphase_dot_product(x: &[f64], g: &[f64]) -> f64 {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2", target_feature = "fma"))]
    {
        return unsafe { dot_product_avx2_fma(x, g) };
    }
    #[cfg(all(target_arch = "x86_64", not(all(target_feature = "avx2", target_feature = "fma"))))]
    {
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            return unsafe { dot_product_avx2_fma(x, g) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        return unsafe { dot_product_neon_fma(x, g) };
    }
    #[cfg(not(any(
        all(target_arch = "x86_64", target_feature = "avx2", target_feature = "fma"),
        target_arch = "aarch64"
    )))]
    {
        let t = x.len().min(g.len());
        let mut s0 = 0.0f64;
        let mut s1 = 0.0f64;
        let mut s2 = 0.0f64;
        let mut s3 = 0.0f64;
        let chunks = t / 4;
        let mut j = 0usize;
        for _ in 0..chunks {
            s0 += x[j] * g[j];
            s1 += x[j + 1] * g[j + 1];
            s2 += x[j + 2] * g[j + 2];
            s3 += x[j + 3] * g[j + 3];
            j += 4;
        }
        let mut acc = (s0 + s1) + (s2 + s3);
        while j < t {
            acc += x[j] * g[j];
            j += 1;
        }
        acc
    }
}

/// Fused stereo vectorized 64-bit dot product sharing filter kernel loads between L and R.
#[inline(always)]
pub fn polyphase_dot_product_stereo(xl: &[f64], xr: &[f64], g: &[f64]) -> (f64, f64) {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2", target_feature = "fma"))]
    {
        return unsafe { dot_product_stereo_avx2_fma(xl, xr, g) };
    }
    #[cfg(all(target_arch = "x86_64", not(all(target_feature = "avx2", target_feature = "fma"))))]
    {
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            return unsafe { dot_product_stereo_avx2_fma(xl, xr, g) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        return unsafe { dot_product_stereo_neon_fma(xl, xr, g) };
    }
    #[cfg(not(any(
        all(target_arch = "x86_64", target_feature = "avx2", target_feature = "fma"),
        target_arch = "aarch64"
    )))]
    {
        let t = xl.len().min(xr.len()).min(g.len());
        let mut l0 = 0.0f64;
        let mut l1 = 0.0f64;
        let mut r0 = 0.0f64;
        let mut r1 = 0.0f64;
        let mut j = 0usize;
        while j + 4 <= t {
            let g0 = g[j];
            let g1 = g[j + 1];
            let g2 = g[j + 2];
            let g3 = g[j + 3];
            l0 += xl[j] * g0 + xl[j + 1] * g1;
            r0 += xr[j] * g0 + xr[j + 1] * g1;
            l1 += xl[j + 2] * g2 + xl[j + 3] * g3;
            r1 += xr[j + 2] * g2 + xr[j + 3] * g3;
            j += 4;
        }
        let mut acc_l = l0 + l1;
        let mut acc_r = r0 + r1;
        while j < t {
            let gv = g[j];
            acc_l += xl[j] * gv;
            acc_r += xr[j] * gv;
            j += 1;
        }
        (acc_l, acc_r)
    }
}

fn fir_upsample_chunk_stereo(
    left: &[f64],
    right: &[f64],
    in_len: usize,
    gf: &FirFilter,
    ratio: f64,
    chunk_start: usize,
    dst_l: &mut [f64],
    dst_r: &mut [f64],
) {
    if let Some(ph) = &gf.poly_phases {
        let p = ph.p;
        let q = ph.q as i64;
        let mut phi = chunk_start % p;
        let mut block = (chunk_start / p) as i64;
        for i in 0..dst_l.len() {
            let entry = &ph.entries[phi];
            let k_base = entry.k0 as i64 + block * q;
            let t = entry.t;
            if k_base >= 0 && (k_base as usize + t) <= in_len {
                let start = k_base as usize;
                let (vl, vr) = polyphase_dot_product_stereo(
                    &left[start..start + t],
                    &right[start..start + t],
                    &entry.g[..t],
                );
                dst_l[i] = vl;
                dst_r[i] = vr;
            } else {
                let out_idx = chunk_start + i;
                dst_l[i] = fir_sample(left, in_len, out_idx, ratio, gf);
                dst_r[i] = fir_sample(right, in_len, out_idx, ratio, gf);
            }
            phi += 1;
            if phi == p {
                phi = 0;
                block += 1;
            }
        }
    } else {
        for i in 0..dst_l.len() {
            let out_idx = chunk_start + i;
            dst_l[i] = fir_sample(left, in_len, out_idx, ratio, gf);
            dst_r[i] = fir_sample(right, in_len, out_idx, ratio, gf);
        }
    }
}

/// Multi-core fused-stereo polyphase FIR range upsampler for `[start_idx..end_idx]`.
pub fn fir_upsample_range_stereo(
    left: &[f64],
    right: &[f64],
    gf: &FirFilter,
    ratio: f64,
    start_idx: usize,
    end_idx: usize,
) -> (Vec<f64>, Vec<f64>) {
    let in_len = left.len().min(right.len());
    let count = end_idx.saturating_sub(start_idx);
    if count == 0 {
        return (Vec::new(), Vec::new());
    }
    let mut out_l = vec![0.0f64; count];
    let mut out_r = vec![0.0f64; count];

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 12);

    if workers > 1 && count >= 2048 {
        let chunk_size = ((count + workers - 1) / workers).max(1024);
        std::thread::scope(|s| {
            for (c_idx, (dst_l, dst_r)) in out_l
                .chunks_mut(chunk_size)
                .zip(out_r.chunks_mut(chunk_size))
                .enumerate()
            {
                let cs = start_idx + c_idx * chunk_size;
                s.spawn(move || {
                    crate::set_macos_dsp_thread_qos();
                    fir_upsample_chunk_stereo(left, right, in_len, gf, ratio, cs, dst_l, dst_r);
                });
            }
        });
    } else {
        fir_upsample_chunk_stereo(left, right, in_len, gf, ratio, start_idx, &mut out_l, &mut out_r);
    }

    (out_l, out_r)
}

#[inline]
pub fn fir_sample(input: &[f64], in_len: usize, out_idx: usize, ratio: f64, gf: &FirFilter) -> f64 {
    // Fast path: contiguous polyphase scan with precomputed bank (AVX2+FMA 8-wide / 4-way unrolled)
    if let Some(ph) = &gf.poly_phases {
        let phi = out_idx % ph.p;
        let entry = &ph.entries[phi];
        let k_base = entry.k0 as i64 + (out_idx / ph.p) as i64 * ph.q as i64;
        let t = entry.t;
        if k_base >= 0 && (k_base as usize + t) <= in_len {
            let start = k_base as usize;
            return polyphase_dot_product(&input[start..start + t], &entry.g[..t]);
        }
        // The same coefficients where the filter reaches past either end of the input
        let first = (-k_base).clamp(0, t as i64) as usize;
        let last = (in_len as i64 - k_base).clamp(first as i64, t as i64) as usize;
        return entry.g[first..last].iter().enumerate().map(|(i, g)| g * input[(k_base + (first + i) as i64) as usize]).sum();
    }

    let h = &gf.h;
    let s = gf.s as f64;
    let lo = gf.lo as i64;
    let hi = gf.hi as i64;

    let mut k_start = ((out_idx as f64 - hi as f64) / ratio).ceil() as i64;
    let mut k_end = ((out_idx as f64 - lo as f64) / ratio).floor() as i64;
    if k_start < 0 {
        k_start = 0;
    }
    if k_end > in_len.saturating_sub(1) as i64 {
        k_end = in_len.saturating_sub(1) as i64;
    }
    if k_start > k_end {
        return 0.0;
    }

    let mut acc = 0.0;
    if gf.integer_ratio {
        let r = ratio.round() as i64;
        let mut m = out_idx as i64 - k_start * r - lo;
        for k in k_start..=k_end {
            if m >= 0 && (m as usize) < h.len() {
                acc += input[k as usize] * h[m as usize];
            }
            m -= r;
        }
    } else {
        let mut t = out_idx as f64 - k_start as f64 * ratio;
        let max_j = (hi - lo) as f64 * s;
        for k in k_start..=k_end {
            let mut j = (t - lo as f64) * s;
            if j < 0.0 {
                j = 0.0;
            } else if j > max_j {
                j = max_j;
            }
            let j0 = j.floor() as usize;
            let frac = j - j0 as f64;
            if j0 + 1 < h.len() {
                acc += input[k as usize] * (h[j0] + frac * (h[j0 + 1] - h[j0]));
            } else if j0 < h.len() {
                acc += input[k as usize] * h[j0];
            }
            t -= ratio;
        }
    }
    acc
}

pub fn kaiser_sinc_fir(fs_out: f64, src_rate: f64, as_db: f64, fc_factor: f64, trans_factor: f64) -> FirFilter {
    let fc = (fc_factor * src_rate / 2.0).min(0.45 * fs_out);
    let trans = trans_factor * src_rate;
    let beta = 0.1102 * (as_db - 8.7);
    let l_cap = (150e6 / src_rate / 2.0).floor() as i32;
    let mut l = (((as_db - 7.95) * fs_out / (2.0 * 14.347 * trans)).ceil() as i32).min(l_cap);
    if l < 8 { l = 8; }

    let ratio = fs_out / src_rate;
    let integer_ratio = (ratio - ratio.round()).abs() < 1e-9;
    let s = if integer_ratio { 1 } else { 32 };

    let i0_beta = bessel_i0(beta);
    let ext_tap = |t: f64| -> f64 {
        if t.abs() > l as f64 {
            return 0.0;
        }
        let x = 2.0 * fc * t / fs_out;
        let s_val = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
        let u = t / l as f64;
        let w = bessel_i0(beta * (0.0f64.max(1.0 - u * u)).sqrt()) / i0_beta;
        (2.0 * fc / fs_out) * s_val * w
    };

    let half = l * s as i32;
    let n = (2 * half + 2) as usize;
    let mut h = vec![0.0; n];
    for j in -half..=half {
        h[(j + half) as usize] = ext_tap(j as f64 / s as f64);
    }
    let sum: f64 = h[..n - 1].iter().sum();
    let g = ratio * s as f64 / sum;
    for x in &mut h {
        *x *= g;
    }

    let mut filter = FirFilter {
        h,
        s,
        lo: -l,
        hi: l,
        ratio,
        integer_ratio,
        fs_out,
        src_rate,
        minimum_phase: false,
        taps: (2 * half + 1) as usize,
        poly_phases: None,
    };
    filter.poly_phases = build_fir_phases_exact(fs_out, src_rate, -l, l, &ext_tap)
        .or_else(|| build_fir_phases(&filter));
    filter
}

/// 精準，線性相位 (Precise, Linear Phase)
/// 
/// 演算法特點：
/// - Kaiser 窗多相 FIR，阻帶衰減 As >= 140 dB
/// - 通帶 0 ~ 20kHz 絕對平坦（漣波 < 0.0005 dB）
/// - 奈奎斯特截止過渡帶極陡峭，徹底杜絕超聲鏡像洩漏
/// - 對稱衝激響應，全頻段群延遲恆定，絕對零相位失真
pub fn build_precise_linear_filter(fs_out: f64, src_rate: f64) -> FirFilter {
    let ratio = fs_out / src_rate;
    let integer_ratio = (ratio - ratio.round()).abs() < 1e-9;
    let s = if integer_ratio { 1 } else { 32 };

    let as_db = 140.0;
    let beta = 0.1102 * (as_db - 8.7);
    let nyq = (src_rate / 2.0).min(fs_out / 2.0);
    let fc = (0.4767 * src_rate).min(0.485 * fs_out);
    let trans = (nyq - fc).max(0.04 * src_rate);
    let l_in = (((as_db - 7.95) / (2.0 * 14.347 * (trans / src_rate))).ceil() as i32).clamp(64, 192);
    let l = (l_in as f64 * ratio).round().max(8.0) as i32;

    let i0_beta = bessel_i0(beta);
    let half = l * s as i32;
    let n = (2 * half + 2) as usize;
    let mut h = vec![0.0; n];

    let tap_fn = |t: f64| -> f64 {
        if t.abs() > l as f64 {
            return 0.0;
        }
        let x = 2.0 * fc * t / fs_out;
        let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
        let u = t / l as f64;
        let w = bessel_i0(beta * (0.0f64.max(1.0 - u * u)).sqrt()) / i0_beta;
        (2.0 * fc / fs_out) * sinc * w
    };

    for j in -half..=half {
        h[(j + half) as usize] = tap_fn(j as f64 / s as f64);
    }

    let sum: f64 = h[..n - 1].iter().sum();
    let g = if sum.abs() > 1e-12 { ratio * s as f64 / sum } else { 1.0 };
    for x in &mut h {
        *x *= g;
    }

    let mut filter = FirFilter {
        h,
        s,
        lo: -l,
        hi: l,
        ratio,
        integer_ratio,
        fs_out,
        src_rate,
        minimum_phase: false,
        taps: (2 * half + 1) as usize,
        poly_phases: None,
    };
    filter.poly_phases = build_fir_phases_exact(fs_out, src_rate, -l, l, &tap_fn)
        .or_else(|| build_fir_phases(&filter));
    filter
}

/// 精準，最小相位 (Precise, Minimum Phase)
/// 
/// 演算法特點：
/// - 具備與「精準，線性相位」完全相同的頻率響應與 140dB 深度阻帶
/// - 透過複倒頻譜希爾伯特變換（Spectral Factorization）將零點完全反射至單位圓內
/// - 預響鈴嚴格為零（Zero Pre-ringing），瞬態能量集中於起始點，打擊樂衝擊感凝聚凌厲
pub fn build_precise_min_filter(fs_out: f64, src_rate: f64) -> FirFilter {
    let lin = build_precise_linear_filter(fs_out, src_rate);
    crate::phase::linear_to_minimum_phase(&lin)
}

/// 平滑，線性相位 (Smooth, Linear Phase)
/// 
/// 演算法特點：
/// - 高斯加窗平滑滾降（Slow Roll-off），大幅降低時域響鈴（Ringing 降低 > 80%）
/// - 階躍與衝激瞬態響應極佳，消除高頻生硬數位感
/// - 線性相位對稱結構，群延遲恆定，音場自然開闊
pub fn build_smooth_linear_filter(fs_out: f64, src_rate: f64) -> FirFilter {
    let ratio = fs_out / src_rate;
    let integer_ratio = (ratio - ratio.round()).abs() < 1e-9;
    let s = if integer_ratio { 1 } else { 32 };

    let fc = (0.45 * src_rate).min(0.45 * fs_out);
    let l_in = 32i32;
    let l = (l_in as f64 * ratio).round().max(8.0) as i32;
    let sigma = 0.35 * l as f64;

    let half = l * s as i32;
    let n = (2 * half + 2) as usize;
    let mut h = vec![0.0; n];

    let tap_fn = |t: f64| -> f64 {
        if t.abs() > l as f64 {
            return 0.0;
        }
        let x = 2.0 * fc * t / fs_out;
        let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
        let w = (-0.5 * (t / sigma) * (t / sigma)).exp();
        (2.0 * fc / fs_out) * sinc * w
    };

    for j in -half..=half {
        h[(j + half) as usize] = tap_fn(j as f64 / s as f64);
    }

    let sum: f64 = h[..n - 1].iter().sum();
    let g = if sum.abs() > 1e-12 { ratio * s as f64 / sum } else { 1.0 };
    for x in &mut h {
        *x *= g;
    }

    let mut filter = FirFilter {
        h,
        s,
        lo: -l,
        hi: l,
        ratio,
        integer_ratio,
        fs_out,
        src_rate,
        minimum_phase: false,
        taps: (2 * half + 1) as usize,
        poly_phases: None,
    };
    filter.poly_phases = build_fir_phases_exact(fs_out, src_rate, -l, l, &tap_fn)
        .or_else(|| build_fir_phases(&filter));
    filter
}

/// 平滑，最小相位 (Smooth, Minimum Phase)
/// 
/// 演算法特點：
/// - 結合平滑濾波器的低震盪特性與最小相位的零預響鈴（Zero Pre-ringing）
/// - 衝激響應完全無前響鈴，後響鈴極其短促（僅 1~2 個微幅振盪即回歸平靜）
/// - 最符合人耳聽覺物理心理遮蔽效應，音色溫潤柔和，極具類比黑膠韻味
pub fn build_smooth_min_filter(fs_out: f64, src_rate: f64) -> FirFilter {
    let lin = build_smooth_linear_filter(fs_out, src_rate);
    crate::phase::linear_to_minimum_phase(&lin)
}

/// 延伸磚牆，線性相位 (poly-ext2, Linear Phase)
///
/// 已不在濾波器選單中，仍供 sinc-M 在 FFT 引擎不適用時（例如降頻）使用。
///
/// 演算法特點：
/// - 超高階 Kaiser 窗多相 Sinc 濾波器（單側 640 輸入取樣點，總跨度 1,281 階，As = 175 dB）
/// - 截止頻率 0.4875 * fs_in（44.1kHz 下約 21.50 kHz），0–20.8 kHz 通帶延伸極致平坦（< ±0.0001 dB）
/// - 超窄過渡帶（~400 Hz），於奈奎斯特點（22.05 kHz）即達 -170 dB 以上磚牆級完全抑鏡
/// - 嚴格線性相位對稱，高頻空氣感、空間殘響與微細節分離度最高
pub fn build_poly_ext2_filter(fs_out: f64, src_rate: f64) -> FirFilter {
    let ratio = fs_out / src_rate;
    let integer_ratio = (ratio - ratio.round()).abs() < 1e-9;
    let s = if integer_ratio { 1 } else { 32 };

    let as_db = 175.0;
    let beta = 0.1102 * (as_db - 8.7);
    let fc = (0.4875 * src_rate).min(0.492 * fs_out);
    let l_in = 640i32;
    let l = (l_in as f64 * ratio).round().max(16.0) as i32;

    let i0_beta = bessel_i0(beta);
    let half = l * s as i32;
    let n = (2 * half + 2) as usize;
    let mut h = vec![0.0; n];

    let tap_fn = |t: f64| -> f64 {
        if t.abs() > l as f64 {
            return 0.0;
        }
        let x = 2.0 * fc * t / fs_out;
        let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
        let u = t / l as f64;
        let w = bessel_i0(beta * (0.0f64.max(1.0 - u * u)).sqrt()) / i0_beta;
        (2.0 * fc / fs_out) * sinc * w
    };

    for j in -half..=half {
        h[(j + half) as usize] = tap_fn(j as f64 / s as f64);
    }

    let sum: f64 = h[..n - 1].iter().sum();
    let g = if sum.abs() > 1e-12 { ratio * s as f64 / sum } else { 1.0 };
    for x in &mut h {
        *x *= g;
    }

    let mut filter = FirFilter {
        h,
        s,
        lo: -l,
        hi: l,
        ratio,
        integer_ratio,
        fs_out,
        src_rate,
        minimum_phase: false,
        taps: (2 * half + 1) as usize,
        poly_phases: None,
    };
    filter.poly_phases = build_fir_phases_exact(fs_out, src_rate, -l, l, &tap_fn)
        .or_else(|| build_fir_phases(&filter));
    filter
}

/// 切趾延伸磚牆，線性相位 (poly-ext3, Apodizing Extended Brickwall)
///
/// 演算法特點：
/// - 超長階切趾（Apodizing）Kaiser 窗多相 Sinc 濾波器（單側 2,048 輸入取樣點，總跨度 4,097 輸入階；4x 為 16,385 階、16x 為 65,537 階）
/// - 阻帶設計衰減 As = 195 dB（beta ≈ 20.53），截止頻率 fc = 0.4820 * fs_in（44.1kHz 下為 21.256 kHz）
/// - 通帶延伸至 21.00 kHz 完全平坦（0.0000 dB），並於原始奈奎斯特頻率前 450 Hz（21.60 kHz）即提前垂直截斷至 -210.4 dB（22.05 kHz 達 -229.1 dB）
/// - 專為消除早期數位錄音（1980s/1990s CD 母帶 ADC）在 22.05 kHz 附近殘留的預響鈴與混疊瑕疵而設計，兼具極致解析與溫潤滑順度
pub fn build_poly_ext3_filter(fs_out: f64, src_rate: f64) -> FirFilter {
    let ratio = fs_out / src_rate;
    let integer_ratio = (ratio - ratio.round()).abs() < 1e-9;
    let s = if integer_ratio { 1 } else { 32 };

    let as_db = 195.0;
    let beta = 0.1102 * (as_db - 8.7);
    let fc = (0.4820 * src_rate).min(0.490 * fs_out);
    let l_in = 2048i32;
    let l = (l_in as f64 * ratio).round().max(16.0) as i32;

    let i0_beta = bessel_i0(beta);
    let half = l * s as i32;
    let n = (2 * half + 2) as usize;
    let mut h = vec![0.0; n];

    let tap_fn = |t: f64| -> f64 {
        if t.abs() > l as f64 {
            return 0.0;
        }
        let x = 2.0 * fc * t / fs_out;
        let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
        let u = t / l as f64;
        let w = bessel_i0(beta * (0.0f64.max(1.0 - u * u)).sqrt()) / i0_beta;
        (2.0 * fc / fs_out) * sinc * w
    };

    for j in -half..=half {
        h[(j + half) as usize] = tap_fn(j as f64 / s as f64);
    }

    let sum: f64 = h[..n - 1].iter().sum();
    let g = if sum.abs() > 1e-12 { ratio * s as f64 / sum } else { 1.0 };
    for x in &mut h {
        *x *= g;
    }

    let mut filter = FirFilter {
        h,
        s,
        lo: -l,
        hi: l,
        ratio,
        integer_ratio,
        fs_out,
        src_rate,
        minimum_phase: false,
        taps: (2 * half + 1) as usize,
        poly_phases: None,
    };
    filter.poly_phases = build_fir_phases_exact(fs_out, src_rate, -l, l, &tap_fn)
        .or_else(|| build_fir_phases(&filter));
    filter
}

fn build_pure_gaussian_poly_sinc_filter(
    fs_out: f64,
    src_rate: f64,
    l_in: i32,
    fc_ratio: f64,
    sigma_ratio: f64,
) -> FirFilter {
    let ratio = fs_out / src_rate;
    let integer_ratio = (ratio - ratio.round()).abs() < 1e-9;
    let s = if integer_ratio { 1 } else { 32 };

    let fc = (fc_ratio * src_rate).min(0.490 * fs_out);
    let l = (l_in as f64 * ratio).round().max(16.0) as i32;
    let sigma = sigma_ratio * l as f64;

    let half = l * s as i32;
    let n = (2 * half + 2) as usize;
    let mut h = vec![0.0; n];

    let tap_fn = |t: f64| -> f64 {
        if t.abs() > l as f64 {
            return 0.0;
        }
        let x = 2.0 * fc * t / fs_out;
        let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
        let u = t / sigma;
        let w = (-0.5 * u * u).exp();
        (2.0 * fc / fs_out) * sinc * w
    };

    for j in -half..=half {
        h[(j + half) as usize] = tap_fn(j as f64 / s as f64);
    }

    let sum: f64 = h[..n - 1].iter().sum();
    let g = if sum.abs() > 1e-12 { ratio * s as f64 / sum } else { 1.0 };
    for x in &mut h {
        *x *= g;
    }

    let mut filter = FirFilter {
        h,
        s,
        lo: -l,
        hi: l,
        ratio,
        integer_ratio,
        fs_out,
        src_rate,
        minimum_phase: false,
        taps: (2 * half + 1) as usize,
        poly_phases: None,
    };
    filter.poly_phases = build_fir_phases_exact(fs_out, src_rate, -l, l, &tap_fn)
        .or_else(|| build_fir_phases(&filter));
    filter
}

/// 高斯長階，線性相位 (gauss-long, Linear Phase)
///
/// 演算法特點：
/// - 純高斯窗（Pure Gaussian Window）加權長階多相 Sinc 濾波器（單側 224 輸入取樣點，總跨度 449 階）
/// - sigma = 0.17 * L，窗邊緣自然衰減 < -150 dB，無截斷旁瓣洩漏
/// - 截止頻率 0.476 * fs_in（44.1kHz 下約 20.99 kHz），0–20 kHz 通帶極致平坦，奈奎斯特點即達 -140 dB 以上深度阻帶抑制
/// - 嚴格線性相位對稱，時域衝激響應呈平滑高斯包絡、無硬切邊震盪，兼顧高解析、寬鬆音場與自然瞬態
pub fn build_hq_poly_sinc_gauss_long_filter(fs_out: f64, src_rate: f64) -> FirFilter {
    build_pure_gaussian_poly_sinc_filter(fs_out, src_rate, 224, 0.476, 0.17)
}

/// 高斯寬頻，線性相位 (roo-ps-gauss-long, Linear Phase)
///
/// Every number follows from three design goals and textbook window theory; nothing is fitted to
/// another product. A Gaussian window with a standard deviation of `sigma` samples has a Gaussian
/// spectrum with a standard deviation of `sf = fs / (2 pi sigma)`. Multiplying the ideal sinc by it
/// smears the ideal cut-off at `fc` into `H(f) = Q((f - fc) / sf)`, where `Q` is the Gaussian tail
/// probability. The goals, for 44.1 kHz sources (other rates scale):
///
/// 1. At most 0.0001 dB down at 21 kHz: `1 - H = 1.15e-5`, so `fc` is 4.234 `sf` above 21 kHz.
/// 2. Images from 22.05 kHz up at -200 dB: `H = 1e-10`, so `fc` is 6.361 `sf` below 22.05 kHz.
///    A 32-bit sample resolves about -193 dB.
/// 3. The shortest ringing that allows both. The two distances fill the whole transition band, so
///    `sf` = 1050 / (4.234 + 6.361) = 99.1 Hz, `sigma` = 70.8 samples and `fc` = 21,420 Hz.
///
/// Cutting the window off at 7 `sigma` (496 samples a side, 993 taps) leaves the truncation error
/// below goal 2; at 6 `sigma` it would limit the image suppression to -195 dB.
///
/// When downsampling, the goals apply to the output rate, which is where aliases would land.
pub fn build_roo_ps_gauss_long_filter(fs_out: f64, src_rate: f64) -> FirFilter {
    const PASS: f64 = 21_000.0 / 44_100.0;
    const STOP: f64 = 0.5;
    const Z_PASS: f64 = 4.234;
    const Z_STOP: f64 = 6.361;
    const WINDOW_SIGMAS: f64 = 7.0;

    let sf = (STOP - PASS) / (Z_PASS + Z_STOP);
    let fc = STOP - Z_STOP * sf;
    let sigma = 1.0 / (2.0 * PI * sf);
    let half = (WINDOW_SIGMAS * sigma).ceil();

    // Source samples per sample of the lower rate. A polyphase row holds at most 8192 taps, which
    // widens the transition band for steps of more than 8:1.
    let step = (src_rate / fs_out).max(1.0);
    let l_in = ((half * step).ceil() as i32).min(4095);
    build_pure_gaussian_poly_sinc_filter(fs_out, src_rate, l_in, fc / step, sigma / half)
}

pub fn build_gauss_filter(fs_out: f64, src_rate: f64, minimum_phase: bool) -> FirFilter {
    if minimum_phase {
        build_smooth_min_filter(fs_out, src_rate)
    } else {
        build_smooth_linear_filter(fs_out, src_rate)
    }
}

/// True Dolph-Chebyshev symmetric window of odd length `m = 2*l + 1` with equiripple
/// sidelobe attenuation `as_db` (dB), computed via exact Chebyshev polynomial + IDFT.
pub fn dolph_chebyshev_window(m: usize, as_db: f64) -> Vec<f64> {
    if m <= 3 {
        return vec![1.0; m];
    }
    let atten = as_db.clamp(20.0, 180.0);
    let r = 10.0f64.powf(atten / 20.0);
    let n_ord = (m - 1) as f64;
    let beta = (r.acosh() / n_ord).cosh();

    let mut planner = rustfft::FftPlanner::<f64>::new();
    let ifft = planner.plan_fft_inverse(m);
    let mut spec = Vec::with_capacity(m);
    let half = (m - 1) as f64 * 0.5;
    for k in 0..m {
        let x = beta * (PI * k as f64 / m as f64).cos();
        let mag = if x.abs() <= 1.0 {
            (n_ord * x.acos()).cos()
        } else {
            let v = (n_ord * x.abs().acosh()).cosh();
            if x < 0.0 && (m - 1) % 2 == 1 { -v } else { v }
        };
        // Shift phase so the symmetric peak lands at index `half`
        let shift = -2.0 * PI * k as f64 * half / m as f64;
        spec.push(rustfft::num_complex::Complex::new(mag * shift.cos(), mag * shift.sin()));
    }
    ifft.process(&mut spec);

    let mut w: Vec<f64> = spec.iter().map(|c| c.re.max(0.0)).collect();
    let peak = w.iter().cloned().fold(0.0f64, f64::max);
    if peak > 1e-12 {
        for v in &mut w {
            *v /= peak;
        }
    }
    w
}

pub fn windowed_sinc_fir(fs_out: f64, src_rate: f64, cutoff_rel: f64, taps: usize, window: &str) -> FirFilter {
    windowed_sinc_fir_ext(fs_out, src_rate, cutoff_rel, taps, window, 0.25, 100.0)
}

pub fn windowed_sinc_fir_ext(
    fs_out: f64,
    src_rate: f64,
    cutoff_rel: f64,
    taps: usize,
    window: &str,
    sigma_rel: f64,
    as_db: f64,
) -> FirFilter {
    let ratio = fs_out / src_rate;
    let integer_ratio = (ratio - ratio.round()).abs() < 1e-9;
    let s = if integer_ratio { 1 } else { 32 };

    // Cutoff must remain below source Nyquist (< 1.0 * src_nyq) to suppress ultrasonic mirror images
    let eff_cut = cutoff_rel.clamp(0.70, 0.995);
    let fc = (eff_cut * src_rate / 2.0).min(0.485 * fs_out);
    // `taps` is input-rate polyphase tap count (consistent across 2x/4x/8x/16x ratios)
    let l_in = ((taps as f64 / 2.0).round() as i32).max(8);
    let l = (l_in as f64 * ratio).round().max(8.0) as i32;

    let cheb_table = if window == "chebyshev" {
        Some(dolph_chebyshev_window((2 * l + 1) as usize, as_db))
    } else {
        None
    };

    let kaiser_beta = if window == "kaiser" {
        if as_db > 50.0 {
            0.1102 * (as_db - 8.7)
        } else if as_db > 21.0 {
            0.5842 * (as_db - 21.0).powf(0.4) + 0.07886 * (as_db - 21.0)
        } else {
            0.0
        }
    } else {
        0.0
    };
    let kaiser_i0_beta = if window == "kaiser" { bessel_i0(kaiser_beta) } else { 1.0 };

    let half = l * s as i32;
    let n = (2 * half + 2) as usize;
    let mut h = vec![0.0; n];

    let tap_fn = |t: f64| -> f64 {
        if t.abs() > l as f64 {
            return 0.0;
        }
        let x = 2.0 * fc * t / fs_out;
        let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
        let phase = PI * (t + l as f64) / (2.0 * l as f64);
        let w = match window {
            "blackmanHarris" => {
                let a0 = 0.35875;
                let a1 = 0.48829;
                let a2 = 0.14128;
                let a3 = 0.01168;
                a0 - a1 * (2.0 * phase).cos() + a2 * (4.0 * phase).cos() - a3 * (6.0 * phase).cos()
            }
            "hann" => (phase.sin()).powi(2),
            "hamming" => 0.54 - 0.46 * (2.0 * phase).cos(),
            "blackman" => 0.42 - 0.5 * (2.0 * phase).cos() + 0.08 * (4.0 * phase).cos(),
            "nuttall" => {
                let a0 = 0.355768;
                let a1 = 0.487396;
                let a2 = 0.144232;
                let a3 = 0.012604;
                a0 - a1 * (2.0 * phase).cos() + a2 * (4.0 * phase).cos() - a3 * (6.0 * phase).cos()
            }
            "blackmanNuttall" => {
                let a0 = 0.3635819;
                let a1 = 0.4891775;
                let a2 = 0.1365995;
                let a3 = 0.0106411;
                a0 - a1 * (2.0 * phase).cos() + a2 * (4.0 * phase).cos() - a3 * (6.0 * phase).cos()
            }
            "gauss" => {
                let sigma = (sigma_rel.clamp(0.12, 0.50)) * l as f64;
                (-0.5 * (t / sigma).powi(2)).exp()
            }
            "chebyshev" => {
                let tbl = cheb_table.as_ref().unwrap();
                let pos = (t + l as f64).clamp(0.0, (tbl.len() - 1) as f64);
                let idx = pos.floor() as usize;
                let frac = pos - idx as f64;
                if idx + 1 < tbl.len() {
                    tbl[idx] + frac * (tbl[idx + 1] - tbl[idx])
                } else {
                    tbl[idx]
                }
            }
            "kaiser" => {
                let u = t / l as f64;
                let arg = (0.0f64.max(1.0 - u * u)).sqrt();
                bessel_i0(kaiser_beta * arg) / kaiser_i0_beta
            }
            _ => 1.0, // rectangular
        };
        (2.0 * fc / fs_out) * sinc * w
    };

    for j in -half..=half {
        h[(j + half) as usize] = tap_fn(j as f64 / s as f64);
    }

    let sum: f64 = h[..n - 1].iter().sum();
    let g = if sum.abs() > 1e-12 { ratio * s as f64 / sum } else { 1.0 };
    for x in &mut h {
        *x *= g;
    }

    let mut filter = FirFilter {
        h,
        s,
        lo: -l,
        hi: l,
        ratio,
        integer_ratio,
        fs_out,
        src_rate,
        minimum_phase: false,
        taps: (2 * half + 1) as usize,
        poly_phases: None,
    };
    filter.poly_phases = build_fir_phases_exact(fs_out, src_rate, -l, l, &tap_fn)
        .or_else(|| build_fir_phases(&filter));
    filter
}

fn compute_halfband_coeffs_uncached(clamped_taps: usize) -> (usize, [f64; 32]) {
    // Clamp to odd 4k+3 >= 15 and <= 127 (k_max = 31)
    let k_count = ((clamped_taps + 1) / 4).max(4); // number of symmetric odd pairs (47 -> 12, 23 -> 6)
    let half = 2 * k_count - 1; // 47 -> 23, 23 -> 11
    let beta = if clamped_taps >= 43 {
        11.5
    } else if clamped_taps >= 31 {
        10.2
    } else {
        9.0
    };
    let i0_beta = bessel_i0(beta);

    let mut coeffs = [0.0f64; 32];
    let mut half_sum = 0.0f64;
    for k in 0..k_count {
        let m = (2 * k + 1) as f64; // odd offset in 2x domain
        let sinc_arg = 0.5 * PI * m;
        let sinc = sinc_arg.sin() / sinc_arg;
        let u = m / (half as f64 + 1.0);
        let w = bessel_i0(beta * (1.0 - u * u).max(0.0).sqrt()) / i0_beta;
        let c = 0.5 * sinc * w;
        coeffs[k] = c;
        half_sum += c;
    }
    let norm = if half_sum.abs() > 1e-12 {
        0.5 / half_sum
    } else {
        1.0
    };
    for k in 0..k_count {
        coeffs[k] *= norm;
    }
    (k_count, coeffs)
}

fn compute_halfband_coeffs(taps: usize) -> (usize, [f64; 32]) {
    let clamped_taps = taps.clamp(15, 127);
    // Lock-free fast paths for the two standard Stage-1B / Stage-1.5 tap counts
    if clamped_taps == 47 {
        static HB47: std::sync::OnceLock<(usize, [f64; 32])> = std::sync::OnceLock::new();
        return *HB47.get_or_init(|| compute_halfband_coeffs_uncached(47));
    }
    if clamped_taps == 23 {
        static HB23: std::sync::OnceLock<(usize, [f64; 32])> = std::sync::OnceLock::new();
        return *HB23.get_or_init(|| compute_halfband_coeffs_uncached(23));
    }
    static HALFBAND_CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<usize, (usize, [f64; 32])>>,
    > = std::sync::OnceLock::new();
    let cache = HALFBAND_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(&cached) = guard.get(&clamped_taps) {
            return cached;
        }
    }
    let result = compute_halfband_coeffs_uncached(clamped_taps);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(clamped_taps, result);
    }
    result
}

/// Fast 2x Half-Band Polyphase FIR mono interpolator writing into a caller-provided buffer.
pub fn upsample_halfband_2x_mono_into(pcm: &[f64], taps: usize, out: &mut Vec<f64>) {
    let n = pcm.len();
    out.clear();
    if n == 0 {
        return;
    }
    let (k_count, coeffs) = compute_halfband_coeffs(taps);
    out.resize(n * 2, 0.0);
    let last = n - 1;
    let interior_start = k_count - 1;
    let interior_end = n.saturating_sub(k_count + 1);

    for i in 0..n {
        out[i * 2] = pcm[i];
        let mut acc = 0.0f64;
        if i >= interior_start && i < interior_end {
            for k in 0..k_count {
                acc += coeffs[k] * (pcm[i - k] + pcm[i + 1 + k]);
            }
        } else {
            let ii = i as isize;
            for k in 0..k_count {
                let idx0 = (ii - k as isize).clamp(0, last as isize) as usize;
                let idx1 = (ii + 1 + k as isize).clamp(0, last as isize) as usize;
                acc += coeffs[k] * (pcm[idx0] + pcm[idx1]);
            }
        }
        out[i * 2 + 1] = acc;
    }
}

/// Fast 2x Half-Band Polyphase FIR mono interpolator for Stage-1B+ DSD upsampling.
pub fn upsample_halfband_2x_mono(pcm: &[f64], taps: usize) -> Vec<f64> {
    let mut out = Vec::new();
    upsample_halfband_2x_mono_into(pcm, taps, &mut out);
    out
}

/// Fast 2x Half-Band Polyphase FIR stereo interpolator writing into caller-provided buffers.
pub fn upsample_halfband_2x_stereo_into(
    in_l: &[f64],
    in_r: &[f64],
    taps: usize,
    out_l: &mut Vec<f64>,
    out_r: &mut Vec<f64>,
) {
    let n = in_l.len().min(in_r.len());
    out_l.clear();
    out_r.clear();
    if n == 0 {
        return;
    }

    let (k_count, coeffs) = compute_halfband_coeffs(taps);

    out_l.resize(n * 2, 0.0);
    out_r.resize(n * 2, 0.0);
    let last = n - 1;

    let interior_start = k_count - 1;
    let interior_end = n.saturating_sub(k_count + 1);

    for i in 0..n {
        out_l[i * 2] = in_l[i];
        out_r[i * 2] = in_r[i];

        if i >= interior_start && i < interior_end {
            let mut acc_l = 0.0f64;
            let mut acc_r = 0.0f64;
            for k in 0..k_count {
                let c = coeffs[k];
                let il0 = i - k;
                let il1 = i + 1 + k;
                acc_l += c * (in_l[il0] + in_l[il1]);
                acc_r += c * (in_r[il0] + in_r[il1]);
            }
            out_l[i * 2 + 1] = acc_l;
            out_r[i * 2 + 1] = acc_r;
        } else {
            let mut acc_l = 0.0f64;
            let mut acc_r = 0.0f64;
            let ii = i as isize;
            for k in 0..k_count {
                let c = coeffs[k];
                let idx0 = (ii - k as isize).clamp(0, last as isize) as usize;
                let idx1 = (ii + 1 + k as isize).clamp(0, last as isize) as usize;
                acc_l += c * (in_l[idx0] + in_l[idx1]);
                acc_r += c * (in_r[idx0] + in_r[idx1]);
            }
            out_l[i * 2 + 1] = acc_l;
            out_r[i * 2 + 1] = acc_r;
        }
    }
}

/// Fast 2x Half-Band Polyphase FIR stereo interpolator for Stage 1.5 DSD upsampling.
/// Exact `2*i` samples pass through untouched (`h[0] = 1.0`), while `2*i + 1` samples
/// evaluate only the symmetric non-zero odd-offset Kaiser-windowed sinc taps.
/// Supported odd `4k + 3` tap counts (`47` -> beta 11.5, `23` -> beta 9.0; other values clamped).
pub fn upsample_halfband_2x_stereo(in_l: &[f64], in_r: &[f64], taps: usize) -> (Vec<f64>, Vec<f64>) {
    let mut out_l = Vec::new();
    let mut out_r = Vec::new();
    upsample_halfband_2x_stereo_into(in_l, in_r, taps, &mut out_l, &mut out_r);
    (out_l, out_r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_upsample_halfband_2x_stereo_dc_and_image_suppression() {
        let dc_l = vec![0.75f64; 128];
        let dc_r = vec![-0.42f64; 128];
        let (out_l, out_r) = upsample_halfband_2x_stereo(&dc_l, &dc_r, 47);
        assert_eq!(out_l.len(), 256);
        assert_eq!(out_r.len(), 256);
        for i in 30..220 {
            assert!((out_l[i] - 0.75).abs() < 1e-12, "DC L mismatch at {}: {}", i, out_l[i]);
            assert!((out_r[i] - (-0.42)).abs() < 1e-12, "DC R mismatch at {}: {}", i, out_r[i]);
        }

        // Sine at 0.1 * fs_in -> after 2x, should remain pure 0.05 * fs_out
        let n = 512usize;
        let sig_l: Vec<f64> = (0..n).map(|i| (2.0 * PI * 0.1 * i as f64).sin()).collect();
        let sig_r: Vec<f64> = (0..n).map(|i| (2.0 * PI * 0.1 * i as f64).cos()).collect();
        let (up_l, up_r) = upsample_halfband_2x_stereo(&sig_l, &sig_r, 47);
        let mut max_err = 0.0f64;
        for i in 80..(up_l.len() - 80) {
            let exp_l = (2.0 * PI * 0.05 * i as f64).sin();
            let exp_r = (2.0 * PI * 0.05 * i as f64).cos();
            max_err = max_err.max((up_l[i] - exp_l).abs()).max((up_r[i] - exp_r).abs());
        }
        assert!(max_err < 1e-5, "Halfband 47-tap 2x sine error too large: {}", max_err);
    }
}
