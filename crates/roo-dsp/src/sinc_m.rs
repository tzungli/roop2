use std::collections::HashMap;
use std::f64::consts::PI;
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use rustfft::{num_complex::Complex, Fft, FftPlanner};

const _: () = assert!(std::mem::size_of::<Complex<f64>>() == 16);

#[cfg(target_arch = "x86_64")]
#[cfg_attr(all(target_feature = "avx2", target_feature = "fma"), inline(always))]
#[cfg_attr(not(all(target_feature = "avx2", target_feature = "fma")), target_feature(enable = "avx2,fma"))]
unsafe fn complex_mul_slice_avx2_fma(x: &[Complex<f64>], h: &[Complex<f64>], out: &mut [Complex<f64>]) {
    use std::arch::x86_64::*;
    let n = x.len().min(h.len()).min(out.len());
    let px = x.as_ptr() as *const f64;
    let ph = h.as_ptr() as *const f64;
    let po = out.as_mut_ptr() as *mut f64;

    let mut idx = 0usize; // in Complex elements (2 f64 per Complex)
    while idx + 4 <= n {
        let f = idx * 2;
        let vx0 = _mm256_loadu_pd(px.add(f));
        let vh0 = _mm256_loadu_pd(ph.add(f));
        let xr0 = _mm256_movedup_pd(vx0);
        let xi0 = _mm256_unpackhi_pd(vx0, vx0);
        let prod0 = _mm256_mul_pd(xi0, _mm256_permute_pd::<0x5>(vh0));
        let res0 = _mm256_fmaddsub_pd(xr0, vh0, prod0);
        _mm256_storeu_pd(po.add(f), res0);

        let vx1 = _mm256_loadu_pd(px.add(f + 4));
        let vh1 = _mm256_loadu_pd(ph.add(f + 4));
        let xr1 = _mm256_movedup_pd(vx1);
        let xi1 = _mm256_unpackhi_pd(vx1, vx1);
        let prod1 = _mm256_mul_pd(xi1, _mm256_permute_pd::<0x5>(vh1));
        let res1 = _mm256_fmaddsub_pd(xr1, vh1, prod1);
        _mm256_storeu_pd(po.add(f + 4), res1);

        idx += 4;
    }
    if idx + 2 <= n {
        let f = idx * 2;
        let vx = _mm256_loadu_pd(px.add(f));
        let vh = _mm256_loadu_pd(ph.add(f));
        let xr = _mm256_movedup_pd(vx);
        let xi = _mm256_unpackhi_pd(vx, vx);
        let prod = _mm256_mul_pd(xi, _mm256_permute_pd::<0x5>(vh));
        _mm256_storeu_pd(po.add(f), _mm256_fmaddsub_pd(xr, vh, prod));
        idx += 2;
    }
    while idx < n {
        out[idx] = x[idx] * h[idx];
        idx += 1;
    }
}

#[inline(always)]
fn complex_mul_slice(x: &[Complex<f64>], h: &[Complex<f64>], out: &mut [Complex<f64>]) {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2", target_feature = "fma"))]
    {
        unsafe { complex_mul_slice_avx2_fma(x, h, out); }
        return;
    }
    #[cfg(all(target_arch = "x86_64", not(all(target_feature = "avx2", target_feature = "fma"))))]
    {
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            unsafe { complex_mul_slice_avx2_fma(x, h, out); }
            return;
        }
    }
    #[allow(unreachable_code)]
    {
        let n = x.len().min(h.len()).min(out.len());
        let mut i = 0usize;
        while i + 4 <= n {
            out[i] = x[i] * h[i];
            out[i + 1] = x[i + 1] * h[i + 1];
            out[i + 2] = x[i + 2] * h[i + 2];
            out[i + 3] = x[i + 3] * h[i + 3];
            i += 4;
        }
        while i < n {
            out[i] = x[i] * h[i];
            i += 1;
        }
    }
}

use crate::fir::{
    bessel_i0, build_fir_phases_exact, fir_sample, polyphase_dot_product_stereo, FirFilter,
};

/// Build a dedicated high-precision Kaiser-18 rational polyphase Stage-2 filter for
/// cross-family non-integer `SincMFftResampler` upsampling (`> -175 dB` stopband, `0.0000 dB` audio passband).
fn build_stage2_rational_filter(fs_out: f64, s1_rate: f64) -> FirFilter {
    let ratio = fs_out / s1_rate;
    let integer_ratio = (ratio - ratio.round()).abs() < 1e-9;
    let s = if integer_ratio { 1 } else { 32 };

    let as_db = 195.0;
    let beta = 0.1102 * (as_db - 8.7);
    let fc = (0.30 * s1_rate).min(0.47 * fs_out);
    let l_in = 96i32;
    // Keep at least 64 half-taps (129 total) so small non-integer ratios like 44.1k->48k maintain flat passband to 20kHz
    let l = (l_in as f64 * ratio).round().max(64.0) as i32;

    let i0_beta = bessel_i0(beta);
    let half = l * s as i32;
    let n = (2 * half + 2) as usize;
    let mut h = vec![0.0; n];

    let tap_fn = |t: f64| -> f64 {
        if t.abs() > l as f64 {
            return 0.0;
        }
        let x = 2.0 * fc * t / fs_out;
        let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
        let u = t / l as f64;
        let w = bessel_i0(beta * (0.0f64.max(1.0 - u * u)).sqrt()) / i0_beta;
        (2.0 * fc / fs_out) * sinc * w
    };

    for j in -half..=half {
        h[(j + half) as usize] = tap_fn(j as f64 / s as f64);
    }

    let sum: f64 = h[..n - 1].iter().sum();
    let g = if sum.abs() > 1e-12 { ratio * s as f64 / sum } else { 1.0 };
    for x in &mut h {
        *x *= g;
    }

    let mut filter = FirFilter {
        h,
        s,
        lo: -l,
        hi: l,
        ratio,
        integer_ratio,
        fs_out,
        src_rate: s1_rate,
        minimum_phase: false,
        taps: (2 * half + 1) as usize,
        poly_phases: None,
    };
    filter.poly_phases = build_fir_phases_exact(fs_out, s1_rate, -l, l, &tap_fn);
    filter
}

/// Half-length of each polyphase branch in input-rate samples for `sinc-M`.
/// Total taps per phase = 2 * 32767 + 1 = 65,535.
/// At 16x oversampling (e.g. 44.1k -> 705.6k), total prototype length = 1,048,545 (~1 Million taps).
pub const SINC_M_HALF_IN: i32 = 32767;
pub const SINC_M_TAPS_PER_PHASE: usize = (2 * SINC_M_HALF_IN + 1) as usize;
pub const SINC_M_BLOCK_IN: usize = 65536;
pub const SINC_M_FFT_SIZE: usize = 131072; // 2 * SINC_M_BLOCK_IN > (T - 1) + B
const SINC_M_AS_DB: f64 = 175.0;
const SINC_M_FC_RATIO: f64 = 0.4994; // 22,023.5 Hz at 44.1 kHz (flat to 22.00 kHz, < -175 dB at 22.05 kHz)

/// Half-length of each polyphase branch in input-rate samples for `sinc-L`.
/// Total taps per phase = 2 * 65535 + 1 = 131,071 (matching HQPlayer `131,070 × ratio`).
/// At 16x oversampling (e.g. 44.1k -> 705.6k), total prototype length = 2,097,121 (~2.1 Million taps).
pub const SINC_L_HALF_IN: i32 = 65535;
pub const SINC_L_TAPS_PER_PHASE: usize = (2 * SINC_L_HALF_IN + 1) as usize;
pub const SINC_L_BLOCK_IN: usize = 131072;
pub const SINC_L_FFT_SIZE: usize = 262144; // 2 * SINC_L_BLOCK_IN > (T - 1) + B
const SINC_L_AS_DB: f64 = 180.0;
const SINC_L_FC_RATIO: f64 = 0.4997; // 22,036.8 Hz at 44.1 kHz (flat to 22.02 kHz, < -180 dB at 22.05 kHz)

/// Half-length of each polyphase branch in input-rate samples for `poly-sinc-ext3 (apod)`.
/// Total taps per phase = 2 * 2048 + 1 = 4,097 (16,385 taps at 4x, 65,537 taps at 16x).
pub const POLY_EXT3_HALF_IN: i32 = 2048;
pub const POLY_EXT3_TAPS_PER_PHASE: usize = (2 * POLY_EXT3_HALF_IN + 1) as usize;
pub const POLY_EXT3_BLOCK_IN: usize = 8192;
pub const POLY_EXT3_FFT_SIZE: usize = 16384; // 2 * 8192 > 4096 + 8192
const POLY_EXT3_AS_DB: f64 = 195.0;
const POLY_EXT3_FC_RATIO: f64 = 0.4820; // Apodizing cutoff: flat to 21.00 kHz, -210.4 dB at 21.60 kHz (-229.1 dB at 22.05 kHz)

/// Half-length of each polyphase branch in input-rate samples for `poly-sinc-gauss-xla (apod)`.
/// Total taps per phase = 2 * 2048 + 1 = 4,097 (16,385 taps at 4x, 65,537 taps at 16x).
pub const GAUSS_XLA_HALF_IN: i32 = 2048;
pub const GAUSS_XLA_TAPS_PER_PHASE: usize = (2 * GAUSS_XLA_HALF_IN + 1) as usize;
pub const GAUSS_XLA_BLOCK_IN: usize = 8192;
pub const GAUSS_XLA_FFT_SIZE: usize = 16384; // 2 * 8192 > 4096 + 8192
const GAUSS_XLA_SIGMA_RATIO: f64 = 0.148; // Pure Gaussian sigma = 0.148 * L (~ -198.3 dB edge attenuation)
const GAUSS_XLA_FC_RATIO: f64 = 0.4830; // Apodizing cutoff: 21.300 kHz @ 44.1 kHz

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SincLongPreset {
    GaussXla,
    PolyExt3,
    SincM,
    SincL,
}

impl SincLongPreset {
    #[inline]
    pub fn half_in(self) -> i32 {
        match self {
            Self::GaussXla => GAUSS_XLA_HALF_IN,
            Self::PolyExt3 => POLY_EXT3_HALF_IN,
            Self::SincM => SINC_M_HALF_IN,
            Self::SincL => SINC_L_HALF_IN,
        }
    }

    #[inline]
    pub fn taps_per_phase(self) -> usize {
        match self {
            Self::GaussXla => GAUSS_XLA_TAPS_PER_PHASE,
            Self::PolyExt3 => POLY_EXT3_TAPS_PER_PHASE,
            Self::SincM => SINC_M_TAPS_PER_PHASE,
            Self::SincL => SINC_L_TAPS_PER_PHASE,
        }
    }

    #[inline]
    pub fn block_in(self) -> usize {
        match self {
            Self::GaussXla => GAUSS_XLA_BLOCK_IN,
            Self::PolyExt3 => POLY_EXT3_BLOCK_IN,
            Self::SincM => SINC_M_BLOCK_IN,
            Self::SincL => SINC_L_BLOCK_IN,
        }
    }

    #[inline]
    pub fn fft_size(self) -> usize {
        match self {
            Self::GaussXla => GAUSS_XLA_FFT_SIZE,
            Self::PolyExt3 => POLY_EXT3_FFT_SIZE,
            Self::SincM => SINC_M_FFT_SIZE,
            Self::SincL => SINC_L_FFT_SIZE,
        }
    }

    #[inline]
    pub fn as_db(self) -> f64 {
        match self {
            Self::GaussXla => 198.0,
            Self::PolyExt3 => POLY_EXT3_AS_DB,
            Self::SincM => SINC_M_AS_DB,
            Self::SincL => SINC_L_AS_DB,
        }
    }

    #[inline]
    pub fn fc_ratio(self) -> f64 {
        match self {
            Self::GaussXla => GAUSS_XLA_FC_RATIO,
            Self::PolyExt3 => POLY_EXT3_FC_RATIO,
            Self::SincM => SINC_M_FC_RATIO,
            Self::SincL => SINC_L_FC_RATIO,
        }
    }

    #[inline]
    pub fn gauss_sigma_ratio(self) -> Option<f64> {
        match self {
            Self::GaussXla => Some(GAUSS_XLA_SIGMA_RATIO),
            _ => None,
        }
    }
}

struct CachedFftBlock {
    block_idx: usize,
    left_ptr: usize,
    right_ptr: usize,
    src_len: usize,
    fingerprint: u64,
    out_l: Vec<f64>,
    out_r: Vec<f64>,
}

#[inline]
fn stereo_slice_fingerprint(left: &[f64], right: &[f64], len: usize) -> u64 {
    if len == 0 {
        return 0;
    }
    let idxs = [0, len / 4, len / 2, (len * 3) / 4, len - 1];
    let mut h: u64 = (len as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for idx in idxs {
        h ^= left[idx].to_bits().wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h = h.rotate_left(27).wrapping_add(0x94d0_49bb_1331_11eb);
        h ^= right[idx].to_bits().wrapping_mul(0x94d0_49bb_1331_11eb);
        h = h.rotate_left(31);
    }
    h
}

struct SincMKernel {
    phase_spectra: Vec<Vec<Complex<f64>>>,
    fft_fwd: Arc<dyn Fft<f64>>,
    fft_inv: Arc<dyn Fft<f64>>,
}

const SINC_DISK_CACHE_MAGIC: &[u8; 8] = b"ROOSINC1";

fn sinc_disk_cache_path(preset: SincLongPreset, p: usize) -> Option<std::path::PathBuf> {
    let tag = match preset {
        SincLongPreset::SincM => "sinc_m",
        SincLongPreset::SincL => "sinc_l",
        // Ext3 / GaussXla are fast (<50ms) to build in RAM; only persist million-tap SincM / SincL
        _ => return None,
    };
    Some(
        std::env::temp_dir()
            .join("rooplayer_sinc_cache")
            .join(format!("v1_{}_p{}.bin", tag, p)),
    )
}

fn load_sinc_kernel_disk_cache(
    preset: SincLongPreset,
    p: usize,
    fft_size: usize,
) -> Option<Vec<Vec<Complex<f64>>>> {
    let path = sinc_disk_cache_path(preset, p)?;
    let bytes = std::fs::read(&path).ok()?;
    let expected_len = 16 + p.checked_mul(fft_size)?.checked_mul(16)?;
    if bytes.len() != expected_len || &bytes[0..8] != SINC_DISK_CACHE_MAGIC {
        return None;
    }
    let stored_p = u32::from_le_bytes(bytes[8..12].try_into().ok()?) as usize;
    let stored_fft = u32::from_le_bytes(bytes[12..16].try_into().ok()?) as usize;
    if stored_p != p || stored_fft != fft_size {
        return None;
    }
    let mut spectra = Vec::with_capacity(p);
    let mut off = 16usize;
    for _ in 0..p {
        let mut spec = Vec::with_capacity(fft_size);
        for _ in 0..fft_size {
            let re = f64::from_le_bytes(bytes[off..off + 8].try_into().ok()?);
            let im = f64::from_le_bytes(bytes[off + 8..off + 16].try_into().ok()?);
            spec.push(Complex::new(re, im));
            off += 16;
        }
        spectra.push(spec);
    }
    Some(spectra)
}

fn save_sinc_kernel_disk_cache(
    preset: SincLongPreset,
    p: usize,
    fft_size: usize,
    phase_spectra: &[Vec<Complex<f64>>],
) {
    let Some(path) = sinc_disk_cache_path(preset, p) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let total_bytes = 16 + p * fft_size * 16;
    let mut buf = Vec::with_capacity(total_bytes);
    buf.extend_from_slice(SINC_DISK_CACHE_MAGIC);
    buf.extend_from_slice(&(p as u32).to_le_bytes());
    buf.extend_from_slice(&(fft_size as u32).to_le_bytes());
    for spec in phase_spectra {
        for c in spec {
            buf.extend_from_slice(&c.re.to_le_bytes());
            buf.extend_from_slice(&c.im.to_le_bytes());
        }
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    if std::fs::write(&tmp, &buf).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

static SINC_M_KERNEL_CACHE: LazyLock<RwLock<HashMap<(SincLongPreset, usize), Arc<SincMKernel>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Exact integer-ratio Partitioned FFT Overlap-Save Polyphase Sinc-M / Sinc-L Resampler.
/// Packs stereo L/R into a single complex FFT (`L + i*R`) for 2x throughput, and shares
/// immutable frequency-domain filter spectra across tracks/seeks via `SINC_M_KERNEL_CACHE`.
pub struct SincMIntegerStage {
    p: usize,
    half_in: i32,
    block_in: usize,
    fft_size: usize,
    kernel: Arc<SincMKernel>,
    cache: Mutex<Option<CachedFftBlock>>,
}

impl SincMIntegerStage {
    pub fn new(p: usize) -> Self {
        Self::new_with_preset(p, SincLongPreset::SincM)
    }

    pub fn new_with_preset(p: usize, preset: SincLongPreset) -> Self {
        assert!(p >= 2 && p <= 32, "SincMIntegerStage requires integer ratio 2..=32, got {}", p);

        let half_in = preset.half_in();
        let taps_per_phase = preset.taps_per_phase();
        let block_in = preset.block_in();
        let fft_size = preset.fft_size();

        if let Ok(read) = SINC_M_KERNEL_CACHE.read() {
            if let Some(cached_kernel) = read.get(&(preset, p)) {
                return Self {
                    p,
                    half_in,
                    block_in,
                    fft_size,
                    kernel: cached_kernel.clone(),
                    cache: Mutex::new(None),
                };
            }
        }

        let mut planner = FftPlanner::<f64>::new();
        let fft_fwd = planner.plan_fft_forward(fft_size);
        let fft_inv = planner.plan_fft_inverse(fft_size);

        let phase_spectra = if let Some(disk_spectra) = load_sinc_kernel_disk_cache(preset, p, fft_size) {
            disk_spectra
        } else {
            let as_db = preset.as_db();
            let fc_ratio = preset.fc_ratio();
            let gauss_sigma_ratio = preset.gauss_sigma_ratio();
            let beta = 0.1102 * (as_db - 8.7);
            let i0_beta = bessel_i0(beta);
            let l = half_in as f64 * p as f64;
            let inv_fft_n = 1.0 / fft_size as f64;

            let num_workers = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(1, p);
            let chunk_size = (p + num_workers - 1) / num_workers;
            let scratch_len = fft_fwd.get_inplace_scratch_len();

            let mut built: Vec<Vec<Complex<f64>>> = vec![Vec::new(); p];
            std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(num_workers);
                for w_idx in 0..num_workers {
                    let phi_start = w_idx * chunk_size;
                    if phi_start >= p {
                        break;
                    }
                    let phi_end = (phi_start + chunk_size).min(p);
                    let fft_fwd_ref = &fft_fwd;
                    handles.push(s.spawn(move || {
                        let mut taps = vec![0.0f64; taps_per_phase];
                        let mut scratch = vec![Complex::new(0.0, 0.0); scratch_len];
                        let mut local = Vec::with_capacity(phi_end - phi_start);
                        for phi in phi_start..phi_end {
                            let mut sum = 0.0f64;
                            for r in 0..taps_per_phase {
                                let k = r as i32 - half_in;
                                let t = (k * p as i32 + phi as i32) as f64;
                                let u = t / l;
                                let in_support = if gauss_sigma_ratio.is_some() {
                                    u.abs() <= 1.0
                                } else {
                                    u.abs() < 1.0
                                };
                                if in_support {
                                    let x = 2.0 * fc_ratio * t / p as f64;
                                    let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
                                    let w = if let Some(sigma_ratio) = gauss_sigma_ratio {
                                        let g_u = t / (sigma_ratio * l);
                                        (-0.5 * g_u * g_u).exp()
                                    } else {
                                        bessel_i0(beta * (1.0 - u * u).max(0.0).sqrt()) / i0_beta
                                    };
                                    let v = (2.0 * fc_ratio) * sinc * w;
                                    taps[r] = v;
                                    sum += v;
                                } else {
                                    taps[r] = 0.0;
                                }
                            }

                            // Normalize each phase to exact unity DC gain and fold 1/N IFFT scaling into H_phi
                            let scale = if sum.abs() > 1e-12 { inv_fft_n / sum } else { inv_fft_n };
                            let mut spec = vec![Complex::new(0.0, 0.0); fft_size];
                            for r in 0..taps_per_phase {
                                spec[r].re = taps[r] * scale;
                            }
                            fft_fwd_ref.process_with_scratch(&mut spec, &mut scratch);
                            local.push((phi, spec));
                        }
                        local
                    }));
                }
                for h in handles {
                    for (phi, spec) in h.join().unwrap() {
                        built[phi] = spec;
                    }
                }
            });
            save_sinc_kernel_disk_cache(preset, p, fft_size, &built);
            built
        };

        let kernel = Arc::new(SincMKernel {
            phase_spectra,
            fft_fwd,
            fft_inv,
        });
        if let Ok(mut write) = SINC_M_KERNEL_CACHE.write() {
            if write.len() >= 12 {
                write.clear();
            }
            write.insert((preset, p), kernel.clone());
        }

        Self {
            p,
            half_in,
            block_in,
            fft_size,
            kernel,
            cache: Mutex::new(None),
        }
    }

    pub fn ratio(&self) -> usize {
        self.p
    }

    pub fn total_taps(&self) -> usize {
        2 * (self.half_in as usize * self.p) + 1
    }

    fn compute_block(&self, left: &[f64], right: &[f64], block_idx: usize) -> (Vec<f64>, Vec<f64>) {
        let in_len = left.len().min(right.len());
        let n0 = block_idx * self.block_in;
        let fft_size = self.fft_size;
        let block_in = self.block_in;
        let half_in = self.half_in;

        // Pack L + i*R into a single complex input buffer for 2x FFT efficiency
        let mut x_buf = vec![Complex::new(0.0, 0.0); fft_size];
        let start_src = n0 as isize - half_in as isize;
        let j_min = if start_src < 0 { (-start_src) as usize } else { 0 };
        let j_max = ((in_len as isize - start_src).max(0) as usize).min(fft_size);
        if j_min < j_max {
            let src_base = (start_src + j_min as isize) as usize;
            let count = j_max - j_min;
            let l_slice = &left[src_base..src_base + count];
            let r_slice = &right[src_base..src_base + count];
            let dst_slice = &mut x_buf[j_min..j_max];
            for k in 0..count {
                dst_slice[k] = Complex::new(l_slice[k], r_slice[k]);
            }
        }
        let mut fwd_scratch = vec![Complex::new(0.0, 0.0); self.kernel.fft_fwd.get_inplace_scratch_len()];
        self.kernel.fft_fwd.process_with_scratch(&mut x_buf, &mut fwd_scratch);

        let p = self.p;
        let valid_offset = 2 * half_in as usize;
        let num_workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, p);
        let chunk_size = (p + num_workers - 1) / num_workers;
        let inv_scratch_len = self.kernel.fft_inv.get_inplace_scratch_len();

        let out_block_len = block_in * p;
        let mut out_l = vec![0.0f64; out_block_len];
        let mut out_r = vec![0.0f64; out_block_len];
        let out_l_addr = out_l.as_mut_ptr() as usize;
        let out_r_addr = out_r.as_mut_ptr() as usize;

        // Compute all polyphase IFFTs in parallel across CPU cores and write directly
        // to the disjoint phase slots `base + phi` in `out_l` / `out_r` (eliminating
        // intermediate `phase_outputs` Vec allocations and 16MB extra copy on sinc-L).
        std::thread::scope(|s| {
            let x_ref = &x_buf;
            let spectra_ref = &self.kernel.phase_spectra;
            let fft_inv_ref = &self.kernel.fft_inv;

            for w_idx in 0..num_workers {
                let phi_start = w_idx * chunk_size;
                if phi_start >= p {
                    break;
                }
                let phi_end = (phi_start + chunk_size).min(p);
                s.spawn(move || {
                    let mut work = vec![Complex::new(0.0, 0.0); fft_size];
                    let mut scratch = vec![Complex::new(0.0, 0.0); inv_scratch_len];
                    let ptr_l = out_l_addr as *mut f64;
                    let ptr_r = out_r_addr as *mut f64;
                    for phi in phi_start..phi_end {
                        let h_spec = &spectra_ref[phi];
                        complex_mul_slice(x_ref, h_spec, &mut work);
                        fft_inv_ref.process_with_scratch(&mut work, &mut scratch);
                        let valid = &work[valid_offset..valid_offset + block_in];
                        // SAFETY: Each phase `phi` writes strictly to index `d * p + phi`,
                        // which is disjoint across all worker threads (`phi_start..phi_end`).
                        unsafe {
                            let mut dst_idx = phi;
                            for d in 0..block_in {
                                let c = *valid.get_unchecked(d);
                                *ptr_l.add(dst_idx) = c.re;
                                *ptr_r.add(dst_idx) = c.im;
                                dst_idx += p;
                            }
                        }
                    }
                });
            }
        });

        (out_l, out_r)
    }

    /// Upsample stereo `[start_out..end_out]` with exact zero-latency linear-phase alignment.
    pub fn upsample_range_stereo(
        &self,
        left: &[f64],
        right: &[f64],
        start_out: usize,
        end_out: usize,
    ) -> (Vec<f64>, Vec<f64>) {
        let count = end_out.saturating_sub(start_out);
        if count == 0 {
            return (Vec::new(), Vec::new());
        }

        let mut res_l = vec![0.0f64; count];
        let mut res_r = vec![0.0f64; count];
        let block_out_len = self.block_in * self.p;
        let left_ptr = left.as_ptr() as usize;
        let right_ptr = right.as_ptr() as usize;
        let src_len = left.len().min(right.len());
        let fingerprint = stereo_slice_fingerprint(left, right, src_len);

        let first_block = start_out / block_out_len;
        let last_block = (end_out - 1) / block_out_len;

        for blk in first_block..=last_block {
            let blk_start_out = blk * block_out_len;
            let blk_end_out = blk_start_out + block_out_len;
            let copy_start = start_out.max(blk_start_out);
            let copy_end = end_out.min(blk_end_out);
            let copy_len = copy_end - copy_start;
            let src_off = copy_start - blk_start_out;
            let dst_off = copy_start - start_out;

            // Check 1-block cache first so small progressive chunks never recompute FFTs
            let mut hit = false;
            if let Ok(guard) = self.cache.lock() {
                if let Some(cached) = guard.as_ref() {
                    if cached.block_idx == blk
                        && cached.left_ptr == left_ptr
                        && cached.right_ptr == right_ptr
                        && cached.src_len == src_len
                        && cached.fingerprint == fingerprint
                    {
                        res_l[dst_off..dst_off + copy_len].copy_from_slice(&cached.out_l[src_off..src_off + copy_len]);
                        res_r[dst_off..dst_off + copy_len].copy_from_slice(&cached.out_r[src_off..src_off + copy_len]);
                        hit = true;
                    }
                }
            }

            if !hit {
                let (blk_l, blk_r) = self.compute_block(left, right, blk);
                res_l[dst_off..dst_off + copy_len].copy_from_slice(&blk_l[src_off..src_off + copy_len]);
                res_r[dst_off..dst_off + copy_len].copy_from_slice(&blk_r[src_off..src_off + copy_len]);
                if let Ok(mut guard) = self.cache.lock() {
                    *guard = Some(CachedFftBlock {
                        block_idx: blk,
                        left_ptr,
                        right_ptr,
                        src_len,
                        fingerprint,
                        out_l: blk_l,
                        out_r: blk_r,
                    });
                }
            }
        }

        (res_l, res_r)
    }
}

/// [`SincMIntegerStage`] for live sources, for the filters with a short enough reach. Audio comes out
/// in steps of `HOP` input frames and lags by the reach of the filter plus up to one step.
pub(crate) struct LiveFftUpsampler {
    p: usize,
    kernel: Arc<SincMKernel>,
    /// Input as `left + i * right`: the reach of the filter, then the frames not yet processed
    input: Vec<Complex<f64>>,
    reach: usize,
    spectrum: Vec<Complex<f64>>,
    work: Vec<Complex<f64>>,
    scratch: Vec<Complex<f64>>,
}

impl LiveFftUpsampler {
    pub(crate) const HOP: usize = 1024;

    /// `None` for sinc-M and sinc-L, which would delay live audio by 0.7 and 1.5 seconds.
    pub(crate) fn new(p: usize, preset: SincLongPreset) -> Option<Self> {
        if !(2..=32).contains(&p) || !matches!(preset, SincLongPreset::GaussXla | SincLongPreset::PolyExt3) {
            return None;
        }
        let stage = SincMIntegerStage::new_with_preset(p, preset);
        let zero = Complex::new(0.0, 0.0);
        let kernel = stage.kernel;
        let scratch_len = kernel.fft_fwd.get_inplace_scratch_len().max(kernel.fft_inv.get_inplace_scratch_len());
        let reach = 2 * stage.half_in as usize;
        Some(Self {
            p,
            input: vec![zero; reach],
            reach,
            spectrum: vec![zero; stage.fft_size],
            work: vec![zero; stage.fft_size],
            scratch: vec![zero; scratch_len],
            kernel,
        })
    }

    pub(crate) fn reset(&mut self) {
        self.input.clear();
        self.input.resize(self.reach, Complex::new(0.0, 0.0));
    }

    /// Append the output that has become available to `out_l` and `out_r`.
    pub(crate) fn process(
        &mut self,
        in_l: &[f64],
        in_r: &[f64],
        gain: f64,
        out_l: &mut Vec<f64>,
        out_r: &mut Vec<f64>,
    ) {
        self.input.extend(in_l.iter().zip(in_r).map(|(&l, &r)| Complex::new(l, r)));
        let (p, window) = (self.p, self.reach + Self::HOP);
        while self.input.len() >= window {
            self.spectrum[..window].copy_from_slice(&self.input[..window]);
            self.spectrum[window..].fill(Complex::new(0.0, 0.0));
            self.kernel.fft_fwd.process_with_scratch(&mut self.spectrum, &mut self.scratch);
            let at = out_l.len();
            out_l.resize(at + Self::HOP * p, 0.0);
            out_r.resize(at + Self::HOP * p, 0.0);
            for (phi, h) in self.kernel.phase_spectra.iter().enumerate() {
                complex_mul_slice(&self.spectrum, h, &mut self.work);
                self.kernel.fft_inv.process_with_scratch(&mut self.work, &mut self.scratch);
                for (i, c) in self.work[self.reach..window].iter().enumerate() {
                    out_l[at + i * p + phi] = c.re * gain;
                    out_r[at + i * p + phi] = c.im * gain;
                }
            }
            self.input.drain(..Self::HOP);
        }
    }
}

/// Complete `sinc-M` Partitioned FFT Polyphase Resampler.
/// - For integer upsampling ratios `2..=32` (44.1k->88.2/176.4/352.8/705.6k, 48k->96/192/384/768k, etc.),
///   runs single-stage exact FFT polyphase convolution (up to 1,048,545 taps at 16x).
/// - For non-integer upsampling ratios (e.g. 48k->352.8k DSD or 44.1k->192k),
///   runs 4x FFT `sinc-M` brickwall Stage 1 followed by a high-precision Stage 2 fractional FIR.
pub struct SincMFftResampler {
    pub fs_out: f64,
    pub src_rate: f64,
    pub ratio: f64,
    stage1: SincMIntegerStage,
    stage2_fir: Option<FirFilter>,
    stage2_ratio: f64,
}

impl SincMFftResampler {
    /// Returns `Some(SincMFftResampler)` for `sinc-M` upsampling (`fs_out > src_rate`), or `None` for 1:1 / downsampling.
    pub fn new(fs_out: f64, src_rate: f64) -> Option<Self> {
        Self::new_with_preset(fs_out, src_rate, SincLongPreset::SincM)
    }

    /// Returns `Some(SincMFftResampler)` for the requested `SincLongPreset` (`SincM` or `SincL`).
    pub fn new_with_preset(fs_out: f64, src_rate: f64, preset: SincLongPreset) -> Option<Self> {
        if fs_out <= src_rate * 1.0001 {
            return None;
        }
        let ratio = fs_out / src_rate;
        let rounded = ratio.round();
        let is_integer = (ratio - rounded).abs() < 1e-6 && rounded >= 2.0 && rounded <= 32.0;

        if is_integer {
            let p = rounded as usize;
            Some(Self {
                fs_out,
                src_rate,
                ratio,
                stage1: SincMIntegerStage::new_with_preset(p, preset),
                stage2_fir: None,
                stage2_ratio: 1.0,
            })
        } else {
            // Non-integer upsampling: 4x flagship FFT brickwall stage1 + exact rational polyphase stage2
            let p1 = 4usize;
            let s1_rate = src_rate * p1 as f64;
            let stage2_fir = build_stage2_rational_filter(fs_out, s1_rate);
            Some(Self {
                fs_out,
                src_rate,
                ratio,
                stage1: SincMIntegerStage::new_with_preset(p1, preset),
                stage2_fir: Some(stage2_fir),
                stage2_ratio: fs_out / s1_rate,
            })
        }
    }

    pub fn total_taps(&self) -> usize {
        self.stage1.total_taps()
    }

    /// Input frames on either side of a position that its output depends on.
    pub fn reach(&self) -> usize {
        let second = self.stage2_fir.as_ref().map_or(0.0, |f| f.hi.max(-f.lo) as f64 / self.ratio);
        self.stage1.half_in as usize + second.ceil() as usize + 16
    }

    pub fn is_single_stage_integer(&self) -> bool {
        self.stage2_fir.is_none()
    }

    /// Upsample stereo output frames `[start_out..end_out]`.
    pub fn upsample_range_stereo(
        &self,
        left: &[f64],
        right: &[f64],
        start_out: usize,
        end_out: usize,
    ) -> (Vec<f64>, Vec<f64>) {
        if let Some(fir2) = &self.stage2_fir {
            let count = end_out.saturating_sub(start_out);
            if count == 0 {
                return (Vec::new(), Vec::new());
            }
            let r2 = self.stage2_ratio;
            let margin = ((fir2.hi.max(-fir2.lo) as f64) / r2).ceil() as usize + 16;
            let s1_first = ((start_out as f64) / r2).floor() as usize;
            let s1_last = ((end_out as f64) / r2).ceil() as usize + 1;
            let s1_start = s1_first as i64 - margin as i64;
            let s1_end = s1_last + margin;

            let (s1_l, s1_r) = if s1_start >= 0 {
                self.stage1.upsample_range_stereo(left, right, s1_start as usize, s1_end)
            } else {
                // Stage 1 already rings before the first input sample, so give it silence ahead of it.
                let p = self.stage1.p;
                let lead = margin.div_ceil(p);
                let used = (s1_end / p + self.stage1.half_in as usize + 2).min(left.len()).min(right.len());
                let pad = |x: &[f64]| [&vec![0.0; lead], &x[..used]].concat();
                let from = (s1_start + (lead * p) as i64) as usize;
                self.stage1.upsample_range_stereo(&pad(left), &pad(right), from, s1_end + lead * p)
            };
            let s1_len = s1_l.len();

            // Shift output index into local s1 slice coordinates:
            // global s1 position = out_idx / r2; local s1 position = out_idx / r2 - s1_start.
            // We evaluate fir_sample using exact global-to-local shift via fractional index:
            let mut out_l = vec![0.0f64; count];
            let mut out_r = vec![0.0f64; count];
            if let Some(bank) = fir2.poly_phases.as_ref() {
                for (dst_i, out_idx) in (start_out..end_out).enumerate() {
                    let phi = out_idx % bank.p;
                    let entry = &bank.entries[phi];
                    let k_base = entry.k0 as i64 + (out_idx / bank.p) as i64 * bank.q as i64 - s1_start;
                    let t = entry.t;
                    if t > 0 && k_base >= 0 && (k_base as usize + t) <= s1_len {
                        let start = k_base as usize;
                        let (l_val, r_val) = polyphase_dot_product_stereo(
                            &s1_l[start..start + t],
                            &s1_r[start..start + t],
                            &entry.g[..t],
                        );
                        out_l[dst_i] = l_val;
                        out_r[dst_i] = r_val;
                    } else {
                        let t_s1_local = (out_idx as f64) / r2 - s1_start as f64;
                        out_l[dst_i] = fir_sample_at_pos(&s1_l, s1_len, t_s1_local, r2, fir2);
                        out_r[dst_i] = fir_sample_at_pos(&s1_r, s1_len, t_s1_local, r2, fir2);
                    }
                }
            } else {
                for (dst_i, out_idx) in (start_out..end_out).enumerate() {
                    let t_s1_local = (out_idx as f64) / r2 - s1_start as f64;
                    out_l[dst_i] = fir_sample_at_pos(&s1_l, s1_len, t_s1_local, r2, fir2);
                    out_r[dst_i] = fir_sample_at_pos(&s1_r, s1_len, t_s1_local, r2, fir2);
                }
            }
            (out_l, out_r)
        } else {
            self.stage1.upsample_range_stereo(left, right, start_out, end_out)
        }
    }
}

/// Helper to evaluate a `FirFilter` at an arbitrary local fractional input position `t_in`.
#[inline]
fn fir_sample_at_pos(pcm: &[f64], in_len: usize, t_in: f64, ratio: f64, gf: &FirFilter) -> f64 {
    if t_in < 0.0 {
        return fir_sample(pcm, in_len, 0, ratio, gf);
    }
    let h = &gf.h;
    let s = gf.s as f64;
    let half = (gf.hi - gf.lo) as f64 * 0.5;
    let lo_f = gf.lo as f64;
    let hi_f = gf.hi as f64;
    let k_min = (t_in - hi_f / ratio).ceil() as i32;
    let k_max = (t_in - lo_f / ratio).floor() as i32;
    let mut acc = 0.0;
    let h_len = h.len();
    for k in k_min..=k_max {
        if k < 0 || k as usize >= in_len {
            continue;
        }
        let d = (t_in - k as f64) * ratio;
        let idx_f = (d + half) * s;
        if idx_f < 0.0 {
            continue;
        }
        let idx = idx_f as usize;
        if idx + 1 >= h_len {
            continue;
        }
        let frac = idx_f - idx as f64;
        // 4-point Catmull-Rom cubic interpolation of the oversampled FIR table (O(1/s^4) accuracy, < -130 dB)
        let w = if idx >= 1 && idx + 2 < h_len {
            let y0 = h[idx - 1];
            let y1 = h[idx];
            let y2 = h[idx + 1];
            let y3 = h[idx + 2];
            let a0 = -0.5 * y0 + 1.5 * y1 - 1.5 * y2 + 0.5 * y3;
            let a1 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
            let a2 = -0.5 * y0 + 0.5 * y2;
            let a3 = y1;
            ((a0 * frac + a1) * frac + a2) * frac + a3
        } else {
            h[idx] + frac * (h[idx + 1] - h[idx])
        };
        acc += pcm[k as usize] * w;
    }
    acc
}

/// Check whether a filter phase ID selects the Partitioned FFT `sinc-M` engine.
#[inline]
pub fn is_sinc_m_phase(phase_id: &str) -> bool {
    matches!(phase_id, "sinc-m" | "sinc-M" | "hqp-sinc-m")
}

/// Check whether a filter phase ID selects the Partitioned FFT `sinc-L` engine.
#[inline]
pub fn is_sinc_l_phase(phase_id: &str) -> bool {
    matches!(phase_id, "sinc-l" | "sinc-L" | "hqp-sinc-l")
}

/// Check whether a filter phase ID selects the Partitioned FFT `poly-sinc-ext3 (apod)` engine.
#[inline]
pub fn is_poly_ext3_phase(phase_id: &str) -> bool {
    matches!(phase_id, "poly-ext3" | "poly-sinc-ext3" | "hqp-ps-ext3")
}

/// Check whether a filter phase ID selects the Partitioned FFT `poly-sinc-gauss-xla (apod)` engine.
#[inline]
pub fn is_gauss_xla_phase(phase_id: &str) -> bool {
    matches!(phase_id, "gauss-xla" | "poly-sinc-gauss-xla" | "hqp-gauss-xla")
}

/// Resolve the Partitioned FFT long-sinc preset for a filter phase ID, if applicable.
#[inline]
pub fn sinc_long_preset_for_phase(phase_id: &str) -> Option<SincLongPreset> {
    if is_sinc_l_phase(phase_id) {
        Some(SincLongPreset::SincL)
    } else if is_sinc_m_phase(phase_id) {
        Some(SincLongPreset::SincM)
    } else if is_poly_ext3_phase(phase_id) {
        Some(SincLongPreset::PolyExt3)
    } else if is_gauss_xla_phase(phase_id) {
        Some(SincLongPreset::GaussXla)
    } else {
        None
    }
}
