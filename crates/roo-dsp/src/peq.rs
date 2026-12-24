use std::f64::consts::PI;
use std::sync::{Arc, Mutex};
use crate::convolution::PreparedIr;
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

/// Squared magnitude of the analog prototype at `f`.
pub(crate) fn analog_mag_sq(filter_type: BiquadType, f0: f64, gain_db: f64, q: f64, f: f64) -> f64 {
    let a = 10.0f64.powf(gain_db / 40.0);
    let u2 = (f / f0).powi(2);
    let t2 = (1.0 - u2).powi(2);
    let d = u2 / (q * q);
    match filter_type {
        BiquadType::Peaking => (t2 + d * a * a) / (t2 + d / (a * a)),
        BiquadType::Lowshelf => a * a * ((a - u2).powi(2) + a * d) / ((1.0 - a * u2).powi(2) + a * d),
        BiquadType::Highshelf => a * a * ((1.0 - a * u2).powi(2) + a * d) / ((a - u2).powi(2) + a * d),
        BiquadType::Lowpass => 1.0 / (t2 + d),
        BiquadType::Highpass => u2 * u2 / (t2 + d),
        BiquadType::Bandpass => d / (t2 + d),
        BiquadType::Notch => t2 / (t2 + d),
    }
}

/// Compares a digital design with its analog prototype on a grid that is dense around `f0`.
struct AnalogTarget {
    /// `(phi, weight, level in dB)` with `phi = sin^2(w/2)`
    points: Vec<(f64, f64, f64)>,
}

impl AnalogTarget {
    /// Keeps the bottom of a notch from dominating the comparison.
    const FLOOR: f64 = 1e-4;

    fn new(filter_type: BiquadType, fs: f64, f0: f64, gain_db: f64, q: f64) -> Self {
        let top = 0.499 * fs;
        let sweep = (0..64).map(|i| 20.0 * (top / 20.0).powf(i as f64 / 63.0));
        let treble = (1..=40).map(|i| top * i as f64 / 40.0);
        let near = (-12..=12).map(|i| f0 * (i as f64 * 0.125 / q).exp());
        let points = sweep
            .chain(treble)
            .chain(near)
            .filter(|f| (20.0..=top).contains(f))
            .map(|f| {
                let weight = if f == f0 { 4.0 } else if f <= 20_000.0 { 1.0 } else { 0.3 };
                let level = analog_mag_sq(filter_type, f0, gain_db, q, f);
                ((PI * f / fs).sin().powi(2), weight, 10.0 * (level + Self::FLOOR).log10())
            })
            .collect();
        Self { points }
    }

    fn errors<'a>(&'a self, c: &BiquadCoeffs) -> impl Iterator<Item = f64> + 'a {
        let quad = |c0: f64, c1: f64, c2: f64| {
            ((c0 + c1 + c2).powi(2), -4.0 * (c0 * c1 + c1 * c2 + 4.0 * c0 * c2), 16.0 * c0 * c2)
        };
        let (n, d) = (quad(c.b0, c.b1, c.b2), quad(1.0, c.a1, c.a2));
        self.points.iter().map(move |&(phi, weight, level)| {
            let num = (n.0 + phi * (n.1 + phi * n.2)).max(0.0);
            let den = (d.0 + phi * (d.1 + phi * d.2)).max(1e-300);
            weight * (10.0 * (num / den + Self::FLOOR).log10() - level)
        })
    }

    fn worst(&self, c: &BiquadCoeffs) -> f64 {
        self.errors(c).fold(0.0, |m, e| if e.is_finite() { m.max(e.abs()) } else { f64::INFINITY })
    }
}

/// Stable minimum-phase biquad with the given DC gain. `tanh` maps any parameters into the stable region.
fn biquad_from_params(p: &[f64; 4], dc_gain: f64) -> BiquadCoeffs {
    let quad = |x: f64, y: f64| {
        let c2 = 0.999_999 * x.tanh();
        (0.999_999 * (1.0 + c2) * y.tanh(), c2)
    };
    let (a1, a2) = quad(p[0], p[1]);
    let (c1, c2) = quad(p[2], p[3]);
    let k = dc_gain * (1.0 + a1 + a2) / (1.0 + c1 + c2);
    BiquadCoeffs { b0: k, b1: k * c1, b2: k * c2, a1, a2 }
}

/// Levenberg-Marquardt fit of a biquad to the analog response, for bands whose curve reaches past
/// Nyquist, where matching it at a few frequencies is not enough.
fn fit_biquad(target: &AnalogTarget, start: &BiquadCoeffs, dc_gain: f64) -> Option<BiquadCoeffs> {
    let to_params = |c1: f64, c2: f64| {
        let x = c2.clamp(-0.99, 0.99);
        let y = (c1 / (1.0 + x)).clamp(-0.999, 0.999);
        [x.atanh(), y.atanh()]
    };
    let [p0, p1] = to_params(start.a1, start.a2);
    let [p2, p3] = to_params(start.b1 / start.b0, start.b2 / start.b0);
    let mut p = [p0, p1, p2, p3];
    let residuals = |p: &[f64; 4]| target.errors(&biquad_from_params(p, dc_gain)).collect::<Vec<f64>>();
    let mut r = residuals(&p);
    let mut cost = r.iter().map(|e| e * e).sum::<f64>();
    if !cost.is_finite() {
        return None;
    }
    let mut damping = 1e-2;
    for _ in 0..80 {
        const STEP: f64 = 1e-6;
        let columns: [Vec<f64>; 4] = std::array::from_fn(|j| {
            let mut moved = p;
            moved[j] += STEP;
            residuals(&moved).iter().zip(&r).map(|(a, b)| (a - b) / STEP).collect()
        });
        let dot = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f64>();
        let normal: [[f64; 4]; 4] = std::array::from_fn(|i| std::array::from_fn(|j| dot(&columns[i], &columns[j])));
        let gradient: [f64; 4] = std::array::from_fn(|i| dot(&columns[i], &r));

        let before = cost;
        while damping < 1e9 {
            let mut m = normal;
            for (i, row) in m.iter_mut().enumerate() {
                row[i] += damping * (row[i] + 1e-9);
            }
            let step = solve4(m, gradient);
            let next: [f64; 4] = std::array::from_fn(|i| (p[i] - step[i]).clamp(-18.0, 18.0));
            let next_r = residuals(&next);
            let next_cost = next_r.iter().map(|e| e * e).sum::<f64>();
            if next_cost < cost {
                (p, r, cost) = (next, next_r, next_cost);
                damping = (damping * 0.2).max(1e-12);
                break;
            }
            damping *= 4.0;
        }
        if before - cost <= 1e-7 * before {
            break;
        }
    }
    Some(biquad_from_params(&p, dc_gain))
}

fn solve4(mut m: [[f64; 4]; 4], mut v: [f64; 4]) -> [f64; 4] {
    // `m` is symmetric positive definite, so no pivoting is needed.
    for i in 0..4 {
        for j in i + 1..4 {
            let f = m[j][i] / m[i][i];
            for k in i..4 {
                m[j][k] -= f * m[i][k];
            }
            v[j] -= f * v[i];
        }
    }
    for i in (0..4).rev() {
        let known: f64 = (i + 1..4).map(|k| m[i][k] * v[k]).sum();
        v[i] = (v[i] - known) / m[i][i];
    }
    v
}

pub fn biquad_coeffs(filter_type: BiquadType, fs: f64, f0: f64, gain_db: f64, q: f64) -> Option<BiquadCoeffs> {
    /// Errors below this are inaudible; the closed-form design is kept as it is.
    const GOOD_DB: f64 = 0.1;

    let closed = matched_biquad(filter_type, fs, f0, gain_db, q)?;
    let has_gain = matches!(filter_type, BiquadType::Peaking | BiquadType::Lowshelf | BiquadType::Highshelf);
    if !(has_gain && gain_db.abs() >= 1e-6 || matches!(filter_type, BiquadType::Lowpass | BiquadType::Notch)) {
        return Some(closed);
    }
    let q = q.max(1e-4);
    let target = AnalogTarget::new(filter_type, fs, f0, gain_db, q);
    let mut best = (target.worst(&closed), closed);
    if best.0 <= GOOD_DB {
        return Some(best.1);
    }

    let dc_gain = if filter_type == BiquadType::Lowshelf { 10.0f64.powf(gain_db / 20.0) } else { 1.0 };
    let mut starts = vec![best.1.clone()];
    if has_gain {
        // A cut is the exact inverse of the boost.
        let boost = matched_biquad(filter_type, fs, f0, -gain_db, q)?;
        starts.push(BiquadCoeffs {
            b0: 1.0 / boost.b0,
            b1: boost.a1 / boost.b0,
            b2: boost.a2 / boost.b0,
            a1: boost.b1 / boost.b0,
            a2: boost.b2 / boost.b0,
        });
    }
    if filter_type == BiquadType::Notch {
        let b1 = -2.0 * (2.0 * PI * (f0 / fs).min(0.499)).cos();
        starts.push(BiquadCoeffs { b0: 1.0, b1, b2: 1.0, a1: 0.5 * b1, a2: 0.1 });
    }
    starts.push(BiquadCoeffs { b0: 1.0, b1: 0.2, b2: 0.05, a1: 0.1, a2: 0.05 });
    for start in &starts {
        if let Some(fitted) = fit_biquad(&target, start, dc_gain) {
            let worst = target.worst(&fitted);
            if worst < best.0 {
                best = (worst, fitted);
            }
        }
    }
    Some(best.1)
}

/// Closed-form design that matches the analog prototype at DC, `f0` and Nyquist.
fn matched_biquad(filter_type: BiquadType, fs: f64, f0: f64, gain_db: f64, q: f64) -> Option<BiquadCoeffs> {
    if fs <= 0.0 || f0 <= 0.0 || f0 >= 0.499 * fs {
        return None;
    }
    let a_gain = 10.0f64.powf(gain_db / 40.0);
    let w0 = 2.0 * PI * f0 / fs;
    let q_eff = q.max(1e-4);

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

    let q2 = q_eff * q_eff;
    let u_nyq = PI / w0;
    let den_nyq = (1.0 - u_nyq * u_nyq).powi(2) + u_nyq * u_nyq / q2;
    let (a1, a2) = matched_poles(w0, q_eff);
    Some(match filter_type {
        BiquadType::Lowpass => solve_matched_numerator(a1, a2, w0, 1.0, 1.0 / den_nyq, q2),
        BiquadType::Bandpass => {
            solve_matched_numerator(a1, a2, w0, 0.0, u_nyq * u_nyq / q2 / den_nyq, 1.0)
        }
        BiquadType::Highpass => {
            // Double zero at DC, scaled to the analog gain (`q`) at `f0`
            let phi1 = (0.5 * w0).sin().powi(2);
            let phi0 = 1.0 - phi1;
            let den_w = (1.0 + a1 + a2).powi(2) * phi0 + (1.0 - a1 + a2).powi(2) * phi1
                - 16.0 * a2 * phi0 * phi1;
            let b0 = q_eff * den_w.max(0.0).sqrt() / (4.0 * phi1);
            BiquadCoeffs { b0, b1: -2.0 * b0, b2: b0, a1, a2 }
        }
        _ => {
            // Notch: bilinear, with the bandwidth corrected for frequency warping
            let alpha = (0.5 * w0 / q_eff).min(0.49 * PI).tan();
            let b0 = 1.0 / (1.0 + alpha);
            let b1 = -2.0 * w0.cos() * b0;
            BiquadCoeffs { b0, b1, b2: b0, a1: b1, a2: (1.0 - alpha) * b0 }
        }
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

    /// Apply the exact magnitude response of `self` (plus `pre_gain_lin`) as a zero-phase FIR.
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

        let (l, r) = self.linear_phase_ir().convolve(&left[..n], &right[..n]);
        left[..n].copy_from_slice(&l);
        right[..n].copy_from_slice(&r);
    }

    /// Samples until every band has decayed by 60 dB.
    fn settling_samples(&self) -> f64 {
        let slowest_pole = self.biquads.iter().fold(0.0f64, |m, b| {
            let disc = b.a1 * b.a1 - 4.0 * b.a2;
            m.max(if disc < 0.0 { b.a2.max(0.0).sqrt() } else { 0.5 * (b.a1.abs() + disc.sqrt()) })
        });
        1000.0f64.ln() / -slowest_pole.clamp(1e-9, 1.0 - 1e-12).ln()
    }

    /// Symmetric FIR of ~0.7 s, or ~1.5 s for narrow bass bands that ring longer. Its reach must stay
    /// below the second of audio that windows bring along on each side.
    /// Tracks are processed in windows, so the last design is kept.
    fn linear_phase_ir(&self) -> Arc<PreparedIr> {
        static LAST: Mutex<Option<(Vec<f64>, Arc<PreparedIr>)>> = Mutex::new(None);

        let half_fft: usize = match self.fs {
            fs if fs >= 300_000.0 => 262_144,
            fs if fs >= 150_000.0 => 131_072,
            fs if fs >= 75_000.0 => 65_536,
            _ => 32_768,
        };
        let half_fft = if self.settling_samples() > 0.375 * half_fft as f64 { 2 * half_fft } else { half_fft };
        let mut key = vec![half_fft as f64, self.pre_gain_lin];
        key.extend(self.biquads.iter().flat_map(|b| [b.b0, b.b1, b.b2, b.a1, b.a2]));
        if let Some((k, ir)) = LAST.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            if *k == key {
                return Arc::clone(ir);
            }
        }

        let fft_n = 2 * half_fft;
        let taps = half_fft - 1;
        let center = taps / 2;
        let mut spec = vec![rustfft::num_complex::Complex64::new(0.0, 0.0); fft_n];
        for k in 0..=half_fft {
            // Squared magnitudes in terms of sin^2(w/2) stay accurate near DC.
            let s = (PI * k as f64 / fft_n as f64).sin().powi(2);
            let mag_sq = |c0: f64, c1: f64, c2: f64| {
                (c0 + c1 + c2).powi(2) - 4.0 * s * (c0 * c1 + c1 * c2 + 4.0 * c0 * c2) + 16.0 * s * s * c0 * c2
            };
            let mut m = 1.0;
            for b in &self.biquads {
                m *= mag_sq(b.b0, b.b1, b.b2).max(0.0) / mag_sq(1.0, b.a1, b.a2).max(1e-24);
            }
            let m = self.pre_gain_lin * m.sqrt();
            spec[k].re = m;
            spec[(fft_n - k) % fft_n].re = m;
        }
        rustfft::FftPlanner::<f64>::new().plan_fft_inverse(fft_n).process(&mut spec);

        // Only the ends are faded: a window that already falls near the centre flattens narrow bass bands.
        let fade = (center / 4) as f64;
        let ir: Vec<f64> = (0..taps)
            .map(|i| {
                let to_end = i.min(taps - 1 - i) as f64;
                let window = if to_end < fade { 0.5 - 0.5 * (PI * to_end / fade).cos() } else { 1.0 };
                spec[(fft_n + i - center) % fft_n].re / fft_n as f64 * window
            })
            .collect();
        let ir = Arc::new(PreparedIr::new(vec![ir.clone(), ir], center));
        *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, Arc::clone(&ir)));
        ir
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

    fn chain_db(chain: &PeqChain, f: f64) -> f64 {
        let n = 1 << 18;
        let mut l = vec![0.0; n];
        l[n / 2] = 1.0;
        let mut r = l.clone();
        chain.apply_linear_phase_in_place(&mut l, &mut r);
        let sum: f64 = (0..n)
            .map(|i| l[i] * (2.0 * PI * f * (i as f64 - (n / 2) as f64) / chain.fs).cos())
            .sum();
        20.0 * sum.abs().log10()
    }

    #[test]
    fn test_linear_phase_reaches_low_frequency_gain() {
        for fs in [44_100.0, 96_000.0, 192_000.0, 384_000.0] {
            for (f0, q) in [(30.0, 1.4), (40.0, 3.0), (100.0, 4.0)] {
                let band = PeqBand { filter_type: BiquadType::Peaking, f0, gain_db: 6.0, q };
                let db = chain_db(&PeqChain::new(fs, 0.0, &[band]), f0);
                assert!((db - 6.0).abs() < 0.4, "{fs} Hz, {f0} Hz Q {q}: {db:.2} dB");
            }
        }
    }

    /// Room correction uses narrow bass bands. Both phase modes must follow the drawn curve there.
    #[test]
    fn test_narrow_bass_bands_reach_their_gain_in_both_phase_modes() {
        for fs in [44_100.0, 48_000.0, 88_200.0, 96_000.0, 176_400.0, 192_000.0] {
            for (f0, gain_db, q) in [(20.0, -12.0, 10.0), (31.5, -12.0, 8.0), (45.0, -12.0, 8.0), (20.0, 12.0, 10.0), (31.5, 12.0, 10.0), (63.0, 6.0, 10.0), (80.0, -12.0, 10.0), (200.0, -12.0, 10.0)] {
                let chain = PeqChain::new(fs, 0.0, &[PeqBand { filter_type: BiquadType::Peaking, f0, gain_db, q }]);
                let ir = chain.linear_phase_ir();
                let (taps, center) = ir.first_channel();
                for f in [f0 * 0.94, f0, f0 * 1.06] {
                    let target = 10.0 * analog_mag_sq(BiquadType::Peaking, f0, gain_db, q, f).log10();
                    let w = 2.0 * PI * f / fs;
                    let linear: f64 = taps.iter().enumerate().map(|(i, t)| t * (w * (i as f64 - center as f64)).cos()).sum();
                    let minimum = {
                        let c = &chain.biquads[0];
                        let mag = |a: f64, b: f64, d: f64| (a + b * w.cos() + d * (2.0 * w).cos()).hypot(b * w.sin() + d * (2.0 * w).sin());
                        mag(c.b0, c.b1, c.b2) / mag(1.0, c.a1, c.a2)
                    };
                    let (linear, minimum) = (20.0 * linear.abs().log10() - target, 20.0 * minimum.log10() - target);
                    assert!(minimum.abs() < 0.01, "{fs} Hz, {f0} Hz Q {q} at {f:.1} Hz: minimum phase off by {minimum:.3} dB");
                    let limit = if f0 < 30.0 { 0.65 } else { 0.2 };
                    assert!(linear.abs() < limit, "{fs} Hz, {f0} Hz Q {q} at {f:.1} Hz: linear phase off by {linear:.2} dB");
                }
            }
        }
    }

    #[test]
    fn test_pass_and_notch_filters_match_analog_near_nyquist() {
        let fs = 44_100.0;
        for (filter_type, f0, q) in [
            (BiquadType::Lowpass, 8000.0, 0.7071),
            (BiquadType::Lowpass, 15_000.0, 0.7071),
            (BiquadType::Highpass, 5000.0, 0.7071),
            (BiquadType::Bandpass, 10_000.0, 1.0),
            (BiquadType::Notch, 10_000.0, 2.0),
        ] {
            let c = biquad_coeffs(filter_type, fs, f0, 0.0, q).unwrap();
            for f in [100.0, 1000.0, 4000.0, 7000.0, 12_000.0, 16_000.0, 19_000.0] {
                let w: f64 = 2.0 * PI * f / fs;
                let mag_sq = |c0: f64, c1: f64, c2: f64| {
                    (c0 + c1 * w.cos() + c2 * (2.0 * w).cos()).powi(2) + (c1 * w.sin() + c2 * (2.0 * w).sin()).powi(2)
                };
                let got = 10.0 * (mag_sq(c.b0, c.b1, c.b2) / mag_sq(1.0, c.a1, c.a2)).log10();
                let u: f64 = f / f0;
                let num = match filter_type {
                    BiquadType::Lowpass => 1.0,
                    BiquadType::Highpass => u.powi(4),
                    BiquadType::Bandpass => (u / q).powi(2),
                    _ => (1.0 - u * u).powi(2),
                };
                let want = 10.0 * (num / ((1.0 - u * u).powi(2) + (u / q).powi(2))).log10();
                assert!((got - want).abs() < 1.2, "{filter_type:?} {f0} at {f}: {got:.2} dB, analog {want:.2}");
            }
        }
    }

    #[test]
    fn test_curves_follow_the_analog_prototype_up_to_20k() {
        let level = |c: &BiquadCoeffs, fs: f64, f: f64| {
            let mag = |c0: f64, c1: f64, c2: f64| {
                let w = 2.0 * PI * f / fs;
                (c0 + c1 * w.cos() + c2 * (2.0 * w).cos()).hypot(c1 * w.sin() + c2 * (2.0 * w).sin())
            };
            20.0 * (mag(c.b0, c.b1, c.b2) / mag(1.0, c.a1, c.a2)).max(1e-9).log10()
        };
        for fs in [44_100.0, 48_000.0, 96_000.0, 192_000.0] {
            for filter_type in [BiquadType::Peaking, BiquadType::Lowshelf, BiquadType::Highshelf] {
                let mut worst = (0.0f64, String::new());
                for f0 in [30.0, 300.0, 2_000.0, 5_000.0, 8_000.0, 11_500.0, 14_000.0, 16_000.0, 18_000.0, 20_000.0] {
                    for gain in [-12.0, -6.0, -2.0, 2.0, 6.0, 12.0] {
                        for q in [0.4, 0.707, 1.0, 2.0, 4.0] {
                            let c = biquad_coeffs(filter_type, fs, f0, gain, q).unwrap();
                            assert!(c.a2.abs() < 1.0 && c.a1.abs() < 1.0 + c.a2, "unstable {filter_type:?} {f0} {gain} {q}");
                            for i in 0..=200 {
                                let f = 20.0 * 1000.0f64.powf(i as f64 / 200.0);
                                let want = 10.0 * analog_mag_sq(filter_type, f0, gain, q, f).log10();
                                let e = (level(&c, fs, f) - want).abs();
                                if e > worst.0 {
                                    worst = (e, format!("f0={f0} gain={gain} q={q} at {f:.0} Hz"));
                                }
                            }
                        }
                    }
                }
                println!("{fs} {filter_type:?}: {:.2} dB {}", worst.0, worst.1);
                assert!(worst.0 < 1.5, "{fs} {filter_type:?}: {:.2} dB {}", worst.0, worst.1);
            }
        }
    }
}
