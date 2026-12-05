use std::f64::consts::PI;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BiquadType {
    Lowpass,
    Highpass,
    Peaking,
    Lowshelf,
    Highshelf,
    Notch,
    Bandpass,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeqBand {
    #[serde(rename = "type")]
    pub filter_type: BiquadType,
    pub f0: f64,
    #[serde(default)]
    pub gain_db: f64,
    #[serde(default = "default_q")]
    pub q: f64,
}

fn default_q() -> f64 { 0.7071 }

#[derive(Debug, Clone)]
pub struct BiquadCoeffs {
    pub b0: f64,
    pub b1: f64,
    pub b2: f64,
    pub a1: f64,
    pub a2: f64,
}

pub fn biquad_coeffs(filter_type: BiquadType, fs: f64, f0: f64, gain_db: f64, q: f64) -> Option<BiquadCoeffs> {
    if fs <= 0.0 || f0 <= 0.0 || f0 >= 0.499 * fs {
        return None;
    }
    let a_gain = 10.0f64.powf(gain_db / 40.0);
    let w0 = 2.0 * PI * f0 / fs;
    let cos_w0 = w0.cos();
    let sin_w0 = w0.sin();
    let alpha = sin_w0 / (2.0 * q.max(1e-4));

    let (b0, b1, b2, a0, a1, a2) = match filter_type {
        BiquadType::Lowpass => {
            let b1 = 1.0 - cos_w0;
            let b0 = b1 / 2.0;
            let b2 = b0;
            let a0 = 1.0 + alpha;
            let a1 = -2.0 * cos_w0;
            let a2 = 1.0 - alpha;
            (b0, b1, b2, a0, a1, a2)
        }
        BiquadType::Highpass => {
            let b1 = -(1.0 + cos_w0);
            let b0 = (1.0 + cos_w0) / 2.0;
            let b2 = b0;
            let a0 = 1.0 + alpha;
            let a1 = -2.0 * cos_w0;
            let a2 = 1.0 - alpha;
            (b0, b1, b2, a0, a1, a2)
        }
        BiquadType::Peaking => {
            let b0 = 1.0 + alpha * a_gain;
            let b1 = -2.0 * cos_w0;
            let b2 = 1.0 - alpha * a_gain;
            let a0 = 1.0 + alpha / a_gain;
            let a1 = -2.0 * cos_w0;
            let a2 = 1.0 - alpha / a_gain;
            (b0, b1, b2, a0, a1, a2)
        }
        BiquadType::Lowshelf => {
            let sqrt_a = a_gain.sqrt();
            let b0 = a_gain * ((a_gain + 1.0) - (a_gain - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha);
            let b1 = 2.0 * a_gain * ((a_gain - 1.0) - (a_gain + 1.0) * cos_w0);
            let b2 = a_gain * ((a_gain + 1.0) - (a_gain - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha);
            let a0 = (a_gain + 1.0) + (a_gain - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha;
            let a1 = -2.0 * ((a_gain - 1.0) + (a_gain + 1.0) * cos_w0);
            let a2 = (a_gain + 1.0) + (a_gain - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha;
            (b0, b1, b2, a0, a1, a2)
        }
        BiquadType::Highshelf => {
            let sqrt_a = a_gain.sqrt();
            let b0 = a_gain * ((a_gain + 1.0) + (a_gain - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha);
            let b1 = -2.0 * a_gain * ((a_gain - 1.0) + (a_gain + 1.0) * cos_w0);
            let b2 = a_gain * ((a_gain + 1.0) + (a_gain - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha);
            let a0 = (a_gain + 1.0) - (a_gain - 1.0) * cos_w0 + 2.0 * sqrt_a * alpha;
            let a1 = 2.0 * ((a_gain - 1.0) - (a_gain + 1.0) * cos_w0);
            let a2 = (a_gain + 1.0) - (a_gain - 1.0) * cos_w0 - 2.0 * sqrt_a * alpha;
            (b0, b1, b2, a0, a1, a2)
        }
        BiquadType::Notch => {
            let b0 = 1.0;
            let b1 = -2.0 * cos_w0;
            let b2 = 1.0;
            let a0 = 1.0 + alpha;
            let a1 = -2.0 * cos_w0;
            let a2 = 1.0 - alpha;
            (b0, b1, b2, a0, a1, a2)
        }
        BiquadType::Bandpass => {
            let b0 = alpha;
            let b1 = 0.0;
            let b2 = -alpha;
            let a0 = 1.0 + alpha;
            let a1 = -2.0 * cos_w0;
            let a2 = 1.0 - alpha;
            (b0, b1, b2, a0, a1, a2)
        }
    };

    Some(BiquadCoeffs {
        b0: b0 / a0,
        b1: b1 / a0,
        b2: b2 / a0,
        a1: a1 / a0,
        a2: a2 / a0,
    })
}

#[derive(Debug, Clone)]
pub struct PeqChain {
    pub pre_gain_lin: f64,
    pub biquads: Vec<BiquadCoeffs>,
}

#[derive(Debug, Clone)]
pub struct PeqState {
    pub r1_l: Vec<f64>,
    pub r2_l: Vec<f64>,
    pub r1_r: Vec<f64>,
    pub r2_r: Vec<f64>,
}

impl PeqChain {
    pub fn new(fs: f64, pre_gain_db: f64, bands: &[PeqBand]) -> Self {
        let pre_gain_lin = 10.0f64.powf(pre_gain_db / 20.0);
        let mut biquads = Vec::new();
        for b in bands {
            if let Some(c) = biquad_coeffs(b.filter_type, fs, b.f0, b.gain_db, b.q) {
                biquads.push(c);
            }
        }
        Self { pre_gain_lin, biquads }
    }

    pub fn create_state(&self) -> PeqState {
        let n = self.biquads.len();
        PeqState {
            r1_l: vec![0.0; n],
            r2_l: vec![0.0; n],
            r1_r: vec![0.0; n],
            r2_r: vec![0.0; n],
        }
    }

    #[inline]
    pub fn process_pair(&self, st: &mut PeqState, x_l: f64, x_r: f64) -> (f64, f64) {
        let mut l = x_l * self.pre_gain_lin;
        let mut r = x_r * self.pre_gain_lin;

        for (i, b) in self.biquads.iter().enumerate() {
            // Direct Form II Transposed - Left Channel
            let y_l = b.b0 * l + st.r1_l[i];
            st.r1_l[i] = b.b1 * l - b.a1 * y_l + st.r2_l[i];
            st.r2_l[i] = b.b2 * l - b.a2 * y_l;
            l = y_l;

            // Direct Form II Transposed - Right Channel
            let y_r = b.b0 * r + st.r1_r[i];
            st.r1_r[i] = b.b1 * r - b.a1 * y_r + st.r2_r[i];
            st.r2_r[i] = b.b2 * r - b.a2 * y_r;
            r = y_r;
        }

        (l, r)
    }

    pub fn apply_arrays(&self, in_l: &[f64], in_r: &[f64], out_l: &mut [f64], out_r: &mut [f64]) {
        let n = in_l.len().min(in_r.len()).min(out_l.len()).min(out_r.len());
        out_l[..n].copy_from_slice(&in_l[..n]);
        out_r[..n].copy_from_slice(&in_r[..n]);
        self.apply_in_place(&mut out_l[..n], &mut out_r[..n]);
    }

    /// Zero-allocation in-place stereo PEQ filtering with register-resident band-outer DF2T
    /// and 128-bit stereo FMA processing both channels simultaneously per sample.
    pub fn apply_in_place(&self, left: &mut [f64], right: &mut [f64]) {
        let n = left.len().min(right.len());
        if n == 0 {
            return;
        }
        let left = &mut left[..n];
        let right = &mut right[..n];

        if (self.pre_gain_lin - 1.0).abs() >= 1e-15 {
            let g = self.pre_gain_lin;
            for x in left.iter_mut() {
                *x *= g;
            }
            for x in right.iter_mut() {
                *x *= g;
            }
        }

        for b in &self.biquads {
            apply_biquad_df2t_stereo(b.b0, b.b1, b.b2, b.a1, b.a2, left, right);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[cfg_attr(all(target_feature = "avx2", target_feature = "fma"), inline(always))]
#[cfg_attr(not(all(target_feature = "avx2", target_feature = "fma")), target_feature(enable = "avx2,fma"))]
unsafe fn apply_biquad_df2t_stereo_fma(
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    left: &mut [f64],
    right: &mut [f64],
) {
    use std::arch::x86_64::*;
    let n = left.len().min(right.len());
    let pl = left.as_mut_ptr();
    let pr = right.as_mut_ptr();

    let vb0 = _mm_set1_pd(b0);
    let vb1 = _mm_set1_pd(b1);
    let vb2 = _mm_set1_pd(b2);
    let vna1 = _mm_set1_pd(-a1);
    let vna2 = _mm_set1_pd(-a2);
    let mut vr1 = _mm_setzero_pd();
    let mut vr2 = _mm_setzero_pd();

    for i in 0..n {
        let vx = _mm_set_pd(*pr.add(i), *pl.add(i));
        let vy = _mm_fmadd_pd(vb0, vx, vr1);
        let t1 = _mm_fmadd_pd(vb1, vx, vr2);
        vr1 = _mm_fmadd_pd(vna1, vy, t1);
        vr2 = _mm_fmadd_pd(vna2, vy, _mm_mul_pd(vb2, vx));
        _mm_storel_pd(pl.add(i), vy);
        _mm_storeh_pd(pr.add(i), vy);
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn apply_biquad_df2t_stereo_neon(
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    left: &mut [f64],
    right: &mut [f64],
) {
    use std::arch::aarch64::*;
    let n = left.len().min(right.len());
    let pl = left.as_mut_ptr();
    let pr = right.as_mut_ptr();

    let vb0 = vdupq_n_f64(b0);
    let vb1 = vdupq_n_f64(b1);
    let vb2 = vdupq_n_f64(b2);
    let vna1 = vdupq_n_f64(-a1);
    let vna2 = vdupq_n_f64(-a2);
    let mut vr1 = vdupq_n_f64(0.0);
    let mut vr2 = vdupq_n_f64(0.0);

    for i in 0..n {
        let pair = [*pl.add(i), *pr.add(i)];
        let vx = vld1q_f64(pair.as_ptr());
        let vy = vfmaq_f64(vr1, vb0, vx);
        let t1 = vfmaq_f64(vr2, vb1, vx);
        vr1 = vfmaq_f64(t1, vna1, vy);
        vr2 = vfmaq_f64(vmulq_f64(vb2, vx), vna2, vy);
        let mut out = [0.0f64; 2];
        vst1q_f64(out.as_mut_ptr(), vy);
        *pl.add(i) = out[0];
        *pr.add(i) = out[1];
    }
}

/// Register-resident stereo DF2T biquad stage (`[L, R]` SIMD FMA when supported).
#[inline(always)]
pub(crate) fn apply_biquad_df2t_stereo(
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    left: &mut [f64],
    right: &mut [f64],
) {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2", target_feature = "fma"))]
    {
        unsafe { apply_biquad_df2t_stereo_fma(b0, b1, b2, a1, a2, left, right); }
        return;
    }
    #[cfg(all(target_arch = "x86_64", not(all(target_feature = "avx2", target_feature = "fma"))))]
    {
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            unsafe { apply_biquad_df2t_stereo_fma(b0, b1, b2, a1, a2, left, right); }
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        unsafe { apply_biquad_df2t_stereo_neon(b0, b1, b2, a1, a2, left, right); }
        return;
    }
    #[allow(unreachable_code)]
    {
        let n = left.len().min(right.len());
        let (mut r1_l, mut r2_l, mut r1_r, mut r2_r) = (0.0, 0.0, 0.0, 0.0);
        for i in 0..n {
            let xl = left[i];
            let yl = b0 * xl + r1_l;
            r1_l = b1 * xl - a1 * yl + r2_l;
            r2_l = b2 * xl - a2 * yl;
            left[i] = yl;

            let xr = right[i];
            let yr = b0 * xr + r1_r;
            r1_r = b1 * xr - a1 * yr + r2_r;
            r2_r = b2 * xr - a2 * yr;
            right[i] = yr;
        }
    }
}
