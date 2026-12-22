use roo_dsp::apply_ultrasonic_fir_zero_phase;
use std::f64::consts::PI;

/// Steady-state gain of the ultrasonic filter for a sine at `freq_hz`.
fn gain_db(sample_rate: f64, mode: &str, freq_hz: f64) -> f64 {
    let n = 32_768usize;
    let mut left: Vec<f64> = (0..n).map(|i| (2.0 * PI * freq_hz * i as f64 / sample_rate).sin()).collect();
    let mut right = left.clone();
    apply_ultrasonic_fir_zero_phase(sample_rate, mode, &mut left, &mut right);
    let mid = &left[n / 4..3 * n / 4];
    let rms = (mid.iter().map(|v| v * v).sum::<f64>() / mid.len() as f64).sqrt();
    20.0 * (rms * std::f64::consts::SQRT_2).max(1e-12).log10()
}

fn main() {
    println!("rooPlayer ultrasonic filter: frequency response (dB)");
    for sample_rate in [44_100.0, 48_000.0, 88_200.0, 96_000.0, 176_400.0, 192_000.0, 352_800.0, 384_000.0] {
        println!("\n{sample_rate} Hz source\n  Frequency (Hz) |      30k |      40k");
        for freq in [1_000.0, 20_000.0, 25_000.0, 30_000.0, 35_000.0, 40_000.0, 50_000.0, 60_000.0, 90_000.0] {
            if freq < sample_rate / 2.0 {
                println!(
                    "  {freq:>14.0} | {:>8.2} | {:>8.2}",
                    gain_db(sample_rate, "30k", freq),
                    gain_db(sample_rate, "40k", freq)
                );
            }
        }
    }
}
