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

/// Compute 2nd-order denominator poles `(a1, a2)` via continuous-time pole mapping
/// so pole frequency `wp` and `qp` never suffer Nyquist frequency cramping.
#[inline]
fn matched_poles(wp: f64, qp: f64) -> (f64, f64) {
    let wp = wp.clamp(1e-5, 0.99 * PI);
    let qp = qp.max(1e-4);
    let gamma = wp / (2.0 * qp);
    let a2 = (-2.0 * gamma).exp();
    let disc = 1.0 - 1.0 / (4.0 * qp * qp);
    let a1 = if disc >= 0.0 {
        -2.0 * (-gamma).exp() * (wp * disc.sqrt()).cos()
    } else {
        -2.0 * (-gamma).exp() * (wp * (-disc).sqrt()).cosh()
    };
    (a1, a2)
}

/// Solve minimum-phase numerator `(b0, b1, b2)` from squared magnitudes at DC (`m0_sq`),
/// Nyquist (`m1_sq`), and center frequency `w0` (`mw_sq`) given denominator `(1, a1, a2)`.
#[inline]
fn solve_matched_numerator(a1: f64, a2: f64, w0: f64, m0_sq: f64, m1_sq: f64, mw_sq: f64) -> BiquadCoeffs {
    let a0_sq = (1.0 + a1 + a2).powi(2);
    let a1_sq = (1.0 - a1 + a2).powi(2);
    let a2_term = -4.0 * a2;

    let half_w = 0.5 * w0;
    let phi1 = half_w.sin().powi(2);
    let phi0 = 1.0 - phi1;
    let phi2 = 4.0 * phi0 * phi1;

    let b0_sq = (a0_sq * m0_sq).max(0.0);
    let b1_sq = (a1_sq * m1_sq).max(0.0);
    let b2_term = if phi2 > 1e-12 {
        let den_w = a0_sq * phi0 + a1_sq * phi1 + a2_term * phi2;
        (mw_sq * den_w - b0_sq * phi0 - b1_sq * phi1) / phi2
    } else {
        a2_term * mw_sq
    };

    let s0 = b0_sq.sqrt();
    let s1 = b1_sq.sqrt();
    let w_sum = 0.5 * (s0 + s1);
    let inner = (w_sum * w_sum + b2_term).max(0.0).sqrt();
    let b0 = 0.5 * (w_sum + inner);
    let b2 = 0.5 * (w_sum - inner);
    let b1 = 0.5 * (s0 - s1);
    BiquadCoeffs { b0, b1, b2, a1, a2 }
}

pub fn biquad_coeffs(filter_type: BiquadType, fs: f64, f0: f64, gain_db: f64, q: f64) -> Option<BiquadCoeffs> {
    if fs <= 0.0 || f0 <= 0.0 || f0 >= 0.499 * fs {
        return None;
    }
    let a_gain = 10.0f64.powf(gain_db / 40.0);
    let w0 = 2.0 * PI * f0 / fs;
    let cos_w0 = w0.cos();
    let sin_w0 = w0.sin();
    let q_eff = q.max(1e-4);
    let alpha = sin_w0 / (2.0 * q_eff);

    match filter_type {
        BiquadType::Peaking => {
            if gain_db.abs() < 1e-6 {
                return Some(BiquadCoeffs { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 });
            }
            let g = a_gain * a_gain; // linear center gain
            let (a1, a2) = matched_poles(w0, q_eff * a_gain);
            let u_nyq = PI / w0;
            let t = 1.0 - u_nyq * u_nyq;
            let num_nyq = t * t + (u_nyq * a_gain / q_eff).powi(2);
            let den_nyq = t * t + (u_nyq / (a_gain * q_eff)).powi(2);
            let m1_sq = if den_nyq > 1e-18 { num_nyq / den_nyq } else { 1.0 };
            return Some(solve_matched_numerator(a1, a2, w0, 1.0, m1_sq, g * g));
        }
        BiquadType::Lowshelf => {
            if gain_db.abs() < 1e-6 {
                return Some(BiquadCoeffs { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 });
            }
            let g = a_gain * a_gain;
            let (a1, a2) = matched_poles(w0 / a_gain.sqrt(), q_eff);
            let u_nyq = PI / w0;
            let damp_sq = (u_nyq * a_gain.sqrt() / q_eff).powi(2);
            let num_nyq = g * ((a_gain - u_nyq * u_nyq).powi(2) + damp_sq);
            let den_nyq = (1.0 - a_gain * u_nyq * u_nyq).powi(2) + damp_sq;
            let m1_sq = if den_nyq > 1e-18 { num_nyq / den_nyq } else { 1.0 };
            return Some(solve_matched_numerator(a1, a2, w0, g * g, m1_sq, g));
        }
        BiquadType::Highshelf => {
            if gain_db.abs() < 1e-6 {
                return Some(BiquadCoeffs { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 });
            }
            let g = a_gain * a_gain;
            let (a1, a2) = matched_poles(w0 * a_gain.sqrt(), q_eff);
            let u_nyq = PI / w0;
            let damp_sq = (u_nyq * a_gain.sqrt() / q_eff).powi(2);
            let num_nyq = g * ((1.0 - a_gain * u_nyq * u_nyq).powi(2) + damp_sq);
            let den_nyq = (a_gain - u_nyq * u_nyq).powi(2) + damp_sq;
            let m1_sq = if den_nyq > 1e-18 { num_nyq / den_nyq } else { 1.0 };
            return Some(solve_matched_numerator(a1, a2, w0, 1.0, m1_sq, g));
        }
        _ => {}
    }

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
        BiquadType::Peaking | BiquadType::Lowshelf | BiquadType::Highshelf => unreachable!(),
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
    pub fs: f64,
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
        Self { fs: fs.max(1.0), pre_gain_lin, biquads }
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

    /// Build a zero-phase symmetric 4097-tap FIR kernel matching the exact composite
    /// magnitude response of `self` (plus `pre_gain_lin`) and apply it with zero-latency
    /// alignment via partitioned FFT convolution.
    pub fn apply_linear_phase_in_place(&self, left: &mut [f64], right: &mut [f64]) {
        let n = left.len().min(right.len());
        if n == 0 {
            return;
        }
        if self.biquads.is_empty() {
            if (self.pre_gain_lin - 1.0).abs() >= 1e-15 {
                let g = self.pre_gain_lin;
                for x in &mut left[..n] { *x *= g; }
                for x in &mut right[..n] { *x *= g; }
            }
            return;
        }

        // Scale linear-phase FIR tap length with sample rate to keep low-frequency
        // resolution consistent (~46 ms window) even at 192 kHz / 384 kHz.
        let fft_n: usize = if self.fs >= 300_000.0 {
            32768
        } else if self.fs >= 150_000.0 {
            16384
        } else {
            8192
        };
        let taps: usize = fft_n / 2 + 1;
        let center: usize = taps / 2;

        let mut spec = vec![rustfft::num_complex::Complex64::new(0.0, 0.0); fft_n];
        let eval_mag = |w: f64| -> f64 {
            let cw = w.cos();
            let sw = w.sin();
            let c2w = (2.0 * w).cos();
            let s2w = (2.0 * w).sin();
            let mut mag = self.pre_gain_lin;
            for b in &self.biquads {
                let num_re = b.b0 + b.b1 * cw + b.b2 * c2w;
                let num_im = -(b.b1 * sw + b.b2 * s2w);
                let den_re = 1.0 + b.a1 * cw + b.a2 * c2w;
                let den_im = -(b.a1 * sw + b.a2 * s2w);
                let num_sq = num_re * num_re + num_im * num_im;
                let den_sq = (den_re * den_re + den_im * den_im).max(1e-24);
                mag *= (num_sq / den_sq).sqrt();
            }
            mag
        };

        spec[0].re = eval_mag(0.0);
        spec[fft_n / 2].re = eval_mag(PI);
        for k in 1..(fft_n / 2) {
            let w = 2.0 * PI * (k as f64) / (fft_n as f64);
            let m = eval_mag(w);
            spec[k].re = m;
            spec[fft_n - k].re = m;
        }

        let mut planner = rustfft::FftPlanner::<f64>::new();
        let ifft = planner.plan_fft_inverse(fft_n);
        ifft.process(&mut spec);
        let inv_n = 1.0 / (fft_n as f64);

        let mut ir = vec![0.0f64; taps];
        for i in 0..taps {
            let raw_idx = (fft_n + i - center) % fft_n;
            let phase = 2.0 * PI * (i as f64) / ((taps - 1) as f64);
            let w_bh = 0.35875 - 0.48829 * phase.cos() + 0.14128 * (2.0 * phase).cos() - 0.01168 * (3.0 * phase).cos();
            ir[i] = spec[raw_idx].re * inv_n * w_bh;
        }

        if let Some(mut conv) = crate::convolution::ConvolutionEngine::new(self.fs, &ir, &ir) {
            let (out_l, out_r) = conv.apply_stereo_aligned(&left[..n], &right[..n]);
            if n > center {
                let copy_len = n - center;
                left[..copy_len].copy_from_slice(&out_l[center..]);
                right[..copy_len].copy_from_slice(&out_r[center..]);
                for k in 0..center {
                    let (tl, tr) = conv.process_pair(0.0, 0.0);
                    left[copy_len + k] = tl;
                    right[copy_len + k] = tr;
                }
            } else {
                let skip = center - n;
                for _ in 0..skip {
                    let _ = conv.process_pair(0.0, 0.0);
                }
                for k in 0..n {
                    let (tl, tr) = conv.process_pair(0.0, 0.0);
                    left[k] = tl;
                    right[k] = tr;
                }
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cramp_free_peaking_and_shelves_near_nyquist() {
        let fs = 44100.0;
        let f0 = 16000.0;
        let c = biquad_coeffs(BiquadType::Peaking, fs, f0, 6.0, 1.4).unwrap();
        let w = 2.0 * PI * f0 / fs;
        let cw = w.cos();
        let sw = w.sin();
        let c2w = (2.0 * w).cos();
        let s2w = (2.0 * w).sin();
        let num_sq = (c.b0 + c.b1 * cw + c.b2 * c2w).powi(2) + (c.b1 * sw + c.b2 * s2w).powi(2);
        let den_sq = (1.0 + c.a1 * cw + c.a2 * c2w).powi(2) + (c.a1 * sw + c.a2 * s2w).powi(2);
        let db = 10.0 * (num_sq / den_sq).log10();
        assert!((db - 6.0).abs() < 0.02, "Expected +6.0 dB at 16kHz/44.1kHz, got {:.4} dB", db);

        // Verify unity gain at DC
        let dc = (c.b0 + c.b1 + c.b2) / (1.0 + c.a1 + c.a2);
        assert!((dc - 1.0).abs() < 1e-6, "Expected DC gain 1.0, got {}", dc);
    }

    #[test]
    fn test_linear_phase_peq_zero_phase_symmetry_and_gain() {
        let fs = 48000.0;
        let chain = PeqChain::new(
            fs,
            0.0,
            &[PeqBand {
                filter_type: BiquadType::Peaking,
                f0: 1000.0,
                gain_db: 6.0,
                q: 1.0,
            }],
        );
        // Impulse at center index 4096 must yield symmetric pre/post ringing (zero phase)
        let n = 8192usize;
        let mut l = vec![0.0f64; n];
        l[4096] = 1.0;
        let mut r = l.clone();
        chain.apply_linear_phase_in_place(&mut l, &mut r);
        for d in 1..1024usize {
            assert!(
                (l[4096 - d] - l[4096 + d]).abs() < 1e-9,
                "Linear-phase asymmetry at d={}: {} vs {}",
                d,
                l[4096 - d],
                l[4096 + d]
            );
        }

        // Sine at 1000 Hz must be boosted by ~ +6 dB (2x)
        let mut s_l: Vec<f64> = (0..n).map(|i| 0.25 * (2.0 * PI * 1000.0 * i as f64 / fs).sin()).collect();
        let mut s_r = s_l.clone();
        chain.apply_linear_phase_in_place(&mut s_l, &mut s_r);
        let rms = (s_l[2048..6144].iter().map(|&x| x * x).sum::<f64>() / 4096.0).sqrt();
        let expected_rms = (0.25 * 2.0) / 2.0f64.sqrt();
        assert!((rms - expected_rms).abs() < 0.01, "Expected RMS ~ {:.4}, got {:.4}", expected_rms, rms);
    }
}
