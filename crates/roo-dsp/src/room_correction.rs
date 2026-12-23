//! Low-frequency room correction designed from measurements (REW impulse responses or response text).
//!
//! Only peaks are cut, below about 300 Hz, each side on its own. Dips and the roll-off of the
//! speaker are left alone, so nothing is ever boosted. The result is a minimum-phase stereo impulse
//! response for the convolution stage, with unity gain above the corrected range on both sides.

use crate::peq::{biquad_coeffs, BiquadCoeffs, BiquadType};
use rustfft::{num_complex::Complex64, FftPlanner};
use serde::{Deserialize, Serialize};

/// Rate of the generated response: keeps hi-res content, the engine converts to the track's rate.
pub const CORRECTION_RATE: u32 = 192_000;
const CORRECTION_SECS: f64 = 0.8;

const GRID_LOW: f64 = 20.0;
const GRID_HIGH: f64 = 1000.0;
const GRID_PER_OCTAVE: f64 = 48.0;
const SMOOTHING_OCTAVES: f64 = 1.0 / 6.0;
/// The level of this range is 0 dB.
const REFERENCE: (f64, f64) = (250.0, 1000.0);

const FULL_BELOW: f64 = 200.0;
const NONE_ABOVE: f64 = 300.0;
const LOWEST: f64 = 25.0;
/// Peaks that stand less than this above the target stay as they are.
const MIN_EXCESS_DB: f64 = 1.5;
const MAX_CUT_DB: f64 = 12.0;
const MAX_BANDS: usize = 8;
/// Wider filters would reach the midrange, narrower ones ring longer than the peaks they cut.
const FLAT_Q: (f64, f64) = (2.5, 5.0);
const DECAY_Q: (f64, f64) = (2.5, 12.0);
/// How far below the target the fast-decay end may push the response.
const DECAY_UNDERSHOOT_DB: f64 = 3.0;

const PRE_SECS: f64 = 0.05;
const POST_SECS: f64 = 1.0;
const MIN_POST_SECS: f64 = 0.3;
const LATE_SECS: f64 = 0.15;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
}

#[derive(Debug, Clone)]
pub enum MeasurementData {
    Impulse { fs: u32, samples: Vec<f64> },
    /// Frequency in Hz and level in dB, ascending.
    Response(Vec<(f64, f64)>),
}

#[derive(Debug, Clone)]
pub struct Measurement {
    pub side: Side,
    pub data: MeasurementData,
}

/// Something the user should know about a file. The window holds the wording for each `code`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Problem {
    pub code: &'static str,
    /// The file cannot be used.
    pub fatal: bool,
    /// Index into the measurements, `None` when it concerns all of them.
    pub index: Option<usize>,
    pub value: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CorrectionBand {
    pub freq: f64,
    pub gain_db: f64,
    pub q: f64,
    /// Decay time (T60, seconds) around this frequency. `None` when the files cannot tell.
    pub decay_before: Option<f64>,
    pub decay_after: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChannelCorrection {
    pub before: Vec<f64>,
    pub after: Vec<f64>,
    pub bands: Vec<CorrectionBand>,
    /// Number of averaged measurements
    pub positions: usize,
    #[serde(skip)]
    adjustable: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomCorrection {
    pub freqs: Vec<f64>,
    pub left: ChannelCorrection,
    pub right: ChannelCorrection,
    /// Every file is an impulse response, so that the decay is known.
    pub has_decay: bool,
    /// The files hold a resonance that `decay` can damp.
    pub adjustable: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RoomAnalysis {
    pub problems: Vec<Problem>,
    /// `None` when the files are not sufficient, see `problems`.
    pub correction: Option<RoomCorrection>,
}

/// Rows of numbers from a REW response export or a microphone calibration file. Other lines are skipped.
pub fn parse_response_text(text: &str) -> Vec<(f64, f64)> {
    let mut rows: Vec<(f64, f64)> = text
        .lines()
        .filter_map(|line| {
            let mut cells: Vec<String> = line
                .split(|c: char| c.is_whitespace() || c == ';')
                .map(|c| c.trim_end_matches(',').to_string())
                .filter(|c| !c.is_empty())
                .collect();
            if cells.len() == 1 {
                cells = cells[0].split(',').map(str::to_string).collect();
            }
            let number = |c: &String| c.replace(',', ".").parse::<f64>().ok().filter(|v| v.is_finite());
            let (f, level) = (number(cells.first()?)?, number(cells.get(1)?)?);
            (f > 0.0).then_some((f, level))
        })
        .collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.dedup_by(|a, b| a.0 == b.0);
    rows
}

/// Level at `f`, linear over log frequency and constant past the ends.
pub(crate) fn level_at(rows: &[(f64, f64)], f: f64) -> f64 {
    let i = rows.partition_point(|r| r.0 < f);
    match (i.checked_sub(1).map(|j| rows[j]), rows.get(i)) {
        (Some(a), Some(b)) => a.1 + (b.1 - a.1) * (f / a.0).ln() / (b.0 / a.0).ln(),
        (Some(a), None) => a.1,
        (None, Some(b)) => b.1,
        (None, None) => 0.0,
    }
}

pub(crate) fn db(power: f64) -> f64 {
    10.0 * power.max(1e-30).log10()
}

fn grid() -> Vec<f64> {
    let n = ((GRID_HIGH / GRID_LOW).log2() * GRID_PER_OCTAVE).round() as usize;
    (0..=n).map(|i| GRID_LOW * (GRID_HIGH / GRID_LOW).powf(i as f64 / n as f64)).collect()
}

/// A little more level in the bass than in the midrange, as rooms and recordings expect.
fn target_db(f: f64) -> f64 {
    const BASS_DB: f64 = 2.0;
    const BASS_BELOW: f64 = 80.0;
    BASS_DB * (1.0 - (f / BASS_BELOW).ln() / (NONE_ABOVE / BASS_BELOW).ln()).clamp(0.0, 1.0)
}

/// 1 where peaks are corrected in full, 0 where nothing is.
fn range_weight(f: f64) -> f64 {
    if f < LOWEST {
        0.0
    } else {
        ((NONE_ABOVE / f).ln() / (NONE_ABOVE / FULL_BELOW).ln()).clamp(0.0, 1.0)
    }
}

/// The part of an impulse response that holds the room, ready for analysis.
struct RoomImpulse {
    /// Spectrum up to about 1 kHz with the microphone calibration applied, relative to the reference level
    bins: Vec<Complex64>,
    df: f64,
}

impl RoomImpulse {
    fn new(fs: u32, samples: &[f64], cal: &[(f64, f64)]) -> Self {
        let fs = fs as f64;
        let peak = main_impulse(samples);
        let start = peak.saturating_sub((PRE_SECS * fs) as usize);
        let end = samples.len().min(peak + (POST_SECS * fs) as usize);
        let mut x: Vec<Complex64> = samples[start..end].iter().map(|v| Complex64::new(*v, 0.0)).collect();
        let fade = (end - peak) / 4;
        let len = x.len();
        for i in 0..fade {
            x[len - fade + i] *= 0.5 + 0.5 * (std::f64::consts::PI * i as f64 / fade as f64).cos();
        }
        // Time zero is the main impulse, so that `band_energy` starts there.
        let n = ((2.0 * fs) as usize).max(2 * len).next_power_of_two();
        x.resize(n, Complex64::new(0.0, 0.0));
        x.rotate_left(peak - start);
        FftPlanner::new().plan_fft_forward(n).process(&mut x);
        let df = fs / n as f64;
        x.truncate(((GRID_HIGH * 1.2 / df) as usize + 2).min(n / 2));
        for (i, c) in x.iter_mut().enumerate() {
            *c *= 10f64.powf(-level_at(cal, i as f64 * df) / 20.0);
        }
        let mut out = Self { bins: x, df };
        let gain = 10f64.powf(-reference_level(&out.levels()) / 20.0);
        out.bins.iter_mut().for_each(|c| *c *= gain);
        out
    }

    /// Smoothed level on the grid.
    fn levels(&self) -> Vec<f64> {
        let mut sum = vec![0.0];
        for c in &self.bins {
            sum.push(sum[sum.len() - 1] + c.norm_sqr());
        }
        let half = 2f64.powf(SMOOTHING_OCTAVES / 2.0);
        grid()
            .iter()
            .map(|f| {
                let a = (f / half / self.df).round() as usize;
                let b = ((f * half / self.df).round() as usize).min(self.bins.len() - 1);
                db((sum[b + 1] - sum[a]) / (b + 1 - a) as f64)
            })
            .collect()
    }

    /// Energy over time in a band around `f0` from the main impulse on, after `filter`.
    /// Returns the energies and their time step.
    fn band_energy(&self, f0: f64, filter: &Filter) -> (Vec<f64>, f64) {
        let width = f0 * 0.116;
        let n = self.bins.len().next_power_of_two();
        let mut y = vec![Complex64::new(0.0, 0.0); n];
        let from = ((f0 - 4.0 * width) / self.df).max(1.0) as usize;
        let to = (((f0 + 4.0 * width) / self.df) as usize).min(self.bins.len() - 1);
        for i in from..=to {
            let f = i as f64 * self.df;
            y[i] = self.bins[i] * filter.at(f) * (-0.5 * ((f - f0) / width).powi(2)).exp();
        }
        FftPlanner::new().plan_fft_inverse(n).process(&mut y);
        let step = 1.0 / (n as f64 * self.df);
        let keep = ((POST_SECS / step) as usize).min(n);
        (y[..keep].iter().map(|c| c.norm_sqr() * step).collect(), step)
    }
}

pub(crate) fn main_impulse(samples: &[f64]) -> usize {
    samples
        .iter()
        .enumerate()
        .fold((0, 0.0f64), |best, (i, v)| if v.abs() > best.1 { (i, v.abs()) } else { best })
        .0
}

fn reference_level(levels: &[f64]) -> f64 {
    let (sum, n) = grid()
        .iter()
        .zip(levels)
        .filter(|(f, _)| **f >= REFERENCE.0 && **f <= REFERENCE.1)
        .fold((0.0, 0), |(s, n), (_, l)| (s + l, n + 1));
    sum / n as f64
}

/// Peaking bands in series.
struct Filter {
    rate: f64,
    sections: Vec<BiquadCoeffs>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Band {
    pub(crate) f0: f64,
    pub(crate) gain_db: f64,
    pub(crate) q: f64,
}

impl Filter {
    fn new(bands: &[Band]) -> Self {
        Self::at_rate(bands, CORRECTION_RATE)
    }

    fn at_rate(bands: &[Band], rate: u32) -> Self {
        let rate = rate as f64;
        let sections = bands
            .iter()
            .filter(|b| b.gain_db < 0.0)
            .filter_map(|b| biquad_coeffs(BiquadType::Peaking, rate, b.f0, b.gain_db, b.q))
            .collect();
        Self { rate, sections }
    }

    fn at(&self, f: f64) -> Complex64 {
        let z = Complex64::from_polar(1.0, -2.0 * std::f64::consts::PI * f / self.rate);
        self.sections.iter().fold(Complex64::new(1.0, 0.0), |h, c| {
            h * (c.b0 + z * (c.b1 + z * c.b2)) / (1.0 + z * (c.a1 + z * c.a2))
        })
    }

    fn levels(&self, freqs: &[f64]) -> Vec<f64> {
        freqs.iter().map(|f| db(self.at(*f).norm_sqr())).collect()
    }

    fn impulse(&self) -> Vec<f64> {
        let mut x = vec![0.0; (self.rate * CORRECTION_SECS) as usize];
        x[0] = 1.0;
        for c in &self.sections {
            let (mut s1, mut s2) = (0.0, 0.0);
            for v in &mut x {
                let y = c.b0 * *v + s1;
                s1 = c.b1 * *v - c.a1 * y + s2;
                s2 = c.b2 * *v - c.a2 * y;
                *v = y;
            }
        }
        x
    }
}

/// Lower `cost` by moving one parameter of one band at a time, with ever smaller steps.
pub(crate) fn refine(bands: &mut [Band], limits: &[[(f64, f64); 3]], cost: impl Fn(&[Band]) -> f64) {
    let mut best = cost(bands);
    let mut size = 1.0;
    while size > 0.05 {
        let mut improved = false;
        for i in 0..bands.len() {
            for param in 0..3 {
                for sign in [-1.0, 1.0] {
                    let old = bands[i];
                    let b = &mut bands[i];
                    match param {
                        0 => b.f0 *= 1.0 + sign * 0.04 * size,
                        1 => b.gain_db += sign * 2.0 * size,
                        _ => b.q *= (sign * 0.5 * size).exp(),
                    }
                    b.f0 = b.f0.clamp(limits[i][0].0, limits[i][0].1);
                    b.gain_db = b.gain_db.clamp(limits[i][1].0, limits[i][1].1);
                    b.q = b.q.clamp(limits[i][2].0, limits[i][2].1);
                    let c = cost(bands);
                    if c < best - 1e-9 {
                        best = c;
                        improved = true;
                    } else {
                        bands[i] = old;
                    }
                }
            }
        }
        if !improved {
            size *= 0.5;
        }
    }
}

fn limits_around(b: &Band, q: (f64, f64)) -> [(f64, f64); 3] {
    [(b.f0 * 0.94, b.f0 * 1.06), (-MAX_CUT_DB, 0.0), q]
}

struct Designer<'a> {
    freqs: Vec<f64>,
    before: Vec<f64>,
    target: Vec<f64>,
    weight: Vec<f64>,
    impulses: &'a [RoomImpulse],
}

impl<'a> Designer<'a> {
    fn new(before: Vec<f64>, impulses: &'a [RoomImpulse]) -> Self {
        let freqs = grid();
        Self {
            target: freqs.iter().map(|f| target_db(*f)).collect(),
            weight: freqs.iter().map(|f| range_weight(*f)).collect(),
            freqs,
            before,
            impulses,
        }
    }

    /// How far the filtered response stands above the target, less near the ends of the range.
    fn excess(&self, bands: &[Band]) -> Vec<f64> {
        let cut = Filter::new(bands).levels(&self.freqs);
        (0..self.freqs.len()).map(|i| (self.before[i] + cut[i] - self.target[i]) * self.weight[i]).collect()
    }

    /// Error of the response: peaks that remain, and cuts where there was nothing to cut.
    fn flat_cost(&self, bands: &[Band]) -> f64 {
        let cut = Filter::new(bands).levels(&self.freqs);
        let sum: f64 = (0..self.freqs.len())
            .map(|i| {
                let over = self.before[i] + cut[i] - self.target[i];
                if over > 0.0 {
                    self.weight[i] * over * over
                } else {
                    0.25 * over.max(cut[i]).powi(2)
                }
            })
            .sum();
        sum / GRID_PER_OCTAVE
    }

    /// Highest local maximum of `excess` away from the existing bands.
    fn next_peak(&self, excess: &[f64], bands: &[Band]) -> Option<usize> {
        (1..excess.len() - 1)
            .filter(|&i| self.weight[i] > 0.0 && excess[i] >= excess[i - 1] && excess[i] >= excess[i + 1])
            .filter(|&i| bands.iter().all(|b| (self.freqs[i] / b.f0).log2().abs() > 0.15))
            .max_by(|&a, &b| excess[a].total_cmp(&excess[b]))
    }

    /// A band shaped like the peak at grid point `i`.
    fn band_for(&self, excess: &[f64], i: usize) -> Band {
        let half = excess[i] / 2.0;
        let lo = (0..i).rev().find(|&j| excess[j] < half).unwrap_or(0);
        let hi = (i..excess.len()).find(|&j| excess[j] < half).unwrap_or(excess.len() - 1);
        let q = self.freqs[i] / (self.freqs[hi] - self.freqs[lo]);
        Band { f0: self.freqs[i], gain_db: -excess[i].min(MAX_CUT_DB), q: q.clamp(FLAT_Q.0, FLAT_Q.1) }
    }

    fn flat(&self) -> Vec<Band> {
        let mut bands: Vec<Band> = Vec::new();
        while bands.len() < MAX_BANDS {
            let excess = self.excess(&bands);
            let Some(i) = self.next_peak(&excess, &bands).filter(|&i| excess[i] >= MIN_EXCESS_DB) else {
                break;
            };
            bands.push(self.band_for(&excess, i));
            let limits: Vec<_> = bands.iter().map(|b| limits_around(b, FLAT_Q)).collect();
            refine(&mut bands, &limits, |b| self.flat_cost(b));
        }
        bands.retain(|b| b.gain_db <= -1.0);
        bands
    }

    /// Energy later than `LATE_SECS` around `f0`, in dB, averaged over the positions.
    fn late_level(&self, f0: f64, filter: &Filter) -> f64 {
        let sum: f64 = self
            .impulses
            .iter()
            .map(|r| {
                let (energy, step) = r.band_energy(f0, filter);
                energy.iter().skip((LATE_SECS / step) as usize).sum::<f64>()
            })
            .sum();
        db(sum / self.impulses.len() as f64)
    }

    /// Bands at both ends of the control, in the same order: flattest response and fastest decay.
    fn ends(&self) -> (Vec<Band>, Vec<Band>) {
        let mut flat = self.flat();
        if self.impulses.is_empty() {
            return (flat.clone(), flat);
        }
        // Resonances that reach the target without passing it matter only for the decay.
        let excess = self.excess(&flat);
        while flat.len() < MAX_BANDS {
            let Some(i) = self.next_peak(&excess, &flat).filter(|&i| excess[i] >= 0.0) else {
                break;
            };
            flat.push(Band { gain_db: 0.0, ..self.band_for(&excess, i) });
        }

        let mut fast = flat.clone();
        for i in 0..fast.len() {
            let centre = fast[i].f0;
            let mut limits = [limits_around(&fast[i], DECAY_Q)];
            limits[0][1].1 = -0.1;
            let others: Vec<Band> = fast.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, b)| *b).collect();
            let with = |b: &[Band]| [others.as_slice(), b].concat();
            let cost = |b: &[Band]| {
                let all = with(b);
                let filter = Filter::new(&all);
                let cut = filter.levels(&self.freqs);
                let undershoot = (0..cut.len())
                    .map(|k| (self.target[k] - DECAY_UNDERSHOOT_DB - self.before[k] - cut[k]).min(-cut[k]))
                    .zip(&self.freqs)
                    .filter(|(_, f)| (*f / centre).log2().abs() < 0.5)
                    .fold(0.0f64, |m, (u, _)| m.max(u));
                let used = (cut.iter().map(|c| c * c).sum::<f64>() / GRID_PER_OCTAVE).sqrt();
                self.late_level(centre, &filter) + 4.0 * undershoot + used
            };
            // Resonances are narrower than the peaks they leave in a smoothed response.
            let mut found: Option<(f64, Band)> = None;
            for q in [3.0, 6.0, 11.0] {
                let mut b = [Band { gain_db: fast[i].gain_db.min(-3.0), q, ..fast[i] }];
                refine(&mut b, &limits, cost);
                let c = cost(&b);
                if found.is_none_or(|(best, _)| c < best) {
                    found = Some((c, b[0]));
                }
            }
            let Some((_, band)) = found else { continue };
            // A peak that is no single resonance does not decay faster, however much is cut.
            let decays = |b: &[Band]| self.decay_time(centre, &Filter::new(b));
            if let (Some(before), Some(after)) = (decays(&fast), decays(&with(&[band]))) {
                if after < 0.85 * before {
                    fast[i] = band;
                }
            }
        }
        (flat, fast)
    }

    /// T60 in a band around `f0` from the -5 to -20 dB part of the decay.
    fn decay_time(&self, f0: f64, filter: &Filter) -> Option<f64> {
        let mut total: Vec<f64> = Vec::new();
        let mut step = 0.0;
        for r in self.impulses {
            let (energy, s) = r.band_energy(f0, filter);
            if total.is_empty() {
                (total, step) = (energy, s);
            } else {
                // Files of other rates have another time step.
                for (i, t) in total.iter_mut().enumerate() {
                    *t += energy.get((i as f64 * step / s) as usize).copied().unwrap_or(0.0);
                }
            }
        }
        let mut rest = 0.0;
        total.iter_mut().rev().for_each(|e| {
            rest += *e;
            *e = rest;
        });
        let at = |drop: f64| total.iter().position(|e| db(*e / rest) < drop);
        let (from, to) = (at(-5.0)?, at(-20.0)?);
        // Past this point the window fades the response out.
        (to as f64 * step < 0.7 * POST_SECS).then(|| 4.0 * (to - from) as f64 * step)
    }

    fn design(&self, decay: f64, positions: usize) -> ChannelCorrection {
        let (flat, fast) = self.ends();
        let t = decay.clamp(0.0, 1.0);
        let mut bands: Vec<Band> = flat
            .iter()
            .zip(&fast)
            .map(|(a, b)| Band {
                f0: a.f0 * (b.f0 / a.f0).powf(t),
                gain_db: a.gain_db + (b.gain_db - a.gain_db) * t,
                q: a.q * (b.q / a.q).powf(t),
            })
            .filter(|b| b.gain_db <= -0.5)
            .collect();
        bands.sort_by(|a, b| a.f0.total_cmp(&b.f0));
        let filter = Filter::new(&bands);
        let cut = filter.levels(&self.freqs);
        ChannelCorrection {
            after: self.before.iter().zip(&cut).map(|(b, c)| b + c).collect(),
            before: self.before.clone(),
            bands: bands
                .iter()
                .map(|b| CorrectionBand {
                    freq: b.f0,
                    gain_db: b.gain_db,
                    q: b.q,
                    decay_before: self.decay_time(b.f0, &Filter::new(&[])),
                    decay_after: self.decay_time(b.f0, &filter),
                })
                .collect(),
            positions,
            adjustable: flat.iter().zip(&fast).any(|(a, b)| a.gain_db != b.gain_db || a.q != b.q),
        }
    }
}

/// Smoothed level of a response export on the grid, 0 dB at the reference.
fn response_levels(rows: &[(f64, f64)]) -> Vec<f64> {
    const STEPS: i32 = 8;
    let mut levels: Vec<f64> = grid()
        .iter()
        .map(|f| {
            let sum: f64 = (-STEPS..=STEPS)
                .map(|k| 10f64.powf(level_at(rows, f * 2f64.powf(SMOOTHING_OCTAVES / 2.0 * k as f64 / STEPS as f64)) / 10.0))
                .sum();
            db(sum / (2 * STEPS + 1) as f64)
        })
        .collect();
    let reference = reference_level(&levels);
    levels.iter_mut().for_each(|l| *l -= reference);
    levels
}

/// Lowest signal-to-noise ratio of the third octaves from 40 to 300 Hz. The noise comes from the end of the file.
pub(crate) fn signal_to_noise(fs: u32, samples: &[f64]) -> Option<f64> {
    let rate = fs as f64;
    let peak = main_impulse(samples);
    let after = &samples[peak..];
    let tail = &after[after.len().max((0.8 * rate) as usize) * 4 / 5..];
    // Some programs end the file with silence, which says nothing about the noise.
    if (tail.len() as f64) < 0.15 * rate || tail.iter().filter(|v| **v == 0.0).count() * 4 > tail.len() {
        return None;
    }
    let bands = |x: &[f64]| -> Vec<f64> {
        let n = x.len().max(rate as usize).next_power_of_two();
        let mut y: Vec<Complex64> = x.iter().map(|v| Complex64::new(*v, 0.0)).collect();
        // Hann, so that the edges and content below the band do not leak into it.
        let len = y.len() as f64;
        y.iter_mut().enumerate().for_each(|(i, c)| *c *= 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / len).cos());
        y.resize(n, Complex64::new(0.0, 0.0));
        FftPlanner::new().plan_fft_forward(n).process(&mut y);
        (0..9)
            .map(|k| {
                let f = 45.0 * 2f64.powf(k as f64 / 3.0);
                let bin = |f: f64| (f * n as f64 / rate).round() as usize;
                y[bin(f * 0.89)..=bin(f * 1.12)].iter().map(|c| c.norm_sqr()).sum::<f64>()
            })
            .collect()
    };
    // The impulse sits in the middle of the window.
    let half = (0.4 * rate) as usize;
    let mut signal = vec![0.0; 2 * half];
    for (i, s) in signal.iter_mut().enumerate() {
        *s = (peak + i).checked_sub(half).and_then(|j| samples.get(j)).copied().unwrap_or(0.0);
    }
    let scale = signal.len() as f64 / tail.len() as f64;
    bands(&signal)
        .iter()
        .zip(bands(tail))
        .map(|(s, n)| db(s / (n * scale).max(1e-300)))
        .min_by(f64::total_cmp)
}

pub(crate) fn check(m: &MeasurementData, index: usize, problems: &mut Vec<Problem>) {
    let mut report = |code, fatal, value| problems.push(Problem { code, fatal, index: Some(index), value });
    let (fs, x) = match m {
        MeasurementData::Response(rows) => {
            let covers = |lo: f64, hi: f64| rows.first().is_some_and(|r| r.0 <= lo) && rows.last().is_some_and(|r| r.0 >= hi);
            if rows.len() < 50 {
                report("notResponse", true, None);
            } else if !covers(40.0, REFERENCE.1) {
                report("range", true, None);
            }
            return;
        }
        MeasurementData::Impulse { fs, samples } => (*fs, samples),
    };
    let peak = main_impulse(x);
    let level = x.get(peak).map_or(0.0, |v| v.abs());
    if fs < 4000 || level < 1e-9 || x.iter().any(|v| !v.is_finite()) {
        report("silent", true, None);
        return;
    }
    let post = (x.len() - peak) as f64 / fs as f64;
    // An impulse response holds its energy in one place, a recording of music or of the sweep does not.
    let energy = |x: &[f64]| x.iter().map(|v| v * v).sum::<f64>();
    let near = |secs: f64| (secs * fs as f64) as usize;
    let main = energy(&x[peak.saturating_sub(near(0.02))..x.len().min(peak + near(0.3))]);
    if main < 0.4 * energy(x) || (x.len() > near(20.0) && post < MIN_POST_SECS) {
        report("notImpulse", true, None);
        return;
    }
    if post < MIN_POST_SECS {
        report("short", true, Some(post));
        return;
    }
    if post < 0.6 {
        report("shortish", false, Some(post));
    }
    if level >= 0.99 && x.windows(3).any(|w| w.iter().all(|v| v.abs() >= level * 0.9999 && v.signum() == w[0].signum())) {
        report("clipped", false, None);
    }
    if let Some(snr) = signal_to_noise(fs, x) {
        if snr < 10.0 {
            report("noise", true, Some(snr));
        } else if snr < 20.0 {
            report("noisy", false, Some(snr));
        }
    }
}

/// Level of the reference range as stored in the file.
pub(crate) fn raw_level(m: &MeasurementData) -> f64 {
    match m {
        MeasurementData::Response(rows) => {
            reference_level(&grid().iter().map(|f| level_at(rows, *f)).collect::<Vec<_>>())
        }
        MeasurementData::Impulse { fs, samples } => {
            let peak = main_impulse(samples);
            let end = samples.len().min(peak + *fs as usize);
            let n = (2 * *fs as usize).next_power_of_two();
            let mut x: Vec<Complex64> = samples[peak.saturating_sub(*fs as usize / 20)..end]
                .iter()
                .map(|v| Complex64::new(*v, 0.0))
                .collect();
            x.resize(n, Complex64::new(0.0, 0.0));
            FftPlanner::new().plan_fft_forward(n).process(&mut x);
            let bin = |f: f64| (f * n as f64 / *fs as f64) as usize;
            db(x[bin(REFERENCE.0)..bin(REFERENCE.1)].iter().map(|c| c.norm_sqr()).sum::<f64>())
        }
    }
}

fn compare(measurements: &[Measurement], problems: &mut Vec<Problem>) {
    let mut report = |code, value| problems.push(Problem { code, fatal: false, index: None, value });
    let same = |a: &MeasurementData, b: &MeasurementData| match (a, b) {
        (MeasurementData::Impulse { samples: a, .. }, MeasurementData::Impulse { samples: b, .. }) => a == b,
        (MeasurementData::Response(a), MeasurementData::Response(b)) => a == b,
        _ => false,
    };
    if (1..measurements.len()).any(|i| measurements[..i].iter().any(|m| same(&m.data, &measurements[i].data))) {
        report("duplicate", None);
    }
    let shapes: Vec<_> = measurements
        .iter()
        .map(|m| match &m.data {
            MeasurementData::Impulse { fs, samples } => (*fs, samples.len()),
            MeasurementData::Response(_) => (0, 0),
        })
        .collect();
    if shapes.iter().any(|s| *s != shapes[0]) {
        report("lengths", None);
    }
    let kinds_match = shapes.iter().all(|s| (s.0 == 0) == (shapes[0].0 == 0));
    let mean = |side: Side| {
        let levels: Vec<f64> = measurements.iter().filter(|m| m.side == side).map(|m| raw_level(&m.data)).collect();
        levels.iter().sum::<f64>() / levels.len() as f64
    };
    let difference = mean(Side::Left) - mean(Side::Right);
    if kinds_match && difference.abs() > 3.0 {
        report("balance", Some(difference));
    }
}

/// Check the measurements and design the correction. `mic_cal` is the error of the microphone, which
/// REW leaves out of exported impulse responses but includes in exported text. `decay` goes from 0
/// (flattest response) to 1 (fastest decay of the resonances).
pub fn analyze_room(measurements: &[Measurement], mic_cal: &[(f64, f64)], decay: f64) -> RoomAnalysis {
    let mut problems = Vec::new();
    for (i, m) in measurements.iter().enumerate() {
        check(&m.data, i, &mut problems);
    }
    for (side, code) in [(Side::Left, "missingLeft"), (Side::Right, "missingRight")] {
        if !measurements.iter().any(|m| m.side == side) {
            problems.push(Problem { code, fatal: true, index: None, value: None });
        }
    }
    if problems.iter().any(|p| p.fatal) {
        return RoomAnalysis { problems, correction: None };
    }
    compare(measurements, &mut problems);

    let has_decay = measurements.iter().all(|m| matches!(m.data, MeasurementData::Impulse { .. }));
    let channel = |side: Side| {
        let mut impulses = Vec::new();
        let mut curves = Vec::new();
        for m in measurements.iter().filter(|m| m.side == side) {
            match &m.data {
                MeasurementData::Impulse { fs, samples } => {
                    let r = RoomImpulse::new(*fs, samples, mic_cal);
                    curves.push(r.levels());
                    impulses.push(r);
                }
                MeasurementData::Response(rows) => curves.push(response_levels(rows)),
            }
        }
        // The average of the energies keeps what the positions share and evens out the rest.
        let before = (0..curves[0].len())
            .map(|i| db(curves.iter().map(|c| 10f64.powf(c[i] / 10.0)).sum::<f64>() / curves.len() as f64))
            .collect();
        if !has_decay {
            impulses.clear();
        }
        Designer::new(before, &impulses).design(decay, curves.len())
    };
    let (left, right) = std::thread::scope(|s| {
        let left = s.spawn(|| channel(Side::Left));
        let right = channel(Side::Right);
        (left.join().expect("room analysis"), right)
    });
    let adjustable = left.adjustable || right.adjustable;
    RoomAnalysis { problems, correction: Some(RoomCorrection { freqs: grid(), left, right, has_decay, adjustable }) }
}

impl ChannelCorrection {
    fn impulse(&self, rate: u32) -> Vec<f64> {
        let bands: Vec<Band> = self.bands.iter().map(|b| Band { f0: b.freq, gain_db: b.gain_db, q: b.q }).collect();
        Filter::at_rate(&bands, rate).impulse()
    }
}

impl RoomCorrection {
    /// The correction as a 32-bit float stereo WAV file.
    pub fn to_wav(&self, rate: u32) -> Vec<u8> {
        let (l, r) = (self.left.impulse(rate), self.right.impulse(rate));
        float_wav(&l, &r, rate)
    }
}

/// 32-bit float stereo WAV file.
pub(crate) fn float_wav(l: &[f64], r: &[f64], rate: u32) -> Vec<u8> {
    let data = (l.len() * 8) as u32;
    let mut out = Vec::with_capacity(58 + data as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(50 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&18u32.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 8).to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    // Float files must state their number of frames.
    out.extend_from_slice(b"fact");
    out.extend_from_slice(&4u32.to_le_bytes());
    out.extend_from_slice(&(l.len() as u32).to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for (a, b) in l.iter().zip(r) {
        out.extend_from_slice(&(*a as f32).to_le_bytes());
        out.extend_from_slice(&(*b as f32).to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convolution::PreparedIr;

    /// Direct sound plus resonances of `(frequency, T60, level)`, `delay` seconds into the file.
    fn room(fs: u32, delay: f64, modes: &[(f64, f64, f64)]) -> Vec<f64> {
        let rate = fs as f64;
        let start = (delay * rate) as usize;
        let mut x = vec![0.0; start + 2 * fs as usize];
        x[start] = 0.5;
        for (f, t60, level) in modes {
            for (i, v) in x[start..].iter_mut().enumerate() {
                let t = i as f64 / rate;
                *v += 0.5 * level / rate * (-6.908 * t / t60).exp() * (2.0 * std::f64::consts::PI * f * t).sin();
            }
        }
        // Low noise that the checks can measure
        let mut seed = 1u32;
        for v in &mut x {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *v += (seed as f64 / u32::MAX as f64 - 0.5) * 1e-6;
        }
        x
    }

    fn impulse(side: Side, fs: u32, samples: Vec<f64>) -> Measurement {
        Measurement { side, data: MeasurementData::Impulse { fs, samples } }
    }

    fn pair(modes: &[(f64, f64, f64)]) -> Vec<Measurement> {
        vec![
            impulse(Side::Left, 48_000, room(48_000, 1.0, modes)),
            impulse(Side::Right, 48_000, room(48_000, 1.0, &[])),
        ]
    }

    const MODE: (f64, f64, f64) = (60.0, 0.6, 60.0);

    #[test]
    fn cuts_the_resonance_and_nothing_else() {
        let a = analyze_room(&pair(&[MODE]), &[], 0.0);
        assert_eq!(a.problems, vec![]);
        let c = a.correction.unwrap();
        assert!(c.right.bands.is_empty(), "{:?}", c.right.bands);
        let main = c.left.bands.iter().min_by(|a, b| a.gain_db.total_cmp(&b.gain_db)).unwrap();
        assert!((main.freq - 60.0).abs() < 3.0 && main.gain_db < -4.0, "{:?}", c.left.bands);
        for (i, f) in c.freqs.iter().enumerate() {
            let change = c.left.after[i] - c.left.before[i];
            assert!(change < 1e-6, "boost at {f}");
            assert!(*f < 400.0 || change > -0.3, "{change} at {f}");
            if *f > 30.0 && *f < 200.0 {
                assert!(c.left.after[i] < target_db(*f) + 2.5, "{} at {f}", c.left.after[i]);
            }
        }
    }

    #[test]
    fn faster_decay_shortens_the_resonance() {
        let decay = |amount| {
            let c = analyze_room(&pair(&[MODE]), &[], amount).correction.unwrap();
            let b = c.left.bands.iter().min_by(|a, b| a.gain_db.total_cmp(&b.gain_db)).unwrap().clone();
            assert!((b.decay_before.unwrap() - 0.6).abs() < 0.1, "{b:?}");
            b.decay_after.unwrap()
        };
        let (flat, half, fast) = (decay(0.0), decay(0.5), decay(1.0));
        assert!(fast < 0.7 * flat && half <= flat + 0.02, "{flat} {half} {fast}");
    }

    /// Rate, position of the impulse and level of the file do not matter.
    #[test]
    fn same_result_for_any_export() {
        let of = |fs: u32, delay: f64, gain: f64| {
            let x: Vec<f64> = room(fs, delay, &[MODE]).iter().map(|v| v * gain).collect();
            let c = analyze_room(&[impulse(Side::Left, fs, x.clone()), impulse(Side::Right, fs, x)], &[], 0.0);
            c.correction.unwrap().left
        };
        let a = of(48_000, 1.0, 1.0);
        for b in [of(44_100, 0.3, 0.01), of(96_000, 0.0, 1.9)] {
            assert_eq!(a.bands.len(), b.bands.len());
            for (x, y) in a.bands.iter().zip(&b.bands) {
                assert!((x.freq / y.freq - 1.0).abs() < 0.03 && (x.gain_db - y.gain_db).abs() < 0.6, "{x:?} {y:?}");
            }
        }
    }

    #[test]
    fn positions_are_averaged() {
        let mut m = pair(&[MODE]);
        for _ in 0..4 {
            m.push(impulse(Side::Left, 48_000, room(48_000, 1.0, &[])));
        }
        let c = analyze_room(&m, &[], 0.0).correction.unwrap();
        let one = analyze_room(&pair(&[MODE]), &[], 0.0).correction.unwrap();
        assert_eq!(c.left.positions, 5);
        let deepest = |c: &ChannelCorrection| c.bands.iter().map(|b| b.gain_db).fold(0.0, f64::min);
        assert!(deepest(&c.left) > deepest(&one.left) + 2.0);
    }

    /// What the preview shows is what the convolution stage does, at any rate.
    #[test]
    fn preview_matches_the_generated_file() {
        let c = analyze_room(&pair(&[MODE, (110.0, 0.4, 60.0)]), &[], 0.5).correction.unwrap();
        let read = |rate: u32| {
            let wav = c.to_wav(rate);
            assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize, wav.len() - 8);
            assert_eq!(u32::from_le_bytes(wav[54..58].try_into().unwrap()) as usize, wav.len() - 58);
            let samples: Vec<f64> =
                wav[58..].chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap()) as f64).collect();
            vec![
                samples.iter().step_by(2).copied().collect::<Vec<_>>(),
                samples.iter().skip(1).step_by(2).copied().collect(),
            ]
        };
        // One file for all rates, as in this player, and files made for each rate, as for Roon
        for (made_for, fs) in
            [(CORRECTION_RATE, 44_100u32), (CORRECTION_RATE, 96_000), (CORRECTION_RATE, 192_000), (44_100, 44_100), (384_000, 384_000)]
        {
            let ir = PreparedIr::prepare(made_for, read(made_for), fs).unwrap();
            let n = 2 * fs as usize;
            let mut x = vec![0.0; n];
            x[fs as usize / 2] = 1.0;
            let (l, r) = ir.convolve(&x, &x);
            let level = |y: &[f64], f: f64| {
                let sum: Complex64 = y
                    .iter()
                    .enumerate()
                    .map(|(i, v)| Complex64::from_polar(*v, -2.0 * std::f64::consts::PI * f * i as f64 / fs as f64))
                    .sum();
                db(sum.norm_sqr())
            };
            for i in (0..c.freqs.len()).step_by(20) {
                let want = c.left.after[i] - c.left.before[i];
                let got = level(&l, c.freqs[i]);
                assert!((got - want).abs() < 0.05, "{fs} {}: {got} {want}", c.freqs[i]);
                assert!(level(&r, c.freqs[i]).abs() < 0.05);
            }
            // The midrange and the timing of both sides are untouched.
            assert!(level(&l, 5000.0).abs() < 0.05);
            assert_eq!(main_impulse(&l), main_impulse(&r));
        }
    }

    #[test]
    fn reads_text_exports() {
        let text = "* Measurement data exported by REW\n* Freq(Hz) SPL(dB) Phase(degrees)\n20.0 60.5 10.0\n21.5, 61.0, 11\n23,5\t62,25\t3\n30.0;64\n";
        assert_eq!(parse_response_text(text), vec![(20.0, 60.5), (21.5, 61.0), (23.5, 62.25), (30.0, 64.0)]);
        let cal = "\"Sens Factor =-3.989dB, SERNO: 7000000\"\n10.054\t-5.22145\n1000.0\t0.0\n";
        assert_eq!(parse_response_text(cal), vec![(10.054, -5.22145), (1000.0, 0.0)]);
        assert_eq!(parse_response_text("20.0,1.5\n"), vec![(20.0, 1.5)]);
    }

    #[test]
    fn text_and_impulse_give_the_same_correction() {
        let x = room(48_000, 1.0, &[MODE]);
        let r = RoomImpulse::new(48_000, &x, &[]);
        let rows: Vec<(f64, f64)> =
            r.bins.iter().enumerate().skip(1).map(|(i, c)| (i as f64 * r.df, 80.0 + db(c.norm_sqr()))).collect();
        let text = |side| Measurement { side, data: MeasurementData::Response(rows.clone()) };
        let a = analyze_room(&[text(Side::Left), text(Side::Right)], &[], 1.0).correction.unwrap();
        assert!(!a.has_decay);
        let b = analyze_room(&pair(&[MODE]), &[], 0.0).correction.unwrap();
        for (x, y) in a.left.after.iter().zip(&b.left.after).skip(30) {
            assert!((x - y).abs() < 0.7, "{x} {y}");
        }
    }

    #[test]
    fn microphone_calibration_is_removed() {
        let flat = analyze_room(&pair(&[]), &[], 0.0).correction.unwrap();
        // A microphone that reads 5 dB too low at the bottom
        let cal = [(20.0, -5.0), (100.0, 0.0), (20_000.0, 0.0)];
        let fixed = analyze_room(&pair(&[]), &cal, 0.0).correction.unwrap();
        assert!((fixed.left.before[0] - flat.left.before[0] - 5.0).abs() < 0.3);
        assert!((fixed.left.before[250] - flat.left.before[250]).abs() < 0.01);
    }

    #[test]
    fn reports_unusable_files() {
        let codes = |m: &[Measurement]| {
            let a = analyze_room(m, &[], 0.0);
            assert_eq!(a.correction.is_none(), a.problems.iter().any(|p| p.fatal));
            a.problems.iter().map(|p| p.code).collect::<Vec<_>>()
        };
        let good = || room(48_000, 1.0, &[MODE]);
        let with = |left: Vec<f64>| vec![impulse(Side::Left, 48_000, left), impulse(Side::Right, 48_000, good())];

        assert_eq!(codes(&[]), vec!["missingLeft", "missingRight"]);
        assert_eq!(codes(&with(good())[..1]), vec!["missingRight"]);
        assert_eq!(codes(&with(vec![0.0; 96_000])), vec!["silent"]);
        assert_eq!(codes(&with(Vec::new())), vec!["silent"]);
        assert_eq!(codes(&with((0..480_000).map(|i| (i as f64 * 0.05).sin()).collect())), vec!["notImpulse"]);
        assert_eq!(codes(&with(good()[..48_000 + 9_600].to_vec())), vec!["short"]);
        assert_eq!(codes(&with(good())), vec!["duplicate"]);
        assert_eq!(codes(&with(good().iter().map(|v| v * 0.5).collect())), vec!["balance"]);
        assert_eq!(codes(&with(good()[..120_000].to_vec())), vec!["lengths"]);
        let mut clipped: Vec<f64> = good();
        clipped[48_000..48_003].fill(1.0);
        assert!(codes(&with(clipped)).contains(&"clipped"));
        let mut seed = 7u32;
        let noisy = |level: f64, seed: &mut u32| -> Vec<f64> {
            good()
                .iter()
                .map(|v| {
                    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    v + (*seed as f64 / u32::MAX as f64 - 0.5) * level
                })
                .collect()
        };
        assert_eq!(codes(&with(noisy(2e-3, &mut seed))), vec!["noisy"]);
        assert_eq!(codes(&with(noisy(5e-3, &mut seed))), vec!["noise"]);
        assert_eq!(
            codes(&[
                Measurement { side: Side::Left, data: MeasurementData::Response(vec![(20.0, 1.0)]) },
                impulse(Side::Right, 48_000, good())
            ]),
            vec!["notResponse"]
        );
    }
}
