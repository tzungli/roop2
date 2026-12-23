//! Playback speed and voice boost for spoken audio, the same as what podcasts get on this computer.

use std::collections::VecDeque;

use crate::{BiquadType, PeqBand, PeqChain, PeqState};

const HOP_SECS: f64 = 0.020;
const SEARCH_SECS: f64 = 0.010;
/// The rough search looks at every fourth sample only.
const COARSE: usize = 4;

/// Changes the speed but not the pitch (WSOLA): short pieces are taken from the input at the new pace
/// and each is shifted a little, so that it continues the waveform of the piece before.
pub struct TempoStretcher {
    speed: f64,
    hop: usize,
    search: usize,
    l: Vec<f64>,
    r: Vec<f64>,
    /// Where the next piece should begin, as an index into the input that is kept.
    next: f64,
    /// Where the audio would go on without a change of speed.
    natural: usize,
    fade: Vec<f64>,
}

impl TempoStretcher {
    pub fn new(rate: u32, speed: f64) -> Self {
        let hop = ((rate as f64 * HOP_SECS) as usize).max(COARSE);
        let fade = (0..hop).map(|i| 0.5 - 0.5 * (std::f64::consts::PI * (i as f64 + 0.5) / hop as f64).cos()).collect();
        Self {
            speed: speed.clamp(0.5, 3.0),
            hop,
            search: (rate as f64 * SEARCH_SECS) as usize,
            l: Vec::new(),
            r: Vec::new(),
            next: 0.0,
            natural: 0,
            fade,
        }
    }

    pub fn process(&mut self, in_l: &[f64], in_r: &[f64], out_l: &mut Vec<f64>, out_r: &mut Vec<f64>) {
        self.l.extend_from_slice(in_l);
        self.r.extend_from_slice(in_r);
        self.run(out_l, out_r);
    }

    /// The rest of the audio at its end.
    pub fn finish(&mut self, out_l: &mut Vec<f64>, out_r: &mut Vec<f64>) {
        let left = ((self.l.len() as f64 - self.next) / self.speed).max(0.0) as usize;
        let silence = vec![0.0; self.hop * 2 + self.search * 2];
        let from = out_l.len();
        self.process(&silence, &silence, out_l, out_r);
        out_l.truncate(from + left);
        out_r.truncate(from + left);
    }

    fn run(&mut self, out_l: &mut Vec<f64>, out_r: &mut Vec<f64>) {
        loop {
            let at = self.next as usize;
            if self.l.len() < (at + self.search).max(self.natural) + self.hop {
                break;
            }
            let best = self.best_start(at);
            for i in 0..self.hop {
                let (a, b) = (self.natural + i, best + i);
                let w = self.fade[i];
                out_l.push(self.l[a] * (1.0 - w) + self.l[b] * w);
                out_r.push(self.r[a] * (1.0 - w) + self.r[b] * w);
            }
            self.natural = best + self.hop;
            self.next += self.hop as f64 * self.speed;
            let drop = self.natural.min((self.next as usize).saturating_sub(self.search)).min(self.l.len());
            if drop > self.hop * 32 {
                self.l.drain(..drop);
                self.r.drain(..drop);
                self.natural -= drop;
                self.next -= drop as f64;
            }
        }
    }

    fn best_start(&self, at: usize) -> usize {
        let (low, high) = (at.saturating_sub(self.search), at + self.search);
        let coarse = self.best_of((low..=high).step_by(COARSE), COARSE);
        self.best_of(coarse.saturating_sub(COARSE - 1).max(low)..=(coarse + COARSE - 1).min(high), 1)
    }

    /// The start whose samples are most like the natural continuation.
    fn best_of(&self, starts: impl Iterator<Item = usize>, step: usize) -> usize {
        let mut best = (self.natural, f64::NEG_INFINITY);
        for start in starts {
            let (mut dot, mut energy) = (0.0, 1e-9);
            for i in (0..self.hop).step_by(step) {
                let want = self.l[self.natural + i] + self.r[self.natural + i];
                let have = self.l[start + i] + self.r[start + i];
                dot += want * have;
                energy += have * have;
            }
            let score = dot / energy.sqrt();
            if score > best.1 {
                best = (start, score);
            }
        }
        best.0
    }
}

const THRESHOLD_DB: f64 = -22.0;
const KNEE_DB: f64 = 12.0;
const RATIO: f64 = 3.0;
const ATTACK_SECS: f64 = 0.01;
const RELEASE_SECS: f64 = 0.2;
const LOOK_AHEAD_SECS: f64 = 0.006;

/// Removes rumble, lifts the range that makes speech clear and evens out loud and quiet voices.
pub struct VoiceBoost {
    eq: PeqChain,
    state: PeqState,
    delay: VecDeque<(f64, f64)>,
    attack: f64,
    release: f64,
    reduction_db: f64,
    makeup_db: f64,
}

/// How much a level is turned down.
fn reduction(level_db: f64) -> f64 {
    let over = level_db - THRESHOLD_DB;
    let slope = 1.0 - 1.0 / RATIO;
    if over <= 0.0 {
        0.0
    } else if over < KNEE_DB {
        slope * over * over / (2.0 * KNEE_DB)
    } else {
        slope * (over - KNEE_DB / 2.0)
    }
}

impl VoiceBoost {
    pub fn new(rate: u32) -> Self {
        let band = |filter_type, f0, gain_db, q| PeqBand { filter_type, f0, gain_db, q };
        let fs = rate as f64;
        let mut bands = vec![band(BiquadType::Highpass, 80.0, 0.0, 0.707), band(BiquadType::Peaking, 3000.0, 2.2, 1.1)];
        if fs > 16_000.0 {
            bands.push(band(BiquadType::Peaking, 7500.0, -1.2, 2.0));
        }
        let eq = PeqChain::new(fs, 0.0, &bands);
        let per_sample = |secs: f64| 1.0 - (-1.0 / (secs * fs)).exp();
        Self {
            state: eq.create_state(),
            eq,
            delay: vec![(0.0, 0.0); (LOOK_AHEAD_SECS * fs) as usize].into(),
            attack: per_sample(ATTACK_SECS),
            release: per_sample(RELEASE_SECS),
            reduction_db: 0.0,
            makeup_db: 0.6 * reduction(0.0),
        }
    }

    pub fn process(&mut self, left: &mut [f64], right: &mut [f64]) {
        for (l, r) in left.iter_mut().zip(right) {
            let (x, y) = self.eq.process_pair(&mut self.state, *l, *r);
            let target = reduction(20.0 * x.abs().max(y.abs()).max(1e-9).log10());
            let speed = if target > self.reduction_db { self.attack } else { self.release };
            self.reduction_db += (target - self.reduction_db) * speed;
            self.delay.push_back((x, y));
            let (x, y) = self.delay.pop_front().unwrap_or_default();
            let gain = 10f64.powf((self.makeup_db - self.reduction_db) / 20.0);
            (*l, *r) = ((x * gain).clamp(-1.0, 1.0), (y * gain).clamp(-1.0, 1.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 44_100;

    fn sine(freq: f64, amp: f64, secs: f64) -> Vec<f64> {
        (0..(secs * RATE as f64) as usize).map(|i| amp * (std::f64::consts::TAU * freq * i as f64 / RATE as f64).sin()).collect()
    }

    fn rms(x: &[f64]) -> f64 {
        (x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64).sqrt()
    }

    #[test]
    fn speed_changes_the_length_but_not_the_pitch() {
        let input = sine(220.0, 0.5, 10.0);
        for speed in [0.75, 1.25, 1.5, 1.75, 2.0] {
            let mut t = TempoStretcher::new(RATE, speed);
            let (mut l, mut r) = (Vec::new(), Vec::new());
            for part in input.chunks(1152) {
                t.process(part, part, &mut l, &mut r);
            }
            t.finish(&mut l, &mut r);
            let secs = l.len() as f64 / RATE as f64;
            assert!((secs - 10.0 / speed).abs() < 0.05, "{speed}: {secs} s");
            assert!(l == r);

            let body = &l[RATE as usize / 2..l.len() - RATE as usize / 2];
            let crossings = body.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f64;
            let freq = crossings / (body.len() as f64 / RATE as f64);
            assert!((freq - 220.0).abs() < 1.5, "{speed}: {freq} Hz");
            let level = rms(body) / rms(&input);
            assert!((level - 1.0).abs() < 0.02, "{speed}: {level}");
            // A bad joint would be a jump
            let step = body.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f64::max);
            assert!(step < 0.5 * std::f64::consts::TAU * 220.0 / RATE as f64 * 1.5, "{speed}: {step}");
        }
    }

    #[test]
    fn voice_boost_evens_out_levels_and_removes_rumble() {
        let level = |freq: f64, amp: f64| {
            let (mut l, mut r) = (sine(freq, amp, 2.0), sine(freq, amp, 2.0));
            VoiceBoost::new(RATE).process(&mut l, &mut r);
            assert!(l.iter().all(|v| v.abs() <= 1.0));
            20.0 * (rms(&l[RATE as usize..]) * std::f64::consts::SQRT_2).log10()
        };
        let (quiet, loud) = (level(500.0, 0.03), level(500.0, 0.7));
        assert!(quiet > -30.5 + 3.0, "{quiet}");
        assert!(loud - quiet < 20.0, "{loud} {quiet}");
        assert!(level(25.0, 0.03) < quiet - 15.0);
    }
}
