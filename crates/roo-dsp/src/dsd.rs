use std::f64::consts::PI;
use serde::{Deserialize, Serialize};
use crate::fir::{fir_sample, interpolate_linear, interpolate_minimum, FirFilter, PolyphaseBank};
use crate::mash7::{Mash7Modulator, MASH7_DEFAULT_SEED_L, MASH7_DEFAULT_SEED_R, MASH7_PIPE_CHUNK};
use crate::cascade7::{Cascade7Modulator, CASCADE7_CHUNK_SAMPLES, CASCADE7_DEFAULT_SEED_L, CASCADE7_DEFAULT_SEED_R};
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
    pub leak: f64,
}

pub fn get_ciff5_params(inv_ratio: f64) -> Ciff5Coeffs {
    get_ciff5_params_for_osr(1.0 / inv_ratio)
}

pub fn get_ciff5_params_for_osr(ratio: f64) -> Ciff5Coeffs {
    let leak = crate::mash7::dsd_integrator_leak_for_osr(ratio);
    if ratio >= 384.0 {
        // dsd512
        Ciff5Coeffs {
            g1: 2.6753e-5,
            g2: 1.8678e-4,
            a: [1.167550, 0.882446, 0.571927, 0.330361, 0.211115],
            leak,
        }
    } else if ratio >= 192.0 {
        // dsd256
        Ciff5Coeffs {
            g1: 1.0701e-4,
            g2: 7.4710e-4,
            a: [1.167598, 0.882338, 0.571526, 0.329978, 0.210111],
            leak,
        }
    } else if ratio >= 96.0 {
        // dsd128
        Ciff5Coeffs {
            g1: 4.2805e-4,
            g2: 2.9883e-3,
            a: [1.167792, 0.881907, 0.569920, 0.328447, 0.206106],
            leak,
        }
    } else {
        // dsd64
        Ciff5Coeffs {
            g1: 1.7121e-3,
            g2: 1.1952e-2,
            a: [1.168565, 0.880190, 0.563485, 0.322320, 0.190215],
            leak,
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
    let leak = crate::mash7::dsd_integrator_leak_for_osr(ratio);
    if ratio >= 384.0 {
        // dsd512
        Ciff7Coeffs {
            g1: 1.9437e-5,
            g2: 9.4667e-5,
            g3: 2.9441e-4,
            a: [1.388919, 1.223895, 1.003589, 0.595969, 0.380464, 0.162117, 0.072051],
            leak,
        }
    } else if ratio >= 192.0 {
        // dsd256
        Ciff7Coeffs {
            g1: 7.7748e-5,
            g2: 3.7867e-4,
            g3: 1.1776e-3,
            a: [1.389009, 1.223628, 1.002543, 0.594685, 0.378470, 0.161060, 0.070423],
            leak,
        }
    } else if ratio >= 96.0 {
        // dsd128
        Ciff7Coeffs {
            g1: 3.1099e-4,
            g2: 1.5146e-3,
            g3: 4.7103e-3,
            a: [1.389371, 1.222558, 0.998359, 0.589548, 0.370519, 0.156853, 0.064007],
            leak,
        }
    } else {
        // dsd64
        Ciff7Coeffs {
            g1: 1.2439e-3,
            g2: 6.0581e-3,
            g3: 1.8839e-2,
            a: [1.390815, 1.218295, 0.981571, 0.568986, 0.339084, 0.140386, 0.039812],
            leak,
        }
    }
}

/// CIFF-5 NTF and terminal cost of the EC-5 Ultra modulator (`order = 55`, H_inf = 1.86).
/// Has its notches in the audio band (10.9 kHz / 18.3 kHz) and a strong NTF, which stays stable
/// because the trellis ranks its paths with [`TerminalCost`].
/// Poles, notches and terminal cost were optimised together on the measured noise of the output bits with music,
/// tones and overloads.
pub fn get_asdm5ec_super512_params_for_osr(ratio: f64) -> (Ciff5Coeffs, TerminalCost<5>) {
    let leak = crate::mash7::dsd_integrator_leak_for_osr(ratio);
    if ratio >= 384.0 {
        // dsd512
        let p = Ciff5Coeffs {
            g1: 2.314086e-5,
            g2: 1.727497e-4,
            a: [1.476273, 1.143898, 1.443468, 0.556438, 1.535153],
            leak,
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
            leak,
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
            leak,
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
            leak,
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

/// CIFF-7 NTF and terminal cost of the EC-7 Ultra modulator (`order = 75`, H_inf = 1.85).
/// Same approach as [`get_asdm5ec_super512_params_for_osr`], with the three notches
/// in the audio band.
pub fn get_asdm7ec_super512_params_for_osr(ratio: f64) -> (Ciff7Coeffs, TerminalCost<7>) {
    let leak = crate::mash7::dsd_integrator_leak_for_osr(ratio);
    if ratio >= 384.0 {
        // dsd512
        let p = Ciff7Coeffs {
            g1: 1.560771e-5,
            g2: 8.514199e-5,
            g3: 2.754698e-4,
            a: [1.698021, 1.932226, 2.359742, 1.691829, 1.757485, 0.840828, 1.186154],
            leak,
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
            leak,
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
            leak,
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
            leak,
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

/// Build a Philips DSDIFF 1.5 (`.dff`) header (big-endian, stereo, byte-interleaved MSB-first).
/// Used for DLNA renderers such as Aurender / MPD that prefer DFF over 4096-byte planar DSF.
pub fn build_dff_header(dsd_rate: u32, data_bytes: u64) -> Vec<u8> {
    let channels: u16 = 2;
    let mut prop_body = Vec::with_capacity(80);
    prop_body.extend_from_slice(b"SND ");

    // FS chunk (16 bytes)
    prop_body.extend_from_slice(b"FS  ");
    prop_body.extend_from_slice(&4u64.to_be_bytes());
    prop_body.extend_from_slice(&dsd_rate.to_be_bytes());

    // CHNL chunk (stereo SLFT + SRGT)
    prop_body.extend_from_slice(b"CHNL");
    prop_body.extend_from_slice(&(2u64 + (channels as u64) * 4).to_be_bytes());
    prop_body.extend_from_slice(&channels.to_be_bytes());
    prop_body.extend_from_slice(b"SLFT");
    prop_body.extend_from_slice(b"SRGT");

    // CMPR chunk: ckDataSize = 4 ("DSD ") + 1 (len=14) + 14 ("not compressed") = 19 bytes,
    // followed by 1 IFF even-alignment pad byte (not counted in ckDataSize per DSDIFF 1.5).
    prop_body.extend_from_slice(b"CMPR");
    prop_body.extend_from_slice(&19u64.to_be_bytes());
    prop_body.extend_from_slice(b"DSD ");
    prop_body.push(14u8);
    prop_body.extend_from_slice(b"not compressed");
    prop_body.push(0u8);

    let header_len = 16u64 + 16 + 12 + prop_body.len() as u64 + 12;
    let frm8_size = (header_len - 12).saturating_add(data_bytes);

    let mut h = Vec::with_capacity(header_len as usize);
    h.extend_from_slice(b"FRM8");
    h.extend_from_slice(&frm8_size.to_be_bytes());
    h.extend_from_slice(b"DSD ");

    h.extend_from_slice(b"FVER");
    h.extend_from_slice(&4u64.to_be_bytes());
    h.extend_from_slice(&0x0105_0000u32.to_be_bytes());

    h.extend_from_slice(b"PROP");
    h.extend_from_slice(&(prop_body.len() as u64).to_be_bytes());
    h.extend_from_slice(&prop_body);

    h.extend_from_slice(b"DSD ");
    h.extend_from_slice(&data_bytes.to_be_bytes());
    h
}

/// Convert stereo 4096-byte-per-channel planar LSB-first DSF blocks (`N * 8192` bytes)
/// into byte-interleaved MSB-first DSDIFF (`.dff`) payload bytes (`L0, R0, L1, R1, ...`).
pub fn dsf_blocks_to_dff(dsf_blocks: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(dsf_blocks.len());
    for block in dsf_blocks.chunks_exact(8192) {
        let (left, right) = block.split_at(4096);
        for i in 0..4096 {
            out.push(left[i].reverse_bits());
            out.push(right[i].reverse_bits());
        }
    }
    out
}

/// Generate a gentle low-volume (-20 dBFS, 440 Hz) stereo DSD test tone wrapped as either
/// Sony DSF (`.dsf`, LSB-first 4096B planar) or Philips DSDIFF 1.5 (`.dff`, MSB-first interleaved).
/// Includes 400 ms leading silence + 50 ms cosine fade-in/out so hardware DACs unmute cleanly.
pub fn generate_dsd_test_tone_stream(dsd_rate: u32, as_dff: bool, duration_secs: f64) -> Vec<u8> {
    let rate = dsd_rate.max(2_822_400);
    let secs = duration_secs.clamp(0.5, 5.0);
    let lead_secs = 0.4;
    let total_secs = lead_secs + secs;
    let samples_per_block = 32_768usize;
    let num_blocks = ((total_secs * rate as f64) / samples_per_block as f64).ceil().max(1.0) as usize;
    let total_samples = num_blocks * samples_per_block;
    let lead_samples = (lead_secs * rate as f64) as usize;
    let fade_samples = (0.05 * rate as f64) as usize;
    let amp = 0.05_f64;
    let omega = std::f64::consts::TAU * 440.0 / (rate as f64);

    let mut s1 = 0.0_f64;
    let mut s2 = 0.0_f64;
    let mut y = 0.0_f64;
    let mut dsf_data = vec![0u8; num_blocks * 8192];

    for b in 0..num_blocks {
        let base_sample = b * samples_per_block;
        let blk_off = b * 8192;
        for byte_i in 0..4096 {
            let mut lsb_byte = 0u8;
            let s_base = base_sample + byte_i * 8;
            for bit in 0..8 {
                let idx = s_base + bit;
                let x = if idx < lead_samples {
                    0.0
                } else {
                    let t_idx = idx - lead_samples;
                    let active_len = total_samples.saturating_sub(lead_samples);
                    let env = if t_idx < fade_samples {
                        0.5 * (1.0 - (std::f64::consts::PI * t_idx as f64 / fade_samples as f64).cos())
                    } else if t_idx + fade_samples > active_len {
                        let rem = active_len.saturating_sub(t_idx);
                        0.5 * (1.0 - (std::f64::consts::PI * rem as f64 / fade_samples as f64).cos())
                    } else {
                        1.0
                    };
                    amp * env * (omega * t_idx as f64).sin()
                };
                s1 += x - y;
                s2 += s1 - y;
                if s2 >= 0.0 {
                    y = 1.0;
                    lsb_byte |= 1u8 << bit;
                } else {
                    y = -1.0;
                }
            }
            dsf_data[blk_off + byte_i] = lsb_byte;
            dsf_data[blk_off + 4096 + byte_i] = lsb_byte;
        }
    }

    if as_dff {
        let dff_payload = dsf_blocks_to_dff(&dsf_data);
        let mut out = build_dff_header(rate, dff_payload.len() as u64);
        out.extend_from_slice(&dff_payload);
        out
    } else {
        let total_bytes = 92 + dsf_data.len() as u64;
        let mut out = build_dsf_header(total_bytes, rate, total_samples as u64, 4096);
        out.extend_from_slice(&dsf_data);
        out
    }
}

pub const EC_BEAM_WIDTH: usize = 4;
pub const EC_MAX_BEAM: usize = 8;
pub const EC_TRACEBACK: u32 = 63;

/// Closed-loop Analog 1-Bit DAC Switch Asymmetry (ISI) Transition-Density Servo parameters.
/// Holds local transition density constant across waveform amplitude so physical 1-bit DAC
/// rise/fall edge-charge asymmetry cannot rectify 2nd/3rd harmonics into the audio band.
pub(crate) const ISI_TARGET_TR_SDM: f64 = 0.615;
pub(crate) const ISI_TARGET_TR_TRELLIS: f64 = 0.535;
pub(crate) const ISI_K_GAIN_SDM: f64 = 0.022;
pub(crate) const ISI_MAX_H_SDM: f64 = 0.14;
pub(crate) const ISI_MAX_H_TRELLIS: f64 = 0.13;
pub(crate) const ISI_TRELLIS_WEIGHT: f64 = 0.82;

#[inline(always)]
pub(crate) fn isi_trellis_k_for_osr(osr: f64) -> f64 {
    if osr < 96.0 {
        0.024
    } else if osr < 192.0 {
        0.020
    } else {
        0.016
    }
}

/// Integrator level that a stable trellis modulator does not reach.
const TRELLIS_STATE_LIMIT: f64 = 4.0;

/// Terminal cost of the Ultra modulators (`order = 55 / 75`), one row per direction: `N` weights for the
/// updated integrators, the weight of the integrator input and the free range.
///
/// The accumulated error of a path says nothing about where its integrators are heading. Each candidate is
/// therefore ranked by its error plus `sum(max(|row . state| - free, 0)^2)`. The rows are the two directions
/// that dominate the energy the loop still has to work off. The cost is zero in normal operation, so it
/// does not colour the noise, and paths on their way to an overload lose early. That is what allows
/// a strong noise shaper with only four paths.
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
    fn init_beam() -> [Self; EC_MAX_BEAM] {
        let dummy = Self {
            s1: 0.0, s2: 0.0, s3: 0.0, s4: 0.0, s5: 0.0, y: 0.0,
            cost: 1e30,
            bits: 0xAAAA_AAAA_AAAA_AAAA,
        };
        let mut beam = [dummy; EC_MAX_BEAM];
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
    fn init_beam() -> [Self; EC_MAX_BEAM] {
        let dummy = Self {
            s1: 0.0, s2: 0.0, s3: 0.0, s4: 0.0, s5: 0.0, s6: 0.0, s7: 0.0, y: 0.0,
            cost: 1e30,
            bits: 0xAAAA_AAAA_AAAA_AAAA,
        };
        let mut beam = [dummy; EC_MAX_BEAM];
        beam[0].cost = 0.0;
        beam
    }
}

pub struct DsdModulator {
    pub order: u8, // 5, 7, 55 (ASDM5EC-super), 72 (MASH-7), 73 (CASCADE-7), 75 (ASDM7EC-super)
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

    // Stateful M-algorithm Trellis beams of the Ultra modulators (M=8 at DSD64/128, M=4 at DSD256/512)
    beam5_l: [TrellisPath5; EC_MAX_BEAM],
    beam5_r: [TrellisPath5; EC_MAX_BEAM],
    beam7_l: [TrellisPath7; EC_MAX_BEAM],
    beam7_r: [TrellisPath7; EC_MAX_BEAM],

    // Stateful pipelined two-stage MASH-7 modulators (order = 72)
    mash7_l: Option<Mash7Modulator>,
    mash7_r: Option<Mash7Modulator>,

    // Stateful 7th-order cascaded leaky-integrator CASCADE-7 modulators (order = 73)
    cascade7_l: Option<Cascade7Modulator>,
    cascade7_r: Option<Cascade7Modulator>,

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
    if ax <= 0.72 {
        x
    } else {
        // C1-continuous adaptive MSA soft-knee above -2.85 dBFS PCM (+3.15 dB SACD):
        // 100% bit-transparent up to -3.0 dBFS (0.708), smoothly bounding 0 dBFS+ peaks within <= 0.78.
        let d = ax - 0.72;
        let out = 0.72 + (0.06 * d) / (0.06 + d);
        out.copysign(x)
    }
}

#[inline(always)]
fn load_hermite_forward_diffs_impl<const SOFT_KNEE: bool>(pcm: &[f64], in_len: usize, cur_idx: usize, inv_w: f64, scale: f64) -> (f64, f64, f64, f64) {
    let sample = |idx: usize| {
        let v = pcm[idx];
        if SOFT_KNEE { soft_knee_dsd_msa(v) } else { v }
    };
    let p1 = if cur_idx < in_len { sample(cur_idx) } else { 0.0 };
    let p2 = if cur_idx + 1 < in_len { sample(cur_idx + 1) } else { 0.0 };
    let p0 = if cur_idx > 0 && cur_idx - 1 < in_len { sample(cur_idx - 1) } else { p1 };
    let p3 = if cur_idx + 2 < in_len { sample(cur_idx + 2) } else { p2 };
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

#[inline(always)]
fn load_hermite_forward_diffs(pcm: &[f64], in_len: usize, cur_idx: usize, inv_w: f64, scale: f64) -> (f64, f64, f64, f64) {
    load_hermite_forward_diffs_impl::<true>(pcm, in_len, cur_idx, inv_w, scale)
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

thread_local! {
    static S1B_SCRATCH: std::cell::RefCell<(Vec<f64>, Vec<f64>)> =
        const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
}

fn upsample_stage1b_4x_into<'a>(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    total_bytes: usize,
    w_period: usize,
    buf_a: &'a mut Vec<f64>,
    buf_b: &'a mut Vec<f64>,
) -> Option<(&'a [f64], usize, usize)> {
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
    // 47-tap Kaiser halfband (beta = 11.5, >120 dB image rejection) needs 28-sample edge margin
    let hb_margin = if hb_stages > 0 { 28usize } else { 0usize };
    let end_bit = start_bit + total_bytes * 8;
    let s1b_min = (start_bit / w_sub).saturating_sub(1 + hb_margin);
    let s1b_max = (end_bit / w_sub) + 3 + hb_margin;
    let n_start = s1b_min >> 2;
    let n_end = ((s1b_max >> 2) + 1).max(n_start + 1);
    let count_in = n_end - n_start;
    buf_a.clear();
    buf_a.resize(count_in * 4, 0.0);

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
        eval_edge_sample(n, &mut buf_a[d..d + 4]);
    }

    if int_limit > int_begin {
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            unsafe {
                upsample_stage1b_4x_interior_avx2(pcm, int_begin, int_limit, (int_begin - n_start) * 4, buf_a);
            }
        } else {
            for n in int_begin..int_limit {
                let d = (n - n_start) * 4;
                eval_edge_sample(n, &mut buf_a[d..d + 4]);
            }
        }
        #[cfg(target_arch = "aarch64")]
        unsafe {
            upsample_stage1b_4x_interior_neon(pcm, int_begin, int_limit, (int_begin - n_start) * 4, buf_a);
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        for n in int_begin..int_limit {
            let d = (n - n_start) * 4;
            eval_edge_sample(n, &mut buf_a[d..d + 4]);
        }
    }

    for n in int_limit..n_end {
        let d = (n - n_start) * 4;
        eval_edge_sample(n, &mut buf_a[d..d + 4]);
    }

    let sb_out = start_bit - n_start * w_period;
    match hb_stages {
        0 => Some((buf_a.as_slice(), sb_out, w_sub)),
        1 => {
            crate::fir::upsample_halfband_2x_mono_into(buf_a, 47, buf_b);
            Some((buf_b.as_slice(), sb_out, w_sub >> 1))
        }
        _ => {
            crate::fir::upsample_halfband_2x_mono_into(buf_a, 47, buf_b);
            crate::fir::upsample_halfband_2x_mono_into(buf_b, 47, buf_a);
            Some((buf_a.as_slice(), sb_out, w_sub >> 2))
        }
    }
}

/// Zero-allocation Stage-1B 4x + 47-tap halfband upsampler using thread-local ping-pong scratch buffers.
#[inline]
fn with_stage1b_4x<R>(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    total_bytes: usize,
    w_period: usize,
    f: impl FnOnce(&[f64], usize, usize, usize) -> R,
) -> R {
    S1B_SCRATCH.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            let (ref mut buf_a, ref mut buf_b) = *guard;
            if let Some((slice, sb, wp)) =
                upsample_stage1b_4x_into(pcm, in_len, start_bit, total_bytes, w_period, buf_a, buf_b)
            {
                return f(slice, slice.len(), sb, wp);
            }
        } else if let Some((vec_out, sb, wp)) =
            upsample_stage1b_4x_slice(pcm, in_len, start_bit, total_bytes, w_period)
        {
            return f(&vec_out, vec_out.len(), sb, wp);
        }
        f(pcm, in_len, start_bit, w_period)
    })
}

/// Stage-1B 4x polyphase FIR upsampler (`352.8 kHz -> 1.4112 MHz` or `176.4 kHz -> 705.6 kHz`)
/// followed by up to two 47-tap Kaiser halfband stages (>120 dB image suppression).
pub fn upsample_stage1b_4x_slice(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    total_bytes: usize,
    w_period: usize,
) -> Option<(Vec<f64>, usize, usize)> {
    let mut buf_a = Vec::new();
    let mut buf_b = Vec::new();
    let (s_ptr, len, sb, wp) = {
        let (s, sb, wp) = upsample_stage1b_4x_into(
            pcm, in_len, start_bit, total_bytes, w_period, &mut buf_a, &mut buf_b,
        )?;
        (s.as_ptr(), s.len(), sb, wp)
    };
    let in_b = std::ptr::eq(s_ptr, buf_b.as_ptr());
    let mut out = if in_b { buf_b } else { buf_a };
    out.truncate(len);
    Some((out, sb, wp))
}

#[inline(always)]
fn dsd_osr_dither_scale(osr: f64, is_trellis: bool) -> f64 {
    if is_trellis {
        if osr >= 384.0 {
            0.08
        } else if osr >= 192.0 {
            0.15
        } else if osr >= 96.0 {
            0.30
        } else {
            0.50
        }
    } else if osr >= 384.0 {
        0.25
    } else if osr >= 192.0 {
        0.40
    } else if osr >= 96.0 {
        0.65
    } else {
        1.00
    }
}

/// 2nd-order high-pass `(1 - z^-1)^2` Irwin-Hall Gaussian dither scaled by `d_scale`.
#[inline(always)]
fn next_reg_hp_gauss(
    rng: &mut Xoshiro256PlusPlus,
    prev1: &mut f64,
    prev2: &mut f64,
    d_scale: f64,
) -> f64 {
    let x = rng.next_u64();
    let sum = (x as i16 as i32)
        + ((x >> 16) as i16 as i32)
        + ((x >> 32) as i16 as i32)
        + ((x >> 48) as i16 as i32);
    let g = (sum as f64) * DSD_GAUSS_CLT_SCALE;
    let hp2 = (g - 2.0 * *prev1 + *prev2) * (0.4082482904638631 * d_scale);
    *prev2 = *prev1;
    *prev1 = g;
    hp2
}

#[allow(clippy::too_many_arguments)]
fn modulate_channel5(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    num_blocks: usize,
    inv_ratio: f64,
    osr: f64,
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
    let leak = p.leak;
    let scale = CIFFR_5_SCALE;
    let clamp = CIFFR_5_CLAMP;
    let d_scale = dsd_osr_dither_scale(osr, false);

    let mut s1 = st.s1; let mut s2 = st.s2; let mut s3 = st.s3; let mut s4 = st.s4; let mut s5 = st.s5; let mut y = st.y;
    let mut h_isi = ditherer.isi_h;
    let total_bytes = num_blocks * DSD_BLOCK_SIZE;

    if gf.is_none() && w_period > 0 {
        with_stage1b_4x(pcm, in_len, start_bit, total_bytes, w_period, |pcm, in_len, start_bit, w_period| {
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
            let mut prev_gauss2 = ditherer.prev_gauss2;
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

                    s1 = s1 * leak + c1 * (u - y);
                    s2 = s2 * leak + c2 * s1 - g1 * s3;
                    s3 = s3 * leak + c3 * s2;
                    s4 = s4 * leak + c4 * s3 - g2 * s5;
                    s5 = s5 * leak + c5 * s4;

                    let dither = if use_fast_gauss {
                        next_reg_hp_gauss(&mut rng, &mut prev_gauss, &mut prev_gauss2, d_scale)
                    } else if use_no_dither {
                        0.0
                    } else {
                        ditherer.next_dither(dither_type) * d_scale
                    };
                    let sigma = u + a1 * s1 + a2 * s2 + a3 * s3 + a4 * s4 + a5 * s5 + dither;
                    let prev_y = y;
                    let is_pos = (sigma + h_isi * prev_y) >= 0.0;
                    y = if is_pos { 1.0 } else { -1.0 };
                    let flip = if y != prev_y { 1.0 } else { 0.0 };
                    h_isi = (h_isi + ISI_K_GAIN_SDM * (flip - ISI_TARGET_TR_SDM)).clamp(-ISI_MAX_H_SDM, ISI_MAX_H_SDM);
                    // Sony DSF Spec v1.01 (bits_per_sample = 1): LSB-first (bit 0 = earliest sample)
                    byte_val |= (is_pos as u8) << bit;
                }
                if s1.abs() > clamp || s5.abs() > clamp || !s5.is_finite() {
                    s1 = s1.clamp(-clamp, clamp);
                    s2 = s2.clamp(-clamp, clamp);
                    s3 = s3.clamp(-clamp, clamp);
                    s4 = s4.clamp(-clamp, clamp);
                    s5 = s5.clamp(-clamp, clamp);
                    h_isi = 0.0;
                }
                ch_out[byte_idx] = byte_val;
            }

            if use_fast_gauss {
                ditherer.rng = rng;
                ditherer.prev_gauss = prev_gauss;
                ditherer.prev_gauss2 = prev_gauss2;
            }
        });
        ditherer.isi_h = h_isi;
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
            s1 = (s1 * leak + c1 * (u - y)).clamp(-clamp, clamp);
            s2 = (s2 * leak + c2 * s1 - g1 * s3).clamp(-clamp, clamp);
            s3 = (s3 * leak + c3 * s2).clamp(-clamp, clamp);
            s4 = (s4 * leak + c4 * s3 - g2 * s5).clamp(-clamp, clamp);
            s5 = (s5 * leak + c5 * s4).clamp(-clamp, clamp);

            let dither = ditherer.next_dither(dither_type) * d_scale;
            let sigma = u + a1 * s1 + a2 * s2 + a3 * s3 + a4 * s4 + a5 * s5 + dither;
            let prev_y = y;
            let is_pos = (sigma + h_isi * prev_y) >= 0.0;
            y = if is_pos { 1.0 } else { -1.0 };
            let flip = if y != prev_y { 1.0 } else { 0.0 };
            h_isi = (h_isi + ISI_K_GAIN_SDM * (flip - ISI_TARGET_TR_SDM)).clamp(-ISI_MAX_H_SDM, ISI_MAX_H_SDM);
            // Sony DSF Spec v1.01 (bits_per_sample = 1): LSB-first (bit 0 = earliest sample)
            byte_val |= (is_pos as u8) << bit;
        }
        ch_out[byte_idx] = byte_val;
    }

    ditherer.isi_h = h_isi;
    st.s1 = s1; st.s2 = s2; st.s3 = s3; st.s4 = s4; st.s5 = s5; st.y = y;
}

#[allow(clippy::too_many_arguments)]
fn modulate_channel7(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    num_blocks: usize,
    inv_ratio: f64,
    osr: f64,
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
    let leak = p.leak;
    let scale = CIFFR_7_SCALE;
    let clamp = CIFFR_7_CLAMP;
    let d_scale = dsd_osr_dither_scale(osr, false);

    let mut s1 = st.s1; let mut s2 = st.s2; let mut s3 = st.s3; let mut s4 = st.s4;
    let mut s5 = st.s5; let mut s6 = st.s6; let mut s7 = st.s7; let mut y = st.y;
    let mut h_isi = ditherer.isi_h;
    let total_bytes = num_blocks * DSD_BLOCK_SIZE;

    if gf.is_none() && w_period > 0 {
        with_stage1b_4x(pcm, in_len, start_bit, total_bytes, w_period, |pcm, in_len, start_bit, w_period| {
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
            let mut prev_gauss2 = ditherer.prev_gauss2;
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

                    s1 = s1 * leak + c1 * (u - y);
                    s2 = s2 * leak + c2 * s1 - g1 * s3;
                    s3 = s3 * leak + c3 * s2;
                    s4 = s4 * leak + c4 * s3 - g2 * s5;
                    s5 = s5 * leak + c5 * s4;
                    s6 = s6 * leak + c6 * s5 - g3 * s7;
                    s7 = s7 * leak + c7 * s6;

                    let dither = if use_fast_gauss {
                        next_reg_hp_gauss(&mut rng, &mut prev_gauss, &mut prev_gauss2, d_scale)
                    } else if use_no_dither {
                        0.0
                    } else {
                        ditherer.next_dither(dither_type) * d_scale
                    };
                    let sigma = u + a1 * s1 + a2 * s2 + a3 * s3 + a4 * s4 + a5 * s5 + a6 * s6 + a7 * s7 + dither;
                    let prev_y = y;
                    let is_pos = (sigma + h_isi * prev_y) >= 0.0;
                    y = if is_pos { 1.0 } else { -1.0 };
                    let flip = if y != prev_y { 1.0 } else { 0.0 };
                    h_isi = (h_isi + ISI_K_GAIN_SDM * (flip - ISI_TARGET_TR_SDM)).clamp(-ISI_MAX_H_SDM, ISI_MAX_H_SDM);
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
                    h_isi = 0.0;
                }
                ch_out[byte_idx] = byte_val;
            }

            if use_fast_gauss {
                ditherer.rng = rng;
                ditherer.prev_gauss = prev_gauss;
                ditherer.prev_gauss2 = prev_gauss2;
            }
        });
        ditherer.isi_h = h_isi;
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
            s1 = (s1 * leak + c1 * (u - y)).clamp(-clamp, clamp);
            s2 = (s2 * leak + c2 * s1 - g1 * s3).clamp(-clamp, clamp);
            s3 = (s3 * leak + c3 * s2).clamp(-clamp, clamp);
            s4 = (s4 * leak + c4 * s3 - g2 * s5).clamp(-clamp, clamp);
            s5 = (s5 * leak + c5 * s4).clamp(-clamp, clamp);
            s6 = (s6 * leak + c6 * s5 - g3 * s7).clamp(-clamp, clamp);
            s7 = (s7 * leak + c7 * s6).clamp(-clamp, clamp);

            let dither = ditherer.next_dither(dither_type) * d_scale;
            let sigma = u + a1 * s1 + a2 * s2 + a3 * s3 + a4 * s4 + a5 * s5 + a6 * s6 + a7 * s7 + dither;
            let prev_y = y;
            let is_pos = (sigma + h_isi * prev_y) >= 0.0;
            y = if is_pos { 1.0 } else { -1.0 };
            let flip = if y != prev_y { 1.0 } else { 0.0 };
            h_isi = (h_isi + ISI_K_GAIN_SDM * (flip - ISI_TARGET_TR_SDM)).clamp(-ISI_MAX_H_SDM, ISI_MAX_H_SDM);
            // Sony DSF Spec v1.01 (bits_per_sample = 1): LSB-first (bit 0 = earliest sample)
            byte_val |= (is_pos as u8) << bit;
        }
        ch_out[byte_idx] = byte_val;
    }

    ditherer.isi_h = h_isi;
    st.s1 = s1; st.s2 = s2; st.s3 = s3; st.s4 = s4;
    st.s5 = s5; st.s6 = s6; st.s7 = s7; st.y = y;
}

impl DsdModulator {
    pub fn new(order: u8, phase_name: &str, dither: DitherType, gf: Option<FirFilter>) -> Self {
        let poly_phases = gf.as_ref().and_then(|f| f.poly_phases.clone().or_else(|| crate::fir::build_fir_phases(f)));
        let canonical = Self::canonical_order(order);
        Self {
            order: canonical,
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
            mash7_l: if canonical == 72 { Some(Mash7Modulator::with_seed(MASH7_DEFAULT_SEED_L)) } else { None },
            mash7_r: if canonical == 72 { Some(Mash7Modulator::with_seed(MASH7_DEFAULT_SEED_R)) } else { None },
            cascade7_l: if canonical == 73 { Some(Cascade7Modulator::with_seeds(CASCADE7_DEFAULT_SEED_L)) } else { None },
            cascade7_r: if canonical == 73 { Some(Cascade7Modulator::with_seeds(CASCADE7_DEFAULT_SEED_R)) } else { None },
            scratch_left_out: Vec::new(),
            scratch_right_out: Vec::new(),
            worker: None,
        }
    }

    fn canonical_order(order: u8) -> u8 {
        match order {
            7 => 7,
            55 => 55, // ASDM5EC-super 512+fs (5th-order M=4/L=32 Trellis ranked with TerminalCost)
            72 => 72, // MASH-7 (7+7 two-stage pipelined CIFF-7 + 63-tap Gaussian FIR + dual-band M=4/L=32 Trellis)
            73 => 73, // CASCADE-7 (7-stage cascaded leaky-integrator ΔΣ + -1/448 leak + adaptive XOR-shift dither)
            75 => 75, // ASDM7EC-super 512+fs (7th-order M=4/L=32 Trellis ranked with TerminalCost)
            50 => 55, // Retired ASDM5EC: about 4 dB more audio-band noise than ASDM5EC-super
            70 => 75, // Retired ASDM7EC: about 4 dB more audio-band noise than ASDM7EC-super
            78 => 75, // Retired ASDM7EC-ul: two paths could not keep its noise shaping stable
            79 => 75, // Retired Trellis7-M8: twice the CPU load of ASDM7EC-super with no lower audio-band noise
            _ => 5,
        }
    }

    /// Continue with another modulator; the integrators of one order mean nothing to another.
    pub fn switch_order(&mut self, order: u8) {
        let order = Self::canonical_order(order);
        if order != self.order {
            self.order = order;
            if order == 72 && (self.mash7_l.is_none() || self.mash7_r.is_none()) {
                let mut ml = Mash7Modulator::with_seed(MASH7_DEFAULT_SEED_L);
                let mut mr = Mash7Modulator::with_seed(MASH7_DEFAULT_SEED_R);
                if let Some(r) = self.dsd_rate {
                    ml.set_dsd_rate(r);
                    mr.set_dsd_rate(r);
                }
                self.mash7_l = Some(ml);
                self.mash7_r = Some(mr);
            }
            if order == 73 && (self.cascade7_l.is_none() || self.cascade7_r.is_none()) {
                let mut cl = Cascade7Modulator::with_seeds(CASCADE7_DEFAULT_SEED_L);
                let mut cr = Cascade7Modulator::with_seeds(CASCADE7_DEFAULT_SEED_R);
                if let Some(r) = self.dsd_rate {
                    cl.set_dsd_rate(r);
                    cr.set_dsd_rate(r);
                }
                self.cascade7_l = Some(cl);
                self.cascade7_r = Some(cr);
            }
            self.reset_integrators();
        }
    }

    /// Explicitly set the target DSD sample rate so resonator notch coefficients match the true OSR
    /// even when the PCM input has already been pre-upsampled (e.g. 352.8 kHz / 384 kHz Stage 1).
    pub fn set_dsd_rate(&mut self, dsd_rate: u32) {
        self.dsd_rate = Some(dsd_rate);
        if let Some(m) = self.mash7_l.as_mut() {
            m.set_dsd_rate(dsd_rate);
        }
        if let Some(m) = self.mash7_r.as_mut() {
            m.set_dsd_rate(dsd_rate);
        }
        if let Some(c) = self.cascade7_l.as_mut() {
            c.set_dsd_rate(dsd_rate);
        }
        if let Some(c) = self.cascade7_r.as_mut() {
            c.set_dsd_rate(dsd_rate);
        }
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
        self.dsd_ditherer.left.isi_h = 0.0;
        self.dsd_ditherer.right.isi_h = 0.0;
        self.beam5_l = TrellisPath5::init_beam();
        self.beam5_r = TrellisPath5::init_beam();
        self.beam7_l = TrellisPath7::init_beam();
        self.beam7_r = TrellisPath7::init_beam();
        if let Some(m) = self.mash7_l.as_mut() {
            m.reset();
        }
        if let Some(m) = self.mash7_r.as_mut() {
            m.reset();
        }
        if let Some(c) = self.cascade7_l.as_mut() {
            c.reset();
        }
        if let Some(c) = self.cascade7_r.as_mut() {
            c.reset();
        }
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
            55 => self.run_blocks5_ec(left, right, in_len, start_bit, num_blocks, inv_ratio, out),
            72 => self.run_blocks_mash7(left, right, in_len, start_bit, num_blocks, inv_ratio, out),
            73 => self.run_blocks_cascade7(left, right, in_len, start_bit, num_blocks, inv_ratio, out),
            75 => self.run_blocks7_ec(left, right, in_len, start_bit, num_blocks, inv_ratio, out),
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
                            left, in_len, start_bit, num_blocks, inv_ratio, osr, p,
                            dither_type, dither_l, gf, poly_phases, phase_name,
                            w_period, &mut st_l, left_out,
                        );
                    },
                    || {
                        modulate_channel5(
                            right, in_len, start_bit, num_blocks, inv_ratio, osr, p,
                            dither_type, dither_r, gf, poly_phases, phase_name,
                            w_period, &mut st_r, right_out,
                        );
                    },
                );
            }
        } else {
            modulate_channel5(
                left, in_len, start_bit, num_blocks, inv_ratio, osr, p,
                dither_type, dither_l, gf, poly_phases, phase_name,
                w_period, &mut st_l, left_out,
            );
            modulate_channel5(
                right, in_len, start_bit, num_blocks, inv_ratio, osr, p,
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
                            left, in_len, start_bit, num_blocks, inv_ratio, osr, p,
                            dither_type, dither_l, gf, poly_phases, phase_name,
                            w_period, &mut st_l, left_out,
                        );
                    },
                    || {
                        modulate_channel7(
                            right, in_len, start_bit, num_blocks, inv_ratio, osr, p,
                            dither_type, dither_r, gf, poly_phases, phase_name,
                            w_period, &mut st_r, right_out,
                        );
                    },
                );
            }
        } else {
            modulate_channel7(
                left, in_len, start_bit, num_blocks, inv_ratio, osr, p,
                dither_type, dither_l, gf, poly_phases, phase_name,
                w_period, &mut st_l, left_out,
            );
            modulate_channel7(
                right, in_len, start_bit, num_blocks, inv_ratio, osr, p,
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
        let (p, terminal) = get_asdm5ec_super512_params_for_osr(osr);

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
                            left, in_len, start_bit, num_blocks, inv_ratio, osr, p, &terminal,
                            dither_type, dither_l, gf, poly_phases, phase_name,
                            w_period, &mut beam_l, left_out,
                        );
                    },
                    || {
                        modulate_channel5_ec(
                            right, in_len, start_bit, num_blocks, inv_ratio, osr, p, &terminal,
                            dither_type, dither_r, gf, poly_phases, phase_name,
                            w_period, &mut beam_r, right_out,
                        );
                    },
                );
            }
        } else {
            modulate_channel5_ec(
                left, in_len, start_bit, num_blocks, inv_ratio, osr, p, &terminal,
                dither_type, dither_l, gf, poly_phases, phase_name,
                w_period, &mut beam_l, left_out,
            );
            modulate_channel5_ec(
                right, in_len, start_bit, num_blocks, inv_ratio, osr, p, &terminal,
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
        let (p, terminal) = get_asdm7ec_super512_params_for_osr(osr);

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
                            left, in_len, start_bit, num_blocks, inv_ratio, osr, p, &terminal,
                            dither_type, dither_l, gf, poly_phases, phase_name,
                            w_period, &mut beam_l, left_out,
                        );
                    },
                    || {
                        modulate_channel7_ec(
                            right, in_len, start_bit, num_blocks, inv_ratio, osr, p, &terminal,
                            dither_type, dither_r, gf, poly_phases, phase_name,
                            w_period, &mut beam_r, right_out,
                        );
                    },
                );
            }
        } else {
            modulate_channel7_ec(
                left, in_len, start_bit, num_blocks, inv_ratio, osr, p, &terminal,
                dither_type, dither_l, gf, poly_phases, phase_name,
                w_period, &mut beam_l, left_out,
            );
            modulate_channel7_ec(
                right, in_len, start_bit, num_blocks, inv_ratio, osr, p, &terminal,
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

    fn run_blocks_mash7(
        &mut self,
        left: &[f64],
        right: &[f64],
        in_len: usize,
        start_bit: usize,
        num_blocks: usize,
        inv_ratio: f64,
        out: &mut [u8],
    ) {
        let ratio = 1.0 / inv_ratio;
        let is_exact_frac = (ratio - ratio.round()).abs() < 1e-9;
        let w_period = if is_exact_frac && ratio >= 1.0 && ratio <= 1024.0 { ratio.round() as usize } else { 0 };

        let ch_bytes = num_blocks * DSD_BLOCK_SIZE;
        self.scratch_left_out.resize(ch_bytes, 0);
        self.scratch_right_out.resize(ch_bytes, 0);
        if self.worker.is_none() {
            self.worker = Some(crate::CompanionWorker::new("roo-dsd-worker"));
        }

        let mash_l = self.mash7_l.get_or_insert_with(|| Mash7Modulator::with_seed(MASH7_DEFAULT_SEED_L));
        let mash_r = self.mash7_r.get_or_insert_with(|| Mash7Modulator::with_seed(MASH7_DEFAULT_SEED_R));
        let inferred_rate = self.dsd_rate.unwrap_or_else(|| (44_100.0 * ratio).round() as u32);
        mash_l.set_dsd_rate(inferred_rate);
        mash_r.set_dsd_rate(inferred_rate);

        let gf = self.gf.as_ref();
        let poly_phases = self.poly_phases.as_ref();
        let phase_name = self.phase_name.as_str();
        let left_out = &mut self.scratch_left_out[..ch_bytes];
        let right_out = &mut self.scratch_right_out[..ch_bytes];

        if let Some(ref worker) = self.worker {
            worker.join(
                || {
                    modulate_channel_mash7(
                        left, in_len, start_bit, num_blocks, inv_ratio,
                        gf, poly_phases, phase_name, w_period,
                        mash_l, left_out,
                    );
                },
                || {
                    modulate_channel_mash7(
                        right, in_len, start_bit, num_blocks, inv_ratio,
                        gf, poly_phases, phase_name, w_period,
                        mash_r, right_out,
                    );
                },
            );
        } else {
            modulate_channel_mash7(
                left, in_len, start_bit, num_blocks, inv_ratio,
                gf, poly_phases, phase_name, w_period,
                mash_l, left_out,
            );
            modulate_channel_mash7(
                right, in_len, start_bit, num_blocks, inv_ratio,
                gf, poly_phases, phase_name, w_period,
                mash_r, right_out,
            );
        }

        for b in 0..num_blocks {
            let src_off = b * DSD_BLOCK_SIZE;
            let dst_off = b * 2 * DSD_BLOCK_SIZE;
            out[dst_off..dst_off + DSD_BLOCK_SIZE].copy_from_slice(&left_out[src_off..src_off + DSD_BLOCK_SIZE]);
            out[dst_off + DSD_BLOCK_SIZE..dst_off + 2 * DSD_BLOCK_SIZE].copy_from_slice(&right_out[src_off..src_off + DSD_BLOCK_SIZE]);
        }
    }

    fn run_blocks_cascade7(
        &mut self,
        left: &[f64],
        right: &[f64],
        in_len: usize,
        start_bit: usize,
        num_blocks: usize,
        inv_ratio: f64,
        out: &mut [u8],
    ) {
        let ratio = 1.0 / inv_ratio;
        let is_exact_frac = (ratio - ratio.round()).abs() < 1e-9;
        let w_period = if is_exact_frac && ratio >= 1.0 && ratio <= 1024.0 { ratio.round() as usize } else { 0 };

        let ch_bytes = num_blocks * DSD_BLOCK_SIZE;
        self.scratch_left_out.resize(ch_bytes, 0);
        self.scratch_right_out.resize(ch_bytes, 0);
        if self.worker.is_none() {
            self.worker = Some(crate::CompanionWorker::new("roo-dsd-worker"));
        }

        let cas_l = self.cascade7_l.get_or_insert_with(|| Cascade7Modulator::with_seeds(CASCADE7_DEFAULT_SEED_L));
        let cas_r = self.cascade7_r.get_or_insert_with(|| Cascade7Modulator::with_seeds(CASCADE7_DEFAULT_SEED_R));
        let inferred_rate = self.dsd_rate.unwrap_or_else(|| (44_100.0 * ratio).round() as u32);
        cas_l.set_dsd_rate(inferred_rate);
        cas_r.set_dsd_rate(inferred_rate);

        let gf = self.gf.as_ref();
        let poly_phases = self.poly_phases.as_ref();
        let phase_name = self.phase_name.as_str();
        let left_out = &mut self.scratch_left_out[..ch_bytes];
        let right_out = &mut self.scratch_right_out[..ch_bytes];

        if let Some(ref worker) = self.worker {
            worker.join(
                || {
                    modulate_channel_cascade7(
                        left, in_len, start_bit, num_blocks, inv_ratio,
                        gf, poly_phases, phase_name, w_period,
                        cas_l, left_out,
                    );
                },
                || {
                    modulate_channel_cascade7(
                        right, in_len, start_bit, num_blocks, inv_ratio,
                        gf, poly_phases, phase_name, w_period,
                        cas_r, right_out,
                    );
                },
            );
        } else {
            modulate_channel_cascade7(
                left, in_len, start_bit, num_blocks, inv_ratio,
                gf, poly_phases, phase_name, w_period,
                cas_l, left_out,
            );
            modulate_channel_cascade7(
                right, in_len, start_bit, num_blocks, inv_ratio,
                gf, poly_phases, phase_name, w_period,
                cas_r, right_out,
            );
        }

        for b in 0..num_blocks {
            let src_off = b * DSD_BLOCK_SIZE;
            let dst_off = b * 2 * DSD_BLOCK_SIZE;
            out[dst_off..dst_off + DSD_BLOCK_SIZE].copy_from_slice(&left_out[src_off..src_off + DSD_BLOCK_SIZE]);
            out[dst_off + DSD_BLOCK_SIZE..dst_off + 2 * DSD_BLOCK_SIZE].copy_from_slice(&right_out[src_off..src_off + DSD_BLOCK_SIZE]);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn modulate_channel_cascade7(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    num_blocks: usize,
    inv_ratio: f64,
    gf: Option<&FirFilter>,
    poly_phases: Option<&PolyphaseBank>,
    phase_name: &str,
    w_period: usize,
    cas: &mut Cascade7Modulator,
    ch_out: &mut [u8],
) {
    let total_bytes = num_blocks * DSD_BLOCK_SIZE;
    let total_samples = total_bytes * 8;
    let mut chunk_buf = [0.0f64; CASCADE7_CHUNK_SAMPLES];

    if gf.is_none() && w_period > 0 {
        with_stage1b_4x(pcm, in_len, start_bit, total_bytes, w_period, |pcm, in_len, start_bit, w_period| {
            let inv_w = 1.0 / w_period as f64;
            let mut cur_idx = start_bit / w_period;
            let mut cur_phi = start_bit - cur_idx * w_period;
            let (mut r0, mut r1, mut r2, mut r3) =
                load_hermite_forward_diffs_impl::<false>(pcm, in_len, cur_idx, inv_w, 1.0);
            for _ in 0..cur_phi {
                r0 += r1; r1 += r2; r2 += r3;
            }
            let mut byte_off = 0usize;
            let mut rem = total_samples;
            while rem > 0 {
                let chunk_n = rem.min(CASCADE7_CHUNK_SAMPLES);
                for slot in chunk_buf[..chunk_n].iter_mut() {
                    *slot = r0;
                    r0 += r1; r1 += r2; r2 += r3;
                    cur_phi += 1;
                    if cur_phi == w_period {
                        cur_phi = 0;
                        cur_idx += 1;
                        let d = load_hermite_forward_diffs_impl::<false>(pcm, in_len, cur_idx, inv_w, 1.0);
                        r0 = d.0; r1 = d.1; r2 = d.2; r3 = d.3;
                    }
                }
                let wrote = cas.process_pcm_chunk(&chunk_buf[..chunk_n], &mut ch_out[byte_off..total_bytes]);
                byte_off += wrote;
                rem -= chunk_n;
            }
        });
    } else {
        let ratio = 1.0 / inv_ratio;
        let is_min_phase = phase_name.contains("min");
        let mut sample_off = 0usize;
        let mut byte_off = 0usize;
        while sample_off < total_samples {
            let chunk_n = (total_samples - sample_off).min(CASCADE7_CHUNK_SAMPLES);
            for (i, slot) in chunk_buf[..chunk_n].iter_mut().enumerate() {
                let out_idx = start_bit + sample_off + i;
                *slot = if let Some(gf_ref) = gf {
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
            }
            let wrote = cas.process_pcm_chunk(&chunk_buf[..chunk_n], &mut ch_out[byte_off..total_bytes]);
            sample_off += chunk_n;
            byte_off += wrote;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn modulate_channel_mash7(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    num_blocks: usize,
    inv_ratio: f64,
    gf: Option<&FirFilter>,
    poly_phases: Option<&PolyphaseBank>,
    phase_name: &str,
    w_period: usize,
    mash: &mut Mash7Modulator,
    ch_out: &mut [u8],
) {
    let total_bytes = num_blocks * DSD_BLOCK_SIZE;
    let total_samples = total_bytes * 8;
    let mut chunk_buf = [0.0f64; MASH7_PIPE_CHUNK];

    if gf.is_none() && w_period > 0 {
        with_stage1b_4x(pcm, in_len, start_bit, total_bytes, w_period, |pcm, in_len, start_bit, w_period| {
            let inv_w = 1.0 / w_period as f64;
            let mut cur_idx = start_bit / w_period;
            let mut cur_phi = start_bit - cur_idx * w_period;
            // MASH-7 owns its own soft_knee_mash7 (bit-transparent up to |x| <= 0.72), so upstream
            // interpolation must NOT apply soft_knee_dsd_msa.
            let (mut r0, mut r1, mut r2, mut r3) =
                load_hermite_forward_diffs_impl::<false>(pcm, in_len, cur_idx, inv_w, 1.0);
            for _ in 0..cur_phi {
                r0 += r1; r1 += r2; r2 += r3;
            }
            let mut byte_off = 0usize;
            let mut rem = total_samples;
            while rem > 0 {
                let chunk_n = rem.min(MASH7_PIPE_CHUNK);
                for slot in chunk_buf[..chunk_n].iter_mut() {
                    *slot = r0;
                    r0 += r1; r1 += r2; r2 += r3;
                    cur_phi += 1;
                    if cur_phi == w_period {
                        cur_phi = 0;
                        cur_idx += 1;
                        let d = load_hermite_forward_diffs_impl::<false>(pcm, in_len, cur_idx, inv_w, 1.0);
                        r0 = d.0; r1 = d.1; r2 = d.2; r3 = d.3;
                    }
                }
                mash.push_pipelined_chunk(&chunk_buf[..chunk_n], byte_off, &mut ch_out[..total_bytes]);
                byte_off += chunk_n / 8;
                rem -= chunk_n;
            }
            mash.flush_pipelined(&mut ch_out[..total_bytes]);
        });
    } else {
        let ratio = 1.0 / inv_ratio;
        let is_min_phase = phase_name.contains("min");
        let mut sample_off = 0usize;
        let mut byte_off = 0usize;
        while sample_off < total_samples {
            let chunk_n = (total_samples - sample_off).min(MASH7_PIPE_CHUNK);
            for (i, slot) in chunk_buf[..chunk_n].iter_mut().enumerate() {
                let out_idx = start_bit + sample_off + i;
                *slot = if let Some(gf_ref) = gf {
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
            }
            mash.push_pipelined_chunk(&chunk_buf[..chunk_n], byte_off, &mut ch_out[..total_bytes]);
            sample_off += chunk_n;
            byte_off += chunk_n / 8;
        }
        mash.flush_pipelined(&mut ch_out[..total_bytes]);
    }
}

/// Stateful M-Algorithm (Beam-Search) Trellis step for EC-5 Ultra (`M = 4` or `8`, `L = 63`).
/// Minimizes accumulated (1/NTF)*(u - y) energy across the Trellis horizon, ranked with [`TerminalCost`]
/// and closed-loop Analog ISI Transition-Density Servo.
#[inline(always)]
fn trellis_step5_gen<const M: usize, const L: u32>(
    beam: &mut [TrellisPath5; M],
    u: f64,
    dither: f64,
    p: &Ciff5Coeffs,
    terminal: &TerminalCost<5>,
    k_isi: f64,
    h_isi: &mut f64,
) -> u8 {
    let c1 = CIFFR_5_C[0]; let c2 = CIFFR_5_C[1]; let c3 = CIFFR_5_C[2]; let c4 = CIFFR_5_C[3]; let c5 = CIFFR_5_C[4];
    let a1 = p.a[0]; let a2 = p.a[1]; let a3 = p.a[2]; let a4 = p.a[3]; let a5 = p.a[4];
    let g1 = p.g1; let g2 = p.g2;
    let leak = p.leak;
    let cur_h = *h_isi;

    let mut ns1 = [0.0f64; M];
    let mut ns2 = [0.0f64; M];
    let mut ns3 = [0.0f64; M];
    let mut ns4 = [0.0f64; M];
    let mut ns5 = [0.0f64; M];
    let mut py = [0.0f64; M];
    let mut nbits = [0u64; M];
    let mut costs = [1e30f64; 16];
    let mut ranks = [1e30f64; 16];

    for k in 0..M {
        let path = &beam[k];
        py[k] = path.y;
        if path.cost >= 1e29 {
            continue;
        }
        let s1 = path.s1 * leak + c1 * (u - path.y);
        let s2 = path.s2 * leak + c2 * s1 - g1 * path.s3;
        let s3 = path.s3 * leak + c3 * s2;
        let s4 = path.s4 * leak + c4 * s3 - g2 * path.s5;
        let s5 = path.s5 * leak + c5 * s4;
        let sigma = u + a1 * s1 + a2 * s2 + a3 * s3 + a4 * s4 + a5 * s5 + dither;

        let e_pos = sigma - 1.0;
        let e_neg = sigma + 1.0;
        ns1[k] = s1; ns2[k] = s2; ns3[k] = s3; ns4[k] = s4; ns5[k] = s5;
        nbits[k] = path.bits << 1;
        let pen = ISI_TRELLIS_WEIGHT * cur_h * path.y;
        costs[2 * k] = path.cost + e_pos * e_pos + (-pen).max(0.0);
        costs[2 * k + 1] = path.cost + e_neg * e_neg + pen.max(0.0);
        let (mut v_pos, mut v_neg) = (0.0, 0.0);
        for ((w, b), free) in terminal.w.iter().zip(terminal.b).zip(terminal.free) {
            let q = b * u + w.iter().zip([s1, s2, s3, s4, s5]).map(|(w, s)| w * s).sum::<f64>();
            v_pos += ((q - b).abs() - free).max(0.0).powi(2);
            v_neg += ((q + b).abs() - free).max(0.0).powi(2);
        }
        ranks[2 * k] = costs[2 * k] + v_pos;
        ranks[2 * k + 1] = costs[2 * k + 1] + v_neg;
    }

    let mut head_parent = 0usize;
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
        if out_i == 0 {
            head_parent = pk;
        }
        let is_pos = (best_j & 1) == 0;
        beam[out_i] = TrellisPath5 {
            s1: ns1[pk], s2: ns2[pk], s3: ns3[pk], s4: ns4[pk], s5: ns5[pk],
            y: if is_pos { 1.0 } else { -1.0 },
            cost: costs[best_j],
            bits: nbits[pk] | (is_pos as u64),
        };
    }

    let head_flip = if (beam[0].y >= 0.0) != (py[head_parent] >= 0.0) { 1.0 } else { 0.0 };
    *h_isi = (cur_h + k_isi * (head_flip - ISI_TARGET_TR_TRELLIS)).clamp(-ISI_MAX_H_TRELLIS, ISI_MAX_H_TRELLIS);

    let out_bit = ((beam[0].bits >> (L - 1)) & 1) as u8;
    for path in beam.iter_mut().skip(1) {
        if (((path.bits >> (L - 1)) & 1) as u8) != out_bit {
            path.cost = 1e30;
        }
    }
    out_bit
}

/// Stateful M-Algorithm (Beam-Search) Trellis step for EC-7 Ultra (`M = 4` or `8`, `L = 63`).
#[inline(always)]
fn trellis_step7_gen<const M: usize, const L: u32>(
    beam: &mut [TrellisPath7; M],
    u: f64,
    dither: f64,
    p: &Ciff7Coeffs,
    terminal: &TerminalCost<7>,
    k_isi: f64,
    h_isi: &mut f64,
) -> u8 {
    let c1 = CIFFR_7_C[0]; let c2 = CIFFR_7_C[1]; let c3 = CIFFR_7_C[2]; let c4 = CIFFR_7_C[3];
    let c5 = CIFFR_7_C[4]; let c6 = CIFFR_7_C[5]; let c7 = CIFFR_7_C[6];
    let a1 = p.a[0]; let a2 = p.a[1]; let a3 = p.a[2]; let a4 = p.a[3];
    let a5 = p.a[4]; let a6 = p.a[5]; let a7 = p.a[6];
    let g1 = p.g1; let g2 = p.g2; let g3 = p.g3;
    let leak = p.leak;
    let cur_h = *h_isi;

    let mut ns1 = [0.0f64; M];
    let mut ns2 = [0.0f64; M];
    let mut ns3 = [0.0f64; M];
    let mut ns4 = [0.0f64; M];
    let mut ns5 = [0.0f64; M];
    let mut ns6 = [0.0f64; M];
    let mut ns7 = [0.0f64; M];
    let mut py = [0.0f64; M];
    let mut nbits = [0u64; M];
    let mut costs = [1e30f64; 16];
    let mut ranks = [1e30f64; 16];

    for k in 0..M {
        let path = &beam[k];
        py[k] = path.y;
        if path.cost >= 1e29 {
            continue;
        }
        let s1 = path.s1 * leak + c1 * (u - path.y);
        let s2 = path.s2 * leak + c2 * s1 - g1 * path.s3;
        let s3 = path.s3 * leak + c3 * s2;
        let s4 = path.s4 * leak + c4 * s3 - g2 * path.s5;
        let s5 = path.s5 * leak + c5 * s4;
        let s6 = path.s6 * leak + c6 * s5 - g3 * path.s7;
        let s7 = path.s7 * leak + c7 * s6;
        let sigma = u + a1 * s1 + a2 * s2 + a3 * s3 + a4 * s4 + a5 * s5 + a6 * s6 + a7 * s7 + dither;

        let e_pos = sigma - 1.0;
        let e_neg = sigma + 1.0;
        ns1[k] = s1; ns2[k] = s2; ns3[k] = s3; ns4[k] = s4;
        ns5[k] = s5; ns6[k] = s6; ns7[k] = s7;
        nbits[k] = path.bits << 1;
        let pen = ISI_TRELLIS_WEIGHT * cur_h * path.y;
        costs[2 * k] = path.cost + e_pos * e_pos + (-pen).max(0.0);
        costs[2 * k + 1] = path.cost + e_neg * e_neg + pen.max(0.0);
        let (mut v_pos, mut v_neg) = (0.0, 0.0);
        for ((w, b), free) in terminal.w.iter().zip(terminal.b).zip(terminal.free) {
            let q = b * u + w.iter().zip([s1, s2, s3, s4, s5, s6, s7]).map(|(w, s)| w * s).sum::<f64>();
            v_pos += ((q - b).abs() - free).max(0.0).powi(2);
            v_neg += ((q + b).abs() - free).max(0.0).powi(2);
        }
        ranks[2 * k] = costs[2 * k] + v_pos;
        ranks[2 * k + 1] = costs[2 * k + 1] + v_neg;
    }

    let mut head_parent = 0usize;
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
        if out_i == 0 {
            head_parent = pk;
        }
        let is_pos = (best_j & 1) == 0;
        beam[out_i] = TrellisPath7 {
            s1: ns1[pk], s2: ns2[pk], s3: ns3[pk], s4: ns4[pk],
            s5: ns5[pk], s6: ns6[pk], s7: ns7[pk],
            y: if is_pos { 1.0 } else { -1.0 },
            cost: costs[best_j],
            bits: nbits[pk] | (is_pos as u64),
        };
    }

    let head_flip = if (beam[0].y >= 0.0) != (py[head_parent] >= 0.0) { 1.0 } else { 0.0 };
    *h_isi = (cur_h + k_isi * (head_flip - ISI_TARGET_TR_TRELLIS)).clamp(-ISI_MAX_H_TRELLIS, ISI_MAX_H_TRELLIS);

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
    osr: f64,
    p: Ciff5Coeffs,
    terminal: &TerminalCost<5>,
    dither_type: DitherType,
    ditherer: &mut DsdChannelDither,
    gf: Option<&FirFilter>,
    poly_phases: Option<&PolyphaseBank>,
    phase_name: &str,
    w_period: usize,
    beam: &mut [TrellisPath5; EC_MAX_BEAM],
    ch_out: &mut [u8],
) {
    if osr < 192.0 {
        modulate_channel5_ec_gen::<EC_MAX_BEAM, EC_TRACEBACK>(
            pcm, in_len, start_bit, num_blocks, inv_ratio, osr, p, terminal,
            dither_type, ditherer, gf, poly_phases, phase_name, w_period, beam, ch_out,
        );
    } else {
        for path in beam[EC_BEAM_WIDTH..].iter_mut() {
            path.cost = 1e30;
        }
        let beam4: &mut [TrellisPath5; EC_BEAM_WIDTH] =
            (&mut beam[..EC_BEAM_WIDTH]).try_into().unwrap();
        modulate_channel5_ec_gen::<EC_BEAM_WIDTH, EC_TRACEBACK>(
            pcm, in_len, start_bit, num_blocks, inv_ratio, osr, p, terminal,
            dither_type, ditherer, gf, poly_phases, phase_name, w_period, beam4, ch_out,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn modulate_channel5_ec_gen<const M: usize, const L: u32>(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    num_blocks: usize,
    inv_ratio: f64,
    osr: f64,
    p: Ciff5Coeffs,
    terminal: &TerminalCost<5>,
    dither_type: DitherType,
    ditherer: &mut DsdChannelDither,
    gf: Option<&FirFilter>,
    poly_phases: Option<&PolyphaseBank>,
    phase_name: &str,
    w_period: usize,
    beam: &mut [TrellisPath5; M],
    ch_out: &mut [u8],
) {
    let total_bytes = num_blocks * DSD_BLOCK_SIZE;
    let scale = CIFFR_5_SCALE;
    let ratio = 1.0 / inv_ratio;
    let is_min_phase = phase_name.contains("min");
    let d_scale = dsd_osr_dither_scale(osr, true);
    let k_isi = isi_trellis_k_for_osr(osr);

    if gf.is_none() && w_period > 0 {
        let dispatched = with_stage1b_4x(pcm, in_len, start_bit, total_bytes, w_period, |pcm, in_len, start_bit, w_period| {
            #[cfg(target_arch = "x86_64")]
            if L == EC_TRACEBACK && std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
                if M == EC_MAX_BEAM {
                    if let Ok(beam8) = <&mut [TrellisPath5; EC_MAX_BEAM]>::try_from(beam.as_mut_slice()) {
                        unsafe {
                            modulate_channel5_ec_avx2_m8(
                                pcm, in_len, start_bit, total_bytes, d_scale, k_isi, p, terminal,
                                dither_type, ditherer, w_period, beam8, ch_out,
                            );
                        }
                        return true;
                    }
                } else if M == EC_BEAM_WIDTH {
                    if let Ok(beam4) = <&mut [TrellisPath5; EC_BEAM_WIDTH]>::try_from(beam.as_mut_slice()) {
                        unsafe {
                            modulate_channel5_ec_avx2(
                                pcm, in_len, start_bit, total_bytes, d_scale, k_isi, p, terminal,
                                dither_type, ditherer, w_period, beam4, ch_out,
                            );
                        }
                        return true;
                    }
                }
            }

            let mut rng = ditherer.rng;
            let mut prev_gauss = ditherer.prev_gauss;
            let mut prev_gauss2 = ditherer.prev_gauss2;
            let mut h_isi = ditherer.isi_h;
            let use_fast_gauss = matches!(dither_type, DitherType::Gauss);
            let use_no_dither = matches!(dither_type, DitherType::None);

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
                        next_reg_hp_gauss(&mut rng, &mut prev_gauss, &mut prev_gauss2, d_scale)
                    } else if use_no_dither {
                        0.0
                    } else {
                        ditherer.next_dither(dither_type) * d_scale
                    };
                    let b = trellis_step5_gen::<M, L>(beam, u, dither, &p, terminal, k_isi, &mut h_isi);
                    byte_val |= b << bit;
                }
                if normalize_or_restart_beam5(beam) {
                    h_isi = 0.0;
                }
                ch_out[byte_idx] = byte_val;
            }

            if use_fast_gauss {
                ditherer.rng = rng;
                ditherer.prev_gauss = prev_gauss;
                ditherer.prev_gauss2 = prev_gauss2;
            }
            ditherer.isi_h = h_isi;
            true
        });
        if dispatched {
            return;
        }
    }

    let mut rng = ditherer.rng;
    let mut prev_gauss = ditherer.prev_gauss;
    let mut prev_gauss2 = ditherer.prev_gauss2;
    let mut h_isi = ditherer.isi_h;
    let use_fast_gauss = matches!(dither_type, DitherType::Gauss);
    let use_no_dither = matches!(dither_type, DitherType::None);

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
                next_reg_hp_gauss(&mut rng, &mut prev_gauss, &mut prev_gauss2, d_scale)
            } else if use_no_dither {
                0.0
            } else {
                ditherer.next_dither(dither_type) * d_scale
            };
            let b = trellis_step5_gen::<M, L>(beam, u, dither, &p, terminal, k_isi, &mut h_isi);
            byte_val |= b << bit;
        }
        if normalize_or_restart_beam5(beam) {
            h_isi = 0.0;
        }
        ch_out[byte_idx] = byte_val;
    }

    if use_fast_gauss {
        ditherer.rng = rng;
        ditherer.prev_gauss = prev_gauss;
        ditherer.prev_gauss2 = prev_gauss2;
    }
    ditherer.isi_h = h_isi;
}

#[allow(clippy::too_many_arguments)]
fn modulate_channel7_ec(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    num_blocks: usize,
    inv_ratio: f64,
    osr: f64,
    p: Ciff7Coeffs,
    terminal: &TerminalCost<7>,
    dither_type: DitherType,
    ditherer: &mut DsdChannelDither,
    gf: Option<&FirFilter>,
    poly_phases: Option<&PolyphaseBank>,
    phase_name: &str,
    w_period: usize,
    beam: &mut [TrellisPath7; EC_MAX_BEAM],
    ch_out: &mut [u8],
) {
    if osr < 192.0 {
        modulate_channel7_ec_gen::<EC_MAX_BEAM, EC_TRACEBACK>(
            pcm, in_len, start_bit, num_blocks, inv_ratio, osr, p, terminal,
            dither_type, ditherer, gf, poly_phases, phase_name,
            w_period, beam, ch_out,
        );
    } else {
        for path in beam[EC_BEAM_WIDTH..].iter_mut() {
            path.cost = 1e30;
        }
        let beam4: &mut [TrellisPath7; EC_BEAM_WIDTH] =
            (&mut beam[..EC_BEAM_WIDTH]).try_into().unwrap();
        modulate_channel7_ec_gen::<EC_BEAM_WIDTH, EC_TRACEBACK>(
            pcm, in_len, start_bit, num_blocks, inv_ratio, osr, p, terminal,
            dither_type, ditherer, gf, poly_phases, phase_name,
            w_period, beam4, ch_out,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn modulate_channel7_ec_gen<const M: usize, const L: u32>(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    num_blocks: usize,
    inv_ratio: f64,
    osr: f64,
    p: Ciff7Coeffs,
    terminal: &TerminalCost<7>,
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
    let d_scale = dsd_osr_dither_scale(osr, true);
    let k_isi = isi_trellis_k_for_osr(osr);

    if gf.is_none() && w_period > 0 {
        let dispatched = with_stage1b_4x(pcm, in_len, start_bit, total_bytes, w_period, |pcm, in_len, start_bit, w_period| {
            #[cfg(target_arch = "x86_64")]
            if L == EC_TRACEBACK && std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
                if M == EC_MAX_BEAM {
                    if let Ok(beam8) = <&mut [TrellisPath7; EC_MAX_BEAM]>::try_from(beam.as_mut_slice()) {
                        unsafe {
                            modulate_channel7_ec_avx2_m8(
                                pcm, in_len, start_bit, total_bytes, d_scale, k_isi, p, terminal,
                                dither_type, ditherer, w_period, beam8, ch_out,
                            );
                        }
                        return true;
                    }
                } else if M == EC_BEAM_WIDTH {
                    if let Ok(beam4) = <&mut [TrellisPath7; EC_BEAM_WIDTH]>::try_from(beam.as_mut_slice()) {
                        unsafe {
                            modulate_channel7_ec_avx2(
                                pcm, in_len, start_bit, total_bytes, d_scale, k_isi, p, terminal,
                                dither_type, ditherer, w_period, beam4, ch_out,
                            );
                        }
                        return true;
                    }
                }
            }

            let mut rng = ditherer.rng;
            let mut prev_gauss = ditherer.prev_gauss;
            let mut prev_gauss2 = ditherer.prev_gauss2;
            let mut h_isi = ditherer.isi_h;
            let use_fast_gauss = matches!(dither_type, DitherType::Gauss);
            let use_no_dither = matches!(dither_type, DitherType::None);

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
                        next_reg_hp_gauss(&mut rng, &mut prev_gauss, &mut prev_gauss2, d_scale)
                    } else if use_no_dither {
                        0.0
                    } else {
                        ditherer.next_dither(dither_type) * d_scale
                    };
                    let b = trellis_step7_gen::<M, L>(beam, u, dither, &p, terminal, k_isi, &mut h_isi);
                    byte_val |= b << bit;
                }
                if normalize_or_restart_beam7(beam) {
                    h_isi = 0.0;
                }
                ch_out[byte_idx] = byte_val;
            }

            if use_fast_gauss {
                ditherer.rng = rng;
                ditherer.prev_gauss = prev_gauss;
                ditherer.prev_gauss2 = prev_gauss2;
            }
            ditherer.isi_h = h_isi;
            true
        });
        if dispatched {
            return;
        }
    }

    let mut rng = ditherer.rng;
    let mut prev_gauss = ditherer.prev_gauss;
    let mut prev_gauss2 = ditherer.prev_gauss2;
    let mut h_isi = ditherer.isi_h;
    let use_fast_gauss = matches!(dither_type, DitherType::Gauss);
    let use_no_dither = matches!(dither_type, DitherType::None);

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
                next_reg_hp_gauss(&mut rng, &mut prev_gauss, &mut prev_gauss2, d_scale)
            } else if use_no_dither {
                0.0
            } else {
                ditherer.next_dither(dither_type) * d_scale
            };
            let b = trellis_step7_gen::<M, L>(beam, u, dither, &p, terminal, k_isi, &mut h_isi);
            byte_val |= b << bit;
        }
        if normalize_or_restart_beam7(beam) {
            h_isi = 0.0;
        }
        ch_out[byte_idx] = byte_val;
    }

    if use_fast_gauss {
        ditherer.rng = rng;
        ditherer.prev_gauss = prev_gauss;
        ditherer.prev_gauss2 = prev_gauss2;
    }
    ditherer.isi_h = h_isi;
}

#[cfg(target_arch = "x86_64")]
pub(crate) const LANE_PERM_64: [i64; 4] = [
    0x0000_0001_0000_0000u64 as i64,
    0x0000_0003_0000_0002u64 as i64,
    0x0000_0005_0000_0004u64 as i64,
    0x0000_0007_0000_0006u64 as i64,
];

#[cfg(target_arch = "x86_64")]
pub(crate) const Y_MASK_LUT: [[f64; 4]; 16] = [
    [-1.0, -1.0, -1.0, -1.0], [ 1.0, -1.0, -1.0, -1.0], [-1.0,  1.0, -1.0, -1.0], [ 1.0,  1.0, -1.0, -1.0],
    [-1.0, -1.0,  1.0, -1.0], [ 1.0, -1.0,  1.0, -1.0], [-1.0,  1.0,  1.0, -1.0], [ 1.0,  1.0,  1.0, -1.0],
    [-1.0, -1.0, -1.0,  1.0], [ 1.0, -1.0, -1.0,  1.0], [-1.0,  1.0, -1.0,  1.0], [ 1.0,  1.0, -1.0,  1.0],
    [-1.0, -1.0,  1.0,  1.0], [ 1.0, -1.0,  1.0,  1.0], [-1.0,  1.0,  1.0,  1.0], [ 1.0,  1.0,  1.0,  1.0],
];

#[cfg(target_arch = "x86_64")]
pub(crate) const Y_BIT_LUT: [[i64; 4]; 16] = [
    [0, 0, 0, 0], [1, 0, 0, 0], [0, 1, 0, 0], [1, 1, 0, 0],
    [0, 0, 1, 0], [1, 0, 1, 0], [0, 1, 1, 0], [1, 1, 1, 0],
    [0, 0, 0, 1], [1, 0, 0, 1], [0, 1, 0, 1], [1, 1, 0, 1],
    [0, 0, 1, 1], [1, 0, 1, 1], [0, 1, 1, 1], [1, 1, 1, 1],
];

#[cfg(target_arch = "x86_64")]
pub(crate) const BLEND_HI_LUT: [[f64; 4]; 16] = [
    [ 0.0,  0.0,  0.0,  0.0], [-0.0,  0.0,  0.0,  0.0], [ 0.0, -0.0,  0.0,  0.0], [-0.0, -0.0,  0.0,  0.0],
    [ 0.0,  0.0, -0.0,  0.0], [-0.0,  0.0, -0.0,  0.0], [ 0.0, -0.0, -0.0,  0.0], [-0.0, -0.0, -0.0,  0.0],
    [ 0.0,  0.0,  0.0, -0.0], [-0.0,  0.0,  0.0, -0.0], [ 0.0, -0.0,  0.0, -0.0], [-0.0, -0.0,  0.0, -0.0],
    [ 0.0,  0.0, -0.0, -0.0], [-0.0,  0.0, -0.0, -0.0], [ 0.0, -0.0, -0.0, -0.0], [-0.0, -0.0, -0.0, -0.0],
];

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn cmp_swap_u64(a: &mut u64, b: &mut u64) {
    let x = *a;
    let y = *b;
    *a = x.min(y);
    *b = x.max(y);
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn sort8_u64(v: &mut [u64; 8]) {
    let [mut v0, mut v1, mut v2, mut v3, mut v4, mut v5, mut v6, mut v7] = *v;
    cmp_swap_u64(&mut v0, &mut v1);
    cmp_swap_u64(&mut v2, &mut v3);
    cmp_swap_u64(&mut v4, &mut v5);
    cmp_swap_u64(&mut v6, &mut v7);
    cmp_swap_u64(&mut v0, &mut v2);
    cmp_swap_u64(&mut v1, &mut v3);
    cmp_swap_u64(&mut v4, &mut v6);
    cmp_swap_u64(&mut v5, &mut v7);
    cmp_swap_u64(&mut v1, &mut v2);
    cmp_swap_u64(&mut v5, &mut v6);
    cmp_swap_u64(&mut v0, &mut v4);
    cmp_swap_u64(&mut v1, &mut v5);
    cmp_swap_u64(&mut v2, &mut v6);
    cmp_swap_u64(&mut v3, &mut v7);
    cmp_swap_u64(&mut v2, &mut v4);
    cmp_swap_u64(&mut v3, &mut v5);
    cmp_swap_u64(&mut v1, &mut v2);
    cmp_swap_u64(&mut v3, &mut v4);
    cmp_swap_u64(&mut v5, &mut v6);
    *v = [v0, v1, v2, v3, v4, v5, v6, v7];
}

/// Branchless Batcher bitonic half-cleaner selecting top 8 of 16 candidates (indices `0..7` = +1, `8..15` = -1)
/// with `result[0]` guaranteed to be the global minimum.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn select_top8_of_16_fast(
    pos_lo: [u32; 4],
    pos_hi: [u32; 4],
    neg_lo: [u32; 4],
    neg_hi: [u32; 4],
) -> [usize; 8] {
    let mut l = [
        ((pos_lo[0] as u64) << 4) | 0,
        ((pos_lo[1] as u64) << 4) | 1,
        ((pos_lo[2] as u64) << 4) | 2,
        ((pos_lo[3] as u64) << 4) | 3,
        ((pos_hi[0] as u64) << 4) | 4,
        ((pos_hi[1] as u64) << 4) | 5,
        ((pos_hi[2] as u64) << 4) | 6,
        ((pos_hi[3] as u64) << 4) | 7,
    ];
    let mut h = [
        ((neg_lo[0] as u64) << 4) | 8,
        ((neg_lo[1] as u64) << 4) | 9,
        ((neg_lo[2] as u64) << 4) | 10,
        ((neg_lo[3] as u64) << 4) | 11,
        ((neg_hi[0] as u64) << 4) | 12,
        ((neg_hi[1] as u64) << 4) | 13,
        ((neg_hi[2] as u64) << 4) | 14,
        ((neg_hi[3] as u64) << 4) | 15,
    ];
    for i in 0..8 {
        cmp_swap_u64(&mut l[i], &mut h[i]);
    }
    sort8_u64(&mut l);
    sort8_u64(&mut h);
    [
        (l[0] & 15) as usize,
        (l[1].min(h[6]) & 15) as usize,
        (l[2].min(h[5]) & 15) as usize,
        (l[3].min(h[4]) & 15) as usize,
        (l[4].min(h[3]) & 15) as usize,
        (l[5].min(h[2]) & 15) as usize,
        (l[6].min(h[1]) & 15) as usize,
        (l[7].min(h[0]) & 15) as usize,
    ]
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[inline]
pub(crate) unsafe fn permute8_pd(
    lo: std::arch::x86_64::__m256d,
    hi: std::arch::x86_64::__m256d,
    perm_lo: std::arch::x86_64::__m256i,
    perm_hi: std::arch::x86_64::__m256i,
    blend_lo: std::arch::x86_64::__m256d,
    blend_hi: std::arch::x86_64::__m256d,
) -> (std::arch::x86_64::__m256d, std::arch::x86_64::__m256d) {
    use std::arch::x86_64::*;
    let l0 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(lo), perm_lo));
    let h0 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(hi), perm_lo));
    let out_lo = _mm256_blendv_pd(l0, h0, blend_lo);
    let l1 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(lo), perm_hi));
    let h1 = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(hi), perm_hi));
    let out_hi = _mm256_blendv_pd(l1, h1, blend_hi);
    (out_lo, out_hi)
}

/// Ultra-fast branchless Batcher bitonic half-cleaner on u64-packed (f32_bits << 3 | idx).
/// For non-negative f32 costs, IEEE-754 bit order is strictly monotonic; returns 4 winning indices (0..7)
/// with result[0] guaranteed to be the global minimum.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn select_top4_of_8_fast(pos_bits: [u32; 4], neg_bits: [u32; 4]) -> [usize; 4] {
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

/// AVX2 + FMA 4-wide SoA Trellis kernel for EC-5 Ultra (`M = 4`, `L = 63`, DSD256/DSD512).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn modulate_channel5_ec_avx2(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    total_bytes: usize,
    d_scale: f64,
    k_isi: f64,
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
    let mut prev_gauss2 = ditherer.prev_gauss2;
    let mut h_isi = ditherer.isi_h;
    let use_fast_gauss = matches!(dither_type, DitherType::Gauss);
    let use_no_dither = matches!(dither_type, DitherType::None);

    let mut prev_ymask: usize = ((beam[0].y >= 0.0) as usize)
        | (((beam[1].y >= 0.0) as usize) << 1)
        | (((beam[2].y >= 0.0) as usize) << 2)
        | (((beam[3].y >= 0.0) as usize) << 3);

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

    let vleak = _mm256_set1_pd(p.leak);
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
                next_reg_hp_gauss(&mut rng, &mut prev_gauss, &mut prev_gauss2, d_scale)
            } else if use_no_dither {
                0.0
            } else {
                ditherer.next_dither(dither_type) * d_scale
            };

            let vu = _mm256_set1_pd(u);
            let s1_base = _mm256_mul_pd(vs1, vleak);
            let s2_base = _mm256_fnmadd_pd(vg1, vs3, _mm256_mul_pd(vs2, vleak));
            let s3_base = _mm256_mul_pd(vs3, vleak);
            let s4_base = _mm256_fnmadd_pd(vg2, vs5, _mm256_mul_pd(vs4, vleak));
            let s5_base = _mm256_mul_pd(vs5, vleak);

            let ns1 = _mm256_fmadd_pd(vc1, _mm256_sub_pd(vu, vy), s1_base);
            let ns2 = _mm256_fmadd_pd(vc2, ns1, s2_base);
            let ns3 = _mm256_fmadd_pd(vc3, ns2, s3_base);
            let ns4 = _mm256_fmadd_pd(vc4, ns3, s4_base);
            let ns5 = _mm256_fmadd_pd(vc5, ns4, s5_base);

            let sig_a = _mm256_fmadd_pd(va3, ns3, _mm256_fmadd_pd(va1, ns1, _mm256_set1_pd(u + dither)));
            let sig_b = _mm256_fmadd_pd(va4, ns4, _mm256_mul_pd(va2, ns2));
            let sigma = _mm256_fmadd_pd(va5, ns5, _mm256_add_pd(sig_a, sig_b));

            let e_pos = _mm256_sub_pd(sigma, vone);
            let e_neg = _mm256_add_pd(sigma, vone);
            let vpen = _mm256_mul_pd(_mm256_set1_pd(ISI_TRELLIS_WEIGHT * h_isi), vy);
            let vc_pos = _mm256_add_pd(_mm256_fmadd_pd(e_pos, e_pos, vcost), _mm256_max_pd(_mm256_sub_pd(vzero, vpen), vzero));
            let vc_neg = _mm256_add_pd(_mm256_fmadd_pd(e_neg, e_neg, vcost), _mm256_max_pd(vpen, vzero));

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

            let head_flip = (b0 ^ ((prev_ymask >> p0) & 1)) as f64;
            prev_ymask = y_mask;
            h_isi = (h_isi + k_isi * (head_flip - ISI_TARGET_TR_TRELLIS))
                .clamp(-ISI_MAX_H_TRELLIS, ISI_MAX_H_TRELLIS);

            let vcp_perm = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(vc_pos), vperm));
            let vcn_perm = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(vc_neg), vperm));
            let vcost_sel = _mm256_blendv_pd(vcp_perm, vcn_perm, vy);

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

        let m = _mm256_min_pd(vcost, _mm256_permute4x64_pd(vcost, 0x4E));
        let base_c = _mm256_min_pd(m, _mm256_permute_pd(m, 0x5));
        vcost = _mm256_max_pd(_mm256_sub_pd(vcost, base_c), vzero);

        let mut over = vzero;
        for v in [vs1, vs2, vs3, vs4, vs5] {
            let a = _mm256_andnot_pd(vsign_mask, v);
            over = _mm256_or_pd(over, _mm256_cmp_pd(a, vlimit, _CMP_NLE_UQ));
        }
        over = _mm256_and_pd(over, _mm256_cmp_pd(vcost, vprune_cost, _CMP_NGE_UQ));
        if _mm256_movemask_pd(over) != 0 {
            vs1 = vzero; vs2 = vzero; vs3 = vzero; vs4 = vzero; vs5 = vzero;
            vcost = _mm256_setr_pd(0.0, 1e20, 1e20, 1e20);
            h_isi = 0.0;
        }
        ch_out[byte_idx] = byte_val;
    }

    if use_fast_gauss {
        ditherer.rng = rng;
        ditherer.prev_gauss = prev_gauss;
        ditherer.prev_gauss2 = prev_gauss2;
    }
    ditherer.isi_h = h_isi;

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

/// AVX2 + FMA 8-wide (2xYMM) SoA Trellis kernel for EC-5 Ultra (`M = 8`, `L = 63`, DSD64/DSD128).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn modulate_channel5_ec_avx2_m8(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    total_bytes: usize,
    d_scale: f64,
    k_isi: f64,
    p: Ciff5Coeffs,
    terminal: &TerminalCost<5>,
    dither_type: DitherType,
    ditherer: &mut DsdChannelDither,
    w_period: usize,
    beam: &mut [TrellisPath5; EC_MAX_BEAM],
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
    let mut prev_gauss2 = ditherer.prev_gauss2;
    let mut h_isi = ditherer.isi_h;
    let use_fast_gauss = matches!(dither_type, DitherType::Gauss);
    let use_no_dither = matches!(dither_type, DitherType::None);

    let mut prev_ymask: usize = 0;
    for k in 0..8 {
        prev_ymask |= ((beam[k].y >= 0.0) as usize) << k;
    }

    let mut vs1_0 = _mm256_setr_pd(beam[0].s1, beam[1].s1, beam[2].s1, beam[3].s1);
    let mut vs1_1 = _mm256_setr_pd(beam[4].s1, beam[5].s1, beam[6].s1, beam[7].s1);
    let mut vs2_0 = _mm256_setr_pd(beam[0].s2, beam[1].s2, beam[2].s2, beam[3].s2);
    let mut vs2_1 = _mm256_setr_pd(beam[4].s2, beam[5].s2, beam[6].s2, beam[7].s2);
    let mut vs3_0 = _mm256_setr_pd(beam[0].s3, beam[1].s3, beam[2].s3, beam[3].s3);
    let mut vs3_1 = _mm256_setr_pd(beam[4].s3, beam[5].s3, beam[6].s3, beam[7].s3);
    let mut vs4_0 = _mm256_setr_pd(beam[0].s4, beam[1].s4, beam[2].s4, beam[3].s4);
    let mut vs4_1 = _mm256_setr_pd(beam[4].s4, beam[5].s4, beam[6].s4, beam[7].s4);
    let mut vs5_0 = _mm256_setr_pd(beam[0].s5, beam[1].s5, beam[2].s5, beam[3].s5);
    let mut vs5_1 = _mm256_setr_pd(beam[4].s5, beam[5].s5, beam[6].s5, beam[7].s5);
    let mut vy_0 = _mm256_setr_pd(beam[0].y, beam[1].y, beam[2].y, beam[3].y);
    let mut vy_1 = _mm256_setr_pd(beam[4].y, beam[5].y, beam[6].y, beam[7].y);
    let mut vcost_0 = _mm256_setr_pd(
        beam[0].cost.min(1e20), beam[1].cost.min(1e20), beam[2].cost.min(1e20), beam[3].cost.min(1e20),
    );
    let mut vcost_1 = _mm256_setr_pd(
        beam[4].cost.min(1e20), beam[5].cost.min(1e20), beam[6].cost.min(1e20), beam[7].cost.min(1e20),
    );
    let mut vbits_0 = _mm256_setr_epi64x(
        beam[0].bits as i64, beam[1].bits as i64, beam[2].bits as i64, beam[3].bits as i64,
    );
    let mut vbits_1 = _mm256_setr_epi64x(
        beam[4].bits as i64, beam[5].bits as i64, beam[6].bits as i64, beam[7].bits as i64,
    );

    let vleak = _mm256_set1_pd(p.leak);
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
    let vprune_cost = _mm256_set1_pd(1e20);
    let vsign_mask = _mm256_set1_pd(-0.0);
    let vlimit = _mm256_set1_pd(TRELLIS_STATE_LIMIT);

    let mut pos_lo = [0u32; 4];
    let mut pos_hi = [0u32; 4];
    let mut neg_lo = [0u32; 4];
    let mut neg_hi = [0u32; 4];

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
                next_reg_hp_gauss(&mut rng, &mut prev_gauss, &mut prev_gauss2, d_scale)
            } else if use_no_dither {
                0.0
            } else {
                ditherer.next_dither(dither_type) * d_scale
            };

            let vu = _mm256_set1_pd(u);
            let vud = _mm256_set1_pd(u + dither);
            let vw_isi = _mm256_set1_pd(ISI_TRELLIS_WEIGHT * h_isi);

            let ns1_0 = _mm256_fmadd_pd(vc1, _mm256_sub_pd(vu, vy_0), _mm256_mul_pd(vs1_0, vleak));
            let ns2_0 = _mm256_fmadd_pd(vc2, ns1_0, _mm256_fnmadd_pd(vg1, vs3_0, _mm256_mul_pd(vs2_0, vleak)));
            let ns3_0 = _mm256_fmadd_pd(vc3, ns2_0, _mm256_mul_pd(vs3_0, vleak));
            let ns4_0 = _mm256_fmadd_pd(vc4, ns3_0, _mm256_fnmadd_pd(vg2, vs5_0, _mm256_mul_pd(vs4_0, vleak)));
            let ns5_0 = _mm256_fmadd_pd(vc5, ns4_0, _mm256_mul_pd(vs5_0, vleak));

            let ns1_1 = _mm256_fmadd_pd(vc1, _mm256_sub_pd(vu, vy_1), _mm256_mul_pd(vs1_1, vleak));
            let ns2_1 = _mm256_fmadd_pd(vc2, ns1_1, _mm256_fnmadd_pd(vg1, vs3_1, _mm256_mul_pd(vs2_1, vleak)));
            let ns3_1 = _mm256_fmadd_pd(vc3, ns2_1, _mm256_mul_pd(vs3_1, vleak));
            let ns4_1 = _mm256_fmadd_pd(vc4, ns3_1, _mm256_fnmadd_pd(vg2, vs5_1, _mm256_mul_pd(vs4_1, vleak)));
            let ns5_1 = _mm256_fmadd_pd(vc5, ns4_1, _mm256_mul_pd(vs5_1, vleak));

            let sig_a0 = _mm256_fmadd_pd(va3, ns3_0, _mm256_fmadd_pd(va1, ns1_0, vud));
            let sig_b0 = _mm256_fmadd_pd(va4, ns4_0, _mm256_mul_pd(va2, ns2_0));
            let sigma_0 = _mm256_fmadd_pd(va5, ns5_0, _mm256_add_pd(sig_a0, sig_b0));

            let sig_a1 = _mm256_fmadd_pd(va3, ns3_1, _mm256_fmadd_pd(va1, ns1_1, vud));
            let sig_b1 = _mm256_fmadd_pd(va4, ns4_1, _mm256_mul_pd(va2, ns2_1));
            let sigma_1 = _mm256_fmadd_pd(va5, ns5_1, _mm256_add_pd(sig_a1, sig_b1));

            let vpen_0 = _mm256_mul_pd(vw_isi, vy_0);
            let vpen_1 = _mm256_mul_pd(vw_isi, vy_1);
            let ep_0 = _mm256_sub_pd(sigma_0, vone);
            let en_0 = _mm256_add_pd(sigma_0, vone);
            let vc_pos_0 = _mm256_add_pd(_mm256_fmadd_pd(ep_0, ep_0, vcost_0), _mm256_max_pd(_mm256_sub_pd(vzero, vpen_0), vzero));
            let vc_neg_0 = _mm256_add_pd(_mm256_fmadd_pd(en_0, en_0, vcost_0), _mm256_max_pd(vpen_0, vzero));

            let ep_1 = _mm256_sub_pd(sigma_1, vone);
            let en_1 = _mm256_add_pd(sigma_1, vone);
            let vc_pos_1 = _mm256_add_pd(_mm256_fmadd_pd(ep_1, ep_1, vcost_1), _mm256_max_pd(_mm256_sub_pd(vzero, vpen_1), vzero));
            let vc_neg_1 = _mm256_add_pd(_mm256_fmadd_pd(en_1, en_1, vcost_1), _mm256_max_pd(vpen_1, vzero));

            let mut vr_pos_0 = vc_pos_0;
            let mut vr_neg_0 = vc_neg_0;
            let mut vr_pos_1 = vc_pos_1;
            let mut vr_neg_1 = vc_neg_1;

            for ((w, b), free) in vt.iter().zip(vtb).zip(vfree) {
                let bvu = _mm256_mul_pd(b, vu);
                let qa0 = _mm256_fmadd_pd(w[4], ns5_0, _mm256_fmadd_pd(w[2], ns3_0, _mm256_fmadd_pd(w[0], ns1_0, bvu)));
                let qb0 = _mm256_fmadd_pd(w[3], ns4_0, _mm256_mul_pd(w[1], ns2_0));
                let q0 = _mm256_add_pd(qa0, qb0);
                let qp0 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_sub_pd(q0, b)), free), vzero);
                let qn0 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_add_pd(q0, b)), free), vzero);
                vr_pos_0 = _mm256_fmadd_pd(qp0, qp0, vr_pos_0);
                vr_neg_0 = _mm256_fmadd_pd(qn0, qn0, vr_neg_0);

                let qa1 = _mm256_fmadd_pd(w[4], ns5_1, _mm256_fmadd_pd(w[2], ns3_1, _mm256_fmadd_pd(w[0], ns1_1, bvu)));
                let qb1 = _mm256_fmadd_pd(w[3], ns4_1, _mm256_mul_pd(w[1], ns2_1));
                let q1 = _mm256_add_pd(qa1, qb1);
                let qp1 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_sub_pd(q1, b)), free), vzero);
                let qn1 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_add_pd(q1, b)), free), vzero);
                vr_pos_1 = _mm256_fmadd_pd(qp1, qp1, vr_pos_1);
                vr_neg_1 = _mm256_fmadd_pd(qn1, qn1, vr_neg_1);
            }

            _mm_storeu_si128(pos_lo.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_pos_0)));
            _mm_storeu_si128(pos_hi.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_pos_1)));
            _mm_storeu_si128(neg_lo.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_neg_0)));
            _mm_storeu_si128(neg_hi.as_mut_ptr() as *mut __m128i, _mm256_castsi256_si128(_mm256_castps_si256(_mm256_castps128_ps256(_mm256_cvtpd_ps(vr_neg_1)))));

            let w = select_top8_of_16_fast(pos_lo, pos_hi, neg_lo, neg_hi);
            let perm_lo = _mm256_setr_epi64x(
                LANE_PERM_64[w[0] & 3], LANE_PERM_64[w[1] & 3], LANE_PERM_64[w[2] & 3], LANE_PERM_64[w[3] & 3],
            );
            let perm_hi = _mm256_setr_epi64x(
                LANE_PERM_64[w[4] & 3], LANE_PERM_64[w[5] & 3], LANE_PERM_64[w[6] & 3], LANE_PERM_64[w[7] & 3],
            );
            let hi_lo = (((w[0] >> 2) & 1) | (((w[1] >> 2) & 1) << 1) | (((w[2] >> 2) & 1) << 2) | (((w[3] >> 2) & 1) << 3)) & 15;
            let hi_hi = (((w[4] >> 2) & 1) | (((w[5] >> 2) & 1) << 1) | (((w[6] >> 2) & 1) << 2) | (((w[7] >> 2) & 1) << 3)) & 15;
            let blend_lo = _mm256_loadu_pd(BLEND_HI_LUT[hi_lo].as_ptr());
            let blend_hi = _mm256_loadu_pd(BLEND_HI_LUT[hi_hi].as_ptr());

            (vs1_0, vs1_1) = permute8_pd(ns1_0, ns1_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs2_0, vs2_1) = permute8_pd(ns2_0, ns2_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs3_0, vs3_1) = permute8_pd(ns3_0, ns3_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs4_0, vs4_1) = permute8_pd(ns4_0, ns4_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs5_0, vs5_1) = permute8_pd(ns5_0, ns5_1, perm_lo, perm_hi, blend_lo, blend_hi);

            let y_lo = (((w[0] & 8) == 0) as usize)
                | ((((w[1] & 8) == 0) as usize) << 1)
                | ((((w[2] & 8) == 0) as usize) << 2)
                | ((((w[3] & 8) == 0) as usize) << 3);
            let y_hi = (((w[4] & 8) == 0) as usize)
                | ((((w[5] & 8) == 0) as usize) << 1)
                | ((((w[6] & 8) == 0) as usize) << 2)
                | ((((w[7] & 8) == 0) as usize) << 3);
            vy_0 = _mm256_loadu_pd(Y_MASK_LUT[y_lo].as_ptr());
            vy_1 = _mm256_loadu_pd(Y_MASK_LUT[y_hi].as_ptr());

            let p0_full = w[0] & 7;
            let b0 = y_lo & 1;
            let head_flip = (b0 ^ ((prev_ymask >> p0_full) & 1)) as f64;
            prev_ymask = y_lo | (y_hi << 4);
            h_isi = (h_isi + k_isi * (head_flip - ISI_TARGET_TR_TRELLIS))
                .clamp(-ISI_MAX_H_TRELLIS, ISI_MAX_H_TRELLIS);

            let (vcp_0, vcp_1) = permute8_pd(vc_pos_0, vc_pos_1, perm_lo, perm_hi, blend_lo, blend_hi);
            let (vcn_0, vcn_1) = permute8_pd(vc_neg_0, vc_neg_1, perm_lo, perm_hi, blend_lo, blend_hi);
            let vcsel_0 = _mm256_blendv_pd(vcp_0, vcn_0, vy_0);
            let vcsel_1 = _mm256_blendv_pd(vcp_1, vcn_1, vy_1);

            let (vbp_0, vbp_1) = permute8_pd(
                _mm256_castsi256_pd(vbits_0), _mm256_castsi256_pd(vbits_1),
                perm_lo, perm_hi, blend_lo, blend_hi,
            );
            let vb0 = _mm256_castpd_si256(vbp_0);
            let vb1 = _mm256_castpd_si256(vbp_1);
            vbits_0 = _mm256_or_si256(
                _mm256_add_epi64(vb0, vb0),
                _mm256_loadu_si256(Y_BIT_LUT[y_lo].as_ptr() as *const __m256i),
            );
            vbits_1 = _mm256_or_si256(
                _mm256_add_epi64(vb1, vb1),
                _mm256_loadu_si256(Y_BIT_LUT[y_hi].as_ptr() as *const __m256i),
            );

            let vanc_0 = _mm256_castsi256_pd(_mm256_slli_epi64(vbits_0, (64 - EC_TRACEBACK) as i32));
            let vanc_1 = _mm256_castsi256_pd(_mm256_slli_epi64(vbits_1, (64 - EC_TRACEBACK) as i32));
            let out_bit = (_mm256_movemask_pd(vanc_0) & 1) as u8;
            byte_val |= out_bit << bit;

            let vanc0 = _mm256_permute4x64_pd(vanc_0, 0x00);
            vcost_0 = _mm256_blendv_pd(vcsel_0, vprune_cost, _mm256_xor_pd(vanc_0, vanc0));
            vcost_1 = _mm256_blendv_pd(vcsel_1, vprune_cost, _mm256_xor_pd(vanc_1, vanc0));
        }

        let m01 = _mm256_min_pd(vcost_0, vcost_1);
        let m = _mm256_min_pd(m01, _mm256_permute4x64_pd(m01, 0x4E));
        let base_c = _mm256_min_pd(m, _mm256_permute_pd(m, 0x5));
        vcost_0 = _mm256_max_pd(_mm256_sub_pd(vcost_0, base_c), vzero);
        vcost_1 = _mm256_max_pd(_mm256_sub_pd(vcost_1, base_c), vzero);

        let mut ov0 = vzero;
        let mut ov1 = vzero;
        for (v0, v1) in [(vs1_0, vs1_1), (vs2_0, vs2_1), (vs3_0, vs3_1), (vs4_0, vs4_1), (vs5_0, vs5_1)] {
            ov0 = _mm256_or_pd(ov0, _mm256_cmp_pd(_mm256_andnot_pd(vsign_mask, v0), vlimit, _CMP_NLE_UQ));
            ov1 = _mm256_or_pd(ov1, _mm256_cmp_pd(_mm256_andnot_pd(vsign_mask, v1), vlimit, _CMP_NLE_UQ));
        }
        ov0 = _mm256_and_pd(ov0, _mm256_cmp_pd(vcost_0, vprune_cost, _CMP_NGE_UQ));
        ov1 = _mm256_and_pd(ov1, _mm256_cmp_pd(vcost_1, vprune_cost, _CMP_NGE_UQ));
        if (_mm256_movemask_pd(ov0) | _mm256_movemask_pd(ov1)) != 0 {
            vs1_0 = vzero; vs2_0 = vzero; vs3_0 = vzero; vs4_0 = vzero; vs5_0 = vzero;
            vs1_1 = vzero; vs2_1 = vzero; vs3_1 = vzero; vs4_1 = vzero; vs5_1 = vzero;
            vcost_0 = _mm256_setr_pd(0.0, 1e20, 1e20, 1e20);
            vcost_1 = vprune_cost;
            h_isi = 0.0;
        }
        ch_out[byte_idx] = byte_val;
    }

    if use_fast_gauss {
        ditherer.rng = rng;
        ditherer.prev_gauss = prev_gauss;
        ditherer.prev_gauss2 = prev_gauss2;
    }
    ditherer.isi_h = h_isi;

    let mut a1 = [0.0f64; 8]; let mut a2 = [0.0f64; 8]; let mut a3 = [0.0f64; 8];
    let mut a4 = [0.0f64; 8]; let mut a5 = [0.0f64; 8];
    let mut ay = [0.0f64; 8]; let mut ac = [0.0f64; 8]; let mut ab = [0u64; 8];
    _mm256_storeu_pd(a1.as_mut_ptr(), vs1_0); _mm256_storeu_pd(a1.as_mut_ptr().add(4), vs1_1);
    _mm256_storeu_pd(a2.as_mut_ptr(), vs2_0); _mm256_storeu_pd(a2.as_mut_ptr().add(4), vs2_1);
    _mm256_storeu_pd(a3.as_mut_ptr(), vs3_0); _mm256_storeu_pd(a3.as_mut_ptr().add(4), vs3_1);
    _mm256_storeu_pd(a4.as_mut_ptr(), vs4_0); _mm256_storeu_pd(a4.as_mut_ptr().add(4), vs4_1);
    _mm256_storeu_pd(a5.as_mut_ptr(), vs5_0); _mm256_storeu_pd(a5.as_mut_ptr().add(4), vs5_1);
    _mm256_storeu_pd(ay.as_mut_ptr(), vy_0); _mm256_storeu_pd(ay.as_mut_ptr().add(4), vy_1);
    _mm256_storeu_pd(ac.as_mut_ptr(), vcost_0); _mm256_storeu_pd(ac.as_mut_ptr().add(4), vcost_1);
    _mm256_storeu_si256(ab.as_mut_ptr() as *mut __m256i, vbits_0);
    _mm256_storeu_si256(ab.as_mut_ptr().add(4) as *mut __m256i, vbits_1);
    for k in 0..8 {
        beam[k] = TrellisPath5 {
            s1: a1[k], s2: a2[k], s3: a3[k], s4: a4[k], s5: a5[k],
            y: ay[k],
            cost: if ac[k] >= 1e19 { 1e30 } else { ac[k] },
            bits: ab[k],
        };
    }
}

/// AVX2 + FMA 4-wide SoA Trellis kernel for EC-7 Ultra (`M = 4`, `L = 63`, DSD256/DSD512).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn modulate_channel7_ec_avx2(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    total_bytes: usize,
    d_scale: f64,
    k_isi: f64,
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
    let mut prev_gauss2 = ditherer.prev_gauss2;
    let mut h_isi = ditherer.isi_h;
    let use_fast_gauss = matches!(dither_type, DitherType::Gauss);
    let use_no_dither = matches!(dither_type, DitherType::None);

    let mut prev_ymask: usize = ((beam[0].y >= 0.0) as usize)
        | (((beam[1].y >= 0.0) as usize) << 1)
        | (((beam[2].y >= 0.0) as usize) << 2)
        | (((beam[3].y >= 0.0) as usize) << 3);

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

    let vleak = _mm256_set1_pd(p.leak);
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
                next_reg_hp_gauss(&mut rng, &mut prev_gauss, &mut prev_gauss2, d_scale)
            } else if use_no_dither {
                0.0
            } else {
                ditherer.next_dither(dither_type) * d_scale
            };

            let vu = _mm256_set1_pd(u);
            let s1_base = _mm256_mul_pd(vs1, vleak);
            let s2_base = _mm256_fnmadd_pd(vg1, vs3, _mm256_mul_pd(vs2, vleak));
            let s3_base = _mm256_mul_pd(vs3, vleak);
            let s4_base = _mm256_fnmadd_pd(vg2, vs5, _mm256_mul_pd(vs4, vleak));
            let s5_base = _mm256_mul_pd(vs5, vleak);
            let s6_base = _mm256_fnmadd_pd(vg3, vs7, _mm256_mul_pd(vs6, vleak));
            let s7_base = _mm256_mul_pd(vs7, vleak);

            let ns1 = _mm256_fmadd_pd(vc1, _mm256_sub_pd(vu, vy), s1_base);
            let ns2 = _mm256_fmadd_pd(vc2, ns1, s2_base);
            let ns3 = _mm256_fmadd_pd(vc3, ns2, s3_base);
            let ns4 = _mm256_fmadd_pd(vc4, ns3, s4_base);
            let ns5 = _mm256_fmadd_pd(vc5, ns4, s5_base);
            let ns6 = _mm256_fmadd_pd(vc6, ns5, s6_base);
            let ns7 = _mm256_fmadd_pd(vc7, ns6, s7_base);

            let sig_a = _mm256_fmadd_pd(va5, ns5, _mm256_fmadd_pd(va3, ns3, _mm256_fmadd_pd(va1, ns1, _mm256_set1_pd(u + dither))));
            let sig_b = _mm256_fmadd_pd(va6, ns6, _mm256_fmadd_pd(va4, ns4, _mm256_mul_pd(va2, ns2)));
            let sigma = _mm256_fmadd_pd(va7, ns7, _mm256_add_pd(sig_a, sig_b));

            let e_pos = _mm256_sub_pd(sigma, vone);
            let e_neg = _mm256_add_pd(sigma, vone);
            let vpen = _mm256_mul_pd(_mm256_set1_pd(ISI_TRELLIS_WEIGHT * h_isi), vy);
            let vc_pos = _mm256_add_pd(_mm256_fmadd_pd(e_pos, e_pos, vcost), _mm256_max_pd(_mm256_sub_pd(vzero, vpen), vzero));
            let vc_neg = _mm256_add_pd(_mm256_fmadd_pd(e_neg, e_neg, vcost), _mm256_max_pd(vpen, vzero));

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

            let head_flip = (b0 ^ ((prev_ymask >> p0) & 1)) as f64;
            prev_ymask = y_mask;
            h_isi = (h_isi + k_isi * (head_flip - ISI_TARGET_TR_TRELLIS))
                .clamp(-ISI_MAX_H_TRELLIS, ISI_MAX_H_TRELLIS);

            let vcp_perm = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(vc_pos), vperm));
            let vcn_perm = _mm256_castsi256_pd(_mm256_permutevar8x32_epi32(_mm256_castpd_si256(vc_neg), vperm));
            let vcost_sel = _mm256_blendv_pd(vcp_perm, vcn_perm, vy);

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

        let m = _mm256_min_pd(vcost, _mm256_permute4x64_pd(vcost, 0x4E));
        let base_c = _mm256_min_pd(m, _mm256_permute_pd(m, 0x5));
        vcost = _mm256_max_pd(_mm256_sub_pd(vcost, base_c), vzero);

        let mut over = vzero;
        for v in [vs1, vs2, vs3, vs4, vs5, vs6, vs7] {
            let a = _mm256_andnot_pd(vsign_mask, v);
            over = _mm256_or_pd(over, _mm256_cmp_pd(a, vlimit, _CMP_NLE_UQ));
        }
        over = _mm256_and_pd(over, _mm256_cmp_pd(vcost, vprune_cost, _CMP_NGE_UQ));
        if _mm256_movemask_pd(over) != 0 {
            vs1 = vzero; vs2 = vzero; vs3 = vzero; vs4 = vzero;
            vs5 = vzero; vs6 = vzero; vs7 = vzero;
            vcost = _mm256_setr_pd(0.0, 1e20, 1e20, 1e20);
            h_isi = 0.0;
        }
        ch_out[byte_idx] = byte_val;
    }

    if use_fast_gauss {
        ditherer.rng = rng;
        ditherer.prev_gauss = prev_gauss;
        ditherer.prev_gauss2 = prev_gauss2;
    }
    ditherer.isi_h = h_isi;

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

/// AVX2 + FMA 8-wide (2xYMM) SoA Trellis kernel for EC-7 Ultra (`M = 8`, `L = 63`, DSD64/DSD128).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
#[allow(clippy::too_many_arguments)]
unsafe fn modulate_channel7_ec_avx2_m8(
    pcm: &[f64],
    in_len: usize,
    start_bit: usize,
    total_bytes: usize,
    d_scale: f64,
    k_isi: f64,
    p: Ciff7Coeffs,
    terminal: &TerminalCost<7>,
    dither_type: DitherType,
    ditherer: &mut DsdChannelDither,
    w_period: usize,
    beam: &mut [TrellisPath7; EC_MAX_BEAM],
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
    let mut prev_gauss2 = ditherer.prev_gauss2;
    let mut h_isi = ditherer.isi_h;
    let use_fast_gauss = matches!(dither_type, DitherType::Gauss);
    let use_no_dither = matches!(dither_type, DitherType::None);

    let mut prev_ymask: usize = 0;
    for k in 0..8 {
        prev_ymask |= ((beam[k].y >= 0.0) as usize) << k;
    }

    let mut vs1_0 = _mm256_setr_pd(beam[0].s1, beam[1].s1, beam[2].s1, beam[3].s1);
    let mut vs1_1 = _mm256_setr_pd(beam[4].s1, beam[5].s1, beam[6].s1, beam[7].s1);
    let mut vs2_0 = _mm256_setr_pd(beam[0].s2, beam[1].s2, beam[2].s2, beam[3].s2);
    let mut vs2_1 = _mm256_setr_pd(beam[4].s2, beam[5].s2, beam[6].s2, beam[7].s2);
    let mut vs3_0 = _mm256_setr_pd(beam[0].s3, beam[1].s3, beam[2].s3, beam[3].s3);
    let mut vs3_1 = _mm256_setr_pd(beam[4].s3, beam[5].s3, beam[6].s3, beam[7].s3);
    let mut vs4_0 = _mm256_setr_pd(beam[0].s4, beam[1].s4, beam[2].s4, beam[3].s4);
    let mut vs4_1 = _mm256_setr_pd(beam[4].s4, beam[5].s4, beam[6].s4, beam[7].s4);
    let mut vs5_0 = _mm256_setr_pd(beam[0].s5, beam[1].s5, beam[2].s5, beam[3].s5);
    let mut vs5_1 = _mm256_setr_pd(beam[4].s5, beam[5].s5, beam[6].s5, beam[7].s5);
    let mut vs6_0 = _mm256_setr_pd(beam[0].s6, beam[1].s6, beam[2].s6, beam[3].s6);
    let mut vs6_1 = _mm256_setr_pd(beam[4].s6, beam[5].s6, beam[6].s6, beam[7].s6);
    let mut vs7_0 = _mm256_setr_pd(beam[0].s7, beam[1].s7, beam[2].s7, beam[3].s7);
    let mut vs7_1 = _mm256_setr_pd(beam[4].s7, beam[5].s7, beam[6].s7, beam[7].s7);
    let mut vy_0 = _mm256_setr_pd(beam[0].y, beam[1].y, beam[2].y, beam[3].y);
    let mut vy_1 = _mm256_setr_pd(beam[4].y, beam[5].y, beam[6].y, beam[7].y);
    let mut vcost_0 = _mm256_setr_pd(
        beam[0].cost.min(1e20), beam[1].cost.min(1e20), beam[2].cost.min(1e20), beam[3].cost.min(1e20),
    );
    let mut vcost_1 = _mm256_setr_pd(
        beam[4].cost.min(1e20), beam[5].cost.min(1e20), beam[6].cost.min(1e20), beam[7].cost.min(1e20),
    );
    let mut vbits_0 = _mm256_setr_epi64x(
        beam[0].bits as i64, beam[1].bits as i64, beam[2].bits as i64, beam[3].bits as i64,
    );
    let mut vbits_1 = _mm256_setr_epi64x(
        beam[4].bits as i64, beam[5].bits as i64, beam[6].bits as i64, beam[7].bits as i64,
    );

    let vleak = _mm256_set1_pd(p.leak);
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
    let vprune_cost = _mm256_set1_pd(1e20);
    let vsign_mask = _mm256_set1_pd(-0.0);
    let vlimit = _mm256_set1_pd(TRELLIS_STATE_LIMIT);

    let mut pos_lo = [0u32; 4];
    let mut pos_hi = [0u32; 4];
    let mut neg_lo = [0u32; 4];
    let mut neg_hi = [0u32; 4];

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
                next_reg_hp_gauss(&mut rng, &mut prev_gauss, &mut prev_gauss2, d_scale)
            } else if use_no_dither {
                0.0
            } else {
                ditherer.next_dither(dither_type) * d_scale
            };

            let vu = _mm256_set1_pd(u);
            let vud = _mm256_set1_pd(u + dither);
            let vw_isi = _mm256_set1_pd(ISI_TRELLIS_WEIGHT * h_isi);

            let ns1_0 = _mm256_fmadd_pd(vc1, _mm256_sub_pd(vu, vy_0), _mm256_mul_pd(vs1_0, vleak));
            let ns2_0 = _mm256_fmadd_pd(vc2, ns1_0, _mm256_fnmadd_pd(vg1, vs3_0, _mm256_mul_pd(vs2_0, vleak)));
            let ns3_0 = _mm256_fmadd_pd(vc3, ns2_0, _mm256_mul_pd(vs3_0, vleak));
            let ns4_0 = _mm256_fmadd_pd(vc4, ns3_0, _mm256_fnmadd_pd(vg2, vs5_0, _mm256_mul_pd(vs4_0, vleak)));
            let ns5_0 = _mm256_fmadd_pd(vc5, ns4_0, _mm256_mul_pd(vs5_0, vleak));
            let ns6_0 = _mm256_fmadd_pd(vc6, ns5_0, _mm256_fnmadd_pd(vg3, vs7_0, _mm256_mul_pd(vs6_0, vleak)));
            let ns7_0 = _mm256_fmadd_pd(vc7, ns6_0, _mm256_mul_pd(vs7_0, vleak));

            let ns1_1 = _mm256_fmadd_pd(vc1, _mm256_sub_pd(vu, vy_1), _mm256_mul_pd(vs1_1, vleak));
            let ns2_1 = _mm256_fmadd_pd(vc2, ns1_1, _mm256_fnmadd_pd(vg1, vs3_1, _mm256_mul_pd(vs2_1, vleak)));
            let ns3_1 = _mm256_fmadd_pd(vc3, ns2_1, _mm256_mul_pd(vs3_1, vleak));
            let ns4_1 = _mm256_fmadd_pd(vc4, ns3_1, _mm256_fnmadd_pd(vg2, vs5_1, _mm256_mul_pd(vs4_1, vleak)));
            let ns5_1 = _mm256_fmadd_pd(vc5, ns4_1, _mm256_mul_pd(vs5_1, vleak));
            let ns6_1 = _mm256_fmadd_pd(vc6, ns5_1, _mm256_fnmadd_pd(vg3, vs7_1, _mm256_mul_pd(vs6_1, vleak)));
            let ns7_1 = _mm256_fmadd_pd(vc7, ns6_1, _mm256_mul_pd(vs7_1, vleak));

            let sig_a0 = _mm256_fmadd_pd(va5, ns5_0, _mm256_fmadd_pd(va3, ns3_0, _mm256_fmadd_pd(va1, ns1_0, vud)));
            let sig_b0 = _mm256_fmadd_pd(va6, ns6_0, _mm256_fmadd_pd(va4, ns4_0, _mm256_mul_pd(va2, ns2_0)));
            let sigma_0 = _mm256_fmadd_pd(va7, ns7_0, _mm256_add_pd(sig_a0, sig_b0));

            let sig_a1 = _mm256_fmadd_pd(va5, ns5_1, _mm256_fmadd_pd(va3, ns3_1, _mm256_fmadd_pd(va1, ns1_1, vud)));
            let sig_b1 = _mm256_fmadd_pd(va6, ns6_1, _mm256_fmadd_pd(va4, ns4_1, _mm256_mul_pd(va2, ns2_1)));
            let sigma_1 = _mm256_fmadd_pd(va7, ns7_1, _mm256_add_pd(sig_a1, sig_b1));

            let vpen_0 = _mm256_mul_pd(vw_isi, vy_0);
            let vpen_1 = _mm256_mul_pd(vw_isi, vy_1);
            let ep_0 = _mm256_sub_pd(sigma_0, vone);
            let en_0 = _mm256_add_pd(sigma_0, vone);
            let vc_pos_0 = _mm256_add_pd(_mm256_fmadd_pd(ep_0, ep_0, vcost_0), _mm256_max_pd(_mm256_sub_pd(vzero, vpen_0), vzero));
            let vc_neg_0 = _mm256_add_pd(_mm256_fmadd_pd(en_0, en_0, vcost_0), _mm256_max_pd(vpen_0, vzero));

            let ep_1 = _mm256_sub_pd(sigma_1, vone);
            let en_1 = _mm256_add_pd(sigma_1, vone);
            let vc_pos_1 = _mm256_add_pd(_mm256_fmadd_pd(ep_1, ep_1, vcost_1), _mm256_max_pd(_mm256_sub_pd(vzero, vpen_1), vzero));
            let vc_neg_1 = _mm256_add_pd(_mm256_fmadd_pd(en_1, en_1, vcost_1), _mm256_max_pd(vpen_1, vzero));

            let mut vr_pos_0 = vc_pos_0;
            let mut vr_neg_0 = vc_neg_0;
            let mut vr_pos_1 = vc_pos_1;
            let mut vr_neg_1 = vc_neg_1;

            for ((w, b), free) in vt.iter().zip(vtb).zip(vfree) {
                let bvu = _mm256_mul_pd(b, vu);
                let qa0 = _mm256_fmadd_pd(w[6], ns7_0, _mm256_fmadd_pd(w[4], ns5_0, _mm256_fmadd_pd(w[2], ns3_0, _mm256_fmadd_pd(w[0], ns1_0, bvu))));
                let qb0 = _mm256_fmadd_pd(w[5], ns6_0, _mm256_fmadd_pd(w[3], ns4_0, _mm256_mul_pd(w[1], ns2_0)));
                let q0 = _mm256_add_pd(qa0, qb0);
                let qp0 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_sub_pd(q0, b)), free), vzero);
                let qn0 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_add_pd(q0, b)), free), vzero);
                vr_pos_0 = _mm256_fmadd_pd(qp0, qp0, vr_pos_0);
                vr_neg_0 = _mm256_fmadd_pd(qn0, qn0, vr_neg_0);

                let qa1 = _mm256_fmadd_pd(w[6], ns7_1, _mm256_fmadd_pd(w[4], ns5_1, _mm256_fmadd_pd(w[2], ns3_1, _mm256_fmadd_pd(w[0], ns1_1, bvu))));
                let qb1 = _mm256_fmadd_pd(w[5], ns6_1, _mm256_fmadd_pd(w[3], ns4_1, _mm256_mul_pd(w[1], ns2_1)));
                let q1 = _mm256_add_pd(qa1, qb1);
                let qp1 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_sub_pd(q1, b)), free), vzero);
                let qn1 = _mm256_max_pd(_mm256_sub_pd(_mm256_andnot_pd(vsign_mask, _mm256_add_pd(q1, b)), free), vzero);
                vr_pos_1 = _mm256_fmadd_pd(qp1, qp1, vr_pos_1);
                vr_neg_1 = _mm256_fmadd_pd(qn1, qn1, vr_neg_1);
            }

            _mm_storeu_si128(pos_lo.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_pos_0)));
            _mm_storeu_si128(pos_hi.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_pos_1)));
            _mm_storeu_si128(neg_lo.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_neg_0)));
            _mm_storeu_si128(neg_hi.as_mut_ptr() as *mut __m128i, _mm_castps_si128(_mm256_cvtpd_ps(vr_neg_1)));

            let w = select_top8_of_16_fast(pos_lo, pos_hi, neg_lo, neg_hi);
            let perm_lo = _mm256_setr_epi64x(
                LANE_PERM_64[w[0] & 3], LANE_PERM_64[w[1] & 3], LANE_PERM_64[w[2] & 3], LANE_PERM_64[w[3] & 3],
            );
            let perm_hi = _mm256_setr_epi64x(
                LANE_PERM_64[w[4] & 3], LANE_PERM_64[w[5] & 3], LANE_PERM_64[w[6] & 3], LANE_PERM_64[w[7] & 3],
            );
            let hi_lo = (((w[0] >> 2) & 1) | (((w[1] >> 2) & 1) << 1) | (((w[2] >> 2) & 1) << 2) | (((w[3] >> 2) & 1) << 3)) & 15;
            let hi_hi = (((w[4] >> 2) & 1) | (((w[5] >> 2) & 1) << 1) | (((w[6] >> 2) & 1) << 2) | (((w[7] >> 2) & 1) << 3)) & 15;
            let blend_lo = _mm256_loadu_pd(BLEND_HI_LUT[hi_lo].as_ptr());
            let blend_hi = _mm256_loadu_pd(BLEND_HI_LUT[hi_hi].as_ptr());

            (vs1_0, vs1_1) = permute8_pd(ns1_0, ns1_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs2_0, vs2_1) = permute8_pd(ns2_0, ns2_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs3_0, vs3_1) = permute8_pd(ns3_0, ns3_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs4_0, vs4_1) = permute8_pd(ns4_0, ns4_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs5_0, vs5_1) = permute8_pd(ns5_0, ns5_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs6_0, vs6_1) = permute8_pd(ns6_0, ns6_1, perm_lo, perm_hi, blend_lo, blend_hi);
            (vs7_0, vs7_1) = permute8_pd(ns7_0, ns7_1, perm_lo, perm_hi, blend_lo, blend_hi);

            let y_lo = (((w[0] & 8) == 0) as usize)
                | ((((w[1] & 8) == 0) as usize) << 1)
                | ((((w[2] & 8) == 0) as usize) << 2)
                | ((((w[3] & 8) == 0) as usize) << 3);
            let y_hi = (((w[4] & 8) == 0) as usize)
                | ((((w[5] & 8) == 0) as usize) << 1)
                | ((((w[6] & 8) == 0) as usize) << 2)
                | ((((w[7] & 8) == 0) as usize) << 3);
            vy_0 = _mm256_loadu_pd(Y_MASK_LUT[y_lo].as_ptr());
            vy_1 = _mm256_loadu_pd(Y_MASK_LUT[y_hi].as_ptr());

            let p0_full = w[0] & 7;
            let b0 = y_lo & 1;
            let head_flip = (b0 ^ ((prev_ymask >> p0_full) & 1)) as f64;
            prev_ymask = y_lo | (y_hi << 4);
            h_isi = (h_isi + k_isi * (head_flip - ISI_TARGET_TR_TRELLIS))
                .clamp(-ISI_MAX_H_TRELLIS, ISI_MAX_H_TRELLIS);

            let (vcp_0, vcp_1) = permute8_pd(vc_pos_0, vc_pos_1, perm_lo, perm_hi, blend_lo, blend_hi);
            let (vcn_0, vcn_1) = permute8_pd(vc_neg_0, vc_neg_1, perm_lo, perm_hi, blend_lo, blend_hi);
            let vcsel_0 = _mm256_blendv_pd(vcp_0, vcn_0, vy_0);
            let vcsel_1 = _mm256_blendv_pd(vcp_1, vcn_1, vy_1);

            let (vbp_0, vbp_1) = permute8_pd(
                _mm256_castsi256_pd(vbits_0), _mm256_castsi256_pd(vbits_1),
                perm_lo, perm_hi, blend_lo, blend_hi,
            );
            let vb0 = _mm256_castpd_si256(vbp_0);
            let vb1 = _mm256_castpd_si256(vbp_1);
            vbits_0 = _mm256_or_si256(
                _mm256_add_epi64(vb0, vb0),
                _mm256_loadu_si256(Y_BIT_LUT[y_lo].as_ptr() as *const __m256i),
            );
            vbits_1 = _mm256_or_si256(
                _mm256_add_epi64(vb1, vb1),
                _mm256_loadu_si256(Y_BIT_LUT[y_hi].as_ptr() as *const __m256i),
            );

            let vanc_0 = _mm256_castsi256_pd(_mm256_slli_epi64(vbits_0, (64 - EC_TRACEBACK) as i32));
            let vanc_1 = _mm256_castsi256_pd(_mm256_slli_epi64(vbits_1, (64 - EC_TRACEBACK) as i32));
            let out_bit = (_mm256_movemask_pd(vanc_0) & 1) as u8;
            byte_val |= out_bit << bit;

            let vanc0 = _mm256_permute4x64_pd(vanc_0, 0x00);
            vcost_0 = _mm256_blendv_pd(vcsel_0, vprune_cost, _mm256_xor_pd(vanc_0, vanc0));
            vcost_1 = _mm256_blendv_pd(vcsel_1, vprune_cost, _mm256_xor_pd(vanc_1, vanc0));
        }

        let m01 = _mm256_min_pd(vcost_0, vcost_1);
        let m = _mm256_min_pd(m01, _mm256_permute4x64_pd(m01, 0x4E));
        let base_c = _mm256_min_pd(m, _mm256_permute_pd(m, 0x5));
        vcost_0 = _mm256_max_pd(_mm256_sub_pd(vcost_0, base_c), vzero);
        vcost_1 = _mm256_max_pd(_mm256_sub_pd(vcost_1, base_c), vzero);

        let mut ov0 = vzero;
        let mut ov1 = vzero;
        for (v0, v1) in [
            (vs1_0, vs1_1), (vs2_0, vs2_1), (vs3_0, vs3_1), (vs4_0, vs4_1),
            (vs5_0, vs5_1), (vs6_0, vs6_1), (vs7_0, vs7_1),
        ] {
            ov0 = _mm256_or_pd(ov0, _mm256_cmp_pd(_mm256_andnot_pd(vsign_mask, v0), vlimit, _CMP_NLE_UQ));
            ov1 = _mm256_or_pd(ov1, _mm256_cmp_pd(_mm256_andnot_pd(vsign_mask, v1), vlimit, _CMP_NLE_UQ));
        }
        ov0 = _mm256_and_pd(ov0, _mm256_cmp_pd(vcost_0, vprune_cost, _CMP_NGE_UQ));
        ov1 = _mm256_and_pd(ov1, _mm256_cmp_pd(vcost_1, vprune_cost, _CMP_NGE_UQ));
        if (_mm256_movemask_pd(ov0) | _mm256_movemask_pd(ov1)) != 0 {
            vs1_0 = vzero; vs2_0 = vzero; vs3_0 = vzero; vs4_0 = vzero;
            vs5_0 = vzero; vs6_0 = vzero; vs7_0 = vzero;
            vs1_1 = vzero; vs2_1 = vzero; vs3_1 = vzero; vs4_1 = vzero;
            vs5_1 = vzero; vs6_1 = vzero; vs7_1 = vzero;
            vcost_0 = _mm256_setr_pd(0.0, 1e20, 1e20, 1e20);
            vcost_1 = vprune_cost;
            h_isi = 0.0;
        }
        ch_out[byte_idx] = byte_val;
    }

    if use_fast_gauss {
        ditherer.rng = rng;
        ditherer.prev_gauss = prev_gauss;
        ditherer.prev_gauss2 = prev_gauss2;
    }
    ditherer.isi_h = h_isi;

    let mut a1 = [0.0f64; 8]; let mut a2 = [0.0f64; 8]; let mut a3 = [0.0f64; 8];
    let mut a4 = [0.0f64; 8]; let mut a5 = [0.0f64; 8]; let mut a6 = [0.0f64; 8];
    let mut a7 = [0.0f64; 8]; let mut ay = [0.0f64; 8]; let mut ac = [0.0f64; 8]; let mut ab = [0u64; 8];
    _mm256_storeu_pd(a1.as_mut_ptr(), vs1_0); _mm256_storeu_pd(a1.as_mut_ptr().add(4), vs1_1);
    _mm256_storeu_pd(a2.as_mut_ptr(), vs2_0); _mm256_storeu_pd(a2.as_mut_ptr().add(4), vs2_1);
    _mm256_storeu_pd(a3.as_mut_ptr(), vs3_0); _mm256_storeu_pd(a3.as_mut_ptr().add(4), vs3_1);
    _mm256_storeu_pd(a4.as_mut_ptr(), vs4_0); _mm256_storeu_pd(a4.as_mut_ptr().add(4), vs4_1);
    _mm256_storeu_pd(a5.as_mut_ptr(), vs5_0); _mm256_storeu_pd(a5.as_mut_ptr().add(4), vs5_1);
    _mm256_storeu_pd(a6.as_mut_ptr(), vs6_0); _mm256_storeu_pd(a6.as_mut_ptr().add(4), vs6_1);
    _mm256_storeu_pd(a7.as_mut_ptr(), vs7_0); _mm256_storeu_pd(a7.as_mut_ptr().add(4), vs7_1);
    _mm256_storeu_pd(ay.as_mut_ptr(), vy_0); _mm256_storeu_pd(ay.as_mut_ptr().add(4), vy_1);
    _mm256_storeu_pd(ac.as_mut_ptr(), vcost_0); _mm256_storeu_pd(ac.as_mut_ptr().add(4), vcost_1);
    _mm256_storeu_si256(ab.as_mut_ptr() as *mut __m256i, vbits_0);
    _mm256_storeu_si256(ab.as_mut_ptr().add(4) as *mut __m256i, vbits_1);
    for k in 0..8 {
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
fn normalize_or_restart_beam5<const N: usize>(beam: &mut [TrellisPath5; N]) -> bool {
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
    diverged
}

/// Re-zeroes the path costs and restarts the integrators once a path has diverged.
///
/// A diverged high-order loop never settles by itself: limiting its states only traps it in a loud
/// limit cycle, which goes on even when the input is silent.
#[inline(always)]
fn normalize_or_restart_beam7<const N: usize>(beam: &mut [TrellisPath7; N]) -> bool {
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
    diverged
}

#[cfg(test)]
mod tests {
    use super::*;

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
        for order in [5u8, 7, 55, 72, 75] {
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
        assert!(render(50) == render(55));
        for retired in [70, 78, 79] {
            assert!(render(retired) == render(75), "{retired}");
        }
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

    /// SNR at -6 dBFS and -40 dBFS, about 2 dB below what the tuned coefficients reach.
    #[test]
    fn test_ultra_keeps_its_low_noise_at_every_rate() {
        for (rate, blocks, limits) in [
            (2_822_400u32, 4usize, [(55u8, [132.0, 98.0]), (75, [159.0, 126.0])]),
            (5_644_800, 8, [(55, [165.0, 132.0]), (75, [203.0, 171.0])]),
            (11_289_600, 8, [(55, [198.0, 165.0]), (75, [249.0, 216.0])]),
            (22_579_200, 8, [(55, [232.0, 198.0]), (75, [292.0, 258.0])]),
        ] {
            for (order, [loud, quiet]) in limits {
                for (amp, limit) in [(0.5, loud), (0.01, quiet)] {
                    let (snr, _, _, _, _) = eval_dsd_20khz_snr_and_isi(order, rate, blocks, amp);
                    assert!(snr > limit, "{rate} order {order} amp {amp}: {snr:.2} dB");
                }
            }
        }
    }

    #[test]
    fn test_ultra_stays_stable_at_high_level() {
        for (rate, blocks) in [(2_822_400u32, 4usize), (5_644_800, 8), (11_289_600, 8), (22_579_200, 8)] {
            // -3 dBFS (0.7079): bit-transparent across all modulators with zero soft-knee compression
            for order in [5u8, 7, 55, 72, 75] {
                let (snr_hi, _, _, _, _) = eval_dsd_20khz_snr_and_isi(order, rate, blocks, 0.707946);
                assert!(snr_hi > 115.0, "{rate} order {order} at -3 dBFS: {snr_hi:.2} dB");
            }
            // 0 dBFS (1.0): soft-knee bounds peak cleanly without instability (SNDR ~20 dB from soft-knee harmonics)
            let (snr_0db, _, _, _, _) = eval_dsd_20khz_snr_and_isi(75, rate, blocks, 1.0);
            assert!(snr_0db > 15.0, "{rate} EC-7 at 0 dBFS: {snr_0db:.2} dB");
        }
    }
}
