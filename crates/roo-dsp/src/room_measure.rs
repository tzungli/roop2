//! Room measurement with a microphone: the test signals and the way back from a recording to the
//! impulse responses of both speakers.
//!
//! Player and microphone run on different clocks, and a network player starts at an unknown time.
//! Chirps before, between and after the two sweeps tell both. One recording holds both sides, so
//! that their levels and timing stay comparable.

use crate::room_correction::{check, main_impulse, raw_level, MeasurementData, Problem, Side};
use rustfft::{num_complex::Complex64, FftPlanner};
use serde::Serialize;
use std::f64::consts::PI;

/// Rate of the impulse responses, and of the test signals unless the device cannot play it.
pub const MEASURE_RATE: u32 = 48_000;

/// Sine with a frequency that rises exponentially, or falls when `down`.
struct Chirp {
    from: f64,
    to: f64,
    secs: f64,
    fade_in: f64,
    fade_out: f64,
    down: bool,
}

const MARKER: Chirp = Chirp { from: 500.0, to: 8000.0, secs: 0.25, fade_in: 0.01, fade_out: 0.01, down: false };
/// The harmonics of a speaker appear before the impulse, all earlier than what is kept.
const SWEEP: Chirp = Chirp { from: 12.0, to: 22_000.0, secs: 10.0, fade_in: 0.25, fade_out: 0.02, down: false };
const LEVEL_LEFT: Chirp = Chirp { from: 35.0, to: 2000.0, secs: 0.4, fade_in: 0.02, fade_out: 0.02, down: false };
const LEVEL_RIGHT: Chirp = Chirp { down: true, ..LEVEL_LEFT };

const MARKERS: [f64; 3] = [1.5, 14.5, 27.5];
const SWEEP_LEFT: f64 = 2.5;
const SWEEP_RIGHT: f64 = 15.5;
/// Length of the sweep signal in seconds
pub const SWEEP_SECS: f64 = 28.75;

/// The level test repeats its two chirps, each time louder. The gap between them tells the step.
pub const LEVEL_STEPS: usize = 9;
const LEVEL_START: f64 = 0.5;
const LEVEL_PERIOD: f64 = 1.5;
pub const LEVEL_SECS: f64 = LEVEL_START + LEVEL_PERIOD * LEVEL_STEPS as f64 + 0.5;
/// The loudest step has an RMS of -20 dB, about that of ordinary music at the same volume.
const LEVEL_LOUDEST_DB: f64 = -17.0;
const LEVEL_STEP_DB: f64 = 5.0;

const PRE_SECS: f64 = 0.25;
const POST_SECS: f64 = 1.9;
/// Clocks differ by far less.
const MAX_DRIFT: f64 = 1e-3;
const CLIPPED: f64 = 0.98;

/// Lowest signal-to-noise ratio in dB for a result to rely on, and for one to accept.
pub const GOOD_SNR: f64 = 25.0;
pub const FAIR_SNR: f64 = 15.0;

fn db(power: f64) -> f64 {
    10.0 * power.max(1e-30).log10()
}

impl Chirp {
    fn octaves(&self) -> f64 {
        (self.to / self.from).ln()
    }

    fn at(&self, t: f64) -> f64 {
        if !(0.0..self.secs).contains(&t) {
            return 0.0;
        }
        let t = if self.down { self.secs - t } else { t };
        let k = self.octaves() / self.secs;
        let phase = 2.0 * PI * self.from / k * ((k * t).exp() - 1.0);
        let fade = |x: f64| if x < 1.0 { 0.5 - 0.5 * (PI * x).cos() } else { 1.0 };
        phase.sin() * fade(t / self.fade_in) * fade((self.secs - t) / self.fade_out)
    }

    fn samples(&self, fs: f64) -> Vec<f64> {
        (0..(self.secs * fs).ceil() as usize).map(|i| self.at(i as f64 / fs)).collect()
    }

    fn add_to(&self, out: &mut [f64], fs: f64, start: f64, gain: f64) {
        let first = (start * fs).ceil() as usize;
        let last = (((start + self.secs) * fs).ceil() as usize).min(out.len());
        for (i, v) in out[first..last].iter_mut().enumerate() {
            *v += gain * self.at((first + i) as f64 / fs - start);
        }
    }
}

/// Peak level of a step of the level test, which is also how loud the sweep may be.
pub fn step_level_db(step: usize) -> f64 {
    LEVEL_LOUDEST_DB - LEVEL_STEP_DB * (LEVEL_STEPS - 1 - step.min(LEVEL_STEPS - 1)) as f64
}

fn step_gain(step: usize) -> f64 {
    10f64.powf(step_level_db(step) / 20.0)
}

fn step_gap(step: usize) -> f64 {
    0.5 + 0.02 * step as f64
}

/// Left and right samples of the level test.
pub fn level_signal(rate: u32) -> [Vec<f64>; 2] {
    let fs = rate as f64;
    let mut out = [(); 2].map(|_| vec![0.0; (LEVEL_SECS * fs) as usize]);
    for step in 0..LEVEL_STEPS {
        let start = LEVEL_START + LEVEL_PERIOD * step as f64;
        LEVEL_LEFT.add_to(&mut out[0], fs, start, step_gain(step));
        LEVEL_RIGHT.add_to(&mut out[1], fs, start + step_gap(step), step_gain(step));
    }
    out
}

/// Left and right samples of the measurement, as loud as `step` of the level test.
pub fn sweep_signal(rate: u32, step: usize) -> [Vec<f64>; 2] {
    let fs = rate as f64;
    let gain = step_gain(step);
    let mut out = [(); 2].map(|_| vec![0.0; (SWEEP_SECS * fs) as usize]);
    for (channel, start) in out.iter_mut().zip([SWEEP_LEFT, SWEEP_RIGHT]) {
        MARKERS.iter().for_each(|t| MARKER.add_to(channel, fs, *t, gain));
        SWEEP.add_to(channel, fs, start, gain);
    }
    out
}

/// Stereo PCM file with 24 or 32 bits and the shortest possible header.
pub fn signal_wav(channels: &[Vec<f64>; 2], rate: u32, bits: u16) -> Vec<u8> {
    let bytes = (bits / 8) as usize;
    let data = (channels[0].len() * 2 * bytes) as u32;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2 * bytes as u32).to_le_bytes());
    out.extend_from_slice(&(2 * bytes as u16).to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for (l, r) in channels[0].iter().zip(&channels[1]) {
        for v in [l, r] {
            let sample = (v * 2_147_483_647.0).round() as i32;
            out.extend_from_slice(&sample.to_le_bytes()[4 - bytes..]);
        }
    }
    out
}

fn spectrum(x: &[f64], n: usize) -> Vec<Complex64> {
    let mut y: Vec<Complex64> = x.iter().map(|v| Complex64::new(*v, 0.0)).collect();
    y.resize(n, Complex64::new(0.0, 0.0));
    FftPlanner::new().plan_fft_forward(n).process(&mut y);
    y
}

/// How much `chirp` starts at each sample of `x`. Only the phase counts, which keeps the peaks
/// narrow in rooms with strong resonances.
fn matches(x: &[f64], fs: f64, chirp: &Chirp) -> Vec<f64> {
    let reference = chirp.samples(fs);
    let n = (x.len() + reference.len()).next_power_of_two();
    let mut y = spectrum(x, n);
    let reference = spectrum(&reference, n);
    // The lowest frequencies hold most of the noise.
    let low = chirp.from.max(100.0) * 1.1;
    for (i, (v, r)) in y.iter_mut().zip(&reference).enumerate() {
        let f = i as f64 * fs / n as f64;
        *v = if f > low && f < chirp.to * 0.9 { *v * r.conj() / r.norm().max(1e-12) } else { Complex64::new(0.0, 0.0) };
    }
    // Without the negative frequencies the result is an envelope.
    FftPlanner::new().plan_fft_inverse(n).process(&mut y);
    y[..x.len()].iter().map(|v| v.norm() / n as f64).collect()
}

fn median(x: &[f64]) -> f64 {
    let mut some: Vec<f64> = x.iter().step_by((x.len() / 20_000).max(1)).copied().collect();
    some.sort_by(f64::total_cmp);
    some.get(some.len() / 2).copied().unwrap_or(0.0)
}

/// Position and height of the maximum of `x` in `from..to`.
fn maximum(x: &[f64], from: f64, to: f64) -> (usize, f64) {
    let from = (from.max(0.0) as usize).min(x.len());
    let to = (to.max(0.0) as usize).clamp(from, x.len());
    x[from..to].iter().enumerate().fold((from, 0.0), |best, (i, v)| if *v > best.1 { (from + i, *v) } else { best })
}

/// Peaks above `floor` with nothing higher within `apart` samples.
fn peaks(x: &[f64], floor: f64, apart: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < x.len() {
        if x[i] <= floor {
            i += 1;
            continue;
        }
        let (mut at, mut end) = (i, i + apart);
        while i < end.min(x.len()) {
            if x[i] > x[at] {
                (at, end) = (i, i + apart);
            }
            i += 1;
        }
        out.push(at);
    }
    out
}

/// Channels worth a look: a microphone often fills both with the same samples.
fn distinct(recording: &[Vec<f64>]) -> &[Vec<f64>] {
    let same = recording.len() > 1 && recording[1..].iter().all(|c| *c == recording[0]);
    if same { &recording[..1] } else { recording }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LevelReading {
    /// Loudest step heard from both speakers without overloading the microphone
    pub step: Option<usize>,
    /// Expected signal-to-noise ratio of a measurement at that level
    pub snr: Option<f64>,
    pub heard_left: bool,
    pub heard_right: bool,
    /// The microphone comes close to its limit.
    pub loud: bool,
}

/// Energy in the third octaves that the check of a measurement looks at.
fn band_energies(x: &[f64], fs: f64) -> Vec<f64> {
    let edge = (0.02 * fs) as usize;
    let faded: Vec<f64> = x
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let from_end = i.min(x.len() - 1 - i);
            v * if from_end < edge { 0.5 - 0.5 * (PI * from_end as f64 / edge as f64).cos() } else { 1.0 }
        })
        .collect();
    let n = x.len().max(fs as usize).next_power_of_two();
    let y = spectrum(&faded, n);
    (0..9)
        .map(|k| {
            let f = 45.0 * 2f64.powf(k as f64 / 3.0);
            let bin = |f: f64| (f * n as f64 / fs).round() as usize;
            2.0 * y[bin(f * 0.89)..=bin(f * 1.12)].iter().map(|c| c.norm_sqr()).sum::<f64>() / n as f64
        })
        .collect()
}

/// What a recording of the level test tells so far. Its first `quiet` seconds hold only the noise of the room.
pub fn read_level(recording: &[Vec<f64>], rate: u32, quiet: f64) -> LevelReading {
    let fs = rate as f64;
    distinct(recording)
        .iter()
        .map(|x| read_level_channel(x, fs, quiet))
        .max_by(|a, b| (a.step, a.heard_left || a.heard_right).cmp(&(b.step, b.heard_left || b.heard_right)))
        .unwrap_or_default()
}

fn read_level_channel(x: &[f64], fs: f64, quiet: f64) -> LevelReading {
    let mut out = LevelReading::default();
    let quiet = (quiet * fs) as usize;
    if x.len() < quiet + (fs * LEVEL_PERIOD) as usize || quiet < fs as usize / 2 {
        return out;
    }
    let found = [&LEVEL_LEFT, &LEVEL_RIGHT].map(|c| matches(x, fs, c));
    // Without playback nothing in a recording reaches this.
    let floor = [0, 1].map(|i| 12.0 * found[i][..quiet].iter().sum::<f64>() / quiet as f64);
    let hits = [0, 1].map(|i| {
        let mut p = peaks(&found[i], floor[i], (0.3 * fs) as usize);
        // The other chirp leaves a low trace.
        p.retain(|&at| {
            let near = maximum(&found[1 - i], at as f64 - 0.6 * fs, at as f64 + 0.6 * fs).1;
            at >= quiet && found[i][at] > 0.25 * near
        });
        p
    });
    out.heard_left = !hits[0].is_empty();
    out.heard_right = !hits[1].is_empty();

    let noise: Vec<f64> = band_energies(&x[..quiet], fs).iter().map(|e| e * fs / quiet as f64).collect();
    let window = LEVEL_LEFT.secs + 0.25;
    // The sweep spends more time in each band.
    let gain = (SWEEP.secs / SWEEP.octaves()) / (LEVEL_LEFT.secs / LEVEL_LEFT.octaves());
    let snr = |at: usize| {
        let start = at.saturating_sub((0.02 * fs) as usize);
        let part = &x[start..x.len().min(start + (window * fs) as usize)];
        let secs = part.len() as f64 / fs;
        band_energies(part, fs)
            .iter()
            .zip(&noise)
            // 0.3 s is the length of the noise in the window of the check.
            .map(|(e, n)| db((e - n * secs).max(0.1 * n * secs) * gain / (n * 0.3).max(1e-300)))
            .fold(f64::INFINITY, f64::min)
    };
    for &left in &hits[0] {
        for &right in &hits[1] {
            let gap = (right as f64 - left as f64) / fs;
            let Some(step) = (0..LEVEL_STEPS).find(|s| (gap - step_gap(*s)).abs() < 0.008) else { continue };
            // The last chirp has to be there in full.
            let end = right + (window * fs) as usize;
            if end > x.len() {
                continue;
            }
            let peak = x[left..end].iter().fold(0.0f64, |m, v| m.max(v.abs()));
            // The sweep may find a stronger resonance than the short chirps.
            if peak > 0.5 {
                out.loud = true;
            } else if out.step.is_none_or(|s| step > s) {
                out.step = Some(step);
                out.snr = Some(snr(left).min(snr(right)));
            }
        }
    }
    out
}

/// When the first marker of the measurement reached the microphone, in seconds.
pub fn heard_start(recording: &[Vec<f64>], rate: u32) -> Option<f64> {
    let fs = rate as f64;
    distinct(recording)
        .iter()
        .filter_map(|x| {
            let found = matches(x, fs, &MARKER);
            peaks(&found, 15.0 * median(&found), (0.05 * fs) as usize).first().map(|at| *at as f64 / fs)
        })
        .min_by(f64::total_cmp)
}

/// Time in the measurement at which the first marker plays
pub const FIRST_MARKER: f64 = MARKERS[0];
/// The recording has to go on to this time, for the last marker and its echo.
pub const LAST_NEEDED: f64 = MARKERS[2] + 0.6;

/// The side that plays at `t` seconds of the measurement
pub fn side_at(t: f64) -> Option<Side> {
    let plays = |start: f64| (start..start + SWEEP.secs).contains(&t);
    if plays(SWEEP_LEFT) {
        Some(Side::Left)
    } else {
        plays(SWEEP_RIGHT).then_some(Side::Right)
    }
}

/// Reads `x` at `start`, `start + step`, ... with a windowed sinc.
fn resample(x: &[f64], start: f64, step: f64, count: usize) -> Vec<f64> {
    const HALF: usize = 32;
    const PHASES: usize = 1024;
    let cutoff = (1.0 / step).min(1.0);
    let half = (HALF as f64 / cutoff).ceil() as usize;
    let taps = 2 * half;
    let kernel = |t: f64| {
        let w = t / half as f64;
        if w.abs() >= 1.0 {
            return 0.0;
        }
        let sinc = if t.abs() < 1e-9 { 1.0 } else { (PI * t * cutoff).sin() / (PI * t * cutoff) };
        cutoff * sinc * (0.42 + 0.5 * (PI * w).cos() + 0.08 * (2.0 * PI * w).cos())
    };
    let table: Vec<f64> = (0..=PHASES)
        .flat_map(|p| (0..taps).map(move |k| (k as f64 - (half - 1) as f64) - p as f64 / PHASES as f64))
        .map(kernel)
        .collect();
    (0..count)
        .map(|i| {
            let at = start + step * i as f64;
            let whole = at.floor();
            let phase = (at - whole) * PHASES as f64;
            let (p, part) = (phase as usize, phase.fract());
            let first = whole as i64 - (half as i64 - 1);
            (0..taps)
                .filter_map(|k| {
                    let v = *x.get(usize::try_from(first + k as i64).ok()?)?;
                    let (a, b) = (table[p * taps + k], table[(p + 1) * taps + k]);
                    Some(v * (a + (b - a) * part))
                })
                .sum()
        })
        .collect()
}

/// How many samples later `b` is than `a`, for two arrivals of the same marker.
fn shift_between(a: &[f64], b: &[f64], fs: f64) -> f64 {
    const FINER: usize = 8;
    let n = (2 * a.len()).next_power_of_two();
    let (a, b) = (spectrum(a, n), spectrum(b, n));
    let fine = n * FINER;
    let mut y = vec![Complex64::new(0.0, 0.0); fine];
    let bin = |f: f64| (f * n as f64 / fs) as usize;
    for i in bin(MARKER.from * 1.1)..bin((MARKER.to * 0.9).min(0.45 * fs)) {
        y[i] = b[i] * a[i].conj();
    }
    FftPlanner::new().plan_fft_inverse(fine).process(&mut y);
    let level = |i: usize| y[i % fine].norm();
    let top = (0..fine).max_by(|i, j| level(*i).total_cmp(&level(*j))).unwrap_or(0);
    let (before, at, after) = (level(top + fine - 1), level(top), level(top + 1));
    let curve = before - 2.0 * at + after;
    let exact = top as f64 + if curve < 0.0 { 0.5 * (before - after) / curve } else { 0.0 };
    (if top > fine / 2 { exact - fine as f64 } else { exact }) / FINER as f64
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Timing {
    /// Sample at which the first marker arrives
    start: f64,
    /// Recorded samples for each sample at the nominal rate
    stretch: f64,
    /// How far the marker in the middle is off, in seconds
    uneven: f64,
    strength: f64,
}

fn find_markers(x: &[f64], fs: f64) -> Option<Timing> {
    let found = matches(x, fs, &MARKER);
    let floor = 8.0 * median(&found);
    let later = [MARKERS[1] - MARKERS[0], MARKERS[2] - MARKERS[0]];
    let (first, second, third, strength) = peaks(&found, floor, (0.05 * fs) as usize)
        .into_iter()
        .filter_map(|p| {
            let around = |secs: f64| {
                let slack = secs * MAX_DRIFT + 0.004;
                maximum(&found, p as f64 + (secs - slack) * fs, p as f64 + (secs + slack) * fs)
            };
            let (b, c) = (around(later[0]), around(later[1]));
            let low = found[p].min(b.1).min(c.1);
            let high = found[p].max(b.1).max(c.1);
            (low > floor && low > 0.2 * high).then_some((p, b.0, c.0, low))
        })
        .max_by(|a, b| a.3.total_cmp(&b.3))?;
    // Different copies of the same sound compare better than the peaks that they leave.
    let part = |at: usize| {
        let from = at.saturating_sub((0.02 * fs) as usize);
        let to = (from + (0.45 * fs) as usize).min(x.len());
        (from, &x[from..to])
    };
    let (from_a, a) = part(first);
    let distance = |at: usize| {
        let (from, b) = part(at);
        (from - from_a) as f64 + shift_between(a, b, fs)
    };
    let (middle, end) = (distance(second), distance(third));
    let stretch = end / (later[1] * fs);
    let uneven = middle / fs / stretch - later[0];
    Some(Timing { start: first as f64, stretch, uneven, strength })
}

/// Impulse response from a recording that starts with the sweep.
fn deconvolve(y: &[f64], reference: &[Complex64], fs: f64) -> Vec<f64> {
    let n = reference.len();
    let mut h = spectrum(y, n);
    let edge = |f: f64, zero: f64, one: f64| {
        let t = ((f - zero) / (one - zero)).clamp(0.0, 1.0);
        0.5 - 0.5 * (PI * t).cos()
    };
    for i in 0..=n / 2 {
        let f = i as f64 * fs / n as f64;
        let keep = edge(f, 13.0, 18.0) * edge(f, 21_800.0, 20_500.0);
        h[i] = if keep > 0.0 { h[i] * reference[i].conj() / reference[i].norm_sqr() * keep } else { Complex64::new(0.0, 0.0) };
        if i > 0 && i < n / 2 {
            h[n - i] = h[i].conj();
        }
    }
    FftPlanner::new().plan_fft_inverse(n).process(&mut h);
    let pre = (PRE_SECS * fs) as usize;
    let len = pre + (POST_SECS * fs) as usize;
    (0..len).map(|i| h[(i + n - pre) % n].re / n as f64).collect()
}

#[derive(Debug, Clone)]
pub struct RoomRecording {
    /// Impulse responses of left and right at `MEASURE_RATE`, empty when a problem is fatal
    pub impulses: Option<[Vec<f64>; 2]>,
    pub problems: Vec<Problem>,
    /// Difference of the clocks in ppm
    pub drift_ppm: f64,
}

/// From the recording of the sweep signal to the impulse responses. `gaps` is how often the
/// recording lost samples.
pub fn read_sweep(recording: &[Vec<f64>], rate: u32, gaps: u32) -> RoomRecording {
    let mut out = RoomRecording { impulses: None, problems: Vec::new(), drift_ppm: 0.0 };
    let mut report = |code, fatal, value| out.problems.push(Problem { code, fatal, index: None, value });
    let rec_fs = rate as f64;
    let best = distinct(recording)
        .iter()
        .filter_map(|x| find_markers(x, rec_fs).map(|t| (x, t)))
        .max_by(|a, b| a.1.strength.total_cmp(&b.1.strength));
    let Some((x, timing)) = best else {
        report("noSignal", true, None);
        return out;
    };
    out.drift_ppm = (timing.stretch - 1.0) * 1e6;
    if gaps > 0 || timing.uneven.abs() > 0.0003 || (timing.stretch - 1.0).abs() > MAX_DRIFT {
        report("interrupted", true, None);
        return out;
    }
    if x.iter().filter(|v| v.abs() >= CLIPPED).count() >= 3 {
        report("micClipped", true, None);
        return out;
    }

    let fs = MEASURE_RATE as f64;
    let n = (2.0 * SWEEP.secs * fs) as usize;
    let n = n.next_power_of_two();
    let reference = spectrum(&SWEEP.samples(fs), n);
    // The next marker starts two seconds after the sweep.
    let count = ((SWEEP.secs + 1.99) * fs) as usize;
    let mut sides = [SWEEP_LEFT, SWEEP_RIGHT].map(|start| {
        let first = timing.start + (start - MARKERS[0]) * rec_fs * timing.stretch;
        deconvolve(&resample(x, first, rec_fs / fs * timing.stretch, count), &reference, fs)
    });
    let peak = sides.iter().flatten().fold(0.0f64, |m, v| m.max(v.abs()));
    sides.iter_mut().flatten().for_each(|v| *v *= 0.5 / peak.max(1e-30));
    let sides = sides.map(|samples| MeasurementData::Impulse { fs: MEASURE_RATE, samples });

    let difference = raw_level(&sides[0]) - raw_level(&sides[1]);
    if difference.abs() > 15.0 {
        report(if difference < 0.0 { "silentLeft" } else { "silentRight" }, true, None);
        return out;
    }
    let mut found = Vec::new();
    sides.iter().enumerate().for_each(|(i, s)| check(s, i, &mut found));
    // The position of the peak shows whether this is an impulse response at all, the rest is about noise.
    for code in ["noise", "notImpulse", "silent", "noisy"] {
        if let Some(p) = found.iter().filter(|p| p.code == code).min_by(|a, b| a.value.partial_cmp(&b.value).unwrap()) {
            report(if p.fatal { "noise" } else { "noisy" }, p.fatal, p.value);
            break;
        }
    }
    let [MeasurementData::Impulse { samples: left, .. }, MeasurementData::Impulse { samples: right, .. }] = sides else {
        return out;
    };
    if !out.problems.iter().any(|p| p.fatal) {
        // One speaker that plays both sides gives the same room twice.
        let (same, _) = likeness(&left, &right, fs, 0.2, 4000.0);
        let (direct, opposite) = likeness(&left, &right, fs, 0.01, 1000.0);
        let mut report = |code| out.problems.push(Problem { code, fatal: false, index: None, value: None });
        if same > 0.98 {
            report("sameSides");
        } else if opposite > 1.4 * direct && opposite > 0.3 {
            report("polarity");
        }
        out.impulses = Some([left, right]);
    }
    out
}

/// Highest correlation of the first `secs` of both sides from 100 Hz to `high`, as they are and with one inverted.
fn likeness(left: &[f64], right: &[f64], fs: f64, secs: f64, high: f64) -> (f64, f64) {
    let part = |x: &[f64]| {
        let peak = main_impulse(x);
        let from = peak.saturating_sub((0.005 * fs) as usize);
        let to = (peak + (secs * fs) as usize).min(x.len());
        x[from..to].to_vec()
    };
    let (a, b) = (part(left), part(right));
    let n = (4 * a.len().max(b.len())).next_power_of_two();
    let (a, b) = (spectrum(&a, n), spectrum(&b, n));
    let band = (100.0 * n as f64 / fs) as usize..(high * n as f64 / fs) as usize;
    let energy = |x: &[Complex64]| x[band.clone()].iter().map(|c| c.norm_sqr()).sum::<f64>();
    let scale = (energy(&a) * energy(&b)).sqrt().max(1e-300);
    let mut y = vec![Complex64::new(0.0, 0.0); n];
    band.clone().for_each(|i| y[i] = a[i] * b[i].conj());
    FftPlanner::new().plan_fft_inverse(n).process(&mut y);
    let near = (0.002 * fs) as usize;
    let values = (0..=near).chain(n - near..n).map(|i| y[i].re / scale);
    values.fold((0.0, 0.0), |(p, m), v| (v.max(p), (-v).max(m)))
}

/// Stereo file with the impulse responses, 32-bit float.
pub fn impulses_wav(impulses: &[Vec<f64>; 2]) -> Vec<u8> {
    crate::room_correction::float_wav(&impulses[0], &impulses[1], MEASURE_RATE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room_correction::{analyze_room, signal_to_noise, Measurement};

    struct Random(u32);
    impl Random {
        fn next(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            self.0 as f64 / u32::MAX as f64 - 0.5
        }
    }

    /// Direct sound with a roll-off below 40 Hz, reflections and resonances of `(frequency, T60, level)`.
    fn room(delay: f64, modes: &[(f64, f64, f64)], seed: u32) -> Vec<f64> {
        let fs = MEASURE_RATE as f64;
        let mut x = vec![0.0; (0.9 * fs) as usize];
        let start = (delay * fs) as usize;
        x[start] = 0.5;
        let mut random = Random(seed);
        for _ in 0..12 {
            let at = start + ((0.003 + 0.04 * (random.next() + 0.5)) * fs) as usize;
            x[at] += 0.12 * random.next();
        }
        for (i, v) in x[start..].iter_mut().enumerate() {
            let t = i as f64 / fs;
            *v += 0.004 * random.next() * (-6.9 * t / 0.35).exp();
            for (f, t60, level) in modes {
                *v += 0.5 * level / fs * (-6.908 * t / t60).exp() * (2.0 * PI * f * t).sin();
            }
        }
        x
    }

    fn rooms() -> [Vec<f64>; 2] {
        [
            room(0.0080, &[(57.0, 0.5, 60.0), (140.0, 0.3, 40.0)], 3),
            room(0.0087, &[(83.0, 0.6, 50.0), (170.0, 0.3, 50.0)], 9),
        ]
    }

    fn convolve(x: &[f64], h: &[f64]) -> Vec<f64> {
        let n = (x.len() + h.len()).next_power_of_two();
        let (mut a, b) = (spectrum(x, n), spectrum(h, n));
        a.iter_mut().zip(&b).for_each(|(a, b)| *a *= b);
        FftPlanner::new().plan_fft_inverse(n).process(&mut a);
        a[..x.len() + h.len()].iter().map(|c| c.re / n as f64).collect()
    }

    struct Setup {
        rate: u32,
        delay: f64,
        drift_ppm: f64,
        noise: f64,
        gain: f64,
    }
    const USUAL: Setup = Setup { rate: 48_000, delay: 2.345_678_9, drift_ppm: 60.0, noise: 1e-4, gain: 1.0 };

    /// What the microphone records of a signal: both speakers in the room, late, on another clock, with noise.
    fn record(signal: &[Vec<f64>; 2], rooms: &[Vec<f64>; 2], s: &Setup) -> Vec<f64> {
        let (l, r) = (convolve(&signal[0], &rooms[0]), convolve(&signal[1], &rooms[1]));
        let air: Vec<f64> = l.iter().zip(&r).map(|(a, b)| s.gain * (a + b)).collect();
        let step = MEASURE_RATE as f64 / s.rate as f64 / (1.0 + s.drift_ppm * 1e-6);
        let count = ((s.delay + 1.0) * s.rate as f64 + air.len() as f64 / step) as usize;
        let mut out = resample(&air, -s.delay * MEASURE_RATE as f64, step, count);
        let mut random = Random(77);
        let mut slow = [0.0; 3];
        for (i, v) in out.iter_mut().enumerate() {
            // Roughly pink: more noise towards the bass, and hum
            let w = random.next();
            slow[0] = 0.998 * slow[0] + 0.1 * w;
            slow[1] = 0.96 * slow[1] + 0.3 * w;
            slow[2] = 0.6 * slow[2] + 0.5 * w;
            let hum = 0.5 * (2.0 * PI * 60.0 * i as f64 / s.rate as f64).sin();
            *v += s.noise * (slow.iter().sum::<f64>() + hum);
        }
        out
    }

    fn analysis(sides: &[Vec<f64>; 2], fs: u32) -> crate::room_correction::RoomCorrection {
        let of = |side, x: &Vec<f64>| Measurement { side, data: MeasurementData::Impulse { fs, samples: x.clone() } };
        let a = analyze_room(&[of(Side::Left, &sides[0]), of(Side::Right, &sides[1])], &[], 0.0);
        a.correction.unwrap_or_else(|| panic!("{:?}", a.problems))
    }

    /// Largest difference of the response between 30 and 1000 Hz, and of the corrections.
    fn compare(truth: &[Vec<f64>; 2], truth_rate: u32, got: &[Vec<f64>; 2]) -> (f64, f64) {
        let (a, b) = (analysis(truth, truth_rate), analysis(got, MEASURE_RATE));
        let mut worst = (0.0f64, 0.0f64);
        for (a, b, freqs) in [(&a.left, &b.left, &a.freqs), (&a.right, &b.right, &a.freqs)] {
            for i in (0..freqs.len()).filter(|i| freqs[*i] > 30.0) {
                worst.0 = worst.0.max((a.before[i] - b.before[i]).abs());
                worst.1 = worst.1.max(((a.after[i] - a.before[i]) - (b.after[i] - b.before[i])).abs());
            }
        }
        worst
    }

    fn codes(r: &RoomRecording) -> Vec<&'static str> {
        r.problems.iter().map(|p| p.code).collect()
    }

    #[test]
    fn finds_the_room_again() {
        let rooms = rooms();
        let signal = sweep_signal(MEASURE_RATE, 6);
        for s in [
            USUAL,
            Setup { rate: 44_100, drift_ppm: -120.0, delay: 0.7, ..USUAL },
            Setup { rate: 96_000, drift_ppm: 300.0, noise: 0.0, ..USUAL },
        ] {
            let rec = record(&signal, &rooms, &s);
            let r = read_sweep(&[rec], s.rate, 0);
            assert_eq!(codes(&r), Vec::<&str>::new(), "{}", s.rate);
            assert!((r.drift_ppm - s.drift_ppm).abs() < 1.0, "{} {}", r.drift_ppm, s.drift_ppm);
            let got = r.impulses.unwrap();
            let (level, cut) = compare(&rooms, MEASURE_RATE, &got);
            assert!(level < 0.3 && cut < 0.3, "{}: {level} dB, correction {cut} dB", s.rate);
            // The right speaker is 0.7 ms further away, and both keep their level.
            let late = main_impulse(&got[1]) as f64 - main_impulse(&got[0]) as f64;
            assert!((late - 33.0).abs() <= 1.0, "{late}");
            let data = |x: &Vec<f64>| MeasurementData::Impulse { fs: MEASURE_RATE, samples: x.clone() };
            let balance = |x: &[Vec<f64>; 2]| raw_level(&data(&x[0])) - raw_level(&data(&x[1]));
            assert!((balance(&got) - balance(&rooms)).abs() < 0.1);
        }
    }

    /// Set ROO_TEST_REW to a folder with the REW exports L1.wav and R1.wav (mono, 32-bit float, 48 kHz).
    #[test]
    fn agrees_with_rew() {
        let Ok(dir) = std::env::var("ROO_TEST_REW") else { return };
        let read = |name: &str| -> Vec<f64> {
            let bytes = std::fs::read(std::path::Path::new(&dir).join(name)).unwrap();
            bytes[44..].chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()) as f64).collect()
        };
        let full = [read("L1.wav"), read("R1.wav")];
        let start = full.iter().map(|x| main_impulse(x)).min().unwrap() - 480;
        // Without the noise at the end of the files, which the comparison would count as room.
        let rooms = full.clone().map(|x| x[start..start + 48_000].to_vec());
        for noise in [0.0, 3e-5, 1e-4] {
            let gain = 0.3 / rooms.iter().flatten().fold(0.0f64, |m, v| m.max(v.abs()));
            let s = Setup { noise, gain, ..USUAL };
            let r = read_sweep(&[record(&sweep_signal(MEASURE_RATE, 6), &rooms, &s)], 48_000, 0);
            let l = read_level(&[record_level(&rooms, &s)], 48_000, 1.5);
            println!("noise {noise}: {:?} drift {:.2} level {l:?}", r.problems, r.drift_ppm);
            if let Some(got) = r.impulses {
                println!("  response and correction differ by {:?} dB", compare(&full, 48_000, &got));
            }
        }
    }

    fn record_level(rooms: &[Vec<f64>; 2], s: &Setup) -> Vec<f64> {
        record(&level_signal(MEASURE_RATE), rooms, s)
    }

    #[test]
    fn level_test_predicts_the_measurement() {
        let rooms = rooms();
        for noise in [2e-5, 1e-4, 4e-4] {
            let s = Setup { noise, rate: 44_100, ..USUAL };
            let rec = record_level(&rooms, &s);
            let l = read_level(&[rec.clone()], s.rate, 1.5);
            assert!(l.heard_left && l.heard_right && !l.loud, "{l:?}");
            assert_eq!(l.step, Some(LEVEL_STEPS - 1));
            // Louder steps come later, and none is taken before it is complete.
            let first = (s.delay + LEVEL_START) * s.rate as f64;
            let after = |n: f64| read_level(&[rec[..(first + (n * LEVEL_PERIOD) * s.rate as f64) as usize].to_vec()], s.rate, 1.5);
            assert_eq!(after(6.7).step, Some(5), "{noise}");
            assert_eq!(after(7.7).step, Some(6), "{noise}");

            let r = read_sweep(&[record(&sweep_signal(MEASURE_RATE, 8), &rooms, &s)], s.rate, 0);
            let margin = |x: &Vec<f64>| signal_to_noise(MEASURE_RATE, x).unwrap();
            let snr = r.impulses.map(|i| margin(&i[0]).min(margin(&i[1])));
            println!("{noise}: expected {:?}, measured {snr:?} {:?}", l.snr, r.problems);
            if let Some(snr) = snr {
                assert!((snr - l.snr.unwrap()).abs() < 5.0);
            }
        }
    }

    #[test]
    fn level_test_reports_what_is_wrong() {
        let rooms = rooms();
        let read = |rec: Vec<f64>| read_level(&[rec], 48_000, 1.5);
        let nothing = vec![vec![0.0; 100], vec![0.0; 100]].try_into().unwrap();
        assert_eq!(read(record_level(&nothing, &USUAL)), LevelReading::default());
        let l = read(record_level(&[rooms[0].clone(), vec![0.0; 100]], &USUAL));
        assert!(l.heard_left && !l.heard_right && l.step.is_none(), "{l:?}");
        let l = read(record_level(&[vec![0.0; 100], rooms[1].clone()], &USUAL));
        assert!(!l.heard_left && l.heard_right && l.step.is_none(), "{l:?}");
        // A sensitive microphone gets a quieter step.
        let l = read(record_level(&rooms, &Setup { gain: 12.0, ..USUAL }));
        assert!(l.loud && l.step.is_some_and(|s| s < LEVEL_STEPS - 1), "{l:?}");
        // The second input has the microphone.
        let rec = record_level(&rooms, &USUAL);
        let quiet = record_level(&nothing, &USUAL);
        let quiet = quiet.iter().cycle().take(rec.len()).copied().collect();
        assert_eq!(read_level(&[quiet, rec], 48_000, 1.5).step, Some(LEVEL_STEPS - 1));
    }

    #[test]
    fn sweep_reports_what_is_wrong() {
        let rooms = rooms();
        let signal = sweep_signal(MEASURE_RATE, 6);
        let rec = record(&signal, &rooms, &USUAL);
        let read = |rec: Vec<f64>| read_sweep(&[rec], 48_000, 0);
        let of = |l: &Vec<f64>, r: &Vec<f64>, s: &Setup| read(record(&signal, &[l.clone(), r.clone()], s));
        let dead = vec![0.0; 100];

        let secs = |s: f64| ((USUAL.delay + s) * 48_000.0) as usize;
        assert_eq!(heard_start(&[rec[..secs(1.4)].to_vec()], 48_000), None);
        for so_far in [2.0, 20.0] {
            let at = heard_start(&[rec[..secs(so_far)].to_vec()], 48_000).unwrap();
            assert!((at - USUAL.delay - FIRST_MARKER).abs() < 0.02, "{at}");
        }
        assert_eq!(codes(&read(rec[..secs(LAST_NEEDED)].to_vec())), Vec::<&str>::new());
        assert_eq!([2.0, 7.0, 14.0, 20.0, 27.0].map(side_at), [None, Some(Side::Left), None, Some(Side::Right), None]);

        assert_eq!(codes(&of(&dead, &dead, &USUAL)), ["noSignal"]);
        assert_eq!(codes(&read(vec![0.0; 48_000 * 30])), ["noSignal"]);
        assert_eq!(codes(&read(Vec::new())), ["noSignal"]);
        assert_eq!(codes(&read(rec[..secs(20.0)].to_vec())), ["noSignal"]);
        assert_eq!(codes(&of(&dead, &rooms[1], &USUAL)), ["silentLeft"]);
        assert_eq!(codes(&of(&rooms[0], &dead, &USUAL)), ["silentRight"]);
        assert_eq!(codes(&of(&rooms[0], &rooms[0], &USUAL)), ["sameSides"]);
        let inverted = rooms[1].iter().map(|v| -v).collect();
        assert_eq!(codes(&of(&rooms[0], &inverted, &USUAL)), ["polarity"]);
        assert_eq!(codes(&of(&rooms[0], &rooms[1], &Setup { noise: 4e-2, ..USUAL })), ["noise"]);
        assert_eq!(codes(&read(rec.iter().map(|v| (v * 40.0).clamp(-1.0, 1.0)).collect())), ["micClipped"]);
        assert_eq!(codes(&read_sweep(&[rec.clone()], 48_000, 1)), ["interrupted"]);
        // 2 ms are lost, first in one half and then in the other.
        for at in [8.0, 20.0] {
            let mut lost = rec.clone();
            lost.drain(secs(at)..secs(at) + 96);
            assert_eq!(codes(&read(lost)), ["interrupted"]);
        }
    }

    /// Nothing in the signals is louder than the step says, and the files hold what was asked for.
    #[test]
    fn signals_and_files() {
        for step in [0, LEVEL_STEPS - 1] {
            let limit = 10f64.powf(step_level_db(step) / 20.0) + 1e-9;
            assert!(sweep_signal(MEASURE_RATE, step).iter().flatten().all(|v| v.abs() <= limit));
        }
        let loudest = 10f64.powf(LEVEL_LOUDEST_DB / 20.0) + 1e-9;
        assert!(level_signal(MEASURE_RATE).iter().flatten().all(|v| v.abs() <= loudest));
        for bits in [24u16, 32] {
            let wav = signal_wav(&[vec![0.5, -0.5], vec![0.25, 0.0]], 48_000, bits);
            let bytes = bits as usize / 8;
            assert_eq!(wav.len(), 44 + 4 * bytes);
            let sample = |i: usize| {
                let mut b = [0u8; 4];
                b[4 - bytes..].copy_from_slice(&wav[44 + i * bytes..44 + (i + 1) * bytes]);
                i32::from_le_bytes(b) as f64 / 2_147_483_648.0
            };
            for (i, v) in [0.5, 0.25, -0.5, 0.0].iter().enumerate() {
                assert!((sample(i) - v).abs() < 1e-6);
            }
        }
    }
}
