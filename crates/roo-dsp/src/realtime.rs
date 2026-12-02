use serde::{Deserialize, Serialize};

use crate::dither::DitherType;
use crate::dsd::{get_dsd_rate, DsdModulator};
use crate::fir::{
    build_fir_phases, build_gauss_filter, build_poly_ext2_filter, build_precise_linear_filter,
    build_smooth_min_filter, polyphase_dot_product, PolyphaseBank,
};

const DSD_LEAD_PAD: usize = 8;
const DSD_TAIL_PAD: usize = 10;

fn default_dsd_order() -> u8 {
    5
}

/// Shared configuration for real-time streaming DSP (AirPlay receiver, WASAPI capture, etc.).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeDspConfig {
    pub enabled: bool,
    pub target_rate: u32,
    pub filter_name: String,
    pub headroom_db: f64,
    #[serde(default)]
    pub dsd_mode: String,
    #[serde(default = "default_dsd_order")]
    pub dsd_order: u8,
}

impl Default for RealtimeDspConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            target_rate: 44_100,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: String::new(),
            dsd_order: 5,
        }
    }
}

/// Stateful 4-point Catmull-Rom cubic Hermite resampler for continuous stereo `f64` chunks.
pub struct StreamingHermiteResampler {
    in_rate: u32,
    out_rate: u32,
    step: f64,
    pos: f64,
    hist_l: Vec<f64>,
    hist_r: Vec<f64>,
}

impl StreamingHermiteResampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        let ir = in_rate.max(8000);
        let or = out_rate.max(8000);
        Self {
            in_rate: ir,
            out_rate: or,
            step: ir as f64 / or as f64,
            pos: 1.0,
            hist_l: vec![0.0, 0.0, 0.0],
            hist_r: vec![0.0, 0.0, 0.0],
        }
    }

    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }

    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    pub fn reset(&mut self) {
        self.pos = 1.0;
        self.hist_l.resize(3, 0.0);
        self.hist_l.fill(0.0);
        self.hist_r.resize(3, 0.0);
        self.hist_r.fill(0.0);
    }

    #[inline(always)]
    fn hermite4(y0: f64, y1: f64, y2: f64, y3: f64, mu: f64) -> f64 {
        let mu2 = mu * mu;
        let a0 = -0.5 * y0 + 1.5 * y1 - 1.5 * y2 + 0.5 * y3;
        let a1 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
        let a2 = -0.5 * y0 + 0.5 * y2;
        let a3 = y1;
        ((a0 * mu + a1) * mu2) + (a2 * mu + a3)
    }

    pub fn process(&mut self, in_l: &[f64], in_r: &[f64], out_l: &mut Vec<f64>, out_r: &mut Vec<f64>) {
        let n = in_l.len().min(in_r.len());
        if n == 0 {
            return;
        }
        if self.in_rate == self.out_rate {
            out_l.extend_from_slice(&in_l[..n]);
            out_r.extend_from_slice(&in_r[..n]);
            return;
        }

        self.hist_l.extend_from_slice(&in_l[..n]);
        self.hist_r.extend_from_slice(&in_r[..n]);

        let len = self.hist_l.len();
        while self.pos + 2.0 < len as f64 {
            let idx = self.pos.floor() as usize;
            let mu = self.pos - idx as f64;
            let sl = Self::hermite4(
                self.hist_l[idx - 1],
                self.hist_l[idx],
                self.hist_l[idx + 1],
                self.hist_l[idx + 2],
                mu,
            );
            let sr = Self::hermite4(
                self.hist_r[idx - 1],
                self.hist_r[idx],
                self.hist_r[idx + 1],
                self.hist_r[idx + 2],
                mu,
            );
            out_l.push(sl);
            out_r.push(sr);
            self.pos += self.step;
        }

        let consumed = (self.pos.floor() as usize).saturating_sub(1);
        if consumed > 0 && consumed < len {
            self.hist_l.drain(..consumed);
            self.hist_r.drain(..consumed);
            self.pos -= consumed as f64;
        }
    }
}

/// Unified real-time polyphase FIR upsampler + optional Sigma-Delta DSD modulator.
///
/// Reuses precomputed FIR polyphase banks directly and maintains internal scratch buffers
/// so continuous packet processing avoids per-packet heap allocations.
pub struct RealtimeDspPipeline {
    factor: usize,
    input_rate: u32,
    output_rate: u32,
    dsd_rate: u32,
    headroom_gain: f64,
    pre_resampler: Option<StreamingHermiteResampler>,
    bank: Option<PolyphaseBank>,
    hist_l: Vec<f64>,
    hist_r: Vec<f64>,
    max_taps: usize,
    dsd_mod: Option<DsdModulator>,
    dsd_stage2_ratio: usize,
    dsd_samples_per_block: usize,
    s1_buf_l: Vec<f64>,
    s1_buf_r: Vec<f64>,
    scratch_pre_l: Vec<f64>,
    scratch_pre_r: Vec<f64>,
    scratch_pad_l: Vec<f64>,
    scratch_pad_r: Vec<f64>,
    scratch_s1_l: Vec<f64>,
    scratch_s1_r: Vec<f64>,
}

impl RealtimeDspPipeline {
    /// Compute `(output_rate, dsd_rate, stage1_factor, need_pre_resample)` for a given input rate.
    pub fn compute_rates(input_rate: u32, cfg: &RealtimeDspConfig) -> (u32, u32, usize, bool) {
        let base_in = input_rate.max(8000);
        let dsd_rate = if cfg.enabled && !cfg.dsd_mode.trim().is_empty() {
            get_dsd_rate(cfg.dsd_mode.trim())
        } else {
            0
        };
        if dsd_rate > 0 {
            let direct_factor = if 352_800 % base_in == 0 {
                352_800 / base_in
            } else {
                0
            };
            if matches!(direct_factor, 1 | 2 | 4 | 8) {
                return (352_800, dsd_rate, direct_factor as usize, false);
            }
            return (352_800, dsd_rate, 8, true);
        }

        if !cfg.enabled || cfg.target_rate <= base_in {
            return (base_in, 0, 1, false);
        }

        let target = cfg.target_rate.min(384_000);
        let raw_factor = ((target as f64) / (base_in as f64)).round() as u32;
        let candidates = [8u32, 4, 2, 1];
        let mut chosen = 1u32;
        for f in candidates {
            if raw_factor >= f && base_in.saturating_mul(f) <= 384_000 {
                chosen = f;
                break;
            }
        }
        (base_in.saturating_mul(chosen), 0, chosen as usize, false)
    }

    pub fn new(input_rate: u32, cfg: &RealtimeDspConfig) -> Self {
        let base_in = input_rate.max(8000);
        let (output_rate, dsd_rate, factor, need_pre_resample) = Self::compute_rates(base_in, cfg);
        let headroom_gain = if cfg.enabled {
            10.0f64.powf(cfg.headroom_db.clamp(-12.0, 0.0) / 20.0)
        } else {
            1.0
        };

        let pre_resampler = if need_pre_resample {
            Some(StreamingHermiteResampler::new(base_in, 44_100))
        } else {
            None
        };
        let stage1_in_rate = if need_pre_resample { 44_100 } else { base_in };

        let (dsd_mod, dsd_stage2_ratio, dsd_samples_per_block, s1_buf_l, s1_buf_r) = if dsd_rate > 0 {
            let mut m = DsdModulator::new(cfg.dsd_order, &cfg.filter_name, DitherType::Tpdf, None);
            m.set_dsd_rate(dsd_rate);
            let s2_ratio = (dsd_rate / output_rate).max(1) as usize;
            let spb = (32_768 / s2_ratio).max(1);
            (
                Some(m),
                s2_ratio,
                spb,
                vec![0.0f64; DSD_LEAD_PAD],
                vec![0.0f64; DSD_LEAD_PAD],
            )
        } else {
            (None, 0, 0, Vec::new(), Vec::new())
        };

        if factor <= 1 {
            return Self {
                factor: 1,
                input_rate: base_in,
                output_rate,
                dsd_rate,
                headroom_gain,
                pre_resampler,
                bank: None,
                hist_l: Vec::new(),
                hist_r: Vec::new(),
                max_taps: 0,
                dsd_mod,
                dsd_stage2_ratio,
                dsd_samples_per_block,
                s1_buf_l,
                s1_buf_r,
                scratch_pre_l: Vec::new(),
                scratch_pre_r: Vec::new(),
                scratch_pad_l: Vec::new(),
                scratch_pad_r: Vec::new(),
                scratch_s1_l: Vec::new(),
                scratch_s1_r: Vec::new(),
            };
        }

        let fs_out = output_rate as f64;
        let fs_in = stage1_in_rate as f64;
        let mut fir = match cfg.filter_name.to_ascii_lowercase().as_str() {
            s if s.contains("ext2") || s.contains("ext3") => build_poly_ext2_filter(fs_out, fs_in),
            s if s.contains("precise") || s.contains("linear") => build_precise_linear_filter(fs_out, fs_in),
            s if s.contains("smooth") => build_smooth_min_filter(fs_out, fs_in),
            _ => build_gauss_filter(fs_out, fs_in, true),
        };
        let bank = fir.poly_phases.take().or_else(|| build_fir_phases(&fir));
        let max_taps = bank
            .as_ref()
            .map(|b| b.entries.iter().map(|e| e.t).max().unwrap_or(0))
            .unwrap_or(0);

        Self {
            factor,
            input_rate: base_in,
            output_rate,
            dsd_rate,
            headroom_gain,
            pre_resampler,
            bank,
            hist_l: vec![0.0f64; max_taps],
            hist_r: vec![0.0f64; max_taps],
            max_taps,
            dsd_mod,
            dsd_stage2_ratio,
            dsd_samples_per_block,
            s1_buf_l,
            s1_buf_r,
            scratch_pre_l: Vec::with_capacity(if need_pre_resample { 2048 } else { 0 }),
            scratch_pre_r: Vec::with_capacity(if need_pre_resample { 2048 } else { 0 }),
            scratch_pad_l: Vec::with_capacity(max_taps + 2048),
            scratch_pad_r: Vec::with_capacity(max_taps + 2048),
            scratch_s1_l: Vec::with_capacity(if dsd_rate == 0 { 4096 } else { 0 }),
            scratch_s1_r: Vec::with_capacity(if dsd_rate == 0 { 4096 } else { 0 }),
        }
    }

    pub fn input_rate(&self) -> u32 {
        self.input_rate
    }

    pub fn output_rate(&self) -> u32 {
        self.output_rate
    }

    pub fn dsd_rate(&self) -> u32 {
        self.dsd_rate
    }

    pub fn headroom_gain(&self) -> f64 {
        self.headroom_gain
    }

    pub fn reset(&mut self) {
        self.hist_l.fill(0.0);
        self.hist_r.fill(0.0);
        if let Some(pre) = self.pre_resampler.as_mut() {
            pre.reset();
        }
        if let Some(m) = self.dsd_mod.as_mut() {
            m.reset_state();
            self.s1_buf_l.clear();
            self.s1_buf_l.resize(DSD_LEAD_PAD, 0.0);
            self.s1_buf_r.clear();
            self.s1_buf_r.resize(DSD_LEAD_PAD, 0.0);
        }
    }

    /// Process input stereo `f64` frames into either 24-bit PCM or interleaved 4096-byte DSF blocks.
    pub fn process_to_output(&mut self, in_l: &[f64], in_r: &[f64], volume_gain: f64) -> Vec<u8> {
        let n = in_l.len().min(in_r.len());
        if n == 0 {
            return Vec::new();
        }

        if self.dsd_mod.is_none() || self.dsd_rate == 0 {
            return self.process_to_pcm24(&in_l[..n], &in_r[..n], volume_gain);
        }

        let total_gain = self.headroom_gain * volume_gain;
        if let Some(pre) = self.pre_resampler.as_mut() {
            self.scratch_pre_l.clear();
            self.scratch_pre_r.clear();
            pre.process(&in_l[..n], &in_r[..n], &mut self.scratch_pre_l, &mut self.scratch_pre_r);
            if self.scratch_pre_l.is_empty() {
                return Vec::new();
            }
            upsample_stage1_f64(
                self.factor,
                self.bank.as_ref(),
                self.max_taps,
                &mut self.hist_l,
                &mut self.hist_r,
                &mut self.scratch_pad_l,
                &mut self.scratch_pad_r,
                &self.scratch_pre_l,
                &self.scratch_pre_r,
                total_gain,
                &mut self.s1_buf_l,
                &mut self.s1_buf_r,
            );
        } else {
            upsample_stage1_f64(
                self.factor,
                self.bank.as_ref(),
                self.max_taps,
                &mut self.hist_l,
                &mut self.hist_r,
                &mut self.scratch_pad_l,
                &mut self.scratch_pad_r,
                &in_l[..n],
                &in_r[..n],
                total_gain,
                &mut self.s1_buf_l,
                &mut self.s1_buf_r,
            );
        }

        let avail = self.s1_buf_l.len().saturating_sub(DSD_LEAD_PAD + DSD_TAIL_PAD);
        let n_blocks = avail / self.dsd_samples_per_block;
        if n_blocks == 0 {
            return Vec::new();
        }

        let mut out_bytes = vec![0u8; n_blocks * 8192];
        let s2_ratio = self.dsd_stage2_ratio;
        let inv_ratio = 1.0 / s2_ratio as f64;
        if let Some(m) = self.dsd_mod.as_mut() {
            m.run_blocks(
                &self.s1_buf_l,
                &self.s1_buf_r,
                self.s1_buf_l.len(),
                DSD_LEAD_PAD * s2_ratio,
                n_blocks,
                inv_ratio,
                &mut out_bytes,
            );
        }
        let consumed = n_blocks * self.dsd_samples_per_block;
        self.s1_buf_l.drain(..consumed);
        self.s1_buf_r.drain(..consumed);
        out_bytes
    }

    /// Upsample stereo `f64` input frames and pack as 24-bit signed little-endian stereo PCM.
    pub fn process_to_pcm24(&mut self, in_l: &[f64], in_r: &[f64], volume_gain: f64) -> Vec<u8> {
        let n = in_l.len().min(in_r.len());
        if n == 0 {
            return Vec::new();
        }

        let total_gain = self.headroom_gain * volume_gain;
        self.scratch_s1_l.clear();
        self.scratch_s1_r.clear();

        if let Some(pre) = self.pre_resampler.as_mut() {
            self.scratch_pre_l.clear();
            self.scratch_pre_r.clear();
            pre.process(&in_l[..n], &in_r[..n], &mut self.scratch_pre_l, &mut self.scratch_pre_r);
            if self.scratch_pre_l.is_empty() {
                return Vec::new();
            }
            upsample_stage1_f64(
                self.factor,
                self.bank.as_ref(),
                self.max_taps,
                &mut self.hist_l,
                &mut self.hist_r,
                &mut self.scratch_pad_l,
                &mut self.scratch_pad_r,
                &self.scratch_pre_l,
                &self.scratch_pre_r,
                total_gain,
                &mut self.scratch_s1_l,
                &mut self.scratch_s1_r,
            );
        } else {
            upsample_stage1_f64(
                self.factor,
                self.bank.as_ref(),
                self.max_taps,
                &mut self.hist_l,
                &mut self.hist_r,
                &mut self.scratch_pad_l,
                &mut self.scratch_pad_r,
                &in_l[..n],
                &in_r[..n],
                total_gain,
                &mut self.scratch_s1_l,
                &mut self.scratch_s1_r,
            );
        }

        let mut out_bytes = Vec::with_capacity(self.scratch_s1_l.len() * 6);
        for i in 0..self.scratch_s1_l.len() {
            push_pcm24_sample(&mut out_bytes, self.scratch_s1_l[i]);
            push_pcm24_sample(&mut out_bytes, self.scratch_s1_r[i]);
        }
        out_bytes
    }
}

#[allow(clippy::too_many_arguments)]
fn upsample_stage1_f64(
    factor: usize,
    bank: Option<&PolyphaseBank>,
    max_taps: usize,
    hist_l: &mut [f64],
    hist_r: &mut [f64],
    pad_l: &mut Vec<f64>,
    pad_r: &mut Vec<f64>,
    in_l: &[f64],
    in_r: &[f64],
    total_gain: f64,
    out_l: &mut Vec<f64>,
    out_r: &mut Vec<f64>,
) {
    let n = in_l.len().min(in_r.len());
    if n == 0 {
        return;
    }
    let Some(bank) = bank.filter(|_| factor > 1 && max_taps > 0) else {
        out_l.reserve(n);
        out_r.reserve(n);
        for i in 0..n {
            out_l.push(in_l[i] * total_gain);
            out_r.push(in_r[i] * total_gain);
        }
        return;
    };

    let pad = max_taps;
    pad_l.clear();
    pad_r.clear();
    pad_l.reserve(pad + n);
    pad_r.reserve(pad + n);
    pad_l.extend_from_slice(hist_l);
    pad_l.extend_from_slice(&in_l[..n]);
    pad_r.extend_from_slice(hist_r);
    pad_r.extend_from_slice(&in_r[..n]);

    out_l.reserve(n * factor);
    out_r.reserve(n * factor);

    for i in 0..n {
        let base = pad + i;
        for phi in 0..factor {
            let entry = &bank.entries[phi];
            let t = entry.t;
            if t == 0 || base + 1 < t {
                out_l.push(0.0);
                out_r.push(0.0);
                continue;
            }
            let start = base + 1 - t;
            let sl = polyphase_dot_product(&pad_l[start..start + t], &entry.g) * total_gain;
            let sr = polyphase_dot_product(&pad_r[start..start + t], &entry.g) * total_gain;
            out_l.push(sl);
            out_r.push(sr);
        }
    }

    let keep_start = pad_l.len() - pad;
    hist_l.copy_from_slice(&pad_l[keep_start..]);
    hist_r.copy_from_slice(&pad_r[keep_start..]);
}

#[inline(always)]
pub fn push_pcm24_sample(out: &mut Vec<u8>, v: f64) {
    let clamped = v.clamp(-1.0, 0.99999988);
    let q = (clamped * 8_388_607.0).round() as i32;
    let b = q.to_le_bytes();
    out.push(b[0]);
    out.push(b[1]);
    out.push(b[2]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_realtime_pipeline_44k1_to_176k4_pcm() {
        let cfg = RealtimeDspConfig {
            enabled: true,
            target_rate: 176_400,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: String::new(),
            dsd_order: 5,
        };
        let mut dsp = RealtimeDspPipeline::new(44_100, &cfg);
        assert_eq!(dsp.input_rate(), 44_100);
        assert_eq!(dsp.output_rate(), 176_400);
        assert_eq!(dsp.dsd_rate(), 0);
        let in_l: Vec<f64> = (0..352)
            .map(|i| 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 44_100.0).sin())
            .collect();
        let pcm24 = dsp.process_to_pcm24(&in_l, &in_l, 1.0);
        assert_eq!(pcm24.len(), 352 * 4 * 6);
        assert!(pcm24.iter().any(|&b| b != 0));
    }

    #[test]
    fn test_realtime_pipeline_48k_to_192k_pcm() {
        let cfg = RealtimeDspConfig {
            enabled: true,
            target_rate: 192_000,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: String::new(),
            dsd_order: 5,
        };
        let mut dsp = RealtimeDspPipeline::new(48_000, &cfg);
        assert_eq!(dsp.input_rate(), 48_000);
        assert_eq!(dsp.output_rate(), 192_000);
        let in_l = vec![0.25f64; 480];
        let in_r = vec![-0.25f64; 480];
        let out = dsp.process_to_output(&in_l, &in_r, 1.0);
        assert_eq!(out.len(), 1920 * 6);
    }

    #[test]
    fn test_realtime_pipeline_48k_to_dsd64() {
        let cfg = RealtimeDspConfig {
            enabled: true,
            target_rate: 352_800,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: "dsd64".to_string(),
            dsd_order: 5,
        };
        let mut dsp = RealtimeDspPipeline::new(48_000, &cfg);
        assert_eq!(dsp.output_rate(), 352_800);
        assert_eq!(dsp.dsd_rate(), 2_822_400);

        let mut total_bytes = 0usize;
        for _ in 0..15 {
            let in_l = vec![0.2f64; 480];
            let in_r = vec![-0.2f64; 480];
            let out = dsp.process_to_output(&in_l, &in_r, 1.0);
            assert_eq!(out.len() % 8192, 0);
            total_bytes += out.len();
        }
        assert!(total_bytes >= 8192);
    }

    #[test]
    fn test_realtime_pipeline_44k1_to_dsd256_and_reset() {
        let cfg = RealtimeDspConfig {
            enabled: true,
            target_rate: 352_800,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: "dsd256".to_string(),
            dsd_order: 5,
        };
        let mut dsp = RealtimeDspPipeline::new(44_100, &cfg);
        assert_eq!(dsp.dsd_rate(), 11_289_600);
        let in_l: Vec<f64> = (0..352)
            .map(|i| 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 44_100.0).sin())
            .collect();
        let out = dsp.process_to_output(&in_l, &in_l, 1.0);
        assert!(out.len() >= 8192);
        assert_eq!(out.len() % 8192, 0);

        dsp.reset();
        let out_after_reset = dsp.process_to_output(&in_l, &in_l, 1.0);
        assert!(out_after_reset.len() >= 8192);
        assert_eq!(out_after_reset.len() % 8192, 0);
    }
}
