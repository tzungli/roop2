//! Psychoacoustic & Room Acoustics DSP Processors
//!
//! 64-bit floating-point processors executed before upsampling:
//! 1. **De-Clipper**: Rebuilds flat-topped digitally clipped peaks with an autoregressive model.
//! 2. **Time Alignment, Balance & Polarity**: Sub-millisecond fractional-sample Kaiser-sinc delay,
//!    attenuation-only channel balance, and per-channel polarity inversion.
//! 3. **ISO 226 Equal-Loudness Contour**: Bass and treble compensation for low listening levels.
//! 4. **64-bit Stereo Crossfeed**: bs2b crossfeed with Chu Moy, Bauer, and Jan Meier settings.

use std::f64::consts::PI;
use crate::fir::{bessel_i0, polyphase_dot_product};
use crate::peq::{BiquadType, PeqBand, PeqChain, PeqState};

/// A flat-topped run of clipped samples: `start..=end`, all at `level` with the given `sign`.
struct ClipRun {
    start: usize,
    end: usize,
    level: f64,
    sign: f64,
    /// Level just outside the flat top, and curvature of the parabola through the samples there
    edge: f64,
    curvature: f64,
}

impl ClipRun {
    /// Plausible levels of sample `i`: around the parabola, with room for a flatter or sharper top.
    fn bounds(&self, i: usize) -> (f64, f64) {
        const FLATTER: f64 = 0.5;
        const SHARPER: f64 = 1.5;
        /// At most 6 dB above the clipping level.
        const MAX_RISE: f64 = 2.0;

        let half = (self.end - self.start + 2) as f64 * 0.5;
        let x = i as f64 - (self.start + self.end) as f64 * 0.5;
        let rise = self.edge + self.curvature * (half * half - x * x) - self.level;
        let level = |room: f64| self.level + (room * rise).clamp(0.0, self.level * (MAX_RISE - 1.0));
        (level(FLATTER), level(SHARPER))
    }
}

/// Rebuild the peaks cut off by digital clipping. Clipping is recognised by its shape, a flat top
/// with steep edges at the local ceiling, so it is found at any level and clean peaks stay untouched.
pub fn apply_declipper_stereo(left: &mut [f64], right: &mut [f64]) {
    declip_channel(left);
    declip_channel(right);
}

/// Spread within a flat top; allows for 16-bit rounding and dither.
const TOL: f64 = 1.0e-4;
const MAX_RUN: usize = 256;
/// A clipped sample is the highest one within this distance.
const LOCAL: usize = 2048;
/// One or two samples at the top are no proof of clipping: accept them only near a longer run at
/// the same level.
const SHORT_REACH: usize = 44_100;

/// Flat tops that start at `from` or later, including short ones that need confirmation.
fn scan_clip_runs(ch: &[f64], from: usize) -> Vec<ClipRun> {
    /// A band-limited peak that is flat to within `TOL` has edges no steeper than twice that.
    const MIN_SLOPE: f64 = 8.0 * TOL;
    const MIN_LEVEL: f64 = 0.1;
    let n = ch.len();
    let mut runs: Vec<ClipRun> = Vec::new();
    let mut i = from.max(2);
    while i + 2 < n {
        let first = ch[i].abs();
        if first < MIN_LEVEL {
            i += 1;
            continue;
        }
        let start = i;
        let sign = ch[i].signum();
        let (mut lo, mut hi) = (first, first);
        let mut end = i;
        while end + 1 < n {
            let v = ch[end + 1] * sign;
            if v.max(hi) - v.min(lo) > TOL {
                break;
            }
            lo = lo.min(v);
            hi = hi.max(v);
            end += 1;
        }
        i = end + 1;
        let len = end - start + 1;
        if len > MAX_RUN || end + 2 >= n {
            continue;
        }
        if ch[start - 1] * sign >= lo || ch[end + 1] * sign >= lo {
            continue;
        }
        let steep = |near: f64, far: f64| {
            let slope = (near - far) * sign;
            let step = lo - near * sign;
            slope >= MIN_SLOPE && step > 0.0 && step <= 4.0 * slope
        };
        if len > 2 && !(steep(ch[start - 1], ch[start - 2]) && steep(ch[end + 1], ch[end + 2])) {
            continue;
        }
        let around = &ch[start.saturating_sub(LOCAL)..(end + LOCAL).min(n)];
        if around.iter().any(|&v| v * sign > hi + TOL) {
            continue;
        }
        let edge = (ch[start - 1] + ch[end + 1]) * 0.5 * sign;
        let beyond = (ch[start - 2] + ch[end + 2]) * 0.5 * sign;
        let curvature = (edge - beyond) / (len + 2) as f64;
        runs.push(ClipRun { start, end, level: hi, sign, edge, curvature });
    }
    runs
}

fn find_clip_runs(ch: &[f64]) -> Vec<ClipRun> {
    let mut runs = scan_clip_runs(ch, 0);
    let confirmed: Vec<(usize, f64, f64)> = runs
        .iter()
        .filter(|r| r.end - r.start >= 2)
        .map(|r| (r.start, r.level, r.sign))
        .collect();
    runs.retain(|r| {
        if r.end - r.start >= 2 {
            return true;
        }
        let from = confirmed.partition_point(|c| c.0 + SHORT_REACH < r.start);
        confirmed[from..]
            .iter()
            .take_while(|c| c.0 <= r.start + SHORT_REACH)
            .any(|c| c.2 == r.sign && (c.1 - r.level).abs() <= TOL)
    });
    runs
}

/// Janssen's method: model the surrounding audio as autoregressive and solve for the clipped samples
/// that fit it best, never below the level at which they were cut.
fn declip_channel(ch: &mut [f64]) {
    let runs = find_clip_runs(ch);
    rebuild_runs(ch, &runs, 0..runs.len());
}

/// Rebuild `runs[which]`. The others count as unreliable samples; those nearby change as well.
fn rebuild_runs(ch: &mut [f64], runs: &[ClipRun], which: std::ops::Range<usize>) {
    const GROUP: usize = 1024;
    const ITERATIONS: usize = 3;

    let n = ch.len();
    let mut next = which.start;
    while next < which.end {
        let group_start = runs[next].start;
        let mut after = next + 1;
        while after < which.end && runs[after].end < group_start + GROUP {
            after += 1;
        }
        let w0 = group_start.saturating_sub(CONTEXT);
        let w1 = (runs[after - 1].end + CONTEXT + 1).min(n);
        // Clipped runs of the neighbouring groups inside the window are unknown as well.
        let from = runs[..next].partition_point(|r| r.start < w0);
        let to = after + runs[after..].partition_point(|r| r.end < w1);
        let unknown: Vec<(usize, f64, f64)> = runs[from..to]
            .iter()
            .flat_map(|r| (r.start..=r.end).map(move |i| (i - w0, r.level, r.sign)))
            .collect();
        let window = &mut ch[w0..w1];
        for _ in 0..ITERATIONS {
            let Some(solved) = solve_autoregressive(window, &unknown) else {
                break;
            };
            let clipped = runs[from..to].iter().flat_map(|r| (r.start..=r.end).map(move |i| (r, i)));
            for ((run, i), v) in clipped.zip(solved) {
                let (low, high) = run.bounds(i);
                window[i - w0] = run.sign * (v * run.sign).clamp(low, high);
            }
        }
        next = after;
    }
}

/// Audio around a clipped run that the model is built from
const CONTEXT: usize = 1024;

/// [`apply_declipper_stereo`] for live sources. Output lags by [`Self::LATENCY`] frames, because a
/// peak can only be judged with the audio after it.
#[derive(Clone)]
pub struct LiveDeclipper {
    left: LiveDeclipChannel,
    right: LiveDeclipChannel,
}

#[derive(Clone)]
struct LiveDeclipChannel {
    /// The last `HISTORY + LATENCY` input samples, as received and with rebuilt peaks
    raw: Vec<f64>,
    rebuilt: Vec<f64>,
    /// Runs that start before this index are done
    done: usize,
    /// Position, level and sign of recent runs that prove clipping
    confirmed: Vec<(u64, f64, f64)>,
    /// Position of `raw[0]`
    base: u64,
}

impl LiveDeclipper {
    pub const LATENCY: usize = LOCAL + MAX_RUN + 2;

    pub fn new() -> Self {
        Self { left: LiveDeclipChannel::new(), right: LiveDeclipChannel::new() }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn process_in_place(&mut self, left: &mut [f64], right: &mut [f64]) {
        self.left.process(left);
        self.right.process(right);
    }
}

impl Default for LiveDeclipper {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveDeclipChannel {
    const HISTORY: usize = CONTEXT + MAX_RUN + LOCAL;

    fn new() -> Self {
        let len = Self::HISTORY + LiveDeclipper::LATENCY;
        Self { raw: vec![0.0; len], rebuilt: vec![0.0; len], done: 0, confirmed: Vec::new(), base: 0 }
    }

    fn process(&mut self, ch: &mut [f64]) {
        let n = ch.len();
        self.raw.extend_from_slice(ch);
        self.rebuilt.extend_from_slice(ch);
        let len = self.raw.len();

        let mut runs = scan_clip_runs(&self.raw, LOCAL);
        for r in runs.iter().filter(|r| r.end - r.start >= 2) {
            let at = self.base + r.start as u64;
            if self.confirmed.last().is_none_or(|c| c.0 < at) {
                self.confirmed.push((at, r.level, r.sign));
            }
        }
        let oldest = (self.base + LOCAL as u64).saturating_sub(SHORT_REACH as u64);
        self.confirmed.retain(|c| c.0 >= oldest);
        runs.retain(|r| {
            r.end - r.start >= 2
                || self.confirmed.iter().any(|c| c.2 == r.sign && (c.1 - r.level).abs() <= TOL)
        });
        // Later runs wait until the audio after them has arrived.
        let ready = runs.partition_point(|r| r.end + LOCAL < len);
        let first = runs[..ready].partition_point(|r| r.start < self.done);
        if first < ready {
            self.done = runs[ready - 1].end + 1;
            rebuild_runs(&mut self.rebuilt, &runs, first..ready);
            for r in &runs[ready..] {
                self.rebuilt[r.start..=r.end].copy_from_slice(&self.raw[r.start..=r.end]);
            }
        }

        ch.copy_from_slice(&self.rebuilt[Self::HISTORY..Self::HISTORY + n]);
        self.raw.drain(..n);
        self.rebuilt.drain(..n);
        self.done = self.done.saturating_sub(n);
        self.base += n as u64;
    }
}

const AR_ORDER: usize = 48;

fn solve_autoregressive(x: &[f64], unknown: &[(usize, f64, f64)]) -> Option<Vec<f64>> {
    const P: usize = AR_ORDER;
    let n = x.len();
    let m = unknown.len();
    if n < 4 * P || m == 0 || 4 * m > 3 * n {
        return None;
    }

    // Prediction-error filter by Levinson-Durbin
    let mut a = [0.0f64; P + 1];
    a[0] = 1.0;
    let mut acf = [0.0f64; P + 1];
    for (k, r) in acf.iter_mut().enumerate() {
        *r = polyphase_dot_product(&x[..n - k], &x[k..]);
    }
    let mut err = acf[0] * (1.0 + 1e-9);
    for i in 1..=P {
        if !(err > 0.0) {
            return None;
        }
        let k = -(0..i).map(|j| a[j] * acf[i - j]).sum::<f64>() / err;
        let prev = a;
        for j in 1..=i {
            a[j] += k * prev[i - j];
        }
        err *= 1.0 - k * k;
    }

    // Weight between samples `i` and `j` in the summed squared prediction error
    let mut inner = [0.0f64; P + 1];
    for (d, b) in inner.iter_mut().enumerate() {
        *b = (0..=P - d).map(|j| a[j] * a[j + d]).sum();
    }
    let weight = |i: usize, j: usize| -> f64 {
        let (lo, hi) = (i.min(j), i.max(j));
        if lo >= P && hi + P < n {
            return inner[hi - lo];
        }
        (hi.max(P)..=(lo + P).min(n - 1)).map(|t| a[t - i] * a[t - j]).sum()
    };

    let mut is_unknown = vec![false; n];
    for u in unknown {
        is_unknown[u.0] = true;
    }
    // Banded Cholesky: only unknowns within `P` samples of each other interact.
    let mut rows: Vec<(usize, Vec<f64>)> = Vec::with_capacity(m);
    let mut z = vec![0.0f64; m];
    let mut first = 0usize;
    for i in 0..m {
        let at = unknown[i].0;
        while at - unknown[first].0 > P {
            first += 1;
        }
        let mut row = vec![0.0f64; i - first + 1];
        for j in first..=i {
            let mut v = weight(at, unknown[j].0);
            if i == j {
                v += 1e-9 * inner[0];
            }
            for k in first.max(if j < i { rows[j].0 } else { first })..j {
                let other = if j < i { rows[j].1[k - rows[j].0] } else { row[k - first] };
                v -= row[k - first] * other;
            }
            row[j - first] = if i == j {
                if !(v > 0.0) {
                    return None;
                }
                v.sqrt()
            } else {
                v / rows[j].1[j - rows[j].0]
            };
        }
        let known: f64 = (at.saturating_sub(P)..=(at + P).min(n - 1))
            .filter(|&t| !is_unknown[t])
            .map(|t| weight(at, t) * x[t])
            .sum();
        let mut v = -known;
        for k in first..i {
            v -= row[k - first] * z[k];
        }
        z[i] = v / row[i - first];
        rows.push((first, row));
    }
    for i in (0..m).rev() {
        let (start, row) = &rows[i];
        z[i] /= row[i - start];
        let zi = z[i];
        for k in *start..i {
            z[k] -= row[k - start] * zi;
        }
    }
    z.iter().all(|v| v.is_finite()).then_some(z)
}

/// Apply per-channel polarity inversion, attenuation-only stereo balance (`-6..+6 dB`),
/// and sub-millisecond fractional-sample time alignment (`0..20 ms` per channel) via a
/// 255-tap Kaiser-windowed sinc fractional delay filter.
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

    let (gain_l, gain_r) = channel_gains(balance_db, invert_l, invert_r);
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

fn channel_gains(balance_db: f64, invert_l: bool, invert_r: bool) -> (f64, f64) {
    let bal = balance_db.clamp(-6.0, 6.0);
    let mut gain_l = if invert_l { -1.0 } else { 1.0 };
    let mut gain_r = if invert_r { -1.0 } else { 1.0 };
    if bal > 1e-4 {
        gain_l *= 10.0f64.powf(-bal / 20.0);
    } else if bal < -1e-4 {
        gain_r *= 10.0f64.powf(bal / 20.0);
    }
    (gain_l, gain_r)
}

/// Half-length and length of the fractional delay filter
const DELAY_HALF: usize = 127;
const DELAY_TAPS: usize = 2 * DELAY_HALF + 1;

/// Whole samples of a delay, and the filter for the rest of it when there is one.
fn split_delay(fs: f64, delay_ms: f64) -> (usize, Option<[f64; DELAY_TAPS]>) {
    let delay_samples = (delay_ms * fs / 1000.0).max(0.0);
    let int_delay = delay_samples.floor() as usize;
    let frac = delay_samples - int_delay as f64;
    if frac <= 1e-5 {
        return (int_delay, None);
    }
    const BETA: f64 = 9.0;
    let i0_beta = bessel_i0(BETA);
    // Reversed, so that it lines up with the input in ascending order.
    let mut h = [0.0f64; DELAY_TAPS];
    for (idx, c) in h.iter_mut().enumerate() {
        let x = (DELAY_HALF as f64 - idx as f64) - frac;
        let arg = PI * x;
        let u = x / ((DELAY_HALF + 1) as f64);
        *c = arg.sin() / arg * bessel_i0(BETA * (1.0 - u * u).max(0.0).sqrt()) / i0_beta;
    }
    let inv = 1.0 / h.iter().sum::<f64>();
    h.iter_mut().for_each(|c| *c *= inv);
    (int_delay, Some(h))
}

/// [`apply_time_alignment_stereo`] for live sources. A delay that is no whole number of samples makes
/// both channels lag by another 127 samples.
#[derive(Clone)]
pub struct LiveTimeAlign {
    left: LiveDelay,
    right: LiveDelay,
}

#[derive(Clone)]
struct LiveDelay {
    gain: f64,
    kernel: Option<[f64; DELAY_TAPS]>,
    /// The last input samples, as many as the output lags
    buf: Vec<f64>,
}

impl LiveTimeAlign {
    pub fn new(fs: f64, delay_l_ms: f64, delay_r_ms: f64, balance_db: f64, invert_l: bool, invert_r: bool) -> Self {
        let (gain_l, gain_r) = channel_gains(balance_db, invert_l, invert_r);
        let (int_l, kernel_l) = split_delay(fs, delay_l_ms.clamp(0.0, 20.0));
        let (int_r, kernel_r) = split_delay(fs, delay_r_ms.clamp(0.0, 20.0));
        let common = if kernel_l.is_some() || kernel_r.is_some() { DELAY_HALF } else { 0 };
        let delay = |gain, whole: usize, kernel: Option<_>| {
            let reach = if kernel.is_some() { 2 * DELAY_HALF } else { common };
            LiveDelay { gain, kernel, buf: vec![0.0; whole + reach] }
        };
        Self { left: delay(gain_l, int_l, kernel_l), right: delay(gain_r, int_r, kernel_r) }
    }

    /// Frames until the output consists of input only.
    pub fn lag(&self) -> usize {
        self.left.buf.len().max(self.right.buf.len())
    }

    pub fn reset(&mut self) {
        self.left.buf.fill(0.0);
        self.right.buf.fill(0.0);
    }

    pub fn process_in_place(&mut self, left: &mut [f64], right: &mut [f64]) {
        self.left.process(left);
        self.right.process(right);
    }
}

impl LiveDelay {
    fn process(&mut self, ch: &mut [f64]) {
        let n = ch.len();
        self.buf.extend_from_slice(ch);
        for (i, y) in ch.iter_mut().enumerate() {
            *y = self.gain
                * match &self.kernel {
                    Some(h) => polyphase_dot_product(&self.buf[i..i + DELAY_TAPS], h),
                    None => self.buf[i],
                };
        }
        self.buf.drain(..n);
    }
}

fn apply_fractional_delay_channel(ch: &mut [f64], fs: f64, delay_ms: f64) {
    let n = ch.len();
    if n == 0 {
        return;
    }
    const HALF: usize = DELAY_HALF;
    const TAPS: usize = DELAY_TAPS;
    let (int_delay, kernel) = split_delay(fs, delay_ms);
    let Some(h) = kernel else {
        if int_delay >= n {
            ch.fill(0.0);
        } else if int_delay > 0 {
            ch.copy_within(0..(n - int_delay), int_delay);
            ch[..int_delay].fill(0.0);
        }
        return;
    };

    // In place from the end, because every output needs earlier input. `ahead` keeps the original
    // samples that the previous (later) block has already overwritten.
    const BLOCK: usize = 8192;
    let reach = int_delay + HALF;
    let mut src = vec![0.0f64; reach + BLOCK + HALF];
    let mut ahead = [0.0f64; HALF];
    let mut end = n;
    while end > 0 {
        let start = end.saturating_sub(BLOCK);
        let len = end - start;
        let lead = reach.saturating_sub(start);
        src[..lead].fill(0.0);
        src[lead..reach + len].copy_from_slice(&ch[start + lead - reach..end]);
        src[reach + len..reach + len + HALF].copy_from_slice(&ahead);
        ahead.copy_from_slice(&src[reach..reach + HALF]);
        for i in 0..len {
            ch[start + i] = polyphase_dot_product(&src[i..i + TAPS], &h);
        }
        end = start;
    }
}

/// Compensate for the ear's lower sensitivity to bass and treble at low listening levels, following
/// the ISO 226 equal-loudness contours. `attenuation_db` is how far the listening level is below
/// 80 phon, in `-40.0..=0.0` (no-op when `>= -0.5 dB`).
pub fn apply_iso226_loudness_stereo(
    left: &mut [f64],
    right: &mut [f64],
    fs: f64,
    attenuation_db: f64,
) {
    if let Some(chain) = loudness_chain_for(fs, attenuation_db) {
        chain.apply_in_place(left, right);
    }
}

fn loudness_chain_for(fs: f64, attenuation_db: f64) -> Option<PeqChain> {
    let atten = attenuation_db.clamp(-40.0, 0.0);
    (fs > 0.0 && atten < -0.5).then(|| loudness_chain(fs, -atten))
}

/// [`apply_iso226_loudness_stereo`] for live sources, without delay.
#[derive(Clone)]
pub struct LiveLoudness {
    chain: PeqChain,
    state: PeqState,
}

impl LiveLoudness {
    /// `None` when `attenuation_db` asks for no compensation.
    pub fn new(fs: f64, attenuation_db: f64) -> Option<Self> {
        let chain = loudness_chain_for(fs, attenuation_db)?;
        let state = chain.create_state();
        Some(Self { chain, state })
    }

    pub fn reset(&mut self) {
        self.state = self.chain.create_state();
    }

    pub fn process_in_place(&mut self, left: &mut [f64], right: &mut [f64]) {
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            (*l, *r) = self.chain.process_pair(&mut self.state, *l, *r);
        }
    }
}

fn loudness_chain(fs: f64, drop_db: f64) -> PeqChain {
    /// Band gains for a level drop of 0, 10, 20, 30 and 40 dB: a least-squares fit to the difference
    /// between the contours, relative to 1 kHz, from 20 Hz to 12.5 kHz (within 0.5 dB).
    const GAINS: [[f64; 4]; 5] = [
        [0.0, 0.0, 0.0, 0.0],
        [6.19, 0.45, -0.64, 3.30],
        [12.34, 0.84, -1.50, 6.86],
        [18.42, 1.13, -2.84, 11.07],
        [24.40, 1.31, -4.75, 15.96],
    ];
    const SHAPES: [(BiquadType, f64, f64); 4] = [
        (BiquadType::Lowshelf, 111.0, 0.37),
        (BiquadType::Peaking, 328.0, 0.30),
        (BiquadType::Peaking, 11_800.0, 0.60),
        (BiquadType::Peaking, 15_700.0, 0.98),
    ];
    let pos = (drop_db / 10.0).clamp(0.0, 4.0);
    let row = (pos as usize).min(3);
    let t = pos - row as f64;
    let mut bands = Vec::with_capacity(4);
    for (k, (filter_type, f0, q)) in SHAPES.into_iter().enumerate() {
        let gain_db = GAINS[row][k] + t * (GAINS[row + 1][k] - GAINS[row][k]);
        bands.push(PeqBand { filter_type, f0, gain_db, q });
    }
    // Room for the boost at 40 Hz; little music is louder below that.
    let pre_gain_db = -0.72 * bands[0].gain_db;
    PeqChain::new(fs, pre_gain_db, &bands)
}

/// Headphone crossfeed after Bauer's stereophonic-to-binaural method (bs2b): the opposite channel
/// arrives low-passed, whose phase also gives the interaural delay, while the direct channel gets a
/// matching treble lift, so that centred sound keeps an even tone.
///
/// Keeps its state between calls, so that live sources can be processed in chunks.
#[derive(Debug, Clone)]
pub struct Crossfeed {
    p_low: f64,
    p_high: f64,
    cross: f64,
    direct: f64,
    direct_prev: f64,
    /// Per channel: low-passed, treble-lifted and previous input
    left: [f64; 3],
    right: [f64; 3],
}

impl Crossfeed {
    pub fn new(fs: f64, preset: &str, level: f64) -> Self {
        let lvl = if level.is_finite() { level.clamp(1.0, 10.0) } else { 5.0 };
        // Cut frequency and low-frequency separation between the channels at the middle level (5)
        let (fc, separation_db): (f64, f64) = match preset.trim().to_ascii_lowercase().as_str() {
            "bauer" => (700.0, 4.5),
            "meier" => (650.0, 9.5),
            _ => (700.0, 6.0), // chumoy default
        };
        let separation_db = (separation_db - 0.7 * (lvl - 5.0)).max(1.0);

        let low_db = -5.0 / 6.0 * separation_db - 3.0;
        let high_db = separation_db / 6.0 - 3.0;
        let g_low = 10.0f64.powf(low_db / 20.0);
        let g_high = 1.0 - 10.0f64.powf(high_db / 20.0);
        let fc_high = fc * 2.0f64.powf((low_db - 20.0 * g_high.log10()) / 12.0);
        let norm = 1.0 / (1.0 - g_high + g_low);

        let p_low = (-2.0 * PI * fc / fs).exp();
        let p_high = (-2.0 * PI * fc_high / fs).exp();
        Self {
            p_low,
            p_high,
            cross: norm * g_low * (1.0 - p_low),
            direct: norm * (1.0 - g_high * (1.0 - p_high)),
            direct_prev: -norm * p_high,
            left: [0.0; 3],
            right: [0.0; 3],
        }
    }

    pub fn reset(&mut self) {
        self.left = [0.0; 3];
        self.right = [0.0; 3];
    }

    pub fn process_in_place(&mut self, left: &mut [f64], right: &mut [f64]) {
        let (p_low, p_high, cross) = (self.p_low, self.p_high, self.cross);
        let (direct, direct_prev) = (self.direct, self.direct_prev);
        let [mut low_l, mut high_l, mut prev_l] = self.left;
        let [mut low_r, mut high_r, mut prev_r] = self.right;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let (xl, xr) = (*l, *r);
            low_l = cross * xl + p_low * low_l;
            low_r = cross * xr + p_low * low_r;
            high_l = direct * xl + direct_prev * prev_l + p_high * high_l;
            high_r = direct * xr + direct_prev * prev_r + p_high * high_r;
            prev_l = xl;
            prev_r = xr;
            *l = high_l + low_r;
            *r = high_r + low_l;
        }
        self.left = [low_l, high_l, prev_l];
        self.right = [low_r, high_r, prev_r];
    }
}

/// [`Crossfeed`] over a whole track.
pub fn apply_crossfeed_stereo(
    left: &mut [f64],
    right: &mut [f64],
    fs: f64,
    preset: &str,
    level: f64,
) {
    if fs > 0.0 {
        Crossfeed::new(fs, preset, level).process_in_place(left, right);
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

    /// Runs `process` over uneven chunks and removes `lag` samples of delay.
    fn in_chunks(input: &[f64], lag: usize, mut process: impl FnMut(&mut [f64], &mut [f64])) -> (Vec<f64>, Vec<f64>) {
        let mut l = input.to_vec();
        l.resize(input.len() + lag, 0.0);
        let mut r: Vec<f64> = l.iter().map(|v| -v).collect();
        let mut at = 0;
        for size in [1usize, 352, 7, 1408, 480, 4096].into_iter().cycle() {
            let to = (at + size).min(l.len());
            process(&mut l[at..to], &mut r[at..to]);
            at = to;
            if at == l.len() {
                break;
            }
        }
        (l.split_off(lag), r.split_off(lag))
    }

    #[test]
    fn test_live_processors_match_whole_track_processing() {
        let fs = 44_100.0;
        let mix = |i: usize| {
            let t = 2.0 * PI * i as f64 / fs;
            let swell = 0.75 + 0.25 * (t * 0.5).sin();
            swell * (0.7 * (t * 440.0).sin() + 0.4 * (t * 1130.0 + 0.4).sin() + 0.2 * (t * 61.0).sin())
        };
        let clipped: Vec<f64> = (0..3 * 44_100).map(|i| mix(i).clamp(-0.8, 0.8)).collect();
        let clean: Vec<f64> = (0..3 * 44_100).map(|i| 0.7 * mix(i)).collect();

        let mut live = LiveDeclipper::new();
        let (l, r) = in_chunks(&clipped, LiveDeclipper::LATENCY, |a, b| live.process_in_place(a, b));
        let (mut wl, mut wr) = (clipped.clone(), clipped.iter().map(|v| -v).collect::<Vec<_>>());
        apply_declipper_stereo(&mut wl, &mut wr);
        let error = |x: &[f64]| x.iter().enumerate().map(|(i, v)| (v - mix(i)).powi(2)).sum::<f64>();
        println!("declip error: before {}, whole track {}, live {}", error(&clipped), error(&wl), error(&l));
        assert!(error(&l) < 0.1 * error(&clipped));
        assert!(error(&l) < 1.5 * error(&wl));
        assert!(l.iter().zip(&r).all(|(a, b)| (a + b).abs() < 1e-12));
        let mut live = LiveDeclipper::new();
        assert_eq!(in_chunks(&clean, LiveDeclipper::LATENCY, |a, b| live.process_in_place(a, b)).0, clean);

        let same = |a: &(Vec<f64>, Vec<f64>), b: &(Vec<f64>, Vec<f64>), what: &str| {
            for i in 0..clean.len() - 300 {
                assert!((a.0[i] - b.0[i]).abs() < 1e-9 && (a.1[i] - b.1[i]).abs() < 1e-9, "{what}: sample {i}");
            }
        };
        let whole = |f: &dyn Fn(&mut Vec<f64>, &mut Vec<f64>)| {
            let (mut l, mut r) = (clean.clone(), clean.iter().map(|v| -v).collect::<Vec<_>>());
            f(&mut l, &mut r);
            (l, r)
        };
        let mut live = LiveLoudness::new(fs, -15.0).unwrap();
        let got = in_chunks(&clean, 0, |a, b| live.process_in_place(a, b));
        same(&got, &whole(&|l, r| apply_iso226_loudness_stereo(l, r, fs, -15.0)), "loudness");
        assert!(LiveLoudness::new(fs, 0.0).is_none() && LiveLoudness::new(fs, f64::NAN).is_none());

        for (dl, dr, bal, lag) in [(0.0, 0.0, 3.0, 0), (0.37, 0.0, -2.0, 127), (10.0, 1.23, 0.0, 127), (10.0, 0.0, 0.0, 0)] {
            let mut live = LiveTimeAlign::new(fs, dl, dr, bal, false, true);
            let got = in_chunks(&clean, lag, |a, b| live.process_in_place(a, b));
            same(&got, &whole(&|l, r| apply_time_alignment_stereo(l, r, fs, dl, dr, bal, false, true)), "alignment");
        }
    }

    fn response_db(imp: &[f64], f: f64, fs: f64) -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        for (i, v) in imp.iter().enumerate() {
            let w = 2.0 * PI * f * i as f64 / fs;
            re += v * w.cos();
            im -= v * w.sin();
        }
        10.0 * (re * re + im * im).log10()
    }

    #[test]
    fn test_declipper_does_not_overshoot() {
        let mix: Vec<f64> = (0..4 * 44_100)
            .map(|i| {
                let t = i as f64 / 44_100.0 * 2.0 * PI;
                (t * 220.0).sin() * 0.55 + (t * 554.0).sin() * 0.25 + (t * 1330.0).sin() * 0.2
            })
            .collect();
        let max = mix.iter().fold(0.0f64, |m, v| m.max(v.abs()));
        for truth in [1.05, 1.2, 1.4] {
            let mut l: Vec<f64> = mix.iter().map(|v| (v * truth / max).clamp(-1.0, 1.0)).collect();
            let mut r = l.clone();
            apply_declipper_stereo(&mut l, &mut r);
            let rebuilt = l.iter().fold(0.0f64, |m, v| m.max(v.abs()));
            println!("true peak {truth}: rebuilt {rebuilt:.3}");
            assert!(rebuilt > 1.0 + 0.5 * (truth - 1.0) && rebuilt < truth * 1.1, "{truth} -> {rebuilt}");
        }
    }

    #[test]
    fn test_declipper_finds_clipping_at_any_level_and_spares_clean_audio() {
        let fs = 44_100.0;
        let tone = |i: usize| {
            let t = 2.0 * PI * i as f64 / fs;
            0.7 * (t * 440.0).sin() + 0.4 * (t * 1130.0 + 0.4).sin()
        };
        // Clipped at 1.0, then turned down and stored as 16 bits
        let quantize = |v: f64| (v * 32767.0).round() / 32767.0;
        let clean: Vec<f64> = (0..8192).map(|i| tone(i) * 0.7).collect();
        let mut l: Vec<f64> = (0..8192).map(|i| quantize(tone(i).clamp(-1.0, 1.0) * 0.7)).collect();
        let cut = |i: usize| tone(i).abs() > 1.0;
        let error = |x: &[f64]| (0..8192).filter(|&i| cut(i)).map(|i| (x[i] - clean[i]).powi(2)).sum::<f64>();
        let before = l.clone();
        let mut r = l.clone();
        apply_declipper_stereo(&mut l, &mut r);
        assert!(error(&l) < 0.05 * error(&before), "{} vs {}", error(&l), error(&before));
        for i in 0..8192 {
            assert!(cut(i) || (l[i] - before[i]).abs() < 1e-3, "clean sample {i} changed");
        }

        // Peaks near full scale, slow peaks with many equal samples, and square waves are not clipping.
        let clean_cases: [Box<dyn Fn(usize) -> f64>; 3] = [
            Box::new(|i| 0.999 * (2.0 * PI * 997.0 * i as f64 / fs).sin()),
            Box::new(|i| 0.5 * (2.0 * PI * 30.0 * i as f64 / fs).sin()),
            Box::new(|i| if i / 25 % 2 == 0 { 0.6 } else { -0.6 }),
        ];
        for case in &clean_cases {
            let mut l: Vec<f64> = (0..20_000).map(|i| quantize(case(i))).collect();
            let (before, mut r) = (l.clone(), l.clone());
            apply_declipper_stereo(&mut l, &mut r);
            assert_eq!(l, before);
        }
    }

    #[test]
    fn test_fractional_delay_is_flat_and_exact_across_blocks() {
        let fs = 44_100.0;
        let n = 20_000;
        for (ms, f) in [(0.01, 1000.0), (0.5, 20_000.0), (7.77, 15_000.0)] {
            let mut l: Vec<f64> = (0..n).map(|i| (2.0 * PI * f * i as f64 / fs).sin()).collect();
            let mut r = l.clone();
            apply_time_alignment_stereo(&mut l, &mut r, fs, ms, 0.0, 0.0, false, false);
            for i in 1000..n - 200 {
                let want = (2.0 * PI * f * (i as f64 - ms * fs / 1000.0) / fs).sin();
                assert!((l[i] - want).abs() < 2e-3, "{ms} ms, {f} Hz, sample {i}: {} vs {want}", l[i]);
            }
        }
    }

    #[test]
    fn test_loudness_follows_iso226_contours() {
        // Contour level at 80 phon minus the one at 60 phon, relative to 1 kHz (ISO 226:2003)
        let fs = 48_000.0;
        for (f, want) in [(40.0, 8.8), (63.0, 7.6), (100.0, 6.2), (200.0, 3.9), (1000.0, 0.0), (12_500.0, 3.2)] {
            let mut l = vec![0.0; 1 << 15];
            l[0] = 1.0;
            let mut r = l.clone();
            apply_iso226_loudness_stereo(&mut l, &mut r, fs, -20.0);
            let got = response_db(&l, f, fs) - response_db(&l, 1000.0, fs);
            assert!((got - want).abs() < 0.7, "{f} Hz: {got:.2} dB, contour {want}");
        }
    }

    #[test]
    fn test_crossfeed_keeps_centre_tone_even() {
        let fs = 44_100.0;
        for preset in ["chumoy", "bauer", "meier"] {
            for level in [1.0, 5.0, 10.0] {
                let mut l = vec![0.0; 1 << 14];
                l[0] = 1.0;
                let mut r = l.clone();
                apply_crossfeed_stereo(&mut l, &mut r, fs, preset, level);
                for f in [30.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 15_000.0] {
                    let db = response_db(&l, f, fs);
                    assert!((-2.7..0.1).contains(&db), "{preset} {level} at {f} Hz: {db:.2} dB");
                }
            }
        }
    }
}
