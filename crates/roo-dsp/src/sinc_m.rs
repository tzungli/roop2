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

/// Build a dedicated high-precision Kaiser rational polyphase Stage-2 filter for
/// cross-family non-integer `SincMFftResampler` upsampling (`> -250 dB` stopband, `0.0000 dB` audio passband).
fn build_stage2_rational_filter(fs_out: f64, s1_rate: f64) -> FirFilter {
    let ratio = fs_out / s1_rate;
    let integer_ratio = (ratio - ratio.round()).abs() < 1e-9;
    let s = if integer_ratio { 1 } else { 32 };

    let as_db = 255.0;
    let beta = 0.1102 * (as_db - 8.7);
    let fc = (0.30 * s1_rate).min(0.47 * fs_out);
    let l_in = 160i32;
    // Keep at least 128 half-taps (257 total) so narrow non-integer ratios like 44.1k->48k maintain
    // full -255+ dB waveform accuracy across the entire 20–22 kHz passband.
    let l = (l_in as f64 * ratio).round().max(128.0) as i32;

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

    // Neumaier compensated summation eliminates floating-point DC drift
    let mut sum = 0.0_f64;
    let mut comp = 0.0_f64;
    for j in -half..=half {
        let v = tap_fn(j as f64 / s as f64);
        h[(j + half) as usize] = v;
        let t_sum = sum + v;
        if sum.abs() >= v.abs() {
            comp += (sum - t_sum) + v;
        } else {
            comp += (v - t_sum) + sum;
        }
        sum = t_sum;
    }

    let exact_sum = sum + comp;
    let g = if exact_sum.abs() > 1e-12 { ratio * s as f64 / exact_sum } else { 1.0 };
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
const SINC_M_AS_DB: f64 = 270.0;
const SINC_M_FC_RATIO: f64 = 0.4993; // 22,019.1 Hz at 44.1 kHz (flat to 22.01 kHz, < -285 dB full stopband)

/// Half-length of each polyphase branch in input-rate samples for `poly-ext3`.
/// Total taps per phase = 2 * 2048 + 1 = 4,097 (16,385 taps at 4x, 65,537 taps at 16x).
pub const POLY_EXT3_HALF_IN: i32 = 2048;
pub const POLY_EXT3_TAPS_PER_PHASE: usize = (2 * POLY_EXT3_HALF_IN + 1) as usize;
pub const POLY_EXT3_BLOCK_IN: usize = 8192;
pub const POLY_EXT3_FFT_SIZE: usize = 16384; // 2 * 8192 > 4096 + 8192
const POLY_EXT3_AS_DB: f64 = 275.0;
const POLY_EXT3_FC_RATIO: f64 = 0.4825; // Apodizing cutoff: flat to 21.00 kHz, < -280 dB by 21.5 kHz (-285+ dB at 22.05 kHz)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SincLongPreset {
    PolyExt3,
    SincM,
}

impl SincLongPreset {
    #[inline]
    pub fn half_in(self) -> i32 {
        match self {
            Self::PolyExt3 => POLY_EXT3_HALF_IN,
            Self::SincM => SINC_M_HALF_IN,
        }
    }

    #[inline]
    pub fn taps_per_phase(self) -> usize {
        match self {
            Self::PolyExt3 => POLY_EXT3_TAPS_PER_PHASE,
            Self::SincM => SINC_M_TAPS_PER_PHASE,
        }
    }

    #[inline]
    pub fn block_in(self) -> usize {
        match self {
            Self::PolyExt3 => POLY_EXT3_BLOCK_IN,
            Self::SincM => SINC_M_BLOCK_IN,
        }
    }

    #[inline]
    pub fn fft_size(self) -> usize {
        match self {
            Self::PolyExt3 => POLY_EXT3_FFT_SIZE,
            Self::SincM => SINC_M_FFT_SIZE,
        }
    }

    #[inline]
    pub fn as_db(self) -> f64 {
        match self {
            Self::PolyExt3 => POLY_EXT3_AS_DB,
            Self::SincM => SINC_M_AS_DB,
        }
    }

    #[inline]
    pub fn fc_ratio(self) -> f64 {
        match self {
            Self::PolyExt3 => POLY_EXT3_FC_RATIO,
            Self::SincM => SINC_M_FC_RATIO,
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

const SINC_DISK_CACHE_MAGIC: &[u8; 8] = b"ROOSINC3";

/// Expand the unique `0..=(p/2)` linear-phase polyphase spectra into all `p` phases using the
/// exact conjugate-mirror identity `H_{p - phi}[k] = exp(-i * 2*pi*k*M / N) * conj(H_phi[k])`
/// where `M = 2 * half_in - 1` (`taps[p - phi][M - r] == taps[phi][r]`).
fn expand_mirror_phase_spectra(
    mut unique_spectra: Vec<Vec<Complex<f64>>>,
    p: usize,
    half_in: i32,
    fft_size: usize,
) -> Vec<Vec<Complex<f64>>> {
    let unique_count = p / 2 + 1;
    debug_assert_eq!(unique_spectra.len(), unique_count);
    let m_shift = (2 * half_in - 1) as usize;
    let two_pi_over_n = 2.0 * PI / fft_size as f64;

    unique_spectra.resize_with(p, Vec::new);
    for phi in 1..unique_count {
        let mirror = p - phi;
        if mirror <= phi || mirror >= p {
            continue;
        }
        let src = &unique_spectra[phi];
        let mut dst = Vec::with_capacity(fft_size);
        for k in 0..fft_size {
            let km = (k.wrapping_mul(m_shift)) & (fft_size - 1);
            let ang = -two_pi_over_n * km as f64;
            let twiddle = Complex::new(ang.cos(), ang.sin());
            dst.push(src[k].conj() * twiddle);
        }
        unique_spectra[mirror] = dst;
    }
    unique_spectra
}

fn sinc_disk_cache_path(preset: SincLongPreset, p: usize) -> Option<std::path::PathBuf> {
    let tag = match preset {
        SincLongPreset::SincM => "sinc_m",
        // Ext3 is fast (<50ms) to build in RAM; only persist million-tap SincM
        _ => return None,
    };
    Some(
        std::env::temp_dir()
            .join("rooplayer_sinc_cache")
            .join(format!("v3_{}_p{}.bin", tag, p)),
    )
}

fn load_sinc_kernel_disk_cache(
    preset: SincLongPreset,
    p: usize,
    half_in: i32,
    fft_size: usize,
) -> Option<Vec<Vec<Complex<f64>>>> {
    let path = sinc_disk_cache_path(preset, p)?;
    let bytes = std::fs::read(&path).ok()?;
    let unique_count = p / 2 + 1;
    let expected_len = 16 + unique_count.checked_mul(fft_size)?.checked_mul(16)?;
    if bytes.len() != expected_len || &bytes[0..8] != SINC_DISK_CACHE_MAGIC {
        return None;
    }
    let stored_p = u32::from_le_bytes(bytes[8..12].try_into().ok()?) as usize;
    let stored_fft = u32::from_le_bytes(bytes[12..16].try_into().ok()?) as usize;
    if stored_p != p || stored_fft != fft_size {
        return None;
    }
    let mut unique_spectra = Vec::with_capacity(unique_count);
    let mut off = 16usize;
    for _ in 0..unique_count {
        let mut spec = Vec::with_capacity(fft_size);
        for _ in 0..fft_size {
            let re = f64::from_le_bytes(bytes[off..off + 8].try_into().ok()?);
            let im = f64::from_le_bytes(bytes[off + 8..off + 16].try_into().ok()?);
            spec.push(Complex::new(re, im));
            off += 16;
        }
        unique_spectra.push(spec);
    }
    Some(expand_mirror_phase_spectra(unique_spectra, p, half_in, fft_size))
}

fn save_sinc_kernel_disk_cache(
    preset: SincLongPreset,
    p: usize,
    fft_size: usize,
    unique_spectra: &[Vec<Complex<f64>>],
) {
    let Some(path) = sinc_disk_cache_path(preset, p) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let unique_count = p / 2 + 1;
    let total_bytes = 16 + unique_count * fft_size * 16;
    let mut buf = Vec::with_capacity(total_bytes);
    buf.extend_from_slice(SINC_DISK_CACHE_MAGIC);
    buf.extend_from_slice(&(p as u32).to_le_bytes());
    buf.extend_from_slice(&(fft_size as u32).to_le_bytes());
    for spec in unique_spectra.iter().take(unique_count) {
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

static SINC_M_KERNEL_CACHE: LazyLock<RwLock<HashMap<(SincLongPreset, usize, usize), Arc<SincMKernel>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Build or fetch a cached polyphase FFT kernel for `(preset, p, fft_size)`.
/// Uses `0..=(p/2)` conjugate-mirror symmetry and Neumaier compensated DC normalization.
fn get_or_build_sinc_kernel(preset: SincLongPreset, p: usize, fft_size: usize) -> Arc<SincMKernel> {
    let key = (preset, p, fft_size);
    if let Ok(read) = SINC_M_KERNEL_CACHE.read() {
        if let Some(cached) = read.get(&key) {
            return cached.clone();
        }
    }

    let half_in = preset.half_in();
    let taps_per_phase = preset.taps_per_phase();
    let mut planner = FftPlanner::<f64>::new();
    let fft_fwd = planner.plan_fft_forward(fft_size);
    let fft_inv = planner.plan_fft_inverse(fft_size);

    let use_disk = fft_size == preset.fft_size();
    let phase_spectra = if let Some(disk_spectra) =
        if use_disk { load_sinc_kernel_disk_cache(preset, p, half_in, fft_size) } else { None }
    {
        disk_spectra
    } else {
        let as_db = preset.as_db();
        let fc_ratio = preset.fc_ratio();
        let beta = 0.1102 * (as_db - 8.7);
        let i0_beta = bessel_i0(beta);
        let l = half_in as f64 * p as f64;
        let inv_fft_n = 1.0 / fft_size as f64;

        // Only build unique phases 0..=(p/2); phases (p/2+1)..p are exact conjugate mirrors!
        let unique_count = p / 2 + 1;
        let num_workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, unique_count);
        let chunk_size = (unique_count + num_workers - 1) / num_workers;
        let scratch_len = fft_fwd.get_inplace_scratch_len();

        let mut unique_built: Vec<Vec<Complex<f64>>> = vec![Vec::new(); unique_count];
        std::thread::scope(|s| {
            let mut handles = Vec::with_capacity(num_workers);
            for w_idx in 0..num_workers {
                let phi_start = w_idx * chunk_size;
                if phi_start >= unique_count {
                    break;
                }
                let phi_end = (phi_start + chunk_size).min(unique_count);
                let fft_fwd_ref = &fft_fwd;
                handles.push(s.spawn(move || {
                    let mut taps = vec![0.0f64; taps_per_phase];
                    let mut scratch = vec![Complex::new(0.0, 0.0); scratch_len];
                    let mut local = Vec::with_capacity(phi_end - phi_start);
                    for phi in phi_start..phi_end {
                        let mut sum = 0.0f64;
                        let mut comp = 0.0f64;
                        if phi == 0 {
                            // Phase 0 is even symmetric around r = half_in: compute half & mirror
                            let h_idx = half_in as usize;
                            let center = 2.0 * fc_ratio;
                            taps[h_idx] = center;
                            sum = center;
                            for d in 1..=h_idx {
                                let t = (d as i32 * p as i32) as f64;
                                let u = t / l;
                                let v = if u < 1.0 {
                                    let x = 2.0 * fc_ratio * d as f64;
                                    let sinc = (PI * x).sin() / (PI * x);
                                    let w = bessel_i0(beta * (1.0 - u * u).max(0.0).sqrt()) / i0_beta;
                                    (2.0 * fc_ratio) * sinc * w
                                } else {
                                    0.0
                                };
                                taps[h_idx - d] = v;
                                taps[h_idx + d] = v;
                                let pair = 2.0 * v;
                                let t_sum = sum + pair;
                                if sum.abs() >= pair.abs() {
                                    comp += (sum - t_sum) + pair;
                                } else {
                                    comp += (pair - t_sum) + sum;
                                }
                                sum = t_sum;
                            }
                        } else {
                            for r in 0..taps_per_phase {
                                let k = r as i32 - half_in;
                                let t = (k * p as i32 + phi as i32) as f64;
                                let u = t / l;
                                if u.abs() < 1.0 {
                                    let x = 2.0 * fc_ratio * t / p as f64;
                                    let sinc = if x == 0.0 { 1.0 } else { (PI * x).sin() / (PI * x) };
                                    let w = bessel_i0(beta * (1.0 - u * u).max(0.0).sqrt()) / i0_beta;
                                    let v = (2.0 * fc_ratio) * sinc * w;
                                    taps[r] = v;
                                    let t_sum = sum + v;
                                    if sum.abs() >= v.abs() {
                                        comp += (sum - t_sum) + v;
                                    } else {
                                        comp += (v - t_sum) + sum;
                                    }
                                    sum = t_sum;
                                } else {
                                    taps[r] = 0.0;
                                }
                            }
                        }

                        // Normalize each phase to exact unity DC gain (Neumaier compensated)
                        // and fold 1/N IFFT scaling into H_phi.
                        let exact_sum = sum + comp;
                        let scale = if exact_sum.abs() > 1e-12 { inv_fft_n / exact_sum } else { inv_fft_n };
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
                    unique_built[phi] = spec;
                }
            }
        });
        if use_disk {
            save_sinc_kernel_disk_cache(preset, p, fft_size, &unique_built);
        }
        expand_mirror_phase_spectra(unique_built, p, half_in, fft_size)
    };

    let kernel = Arc::new(SincMKernel {
        phase_spectra,
        fft_fwd,
        fft_inv,
    });
    if let Ok(mut write) = SINC_M_KERNEL_CACHE.write() {
        if write.len() >= 16 {
            write.clear();
        }
        write.insert(key, kernel.clone());
    }
    kernel
}

/// Reusable scratch workspace for [`SincMIntegerStage::compute_block_into`], eliminating
/// multi-tens-of-MB per-block heap allocations, zero-fills, and OS page faults.
struct BlockScratch {
    x_buf: Vec<Complex<f64>>,
    fwd_scratch: Vec<Complex<f64>>,
    worker_works: Vec<Vec<Complex<f64>>>,
    worker_scratches: Vec<Vec<Complex<f64>>>,
}

impl BlockScratch {
    fn new(p: usize, fft_size: usize, fwd_scratch_len: usize, inv_scratch_len: usize) -> Self {
        let num_workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, p);
        let zero = Complex::new(0.0, 0.0);
        Self {
            x_buf: vec![zero; fft_size],
            fwd_scratch: vec![zero; fwd_scratch_len],
            worker_works: (0..num_workers).map(|_| vec![zero; fft_size]).collect(),
            worker_scratches: (0..num_workers).map(|_| vec![zero; inv_scratch_len]).collect(),
        }
    }
}

/// Exact integer-ratio Partitioned FFT Overlap-Save Polyphase Sinc-M Resampler.
/// Packs stereo L/R into a single complex FFT (`L + i*R`) for 2x throughput, shares
/// immutable frequency-domain filter spectra across tracks/seeks via `SINC_M_KERNEL_CACHE`,
/// and reuses scratch/output buffers with false-sharing-free cache-blocked interleaving.
pub struct SincMIntegerStage {
    p: usize,
    half_in: i32,
    block_in: usize,
    fft_size: usize,
    kernel: Arc<SincMKernel>,
    cache: Mutex<Option<CachedFftBlock>>,
    scratch: Mutex<Option<BlockScratch>>,
}

impl SincMIntegerStage {
    pub fn new(p: usize) -> Self {
        Self::new_with_preset(p, SincLongPreset::SincM)
    }

    pub fn new_with_preset(p: usize, preset: SincLongPreset) -> Self {
        assert!(p >= 2 && p <= 32, "SincMIntegerStage requires integer ratio 2..=32, got {}", p);

        let half_in = preset.half_in();
        let block_in = preset.block_in();
        let fft_size = preset.fft_size();
        let kernel = get_or_build_sinc_kernel(preset, p, fft_size);

        Self {
            p,
            half_in,
            block_in,
            fft_size,
            kernel,
            cache: Mutex::new(None),
            scratch: Mutex::new(None),
        }
    }

    pub fn ratio(&self) -> usize {
        self.p
    }

    pub fn total_taps(&self) -> usize {
        2 * (self.half_in as usize * self.p) + 1
    }

    fn compute_block_into(
        &self,
        left: &[f64],
        right: &[f64],
        block_idx: usize,
        out_l: &mut Vec<f64>,
        out_r: &mut Vec<f64>,
    ) {
        let in_len = left.len().min(right.len());
        let n0 = block_idx * self.block_in;
        let fft_size = self.fft_size;
        let block_in = self.block_in;
        let half_in = self.half_in;
        let p = self.p;
        let out_block_len = block_in * p;

        if out_l.len() != out_block_len {
            out_l.resize(out_block_len, 0.0);
        }
        if out_r.len() != out_block_len {
            out_r.resize(out_block_len, 0.0);
        }

        // Borrow or lazily initialize the reusable FFT workspace (zero per-block allocation)
        let mut scratch_guard = self.scratch.lock().unwrap();
        let ws = scratch_guard.get_or_insert_with(|| {
            BlockScratch::new(
                p,
                fft_size,
                self.kernel.fft_fwd.get_inplace_scratch_len(),
                self.kernel.fft_inv.get_inplace_scratch_len(),
            )
        });

        // Pack L + i*R into the reusable complex input buffer for 2x FFT efficiency
        let start_src = n0 as isize - half_in as isize;
        let j_min = if start_src < 0 { (-start_src) as usize } else { 0 };
        let j_max = ((in_len as isize - start_src).max(0) as usize).min(fft_size);
        let zero = Complex::new(0.0, 0.0);
        if j_min > 0 {
            ws.x_buf[..j_min].fill(zero);
        }
        if j_min < j_max {
            let src_base = (start_src + j_min as isize) as usize;
            let count = j_max - j_min;
            let l_slice = &left[src_base..src_base + count];
            let r_slice = &right[src_base..src_base + count];
            let dst_slice = &mut ws.x_buf[j_min..j_max];
            for k in 0..count {
                dst_slice[k] = Complex::new(l_slice[k], r_slice[k]);
            }
        }
        if j_max < fft_size {
            ws.x_buf[j_max..].fill(zero);
        }
        self.kernel.fft_fwd.process_with_scratch(&mut ws.x_buf, &mut ws.fwd_scratch);

        let valid_offset = 2 * half_in as usize;
        let num_workers = ws.worker_works.len().clamp(1, p);
        let chunk_size = (p + num_workers - 1) / num_workers;
        let out_l_addr = out_l.as_mut_ptr() as usize;
        let out_r_addr = out_r.as_mut_ptr() as usize;

        // Single-pass parallel polyphase IFFT + phase-staggered direct scatter:
        // Each worker starts writing at `d_offset = (w_idx * block_in) / num_workers` and wraps
        // around `block_in`, keeping concurrent writers hundreds of KB apart in `out_l`/`out_r`
        // (zero false sharing, zero intermediate staging copy, single thread-scope barrier).
        let x_ref: &[Complex<f64>] = &ws.x_buf;
        let spectra_ref = &self.kernel.phase_spectra;
        let fft_inv_ref = &self.kernel.fft_inv;

        std::thread::scope(|s| {
            for (w_idx, (work, scratch)) in ws
                .worker_works
                .iter_mut()
                .zip(ws.worker_scratches.iter_mut())
                .enumerate()
            {
                let phi_start = w_idx * chunk_size;
                if phi_start >= p {
                    break;
                }
                let phi_end = (phi_start + chunk_size).min(p);
                let d_offset = (w_idx * block_in) / num_workers;
                s.spawn(move || {
                    let ptr_l = out_l_addr as *mut f64;
                    let ptr_r = out_r_addr as *mut f64;
                    for phi in phi_start..phi_end {
                        let h_spec = &spectra_ref[phi];
                        complex_mul_slice(x_ref, h_spec, work);
                        fft_inv_ref.process_with_scratch(work, scratch);
                        let valid = &work[valid_offset..valid_offset + block_in];
                        // SAFETY: Each phase `phi` owns strictly `d * p + phi`, disjoint across
                        // all workers (`phi_start..phi_end`); starting at `d_offset` keeps active
                        // cache lines widely separated across cores.
                        unsafe {
                            let mut dst_idx = d_offset * p + phi;
                            for d in d_offset..block_in {
                                let c = *valid.get_unchecked(d);
                                *ptr_l.add(dst_idx) = c.re;
                                *ptr_r.add(dst_idx) = c.im;
                                dst_idx += p;
                            }
                            let mut dst_idx = phi;
                            for d in 0..d_offset {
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

            // Check 1-block cache first; on miss, recycle the previous block's `out_l`/`out_r`
            // Vecs so repeated blocks incur zero heap allocation / OS page faults.
            let mut hit = false;
            let mut recycled: Option<(Vec<f64>, Vec<f64>)> = None;
            if let Ok(mut guard) = self.cache.lock() {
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
                if !hit {
                    if let Some(old) = guard.take() {
                        recycled = Some((old.out_l, old.out_r));
                    }
                }
            }

            if !hit {
                let (mut blk_l, mut blk_r) = recycled.unwrap_or_else(|| (Vec::new(), Vec::new()));
                self.compute_block_into(left, right, blk, &mut blk_l, &mut blk_r);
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

/// [`SincMIntegerStage`] for live sources (`PolyExt3`).
/// Uses a dedicated L2-friendly 8,192-point overlap-save FFT (`reach = 4096`, `HOP = 2048` ->
/// 4x higher FFT efficiency than 16k/1024), a cursor buffer (eliminating per-hop `drain` memmoves),
/// and parallel phase IFFTs with phase-staggered writes for `p >= 4`.
pub(crate) struct LiveFftUpsampler {
    p: usize,
    kernel: Arc<SincMKernel>,
    /// Input as `left + i * right`: leading `reach` history frames + incoming unread frames
    input: Vec<Complex<f64>>,
    read_pos: usize,
    reach: usize,
    spectrum: Vec<Complex<f64>>,
    fwd_scratch: Vec<Complex<f64>>,
    worker_works: Vec<Vec<Complex<f64>>>,
    worker_scratches: Vec<Vec<Complex<f64>>>,
}

impl LiveFftUpsampler {
    pub(crate) const HOP: usize = 2048;
    const LIVE_FFT_SIZE: usize = 8192; // Exact overlap-save: reach (4096) + HOP (2048) = 6144 <= 8192

    /// `None` for sinc-M, which would delay live audio by 0.7 seconds.
    pub(crate) fn new(p: usize, preset: SincLongPreset) -> Option<Self> {
        if !(2..=32).contains(&p) || preset != SincLongPreset::PolyExt3 {
            return None;
        }
        let reach = 2 * preset.half_in() as usize;
        let fft_size = Self::LIVE_FFT_SIZE;
        let kernel = get_or_build_sinc_kernel(preset, p, fft_size);
        let zero = Complex::new(0.0, 0.0);
        let fwd_scratch_len = kernel.fft_fwd.get_inplace_scratch_len();
        let inv_scratch_len = kernel.fft_inv.get_inplace_scratch_len();
        let num_workers = if p >= 4 {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                .clamp(1, p)
        } else {
            1
        };
        let mut input = Vec::with_capacity(reach + Self::HOP * 6);
        input.resize(reach, zero);
        Some(Self {
            p,
            input,
            read_pos: 0,
            reach,
            spectrum: vec![zero; fft_size],
            fwd_scratch: vec![zero; fwd_scratch_len],
            worker_works: (0..num_workers).map(|_| vec![zero; fft_size]).collect(),
            worker_scratches: (0..num_workers).map(|_| vec![zero; inv_scratch_len]).collect(),
            kernel,
        })
    }

    pub(crate) fn reset(&mut self) {
        self.input.clear();
        self.input.resize(self.reach, Complex::new(0.0, 0.0));
        self.read_pos = 0;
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
        let zero = Complex::new(0.0, 0.0);

        while self.input.len() - self.read_pos >= window {
            let src = &self.input[self.read_pos..self.read_pos + window];
            self.spectrum[..window].copy_from_slice(src);
            self.spectrum[window..].fill(zero);
            self.kernel.fft_fwd.process_with_scratch(&mut self.spectrum, &mut self.fwd_scratch);

            let at = out_l.len();
            let hop_out = Self::HOP * p;
            out_l.resize(at + hop_out, 0.0);
            out_r.resize(at + hop_out, 0.0);

            let num_workers = self.worker_works.len().clamp(1, p);
            if num_workers == 1 {
                let work = &mut self.worker_works[0];
                let scratch = &mut self.worker_scratches[0];
                for (phi, h) in self.kernel.phase_spectra.iter().enumerate() {
                    complex_mul_slice(&self.spectrum, h, work);
                    self.kernel.fft_inv.process_with_scratch(work, scratch);
                    for (i, c) in work[self.reach..window].iter().enumerate() {
                        out_l[at + i * p + phi] = c.re * gain;
                        out_r[at + i * p + phi] = c.im * gain;
                    }
                }
            } else {
                let chunk_size = (p + num_workers - 1) / num_workers;
                let spec_ref: &[Complex<f64>] = &self.spectrum;
                let spectra_ref = &self.kernel.phase_spectra;
                let fft_inv_ref = &self.kernel.fft_inv;
                let reach = self.reach;
                let out_l_addr = unsafe { out_l.as_mut_ptr().add(at) } as usize;
                let out_r_addr = unsafe { out_r.as_mut_ptr().add(at) } as usize;

                std::thread::scope(|s| {
                    for (w_idx, (work, scratch)) in self
                        .worker_works
                        .iter_mut()
                        .zip(self.worker_scratches.iter_mut())
                        .enumerate()
                    {
                        let phi_start = w_idx * chunk_size;
                        if phi_start >= p {
                            break;
                        }
                        let phi_end = (phi_start + chunk_size).min(p);
                        let d_offset = (w_idx * Self::HOP) / num_workers;
                        s.spawn(move || {
                            let ptr_l = out_l_addr as *mut f64;
                            let ptr_r = out_r_addr as *mut f64;
                            for phi in phi_start..phi_end {
                                complex_mul_slice(spec_ref, &spectra_ref[phi], work);
                                fft_inv_ref.process_with_scratch(work, scratch);
                                let valid = &work[reach..window];
                                // SAFETY: Each worker writes strictly to disjoint phase slots `d * p + phi`.
                                unsafe {
                                    let mut dst_idx = d_offset * p + phi;
                                    for d in d_offset..Self::HOP {
                                        let c = *valid.get_unchecked(d);
                                        *ptr_l.add(dst_idx) = c.re * gain;
                                        *ptr_r.add(dst_idx) = c.im * gain;
                                        dst_idx += p;
                                    }
                                    let mut dst_idx = phi;
                                    for d in 0..d_offset {
                                        let c = *valid.get_unchecked(d);
                                        *ptr_l.add(dst_idx) = c.re * gain;
                                        *ptr_r.add(dst_idx) = c.im * gain;
                                        dst_idx += p;
                                    }
                                }
                            }
                        });
                    }
                });
            }

            self.read_pos += Self::HOP;
        }

        // Compact cursor buffer only periodically (amortizes memmove by ~4-8x)
        if self.read_pos >= Self::HOP * 4 {
            let remaining = self.input.len() - self.read_pos;
            self.input.copy_within(self.read_pos.., 0);
            self.input.truncate(remaining);
            self.read_pos = 0;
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

    /// Returns `Some(SincMFftResampler)` for the requested `SincLongPreset`.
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
                let eval_chunk = |base_idx: usize, dst_l: &mut [f64], dst_r: &mut [f64]| {
                    for (local_i, (dl, dr)) in dst_l.iter_mut().zip(dst_r.iter_mut()).enumerate() {
                        let out_idx = start_out + base_idx + local_i;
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
                            *dl = l_val;
                            *dr = r_val;
                        } else {
                            let t_s1_local = (out_idx as f64) / r2 - s1_start as f64;
                            *dl = fir_sample_at_pos(&s1_l, s1_len, t_s1_local, r2, fir2);
                            *dr = fir_sample_at_pos(&s1_r, s1_len, t_s1_local, r2, fir2);
                        }
                    }
                };
                if count >= 4096 {
                    let num_workers = std::thread::available_parallelism()
                        .map(|n| n.get())
                        .unwrap_or(4)
                        .clamp(1, (count + 2047) / 2048);
                    let chunk = (count + num_workers - 1) / num_workers;
                    std::thread::scope(|s| {
                        for (c_idx, (dl, dr)) in out_l.chunks_mut(chunk).zip(out_r.chunks_mut(chunk)).enumerate() {
                            let base_idx = c_idx * chunk;
                            s.spawn(move || eval_chunk(base_idx, dl, dr));
                        }
                    });
                } else {
                    eval_chunk(0, &mut out_l, &mut out_r);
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

/// Check whether a filter phase ID selects the Partitioned FFT `sinc-M` engine. Saved settings may
/// still name sinc-L, the removed two-million-tap filter; sinc-M takes its place.
#[inline]
pub fn is_sinc_m_phase(phase_id: &str) -> bool {
    matches!(phase_id, "sinc-m" | "sinc-M" | "hqp-sinc-m" | "sinc-l" | "sinc-L" | "hqp-sinc-l")
}

/// Check whether a filter phase ID selects the Partitioned FFT `poly-ext3` engine. Saved settings
/// may still name the removed poly-ext2 and gauss-xla; poly-ext3 takes their place.
#[inline]
pub fn is_poly_ext3_phase(phase_id: &str) -> bool {
    matches!(
        phase_id,
        "poly-ext3" | "poly-sinc-ext3" | "hqp-ps-ext3"
            | "poly-ext2" | "hqp-ps-ext2"
            | "gauss-xla" | "poly-sinc-gauss-xla" | "hqp-gauss-xla"
    )
}

/// Resolve the Partitioned FFT long-sinc preset for a filter phase ID, if applicable.
#[inline]
pub fn sinc_long_preset_for_phase(phase_id: &str) -> Option<SincLongPreset> {
    if is_sinc_m_phase(phase_id) {
        Some(SincLongPreset::SincM)
    } else if is_poly_ext3_phase(phase_id) {
        Some(SincLongPreset::PolyExt3)
    } else {
        None
    }
}
