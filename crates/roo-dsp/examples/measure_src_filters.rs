//! Measures every sample rate conversion filter with the code that playback uses.
//!
//! cargo run --release -p roo-dsp --example measure_src_filters

use roo_dsp::{fir_upsample_range_stereo, sinc_long_preset_for_phase, FirFilter, SincMFftResampler, REGISTRY};
use rustfft::{num_complex::Complex, FftPlanner};
use std::f64::consts::PI;
use std::sync::Arc;
use std::time::Instant;

const SRC: f64 = 44_100.0;

enum Engine {
    Fir(Arc<FirFilter>),
    Fft(Box<SincMFftResampler>),
}

impl Engine {
    /// The same choice as `StageResampler::build` in roo-streamer
    fn new(id: &str, out: f64) -> Self {
        sinc_long_preset_for_phase(id)
            .and_then(|p| SincMFftResampler::new_with_preset(out, SRC, p))
            .map(|r| Self::Fft(Box::new(r)))
            .unwrap_or_else(|| Self::Fir(REGISTRY.build_filter_arc(out, SRC, id).unwrap()))
    }

    fn run(&self, l: &[f64], r: &[f64], ratio: f64, start: usize, end: usize) -> (Vec<f64>, Vec<f64>) {
        match self {
            Self::Fir(f) => fir_upsample_range_stereo(l, r, f, ratio, start, end),
            Self::Fft(e) => e.upsample_range_stereo(l, r, start, end),
        }
    }

    /// Input samples on either side of the peak
    fn reach(&self) -> f64 {
        match self {
            Self::Fir(f) => f.hi.max(-f.lo) as f64 / f.ratio,
            Self::Fft(e) => e.reach() as f64,
        }
    }
}

fn db(x: f64) -> f64 {
    20.0 * x.abs().max(1e-20).log10()
}

fn main() {
    let ids: Vec<(String, String)> = REGISTRY.list().into_iter().map(|d| (d.id, d.label)).collect();

    println!("44.1 kHz -> 176.4 kHz, from the impulse response of the running engine (dB)");
    println!(
        "{:<18} {:>10} {:>10} {:>10} {:>9} {:>9} {:>9} {:>10} {:>10}",
        "id", "error<=20k", "20k", "21k", "22.05k", "24k", "30k", "max>22.05k", "DC gain"
    );
    let mut time_rows = Vec::new();
    for (id, _) in &ids {
        let engine = Engine::new(id, SRC * 4.0);
        let n_in = 1usize << 17;
        let n = n_in * 4;
        let mid = n_in / 2;
        let mut x = vec![0.0; n_in];
        x[mid] = 1.0;
        let (h, _) = engine.run(&x, &x, 4.0, 0, n);

        let mut spec: Vec<Complex<f64>> = h.iter().map(|&v| Complex::new(v, 0.0)).collect();
        FftPlanner::new().plan_fft_forward(n).process(&mut spec);
        let mag: Vec<f64> = spec[..=n / 2].iter().map(|c| c.norm() / 4.0).collect();
        let bin = |hz: f64| (hz / (SRC * 4.0) * n as f64).round() as usize;
        let at = |hz: f64| db(mag[bin(hz)]);
        let error = mag[..=bin(20_000.0)].iter().fold(0.0f64, |m, v| m.max((v - 1.0).abs()));
        let image = mag[bin(22_050.0)..].iter().cloned().fold(0.0, f64::max);

        let ones = vec![1.0; n_in];
        let (dc, _) = engine.run(&ones, &ones, 4.0, n / 2, n / 2 + 4096);
        let dc_error = dc.iter().fold(0.0f64, |m, v| m.max((v - 1.0).abs()));
        println!(
            "{:<18} {:>10.1} {:>10.6} {:>10.6} {:>9.1} {:>9.1} {:>9.1} {:>10.1} 1 +- {:.0e}",
            id, db(error), at(20_000.0), at(21_000.0), at(22_050.0), at(24_000.0), at(30_000.0), db(image), dc_error
        );

        let peak = (0..n).max_by(|&a, &b| h[a].abs().total_cmp(&h[b].abs())).unwrap();
        let ring = |rel: f64| {
            let limit = h[peak].abs() * rel;
            let first = h.iter().position(|v| v.abs() > limit).unwrap();
            let last = h.iter().rposition(|v| v.abs() > limit).unwrap();
            ((peak - first) as f64 / (SRC * 4.0) * 1e3, (last - peak) as f64 / (SRC * 4.0) * 1e3)
        };
        let below = |level: f64| {
            let k = mag.iter().position(|&m| db(m) < level).unwrap();
            k as f64 / n as f64 * SRC * 4.0
        };
        let delay = (peak as f64 - (mid * 4) as f64) / (SRC * 4.0) * 1e3 + engine.reach() / SRC * 1e3;
        time_rows.push((id, ring(1e-3), ring(1e-5), below(-0.1), below(-3.0), below(-100.0), delay));
    }

    println!("\nImpulse response before/after the peak (ms), and roll-off (Hz)");
    println!(
        "{:<18} {:>15} {:>15} {:>8} {:>8} {:>8} {:>10}",
        "id", "above -60 dB", "above -100 dB", "-0.1 dB", "-3 dB", "-100 dB", "delay ms"
    );
    for (id, a, b, f01, f3, f100, delay) in time_rows {
        println!(
            "{:<18} {:>7.3}/{:<7.3} {:>7.3}/{:<7.3} {:>8.0} {:>8.0} {:>8.0} {:>10.2}",
            id, a.0, a.1, b.0, b.1, f01, f3, f100, delay
        );
    }

    // Tones up to 19.9 kHz with a known continuous waveform, so the right answer is exact
    let tones: Vec<(f64, f64, f64)> = (0..60)
        .map(|k| {
            let k = k as f64;
            (40.0 * (19_900.0f64 / 40.0).powf(k / 59.0), 0.5 / (1.0 + 0.35 * k), k * 2.399)
        })
        .collect();
    let norm: f64 = 0.5 / tones.iter().map(|t| t.1).sum::<f64>();
    let wave = |t: f64| -> f64 { tones.iter().map(|&(f, a, p)| a * (2.0 * PI * f * t + p).sin()).sum::<f64>() * norm };

    println!("\n60 tones, 40 Hz to 19.9 kHz, peak below -6 dBFS: RMS error against the exact waveform (dBFS)");
    println!("and stereo cost at 352.8 kHz, the first stage of DSD128 to DSD512, on one core");
    println!("{:<18} {:>10} {:>10} {:>10} {:>16} {:>12}", "id", "to 352.8k", "to 384k", "to 48k", "% of one core", "build ms");
    let n_in = 220_500usize;
    let l: Vec<f64> = (0..n_in).map(|i| wave(i as f64 / SRC)).collect();
    let r: Vec<f64> = l.iter().map(|v| -v).collect();
    for (id, _) in &ids {
        // Minimum and intermediate phases shift the tones, so there is no zero-lag waveform to compare with
        let linear = !id.ends_with("-min") && !id.ends_with("-mp") && !id.ends_with("-mid");
        let mut cells = Vec::new();
        for out in [352_800.0, 384_000.0, 48_000.0] {
            let ratio = out / SRC;
            let start = (2.4 * out) as usize;
            let count = 20_000;
            let (y, _) = Engine::new(id, out).run(&l, &r, ratio, start, start + count);
            let e: f64 = y.iter().enumerate().map(|(i, v)| (v - wave((start + i) as f64 / out)).powi(2)).sum();
            cells.push(if linear { format!("{:.1}", db((e / count as f64).sqrt())) } else { "-".into() });
        }

        let t = Instant::now();
        let engine = Engine::new(id, 352_800.0);
        let build = t.elapsed().as_secs_f64() * 1e3;
        let (start, secs) = (352_800usize, 2usize);
        let mut best = f64::MAX;
        for _ in 0..3 {
            let t = Instant::now();
            // The FIR code goes multi-threaded from 2048 samples up
            let step = if matches!(engine, Engine::Fir(_)) { 2000 } else { 352_800 };
            for s in (start..start + secs * 352_800).step_by(step) {
                std::hint::black_box(engine.run(&l, &r, 8.0, s, s + step));
            }
            best = best.min(t.elapsed().as_secs_f64());
        }
        let threads = if matches!(engine, Engine::Fft(_)) { " (wall time)" } else { "" };
        println!(
            "{:<18} {:>10} {:>10} {:>10} {:>15.2}% {:>12.1}{}",
            id, cells[0], cells[1], cells[2], best / secs as f64 * 100.0, build, threads
        );
    }
}
