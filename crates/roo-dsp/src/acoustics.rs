//! Psychoacoustic & Room Acoustics DSP Processors
//!
//! 64-bit floating-point processors executed before upsampling:
//! 1. **Hermite De-Clipper**: Reconstructs flat-topped digitally clipped peaks from loudness-war masters.
//! 2. **Time Alignment, Balance & Polarity**: Sub-millisecond fractional-sample Kaiser-sinc delay,
//!    attenuation-only channel balance, and per-channel polarity inversion.
//! 3. **ISO 226 Equal-Loudness Contour**: Perceptual low-level bass & air compensation.
//! 4. **64-bit Stereo Crossfeed**: Chu Moy, Bauer, and Jan Meier binaural crossfeed models.

use std::f64::consts::PI;
use crate::fir::bessel_i0;
use crate::peq::{BiquadType, PeqBand, PeqChain};

/// Reconstruct flat-topped digital clipping runs (`2..=32` samples at `|x| >= 0.985` of matching sign)
/// using slope-continuous cubic Hermite interpolation from surrounding unclipped samples.
pub fn apply_declipper_stereo(left: &mut [f64], right: &mut [f64]) {
    declip_channel(left);
    declip_channel(right);
}

fn declip_channel(ch: &mut [f64]) {
    const CLIP_THRESH: f64 = 0.985;
    const MAX_RUN: usize = 32;
    const MAX_RECONSTRUCTED: f64 = 2.0;

    let n = ch.len();
    if n < 6 {
        return;
    }

    let mut runs: Vec<(usize, usize, f64)> = Vec::new();
    let mut i = 2usize;
    while i + 2 < n {
        let v = ch[i];
        if v.abs() >= CLIP_THRESH {
            let sign = v.signum();
            let start = i;
            let mut end = i;
            while end + 1 < n - 2 && (end - start + 1) < MAX_RUN {
                let nxt = ch[end + 1];
                if nxt.abs() >= CLIP_THRESH && nxt.signum() == sign {
                    end += 1;
                } else {
                    break;
                }
            }
            let run_len = end - start + 1;
            if run_len >= 2
                && start >= 2
                && end + 2 < n
                && ch[start - 1].abs() < CLIP_THRESH
                && ch[end + 1].abs() < CLIP_THRESH
            {
                let span = (run_len + 1) as f64;
                let p1 = ch[start - 1];
                let p2 = ch[end + 1];
                let m1 = (ch[start - 1] - ch[start - 2]) * span;
                let m2 = (ch[end + 2] - ch[end + 1]) * span;

                for k in 0..run_len {
                    let t = (k + 1) as f64 / span;
                    let t2 = t * t;
                    let t3 = t2 * t;
                    let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
                    let h10 = t3 - 2.0 * t2 + t;
                    let h01 = -2.0 * t3 + 3.0 * t2;
                    let h11 = t3 - t2;
                    let est = (h00 * p1 + h10 * m1 + h01 * p2 + h11 * m2)
                        .clamp(-MAX_RECONSTRUCTED, MAX_RECONSTRUCTED);
                    if est.signum() == sign && est.abs() > ch[start + k].abs() {
                        ch[start + k] = est;
                    }
                }
                runs.push((start, end, sign));
            }
            i = end + 1;
        } else {
            i += 1;
        }
    }

    // Pass 2: 2 iterations of band-limited projection smoothing restricted strictly to
    // reconstructed sample indices (unclipped samples stay 100% bit-exact).
    if !runs.is_empty() {
        const KERNEL: [f64; 5] = [0.0625, 0.25, 0.375, 0.25, 0.0625];
        let mut scratch = Vec::new();
        for _iter in 0..2 {
            for &(start, end, sign) in &runs {
                if start < 2 || end + 2 >= n {
                    continue;
                }
                let len = end - start + 1;
                scratch.clear();
                for idx in start..=end {
                    let smoothed = KERNEL[0] * ch[idx - 2]
                        + KERNEL[1] * ch[idx - 1]
                        + KERNEL[2] * ch[idx]
                        + KERNEL[3] * ch[idx + 1]
                        + KERNEL[4] * ch[idx + 2];
                    let est = smoothed.clamp(-MAX_RECONSTRUCTED, MAX_RECONSTRUCTED);
                    if est.signum() == sign && est.abs() >= CLIP_THRESH {
                        scratch.push(est);
                    } else {
                        scratch.push(ch[idx]);
                    }
                }
                ch[start..start + len].copy_from_slice(&scratch);
            }
        }
    }
}

/// Apply per-channel polarity inversion, attenuation-only stereo balance (`-6..+6 dB`),
/// and sub-millisecond fractional-sample time alignment (`0..20 ms` per channel) via a
/// 31-tap Kaiser-windowed sinc fractional delay filter.
#[allow(clippy::too_many_arguments)]
pub fn apply_time_alignment_stereo(
    left: &mut [f64],
    right: &mut [f64],
    fs: f64,
    delay_l_ms: f64,
    delay_r_ms: f64,
    balance_db: f64,
    invert_l: bool,
    invert_r: bool,
) {
    let n = left.len().min(right.len());
    if n == 0 {
        return;
    }

    let bal = balance_db.clamp(-6.0, 6.0);
    let mut gain_l = if invert_l { -1.0 } else { 1.0 };
    let mut gain_r = if invert_r { -1.0 } else { 1.0 };
    if bal > 1e-4 {
        gain_l *= 10.0f64.powf(-bal / 20.0);
    } else if bal < -1e-4 {
        gain_r *= 10.0f64.powf(bal / 20.0);
    }

    if (gain_l - 1.0).abs() > 1e-12 {
        for x in &mut left[..n] {
            *x *= gain_l;
        }
    }
    if (gain_r - 1.0).abs() > 1e-12 {
        for x in &mut right[..n] {
            *x *= gain_r;
        }
    }

    if fs > 0.0 {
        let dl = delay_l_ms.clamp(0.0, 20.0);
        let dr = delay_r_ms.clamp(0.0, 20.0);
        if dl > 1e-4 {
            apply_fractional_delay_channel(&mut left[..n], fs, dl);
        }
        if dr > 1e-4 {
            apply_fractional_delay_channel(&mut right[..n], fs, dr);
        }
    }
}

fn apply_fractional_delay_channel(ch: &mut [f64], fs: f64, delay_ms: f64) {
    let n = ch.len();
    if n == 0 {
        return;
    }
    let delay_samples = (delay_ms * fs / 1000.0).max(0.0);
    let int_delay = delay_samples.floor() as usize;
    let frac = delay_samples - int_delay as f64;

    if frac <= 1e-5 {
        if int_delay >= n {
            ch.fill(0.0);
        } else if int_delay > 0 {
            ch.copy_within(0..(n - int_delay), int_delay);
            ch[..int_delay].fill(0.0);
        }
        return;
    }

    const HALF: isize = 15;
    const TAPS: usize = 31;
    const BETA: f64 = 7.5;
    let i0_beta = bessel_i0(BETA);
    let mut h = [0.0f64; TAPS];
    let mut sum = 0.0f64;
    for (idx, j) in (-HALF..=HALF).enumerate() {
        let x = (j as f64) - frac;
        let sinc = if x.abs() < 1e-12 {
            1.0
        } else {
            let arg = PI * x;
            arg.sin() / arg
        };
        let u = x / ((HALF + 1) as f64);
        let w = if u.abs() >= 1.0 {
            0.0
        } else {
            bessel_i0(BETA * (1.0 - u * u).max(0.0).sqrt()) / i0_beta
        };
        let c = sinc * w;
        h[idx] = c;
        sum += c;
    }
    if sum.abs() > 1e-12 {
        let inv = 1.0 / sum;
        for c in &mut h {
            *c *= inv;
        }
    }

    // In-place O(int_delay + HALF) ring buffer instead of cloning the full channel buffer (~460 MB at 192 kHz)
    let hist_len = int_delay + (HALF as usize) + 1;
    let mut hist = vec![0.0f64; hist_len];
    for i in 0..n {
        let orig_i = ch[i];
        hist[i % hist_len] = orig_i;

        let center = i as isize - int_delay as isize;
        if center < -HALF {
            ch[i] = 0.0;
            continue;
        }
        let mut acc = 0.0f64;
        for (idx, j) in (-HALF..=HALF).enumerate() {
            let s_idx = center - j;
            if s_idx >= 0 && (s_idx as usize) < n {
                let su = s_idx as usize;
                let sample = if su <= i {
                    hist[su % hist_len]
                } else {
                    ch[su]
                };
                acc += sample * h[idx];
            }
        }
        ch[i] = acc;
    }
}

/// Apply ISO 226 equal-loudness perceptual compensation for low-volume listening.
/// `attenuation_db` is expected in `-40.0..=0.0` (no-op when `>= -0.5 dB`).
pub fn apply_iso226_loudness_stereo(
    left: &mut [f64],
    right: &mut [f64],
    fs: f64,
    attenuation_db: f64,
) {
    if fs <= 0.0 || !attenuation_db.is_finite() {
        return;
    }
    let atten = attenuation_db.clamp(-40.0, 0.0);
    if atten >= -0.5 {
        return;
    }

    let t = ((-atten) / 30.0).clamp(0.0, 1.0);
    let bass_db = 8.0 * t;
    let treble_db = 3.0 * t;
    let pre_gain_db = -bass_db;

    let bands = [
        PeqBand {
            filter_type: BiquadType::Lowshelf,
            f0: 70.0,
            gain_db: bass_db,
            q: 0.65,
        },
        PeqBand {
            filter_type: BiquadType::Highshelf,
            f0: 10_500.0f64.min(0.45 * fs),
            gain_db: treble_db,
            q: 0.70,
        },
    ];
    let chain = PeqChain::new(fs, pre_gain_db, &bands);
    chain.apply_in_place(left, right);
}

/// Apply 64-bit floating-point stereo headphone crossfeed (`chumoy`, `bauer`, or `meier`)
/// using bilinear-matched head-shadow filtering and a 1st-order Thiran All-Pass fractional ITD
/// delay (exact 0.00 dB flat magnitude across all frequencies).
pub fn apply_crossfeed_stereo(
    left: &mut [f64],
    right: &mut [f64],
    fs: f64,
    preset: &str,
    level: f64,
) {
    let n = left.len().min(right.len());
    if n == 0 || fs <= 0.0 {
        return;
    }

    let lvl = if level.is_finite() { level.clamp(1.0, 10.0) } else { 5.0 };
    let norm = (lvl - 1.0) / 9.0;

    let (fc, itd_us, cross_gain): (f64, f64, f64) = match preset.trim().to_ascii_lowercase().as_str() {
        "bauer" => (700.0, 280.0, 0.14 + 0.24 * norm),
        "meier" => (650.0, 260.0, 0.10 + 0.20 * norm),
        _ => (720.0, 290.0, 0.16 + 0.26 * norm), // chumoy default
    };

    // Bilinear-matched 1st-order low-pass head-shadow filter
    let k = (PI * fc.min(0.45 * fs) / fs).tan();
    let b0 = k / (1.0 + k);
    let b1 = b0;
    let a1 = (k - 1.0) / (1.0 + k);

    // 1st-order Thiran All-Pass fractional delay: d_frac in [0.5, 1.5) -> |eta| <= 1/3
    let delay_samples = (itd_us * 1e-6 * fs).max(0.5);
    let d_int = (delay_samples - 0.5).floor().max(0.0) as usize;
    let d_frac = (delay_samples - d_int as f64).clamp(0.5, 1.5);
    let eta = (1.0 - d_frac) / (1.0 + d_frac);

    let ring_len = (d_int + 4).next_power_of_two();
    let ring_mask = ring_len - 1;

    let mut ring_l = vec![0.0f64; ring_len];
    let mut ring_r = vec![0.0f64; ring_len];
    let mut x_prev_l = 0.0f64;
    let mut x_prev_r = 0.0f64;
    let mut lp_l = 0.0f64;
    let mut lp_r = 0.0f64;
    let mut ap_x_prev_l = 0.0f64;
    let mut ap_x_prev_r = 0.0f64;
    let mut ap_y_prev_l = 0.0f64;
    let mut ap_y_prev_r = 0.0f64;
    let mut w_pos = 0usize;

    let direct_gain = 1.0 / (1.0 + cross_gain);
    let x_gain = cross_gain * direct_gain;

    for i in 0..n {
        let xl = left[i];
        let xr = right[i];

        lp_l = b0 * xl + b1 * x_prev_l - a1 * lp_l;
        lp_r = b0 * xr + b1 * x_prev_r - a1 * lp_r;
        x_prev_l = xl;
        x_prev_r = xr;

        ring_l[w_pos] = lp_l;
        ring_r[w_pos] = lp_r;

        let idx = (w_pos + ring_len - d_int) & ring_mask;
        let dl_in = ring_l[idx];
        let dr_in = ring_r[idx];

        let del_l = eta * (dl_in - ap_y_prev_l) + ap_x_prev_l;
        let del_r = eta * (dr_in - ap_y_prev_r) + ap_x_prev_r;
        ap_x_prev_l = dl_in;
        ap_x_prev_r = dr_in;
        ap_y_prev_l = del_l;
        ap_y_prev_r = del_r;

        left[i] = direct_gain * xl + x_gain * del_r;
        right[i] = direct_gain * xr + x_gain * del_l;

        w_pos = (w_pos + 1) & ring_mask;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_declipper_reconstructs_clipped_sine_peak() {
        let n = 256usize;
        let mut l: Vec<f64> = (0..n).map(|i| (1.25 * (2.0 * PI * i as f64 / 40.0).sin()).clamp(-1.0, 1.0)).collect();
        let mut r = l.clone();
        let clipped_peak = l[10];
        assert!((clipped_peak - 1.0).abs() < 1e-12);

        apply_declipper_stereo(&mut l, &mut r);
        assert!(l[10] > 1.02, "Expected reconstructed peak > 1.02, got {}", l[10]);
        assert!((l[10] - r[10]).abs() < 1e-12);
    }

    #[test]
    fn test_time_alignment_fractional_delay_balance_and_polarity() {
        let mut l = vec![0.0f64; 128];
        let mut r = vec![0.0f64; 128];
        l[32] = 1.0;
        r[32] = 1.0;

        // 0.1 ms at 48 kHz = 4.8 samples delay on L; +6 dB balance -> attenuate L by ~0.501; invert R
        apply_time_alignment_stereo(&mut l, &mut r, 48000.0, 0.1, 0.0, 6.0206, false, true);
        assert!((r[32] - (-1.0)).abs() < 1e-12);
        // Peak energy of L should land around index 32 + 4..5 (sum ~ 0.5)
        let energy_near_37 = l[36].abs() + l[37].abs() + l[38].abs();
        assert!(energy_near_37 > 0.35, "Expected delayed impulse near 36..38, got {}", energy_near_37);
        let total_l: f64 = l.iter().sum();
        assert!((total_l - 0.5).abs() < 0.02, "Expected ~0.5 DC sum on L, got {}", total_l);
    }

    #[test]
    fn test_iso226_loudness_boosts_bass_relative_to_midband() {
        let fs = 48000.0;
        let n = 8192usize;
        let mut bass_l: Vec<f64> = (0..n).map(|i| 0.5 * (2.0 * PI * 50.0 * i as f64 / fs).sin()).collect();
        let mut bass_r = bass_l.clone();
        let mut mid_l: Vec<f64> = (0..n).map(|i| 0.5 * (2.0 * PI * 1000.0 * i as f64 / fs).sin()).collect();
        let mut mid_r = mid_l.clone();

        apply_iso226_loudness_stereo(&mut bass_l, &mut bass_r, fs, -24.0);
        apply_iso226_loudness_stereo(&mut mid_l, &mut mid_r, fs, -24.0);

        let rms = |s: &[f64]| -> f64 {
            let tail = &s[n / 2..];
            (tail.iter().map(|&x| x * x).sum::<f64>() / tail.len() as f64).sqrt()
        };
        let ratio_db = 20.0 * (rms(&bass_l) / rms(&mid_l)).log10();
        assert!(ratio_db > 4.0, "Expected bass > midband by >4 dB under ISO 226 compensation, got {:.2} dB", ratio_db);
    }

    #[test]
    fn test_crossfeed_feeds_opposite_channel_and_preserves_unity_dc() {
        let mut l = vec![0.5f64; 1024];
        let mut r = vec![0.0f64; 1024];
        apply_crossfeed_stereo(&mut l, &mut r, 44100.0, "bauer", 6.0);
        // Steady-state right output should be non-zero from L->R crossfeed, and L+R sum approaches 0.5
        assert!(r[1000] > 0.05 && r[1000] < 0.25, "Expected steady L->R crossfeed, got {}", r[1000]);
        assert!((l[1000] + r[1000] - 0.5).abs() < 1e-4);
    }
}
