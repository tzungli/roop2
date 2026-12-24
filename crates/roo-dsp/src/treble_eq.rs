//! Gentle parametric EQ above the range of `room_correction`, suggested from the same measurements.
//!
//! Above about 300 Hz a microphone picks up the speaker plus reflections that change within
//! centimetres. Only broad deviations are therefore followed: the response is gated in time, more
//! tightly towards the treble, then heavily smoothed. The equalizer treats both sides alike, so only
//! what both sides share is corrected. The target falls gently towards the treble.

use crate::peq::{analog_mag_sq, BiquadType};
use crate::room_correction::{check, db, level_at, main_impulse, refine, Band, Measurement, MeasurementData, Problem, Side};
use rustfft::{num_complex::Complex64, FftPlanner};
use serde::Serialize;
use std::f64::consts::PI;

const GRID_LOW: f64 = 150.0;
const GRID_HIGH: f64 = 20_000.0;
const GRID_PER_OCTAVE: f64 = 24.0;
/// Length of the time window after the direct sound, in periods of each frequency.
const GATE_CYCLES: f64 = 6.0;

/// The convolution corrects below, nothing is changed there.
const NONE_BELOW: f64 = 300.0;
const FULL_ABOVE: f64 = 450.0;
/// The mean level of this range is 0 dB, as in `room_correction`.
const REFERENCE: (f64, f64) = (300.0, 1000.0);
const SLOPE_FROM: f64 = 550.0;

/// Smaller deviations stay as they are.
const MIN_DEVIATION_DB: f64 = 1.0;
const MIN_GAIN_DB: f64 = 0.5;
const Q: (f64, f64) = (0.4, 1.0);
const CENTRES: (f64, f64) = (500.0, 12_000.0);
const SHELF_CENTRES: (f64, f64) = (2_000.0, 8_000.0);
/// Positions on each side that make the average trustworthy.
const GOOD_POSITIONS: usize = 3;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrebleBand {
    #[serde(rename = "type")]
    pub filter_type: BiquadType,
    pub freq: f64,
    pub gain: f64,
    pub q: f64,
}

/// All curves are in dB on `freqs`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrebleEq {
    pub freqs: Vec<f64>,
    pub left: Vec<f64>,
    pub right: Vec<f64>,
    pub average: Vec<f64>,
    pub target: Vec<f64>,
    pub eq: Vec<f64>,
    pub after: Vec<f64>,
    pub bands: Vec<TrebleBand>,
    /// Fewest positions of the two sides
    pub positions: usize,
    /// The measurements are trusted up to this frequency.
    pub top: f64,
    /// Slope of the average in dB per octave
    pub measured_slope: f64,
    /// Few positions or no calibration: smaller and broader changes
    pub cautious: bool,
    /// Why the result deserves less trust. The window holds the wording for each `code`.
    pub notes: Vec<Problem>,
}

/// How far the measurements can be trusted.
struct Limits {
    smoothing: f64,
    max_cut: f64,
    max_boost: f64,
    max_bands: usize,
    top: f64,
}

fn grid() -> Vec<f64> {
    let n = ((GRID_HIGH / GRID_LOW).log2() * GRID_PER_OCTAVE).round() as usize;
    (0..=n).map(|i| GRID_LOW * (GRID_HIGH / GRID_LOW).powf(i as f64 / n as f64)).collect()
}

/// Power at `f` within a window that starts at the direct sound and lasts `GATE_CYCLES` periods.
fn gated_power(fs: f64, samples: &[f64], peak: usize, f: f64) -> f64 {
    let after = GATE_CYCLES / f * fs;
    let before = after / 4.0;
    let from = peak.saturating_sub(before as usize);
    let to = samples.len().min(peak + after as usize + 1);
    let sum: Complex64 = samples[from..to]
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let n = (from + i) as f64 - peak as f64;
            let x = n / if n < 0.0 { before } else { after };
            Complex64::from_polar(v * (0.5 + 0.5 * (PI * x).cos()), -2.0 * PI * f * n / fs)
        })
        .sum();
    sum.norm_sqr()
}

/// Power on the grid with the microphone calibration applied. Past the end of the data the last value goes on.
fn powers(data: &MeasurementData, cal: &[(f64, f64)]) -> Vec<f64> {
    let freqs = grid();
    match data {
        MeasurementData::Response(rows) => freqs.iter().map(|f| 10f64.powf(level_at(rows, *f) / 10.0)).collect(),
        MeasurementData::Impulse { fs, samples } => {
            let fs = *fs as f64;
            let peak = main_impulse(samples);
            freqs
                .iter()
                .map(|f| {
                    let f = f.min(0.45 * fs);
                    gated_power(fs, samples, peak, f) * 10f64.powf(-level_at(cal, f) / 10.0)
                })
                .collect()
        }
    }
}

fn highest(data: &MeasurementData) -> f64 {
    match data {
        MeasurementData::Response(rows) => rows.last().map_or(0.0, |r| r.0),
        MeasurementData::Impulse { fs, .. } => 0.45 * *fs as f64,
    }
}

/// Raised-cosine average over `octaves` (half height to half height).
fn smooth(power: &[f64], octaves: f64) -> Vec<f64> {
    let reach = (octaves * GRID_PER_OCTAVE).round() as isize;
    (0..power.len() as isize)
        .map(|i| {
            let (mut sum, mut total) = (0.0, 0.0);
            for k in -reach..=reach {
                if let Some(p) = usize::try_from(i + k).ok().and_then(|j| power.get(j)) {
                    let w = 0.5 + 0.5 * (PI * k as f64 / (reach + 1) as f64).cos();
                    sum += w * p;
                    total += w;
                }
            }
            sum / total
        })
        .collect()
}

fn mean_in(freqs: &[f64], values: &[f64], range: (f64, f64)) -> f64 {
    let inside: Vec<f64> =
        freqs.iter().zip(values).filter(|(f, _)| **f >= range.0 && **f <= range.1).map(|(_, v)| *v).collect();
    inside.iter().sum::<f64>() / inside.len().max(1) as f64
}

/// Gated and smoothed level of one side, averaged over the positions, 0 dB at the reference.
fn side_levels(measurements: &[Measurement], side: Side, cal: &[(f64, f64)], smoothing: f64) -> Vec<f64> {
    let freqs = grid();
    let mut sum = vec![0.0; freqs.len()];
    for m in measurements.iter().filter(|m| m.side == side) {
        let p = powers(&m.data, cal);
        // Every position counts the same, however loud it was.
        let level = mean_in(&freqs, &p.iter().map(|v| db(*v)).collect::<Vec<_>>(), REFERENCE);
        let gain = 10f64.powf(-level / 10.0);
        sum.iter_mut().zip(&p).for_each(|(s, v)| *s += v * gain);
    }
    let levels: Vec<f64> = smooth(&sum, smoothing).iter().map(|p| db(*p)).collect();
    let reference = mean_in(&freqs, &levels, REFERENCE);
    levels.iter().map(|l| l - reference).collect()
}

fn eq_levels(bands: &[Band], kinds: &[BiquadType], freqs: &[f64]) -> Vec<f64> {
    freqs
        .iter()
        .map(|f| bands.iter().zip(kinds).map(|(b, k)| db(analog_mag_sq(*k, b.f0, b.gain_db, b.q, *f))).sum())
        .collect()
}

/// Part of the correction that both sides ask for: the smaller one, none when they disagree.
fn shared(left: f64, right: f64) -> f64 {
    if left * right <= 0.0 {
        0.0
    } else {
        left.signum() * left.abs().min(right.abs())
    }
}

fn fit(wanted: &[f64], freqs: &[f64], limits: &Limits) -> (Vec<Band>, Vec<BiquadType>) {
    let weight: Vec<f64> = freqs
        .iter()
        .map(|f| match *f {
            f if f < NONE_BELOW => 3.0,
            f if f > limits.top => 0.3,
            _ => 1.0,
        })
        .collect();
    let cost = |bands: &[Band], kinds: &[BiquadType]| {
        let eq = eq_levels(bands, kinds, freqs);
        let error: f64 = (0..eq.len()).map(|i| weight[i] * (eq[i] - wanted[i]).powi(2)).sum();
        // Keeps bands from working against each other
        let effort: f64 = bands.iter().map(|b| b.gain_db * b.gain_db).sum();
        error / GRID_PER_OCTAVE + 0.08 * effort
    };
    let gains = (-limits.max_cut, limits.max_boost);
    let peak_centres = (CENTRES.0, CENTRES.1.min(limits.top));
    let mut best: (Vec<Band>, Vec<BiquadType>) = (Vec::new(), Vec::new());
    while best.0.len() < limits.max_bands {
        let before = cost(&best.0, &best.1);
        let eq = eq_levels(&best.0, &best.1, freqs);
        let rest = |i: usize| wanted[i] - eq[i];
        let worst = (0..freqs.len())
            .filter(|&i| freqs[i] >= CENTRES.0 && freqs[i] <= limits.top)
            .max_by(|&a, &b| rest(a).abs().total_cmp(&rest(b).abs()));
        let Some(i) = worst.filter(|&i| rest(i).abs() >= MIN_DEVIATION_DB * 0.6) else { break };
        let candidate = |kind: BiquadType| {
            let (mut bands, mut kinds) = best.clone();
            let centres = if kind == BiquadType::Highshelf { SHELF_CENTRES } else { peak_centres };
            bands.push(Band {
                f0: freqs[i].clamp(centres.0, centres.1),
                gain_db: rest(i).clamp(gains.0, if kind == BiquadType::Highshelf { 0.0 } else { gains.1 }),
                q: 0.7,
            });
            kinds.push(kind);
            let ranges: Vec<_> = kinds
                .iter()
                .map(|k| match k {
                    // Steeper shelves overshoot. A boost would go on where nothing is known.
                    BiquadType::Highshelf => [SHELF_CENTRES, (gains.0, 0.0), (Q.0, 0.71)],
                    _ => [peak_centres, gains, Q],
                })
                .collect();
            refine(&mut bands, &ranges, |b| cost(b, &kinds));
            (cost(&bands, &kinds), bands, kinds)
        };
        let peak = candidate(BiquadType::Peaking);
        let shelf = candidate(BiquadType::Highshelf);
        let (after, bands, kinds) = if shelf.0 < peak.0 { shelf } else { peak };
        // Another band has to be worth it.
        if after > 0.8 * before {
            break;
        }
        best = (bands, kinds);
    }
    best
}

/// Suggest bands for the equalizer. `mic_cal` is the error of the microphone, `slope` the wanted
/// change of the response in dB per octave. `None` when the measurements cannot be used.
pub fn suggest_treble_eq(measurements: &[Measurement], mic_cal: &[(f64, f64)], slope: f64) -> Option<TrebleEq> {
    let mut problems = Vec::new();
    for (i, m) in measurements.iter().enumerate() {
        check(&m.data, i, &mut problems);
    }
    let count = |side: Side| measurements.iter().filter(|m| m.side == side).count();
    let positions = count(Side::Left).min(count(Side::Right));
    if positions == 0 || problems.iter().any(|p| p.fatal) {
        return None;
    }

    let mut notes = Vec::new();
    let mut note = |code, value| notes.push(Problem { code, fatal: false, index: None, value });
    let few = positions < GOOD_POSITIONS;
    if few {
        note("fewPositions", Some(positions as f64));
    }
    let is_text = |m: &Measurement| matches!(m.data, MeasurementData::Response(_));
    let uncalibrated = mic_cal.is_empty() && measurements.iter().any(|m| !is_text(m));
    if uncalibrated {
        note("noCal", None);
    }
    if measurements.iter().any(is_text) {
        note("notGated", None);
    }
    let covered = measurements.iter().map(|m| highest(&m.data)).fold(f64::INFINITY, f64::min);
    let limits = Limits {
        smoothing: if few { 1.0 } else { 0.5 },
        max_cut: if few || uncalibrated { 2.0 } else { 3.0 },
        max_boost: if few || uncalibrated { 1.0 } else { 1.5 },
        max_bands: if few { 3 } else { 4 },
        top: covered.min(if uncalibrated { 8_000.0 } else { 14_000.0 }),
    };
    if covered < 5_000.0 {
        return None;
    }

    let freqs = grid();
    let left = side_levels(measurements, Side::Left, mic_cal, limits.smoothing);
    let right = side_levels(measurements, Side::Right, mic_cal, limits.smoothing);
    let average: Vec<f64> = left.iter().zip(&right).map(|(l, r)| (l + r) / 2.0).collect();
    let target: Vec<f64> = freqs.iter().map(|f| slope * (f / SLOPE_FROM).log2().max(0.0)).collect();

    let trusted = (FULL_ABOVE, limits.top);
    let difference = (0..freqs.len())
        .filter(|&i| freqs[i] >= trusted.0 && freqs[i] <= trusted.1)
        .map(|i| (left[i] - right[i]).abs())
        .fold(0.0, f64::max);
    if difference > 3.0 {
        note("sidesDiffer", Some(difference));
    }

    let mut wanted: Vec<f64> = (0..freqs.len())
        .map(|i| {
            let weight = ((freqs[i] / NONE_BELOW).ln() / (FULL_ABOVE / NONE_BELOW).ln()).clamp(0.0, 1.0);
            weight * shared(target[i] - left[i], target[i] - right[i]).clamp(-limits.max_cut, limits.max_boost)
        })
        .collect();
    // Nothing is known above, the correction goes on as it was.
    let last = freqs.partition_point(|f| *f <= limits.top) - 1;
    let held = wanted[last];
    wanted[last..].fill(held);

    let (mut found, mut kinds) = (Vec::new(), Vec::new());
    if wanted.iter().any(|w| w.abs() >= MIN_DEVIATION_DB) {
        (found, kinds) = fit(&wanted, &freqs, &limits);
    }
    let mut bands: Vec<TrebleBand> = found
        .iter()
        .zip(&kinds)
        .filter(|(b, _)| b.gain_db.abs() >= MIN_GAIN_DB)
        .map(|(b, k)| {
            let step = if b.f0 >= 1000.0 { 50.0 } else { 10.0 };
            TrebleBand {
                filter_type: *k,
                freq: (b.f0 / step).round() * step,
                gain: (b.gain_db * 10.0).round() / 10.0,
                q: (b.q * 100.0).round() / 100.0,
            }
        })
        .collect();
    bands.sort_by(|a, b| a.freq.total_cmp(&b.freq));

    // Shown as rounded, which is what the equalizer gets
    let rounded: Vec<Band> = bands.iter().map(|b| Band { f0: b.freq, gain_db: b.gain, q: b.q }).collect();
    let kinds: Vec<BiquadType> = bands.iter().map(|b| b.filter_type).collect();
    let eq = eq_levels(&rounded, &kinds, &freqs);
    let after = average.iter().zip(&eq).map(|(a, e)| a + e).collect();
    let measured_slope = slope_of(&freqs, &average, (SLOPE_FROM, limits.top));
    Some(TrebleEq {
        freqs,
        left,
        right,
        average,
        target,
        eq,
        after,
        bands,
        positions,
        top: limits.top,
        measured_slope,
        cautious: few || uncalibrated,
        notes,
    })
}

/// Least-squares slope in dB per octave.
/// Largest change in dB that an impulse response makes in the range of the suggestion, relative to
/// 300 to 1000 Hz and smoothed over 1/2 octave. Equalizing on top of a large change corrects twice.
pub fn ir_treble_change_db(channels: &[Vec<f64>], fs: u32) -> f64 {
    // A true-stereo matrix `[LL, LR, RL, RR]` counts with its direct paths.
    let direct = if channels.len() == 4 { [0, 3] } else { [0, 1] };
    let top = 14_000f64.min(0.45 * fs as f64);
    let freqs = grid();
    let change = |ir: &Vec<f64>| {
        let n = ir.len().next_power_of_two().max(fs as usize / 8);
        let mut x: Vec<Complex64> = ir.iter().map(|v| Complex64::new(*v, 0.0)).collect();
        x.resize(n, Complex64::default());
        FftPlanner::new().plan_fft_forward(n).process(&mut x);
        let bin = |f: f64| ((f * n as f64 / fs as f64).round() as usize).min(n / 2);
        // Mean power around each frequency, so that nothing between the points is missed
        let step = 0.5 / GRID_PER_OCTAVE;
        let power: Vec<f64> = freqs
            .iter()
            .map(|f| {
                let bins = &x[bin(f * 2f64.powf(-step))..=bin(f * 2f64.powf(step))];
                bins.iter().map(|v| v.norm_sqr()).sum::<f64>() / bins.len() as f64
            })
            .collect();
        let levels: Vec<f64> = smooth(&power, 0.5).iter().map(|p| db(*p)).collect();
        let reference = mean_in(&freqs, &levels, REFERENCE);
        let used = freqs.iter().zip(&levels).filter(|(f, _)| **f >= FULL_ABOVE && **f <= top);
        used.map(|(_, l)| (l - reference).abs()).fold(0.0, f64::max)
    };
    direct.iter().filter_map(|i| channels.get(*i)).filter(|ir| ir.iter().any(|v| *v != 0.0)).map(change).fold(0.0, f64::max)
}

fn slope_of(freqs: &[f64], levels: &[f64], range: (f64, f64)) -> f64 {
    let points: Vec<(f64, f64)> =
        freqs.iter().zip(levels).filter(|(f, _)| **f >= range.0 && **f <= range.1).map(|(f, l)| (f.log2(), *l)).collect();
    let n = points.len() as f64;
    let (mx, my) = (points.iter().map(|p| p.0).sum::<f64>() / n, points.iter().map(|p| p.1).sum::<f64>() / n);
    let (xy, xx) = points.iter().fold((0.0, 0.0), |(a, b), p| (a + (p.0 - mx) * (p.1 - my), b + (p.0 - mx).powi(2)));
    xy / xx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peq::biquad_coeffs;

    const FS: u32 = 48_000;
    const FLAT_CAL: [(f64, f64); 2] = [(20.0, 0.0), (20_000.0, 0.0)];

    /// A speaker with the given bands: `(type, frequency, gain, Q)`.
    fn speaker(bands: &[(BiquadType, f64, f64, f64)]) -> Vec<f64> {
        let mut x = vec![0.0; 2 * FS as usize];
        x[9600] = 0.25;
        for (kind, f, gain, q) in bands {
            let c = biquad_coeffs(*kind, FS as f64, *f, *gain, *q).unwrap();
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

    fn set(left: &[f64], right: &[f64], positions: usize) -> Vec<Measurement> {
        let of = |side, x: &[f64]| Measurement { side, data: MeasurementData::Impulse { fs: FS, samples: x.to_vec() } };
        (0..positions).flat_map(|_| [of(Side::Left, left), of(Side::Right, right)]).collect()
    }

    const PEAK: (BiquadType, f64, f64, f64) = (BiquadType::Peaking, 3000.0, 4.0, 0.7);

    #[test]
    fn finds_impulse_responses_that_change_the_treble() {
        let ir = |bands: &[_]| speaker(bands)[9000..].to_vec();
        let flat = ir(&[]);
        let bass = ir(&[(BiquadType::Peaking, 60.0, -8.0, 4.0), (BiquadType::Peaking, 190.0, -4.0, 4.0)]);
        let full = ir(&[PEAK]);
        assert!(ir_treble_change_db(&[flat.clone()], FS) < 0.05);
        assert!(ir_treble_change_db(&[bass.clone(), bass.clone()], FS) < 0.5);
        let one_side = ir_treble_change_db(&[bass, full.clone()], FS);
        assert!((2.5..4.5).contains(&one_side), "{one_side}");
        // The crossed paths of a true-stereo matrix do not count.
        assert!(ir_treble_change_db(&[flat.clone(), full.clone(), full, flat], FS) < 0.05);
        assert_eq!(ir_treble_change_db(&[], FS), 0.0);
        assert_eq!(ir_treble_change_db(&[vec![0.0; 64]], FS), 0.0);
    }

    #[test]
    fn lowers_a_broad_peak_and_leaves_the_bass_alone() {
        let x = speaker(&[PEAK]);
        let e = suggest_treble_eq(&set(&x, &x, 3), &FLAT_CAL, 0.0).unwrap();
        assert!(e.notes.is_empty() && !e.cautious, "{:?}", e.notes);
        let main = e.bands.iter().min_by(|a, b| a.gain.total_cmp(&b.gain)).unwrap();
        assert!((main.freq / 3000.0).log2().abs() < 0.4 && main.gain <= -1.5, "{:?}", e.bands);
        for (i, f) in e.freqs.iter().enumerate() {
            assert!(*f > NONE_BELOW || e.eq[i].abs() < 0.3, "{} at {f}", e.eq[i]);
            assert!(e.eq[i] > -3.5 && e.eq[i] < 0.5, "{} at {f}", e.eq[i]);
        }
        let error = |c: &[f64]| c.iter().zip(&e.freqs).filter(|(_, f)| **f > 500.0 && **f < e.top).map(|(v, _)| v * v).sum::<f64>();
        assert!(error(&e.after) < 0.3 * error(&e.average), "{} {}", error(&e.after), error(&e.average));
    }

    #[test]
    fn a_flat_speaker_and_reflections_need_nothing() {
        let mut x = speaker(&[]);
        assert!(suggest_treble_eq(&set(&x, &x, 3), &FLAT_CAL, 0.0).unwrap().bands.is_empty());
        // Floor and side wall, 6 and 9 ms after the direct sound
        for (ms, level) in [(6, 0.5), (9, -0.4)] {
            x[9600 + ms * FS as usize / 1000] += 0.25 * level;
        }
        let e = suggest_treble_eq(&set(&x, &x, 3), &FLAT_CAL, 0.0).unwrap();
        assert!(e.bands.is_empty(), "{:?}", e.bands);
    }

    #[test]
    fn what_only_one_side_has_is_not_corrected() {
        let e = suggest_treble_eq(&set(&speaker(&[PEAK]), &speaker(&[]), 3), &FLAT_CAL, 0.0).unwrap();
        assert!(e.bands.is_empty(), "{:?}", e.bands);
        assert_eq!(e.notes[0].code, "sidesDiffer");
    }

    #[test]
    fn dips_are_hardly_filled() {
        let x = speaker(&[(BiquadType::Peaking, 3000.0, -9.0, 1.0)]);
        let e = suggest_treble_eq(&set(&x, &x, 3), &FLAT_CAL, 0.0).unwrap();
        assert!(e.eq.iter().all(|v| *v < 1.7), "{:?}", e.bands);
    }

    #[test]
    fn few_positions_or_no_calibration_change_less() {
        let x = speaker(&[(BiquadType::Peaking, 3000.0, 8.0, 0.7)]);
        let codes = |e: &TrebleEq| e.notes.iter().map(|n| n.code).collect::<Vec<_>>();
        let deepest = |e: &TrebleEq| e.eq.iter().copied().fold(0.0, f64::min);
        let good = suggest_treble_eq(&set(&x, &x, 5), &FLAT_CAL, 0.0).unwrap();
        let one = suggest_treble_eq(&set(&x, &x, 1), &[], 0.0).unwrap();
        assert_eq!((codes(&good), codes(&one)), (vec![], vec!["fewPositions", "noCal"]));
        assert!(one.cautious && deepest(&one) > -2.4 && deepest(&good) < -2.5, "{} {}", deepest(&one), deepest(&good));
    }

    #[test]
    fn calibration_and_slope_count() {
        let x = speaker(&[]);
        // The microphone reads 4 dB too much around 3 kHz.
        let cal: Vec<(f64, f64)> =
            grid().iter().map(|f| (*f, db(analog_mag_sq(BiquadType::Peaking, 3000.0, 4.0, 0.7, *f)))).collect();
        let peak = speaker(&[PEAK]);
        assert!(suggest_treble_eq(&set(&peak, &peak, 3), &cal, 0.0).unwrap().bands.is_empty());
        let e = suggest_treble_eq(&set(&x, &x, 3), &FLAT_CAL, -1.0).unwrap();
        let at = |f: f64| e.eq[e.freqs.partition_point(|g| *g < f)];
        assert!(at(8000.0) < -2.0 && at(8000.0) < at(2000.0) && at(300.0).abs() < 0.3, "{:?}", e.bands);
    }

    /// The preview shows what the equalizer does at any rate.
    #[test]
    fn preview_matches_the_equalizer() {
        let x = speaker(&[PEAK]);
        let e = suggest_treble_eq(&set(&x, &x, 3), &FLAT_CAL, -1.0).unwrap();
        assert!(!e.bands.is_empty());
        for fs in [44_100.0, 192_000.0] {
            for (i, f) in e.freqs.iter().enumerate().step_by(7) {
                let z = Complex64::from_polar(1.0, -2.0 * PI * f / fs);
                let level: f64 = e
                    .bands
                    .iter()
                    .map(|b| {
                        let c = biquad_coeffs(b.filter_type, fs, b.freq, b.gain, b.q).unwrap();
                        db(((c.b0 + z * (c.b1 + z * c.b2)) / (1.0 + z * (c.a1 + z * c.a2))).norm_sqr())
                    })
                    .sum();
                assert!((level - e.eq[i]).abs() < 0.3, "{fs} {f}: {level} {}", e.eq[i]);
            }
        }
    }

    #[test]
    fn needs_both_sides_and_the_treble() {
        let x = speaker(&[]);
        assert!(suggest_treble_eq(&set(&x, &x, 1)[..1], &[], 0.0).is_none());
        let bass: Vec<(f64, f64)> = (0..100).map(|i| (20.0 * 1.05f64.powi(i), 80.0)).collect();
        let text = |side| Measurement { side, data: MeasurementData::Response(bass.clone()) };
        assert!(suggest_treble_eq(&[text(Side::Left), text(Side::Right)], &[], 0.0).is_none());
    }
}
