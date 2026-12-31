use std::f64::consts::PI;
use std::time::Instant;
use rustfft::{num_complex::Complex, FftPlanner};
use roo_dsp::{DitherType, DsdModulator, DSD_BLOCK_SIZE, DSD_SAMPLES_PER_BLOCK};

/// 7-term exact-zero-endpoint sin^12 window (<-280 dB sidelobe floor, zero endpoint discontinuity).
fn bh7_window(n: usize) -> Vec<f64> {
    (0..n)
        .map(|i| {
            let s = (PI * i as f64 / n as f64).sin();
            let s2 = s * s;
            let s4 = s2 * s2;
            s4 * s4 * s4
        })
        .collect()
}

struct Metrics {
    name: &'static str,
    snr_20k: f64,
    thd_20k: f64,
    isi_thd_20k: f64,
    sub50_db: f64,
    snr_50k: f64,
    noise_0_10k: f64,
    noise_10_20k: f64,
    noise_20_50k: f64,
    noise_50_100k: f64,
    trans_pct: f64,
    realtime_x: f64,
}

fn measure_one(order: u8, name: &'static str, dsd_rate: u32, amp: f64, num_blocks: usize, fft_n: usize) -> Metrics {
    // Use 352.8 kHz Stage-1 PCM input (matching rooPlayer's actual two-stage DSD pipeline)
    let src_rate = 352_800.0;
    let total_dsd = num_blocks * DSD_SAMPLES_PER_BLOCK;
    let sig_bin = ((1000.0 * fft_n as f64) / dsd_rate as f64).round().max(1.0) as usize;
    let freq = sig_bin as f64 * dsd_rate as f64 / fft_n as f64;
    let src_dec = (dsd_rate as usize / 352_800).max(1);
    let n_src = total_dsd / src_dec + 128;

    let left: Vec<f64> = (0..n_src)
        .map(|i| amp * (2.0 * PI * freq * (i as f64) / src_rate).sin())
        .collect();
    let right = left.clone();

    let mut modulator = DsdModulator::new(order, "precise-linear", DitherType::Gauss, None);
    modulator.set_dsd_rate(dsd_rate);
    let mut out = vec![0u8; num_blocks * 2 * DSD_BLOCK_SIZE];

    // Warmup 4 blocks so companion threads & caches are hot
    let mut warm_out = vec![0u8; 4 * 2 * DSD_BLOCK_SIZE];
    modulator.run_blocks(&left, &right, n_src, 0, 4, src_rate / dsd_rate as f64, &mut warm_out);

    let t0 = Instant::now();
    modulator.run_blocks(&left, &right, n_src, 0, num_blocks, src_rate / dsd_rate as f64, &mut out);
    let elapsed_s = t0.elapsed().as_secs_f64();
    let audio_s = total_dsd as f64 / dsd_rate as f64;
    let realtime_x = audio_s / elapsed_s;

    let mut bits = Vec::with_capacity(total_dsd);
    let mut transitions = 0usize;
    let mut prev_b = 0.0f64;
    for b in 0..num_blocks {
        let off = b * 2 * DSD_BLOCK_SIZE;
        for i in 0..DSD_BLOCK_SIZE {
            let byte = out[off + i];
            for bit in 0..8 {
                let v = if (byte >> bit) & 1 == 1 { 1.0 } else { -1.0 };
                if !bits.is_empty() && v != prev_b {
                    transitions += 1;
                }
                prev_b = v;
                bits.push(v);
            }
        }
    }
    let trans_pct = 100.0 * transitions as f64 / bits.len().saturating_sub(1).max(1) as f64;

    let start = bits.len() - fft_n;
    let win = bh7_window(fft_n);
    let mut planner = FftPlanner::<f64>::new();
    let fft = planner.plan_fft_forward(fft_n);
    let mut buf: Vec<Complex<f64>> = (0..fft_n)
        .map(|i| Complex::new(bits[start + i] * win[i], 0.0))
        .collect();
    fft.process(&mut buf);

    // Physical 1-bit DAC switch asymmetry simulation: 0.1% (1e-3) edge charge mismatch on 0<->1 transitions
    const ISI_EPS: f64 = 1.0e-3;
    let mut isi_buf: Vec<Complex<f64>> = (0..fft_n)
        .map(|i| {
            let idx = start + i;
            let cur = bits[idx];
            let prv = if idx > 0 { bits[idx - 1] } else { cur };
            let edge = if cur != prv { ISI_EPS } else { 0.0 };
            Complex::new((cur + edge) * win[i], 0.0)
        })
        .collect();
    fft.process(&mut isi_buf);

    let df = dsd_rate as f64 / fft_n as f64;
    let bin_of = |hz: f64| -> usize { ((hz / df).floor() as usize).min(fft_n / 2 - 1) };

    let b_sub_min = 4usize; // clear of DC window mainlobe (sin^12 half-width = 6 bins, DC=0)
    let b_20 = (20.0 / df).ceil() as usize;
    let b_50 = (50.0 / df).floor() as usize;
    let b_100 = bin_of(100.0).max(7);
    let b_10k = bin_of(10_000.0);
    let b_20k = bin_of(20_000.0);
    let b_30k = bin_of(30_000.0);
    let b_40k = bin_of(40_000.0);
    let b_50k = bin_of(50_000.0);
    let b_100k = bin_of(100_000.0);

    let mut sig_p = 0.0;
    let mut harm_p = 0.0;
    let mut isi_sig_p = 0.0;
    let mut isi_harm_p = 0.0;
    let mut p_sub50 = 0.0;
    let mut p_0_10 = 0.0;
    let mut p_10_20 = 0.0;
    let mut p_20_30 = 0.0;
    let mut p_30_40 = 0.0;
    let mut p_40_50 = 0.0;
    let mut p_50_100 = 0.0;

    for b in 7..=b_100 {
        if (b as isize - sig_bin as isize).abs() > 7 {
            p_sub50 += buf[b].norm_sqr();
        }
    }
    let _ = (b_sub_min, b_50);

    for b in b_20..=b_100k {
        let p = buf[b].norm_sqr();
        let ip = isi_buf[b].norm_sqr();
        if (b as isize - sig_bin as isize).abs() <= 7 {
            sig_p += p;
            isi_sig_p += ip;
            continue;
        }
        let mut is_h = false;
        if b <= b_20k {
            for h in 2..=19 {
                let hb = h * sig_bin;
                if hb <= b_20k && (b as isize - hb as isize).abs() <= 4 {
                    harm_p += p;
                    isi_harm_p += ip;
                    is_h = true;
                    break;
                }
            }
        }
        if is_h {
            continue;
        }
        if b <= b_10k {
            p_0_10 += p;
        } else if b <= b_20k {
            p_10_20 += p;
        } else if b <= b_30k {
            p_20_30 += p;
        } else if b <= b_40k {
            p_30_40 += p;
        } else if b <= b_50k {
            p_40_50 += p;
        } else {
            p_50_100 += p;
        }
    }

    let p_0_20 = p_0_10 + p_10_20;
    let p_20_50 = p_20_30 + p_30_40 + p_40_50;
    let p_0_50 = p_0_20 + p_20_50;

    let rel_db = |p: f64| 10.0 * (p / sig_p.max(1e-35)).max(1e-35).log10();

    Metrics {
        name,
        snr_20k: 10.0 * (sig_p / p_0_20.max(1e-35)).log10(),
        thd_20k: rel_db(harm_p),
        isi_thd_20k: 10.0 * (isi_harm_p / isi_sig_p.max(1e-35)).max(1e-35).log10(),
        sub50_db: rel_db(p_sub50),
        snr_50k: 10.0 * (sig_p / p_0_50.max(1e-35)).log10(),
        noise_0_10k: rel_db(p_0_10),
        noise_10_20k: rel_db(p_10_20),
        noise_20_50k: rel_db(p_20_50),
        noise_50_100k: rel_db(p_50_100),
        trans_pct,
        realtime_x,
    }
}

fn main() {
    let modulators = [
        (5u8, "SDM-5"),
        (7u8, "SDM-7"),
        (55u8, "EC-5 Ultra"),
        (75u8, "EC-7 Ultra"),
        (72u8, "MASH-7"),
        (73u8, "CASCADE-7"),
    ];
    let rates = [
        (2_822_400u32, "DSD64", 18usize, 262_144usize),
        (5_644_800u32, "DSD128", 34usize, 524_288usize),
        (11_289_600u32, "DSD256", 66usize, 1_048_576usize),
        (22_579_200u32, "DSD512", 132usize, 2_097_152usize),
    ];

    for (amp, level_label) in [(0.501187, "-6 dBFS"), (0.707946, "-3 dBFS")] {
        println!("\n==================== Test Level: 1 kHz @ {} ====================", level_label);
        for &(rate, rname, blocks, fft_n) in &rates {
            println!("\n--- {} ({} Hz, FFT={}) ---", rname, rate, fft_n);
            println!(
                "{:<11} | {:>9} | {:>9} | {:>9} | {:>9} | {:>9} | {:>9} | {:>9} | {:>9} | {:>9} | {:>6} | {:>7}",
                "Modulator", "0-20k SNR", "THD(dB)", "ISI-THD", "Sub-50Hz", "0-50k SNR", "0-10k", "10-20k", "20-50k", "50-100k", "Trans%", "Speed"
            );
            for &(order, mname) in &modulators {
                let m = measure_one(order, mname, rate, amp, blocks, fft_n);
                println!(
                    "{:<11} | {:>8.2}dB | {:>8.2}dB | {:>8.2}dB | {:>8.2}dB | {:>8.2}dB | {:>8.2}dB | {:>8.2}dB | {:>8.2}dB | {:>8.2}dB | {:>5.1}% | {:>6.1}x",
                    m.name, m.snr_20k, m.thd_20k, m.isi_thd_20k, m.sub50_db, m.snr_50k,
                    m.noise_0_10k, m.noise_10_20k,
                    m.noise_20_50k, m.noise_50_100k, m.trans_pct, m.realtime_x
                );
            }
        }
    }
}
