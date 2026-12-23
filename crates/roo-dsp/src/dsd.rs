use std::f64::consts::PI;
use serde::{Deserialize, Serialize};
use crate::fir::{fir_sample, interpolate_linear, interpolate_minimum, FirFilter, PolyphaseBank};
pub use crate::dither::{DitherType, DsdChannelDither, DsdDitherer, Xoshiro256PlusPlus};

pub const DSD_BLOCK_SIZE: usize = 4096;
pub const DSD_SAMPLES_PER_BLOCK: usize = DSD_BLOCK_SIZE * 8; // 32768 samples per channel block

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DsdMode {
    Dsd64,
    Dsd128,
    Dsd256,
    Dsd512,
}

impl DsdMode {
    pub fn carrier_rate(&self, base_rate: u32) -> u32 {
        let multiplier = match self {
            DsdMode::Dsd64 => 64,
            DsdMode::Dsd128 => 128,
            DsdMode::Dsd256 => 256,
            DsdMode::Dsd512 => 512,
        };
        let base = if base_rate % 48000 == 0 { 48000 } else { 44100 };
        base * multiplier
    }

    pub fn rate_hz(&self) -> u32 {
        match self {
            DsdMode::Dsd64 => 2822400,
            DsdMode::Dsd128 => 5644800,
            DsdMode::Dsd256 => 11289600,
            DsdMode::Dsd512 => 22579200,
        }
    }
}

pub fn get_dsd_rate_for_family(mode: &str, base_48k: bool) -> u32 {
    let mult = match mode.trim().to_ascii_lowercase().as_str() {
        "dsd128" => 128,
        "dsd256" => 256,
        "dsd512" => 512,
        _ => 64,
    };
    let base = if base_48k { 48_000 } else { 44_100 };
    base * mult
}

pub fn get_dsd_rate(mode: &str) -> u32 {
    get_dsd_rate_for_family(mode, false)
}

pub const CIFFR_5_C: [f64; 5] = [0.5, 0.5, 0.4, 0.3, 0.15];
pub const CIFFR_5_SCALE: f64 = 0.50;
pub const CIFFR_5_CLAMP: f64 = 6.0;

#[derive(Clone, Copy)]
pub struct Ciff5Coeffs {
    pub g1: f64,
    pub g2: f64,
    pub a: [f64; 5],
}

pub fn get_ciff5_params(inv_ratio: f64) -> Ciff5Coeffs {
    get_ciff5_params_for_osr(1.0 / inv_ratio)
}

pub fn get_ciff5_params_for_osr(ratio: f64) -> Ciff5Coeffs {
    if ratio >= 384.0 {
        // dsd512
        Ciff5Coeffs {
            g1: 2.6753e-5,
            g2: 1.8678e-4,
            a: [1.167550, 0.882446, 0.571927, 0.330361, 0.211115],
        }
    } else if ratio >= 192.0 {
        // dsd256
        Ciff5Coeffs {
            g1: 1.0701e-4,
            g2: 7.4710e-4,
            a: [1.167598, 0.882338, 0.571526, 0.329978, 0.210111],
        }
    } else if ratio >= 96.0 {
        // dsd128
        Ciff5Coeffs {
            g1: 4.2805e-4,
            g2: 2.9883e-3,
            a: [1.167792, 0.881907, 0.569920, 0.328447, 0.206106],
        }
    } else {
        // dsd64
        Ciff5Coeffs {
            g1: 1.7121e-3,
            g2: 1.1952e-2,
            a: [1.168565, 0.880190, 0.563485, 0.322320, 0.190215],
        }
    }
}

pub const CIFFR_7_C: [f64; 7] = [0.4, 0.4, 0.3, 0.3, 0.2, 0.2, 0.1];
pub const CIFFR_7_SCALE: f64 = 0.48;
pub const CIFFR_7_CLAMP: f64 = 8.0;

#[derive(Clone, Copy)]
pub struct Ciff7Coeffs {
    pub g1: f64,
    pub g2: f64,
    pub g3: f64,
    pub a: [f64; 7],
    pub leak: f64,
}

pub fn get_ciff7_params(inv_ratio: f64) -> Ciff7Coeffs {
    get_ciff7_params_for_osr(1.0 / inv_ratio)
}

pub fn get_ciff7_params_for_osr(ratio: f64) -> Ciff7Coeffs {
    if ratio >= 384.0 {
        // dsd512
        Ciff7Coeffs {
            g1: 1.9437e-5,
            g2: 9.4667e-5,
            g3: 2.9441e-4,
            a: [1.388919, 1.223895, 1.003589, 0.595969, 0.380464, 0.162117, 0.072051],
            leak: 0.999999,
        }
    } else if ratio >= 192.0 {
        // dsd256
        Ciff7Coeffs {
            g1: 7.7748e-5,
            g2: 3.7867e-4,
            g3: 1.1776e-3,
            a: [1.389009, 1.223628, 1.002543, 0.594685, 0.378470, 0.161060, 0.070423],
            leak: 0.999999,
        }
    } else if ratio >= 96.0 {
        // dsd128
        Ciff7Coeffs {
            g1: 3.1099e-4,
            g2: 1.5146e-3,
            g3: 4.7103e-3,
            a: [1.389371, 1.222558, 0.998359, 0.589548, 0.370519, 0.156853, 0.064007],
            leak: 0.999999,
        }
    } else {
        // dsd64
        Ciff7Coeffs {
            g1: 1.2439e-3,
            g2: 6.0581e-3,
            g3: 1.8839e-2,
            a: [1.390815, 1.218295, 0.981571, 0.568986, 0.339084, 0.140386, 0.039812],
            leak: 0.999999,
        }
    }
}

/// High-H_inf (H_inf = 1.88) CIFF-5 NTF coefficients dedicated to ASDM5EC M-algorithm Trellis modulator.
/// Greedy 1-bit quantizers diverge at this aggressive NTF, whereas our 32-step M=4 AVX2 Trellis
/// with dual-stage state energy regularization keeps it unconditionally stable even at 0 dBFS.
pub fn get_asdm5ec_params_for_osr(ratio: f64) -> Ciff5Coeffs {
    if ratio >= 384.0 {
        // dsd512
        Ciff5Coeffs {
            g1: 2.245248e-5,
            g2: 1.695662e-4,
            a: [1.434143, 1.452935, 1.320624, 1.108829, 1.093854],
        }
    } else if ratio >= 192.0 {
        // dsd256
        Ciff5Coeffs {
            g1: 8.980970e-5,
            g2: 6.782604e-4,
            a: [1.434172, 1.452893, 1.320277, 1.108385, 1.091812],
        }
    } else if ratio >= 96.0 {
        // dsd128
        Ciff5Coeffs {
            g1: 3.592356e-4,
            g2: 2.712973e-3,
            a: [1.434289, 1.452725, 1.318891, 1.106610, 1.083653],
        }
    } else {
        // dsd64
        Ciff5Coeffs {
            g1: 1.436891e-3,
            g2: 1.085079e-2,
            a: [1.434756, 1.452053, 1.313343, 1.099502, 1.051106],
        }
    }
}

/// CIFF-5 NTF and terminal cost of the EC-5 Ultra modulator (`order = 55`, H_inf = 1.86).
/// Keeps the notches of EC-5 in the audio band (10.9 kHz / 18.3 kHz) and lowers the noise with
/// a stronger NTF, which stays stable because the trellis ranks its paths with [`TerminalCost`].
/// Poles, notches and terminal cost were optimised together on the measured noise of the output bits with music,
/// tones and overloads.
pub fn get_asdm5ec_super512_params_for_osr(ratio: f64) -> (Ciff5Coeffs, TerminalCost<5>) {
    if ratio >= 384.0 {
        // dsd512
        let p = Ciff5Coeffs {
            g1: 2.314086e-5,
            g2: 1.727497e-4,
            a: [1.476273, 1.143898, 1.443468, 0.556438, 1.535153],
        };
        let terminal = TerminalCost {
            w: [
                [7.416916, 6.183784, 4.844527, 2.731201, 3.643603],
                [0.810953, 3.090492, 4.446254, 2.600235, 5.427743],
            ],
            b: [3.708462, 0.405477],
            free: [5.654061, 2.932277],
        };
        (p, terminal)
    } else if ratio >= 192.0 {
        // dsd256
        let p = Ciff5Coeffs {
            g1: 9.256321e-5,
            g2: 6.909942e-4,
            a: [1.476773, 1.144680, 1.445096, 0.557084, 1.537086],
        };
        let terminal = TerminalCost {
            w: [
                [7.419636, 6.185463, 4.848151, 2.732770, 3.647596],
                [0.815438, 3.094864, 4.453937, 2.604400, 5.438641],
            ],
            b: [3.709822, 0.407719],
            free: [5.642650, 2.907582],
        };
        (p, terminal)
    } else if ratio >= 96.0 {
        // dsd128
        let p = Ciff5Coeffs {
            g1: 3.702494e-4,
            g2: 2.763905e-3,
            a: [1.478769, 1.147808, 1.451621, 0.559678, 1.544847],
        };
        let terminal = TerminalCost {
            w: [
                [7.429962, 6.203530, 4.867415, 2.744176, 3.658530],
                [0.813694, 3.099411, 4.469049, 2.612764, 5.456997],
            ],
            b: [3.714985, 0.406847],
            free: [5.651616, 2.925978],
        };
        (p, terminal)
    } else {
        // dsd64
        let p = Ciff5Coeffs {
            g1: 1.480943e-3,
            g2: 1.105448e-2,
            a: [1.482903, 1.153478, 1.460985, 0.562286, 1.541802],
        };
        let terminal = TerminalCost {
            w: [
                [7.442440, 6.220012, 4.881799, 2.740500, 3.623454],
                [0.812483, 3.104261, 4.487334, 2.608794, 5.424849],
            ],
            b: [3.721224, 0.406242],
            free: [5.667273, 2.921530],
        };
        (p, terminal)
    }
}

/// High-H_inf (H_inf = 1.78) CIFF-7 NTF coefficients dedicated to ASDM7EC M-algorithm Trellis modulator.
/// Enables deep 7th-order noise shaping (~21 dB lower audio-band NTF floor than H_inf=1.50),
/// remaining rock-solid stable even at 0 dBFS full-scale input.
pub fn get_asdm7ec_params_for_osr(ratio: f64) -> Ciff7Coeffs {
    if ratio >= 384.0 {
        // dsd512
        Ciff7Coeffs {
            g1: 1.700599e-5,
            g2: 8.515906e-5,
            g3: 2.790184e-4,
            a: [1.710978, 2.011336, 2.278203, 1.907427, 1.745530, 1.084353, 0.722267],
            leak: 0.999999,
        }
    } else if ratio >= 192.0 {
        // dsd256
        Ciff7Coeffs {
            g1: 6.802387e-5,
            g2: 3.406348e-4,
            g3: 1.116066e-3,
            a: [1.711037, 2.011212, 2.277294, 1.905833, 1.741688, 1.081467, 0.715273],
            leak: 0.999999,
        }
    } else if ratio >= 96.0 {
        // dsd128
        Ciff7Coeffs {
            g1: 2.720941e-4,
            g2: 1.362516e-3,
            g3: 4.464138e-3,
            a: [1.711274, 2.010715, 2.273657, 1.899451, 1.726334, 1.069939, 0.687462],
            leak: 0.999999,
        }
    } else {
        // dsd64
        Ciff7Coeffs {
            g1: 1.088354e-3,
            g2: 5.449693e-3,
            g3: 1.785456e-2,
            a: [1.712221, 2.008736, 2.259085, 1.873889, 1.665155, 1.024164, 0.578791],
            leak: 0.999999,
        }
    }
}

/// CIFF-7 NTF and terminal cost of the EC-7 Ultra modulator (`order = 75`, H_inf = 1.85).
/// Same approach as [`get_asdm5ec_super512_params_for_osr`], with the three notches
/// in the audio band.
pub fn get_asdm7ec_super512_params_for_osr(ratio: f64) -> (Ciff7Coeffs, TerminalCost<7>) {
    if ratio >= 384.0 {
        // dsd512
        let p = Ciff7Coeffs {
            g1: 1.560771e-5,
            g2: 8.514199e-5,
            g3: 2.754698e-4,
            a: [1.698021, 1.932226, 2.359742, 1.691829, 1.757485, 0.840828, 1.186154],
            leak: 0.999999,
        };
        let terminal = TerminalCost {
            w: [
                [27.997084, 29.042265, 28.717284, 19.899499, 16.677424, 8.546941, 8.529664],
                [3.113464, 15.404388, 24.475066, 20.367397, 20.731335, 10.987636, 13.490645],
            ],
            b: [11.198845, 1.245387],
            free: [16.899422, 8.606800],
        };
        (p, terminal)
    } else if ratio >= 192.0 {
        // dsd256
        let p = Ciff7Coeffs {
            g1: 6.243076e-5,
            g2: 3.405665e-4,
            g3: 1.101871e-3,
            a: [1.698883, 1.934295, 2.363504, 1.695009, 1.759966, 0.842087, 1.186087],
            leak: 0.999999,
        };
        let terminal = TerminalCost {
            w: [
                [28.009425, 29.060477, 28.743826, 19.919760, 16.683047, 8.551440, 8.512988],
                [3.128292, 15.431931, 24.519898, 20.403686, 20.757107, 11.000362, 13.483878],
            ],
            b: [11.203781, 1.251318],
            free: [16.876719, 8.552989],
        };
        (p, terminal)
    } else if ratio >= 96.0 {
        // dsd128
        let p = Ciff7Coeffs {
            g1: 2.497219e-4,
            g2: 1.362243e-3,
            g3: 4.407364e-3,
            a: [1.702280, 1.942450, 2.378325, 1.707522, 1.769565, 0.846933, 1.185429],
            leak: 0.999999,
        };
        let terminal = TerminalCost {
            w: [
                [28.062443, 29.176427, 28.902640, 20.039315, 16.734890, 8.584503, 8.457378],
                [3.117251, 15.458106, 24.625097, 20.504228, 20.823158, 11.033183, 13.431801],
            ],
            b: [11.224989, 1.246902],
            free: [16.900840, 8.599895],
        };
        (p, terminal)
    } else {
        // dsd64
        let p = Ciff7Coeffs {
            g1: 9.988688e-4,
            g2: 5.448600e-3,
            g3: 1.762752e-2,
            a: [1.715089, 1.973319, 2.434438, 1.754647, 1.803254, 0.863544, 1.177134],
            leak: 0.999999,
        };
        let terminal = TerminalCost {
            w: [
                [28.259857, 29.585041, 29.467682, 20.459195, 16.881940, 8.680890, 8.191503],
                [3.116775, 15.606362, 25.067865, 20.901875, 21.068405, 11.144425, 13.198658],
            ],
            b: [11.303954, 1.246711],
            free: [17.000320, 8.621740],
        };
        (p, terminal)
    }
}

pub fn build_dsf_header(total_file_bytes: u64, dsd_rate: u32, total_samples_per_channel: u64, block_size: u32) -> Vec<u8> {
    let mut header = vec![0u8; 92];

    // 1. 'DSD ' Chunk (28 bytes)
    header[0..4].copy_from_slice(b"DSD ");
    header[4..12].copy_from_slice(&28u64.to_le_bytes());
    header[12..20].copy_from_slice(&total_file_bytes.to_le_bytes());
    header[20..28].copy_from_slice(&0u64.to_le_bytes()); // metadata offset

    // 2. 'fmt ' Chunk (52 bytes)
    header[28..32].copy_from_slice(b"fmt ");
    header[32..40].copy_from_slice(&52u64.to_le_bytes());
    header[40..44].copy_from_slice(&1u32.to_le_bytes()); // format version = 1
    header[44..48].copy_from_slice(&0u32.to_le_bytes()); // format id = 0 (raw DSD)
    header[48..52].copy_from_slice(&2u32.to_le_bytes()); // channel type = 2 (stereo)
    header[52..56].copy_from_slice(&2u32.to_le_bytes()); // num channels = 2
    header[56..60].copy_from_slice(&dsd_rate.to_le_bytes()); // sample rate
    header[60..64].copy_from_slice(&1u32.to_le_bytes()); // bits per sample = 1
    header[64..72].copy_from_slice(&total_samples_per_channel.to_le_bytes());
    header[72..76].copy_from_slice(&block_size.to_le_bytes()); // block size = 4096
    header[76..80].copy_from_slice(&0u32.to_le_bytes()); // reserved

    // 3. 'data' Chunk (12 bytes)
    header[80..84].copy_from_slice(b"data");
    let data_chunk_size = 12u64 + (total_file_bytes.saturating_sub(92));
    header[84..92].copy_from_slice(&data_chunk_size.to_le_bytes());

    header
}

/// Zero-phase 129-tap Kaiser-windowed (`beta = 11.5`) linear-phase FIR ultrasonic noise
/// protection filter (`30k / 40k`; the retired `20k / 50k` map to these). Preserves flat 0..20 kHz passband with
/// 0° phase distortion while suppressing high-frequency noise by > 100 dB.
pub fn apply_ultrasonic_fir_zero_phase(
    sample_rate: f64,
    mode: &str,
    left: &mut [f64],
    right: &mut [f64],
) {
    let fc = match mode.trim().to_ascii_lowercase().as_str() {
        "20k" | "30k" => 30_000.0,
        "40k" | "50k" => 40_000.0,
        _ => return,
    };
    if sample_rate <= 0.0 || fc >= 0.48 * sample_rate {
        return;
    }
    let n = left.len().min(right.len());
    if n == 0 {
        return;
    }

    const HALF: isize = 64;
    const TAPS: usize = 129;
    const BETA: f64 = 11.5;
    let key = (sample_rate.round() as u32, fc.round() as u32);
    static ULTRASONIC_FIR_CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(u32, u32), [f64; TAPS]>>,
    > = std::sync::OnceLock::new();
    let cache = ULTRASONIC_FIR_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let h = {
        let mut guard = cache.lock().unwrap();
        if let Some(&cached) = guard.get(&key) {
            cached
        } else {
            let i0_beta = crate::fir::bessel_i0(BETA);
            let norm_fc = fc / sample_rate;
            let mut taps = [0.0f64; TAPS];
            let mut sum = 0.0f64;
            for (idx, m) in (-HALF..=HALF).enumerate() {
                let mf = m as f64;
                let sinc = if m == 0 {
                    2.0 * norm_fc
                } else {
                    let arg = 2.0 * PI * norm_fc * mf;
                    arg.sin() / (PI * mf)
                };
                let u = mf / (HALF as f64);
                let w = crate::fir::bessel_i0(BETA * (1.0 - u * u).max(0.0).sqrt()) / i0_beta;
                let v = sinc * w;
                taps[idx] = v;
                sum += v;
            }
            if sum.abs() > 1e-12 {
                let inv = 1.0 / sum;
                for v in &mut taps {
                    *v *= inv;
                }
            }
            if guard.len() > 64 {
                guard.clear();
            }
            guard.insert(key, taps);
            taps
        }
    };

    let src_l = left[..n].to_vec();
    let src_r = right[..n].to_vec();
    let last = (n - 1) as isize;
    let h_usize = HALF as usize;
    for i in 0..n {
        if i >= h_usize && i + h_usize < n {
            let wl = &src_l[i - h_usize..=i + h_usize];
            let wr = &src_r[i - h_usize..=i + h_usize];
            let (al, ar) = crate::fir::polyphase_dot_product_stereo(wl, wr, &h);
            left[i] = al;
            right[i] = ar;
        } else {
            let mut al = 0.0f64;
            let mut ar = 0.0f64;
            let ii = i as isize;
            for (idx, m) in (-HALF..=HALF).enumerate() {
                let s_idx = (ii + m).clamp(0, last) as usize;
                let w = h[idx];
                al += src_l[s_idx] * w;
                ar += src_r[s_idx] * w;
            }
            left[i] = al;
            right[i] = ar;
        }
    }
}

pub const EC_BEAM_WIDTH: usize = 4;
pub const EC_TRACEBACK: u32 = 32;

/// Integrator level that a stable trellis modulator does not reach.
const TRELLIS_STATE_LIMIT: f64 = 4.0;

/// Terminal cost of the Ultra modulators (`order = 55 / 75`), one row per direction: `N` weights for the
/// updated integrators, the weight of the integrator input and the free range.
///
/// The accumulated error of a path says nothing about where its integrators are heading. Each candidate is
/// therefore ranked by its error plus `sum(max(|row . state| - free, 0)^2)`. The rows are the two directions
/// that dominate the energy the loop still has to work off. The cost is zero in normal operation, so it
/// does not colour the noise, and paths on their way to an overload lose early. That is what allows
/// a stronger noise shaper than the EC versions with the same four paths.
#[derive(Clone, Copy)]
pub struct TerminalCost<const N: usize> {
    pub w: [[f64; N]; 2],
    pub b: [f64; 2],
    pub free: [f64; 2],
}

#[derive(Clone, Copy)]
struct TrellisPath5 {
    s1: f64, s2: f64, s3: f64, s4: f64, s5: f64, y: f64,
    cost: f64,
    bits: u64,
}

impl TrellisPath5 {
    fn init_beam() -> [Self; EC_BEAM_WIDTH] {
        let dummy = Self {
            s1: 0.0, s2: 0.0, s3: 0.0, s4: 0.0, s5: 0.0, y: 0.0,
            cost: 1e30,
            bits: 0xAAAA_AAAA_AAAA_AAAA,
        };
        let mut beam = [dummy; EC_BEAM_WIDTH];
        beam[0].cost = 0.0;
        beam
    }
}

#[derive(Clone, Copy)]
struct TrellisPath7 {
    s1: f64, s2: f64, s3: f64, s4: f64, s5: f64, s6: f64, s7: f64, y: f64,
    cost: f64,
    bits: u64,
}

impl TrellisPath7 {
    fn init_beam() -> [Self; EC_BEAM_WIDTH] {
        let dummy = Self {
            s1: 0.0, s2: 0.0, s3: 0.0, s4: 0.0, s5: 0.0, s6: 0.0, s7: 0.0, y: 0.0,
            cost: 1e30,
            bits: 0xAAAA_AAAA_AAAA_AAAA,
        };
        let mut beam = [dummy; EC_BEAM_WIDTH];
        beam[0].cost = 0.0;
        beam
    }
}

pub struct DsdModulator {
    pub order: u8, // 5, 7, 50 (ASDM5EC), 55, 70 (ASDM7EC), 75
    pub dither_type: DitherType,
    pub dsd_ditherer: DsdDitherer,
    pub gf: Option<FirFilter>,
    pub poly_phases: Option<PolyphaseBank>,
    pub phase_name: String,
    /// Optional explicit DSD sample rate (e.g. 2822400, 5644800, 11289600, 22579200).
    /// When set, CIFF5/CIFF7 resonator notch coefficients use `dsd_rate / 44100.0` (true OSR)
    /// rather than `dsd_rate / src_rate` (critical for Hi-Res 96k/192k or 2-stage 352.8k input!).
    pub dsd_rate: Option<u32>,

    // CIFF5 state
    pub s1_l: f64, pub s2_l: f64, pub s3_l: f64, pub s4_l: f64, pub s5_l: f64, pub y_l: f64,
    pub s1_r: f64, pub s2_r: f64, pub s3_r: f64, pub s4_r: f64, pub s5_r: f64, pub y_r: f64,

    // CIFF7 extra state
    pub s6_l: f64, pub s7_l: f64,
    pub s6_r: f64, pub s7_r: f64,

    // Stateful M-algorithm Trellis beams for ASDM5EC / ASDM7EC (seamless across blocks)
    beam5_l: [TrellisPath5; EC_BEAM_WIDTH],
    beam5_r: [TrellisPath5; EC_BEAM_WIDTH],
    beam7_l: [TrellisPath7; EC_BEAM_WIDTH],
    beam7_r: [TrellisPath7; EC_BEAM_WIDTH],

    // Reusable per-channel output buffers and lazy persistent companion worker (zero per-call alloc/spawn)
    scratch_left_out: Vec<u8>,
    scratch_right_out: Vec<u8>,
    worker: Option<crate::CompanionWorker>,
}

#[derive(Clone, Copy)]
struct ChanState5 {
    s1: f64, s2: f64, s3: f64, s4: f64, s5: f64, y: f64,
}

#[derive(Clone, Copy)]
struct ChanState7 {
    s1: f64, s2: f64, s3: f64, s4: f64, s5: f64, s6: f64, s7: f64, y: f64,
}

#[inline(always)]
fn soft_knee_dsd_msa(x: f64) -> f64 {
    let ax = x.abs();
    if ax <= 0.65 {
        x
    } else {
        // C1-continuous adaptive MSA soft-knee above -3.74 dBFS PCM (+2.26 dB SACD):
        // 100% bit-transparent for all SACD 0 dB (-6 dBFS PCM) signals,
        // smoothly bounding -3 dBFS..0 dBFS+ peaks within <= 0.715 (the exact 7th-order H_inf=1.75-1.90 MSA).
        let d = ax - 0.65;
        let out = 0.65 + (0.065 * d) / (0.065 + d);
        out.copysign(x)
    }
}

#[inline(always)]
fn load_hermite_forward_diffs(pcm: &[f64], in_len: usize, cur_idx: usize, inv_w: f64, scale: f64) -> (f64, f64, f64, f64) {
    let p1 = if cur_idx < in_len { soft_knee_dsd_msa(pcm[cur_idx]) } else { 0.0 };
    let p2 = if cur_idx + 1 < in_len { soft_knee_dsd_msa(pcm[cur_idx + 1]) } else { 0.0 };
    let p0 = if cur_idx > 0 && cur_idx - 1 < in_len { soft_knee_dsd_msa(pcm[cur_idx - 1]) } else { p1 };
    let p3 = if cur_idx + 2 < in_len { soft_knee_dsd_msa(pcm[cur_idx + 2]) } else { p2 };
    let m1 = 0.5 * (p2 - p0);
    let m2 = 0.5 * (p3 - p1);

    // Cubic Hermite polynomial H(t) = A*t^3 + B*t^2 + C*t + D, pre-scaled by `scale`
    let cap_a = 2.0 * p1 - 2.0 * p2 + m1 + m2;
    let cap_b = -3.0 * p1 + 3.0 * p2 - 2.0 * m1 - m2;
    let cap_c = m1;
    let cap_d = p1;

    let h = inv_w;
    let h2 = h * h;
    let h3 = h2 * h;
    let a = scale * cap_a * h3;
    let b = scale * cap_b * h2;
    let c = scale * cap_c * h;
    let d = scale * cap_d;

    // Forward finite differences: 3 additions per DSD sample, mathematically exact to f64 precision
    let r0 = d;
    let r1 = a + b + c;
    let r2 = 6.0 * a + 2.0 * b;
    let r3 = 6.0 * a;
    (r0, r1, r2, r3)
}

const DSD_GAUSS_CLT_SCALE: f64 = (0.0125 * 0.707) / 37837.22;

/// Transposed 4-phase x 16-tap Kaiser polyphase anti-imaging FIR (`fc = 0.90 * Nyquist_1`, `beta = 14.0`)
/// for Stage-1B 4x upsampling (`352.8 kHz -> 1.4112 MHz` for DSD128/256/512; `176.4 kHz -> 705.6 kHz` for DSD64).
/// Each row `j in 0..16` holds `[phase0[j], phase1[j], phase2[j], phase3[j]]` corresponding to input offset `k = j as isize - 7`.
/// Achieves 0.00000 dB flat passband (0..50 kHz) and -135.44 dB image suppression at 330.75 kHz (-319.4 dB at 352.8 kHz).
pub const STAGE1B_4X_COLS: [[f64; 4]; 16] = [
    [3.9023986676443513e-05, 2.1108268617849049e-05, 5.6340916213760199e-06, 1.7952577258708638e-07],
    [-5.4494880539996782e-04, -3.1096418787067632e-04, -8.5430668102666398e-05, 2.3116153937175029e-05],
    [3.3498297763530490e-03, 1.7134512457682980e-03, 2.3071224674505041e-04, -4.8894474004000112e-04],
    [-1.2482504952381348e-02, -5.0160327597590067e-03, 1.0791028419561944e-03, 3.6954936488577616e-03],
    [3.2119860036007378e-02, 7.1580527558763388e-03, -1.0631728746928831e-02, -1.6314234470704340e-02],
    [-6.0969733743550115e-02, 6.4418062582985549e-03, 4.5842414228488830e-02, 5.0767648909425776e-02],
    [8.8488612228475205e-02, -8.2572747139686029e-02, -1.4885653612815916e-01, -1.2759003485539483e-01],
    [8.9999972294763875e-01, 8.2147280804584022e-01, 6.1241583213437922e-01, 3.4099929334106033e-01],
    [8.8488612228475205e-02, 3.4099929334106033e-01, 6.1241583213437922e-01, 8.2147280804584022e-01],
    [-6.0969733743550115e-02, -1.2759003485539483e-01, -1.4885653612815916e-01, -8.2572747139686029e-02],
    [3.2119860036007378e-02, 5.0767648909425776e-02, 4.5842414228488830e-02, 6.4418062582985549e-03],
    [-1.2482504952381348e-02, -1.6314234470704340e-02, -1.0631728746928831e-02, 7.1580527558763388e-03],
    [3.3498297763530490e-03, 3.6954936488577616e-03, 1.0791028419561944e-03, -5.0160327597590067e-03],
    [-5.4494880539996782e-04, -4.8894474004000112e-04, 2.3071224674505041e-04, 1.7134512457682980e-03],
    [3.9023986676443513e-05, 2.3116153937175029e-05, -8.5430668102666398e-05, -3.1096418787067632e-04],
    [-0.0000000000000000e+00, 1.7952577258708638e-07, 5.6340916213760199e-06, 2.1108268617849049e-05],
];

/// Evaluate the exact magnitude response (in dB) of the Stage-1B 4x 16-tap polyphase FIR at `freq_hz`.
pub fn eval_stage1b_4x_response_db(freq_hz: f64, fs_stage1: f64) -> f64 {
    let fs_1b = fs_stage1 * 4.0;
    let mut re = 0.0;
    let mut im = 0.0;
    for phi in 0..4 {
        for j in 0..16 {
            let k = j as isize - 7;
            let m = (-4 * k + phi as isize) as f64;
            let ang = 2.0 * PI * freq_hz * m / fs_1b;
            let h = STAGE1B_4X_COLS[j][phi];
            re += h * ang.cos();
            im -= h * ang.sin();
        }
    }
    let mag = (re * re + im * im).sqrt() * 0.25;
    20.0 * mag.max(1e-20).log10()
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn upsample_stage1b_4x_interior_avx2(pcm: &[f64], n_begin: usize, n_limit: usize, dst_offset: usize, out: &mut [f64]) {
    use std::arch::x86_64::*;
    let c0 = _mm256_loadu_pd(STAGE1B_4X_COLS[0].as_ptr());
    let c1 = _mm256_loadu_pd(STAGE1B_4X_COLS[1].as_ptr());
    let c2 = _mm256_loadu_pd(STAGE1B_4X_COLS[2].as_ptr());
    let c3 = _mm256_loadu_pd(STAGE1B_4X_COLS[3].as_ptr());
    let c4 = _mm256_loadu_pd(STAGE1B_4X_COLS[4].as_ptr());
    let c5 = _mm256_loadu_pd(STAGE1B_4X_COLS[5].as_ptr());
    let c6 = _mm256_loadu_pd(STAGE1B_4X_COLS[6].as_ptr());
    let c7 = _mm256_loadu_pd(STAGE1B_4X_COLS[7].as_ptr());
    let c8 = _mm256_loadu_pd(STAGE1B_4X_COLS[8].as_ptr());
    let c9 = _mm256_loadu_pd(STAGE1B_4X_COLS[9].as_ptr());
    let c10 = _mm256_loadu_pd(STAGE1B_4X_COLS[10].as_ptr());
    let c11 = _mm256_loadu_pd(STAGE1B_4X_COLS[11].as_ptr());
    let c12 = _mm256_loadu_pd(STAGE1B_4X_COLS[12].as_ptr());
    let c13 = _mm256_loadu_pd(STAGE1B_4X_COLS[13].as_ptr());
    let c14 = _mm256_loadu_pd(STAGE1B_4X_COLS[14].as_ptr());
    let c15 = _mm256_loadu_pd(STAGE1B_4X_COLS[15].as_ptr());

    let src_ptr = pcm.as_ptr();
    let dst_ptr = out.as_mut_ptr();
    let mut n = n_begin;
    let mut d = dst_offset;

    // 2x-unrolled AVX2+FMA loop: emits 8 upsampled 1.4112 MHz samples per iteration
    while n + 1 < n_limit {
        let p = src_ptr.add(n - 7);
        let x0 = _mm256_set1_pd(*p);
        let x1 = _mm256_set1_pd(*p.add(1));
        let mut a0 = _mm256_mul_pd(x0, c0);
        let mut a1 = _mm256_mul_pd(x1, c0);

        let x2 = _mm256_set1_pd(*p.add(2));
        a0 = _mm256_fmadd_pd(x1, c1, a0);
        a1 = _mm256_fmadd_pd(x2, c1, a1);

        let x3 = _mm256_set1_pd(*p.add(3));
        a0 = _mm256_fmadd_pd(x2, c2, a0);
        a1 = _mm256_fmadd_pd(x3, c2, a1);

        let x4 = _mm256_set1_pd(*p.add(4));
        a0 = _mm256_fmadd_pd(x3, c3, a0);
        a1 = _mm256_fmadd_pd(x4, c3, a1);

        let x5 = _mm256_set1_pd(*p.add(5));
        a0 = _mm256_fmadd_pd(x4, c4, a0);
        a1 = _mm256_fmadd_pd(x5, c4, a1);

        let x6 = _mm256_set1_pd(*p.add(6));
        a0 = _mm256_fmadd_pd(x5, c5, a0);
        a1 = _mm256_fmadd_pd(x6, c5, a1);

        let x7 = _mm256_set1_pd(*p.add(7));
        a0 = _mm256_fmadd_pd(x6, c6, a0);
        a1 = _mm256_fmadd_pd(x7, c6, a1);

        let x8 = _mm256_set1_pd(*p.add(8));
        a0 = _mm256_fmadd_pd(x7, c7, a0);
        a1 = _mm256_fmadd_pd(x8, c7, a1);

        let x9 = _mm256_set1_pd(*p.add(9));
        a0 = _mm256_fmadd_pd(x8, c8, a0);
        a1 = _mm256_fmadd_pd(x9, c8, a1);

        let x10 = _mm256_set1_pd(*p.add(10));
        a0 = _mm256_fmadd_pd(x9, c9, a0);
        a1 = _mm256_fmadd_pd(x10, c9, a1);

        let x11 = _mm256_set1_pd(*p.add(11));
        a0 = _mm256_fmadd_pd(x10, c10, a0);
        a1 = _mm256_fmadd_pd(x11, c10, a1);

        let x12 = _mm256_set1_pd(*p.add(12));
        a0 = _mm256_fmadd_pd(x11, c11, a0);
        a1 = _mm256_fmadd_pd(x12, c11, a1);

        let x13 = _mm256_set1_pd(*p.add(13));
        a0 = _mm256_fmadd_pd(x12, c12, a0);
        a1 = _mm256_fmadd_pd(x13, c12, a1);

        let x14 = _mm256_set1_pd(*p.add(14));
        a0 = _mm256_fmadd_pd(x13, c13, a0);
        a1 = _mm256_fmadd_pd(x14, c13, a1);

        let x15 = _mm256_set1_pd(*p.add(15));
        a0 = _mm256_fmadd_pd(x14, c14, a0);
        a1 = _mm256_fmadd_pd(x15, c14, a1);

        let x16 = _mm256_set1_pd(*p.add(16));
        a0 = _mm256_fmadd_pd(x15, c15, a0);
        a1 = _mm256_fmadd_pd(x16, c15, a1);

        _mm256_storeu_pd(dst_ptr.add(d), a0);
        _mm256_storeu_pd(dst_ptr.add(d + 4), a1);
        n += 2;
        d += 8;
    }

    while n < n_limit {
        let p = src_ptr.add(n - 7);
        let mut a0 = _mm256_mul_pd(_mm256_set1_pd(*p), c0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(1)), c1, a0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(2)), c2, a0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(3)), c3, a0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(4)), c4, a0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(5)), c5, a0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(6)), c6, a0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(7)), c7, a0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(8)), c8, a0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(9)), c9, a0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(10)), c10, a0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(11)), c11, a0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(12)), c12, a0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(13)), c13, a0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(14)), c14, a0);
        a0 = _mm256_fmadd_pd(_mm256_set1_pd(*p.add(15)), c15, a0);
        _mm256_storeu_pd(dst_ptr.add(d), a0);
        n += 1;
        d += 4;
    }
}

/// ARM64 NEON + FMA Stage-1B 4x polyphase FIR interior kernel.
/// Uses 4 independent `float64x2_t` accumulators (2x unrolled, emitting 8 f64/iter)
/// to saturate Apple Silicon's 4-wide NEON FMA pipelines.
#[cfg(target_arch = "aarch64")]
unsafe fn upsample_stage1b_4x_interior_neon(
    pcm: &[f64],
    n_begin: usize,
    n_limit: usize,
    dst_offset: usize,
    out: &mut [f64],
) {
    use std::arch::aarch64::*;
    let mut clo = [vdupq_n_f64(0.0); 16];
    let mut chi = [vdupq_n_f64(0.0); 16];
    for j in 0..16 {
        clo[j] = vld1q_f64(STAGE1B_4X_COLS[j].as_ptr());
        chi[j] = vld1q_f64(STAGE1B_4X_COLS[j].as_ptr().add(2));
    }

    let src_ptr = pcm.as_ptr();
    let dst_ptr = out.as_mut_ptr();
    let mut n = n_begin;
    let mut d = dst_offset;

    while n + 1 < n_limit {
        let p = src_ptr.add(n - 7);
        let x0 = vdupq_n_f64(*p);
        let mut a0_lo = vmulq_f64(x0, clo[0]);
        let mut a0_hi = vmulq_f64(x0, chi[0]);

        let x1 = vdupq_n_f64(*p.add(1));
        let mut a1_lo = vmulq_f64(x1, clo[0]);
        let mut a1_hi = vmulq_f64(x1, chi[0]);
        a0_lo = vfmaq_f64(a0_lo, x1, clo[1]);
        a0_hi = vfmaq_f64(a0_hi, x1, chi[1]);

        for j in 1..15 {
            let xj = vdupq_n_f64(*p.add(j + 1));
            a1_lo = vfmaq_f64(a1_lo, xj, clo[j]);
            a1_hi = vfmaq_f64(a1_hi, xj, chi[j]);
            a0_lo = vfmaq_f64(a0_lo, xj, clo[j + 1]);
            a0_hi = vfmaq_f64(a0_hi, xj, chi[j + 1]);
        }

        let x16 = vdupq_n_f64(*p.add(16));
        a1_lo = vfmaq_f64(a1_lo, x16, clo[15]);
        a1_hi = vfmaq_f64(a1_hi, x16, chi[15]);

        vst1q_f64(dst_ptr.add(d), a0_lo);
        vst1q_f64(dst_ptr.add(d + 2), a0_hi);
        vst1q_f64(dst_ptr.add(d + 4), a1_lo);
        vst1q_f64(dst_ptr.add(d + 6), a1_hi);
        n += 2;
        d += 8;
    }

    while n < n_limit {
        let p = src_ptr.add(n - 7);
        let x0 = vdupq_n_f64(*p);
        let mut a0_lo = vmulq_f64(x0, clo[0]);
        let mut a0_hi = vmulq_f64(x0, chi[0]);
        for j in 1..16 {
            let xj = vdupq_n_f64(*p.add(j));
            a0_lo = vfmaq_f64(a0_lo, xj, clo[j]);
            a0_hi = vfmaq_f64(a0_hi, xj, chi[j]);
        }
        vst1q_f64(dst_ptr.add(d), a0_lo);
        vst1q_f64(dst_ptr.add(d + 2), a0_hi);
        n += 1;
        d += 4;
    }
}

/// Stage-1B 4x polyphase FIR upsampler (`352.8 kHz -> 1.4112 MHz` or `176.4 kHz -> 705.6 kHz`).
/// Suppresses the 330.75 kHz / 705.6 kHz / 1.058 MHz Stage-1 ultrasonic images by > 135 dB
/// while leaving the 22.58 MHz per-bit modulator inner loop on ultra-fast 3-addition forward differences.
pub fn upsample_stage1b_4x_slice(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    total_bytes: usize,
    w_period: usize,
) -> Option<(Vec<f64>, usize, usize)> {
    if in_len == 0 || w_period < 8 || (w_period & 3) != 0 {
        return None;
    }
    let w_sub = w_period >> 2;
    let mut hb_stages = 0u32;
    let mut rem_w = w_sub;
    while rem_w >= 8 && (rem_w & 1) == 0 && hb_stages < 2 {
        rem_w >>= 1;
        hb_stages += 1;
    }
    let hb_margin = if hb_stages > 0 { 16usize } else { 0usize };
    let end_bit = start_bit + total_bytes * 8;
    let s1b_min = (start_bit / w_sub).saturating_sub(1 + hb_margin);
    let s1b_max = (end_bit / w_sub) + 3 + hb_margin;
    let n_start = s1b_min >> 2;
    let n_end = ((s1b_max >> 2) + 1).max(n_start + 1);
    let count_in = n_end - n_start;
    let mut out = vec![0.0f64; count_in * 4];

    let int_begin = n_start.max(7).min(n_end);
    let int_limit = in_len.saturating_sub(8).max(int_begin).min(n_end);

    let eval_edge_sample = |n: usize, dst: &mut [f64]| {
        let max_idx = in_len as isize - 1;
        let mut acc0 = 0.0;
        let mut acc1 = 0.0;
        let mut acc2 = 0.0;
        let mut acc3 = 0.0;
        for j in 0..16 {
            let idx = (n as isize + j as isize - 7).clamp(0, max_idx) as usize;
            let x = pcm[idx];
            let col = &STAGE1B_4X_COLS[j];
            acc0 += x * col[0];
            acc1 += x * col[1];
            acc2 += x * col[2];
            acc3 += x * col[3];
        }
        dst[0] = acc0;
        dst[1] = acc1;
        dst[2] = acc2;
        dst[3] = acc3;
    };

    for n in n_start..int_begin {
        let d = (n - n_start) * 4;
        eval_edge_sample(n, &mut out[d..d + 4]);
    }

    if int_limit > int_begin {
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            unsafe {
                upsample_stage1b_4x_interior_avx2(pcm, int_begin, int_limit, (int_begin - n_start) * 4, &mut out);
            }
        } else {
            for n in int_begin..int_limit {
                let d = (n - n_start) * 4;
                eval_edge_sample(n, &mut out[d..d + 4]);
            }
        }
        #[cfg(target_arch = "aarch64")]
        unsafe {
            upsample_stage1b_4x_interior_neon(pcm, int_begin, int_limit, (int_begin - n_start) * 4, &mut out);
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        for n in int_begin..int_limit {
            let d = (n - n_start) * 4;
            eval_edge_sample(n, &mut out[d..d + 4]);
        }
    }

    for n in int_limit..n_end {
        let d = (n - n_start) * 4;
        eval_edge_sample(n, &mut out[d..d + 4]);
    }

    let mut cur_out = out;
    let mut cur_w = w_sub;
    for _ in 0..hb_stages {
        cur_out = crate::fir::upsample_halfband_2x_mono(&cur_out, 23);
        cur_w >>= 1;
    }

    Some((cur_out, start_bit - n_start * w_period, cur_w))
}

#[inline(always)]
fn next_reg_hp_gauss(rng: &mut Xoshiro256PlusPlus, prev_gauss: &mut f64) -> f64 {
    let x = rng.next_u64();
    let sum = (x as i16 as i32)
        + ((x >> 16) as i16 as i32)
        + ((x >> 32) as i16 as i32)
        + ((x >> 48) as i16 as i32);
    let g = (sum as f64) * DSD_GAUSS_CLT_SCALE;
    let hp = (g - *prev_gauss) * std::f64::consts::FRAC_1_SQRT_2;
    *prev_gauss = g;
    hp
}

fn modulate_channel5(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    num_blocks: usize,
    inv_ratio: f64,
    p: Ciff5Coeffs,
    dither_type: DitherType,
    ditherer: &mut DsdChannelDither,
    gf: Option<&FirFilter>,
    poly_phases: Option<&PolyphaseBank>,
    phase_name: &str,
    w_period: usize,
    st: &mut ChanState5,
    ch_out: &mut [u8],
) {
    let c1 = CIFFR_5_C[0]; let c2 = CIFFR_5_C[1]; let c3 = CIFFR_5_C[2]; let c4 = CIFFR_5_C[3]; let c5 = CIFFR_5_C[4];
    let g1 = p.g1; let g2 = p.g2;
    let a1 = p.a[0]; let a2 = p.a[1]; let a3 = p.a[2]; let a4 = p.a[3]; let a5 = p.a[4];
    let scale = CIFFR_5_SCALE;
    let clamp = CIFFR_5_CLAMP;

    let mut s1 = st.s1; let mut s2 = st.s2; let mut s3 = st.s3; let mut s4 = st.s4; let mut s5 = st.s5; let mut y = st.y;
    let total_bytes = num_blocks * DSD_BLOCK_SIZE;

    if gf.is_none() && w_period > 0 {
        let s1b_stage = upsample_stage1b_4x_slice(pcm, in_len, start_bit, total_bytes, w_period);
        let (pcm, in_len, start_bit, w_period) = if let Some((ref buf, sb, wp)) = s1b_stage {
            (buf.as_slice(), buf.len(), sb, wp)
        } else {
            (pcm, in_len, start_bit, w_period)
        };
        // Ultra-fast Forward-Difference Hermite + Register-local PRNG + Per-byte stability guard
        let inv_w = 1.0 / w_period as f64;
        let mut cur_idx = start_bit / w_period;
        let mut cur_phi = start_bit - cur_idx * w_period;
        let (mut r0, mut r1, mut r2, mut r3) = load_hermite_forward_diffs(pcm, in_len, cur_idx, inv_w, scale);
        for _ in 0..cur_phi {
            r0 += r1;
            r1 += r2;
            r2 += r3;
        }
        let mut rng = ditherer.rng;
        let mut prev_gauss = ditherer.prev_gauss;
        let use_fast_gauss = matches!(dither_type, DitherType::Gauss);
        let use_no_dither = matches!(dither_type, DitherType::None);

        for byte_idx in 0..total_bytes {
            let mut byte_val = 0u8;
            for bit in 0..8 {
                let u = r0;
                r0 += r1;
                r1 += r2;
                r2 += r3;

                cur_phi += 1;
                if cur_phi == w_period {
                    cur_phi = 0;
                    cur_idx += 1;
                    let d = load_hermite_forward_diffs(pcm, in_len, cur_idx, inv_w, scale);
                    r0 = d.0; r1 = d.1; r2 = d.2; r3 = d.3;
                }

                s1 = s1 * 0.999999 + c1 * (u - y);
                s2 = s2 * 0.999999 + c2 * s1 - g1 * s3;
                s3 = s3 * 0.999999 + c3 * s2;
                s4 = s4 * 0.999999 + c4 * s3 - g2 * s5;
                s5 = s5 * 0.999999 + c5 * s4;

                let dither = if use_fast_gauss {
                    next_reg_hp_gauss(&mut rng, &mut prev_gauss)
                } else if use_no_dither {
                    0.0
                } else {
                    ditherer.next_dither(dither_type)
                };
                let sigma = u + a1 * s1 + a2 * s2 + a3 * s3 + a4 * s4 + a5 * s5 + dither;
                let is_pos = sigma >= 0.0;
                y = if is_pos { 1.0 } else { -1.0 };
                // Sony DSF Spec v1.01 (bits_per_sample = 1): LSB-first (bit 0 = earliest sample)
                byte_val |= (is_pos as u8) << bit;
            }
            if s1.abs() > clamp || s5.abs() > clamp || !s5.is_finite() {
                s1 = s1.clamp(-clamp, clamp);
                s2 = s2.clamp(-clamp, clamp);
                s3 = s3.clamp(-clamp, clamp);
                s4 = s4.clamp(-clamp, clamp);
                s5 = s5.clamp(-clamp, clamp);
            }
            ch_out[byte_idx] = byte_val;
        }

        if use_fast_gauss {
            ditherer.rng = rng;
            ditherer.prev_gauss = prev_gauss;
        }
        st.s1 = s1; st.s2 = s2; st.s3 = s3; st.s4 = s4; st.s5 = s5; st.y = y;
        return;
    }

    // General path (FIR or non-integer ratio Hermite)
    let ratio = 1.0 / inv_ratio;
    let is_min_phase = phase_name.contains("min");
    for byte_idx in 0..total_bytes {
        let mut byte_val = 0u8;
        let base_sample = start_bit + (byte_idx << 3);
        for bit in 0..8 {
            let out_idx = base_sample + bit;
            let raw = if let Some(gf_ref) = gf {
                if let Some(phases) = poly_phases {
                    let phi = out_idx % phases.p;
                    let entry = &phases.entries[phi];
                    let k_base = entry.k0 + (out_idx / phases.p) as i32 * phases.q as i32;
                    let t = entry.t;
                    if k_base >= 0 && (k_base as usize + t) <= in_len {
                        let mut acc = 0.0;
                        let start = k_base as usize;
                        for j in 0..t {
                            acc += pcm[start + j] * entry.g[j];
                        }
                        acc
                    } else {
                        fir_sample(pcm, in_len, out_idx, ratio, gf_ref)
                    }
                } else {
                    fir_sample(pcm, in_len, out_idx, ratio, gf_ref)
                }
            } else {
                let t_src = out_idx as f64 * inv_ratio;
                let idx = t_src.floor() as usize;
                let frac = t_src - idx as f64;
                let p1 = if idx < in_len { pcm[idx] } else { 0.0 };
                let p2 = if idx + 1 < in_len { pcm[idx + 1] } else { 0.0 };
                let p0 = if idx > 0 && idx - 1 < in_len { pcm[idx - 1] } else { p1 };
                let p3 = if idx + 2 < in_len { pcm[idx + 2] } else { p2 };
                if is_min_phase {
                    interpolate_minimum(p0, p1, p2, p3, frac)
                } else {
                    interpolate_linear(p0, p1, p2, p3, frac)
                }
            };

            let u = raw * scale;
            s1 = (s1 * 0.999999 + c1 * (u - y)).clamp(-clamp, clamp);
            s2 = (s2 * 0.999999 + c2 * s1 - g1 * s3).clamp(-clamp, clamp);
            s3 = (s3 * 0.999999 + c3 * s2).clamp(-clamp, clamp);
            s4 = (s4 * 0.999999 + c4 * s3 - g2 * s5).clamp(-clamp, clamp);
            s5 = (s5 * 0.999999 + c5 * s4).clamp(-clamp, clamp);

            let dither = ditherer.next_dither(dither_type);
            let sigma = u + a1 * s1 + a2 * s2 + a3 * s3 + a4 * s4 + a5 * s5 + dither;
            let is_pos = sigma >= 0.0;
            y = if is_pos { 1.0 } else { -1.0 };
            // Sony DSF Spec v1.01 (bits_per_sample = 1): LSB-first (bit 0 = earliest sample)
            byte_val |= (is_pos as u8) << bit;
        }
        ch_out[byte_idx] = byte_val;
    }

    st.s1 = s1; st.s2 = s2; st.s3 = s3; st.s4 = s4; st.s5 = s5; st.y = y;
}

fn modulate_channel7(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    num_blocks: usize,
    inv_ratio: f64,
    p: Ciff7Coeffs,
    dither_type: DitherType,
    ditherer: &mut DsdChannelDither,
    gf: Option<&FirFilter>,
    poly_phases: Option<&PolyphaseBank>,
    phase_name: &str,
    w_period: usize,
    st: &mut ChanState7,
    ch_out: &mut [u8],
) {
    let c1 = CIFFR_7_C[0]; let c2 = CIFFR_7_C[1]; let c3 = CIFFR_7_C[2]; let c4 = CIFFR_7_C[3];
    let c5 = CIFFR_7_C[4]; let c6 = CIFFR_7_C[5]; let c7 = CIFFR_7_C[6];
    let g1 = p.g1; let g2 = p.g2; let g3 = p.g3;
    let a1 = p.a[0]; let a2 = p.a[1]; let a3 = p.a[2]; let a4 = p.a[3]; let a5 = p.a[4]; let a6 = p.a[5]; let a7 = p.a[6];
    let scale = CIFFR_7_SCALE;
    let clamp = CIFFR_7_CLAMP;

    let mut s1 = st.s1; let mut s2 = st.s2; let mut s3 = st.s3; let mut s4 = st.s4;
    let mut s5 = st.s5; let mut s6 = st.s6; let mut s7 = st.s7; let mut y = st.y;
    let total_bytes = num_blocks * DSD_BLOCK_SIZE;

    if gf.is_none() && w_period > 0 {
        let s1b_stage = upsample_stage1b_4x_slice(pcm, in_len, start_bit, total_bytes, w_period);
        let (pcm, in_len, start_bit, w_period) = if let Some((ref buf, sb, wp)) = s1b_stage {
            (buf.as_slice(), buf.len(), sb, wp)
        } else {
            (pcm, in_len, start_bit, w_period)
        };
        // Ultra-fast Forward-Difference Hermite + Register-local PRNG + Per-byte stability guard
        let inv_w = 1.0 / w_period as f64;
        let mut cur_idx = start_bit / w_period;
        let mut cur_phi = start_bit - cur_idx * w_period;
        let (mut r0, mut r1, mut r2, mut r3) = load_hermite_forward_diffs(pcm, in_len, cur_idx, inv_w, scale);
        for _ in 0..cur_phi {
            r0 += r1;
            r1 += r2;
            r2 += r3;
        }
        let mut rng = ditherer.rng;
        let mut prev_gauss = ditherer.prev_gauss;
        let use_fast_gauss = matches!(dither_type, DitherType::Gauss);
        let use_no_dither = matches!(dither_type, DitherType::None);

        for byte_idx in 0..total_bytes {
            let mut byte_val = 0u8;
            for bit in 0..8 {
                let u = r0;
                r0 += r1;
                r1 += r2;
                r2 += r3;

                cur_phi += 1;
                if cur_phi == w_period {
                    cur_phi = 0;
                    cur_idx += 1;
                    let d = load_hermite_forward_diffs(pcm, in_len, cur_idx, inv_w, scale);
                    r0 = d.0; r1 = d.1; r2 = d.2; r3 = d.3;
                }

                s1 = s1 * 0.999999 + c1 * (u - y);
                s2 = s2 * 0.999999 + c2 * s1 - g1 * s3;
                s3 = s3 * 0.999999 + c3 * s2;
                s4 = s4 * 0.999999 + c4 * s3 - g2 * s5;
                s5 = s5 * 0.999999 + c5 * s4;
                s6 = s6 * 0.999999 + c6 * s5 - g3 * s7;
                s7 = s7 * 0.999999 + c7 * s6;

                let dither = if use_fast_gauss {
                    next_reg_hp_gauss(&mut rng, &mut prev_gauss)
                } else if use_no_dither {
                    0.0
                } else {
                    ditherer.next_dither(dither_type)
                };
                let sigma = u + a1 * s1 + a2 * s2 + a3 * s3 + a4 * s4 + a5 * s5 + a6 * s6 + a7 * s7 + dither;
                let is_pos = sigma >= 0.0;
                y = if is_pos { 1.0 } else { -1.0 };
                // Sony DSF Spec v1.01 (bits_per_sample = 1): LSB-first (bit 0 = earliest sample)
                byte_val |= (is_pos as u8) << bit;
            }
            if s1.abs() > clamp || s7.abs() > clamp || !s7.is_finite() {
                s1 = s1.clamp(-clamp, clamp);
                s2 = s2.clamp(-clamp, clamp);
                s3 = s3.clamp(-clamp, clamp);
                s4 = s4.clamp(-clamp, clamp);
                s5 = s5.clamp(-clamp, clamp);
                s6 = s6.clamp(-clamp, clamp);
                s7 = s7.clamp(-clamp, clamp);
            }
            ch_out[byte_idx] = byte_val;
        }

        if use_fast_gauss {
            ditherer.rng = rng;
            ditherer.prev_gauss = prev_gauss;
        }
        st.s1 = s1; st.s2 = s2; st.s3 = s3; st.s4 = s4;
        st.s5 = s5; st.s6 = s6; st.s7 = s7; st.y = y;
        return;
    }

    // General path (FIR or non-integer ratio Hermite)
    let ratio = 1.0 / inv_ratio;
    let is_min_phase = phase_name.contains("min");
    for byte_idx in 0..total_bytes {
        let mut byte_val = 0u8;
        let base_sample = start_bit + (byte_idx << 3);
        for bit in 0..8 {
            let out_idx = base_sample + bit;
            let raw = if let Some(gf_ref) = gf {
                if let Some(phases) = poly_phases {
                    let phi = out_idx % phases.p;
                    let entry = &phases.entries[phi];
                    let k_base = entry.k0 + (out_idx / phases.p) as i32 * phases.q as i32;
                    let t = entry.t;
                    if k_base >= 0 && (k_base as usize + t) <= in_len {
                        let mut acc = 0.0;
                        let start = k_base as usize;
                        for j in 0..t {
                            acc += pcm[start + j] * entry.g[j];
                        }
                        acc
                    } else {
                        fir_sample(pcm, in_len, out_idx, ratio, gf_ref)
                    }
                } else {
                    fir_sample(pcm, in_len, out_idx, ratio, gf_ref)
                }
            } else {
                let t_src = out_idx as f64 * inv_ratio;
                let idx = t_src.floor() as usize;
                let frac = t_src - idx as f64;
                let p1 = if idx < in_len { pcm[idx] } else { 0.0 };
                let p2 = if idx + 1 < in_len { pcm[idx + 1] } else { 0.0 };
                let p0 = if idx > 0 && idx - 1 < in_len { pcm[idx - 1] } else { p1 };
                let p3 = if idx + 2 < in_len { pcm[idx + 2] } else { p2 };
                if is_min_phase {
                    interpolate_minimum(p0, p1, p2, p3, frac)
                } else {
                    interpolate_linear(p0, p1, p2, p3, frac)
                }
            };

            let u = raw * scale;
            s1 = (s1 * 0.999999 + c1 * (u - y)).clamp(-clamp, clamp);
            s2 = (s2 * 0.999999 + c2 * s1 - g1 * s3).clamp(-clamp, clamp);
            s3 = (s3 * 0.999999 + c3 * s2).clamp(-clamp, clamp);
            s4 = (s4 * 0.999999 + c4 * s3 - g2 * s5).clamp(-clamp, clamp);
            s5 = (s5 * 0.999999 + c5 * s4).clamp(-clamp, clamp);
            s6 = (s6 * 0.999999 + c6 * s5 - g3 * s7).clamp(-clamp, clamp);
            s7 = (s7 * 0.999999 + c7 * s6).clamp(-clamp, clamp);

            let dither = ditherer.next_dither(dither_type);
            let sigma = u + a1 * s1 + a2 * s2 + a3 * s3 + a4 * s4 + a5 * s5 + a6 * s6 + a7 * s7 + dither;
            let is_pos = sigma >= 0.0;
            y = if is_pos { 1.0 } else { -1.0 };
            // Sony DSF Spec v1.01 (bits_per_sample = 1): LSB-first (bit 0 = earliest sample)
            byte_val |= (is_pos as u8) << bit;
        }
        ch_out[byte_idx] = byte_val;
    }

    st.s1 = s1; st.s2 = s2; st.s3 = s3; st.s4 = s4;
    st.s5 = s5; st.s6 = s6; st.s7 = s7; st.y = y;
}

impl DsdModulator {
    pub fn new(order: u8, phase_name: &str, dither: DitherType, gf: Option<FirFilter>) -> Self {
        let poly_phases = gf.as_ref().and_then(|f| f.poly_phases.clone().or_else(|| crate::fir::build_fir_phases(f)));
        Self {
            order: Self::canonical_order(order),
            dither_type: dither,
            dsd_ditherer: DsdDitherer::new(),
            gf,
            poly_phases,
            phase_name: phase_name.to_string(),
            dsd_rate: None,
            s1_l: 0.0, s2_l: 0.0, s3_l: 0.0, s4_l: 0.0, s5_l: 0.0, y_l: 0.0,
            s1_r: 0.0, s2_r: 0.0, s3_r: 0.0, s4_r: 0.0, s5_r: 0.0, y_r: 0.0,
            s6_l: 0.0, s7_l: 0.0,
            s6_r: 0.0, s7_r: 0.0,
            beam5_l: TrellisPath5::init_beam(),
            beam5_r: TrellisPath5::init_beam(),
            beam7_l: TrellisPath7::init_beam(),
            beam7_r: TrellisPath7::init_beam(),
            scratch_left_out: Vec::new(),
            scratch_right_out: Vec::new(),
            worker: None,
        }
    }

    fn canonical_order(order: u8) -> u8 {
        match order {
            7 => 7,
            50 => 50, // ASDM5EC (5th-order H_inf=1.88 M=4/L=32 Trellis Enhanced Correction)
            55 => 55, // ASDM5EC-super 512+fs (5th-order M=4/L=32 Trellis ranked with TerminalCost)
            70 => 70, // ASDM7EC (7th-order H_inf=1.78 M=4/L=32 Trellis Enhanced Correction)
            75 => 75, // ASDM7EC-super 512+fs (7th-order M=4/L=32 Trellis ranked with TerminalCost)
            78 => 70, // Retired ASDM7EC-ul: two paths could not keep this noise shaping stable
            79 => 75, // Retired Trellis7-M8: twice the CPU load of ASDM7EC-super with no lower audio-band noise
            _ => 5,
        }
    }

    /// Continue with another modulator; the integrators of one order mean nothing to another.
    pub fn switch_order(&mut self, order: u8) {
        let order = Self::canonical_order(order);
        if order != self.order {
            self.order = order;
            self.reset_integrators();
        }
    }

    /// Explicitly set the target DSD sample rate so resonator notch coefficients match the true OSR
    /// even when the PCM input has already been pre-upsampled (e.g. 352.8 kHz / 384 kHz Stage 1).
    pub fn set_dsd_rate(&mut self, dsd_rate: u32) {
        self.dsd_rate = Some(dsd_rate);
    }

    pub fn reset_state(&mut self) {
        self.dsd_ditherer = DsdDitherer::new();
        self.reset_integrators();
    }

    fn reset_integrators(&mut self) {
        self.s1_l = 0.0; self.s2_l = 0.0; self.s3_l = 0.0; self.s4_l = 0.0; self.s5_l = 0.0; self.y_l = 0.0;
        self.s1_r = 0.0; self.s2_r = 0.0; self.s3_r = 0.0; self.s4_r = 0.0; self.s5_r = 0.0; self.y_r = 0.0;
        self.s6_l = 0.0; self.s7_l = 0.0;
        self.s6_r = 0.0; self.s7_r = 0.0;
        self.beam5_l = TrellisPath5::init_beam();
        self.beam5_r = TrellisPath5::init_beam();
        self.beam7_l = TrellisPath7::init_beam();
        self.beam7_r = TrellisPath7::init_beam();
    }

    /// Process input PCM stereo arrays (length `in_len`), modulating `num_blocks` DSF channel blocks (4096 bytes each).
    /// Output buffer format: interleaved block pairs (4096 bytes Left, 4096 bytes Right) for each block.
    pub fn run_blocks(
        &mut self,
        left: &[f64],
        right: &[f64],
        in_len: usize,
        start_bit: usize,
        num_blocks: usize,
        inv_ratio: f64,
        out: &mut [u8],
    ) {
        if num_blocks == 0 {
            return;
        }
        match self.order {
            7 => self.run_blocks7(left, right, in_len, start_bit, num_blocks, inv_ratio, out),
            50 | 55 => self.run_blocks5_ec(left, right, in_len, start_bit, num_blocks, inv_ratio, out),
            70 | 75 => self.run_blocks7_ec(left, right, in_len, start_bit, num_blocks, inv_ratio, out),
            _ => self.run_blocks5(left, right, in_len, start_bit, num_blocks, inv_ratio, out),
        }
    }

    fn run_blocks5(
        &mut self,
        left: &[f64],
        right: &[f64],
        in_len: usize,
        start_bit: usize,
        num_blocks: usize,
        inv_ratio: f64,
        out: &mut [u8],
    ) {
        let osr = self.dsd_rate.map(|r| r as f64 / 44100.0).unwrap_or_else(|| 1.0 / inv_ratio);
        let p = get_ciff5_params_for_osr(osr);

        let ratio = 1.0 / inv_ratio;
        let is_exact_frac = (ratio - ratio.round()).abs() < 1e-9;
        let w_period = if is_exact_frac && ratio >= 1.0 && ratio <= 1024.0 { ratio.round() as usize } else { 0 };

        let mut st_l = ChanState5 { s1: self.s1_l, s2: self.s2_l, s3: self.s3_l, s4: self.s4_l, s5: self.s5_l, y: self.y_l };
        let mut st_r = ChanState5 { s1: self.s1_r, s2: self.s2_r, s3: self.s3_r, s4: self.s4_r, s5: self.s5_r, y: self.y_r };

        let ch_bytes = num_blocks * DSD_BLOCK_SIZE;
        self.scratch_left_out.resize(ch_bytes, 0);
        self.scratch_right_out.resize(ch_bytes, 0);
        if num_blocks >= 4 && self.worker.is_none() {
            self.worker = Some(crate::CompanionWorker::new("roo-dsd-worker"));
        }

        let dither_type = self.dither_type;
        let gf = self.gf.as_ref();
        let poly_phases = self.poly_phases.as_ref();
        let phase_name = self.phase_name.as_str();
        let dither_l = &mut self.dsd_ditherer.left;
        let dither_r = &mut self.dsd_ditherer.right;
        let left_out = &mut self.scratch_left_out[..ch_bytes];
        let right_out = &mut self.scratch_right_out[..ch_bytes];

        if num_blocks >= 4 {
            if let Some(ref worker) = self.worker {
                worker.join(
                    || {
                        modulate_channel5(
                            left, in_len, start_bit, num_blocks, inv_ratio, p,
                            dither_type, dither_l, gf, poly_phases, phase_name,
                            w_period, &mut st_l, left_out,
                        );
                    },
                    || {
                        modulate_channel5(
                            right, in_len, start_bit, num_blocks, inv_ratio, p,
                            dither_type, dither_r, gf, poly_phases, phase_name,
                            w_period, &mut st_r, right_out,
                        );
                    },
                );
            }
        } else {
            modulate_channel5(
                left, in_len, start_bit, num_blocks, inv_ratio, p,
                dither_type, dither_l, gf, poly_phases, phase_name,
                w_period, &mut st_l, left_out,
            );
            modulate_channel5(
                right, in_len, start_bit, num_blocks, inv_ratio, p,
                dither_type, dither_r, gf, poly_phases, phase_name,
                w_period, &mut st_r, right_out,
            );
        }

        for b in 0..num_blocks {
            let src_off = b * DSD_BLOCK_SIZE;
            let dst_off = b * 2 * DSD_BLOCK_SIZE;
            out[dst_off..dst_off + DSD_BLOCK_SIZE].copy_from_slice(&left_out[src_off..src_off + DSD_BLOCK_SIZE]);
            out[dst_off + DSD_BLOCK_SIZE..dst_off + 2 * DSD_BLOCK_SIZE].copy_from_slice(&right_out[src_off..src_off + DSD_BLOCK_SIZE]);
        }

        self.s1_l = st_l.s1; self.s2_l = st_l.s2; self.s3_l = st_l.s3; self.s4_l = st_l.s4; self.s5_l = st_l.s5; self.y_l = st_l.y;
        self.s1_r = st_r.s1; self.s2_r = st_r.s2; self.s3_r = st_r.s3; self.s4_r = st_r.s4; self.s5_r = st_r.s5; self.y_r = st_r.y;
    }

    fn run_blocks7(
        &mut self,
        left: &[f64],
        right: &[f64],
        in_len: usize,
        start_bit: usize,
        num_blocks: usize,
        inv_ratio: f64,
        out: &mut [u8],
    ) {
        let osr = self.dsd_rate.map(|r| r as f64 / 44100.0).unwrap_or_else(|| 1.0 / inv_ratio);
        let p = get_ciff7_params_for_osr(osr);

        let ratio = 1.0 / inv_ratio;
        let is_exact_frac = (ratio - ratio.round()).abs() < 1e-9;
        let w_period = if is_exact_frac && ratio >= 1.0 && ratio <= 1024.0 { ratio.round() as usize } else { 0 };

        let mut st_l = ChanState7 {
            s1: self.s1_l, s2: self.s2_l, s3: self.s3_l, s4: self.s4_l,
            s5: self.s5_l, s6: self.s6_l, s7: self.s7_l, y: self.y_l,
        };
        let mut st_r = ChanState7 {
            s1: self.s1_r, s2: self.s2_r, s3: self.s3_r, s4: self.s4_r,
            s5: self.s5_r, s6: self.s6_r, s7: self.s7_r, y: self.y_r,
        };

        let ch_bytes = num_blocks * DSD_BLOCK_SIZE;
        self.scratch_left_out.resize(ch_bytes, 0);
        self.scratch_right_out.resize(ch_bytes, 0);
        if num_blocks >= 4 && self.worker.is_none() {
            self.worker = Some(crate::CompanionWorker::new("roo-dsd-worker"));
        }

        let dither_type = self.dither_type;
        let gf = self.gf.as_ref();
        let poly_phases = self.poly_phases.as_ref();
        let phase_name = self.phase_name.as_str();
        let dither_l = &mut self.dsd_ditherer.left;
        let dither_r = &mut self.dsd_ditherer.right;
        let left_out = &mut self.scratch_left_out[..ch_bytes];
        let right_out = &mut self.scratch_right_out[..ch_bytes];

        if num_blocks >= 4 {
            if let Some(ref worker) = self.worker {
                worker.join(
                    || {
                        modulate_channel7(
                            left, in_len, start_bit, num_blocks, inv_ratio, p,
                            dither_type, dither_l, gf, poly_phases, phase_name,
                            w_period, &mut st_l, left_out,
                        );
                    },
                    || {
                        modulate_channel7(
                            right, in_len, start_bit, num_blocks, inv_ratio, p,
                            dither_type, dither_r, gf, poly_phases, phase_name,
                            w_period, &mut st_r, right_out,
                        );
                    },
                );
            }
        } else {
            modulate_channel7(
                left, in_len, start_bit, num_blocks, inv_ratio, p,
                dither_type, dither_l, gf, poly_phases, phase_name,
                w_period, &mut st_l, left_out,
            );
            modulate_channel7(
                right, in_len, start_bit, num_blocks, inv_ratio, p,
                dither_type, dither_r, gf, poly_phases, phase_name,
                w_period, &mut st_r, right_out,
            );
        }

        for b in 0..num_blocks {
            let src_off = b * DSD_BLOCK_SIZE;
            let dst_off = b * 2 * DSD_BLOCK_SIZE;
            out[dst_off..dst_off + DSD_BLOCK_SIZE].copy_from_slice(&left_out[src_off..src_off + DSD_BLOCK_SIZE]);
            out[dst_off + DSD_BLOCK_SIZE..dst_off + 2 * DSD_BLOCK_SIZE].copy_from_slice(&right_out[src_off..src_off + DSD_BLOCK_SIZE]);
        }

        self.s1_l = st_l.s1; self.s2_l = st_l.s2; self.s3_l = st_l.s3; self.s4_l = st_l.s4;
        self.s5_l = st_l.s5; self.s6_l = st_l.s6; self.s7_l = st_l.s7; self.y_l = st_l.y;

        self.s1_r = st_r.s1; self.s2_r = st_r.s2; self.s3_r = st_r.s3; self.s4_r = st_r.s4;
        self.s5_r = st_r.s5; self.s6_r = st_r.s6; self.s7_r = st_r.s7; self.y_r = st_r.y;
    }

    fn run_blocks5_ec(
        &mut self,
        left: &[f64],
        right: &[f64],
        in_len: usize,
        start_bit: usize,
        num_blocks: usize,
        inv_ratio: f64,
        out: &mut [u8],
    ) {
        let osr = self.dsd_rate.map(|r| r as f64 / 44100.0).unwrap_or_else(|| 1.0 / inv_ratio);
        let (p, terminal) = if self.order == 55 {
            let (p, terminal) = get_asdm5ec_super512_params_for_osr(osr);
            (p, Some(terminal))
        } else {
            (get_asdm5ec_params_for_osr(osr), None)
        };

        let ratio = 1.0 / inv_ratio;
        let is_exact_frac = (ratio - ratio.round()).abs() < 1e-9;
        let w_period = if is_exact_frac && ratio >= 1.0 && ratio <= 1024.0 { ratio.round() as usize } else { 0 };

        let mut beam_l = self.beam5_l;
        let mut beam_r = self.beam5_r;

        let ch_bytes = num_blocks * DSD_BLOCK_SIZE;
        self.scratch_left_out.resize(ch_bytes, 0);
        self.scratch_right_out.resize(ch_bytes, 0);
        if num_blocks >= 2 && self.worker.is_none() {
            self.worker = Some(crate::CompanionWorker::new("roo-dsd-worker"));
        }

        let dither_type = self.dither_type;
        let gf = self.gf.as_ref();
        let poly_phases = self.poly_phases.as_ref();
        let phase_name = self.phase_name.as_str();
        let dither_l = &mut self.dsd_ditherer.left;
        let dither_r = &mut self.dsd_ditherer.right;
        let left_out = &mut self.scratch_left_out[..ch_bytes];
        let right_out = &mut self.scratch_right_out[..ch_bytes];

        if num_blocks >= 2 {
            if let Some(ref worker) = self.worker {
                worker.join(
                    || {
                        modulate_channel5_ec(
                            left, in_len, start_bit, num_blocks, inv_ratio, p, terminal,
                            dither_type, dither_l, gf, poly_phases, phase_name,
                            w_period, &mut beam_l, left_out,
                        );
                    },
                    || {
                        modulate_channel5_ec(
                            right, in_len, start_bit, num_blocks, inv_ratio, p, terminal,
                            dither_type, dither_r, gf, poly_phases, phase_name,
                            w_period, &mut beam_r, right_out,
                        );
                    },
                );
            }
        } else {
            modulate_channel5_ec(
                left, in_len, start_bit, num_blocks, inv_ratio, p, terminal,
                dither_type, dither_l, gf, poly_phases, phase_name,
                w_period, &mut beam_l, left_out,
            );
            modulate_channel5_ec(
                right, in_len, start_bit, num_blocks, inv_ratio, p, terminal,
                dither_type, dither_r, gf, poly_phases, phase_name,
                w_period, &mut beam_r, right_out,
            );
        }

        for b in 0..num_blocks {
            let src_off = b * DSD_BLOCK_SIZE;
            let dst_off = b * 2 * DSD_BLOCK_SIZE;
            out[dst_off..dst_off + DSD_BLOCK_SIZE].copy_from_slice(&left_out[src_off..src_off + DSD_BLOCK_SIZE]);
            out[dst_off + DSD_BLOCK_SIZE..dst_off + 2 * DSD_BLOCK_SIZE].copy_from_slice(&right_out[src_off..src_off + DSD_BLOCK_SIZE]);
        }

        self.beam5_l = beam_l;
        self.beam5_r = beam_r;
        self.s1_l = beam_l[0].s1; self.s2_l = beam_l[0].s2; self.s3_l = beam_l[0].s3;
        self.s4_l = beam_l[0].s4; self.s5_l = beam_l[0].s5; self.y_l = beam_l[0].y;
        self.s1_r = beam_r[0].s1; self.s2_r = beam_r[0].s2; self.s3_r = beam_r[0].s3;
        self.s4_r = beam_r[0].s4; self.s5_r = beam_r[0].s5; self.y_r = beam_r[0].y;
    }

    fn run_blocks7_ec(
        &mut self,
        left: &[f64],
        right: &[f64],
        in_len: usize,
        start_bit: usize,
        num_blocks: usize,
        inv_ratio: f64,
        out: &mut [u8],
    ) {
        let osr = self.dsd_rate.map(|r| r as f64 / 44100.0).unwrap_or_else(|| 1.0 / inv_ratio);
        let (p, terminal) = if self.order == 75 {
            let (p, terminal) = get_asdm7ec_super512_params_for_osr(osr);
            (p, Some(terminal))
        } else {
            (get_asdm7ec_params_for_osr(osr), None)
        };

        let ratio = 1.0 / inv_ratio;
        let is_exact_frac = (ratio - ratio.round()).abs() < 1e-9;
        let w_period = if is_exact_frac && ratio >= 1.0 && ratio <= 1024.0 { ratio.round() as usize } else { 0 };

        let mut beam_l = self.beam7_l;
        let mut beam_r = self.beam7_r;

        let ch_bytes = num_blocks * DSD_BLOCK_SIZE;
        self.scratch_left_out.resize(ch_bytes, 0);
        self.scratch_right_out.resize(ch_bytes, 0);
        if num_blocks >= 2 && self.worker.is_none() {
            self.worker = Some(crate::CompanionWorker::new("roo-dsd-worker"));
        }

        let dither_type = self.dither_type;
        let gf = self.gf.as_ref();
        let poly_phases = self.poly_phases.as_ref();
        let phase_name = self.phase_name.as_str();
        let dither_l = &mut self.dsd_ditherer.left;
        let dither_r = &mut self.dsd_ditherer.right;
        let left_out = &mut self.scratch_left_out[..ch_bytes];
        let right_out = &mut self.scratch_right_out[..ch_bytes];

        if num_blocks >= 2 {
            if let Some(ref worker) = self.worker {
                worker.join(
                    || {
                        modulate_channel7_ec(
                            left, in_len, start_bit, num_blocks, inv_ratio, p, terminal,
                            dither_type, dither_l, gf, poly_phases, phase_name,
                            w_period, &mut beam_l, left_out,
                        );
                    },
                    || {
                        modulate_channel7_ec(
                            right, in_len, start_bit, num_blocks, inv_ratio, p, terminal,
                            dither_type, dither_r, gf, poly_phases, phase_name,
                            w_period, &mut beam_r, right_out,
                        );
                    },
                );
            }
        } else {
            modulate_channel7_ec(
                left, in_len, start_bit, num_blocks, inv_ratio, p, terminal,
                dither_type, dither_l, gf, poly_phases, phase_name,
                w_period, &mut beam_l, left_out,
            );
            modulate_channel7_ec(
                right, in_len, start_bit, num_blocks, inv_ratio, p, terminal,
                dither_type, dither_r, gf, poly_phases, phase_name,
                w_period, &mut beam_r, right_out,
            );
        }

        for b in 0..num_blocks {
            let src_off = b * DSD_BLOCK_SIZE;
            let dst_off = b * 2 * DSD_BLOCK_SIZE;
            out[dst_off..dst_off + DSD_BLOCK_SIZE].copy_from_slice(&left_out[src_off..src_off + DSD_BLOCK_SIZE]);
            out[dst_off + DSD_BLOCK_SIZE..dst_off + 2 * DSD_BLOCK_SIZE].copy_from_slice(&right_out[src_off..src_off + DSD_BLOCK_SIZE]);
        }

        self.beam7_l = beam_l;
        self.beam7_r = beam_r;
        self.s1_l = beam_l[0].s1; self.s2_l = beam_l[0].s2; self.s3_l = beam_l[0].s3; self.s4_l = beam_l[0].s4;
        self.s5_l = beam_l[0].s5; self.s6_l = beam_l[0].s6; self.s7_l = beam_l[0].s7; self.y_l = beam_l[0].y;
        self.s1_r = beam_r[0].s1; self.s2_r = beam_r[0].s2; self.s3_r = beam_r[0].s3; self.s4_r = beam_r[0].s4;
        self.s5_r = beam_r[0].s5; self.s6_r = beam_r[0].s6; self.s7_r = beam_r[0].s7; self.y_r = beam_r[0].y;
    }
}

/// Stateful M-Algorithm (Beam-Search) Trellis step for ASDM5EC (M = 4 paths, L = 32 lookahead depth).
/// Minimizes accumulated (1/NTF)*(u - y) energy across the Trellis horizon, stabilizing H_inf = 1.85 NTF.
#[inline(always)]
fn trellis_step5(beam: &mut [TrellisPath5; EC_BEAM_WIDTH], u: f64, dither: f64, p: &Ciff5Coeffs, terminal: Option<&TerminalCost<5>>) -> u8 {
    let c1 = CIFFR_5_C[0]; let c2 = CIFFR_5_C[1]; let c3 = CIFFR_5_C[2]; let c4 = CIFFR_5_C[3]; let c5 = CIFFR_5_C[4];
    let a1 = p.a[0]; let a2 = p.a[1]; let a3 = p.a[2]; let a4 = p.a[3]; let a5 = p.a[4];
    let g1 = p.g1; let g2 = p.g2;

    let mut ns1 = [0.0f64; EC_BEAM_WIDTH];
    let mut ns2 = [0.0f64; EC_BEAM_WIDTH];
    let mut ns3 = [0.0f64; EC_BEAM_WIDTH];
    let mut ns4 = [0.0f64; EC_BEAM_WIDTH];
    let mut ns5 = [0.0f64; EC_BEAM_WIDTH];
    let mut nbits = [0u64; EC_BEAM_WIDTH];
    let mut costs = [1e30f64; EC_BEAM_WIDTH * 2];
    let mut ranks = costs;

    for k in 0..EC_BEAM_WIDTH {
        let path = &beam[k];
        if path.cost >= 1e29 {
            continue;
        }
        let s1 = path.s1 * 0.999999 + c1 * (u - path.y);
        let s2 = path.s2 * 0.999999 + c2 * s1 - g1 * path.s3;
        let s3 = path.s3 * 0.999999 + c3 * s2;
        let s4 = path.s4 * 0.999999 + c4 * s3 - g2 * path.s5;
        let s5 = path.s5 * 0.999999 + c5 * s4;
        let sigma = u + a1 * s1 + a2 * s2 + a3 * s3 + a4 * s4 + a5 * s5 + dither;

        let ex4 = (s4.abs() - 1.35).max(0.0);
        let ex5 = (s5.abs() - 1.35).max(0.0);
        let pen = if terminal.is_some() { 0.0 } else { 2.0 * (ex4 * ex4 + ex5 * ex5) };

        let e_pos = sigma - 1.0;
        let e_neg = sigma + 1.0;
        let base = path.cost + pen;
        ns1[k] = s1; ns2[k] = s2; ns3[k] = s3; ns4[k] = s4; ns5[k] = s5;
        nbits[k] = path.bits << 1;
        costs[2 * k] = base + e_pos * e_pos;
        costs[2 * k + 1] = base + e_neg * e_neg;
        let (mut v_pos, mut v_neg) = (0.0, 0.0);
        if let Some(t) = terminal {
            for ((w, b), free) in t.w.iter().zip(t.b).zip(t.free) {
                let q = b * u + w.iter().zip([s1, s2, s3, s4, s5]).map(|(w, s)| w * s).sum::<f64>();
                v_pos += ((q - b).abs() - free).max(0.0).powi(2);
                v_neg += ((q + b).abs() - free).max(0.0).powi(2);
            }
        }
        ranks[2 * k] = costs[2 * k] + v_pos;
        ranks[2 * k + 1] = costs[2 * k + 1] + v_neg;
    }

    for out_i in 0..EC_BEAM_WIDTH {
        let mut best_j = 0;
        let mut best_c = ranks[0];
        for j in 1..(EC_BEAM_WIDTH * 2) {
            if ranks[j] < best_c {
                best_c = ranks[j];
                best_j = j;
            }
        }
        ranks[best_j] = f64::INFINITY;
        let pk = best_j >> 1;
        let is_pos = (best_j & 1) == 0;
        beam[out_i] = TrellisPath5 {
            s1: ns1[pk], s2: ns2[pk], s3: ns3[pk], s4: ns4[pk], s5: ns5[pk],
            y: if is_pos { 1.0 } else { -1.0 },
            cost: costs[best_j],
            bits: nbits[pk] | (is_pos as u64),
        };
    }

    let out_bit = ((beam[0].bits >> (EC_TRACEBACK - 1)) & 1) as u8;
    for path in beam.iter_mut().skip(1) {
        if (((path.bits >> (EC_TRACEBACK - 1)) & 1) as u8) != out_bit {
            path.cost = 1e30;
        }
    }
    out_bit
}

/// Stateful M-Algorithm (Beam-Search) Trellis step for ASDM7EC (`M = 4, L = 32`).
#[inline(always)]
fn trellis_step7_gen<const M: usize, const L: u32>(
    beam: &mut [TrellisPath7; M],
    u: f64,
    dither: f64,
    p: &Ciff7Coeffs,
    terminal: Option<&TerminalCost<7>>,
) -> u8 {
    let c1 = CIFFR_7_C[0]; let c2 = CIFFR_7_C[1]; let c3 = CIFFR_7_C[2]; let c4 = CIFFR_7_C[3];
    let c5 = CIFFR_7_C[4]; let c6 = CIFFR_7_C[5]; let c7 = CIFFR_7_C[6];
    let a1 = p.a[0]; let a2 = p.a[1]; let a3 = p.a[2]; let a4 = p.a[3];
    let a5 = p.a[4]; let a6 = p.a[5]; let a7 = p.a[6];
    let g1 = p.g1; let g2 = p.g2; let g3 = p.g3;

    let mut ns1 = [0.0f64; M];
    let mut ns2 = [0.0f64; M];
    let mut ns3 = [0.0f64; M];
    let mut ns4 = [0.0f64; M];
    let mut ns5 = [0.0f64; M];
    let mut ns6 = [0.0f64; M];
    let mut ns7 = [0.0f64; M];
    let mut nbits = [0u64; M];
    let mut costs = [1e30f64; 16];
    let mut ranks = costs;

    for k in 0..M {
        let path = &beam[k];
        if path.cost >= 1e29 {
            continue;
        }
        let s1 = path.s1 * 0.999999 + c1 * (u - path.y);
        let s2 = path.s2 * 0.999999 + c2 * s1 - g1 * path.s3;
        let s3 = path.s3 * 0.999999 + c3 * s2;
        let s4 = path.s4 * 0.999999 + c4 * s3 - g2 * path.s5;
        let s5 = path.s5 * 0.999999 + c5 * s4;
        let s6 = path.s6 * 0.999999 + c6 * s5 - g3 * path.s7;
        let s7 = path.s7 * 0.999999 + c7 * s6;
        let sigma = u + a1 * s1 + a2 * s2 + a3 * s3 + a4 * s4 + a5 * s5 + a6 * s6 + a7 * s7 + dither;

        let ex5 = (s5.abs() - 1.35).max(0.0);
        let ex6 = (s6.abs() - 1.35).max(0.0);
        let ex7 = (s7.abs() - 1.35).max(0.0);
        let pen = if terminal.is_some() { 0.0 } else { 2.0 * (ex5 * ex5 + ex6 * ex6 + ex7 * ex7) };

        let e_pos = sigma - 1.0;
        let e_neg = sigma + 1.0;
        let base = path.cost + pen;
        ns1[k] = s1; ns2[k] = s2; ns3[k] = s3; ns4[k] = s4;
        ns5[k] = s5; ns6[k] = s6; ns7[k] = s7;
        nbits[k] = path.bits << 1;
        costs[2 * k] = base + e_pos * e_pos;
        costs[2 * k + 1] = base + e_neg * e_neg;
        let (mut v_pos, mut v_neg) = (0.0, 0.0);
        if let Some(t) = terminal {
            for ((w, b), free) in t.w.iter().zip(t.b).zip(t.free) {
                let q = b * u + w.iter().zip([s1, s2, s3, s4, s5, s6, s7]).map(|(w, s)| w * s).sum::<f64>();
                v_pos += ((q - b).abs() - free).max(0.0).powi(2);
                v_neg += ((q + b).abs() - free).max(0.0).powi(2);
            }
        }
        ranks[2 * k] = costs[2 * k] + v_pos;
        ranks[2 * k + 1] = costs[2 * k + 1] + v_neg;
    }

    for out_i in 0..M {
        let mut best_j = 0;
        let mut best_c = ranks[0];
        for j in 1..(M * 2) {
            if ranks[j] < best_c {
                best_c = ranks[j];
                best_j = j;
            }
        }
        ranks[best_j] = f64::INFINITY;
        let pk = best_j >> 1;
        let is_pos = (best_j & 1) == 0;
        beam[out_i] = TrellisPath7 {
            s1: ns1[pk], s2: ns2[pk], s3: ns3[pk], s4: ns4[pk],
            s5: ns5[pk], s6: ns6[pk], s7: ns7[pk],
            y: if is_pos { 1.0 } else { -1.0 },
            cost: costs[best_j],
            bits: nbits[pk] | (is_pos as u64),
        };
    }

    let out_bit = ((beam[0].bits >> (L - 1)) & 1) as u8;
    for path in beam.iter_mut().skip(1) {
        if (((path.bits >> (L - 1)) & 1) as u8) != out_bit {
            path.cost = 1e30;
        }
    }
    out_bit
}

#[allow(clippy::too_many_arguments)]
fn modulate_channel5_ec(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    num_blocks: usize,
    inv_ratio: f64,
    p: Ciff5Coeffs,
    terminal: Option<TerminalCost<5>>,
    dither_type: DitherType,
    ditherer: &mut DsdChannelDither,
    gf: Option<&FirFilter>,
    poly_phases: Option<&PolyphaseBank>,
    phase_name: &str,
    w_period: usize,
    beam: &mut [TrellisPath5; EC_BEAM_WIDTH],
    ch_out: &mut [u8],
) {
    let total_bytes = num_blocks * DSD_BLOCK_SIZE;
    let scale = CIFFR_5_SCALE;
    let ratio = 1.0 / inv_ratio;
    let is_min_phase = phase_name.contains("min");

    let mut rng = ditherer.rng;
    let mut prev_gauss = ditherer.prev_gauss;
    let use_fast_gauss = matches!(dither_type, DitherType::Gauss);
    let use_no_dither = matches!(dither_type, DitherType::None);

    if gf.is_none() && w_period > 0 {
        let s1b_stage = upsample_stage1b_4x_slice(pcm, in_len, start_bit, total_bytes, w_period);
        let (pcm, in_len, start_bit, w_period) = if let Some((ref buf, sb, wp)) = s1b_stage {
            (buf.as_slice(), buf.len(), sb, wp)
        } else {
            (pcm, in_len, start_bit, w_period)
        };
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            // Safety: runtime-checked AVX2 + FMA support
            unsafe {
                match terminal {
                    Some(ref t) => modulate_channel5_ec_avx2::<true>(
                        pcm, in_len, start_bit, total_bytes, p, t,
                        dither_type, ditherer, w_period, beam, ch_out,
                    ),
                    None => modulate_channel5_ec_avx2::<false>(
                        pcm, in_len, start_bit, total_bytes, p, &TerminalCost { w: [[0.0; 5]; 2], b: [0.0; 2], free: [0.0; 2] },
                        dither_type, ditherer, w_period, beam, ch_out,
                    ),
                }
            }
            return;
        }
        let inv_w = 1.0 / w_period as f64;
        let mut cur_idx = start_bit / w_period;
        let mut cur_phi = start_bit - cur_idx * w_period;
        let (mut r0, mut r1, mut r2, mut r3) = load_hermite_forward_diffs(pcm, in_len, cur_idx, inv_w, scale);
        for _ in 0..cur_phi {
            r0 += r1; r1 += r2; r2 += r3;
        }

        for byte_idx in 0..total_bytes {
            let mut byte_val = 0u8;
            for bit in 0..8 {
                let u = r0;
                r0 += r1; r1 += r2; r2 += r3;
                cur_phi += 1;
                if cur_phi == w_period {
                    cur_phi = 0;
                    cur_idx += 1;
                    let d = load_hermite_forward_diffs(pcm, in_len, cur_idx, inv_w, scale);
                    r0 = d.0; r1 = d.1; r2 = d.2; r3 = d.3;
                }

                let dither = if use_fast_gauss {
                    next_reg_hp_gauss(&mut rng, &mut prev_gauss)
                } else if use_no_dither {
                    0.0
                } else {
                    ditherer.next_dither(dither_type)
                };
                let b = trellis_step5(beam, u, dither, &p, terminal.as_ref());
                byte_val |= b << bit;
            }
            normalize_or_restart_beam5(beam);
            ch_out[byte_idx] = byte_val;
        }
    } else {
        for byte_idx in 0..total_bytes {
            let mut byte_val = 0u8;
            let base_sample = start_bit + (byte_idx << 3);
            for bit in 0..8 {
                let out_idx = base_sample + bit;
                let raw = if let Some(gf_ref) = gf {
                    if let Some(phases) = poly_phases {
                        let phi = out_idx % phases.p;
                        let entry = &phases.entries[phi];
                        let k_base = entry.k0 + (out_idx / phases.p) as i32 * phases.q as i32;
                        let t = entry.t;
                        if k_base >= 0 && (k_base as usize + t) <= in_len {
                            let mut acc = 0.0;
                            let start = k_base as usize;
                            for j in 0..t {
                                acc += pcm[start + j] * entry.g[j];
                            }
                            acc
                        } else {
                            fir_sample(pcm, in_len, out_idx, ratio, gf_ref)
                        }
                    } else {
                        fir_sample(pcm, in_len, out_idx, ratio, gf_ref)
                    }
                } else {
                    let t_src = out_idx as f64 * inv_ratio;
                    let k = t_src.floor() as usize;
                    let frac = t_src - k as f64;
                    let p1 = if k < in_len { pcm[k] } else { 0.0 };
                    let p2 = if k + 1 < in_len { pcm[k + 1] } else { 0.0 };
                    let p0 = if k > 0 && k - 1 < in_len { pcm[k - 1] } else { p1 };
                    let p3 = if k + 2 < in_len { pcm[k + 2] } else { p2 };
                    if is_min_phase {
                        interpolate_minimum(p0, p1, p2, p3, frac)
                    } else {
                        interpolate_linear(p0, p1, p2, p3, frac)
                    }
                };
                let u = raw * scale;
                let dither = if use_fast_gauss {
                    next_reg_hp_gauss(&mut rng, &mut prev_gauss)
                } else if use_no_dither {
                    0.0
                } else {
                    ditherer.next_dither(dither_type)
                };
                let b = trellis_step5(beam, u, dither, &p, terminal.as_ref());
                byte_val |= b << bit;
            }
            normalize_or_restart_beam5(beam);
            ch_out[byte_idx] = byte_val;
        }
    }

    if use_fast_gauss {
        ditherer.rng = rng;
        ditherer.prev_gauss = prev_gauss;
    }
}

#[allow(clippy::too_many_arguments)]
fn modulate_channel7_ec(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    num_blocks: usize,
    inv_ratio: f64,
    p: Ciff7Coeffs,
    terminal: Option<TerminalCost<7>>,
    dither_type: DitherType,
    ditherer: &mut DsdChannelDither,
    gf: Option<&FirFilter>,
    poly_phases: Option<&PolyphaseBank>,
    phase_name: &str,
    w_period: usize,
    beam: &mut [TrellisPath7; EC_BEAM_WIDTH],
    ch_out: &mut [u8],
) {
    modulate_channel7_ec_gen::<EC_BEAM_WIDTH, EC_TRACEBACK>(
        pcm, in_len, start_bit, num_blocks, inv_ratio, p, terminal,
        dither_type, ditherer, gf, poly_phases, phase_name,
        w_period, beam, ch_out,
    );
}

#[allow(clippy::too_many_arguments)]
fn modulate_channel7_ec_gen<const M: usize, const L: u32>(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    num_blocks: usize,
    inv_ratio: f64,
    p: Ciff7Coeffs,
    terminal: Option<TerminalCost<7>>,
    dither_type: DitherType,
    ditherer: &mut DsdChannelDither,
    gf: Option<&FirFilter>,
    poly_phases: Option<&PolyphaseBank>,
    phase_name: &str,
    w_period: usize,
    beam: &mut [TrellisPath7; M],
    ch_out: &mut [u8],
) {
    let total_bytes = num_blocks * DSD_BLOCK_SIZE;
    let scale = CIFFR_7_SCALE;
    let ratio = 1.0 / inv_ratio;
    let is_min_phase = phase_name.contains("min");

    let mut rng = ditherer.rng;
    let mut prev_gauss = ditherer.prev_gauss;
    let use_fast_gauss = matches!(dither_type, DitherType::Gauss);
    let use_no_dither = matches!(dither_type, DitherType::None);

    if gf.is_none() && w_period > 0 {
        let s1b_stage = upsample_stage1b_4x_slice(pcm, in_len, start_bit, total_bytes, w_period);
        let (pcm, in_len, start_bit, w_period) = if let Some((ref buf, sb, wp)) = s1b_stage {
            (buf.as_slice(), buf.len(), sb, wp)
        } else {
            (pcm, in_len, start_bit, w_period)
        };
        #[cfg(target_arch = "x86_64")]
        if M == EC_BEAM_WIDTH && L == EC_TRACEBACK && std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            if let Ok(beam4) = <&mut [TrellisPath7; EC_BEAM_WIDTH]>::try_from(beam.as_mut_slice()) {
                // Safety: runtime-checked AVX2 + FMA support
                unsafe {
                    match terminal {
                        Some(ref t) => modulate_channel7_ec_avx2::<true>(
                            pcm, in_len, start_bit, total_bytes, p, t,
                            dither_type, ditherer, w_period, beam4, ch_out,
                        ),
                        None => modulate_channel7_ec_avx2::<false>(
                            pcm, in_len, start_bit, total_bytes, p, &TerminalCost { w: [[0.0; 7]; 2], b: [0.0; 2], free: [0.0; 2] },
                            dither_type, ditherer, w_period, beam4, ch_out,
                        ),
                    }
                }
                return;
            }
        }
        let inv_w = 1.0 / w_period as f64;
        let mut cur_idx = start_bit / w_period;
        let mut cur_phi = start_bit - cur_idx * w_period;
        let (mut r0, mut r1, mut r2, mut r3) = load_hermite_forward_diffs(pcm, in_len, cur_idx, inv_w, scale);
        for _ in 0..cur_phi {
            r0 += r1; r1 += r2; r2 += r3;
        }

        for byte_idx in 0..total_bytes {
            let mut byte_val = 0u8;
            for bit in 0..8 {
                let u = r0;
                r0 += r1; r1 += r2; r2 += r3;
                cur_phi += 1;
                if cur_phi == w_period {
                    cur_phi = 0;
                    cur_idx += 1;
                    let d = load_hermite_forward_diffs(pcm, in_len, cur_idx, inv_w, scale);
                    r0 = d.0; r1 = d.1; r2 = d.2; r3 = d.3;
                }

                let dither = if use_fast_gauss {
                    next_reg_hp_gauss(&mut rng, &mut prev_gauss)
                } else if use_no_dither {
                    0.0
                } else {
                    ditherer.next_dither(dither_type)
                };
                let b = trellis_step7_gen::<M, L>(beam, u, dither, &p, terminal.as_ref());
                byte_val |= b << bit;
            }
            normalize_or_restart_beam7(beam);
            ch_out[byte_idx] = byte_val;
        }
    } else {
        for byte_idx in 0..total_bytes {
            let mut byte_val = 0u8;
            let base_sample = start_bit + (byte_idx << 3);
            for bit in 0..8 {
                let out_idx = base_sample + bit;
                let raw = if let Some(gf_ref) = gf {
                    if let Some(phases) = poly_phases {
                        let phi = out_idx % phases.p;
                        let entry = &phases.entries[phi];
                        let k_base = entry.k0 + (out_idx / phases.p) as i32 * phases.q as i32;
                        let t = entry.t;
                        if k_base >= 0 && (k_base as usize + t) <= in_len {
                            let mut acc = 0.0;
                            let start = k_base as usize;
                            for j in 0..t {
                                acc += pcm[start + j] * entry.g[j];
                            }
                            acc
                        } else {
                            fir_sample(pcm, in_len, out_idx, ratio, gf_ref)
                        }
                    } else {
                        fir_sample(pcm, in_len, out_idx, ratio, gf_ref)
                    }
                } else {
                    let t_src = out_idx as f64 * inv_ratio;
                    let k = t_src.floor() as usize;
                    let frac = t_src - k as f64;
                    let p1 = if k < in_len { pcm[k] } else { 0.0 };
                    let p2 = if k + 1 < in_len { pcm[k + 1] } else { 0.0 };
                    let p0 = if k > 0 && k - 1 < in_len { pcm[k - 1] } else { p1 };
                    let p3 = if k + 2 < in_len { pcm[k + 2] } else { p2 };
                    if is_min_phase {
                        interpolate_minimum(p0, p1, p2, p3, frac)
                    } else {
                        interpolate_linear(p0, p1, p2, p3, frac)
                    }
                };
                let u = raw * scale;
                let dither = if use_fast_gauss {
                    next_reg_hp_gauss(&mut rng, &mut prev_gauss)
                } else if use_no_dither {
                    0.0
                } else {
                    ditherer.next_dither(dither_type)
                };
                let b = trellis_step7_gen::<M, L>(beam, u, dither, &p, terminal.as_ref());
                byte_val |= b << bit;
            }
            normalize_or_restart_beam7(beam);
            ch_out[byte_idx] = byte_val;
        }
    }

    if use_fast_gauss {
        ditherer.rng = rng;
        ditherer.prev_gauss = prev_gauss;
    }
}

#[cfg(target_arch = "x86_64")]
const LANE_PERM_64: [i64; 4] = [
    0x0000_0001_0000_0000u64 as i64,
    0x0000_0003_0000_0002u64 as i64,
    0x0000_0005_0000_0004u64 as i64,
    0x0000_0007_0000_0006u64 as i64,
];

#[cfg(target_arch = "x86_64")]
const Y_MASK_LUT: [[f64; 4]; 16] = [
    [-1.0, -1.0, -1.0, -1.0], [ 1.0, -1.0, -1.0, -1.0], [-1.0,  1.0, -1.0, -1.0], [ 1.0,  1.0, -1.0, -1.0],
    [-1.0, -1.0,  1.0, -1.0], [ 1.0, -1.0,  1.0, -1.0], [-1.0,  1.0,  1.0, -1.0], [ 1.0,  1.0,  1.0, -1.0],
    [-1.0, -1.0, -1.0,  1.0], [ 1.0, -1.0, -1.0,  1.0], [-1.0,  1.0, -1.0,  1.0], [ 1.0,  1.0, -1.0,  1.0],
    [-1.0, -1.0,  1.0,  1.0], [ 1.0, -1.0,  1.0,  1.0], [-1.0,  1.0,  1.0,  1.0], [ 1.0,  1.0,  1.0,  1.0],
];

#[cfg(target_arch = "x86_64")]
const Y_BIT_LUT: [[i64; 4]; 16] = [
    [0, 0, 0, 0], [1, 0, 0, 0], [0, 1, 0, 0], [1, 1, 0, 0],
    [0, 0, 1, 0], [1, 0, 1, 0], [0, 1, 1, 0], [1, 1, 1, 0],
    [0, 0, 0, 1], [1, 0, 0, 1], [0, 1, 0, 1], [1, 1, 0, 1],
    [0, 0, 1, 1], [1, 0, 1, 1], [0, 1, 1, 1], [1, 1, 1, 1],
];

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn cmp_swap_u64(a: &mut u64, b: &mut u64) {
    let x = *a;
    let y = *b;
    *a = x.min(y);
    *b = x.max(y);
}

/// Ultra-fast branchless Batcher bitonic half-cleaner on u64-packed (f32_bits << 3 | idx).
/// For non-negative f32 costs, IEEE-754 bit order is strictly monotonic; returns 4 winning indices (0..7)
/// with result[0] guaranteed to be the global minimum.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn select_top4_of_8_fast(pos_bits: [u32; 4], neg_bits: [u32; 4]) -> [usize; 4] {
    let mut l0 = ((pos_bits[0] as u64) << 3) | 0;
    let mut l1 = ((pos_bits[1] as u64) << 3) | 1;
    let mut l2 = ((pos_bits[2] as u64) << 3) | 2;
    let mut l3 = ((pos_bits[3] as u64) << 3) | 3;
    let mut h0 = ((neg_bits[0] as u64) << 3) | 4;
    let mut h1 = ((neg_bits[1] as u64) << 3) | 5;
    let mut h2 = ((neg_bits[2] as u64) << 3) | 6;
    let mut h3 = ((neg_bits[3] as u64) << 3) | 7;

    // 4 parent-pair comparisons
    cmp_swap_u64(&mut l0, &mut h0);
    cmp_swap_u64(&mut l1, &mut h1);
    cmp_swap_u64(&mut l2, &mut h2);
    cmp_swap_u64(&mut l3, &mut h3);

    // 5-op sorting network on l0..l3
    cmp_swap_u64(&mut l0, &mut l1);
    cmp_swap_u64(&mut l2, &mut l3);
    cmp_swap_u64(&mut l0, &mut l2);
    cmp_swap_u64(&mut l1, &mut l3);
    cmp_swap_u64(&mut l1, &mut l2);

    // 5-op sorting network on h0..h3
    cmp_swap_u64(&mut h0, &mut h1);
    cmp_swap_u64(&mut h2, &mut h3);
    cmp_swap_u64(&mut h0, &mut h2);
    cmp_swap_u64(&mut h1, &mut h3);
    cmp_swap_u64(&mut h1, &mut h2);

    // 3-op bitonic merge
    let w0 = l0;
    let w1 = l1.min(h2);
    let w2 = l2.min(h1);
    let w3 = l3.min(h0);
    [(w0 & 7) as usize, (w1 & 7) as usize, (w2 & 7) as usize, (w3 & 7) as usize]
}

/// AVX2 + FMA 4-wide SoA Trellis kernel for ASDM5EC (M = 4 paths in parallel YMM registers, L = 32).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn modulate_channel5_ec_avx2<const ULTRA: bool>(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    total_bytes: usize,
    p: Ciff5Coeffs,
    terminal: &TerminalCost<5>,
    dither_type: DitherType,
    ditherer: &mut DsdChannelDither,
    w_period: usize,
    beam: &mut [TrellisPath5; EC_BEAM_WIDTH],
    ch_out: &mut [u8],
) {
    use std::arch::x86_64::*;

    let scale = CIFFR_5_SCALE;
    let inv_w = 1.0 / w_period as f64;
    let mut cur_idx = start_bit / w_period;
    let mut cur_phi = start_bit - cur_idx * w_period;
    let (mut r0, mut r1, mut r2, mut r3) = load_hermite_forward_diffs(pcm, in_len, cur_idx, inv_w, scale);
    for _ in 0..cur_phi {
        r0 += r1; r1 += r2; r2 += r3;
    }

    let mut rng = ditherer.rng;
    let mut prev_gauss = ditherer.prev_gauss;
    let use_fast_gauss = matches!(dither_type, DitherType::Gauss);
    let use_no_dither = matches!(dither_type, DitherType::None);

    // Load SoA state into YMM registers (lane 0..3 = beam[0..3])
    let mut vs1 = _mm256_setr_pd(beam[0].s1, beam[1].s1, beam[2].s1, beam[3].s1);
    let mut vs2 = _mm256_setr_pd(beam[0].s2, beam[1].s2, beam[2].s2, beam[3].s2);
    let mut vs3 = _mm256_setr_pd(beam[0].s3, beam[1].s3, beam[2].s3, beam[3].s3);
    let mut vs4 = _mm256_setr_pd(beam[0].s4, beam[1].s4, beam[2].s4, beam[3].s4);
    let mut vs5 = _mm256_setr_pd(beam[0].s5, beam[1].s5, beam[2].s5, beam[3].s5);
    let mut vy = _mm256_setr_pd(beam[0].y, beam[1].y, beam[2].y, beam[3].y);
    let mut vcost = _mm256_setr_pd(
        beam[0].cost.min(1e20),
        beam[1].cost.min(1e20),
        beam[2].cost.min(1e20),
        beam[3].cost.min(1e20),
    );
    let mut vbits = _mm256_setr_epi64x(
        beam[0].bits as i64,
        beam[1].bits as i64,
        beam[2].bits as i64,
        beam[3].bits as i64,
    );

    let vleak = _mm256_set1_pd(0.999999);
    let vc1 = _mm256_set1_pd(CIFFR_5_C[0]);
    let vc2 = _mm256_set1_pd(CIFFR_5_C[1]);
    let vc3 = _mm256_set1_pd(CIFFR_5_C[2]);
    let vc4 = _mm256_set1_pd(CIFFR_5_C[3]);
    let vc5 = _mm256_set1_pd(CIFFR_5_C[4]);
    let vg1 = _mm256_set1_pd(p.g1);
    let vg2 = _mm256_set1_pd(p.g2);
    let va1 = _mm256_set1_pd(p.a[0]);
    let va2 = _mm256_set1_pd(p.a[1]);
    let va3 = _mm256_set1_pd(p.a[2]);
    let va4 = _mm256_set1_pd(p.a[3]);
    let va5 = _mm256_set1_pd(p.a[4]);
    let vt = terminal.w.map(|row| row.map(|w| _mm256_set1_pd(w)));
    let vtb = terminal.b.map(|b| _mm256_set1_pd(b));
    let vfree = terminal.free.map(|v| _mm256_set1_pd(v));
    let vone = _mm256_set1_pd(1.0);
    let vzero = _mm256_setzero_pd();
    let vpen_w = _mm256_set1_pd(2.0);
    let vthresh = _mm256_set1_pd(1.35);
    let vprune_cost = _mm256_set1_pd(1e20);
    let vsign_mask = _mm256_set1_pd(-0.0);
    let vlimit = _mm256_set1_pd(TRELLIS_STATE_LIMIT);

    let mut pos_bits = [0u32; 4];
    let mut neg_bits = [0u32; 4];

    for byte_idx in 0..total_bytes {
        let mut byte_val = 0u8;
        for bit in 0..8 {
            let u = r0;
            r0 += r1; r1 += r2; r2 += r3;
            cur_phi += 1;
            if cur_phi == w_period {
                cur_phi = 0;
                cur_idx += 1;
                let d = load_hermite_forward_diffs(pcm, in_len, cur_idx, inv_w, scale);
                r0 = d.0; r1 = d.1; r2 = d.2; r3 = d.3;
            }

            let dither = if use_fast_gauss {
                next_reg_hp_gauss(&mut rng, &mut prev_gauss)
            } else if use_no_dither {
                0.0
            } else {
                ditherer.next_dither(dither_type)
            };

            // Precompute leaked states & resonator feedback bases off the critical serial chain
            let vu = _mm256_set1_pd(u);
            let s1_base = _mm256_mul_pd(vs1, vleak);
            let s2_base = _mm256_fnmadd_pd(vg1, vs3, _mm256_mul_pd(vs2, vleak));
            let s3_base = _mm256_mul_pd(vs3, vleak);
            let s4_base = _mm256_fnmadd_pd(vg2, vs5, _mm256_mul_pd(vs4, vleak));
            let s5_base = _mm256_mul_pd(vs5, vleak);

            // Single-FMA serial integrator update chain
            let ns1 = _mm256_fmadd_pd(vc1, _mm256_sub_pd(vu, vy), s1_base);
            let ns2 = _mm256_fmadd_pd(vc2, ns1, s2_base);
            let ns3 = _mm256_fmadd_pd(vc3, ns2, s3_base);
            let ns4 = _mm256_fmadd_pd(vc4, ns3, s4_base);
            let ns5 = _mm256_fmadd_pd(vc5, ns4, s5_base);

            // Dual-tree parallel FMA accumulation for sigma
            let sig_a = _mm256_fmadd_pd(va3, ns3, _mm256_fmadd_pd(va1, ns1, _mm256_set1_pd(u + dither)));
            let sig_b = _mm256_fmadd_pd(va4, ns4, _mm256_mul_pd(va2, ns2));
            let sigma = _mm256_fmadd_pd(va5, ns5, _mm256_add_pd(sig_a, sig_b));

            // Dual-stage adaptive state energy barrier (s4, s5 > 1.35)
            let base = if ULTRA {
                vcost
            } else {
                let ex4 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, ns4), vthresh), vzero);
                let ex5 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, ns5), vthresh), vzero);
                let ex_sq = _mm256_fmadd_pd(ex4, ex4, _mm256_mul_pd(ex5, ex5));
                _mm256_fmadd_pd(vpen_w, ex_sq, vcost)
            };

            let e_pos = _mm256_sub_pd(sigma, vone);
            let e_neg = _mm256_add_pd(sigma, vone);
            let vc_pos = _mm256_fmadd_pd(e_pos, e_pos, base);
            let vc_neg = _mm256_fmadd_pd(e_neg, e_neg, base);

            // Ultra ranks by error plus terminal cost, but only the error accumulates
            let (vr_pos, vr_neg) = if ULTRA {
                let mut vr_pos = vc_pos;
                let mut vr_neg = vc_neg;
                for ((w, b), free) in vt.iter().zip(vtb).zip(vfree) {
                    let qa = _mm256_fmadd_pd(w[4], ns5, _mm256_fmadd_pd(w[2], ns3, _mm256_fmadd_pd(w[0], ns1, _mm256_mul_pd(b, vu))));
                    let qb = _mm256_fmadd_pd(w[3], ns4, _mm256_mul_pd(w[1], ns2));
                    let q = _mm256_add_pd(qa, qb);
                    let q_pos = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_sub_pd(q, b)), free), vzero);
                    let q_neg = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_add_pd(q, b)), free), vzero);
                    vr_pos = _mm256_fmadd_pd(q_pos, q_pos, vr_pos);
                    vr_neg = _mm256_fmadd_pd(q_neg, q_neg, vr_neg);
                }
                (vr_pos, vr_neg)
            } else {
                (vc_pos, vc_neg)
            };

            _mm_storeu_si128(pos_bits.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_pos)));
            _mm_storeu_si128(neg_bits.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_neg)));

            let w = select_top4_of_8_fast(pos_bits, neg_bits);
            let p0 = w[0] & 3;
            let p1 = w[1] & 3;
            let p2 = w[2] & 3;
            let p3 = w[3] & 3;

            let vperm = _mm256_setr_epi64x(
                LANE_PERM_64[p0],
                LANE_PERM_64[p1],
                LANE_PERM_64[p2],
                LANE_PERM_64[p3],
            );
            vs1 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns1), vperm));
            vs2 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns2), vperm));
            vs3 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns3), vperm));
            vs4 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns4), vperm));
            vs5 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns5), vperm));

            let b0 = ((w[0] & 4) == 0) as usize;
            let b1 = ((w[1] & 4) == 0) as usize;
            let b2 = ((w[2] & 4) == 0) as usize;
            let b3 = ((w[3] & 4) == 0) as usize;
            let y_mask = b0 | (b1 << 1) | (b2 << 2) | (b3 << 3);
            vy = _mm256_loadu_pd(Y_MASK_LUT[y_mask].as_ptr());

            let vcp_perm = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(vc_pos), vperm));
            let vcn_perm = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(vc_neg), vperm));
            let vcost_sel = _mm256_blendv_pd(vcp_perm, vcn_perm, vy);

            // In-register YMM 64-bit path history shift & branchless ancestor pruning
            let vbits_perm = _mm256_permutevar8x32_epi32(vbits, vperm);
            let vnew_bits = _mm256_loadu_si256(Y_BIT_LUT[y_mask].as_ptr() as *const __m256i);
            vbits = _mm256_or_si256(_mm256_add_epi64(vbits_perm, vbits_perm), vnew_bits);

            let vanc_sign = _mm256_castsi256_pd(_mm256_slli_epi64(vbits, (64 - EC_TRACEBACK) as i32));
            let out_bit = (_mm256_movemask_pd(vanc_sign) & 1) as u8;
            byte_val |= out_bit << bit;

            let vanc0 = _mm256_permute4x64_pd(vanc_sign, 0x00);
            let vprune_mask = _mm256_xor_pd(vanc_sign, vanc0);
            vcost = _mm256_blendv_pd(vcost_sel, vprune_cost, vprune_mask);
        }

        // Per-byte cost re-zeroing (clamped >= 0.0 for monotonic f32 bit sorting) and rare stability clamp
        let base_c = if ULTRA {
            // The best-ranked path need not have the smallest error
            let m = _mm256_min_pd(vcost, _mm256_permute4x64_pd(vcost, 0x4E));
            _mm256_min_pd(m, _mm256_permute_pd(m, 0x5))
        } else {
            _mm256_broadcastsd_pd(_mm256_castpd256_pd128(vcost))
        };
        vcost = _mm256_max_pd(_mm256_sub_pd(vcost, base_c), vzero);

        let mut over = vzero;
        for v in [vs1, vs2, vs3, vs4, vs5] {
            let a = _mm256_andnot_pd(vsign_mask, v);
            over = _mm256_or_pd(over, _mm256_cmp_pd(a, vlimit, _CMP_NLE_UQ));
        }
        // Same rule as `normalize_or_restart_beam5`
        over = _mm256_and_pd(over, _mm256_cmp_pd(vcost, vprune_cost, _CMP_NGE_UQ));
        if _mm256_movemask_pd(over) != 0 {
            vs1 = vzero;
            vs2 = vzero;
            vs3 = vzero;
            vs4 = vzero;
            vs5 = vzero;
            vcost = _mm256_setr_pd(0.0, 1e20, 1e20, 1e20);
        }
        ch_out[byte_idx] = byte_val;
    }

    if use_fast_gauss {
        ditherer.rng = rng;
        ditherer.prev_gauss = prev_gauss;
    }

    let mut a1 = [0.0f64; 4]; let mut a2 = [0.0f64; 4]; let mut a3 = [0.0f64; 4];
    let mut a4 = [0.0f64; 4]; let mut a5 = [0.0f64; 4];
    let mut ay = [0.0f64; 4]; let mut ac = [0.0f64; 4]; let mut ab = [0u64; 4];
    _mm256_storeu_pd(a1.as_mut_ptr(), vs1);
    _mm256_storeu_pd(a2.as_mut_ptr(), vs2);
    _mm256_storeu_pd(a3.as_mut_ptr(), vs3);
    _mm256_storeu_pd(a4.as_mut_ptr(), vs4);
    _mm256_storeu_pd(a5.as_mut_ptr(), vs5);
    _mm256_storeu_pd(ay.as_mut_ptr(), vy);
    _mm256_storeu_pd(ac.as_mut_ptr(), vcost);
    _mm256_storeu_si256(ab.as_mut_ptr() as *mut __m256i, vbits);
    for k in 0..4 {
        beam[k] = TrellisPath5 {
            s1: a1[k], s2: a2[k], s3: a3[k], s4: a4[k], s5: a5[k],
            y: ay[k],
            cost: if ac[k] >= 1e19 { 1e30 } else { ac[k] },
            bits: ab[k],
        };
    }
}

/// AVX2 + FMA 4-wide SoA Trellis kernel for ASDM7EC (M = 4 paths in parallel YMM registers, L = 32).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn modulate_channel7_ec_avx2<const ULTRA: bool>(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    total_bytes: usize,
    p: Ciff7Coeffs,
    terminal: &TerminalCost<7>,
    dither_type: DitherType,
    ditherer: &mut DsdChannelDither,
    w_period: usize,
    beam: &mut [TrellisPath7; EC_BEAM_WIDTH],
    ch_out: &mut [u8],
) {
    use std::arch::x86_64::*;

    let scale = CIFFR_7_SCALE;
    let inv_w = 1.0 / w_period as f64;
    let mut cur_idx = start_bit / w_period;
    let mut cur_phi = start_bit - cur_idx * w_period;
    let (mut r0, mut r1, mut r2, mut r3) = load_hermite_forward_diffs(pcm, in_len, cur_idx, inv_w, scale);
    for _ in 0..cur_phi {
        r0 += r1; r1 += r2; r2 += r3;
    }

    let mut rng = ditherer.rng;
    let mut prev_gauss = ditherer.prev_gauss;
    let use_fast_gauss = matches!(dither_type, DitherType::Gauss);
    let use_no_dither = matches!(dither_type, DitherType::None);

    let mut vs1 = _mm256_setr_pd(beam[0].s1, beam[1].s1, beam[2].s1, beam[3].s1);
    let mut vs2 = _mm256_setr_pd(beam[0].s2, beam[1].s2, beam[2].s2, beam[3].s2);
    let mut vs3 = _mm256_setr_pd(beam[0].s3, beam[1].s3, beam[2].s3, beam[3].s3);
    let mut vs4 = _mm256_setr_pd(beam[0].s4, beam[1].s4, beam[2].s4, beam[3].s4);
    let mut vs5 = _mm256_setr_pd(beam[0].s5, beam[1].s5, beam[2].s5, beam[3].s5);
    let mut vs6 = _mm256_setr_pd(beam[0].s6, beam[1].s6, beam[2].s6, beam[3].s6);
    let mut vs7 = _mm256_setr_pd(beam[0].s7, beam[1].s7, beam[2].s7, beam[3].s7);
    let mut vy = _mm256_setr_pd(beam[0].y, beam[1].y, beam[2].y, beam[3].y);
    let mut vcost = _mm256_setr_pd(
        beam[0].cost.min(1e20),
        beam[1].cost.min(1e20),
        beam[2].cost.min(1e20),
        beam[3].cost.min(1e20),
    );
    let mut vbits = _mm256_setr_epi64x(
        beam[0].bits as i64,
        beam[1].bits as i64,
        beam[2].bits as i64,
        beam[3].bits as i64,
    );

    let vleak = _mm256_set1_pd(0.999999);
    let vc1 = _mm256_set1_pd(CIFFR_7_C[0]);
    let vc2 = _mm256_set1_pd(CIFFR_7_C[1]);
    let vc3 = _mm256_set1_pd(CIFFR_7_C[2]);
    let vc4 = _mm256_set1_pd(CIFFR_7_C[3]);
    let vc5 = _mm256_set1_pd(CIFFR_7_C[4]);
    let vc6 = _mm256_set1_pd(CIFFR_7_C[5]);
    let vc7 = _mm256_set1_pd(CIFFR_7_C[6]);
    let vg1 = _mm256_set1_pd(p.g1);
    let vg2 = _mm256_set1_pd(p.g2);
    let vg3 = _mm256_set1_pd(p.g3);
    let va1 = _mm256_set1_pd(p.a[0]);
    let va2 = _mm256_set1_pd(p.a[1]);
    let va3 = _mm256_set1_pd(p.a[2]);
    let va4 = _mm256_set1_pd(p.a[3]);
    let va5 = _mm256_set1_pd(p.a[4]);
    let va6 = _mm256_set1_pd(p.a[5]);
    let va7 = _mm256_set1_pd(p.a[6]);
    let vt = terminal.w.map(|row| row.map(|w| _mm256_set1_pd(w)));
    let vtb = terminal.b.map(|b| _mm256_set1_pd(b));
    let vfree = terminal.free.map(|v| _mm256_set1_pd(v));
    let vone = _mm256_set1_pd(1.0);
    let vzero = _mm256_setzero_pd();
    let vpen_w = _mm256_set1_pd(2.0);
    let vthresh = _mm256_set1_pd(1.35);
    let vprune_cost = _mm256_set1_pd(1e20);
    let vsign_mask = _mm256_set1_pd(-0.0);
    let vlimit = _mm256_set1_pd(TRELLIS_STATE_LIMIT);

    let mut pos_bits = [0u32; 4];
    let mut neg_bits = [0u32; 4];

    for byte_idx in 0..total_bytes {
        let mut byte_val = 0u8;
        for bit in 0..8 {
            let u = r0;
            r0 += r1; r1 += r2; r2 += r3;
            cur_phi += 1;
            if cur_phi == w_period {
                cur_phi = 0;
                cur_idx += 1;
                let d = load_hermite_forward_diffs(pcm, in_len, cur_idx, inv_w, scale);
                r0 = d.0; r1 = d.1; r2 = d.2; r3 = d.3;
            }

            let dither = if use_fast_gauss {
                next_reg_hp_gauss(&mut rng, &mut prev_gauss)
            } else if use_no_dither {
                0.0
            } else {
                ditherer.next_dither(dither_type)
            };

            // Precompute leaked states & resonator feedback bases in parallel off the critical serial chain
            let vu = _mm256_set1_pd(u);
            let s1_base = _mm256_mul_pd(vs1, vleak);
            let s2_base = _mm256_fnmadd_pd(vg1, vs3, _mm256_mul_pd(vs2, vleak));
            let s3_base = _mm256_mul_pd(vs3, vleak);
            let s4_base = _mm256_fnmadd_pd(vg2, vs5, _mm256_mul_pd(vs4, vleak));
            let s5_base = _mm256_mul_pd(vs5, vleak);
            let s6_base = _mm256_fnmadd_pd(vg3, vs7, _mm256_mul_pd(vs6, vleak));
            let s7_base = _mm256_mul_pd(vs7, vleak);

            // Single-FMA serial integrator update chain (1 FMA per stage instead of 3 serial ops)
            let ns1 = _mm256_fmadd_pd(vc1, _mm256_sub_pd(vu, vy), s1_base);
            let ns2 = _mm256_fmadd_pd(vc2, ns1, s2_base);
            let ns3 = _mm256_fmadd_pd(vc3, ns2, s3_base);
            let ns4 = _mm256_fmadd_pd(vc4, ns3, s4_base);
            let ns5 = _mm256_fmadd_pd(vc5, ns4, s5_base);
            let ns6 = _mm256_fmadd_pd(vc6, ns5, s6_base);
            let ns7 = _mm256_fmadd_pd(vc7, ns6, s7_base);

            // Dual-tree parallel FMA accumulation for sigma
            let sig_a = _mm256_fmadd_pd(va5, ns5, _mm256_fmadd_pd(va3, ns3, _mm256_fmadd_pd(va1, ns1, _mm256_set1_pd(u + dither))));
            let sig_b = _mm256_fmadd_pd(va6, ns6, _mm256_fmadd_pd(va4, ns4, _mm256_mul_pd(va2, ns2)));
            let sigma = _mm256_fmadd_pd(va7, ns7, _mm256_add_pd(sig_a, sig_b));

            // Multi-stage adaptive state energy barrier (s5, s6, s7 > 1.35) for 0 dBFS full-scale stability
            let base = if ULTRA {
                vcost
            } else {
                let ex5 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, ns5), vthresh), vzero);
                let ex6 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, ns6), vthresh), vzero);
                let ex7 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, ns7), vthresh), vzero);
                let ex_sq = _mm256_fmadd_pd(ex5, ex5, _mm256_fmadd_pd(ex6, ex6, _mm256_mul_pd(ex7, ex7)));
                _mm256_fmadd_pd(vpen_w, ex_sq, vcost)
            };

            let e_pos = _mm256_sub_pd(sigma, vone);
            let e_neg = _mm256_add_pd(sigma, vone);
            let vc_pos = _mm256_fmadd_pd(e_pos, e_pos, base);
            let vc_neg = _mm256_fmadd_pd(e_neg, e_neg, base);

            // Ultra ranks by error plus terminal cost, but only the error accumulates
            let (vr_pos, vr_neg) = if ULTRA {
                let mut vr_pos = vc_pos;
                let mut vr_neg = vc_neg;
                for ((w, b), free) in vt.iter().zip(vtb).zip(vfree) {
                    let qa = _mm256_fmadd_pd(w[6], ns7, _mm256_fmadd_pd(w[4], ns5, _mm256_fmadd_pd(w[2], ns3, _mm256_fmadd_pd(w[0], ns1, _mm256_mul_pd(b, vu)))));
                    let qb = _mm256_fmadd_pd(w[5], ns6, _mm256_fmadd_pd(w[3], ns4, _mm256_mul_pd(w[1], ns2)));
                    let q = _mm256_add_pd(qa, qb);
                    let q_pos = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_sub_pd(q, b)), free), vzero);
                    let q_neg = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_add_pd(q, b)), free), vzero);
                    vr_pos = _mm256_fmadd_pd(q_pos, q_pos, vr_pos);
                    vr_neg = _mm256_fmadd_pd(q_neg, q_neg, vr_neg);
                }
                (vr_pos, vr_neg)
            } else {
                (vc_pos, vc_neg)
            };

            _mm_storeu_si128(pos_bits.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_pos)));
            _mm_storeu_si128(neg_bits.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_neg)));

            let w = select_top4_of_8_fast(pos_bits, neg_bits);
            let p0 = w[0] & 3;
            let p1 = w[1] & 3;
            let p2 = w[2] & 3;
            let p3 = w[3] & 3;

            let vperm = _mm256_setr_epi64x(
                LANE_PERM_64[p0],
                LANE_PERM_64[p1],
                LANE_PERM_64[p2],
                LANE_PERM_64[p3],
            );
            vs1 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns1), vperm));
            vs2 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns2), vperm));
            vs3 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns3), vperm));
            vs4 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns4), vperm));
            vs5 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns5), vperm));
            vs6 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns6), vperm));
            vs7 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(ns7), vperm));

            let b0 = ((w[0] & 4) == 0) as usize;
            let b1 = ((w[1] & 4) == 0) as usize;
            let b2 = ((w[2] & 4) == 0) as usize;
            let b3 = ((w[3] & 4) == 0) as usize;
            let y_mask = b0 | (b1 << 1) | (b2 << 2) | (b3 << 3);
            vy = _mm256_loadu_pd(Y_MASK_LUT[y_mask].as_ptr());

            // Permute vc_pos & vc_neg directly in YMM registers (eliminates c_all store-to-load stall)
            let vcp_perm = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(vc_pos), vperm));
            let vcn_perm = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(vc_neg), vperm));
            let vcost_sel = _mm256_blendv_pd(vcp_perm, vcn_perm, vy);

            // In-register YMM 64-bit path history shift & branchless ancestor pruning
            let vbits_perm = _mm256_permutevar8x32_epi32(vbits, vperm);
            let vnew_bits = _mm256_loadu_si256(Y_BIT_LUT[y_mask].as_ptr() as *const __m256i);
            vbits = _mm256_or_si256(_mm256_add_epi64(vbits_perm, vbits_perm), vnew_bits);

            let vanc_sign = _mm256_castsi256_pd(_mm256_slli_epi64(vbits, (64 - EC_TRACEBACK) as i32));
            let out_bit = (_mm256_movemask_pd(vanc_sign) & 1) as u8;
            byte_val |= out_bit << bit;

            let vanc0 = _mm256_permute4x64_pd(vanc_sign, 0x00);
            let vprune_mask = _mm256_xor_pd(vanc_sign, vanc0);
            vcost = _mm256_blendv_pd(vcost_sel, vprune_cost, vprune_mask);
        }

        let base_c = if ULTRA {
            // The best-ranked path need not have the smallest error
            let m = _mm256_min_pd(vcost, _mm256_permute4x64_pd(vcost, 0x4E));
            _mm256_min_pd(m, _mm256_permute_pd(m, 0x5))
        } else {
            _mm256_broadcastsd_pd(_mm256_castpd256_pd128(vcost))
        };
        vcost = _mm256_max_pd(_mm256_sub_pd(vcost, base_c), vzero);

        let mut over = vzero;
        for v in [vs1, vs2, vs3, vs4, vs5, vs6, vs7] {
            let a = _mm256_andnot_pd(vsign_mask, v);
            over = _mm256_or_pd(over, _mm256_cmp_pd(a, vlimit, _CMP_NLE_UQ));
        }
        // Same rule as `normalize_or_restart_beam7`
        over = _mm256_and_pd(over, _mm256_cmp_pd(vcost, vprune_cost, _CMP_NGE_UQ));
        if _mm256_movemask_pd(over) != 0 {
            vs1 = vzero;
            vs2 = vzero;
            vs3 = vzero;
            vs4 = vzero;
            vs5 = vzero;
            vs6 = vzero;
            vs7 = vzero;
            vcost = _mm256_setr_pd(0.0, 1e20, 1e20, 1e20);
        }
        ch_out[byte_idx] = byte_val;
    }

    if use_fast_gauss {
        ditherer.rng = rng;
        ditherer.prev_gauss = prev_gauss;
    }

    let mut a1 = [0.0f64; 4]; let mut a2 = [0.0f64; 4]; let mut a3 = [0.0f64; 4];
    let mut a4 = [0.0f64; 4]; let mut a5 = [0.0f64; 4]; let mut a6 = [0.0f64; 4];
    let mut a7 = [0.0f64; 4]; let mut ay = [0.0f64; 4]; let mut ac = [0.0f64; 4]; let mut ab = [0u64; 4];
    _mm256_storeu_pd(a1.as_mut_ptr(), vs1);
    _mm256_storeu_pd(a2.as_mut_ptr(), vs2);
    _mm256_storeu_pd(a3.as_mut_ptr(), vs3);
    _mm256_storeu_pd(a4.as_mut_ptr(), vs4);
    _mm256_storeu_pd(a5.as_mut_ptr(), vs5);
    _mm256_storeu_pd(a6.as_mut_ptr(), vs6);
    _mm256_storeu_pd(a7.as_mut_ptr(), vs7);
    _mm256_storeu_pd(ay.as_mut_ptr(), vy);
    _mm256_storeu_pd(ac.as_mut_ptr(), vcost);
    _mm256_storeu_si256(ab.as_mut_ptr() as *mut __m256i, vbits);
    for k in 0..4 {
        beam[k] = TrellisPath7 {
            s1: a1[k], s2: a2[k], s3: a3[k], s4: a4[k],
            s5: a5[k], s6: a6[k], s7: a7[k],
            y: ay[k],
            cost: if ac[k] >= 1e19 { 1e30 } else { ac[k] },
            bits: ab[k],
        };
    }
}

/// Re-zeroes the path costs and restarts the integrators once a path has diverged.
///
/// A diverged high-order loop never settles by itself: limiting its states only traps it in a loud
/// limit cycle, which goes on even when the input is silent.
#[inline(always)]
fn normalize_or_restart_beam5<const N: usize>(beam: &mut [TrellisPath5; N]) {
    let base_cost = beam.iter().map(|path| path.cost).fold(f64::INFINITY, f64::min);
    let mut diverged = false;
    for path in beam.iter_mut() {
        if !(path.cost >= 1e29) {
            path.cost -= base_cost;
            diverged |= [path.s1, path.s2, path.s3, path.s4, path.s5]
                .iter()
                .any(|s| !(s.abs() <= TRELLIS_STATE_LIMIT));
        }
    }
    if diverged {
        for (i, path) in beam.iter_mut().enumerate() {
            *path = TrellisPath5 {
                s1: 0.0, s2: 0.0, s3: 0.0, s4: 0.0, s5: 0.0,
                y: path.y,
                cost: if i == 0 { 0.0 } else { 1e30 },
                bits: path.bits,
            };
        }
    }
}

/// Re-zeroes the path costs and restarts the integrators once a path has diverged.
///
/// A diverged high-order loop never settles by itself: limiting its states only traps it in a loud
/// limit cycle, which goes on even when the input is silent.
#[inline(always)]
fn normalize_or_restart_beam7<const N: usize>(beam: &mut [TrellisPath7; N]) {
    let base_cost = beam.iter().map(|path| path.cost).fold(f64::INFINITY, f64::min);
    let mut diverged = false;
    for path in beam.iter_mut() {
        if !(path.cost >= 1e29) {
            path.cost -= base_cost;
            diverged |= [path.s1, path.s2, path.s3, path.s4, path.s5, path.s6, path.s7]
                .iter()
                .any(|s| !(s.abs() <= TRELLIS_STATE_LIMIT));
        }
    }
    if diverged {
        for (i, path) in beam.iter_mut().enumerate() {
            *path = TrellisPath7 {
                s1: 0.0, s2: 0.0, s3: 0.0, s4: 0.0, s5: 0.0, s6: 0.0, s7: 0.0,
                y: path.y,
                cost: if i == 0 { 0.0 } else { 1e30 },
                bits: path.bits,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ultrasonic_fir_zero_phase_symmetry_passband_and_stopband() {
        let fs = 192_000.0;
        let n = 1024usize;
        // Impulse symmetry check (0-phase)
        let mut imp_l = vec![0.0f64; n];
        imp_l[512] = 1.0;
        let mut imp_r = imp_l.clone();
        apply_ultrasonic_fir_zero_phase(fs, "30k", &mut imp_l, &mut imp_r);
        for d in 1..64usize {
            assert!(
                (imp_l[512 - d] - imp_l[512 + d]).abs() < 1e-12,
                "Ultrasonic FIR not zero-phase at d={}",
                d
            );
        }

        // Passband 10 kHz (< 0.01 dB loss) vs Stopband 60 kHz (> 70 dB attenuation)
        let mut p_l: Vec<f64> = (0..n).map(|i| (2.0 * PI * 10_000.0 * i as f64 / fs).sin()).collect();
        let mut p_r = p_l.clone();
        apply_ultrasonic_fir_zero_phase(fs, "30k", &mut p_l, &mut p_r);
        let rms_p = (p_l[256..768].iter().map(|&x| x * x).sum::<f64>() / 512.0).sqrt();
        let pass_db = 20.0 * (rms_p / (1.0 / 2.0f64.sqrt())).log10();
        assert!(pass_db.abs() < 0.02, "10 kHz passband deviation too large: {:.4} dB", pass_db);

        let mut s_l: Vec<f64> = (0..n).map(|i| (2.0 * PI * 60_000.0 * i as f64 / fs).sin()).collect();
        let mut s_r = s_l.clone();
        apply_ultrasonic_fir_zero_phase(fs, "30k", &mut s_l, &mut s_r);
        let rms_s = (s_l[256..768].iter().map(|&x| x * x).sum::<f64>() / 512.0).sqrt();
        let stop_db = 20.0 * (rms_s / (1.0 / 2.0f64.sqrt())).max(1e-12).log10();
        assert!(stop_db < -70.0, "60 kHz stopband attenuation insufficient: {:.2} dB", stop_db);
    }

    /// A diverged trellis modulator used to stay in a limit cycle, heard as hiss even in silence.
    #[test]
    fn test_modulators_fall_silent_again_after_overload() {
        use rustfft::{num_complex::Complex, FftPlanner};
        const BLOCKS: usize = 100;
        const LOUD_BLOCKS: usize = 60;
        let (dsd_rate, ratio) = (11_289_600u32, 32usize);
        let bits_per_block = DSD_BLOCK_SIZE * 8;
        let mut rng = 777u64;
        let mut level = 1.0;
        let x: Vec<f64> = (0..BLOCKS * bits_per_block / ratio + 64)
            .map(|i| {
                if i % 7 == 0 {
                    rng ^= rng << 13;
                    rng ^= rng >> 7;
                    rng ^= rng << 17;
                    level = if rng & 1 == 0 { 0.95 } else { -0.95 };
                }
                if i < LOUD_BLOCKS * bits_per_block / ratio { level } else { 0.0 }
            })
            .collect();
        for order in [5u8, 7, 50, 55, 70, 75] {
            let mut m = DsdModulator::new(order, "precise-linear", DitherType::Gauss, None);
            m.set_dsd_rate(dsd_rate);
            let mut out = vec![0u8; BLOCKS * 2 * DSD_BLOCK_SIZE];
            m.run_blocks(&x, &x, x.len(), 0, BLOCKS, 1.0 / ratio as f64, &mut out);

            // Level up to 20 kHz in the last 32 blocks of the left channel
            let bits: Vec<u8> = out[(BLOCKS - 32) * 2 * DSD_BLOCK_SIZE..]
                .chunks(2 * DSD_BLOCK_SIZE)
                .flat_map(|pair| pair[..DSD_BLOCK_SIZE].to_vec())
                .collect();
            let n = bits.len() * 8;
            let mut buf: Vec<Complex<f64>> = (0..n)
                .map(|i| {
                    let t = 2.0 * PI * i as f64 / n as f64;
                    let w = 0.35875 - 0.48829 * t.cos() + 0.14128 * (2.0 * t).cos() - 0.01168 * (3.0 * t).cos();
                    Complex::new(if (bits[i / 8] >> (i % 8)) & 1 == 1 { w } else { -w }, 0.0)
                })
                .collect();
            FftPlanner::new().plan_fft_forward(n).process(&mut buf);
            let top = (20_000.0 / dsd_rate as f64 * n as f64) as usize;
            let power = buf[5..top].iter().map(|z| z.norm_sqr()).sum::<f64>() * 2.0 / (0.258 * (n as f64).powi(2));
            let db = 10.0 * power.max(1e-30).log10();
            assert!(db < -120.0, "order {order}: {db:.0} dB of noise in silence");
        }
    }

    #[test]
    fn test_retired_orders_run_as_their_replacements() {
        let x: Vec<f64> = (0..8192).map(|i| 0.5 * (2.0 * PI * 1000.0 * i as f64 / 352_800.0).sin()).collect();
        let render = |order: u8| {
            let mut m = DsdModulator::new(order, "precise-linear", DitherType::Tpdf, None);
            m.set_dsd_rate(2_822_400);
            let mut out = vec![0u8; 2 * DSD_BLOCK_SIZE];
            m.run_blocks(&x, &x, x.len(), 0, 1, 1.0 / 8.0, &mut out);
            out
        };
        assert!(render(78) == render(70));
        assert!(render(79) == render(75));
    }

    fn eval_dsd_20khz_snr_and_isi(order: u8, dsd_rate: u32, num_blocks: usize, amp: f64) -> (f64, f64, f64, f64, f64) {
        let src_rate = 352_800.0;
        let fft_n = (num_blocks - 1) * DSD_SAMPLES_PER_BLOCK;
        let fft_n = fft_n.next_power_of_two() / 2; // e.g. 65536 at 4 blocks, 131072 at 8 blocks
        let sig_bin = ((1000.0 * fft_n as f64) / dsd_rate as f64).round().max(1.0) as usize;
        let freq = sig_bin as f64 * dsd_rate as f64 / fft_n as f64;
        let total_dsd = num_blocks * DSD_SAMPLES_PER_BLOCK;
        let src_dec = (dsd_rate as usize / 352_800).max(1);
        let n_src = total_dsd / src_dec + 64;
        let left: Vec<f64> = (0..n_src)
            .map(|i| amp * (2.0 * PI * freq * (i as f64) / src_rate).sin())
            .collect();
        let right = left.clone();

        let mut modulator = DsdModulator::new(order, "precise-linear", DitherType::Gauss, None);
        modulator.set_dsd_rate(dsd_rate);
        let mut out = vec![0u8; DSD_BLOCK_SIZE * 2 * num_blocks];
        let t0 = std::time::Instant::now();
        modulator.run_blocks(&left, &right, n_src, 0, num_blocks, src_rate / dsd_rate as f64, &mut out);
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(modulator.s1_l.is_finite() && modulator.s7_l.is_finite());
        assert!(
            modulator.s1_l.abs() < 8.0 && modulator.s7_l.abs() < 8.0,
            "order={} rate={} amp={} s1={:.3} s7={:.3}",
            order, dsd_rate, amp, modulator.s1_l, modulator.s7_l
        );

        let mut bits = Vec::with_capacity(total_dsd);
        let mut transitions = 0usize;
        let mut prev_bit = 0.0f64;
        for b in 0..num_blocks {
            let off = b * 2 * DSD_BLOCK_SIZE;
            for i in 0..DSD_BLOCK_SIZE {
                let byte = out[off + i];
                for bit in 0..8 {
                    let v = if (byte >> bit) & 1 == 1 { 1.0 } else { -1.0 };
                    if !bits.is_empty() && v != prev_bit {
                        transitions += 1;
                    }
                    prev_bit = v;
                    bits.push(v);
                }
            }
        }
        let transition_rate = transitions as f64 / bits.len() as f64;

        // Measure true 20 Hz - 20 kHz in-band SNR and 20-50 / 50-100 kHz ultrasonic noise directly on 1-bit DSD stream
        let start = bits.len() - fft_n;
        let mut planner = rustfft::FftPlanner::<f64>::new();
        let fft = planner.plan_fft_forward(fft_n);
        let mut buf: Vec<rustfft::num_complex::Complex<f64>> = (0..fft_n)
            .map(|i| {
                let s = (PI * i as f64 / fft_n as f64).sin();
                let s2 = s * s;
                let win = s2 * s2 * s2;
                rustfft::num_complex::Complex::new(bits[start + i] * win, 0.0)
            })
            .collect();
        fft.process(&mut buf);

        let df = dsd_rate as f64 / fft_n as f64;
        let min_bin = (20.0 / df).ceil() as usize;
        let max_aud_bin = ((20_000.0 / df).floor() as usize).min(fft_n / 2 - 1);
        let max_50k_bin = ((50_000.0 / df).floor() as usize).min(fft_n / 2 - 1);
        let max_100k_bin = ((100_000.0 / df).floor() as usize).min(fft_n / 2 - 1);
        let mut sig_pow = 0.0;
        let mut noise_pow = 0.0;
        for bin in min_bin..=max_aud_bin {
            let pwr = buf[bin].norm_sqr();
            if bin >= sig_bin.saturating_sub(4) && bin <= sig_bin + 4 {
                sig_pow += pwr;
            } else {
                noise_pow += pwr;
            }
        }
        let mut ult_20_50_pow = 0.0;
        for bin in (max_aud_bin + 1)..=max_50k_bin {
            ult_20_50_pow += buf[bin].norm_sqr();
        }
        let mut ult_50_100_pow = 0.0;
        for bin in (max_50k_bin + 1)..=max_100k_bin {
            ult_50_100_pow += buf[bin].norm_sqr();
        }
        let snr_db = 10.0 * (sig_pow / noise_pow.max(1e-30)).log10();
        let ult_20_50k_db = 10.0 * (ult_20_50_pow / sig_pow.max(1e-30)).log10();
        let ult_50_100k_db = 10.0 * (ult_50_100_pow / sig_pow.max(1e-30)).log10();
        (snr_db, ult_20_50k_db, ult_50_100k_db, transition_rate, elapsed_ms)
    }

    #[test]
    fn test_ultra_beats_ec_in_noise_at_every_rate() {
        let rates = [(2_822_400u32, 4usize), (5_644_800, 8), (11_289_600, 8), (22_579_200, 8)];
        for (rate, blocks) in rates {
            for (ec, ultra) in [(50u8, 55u8), (70, 75)] {
                for amp in [0.5, 0.01] {
                    let (snr_ec, _, _, _, _) = eval_dsd_20khz_snr_and_isi(ec, rate, blocks, amp);
                    let (snr_ultra, _, _, _, _) = eval_dsd_20khz_snr_and_isi(ultra, rate, blocks, amp);
                    println!("{rate} order {ultra} amp {amp}: EC {snr_ec:.2} dB, Ultra {snr_ultra:.2} dB");
                    assert!(snr_ultra > snr_ec + 2.0, "{rate} order {ultra} amp {amp}: {snr_ultra:.2} dB vs EC {snr_ec:.2} dB");
                }
            }
        }
    }

    #[test]
    fn test_ultra_stays_stable_at_high_level() {
        for (rate, blocks) in [(2_822_400u32, 4usize), (5_644_800, 8), (11_289_600, 8), (22_579_200, 8)] {
            let (snr_hi, _, _, _, _) = eval_dsd_20khz_snr_and_isi(75, rate, blocks, 0.65);
            assert!(snr_hi > 100.0, "{rate} at 0.65: {snr_hi:.2} dB");
        }
    }
}
