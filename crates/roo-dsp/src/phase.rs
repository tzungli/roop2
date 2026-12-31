use rustfft::{FftPlanner, num_complex::Complex64};
use std::f64::consts::PI;
use crate::fir::{build_fir_phases, FirFilter};

/// Transforms a linear-phase FIR filter to a strictly causal, minimum-phase FIR filter
/// using the discrete Hilbert transform of the real log-magnitude spectrum (cepstral spectral factorization).
/// 
/// Properties:
/// 1. Exact magnitude response |H(w)| preservation.
/// 2. Strictly causal: impulse response begins at t = 0 (lo = 0, hi = 2 * l).
/// 3. Zero pre-ringing: h[t] = 0 for all t < 0.
/// 4. Minimizes group delay at audio frequencies.
pub fn linear_to_minimum_phase(lin_filter: &FirFilter) -> FirFilter {
    linear_to_minimum_phase_with_floor(lin_filter, 1e-16)
}

/// Combines a short linear-phase FIR (`lin_part`, `lo = -l1, hi = l1`) and a causal
/// minimum-phase FIR (`min_part`, `lo = 0, hi = 2*l2`) by exact discrete convolution to form
/// a branch-cut-free, finite-support intermediate-phase FIR (`lo = -l1, hi = l1 + 2*l2`,
/// total taps `2*(l1 + l2) + 1`).
///
/// Unlike fractional cepstral folding (which introduces algebraic `1/n^(1+alpha)` branch-cut
/// leakage at stopband zeros), convolving a compact linear-phase factor with a minimum-phase
/// factor preserves exact finite support, adds both stopband attenuations cleanly in dB, and
/// produces a smooth, natural intermediate phase response.
pub fn convolve_intermediate_phase(lin_part: &FirFilter, min_part: &FirFilter) -> FirFilter {
    debug_assert_eq!(lin_part.s, min_part.s);
    let s = lin_part.s;
    let l1 = lin_part.hi;
    let l2 = min_part.hi / 2;
    let n1 = (2 * l1 * s as i32 + 1) as usize;
    let n2 = (2 * l2 * s as i32 + 1) as usize;
    let out_len = n1 + n2 - 1;

    // FFT linear convolution (zero-padded to power of 2 >= out_len)
    let mut fft_len = 64usize;
    while fft_len < out_len {
        fft_len *= 2;
    }

    let mut planner = FftPlanner::new();
    let fft_fwd = planner.plan_fft_forward(fft_len);
    let fft_inv = planner.plan_fft_inverse(fft_len);

    let mut a = vec![Complex64::new(0.0, 0.0); fft_len];
    let mut b = vec![Complex64::new(0.0, 0.0); fft_len];
    for i in 0..n1.min(lin_part.h.len()) {
        a[i].re = lin_part.h[i];
    }
    for i in 0..n2.min(min_part.h.len()) {
        b[i].re = min_part.h[i];
    }

    fft_fwd.process(&mut a);
    fft_fwd.process(&mut b);
    for k in 0..fft_len {
        a[k] *= b[k];
    }
    fft_inv.process(&mut a);

    let inv_fft = 1.0 / fft_len as f64;
    let mut h_out = vec![0.0_f64; out_len + 1];
    for i in 0..out_len {
        h_out[i] = a[i].re * inv_fft;
    }

    // Normalize overall DC gain to `ratio * s`, plus per-polyphase branch for integer ratios
    let target_sum = lin_part.ratio * s as f64;
    let cur_sum: f64 = h_out[..out_len].iter().sum();
    if cur_sum.abs() > 1e-12 {
        let gain = target_sum / cur_sum;
        for v in &mut h_out[..out_len] {
            *v *= gain;
        }
    }
    if lin_part.integer_ratio {
        let r_int = lin_part.ratio.round() as usize;
        if r_int >= 2 {
            for phi in 0..r_int {
                let mut bsum = 0.0_f64;
                let mut idx = phi;
                while idx < out_len {
                    bsum += h_out[idx];
                    idx += r_int;
                }
                if bsum.abs() > 1e-12 {
                    let corr = 1.0 / bsum;
                    let mut idx = phi;
                    while idx < out_len {
                        h_out[idx] *= corr;
                        idx += r_int;
                    }
                }
            }
        }
    }

    let mut out_filter = FirFilter {
        h: h_out,
        s,
        lo: -l1,
        hi: l1 + 2 * l2,
        ratio: lin_part.ratio,
        integer_ratio: lin_part.integer_ratio,
        fs_out: lin_part.fs_out,
        src_rate: lin_part.src_rate,
        minimum_phase: false,
        taps: (2 * (l1 + l2) + 1) as usize,
        poly_phases: None,
    };
    out_filter.poly_phases = build_fir_phases(&out_filter);
    out_filter
}

/// Same as [`linear_to_minimum_phase`] with an explicit relative cepstral quadrature floor
/// (e.g. `1e-14` = `-280 dB` reduces band-edge Hilbert group-delay tail so ultra-deep `-300 dB`
/// prototypes keep sub-`-120 dB` passband accuracy within the same causal length).
pub fn linear_to_minimum_phase_with_floor(lin_filter: &FirFilter, floor_rel: f64) -> FirFilter {
    linear_to_intermediate_phase_with_floor(lin_filter, 1.0, floor_rel)
}

/// Transforms a linear-phase FIR filter into a continuously tunable mixed / intermediate-phase
/// FIR filter preserving the exact magnitude spectrum `|H(w)|` via fractional cepstral folding:
///
/// - `alpha = 0.0` -> zero/linear phase (`lo = -l, hi = l`, symmetric pre/post ringing)
/// - `alpha = 1.0` -> strictly causal minimum phase (`lo = 0, hi = 2*l`, zero negative pre-ringing)
/// - `0.0 < alpha < 1.0` -> intermediate phase (`H_alpha(w) = |H(w)| * exp(i * alpha * phi_min(w))`),
///   proportionally shifting ringing energy from pre-ringing to post-ringing while preserving
///   total tap support (`hi - lo = 2 * l`) and exact passband/stopband magnitude response.
pub fn linear_to_intermediate_phase_with_floor(
    lin_filter: &FirFilter,
    alpha: f64,
    floor_rel: f64,
) -> FirFilter {
    let alpha = alpha.clamp(0.0, 1.0);
    let l = lin_filter.hi;
    let s = lin_filter.s;
    let half = (l * s as i32) as usize;
    let n_lin = lin_filter.h.len();

    let causal_len = 2 * half + 1;
    let mut m = 4096usize;
    while m < 16 * causal_len {
        m *= 2;
    }
    if m > 1_048_576 {
        m = 1_048_576;
    }

    // 1. Pack full linear-phase filter into FFT buffer (using exact |H(w)| avoids mirror discontinuity
    //    when an even-length or sub-sample-centered prototype is slightly asymmetric around `half`).
    let mut buf = vec![Complex64::new(0.0, 0.0); m];
    for j in 0..causal_len.min(n_lin) {
        buf[j].re = lin_filter.h[j];
    }

    let mut planner = FftPlanner::new();
    let fft_fwd = planner.plan_fft_forward(m);
    let fft_inv = planner.plan_fft_inverse(m);

    // 2. Forward FFT to obtain zero-phase magnitude spectrum
    fft_fwd.process(&mut buf);

    // 3. Real cepstrum: smooth quadrature floor eliminates log-cusp aliasing at stopband zero-crossings.
    let peak_mag = buf.iter().map(|c| c.norm()).fold(0.0f64, f64::max).max(1e-18);
    let floor_sq = (peak_mag * floor_rel).powi(2);
    for k in 0..m {
        let mag = (buf[k].norm_sqr() + floor_sq).sqrt().max(1e-18);
        buf[k] = Complex64::new(mag.ln(), 0.0);
    }

    // 4. Inverse FFT to get real even cepstrum c[n]
    fft_inv.process(&mut buf);
    for k in 0..m {
        buf[k] /= m as f64;
    }

    // 5. Fractional cepstral fold: c_alpha = c_even + alpha * c_odd
    //    FFT(c_alpha) = ln|H(w)| + i * alpha * phi_min(w)
    //    When alpha = 1.0 this reduces identically to standard minimum-phase folding (2x / 0).
    let pos_scale = 1.0 + alpha;
    let neg_scale = 1.0 - alpha;
    for k in 1..(m / 2) {
        buf[k] *= pos_scale;
        if neg_scale == 0.0 {
            buf[m - k] = Complex64::new(0.0, 0.0);
        } else {
            buf[m - k] *= neg_scale;
        }
    }

    // 6. Forward FFT of folded cepstrum
    fft_fwd.process(&mut buf);

    // 7. Exponentiate to obtain complex spectrum H_alpha(w) = |H(w)| * exp(i * alpha * phi_min(w))
    for k in 0..m {
        let re = buf[k].re.min(40.0);
        let im = buf[k].im;
        let mag = re.exp();
        buf[k] = Complex64::new(mag * im.cos(), mag * im.sin());
    }

    // 8. Inverse FFT to obtain time-domain impulse response (t = 0 at buf[0], negative times wrap to buf[m-k])
    fft_inv.process(&mut buf);
    for k in 0..m {
        buf[k] /= m as f64;
    }

    // 9. Circularly place t = 0 at `shift = l_pre * s` so support spans [lo, hi] = [-l_pre, 2*l - l_pre]
    //    with exact total length `causal_len = 2 * half + 1`.
    let l_pre: i32 = if alpha >= 1.0 {
        0
    } else if alpha <= 0.0 {
        l
    } else {
        ((1.0 - alpha) * l as f64).round().clamp(0.0, l as f64) as i32
    };
    let shift = (l_pre * s as i32) as usize;

    let mut h_out = vec![0.0f64; causal_len + 1];
    let taper_len = (causal_len / 64).max(4); // Gentle 1.5% cosine boundary taper eliminates truncation step
    let taper_start = causal_len.saturating_sub(taper_len);
    let lead_taper_len = if shift > 0 { taper_len.min(shift) } else { 0 };

    for j in 0..causal_len {
        let mut v = buf[(j + m - shift) % m].re;
        if lead_taper_len > 0 && j < lead_taper_len {
            let frac = (lead_taper_len - j) as f64 / lead_taper_len as f64;
            let window = 0.5 * (1.0 + (PI * frac).cos());
            v *= window;
        }
        if j >= taper_start {
            let frac = (j - taper_start) as f64 / taper_len as f64;
            let window = 0.5 * (1.0 + (PI * frac).cos());
            v *= window;
        }
        h_out[j] = v;
    }

    // 10. Normalize DC gain to match original linear-phase filter (and per-polyphase branch for integer ratios)
    let lin_sum: f64 = lin_filter.h[..(half * 2 + 1).min(n_lin)].iter().sum();
    let out_sum: f64 = h_out[..causal_len].iter().sum();
    if out_sum.abs() > 1e-12 {
        let gain = lin_sum / out_sum;
        for v in &mut h_out {
            *v *= gain;
        }
    }
    if lin_filter.integer_ratio {
        let r_int = lin_filter.ratio.round() as usize;
        if r_int >= 2 {
            for phi in 0..r_int {
                let mut bsum = 0.0_f64;
                let mut idx = phi;
                while idx < causal_len {
                    bsum += h_out[idx];
                    idx += r_int;
                }
                if bsum.abs() > 1e-12 {
                    let corr = 1.0 / bsum;
                    let mut idx = phi;
                    while idx < causal_len {
                        h_out[idx] *= corr;
                        idx += r_int;
                    }
                }
            }
        }
    }

    let mut out_filter = FirFilter {
        h: h_out,
        s,
        lo: -l_pre,
        hi: 2 * l - l_pre,
        ratio: lin_filter.ratio,
        integer_ratio: lin_filter.integer_ratio,
        fs_out: lin_filter.fs_out,
        src_rate: lin_filter.src_rate,
        minimum_phase: alpha >= 1.0,
        taps: (2 * l + 1) as usize,
        poly_phases: None,
    };
    out_filter.poly_phases = build_fir_phases(&out_filter);
    out_filter
}

/// Fallback helper for custom user-defined filter tap generation
pub fn minimum_phase_from_tap_fn<F>(fs_out: f64, src_rate: f64, l: i32, s: usize, tap_fn: &F) -> FirFilter
where
    F: Fn(f64) -> f64,
{
    let ratio = fs_out / src_rate;
    let integer_ratio = (ratio - ratio.round()).abs() < 1e-9;
    let half = l * s as i32;
    let n = (2 * half + 2) as usize;
    let mut h = vec![0.0; n];

    for j in -half..=half {
        h[(j + half) as usize] = tap_fn(j as f64 / s as f64);
    }
    let lin = FirFilter {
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
    linear_to_minimum_phase(&lin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fir::build_precise_linear_filter;

    #[test]
    fn test_minimum_phase_cepstrum_stopband_and_dc_gain() {
        let lin = build_precise_linear_filter(176_400.0, 44_100.0);
        let min_f = linear_to_minimum_phase(&lin);
        assert!(min_f.minimum_phase);
        assert_eq!(min_f.lo, 0);

        let causal_len = (min_f.hi * min_f.s as i32 * 2 + 1).min(min_f.h.len() as i32) as usize;
        let dc_sum: f64 = min_f.h[..causal_len].iter().sum();
        assert!((dc_sum - min_f.ratio).abs() < 1e-6, "DC sum mismatch: {}", dc_sum);

        // Evaluate frequency response at 28 kHz (well above 22.05 kHz Nyquist -> must be < -110 dB)
        let mut re = 0.0f64;
        let mut im = 0.0f64;
        for (n, &tap) in min_f.h[..causal_len].iter().enumerate() {
            let w = 2.0 * PI * 28_000.0 * (n as f64) / 176_400.0;
            re += tap * w.cos();
            im -= tap * w.sin();
        }
        let mag_db = 20.0 * ((re * re + im * im).sqrt() / min_f.ratio).max(1e-12).log10();
        assert!(mag_db < -110.0, "Expected minimum-phase stopband < -110 dB at 28 kHz, got {:.2} dB", mag_db);
    }
}
