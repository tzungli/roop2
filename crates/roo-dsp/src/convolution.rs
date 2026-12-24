use rustfft::{num_complex::{Complex, Complex64}, FftNum, FftPlanner};
use std::sync::{Arc, Mutex, OnceLock};

pub const CONV_FFT_SIZE: usize = 4096;
pub const CONV_BLOCK_SIZE: usize = CONV_FFT_SIZE / 2; // 2048
/// Longest response of the live engines: over 5 s at 192 kHz
pub const CONV_MAX_IR_TAPS: usize = 1 << 20;

pub fn next_pow2(n: usize) -> usize {
    if n <= 1 { return 1; }
    let mut p = 1;
    while p < n {
        p <<= 1;
    }
    p
}

pub fn ir_response_peak(ir: &[f64]) -> f64 {
    let taps = ir.len();
    if taps == 0 { return 0.0; }
    let n = next_pow2(2.max(taps));

    let mut buf = vec![Complex64::new(0.0, 0.0); n];
    for i in 0..taps {
        buf[i].re = ir[i];
    }

    let mut planner = FftPlanner::new();
    let fft = planner.plan_fft_forward(n);
    fft.process(&mut buf);

    let mut peak = 0.0f64;
    for i in 0..=(n / 2) {
        let m = buf[i].norm();
        if m > peak {
            peak = m;
        }
    }
    peak
}

pub struct ConvPartition {
    pub h: Vec<Complex64>,
}

pub struct ChannelConv {
    pub parts: Vec<ConvPartition>,
    pub ring: Vec<Vec<Complex64>>,
    pub ring_pos: usize,
    pub window: Vec<f64>, // [prev B | cur B]
    pub fill_count: usize,
    pub out: Vec<f64>,
    pub out_pos: usize,
    pub out_len: usize,
    pub x_buf: Vec<Complex64>,
    pub y_buf: Vec<Complex64>,
    pub fft_scratch: Vec<Complex64>,
}

impl ChannelConv {
    pub fn new(parts: Vec<ConvPartition>, k: usize) -> Self {
        let mut padded = parts;
        while padded.len() < k {
            padded.push(ConvPartition { h: vec![Complex64::new(0.0, 0.0); CONV_FFT_SIZE] });
        }
        let ring = vec![vec![Complex64::new(0.0, 0.0); CONV_FFT_SIZE]; k];
        Self {
            parts: padded,
            ring,
            ring_pos: 0,
            window: vec![0.0; CONV_FFT_SIZE],
            fill_count: 0,
            out: vec![0.0; CONV_BLOCK_SIZE],
            out_pos: 0,
            out_len: 0,
            x_buf: vec![Complex64::new(0.0, 0.0); CONV_FFT_SIZE],
            y_buf: vec![Complex64::new(0.0, 0.0); CONV_FFT_SIZE],
            fft_scratch: vec![Complex64::new(0.0, 0.0); CONV_FFT_SIZE],
        }
    }

    /// Go on from the audio that `other`, with the same impulse response, has received.
    fn copy_history(&mut self, other: &Self) {
        self.ring.clone_from(&other.ring);
        self.ring_pos = other.ring_pos;
        self.window.clone_from(&other.window);
        self.fill_count = other.fill_count;
        self.out.clone_from(&other.out);
        self.out_pos = other.out_pos;
        self.out_len = other.out_len;
    }
}

pub struct ConvolutionEngine {
    pub fs: f64,
    pub k: usize,
    pub left: ChannelConv,
    pub right: ChannelConv,
    fft_fwd: Arc<dyn rustfft::Fft<f64>>,
    fft_inv: Arc<dyn rustfft::Fft<f64>>,
    worker: Option<crate::CompanionWorker>,
}

const _: () = assert!(std::mem::size_of::<Complex64>() == 16);

#[cfg(target_arch = "x86_64")]
#[cfg_attr(all(target_feature = "avx2", target_feature = "fma"), inline(always))]
#[cfg_attr(not(all(target_feature = "avx2", target_feature = "fma")), target_feature(enable = "avx2,fma"))]
unsafe fn complex_mul_acc_avx2_fma(x: &[Complex64], h: &[Complex64], y: &mut [Complex64]) {
    use std::arch::x86_64::*;
    let n = x.len().min(h.len()).min(y.len());
    let px = x.as_ptr() as *const f64;
    let ph = h.as_ptr() as *const f64;
    let py = y.as_mut_ptr() as *mut f64;

    let mut idx = 0usize;
    while idx + 4 <= n {
        let f = idx * 2;
        let vx0 = _mm256_loadu_pd(px.add(f));
        let vh0 = _mm256_loadu_pd(ph.add(f));
        let vy0 = _mm256_loadu_pd(py.add(f));
        let prod0 = _mm256_mul_pd(_mm256_unpackhi_pd(vx0, vx0), _mm256_permute_pd::<0x5>(vh0));
        let m0 = _mm256_fmaddsub_pd(_mm256_movedup_pd(vx0), vh0, prod0);
        _mm256_storeu_pd(py.add(f), _mm256_add_pd(vy0, m0));

        let vx1 = _mm256_loadu_pd(px.add(f + 4));
        let vh1 = _mm256_loadu_pd(ph.add(f + 4));
        let vy1 = _mm256_loadu_pd(py.add(f + 4));
        let prod1 = _mm256_mul_pd(_mm256_unpackhi_pd(vx1, vx1), _mm256_permute_pd::<0x5>(vh1));
        let m1 = _mm256_fmaddsub_pd(_mm256_movedup_pd(vx1), vh1, prod1);
        _mm256_storeu_pd(py.add(f + 4), _mm256_add_pd(vy1, m1));

        idx += 4;
    }
    if idx + 2 <= n {
        let f = idx * 2;
        let vx = _mm256_loadu_pd(px.add(f));
        let vh = _mm256_loadu_pd(ph.add(f));
        let vy = _mm256_loadu_pd(py.add(f));
        let prod = _mm256_mul_pd(_mm256_unpackhi_pd(vx, vx), _mm256_permute_pd::<0x5>(vh));
        _mm256_storeu_pd(py.add(f), _mm256_add_pd(vy, _mm256_fmaddsub_pd(_mm256_movedup_pd(vx), vh, prod)));
        idx += 2;
    }
    while idx < n {
        y[idx] += x[idx] * h[idx];
        idx += 1;
    }
}

#[inline(always)]
fn complex_mul_acc(x: &[Complex64], h: &[Complex64], y: &mut [Complex64]) {
    #[cfg(all(target_arch = "x86_64", target_feature = "avx2", target_feature = "fma"))]
    {
        unsafe { complex_mul_acc_avx2_fma(x, h, y); }
        return;
    }
    #[cfg(all(target_arch = "x86_64", not(all(target_feature = "avx2", target_feature = "fma"))))]
    {
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            unsafe { complex_mul_acc_avx2_fma(x, h, y); }
            return;
        }
    }
    #[allow(unreachable_code)]
    {
        let n = x.len().min(h.len()).min(y.len());
        let mut i = 0usize;
        while i + 4 <= n {
            y[i] += x[i] * h[i];
            y[i + 1] += x[i + 1] * h[i + 1];
            y[i + 2] += x[i + 2] * h[i + 2];
            y[i + 3] += x[i + 3] * h[i + 3];
            i += 4;
        }
        while i < n {
            y[i] += x[i] * h[i];
            i += 1;
        }
    }
}

impl ConvolutionEngine {
    pub fn new(fs: f64, ir_l: &[f64], ir_r: &[f64]) -> Option<Self> {
        if fs <= 0.0 || ir_l.is_empty() || ir_r.is_empty() {
            return None;
        }
        let mut planner = FftPlanner::new();
        let fft_fwd = planner.plan_fft_forward(CONV_FFT_SIZE);
        let fft_inv = planner.plan_fft_inverse(CONV_FFT_SIZE);

        let parts_l = Self::build_partitions(ir_l, &fft_fwd)?;
        let parts_r = Self::build_partitions(ir_r, &fft_fwd)?;
        let k = parts_l.len().max(parts_r.len());

        let left = ChannelConv::new(parts_l, k);
        let right = ChannelConv::new(parts_r, k);

        let worker = if k >= 4 {
            Some(crate::CompanionWorker::new("roo-conv-worker"))
        } else {
            None
        };

        Some(Self {
            fs,
            k,
            left,
            right,
            fft_fwd,
            fft_inv,
            worker,
        })
    }

    fn build_partitions(ir: &[f64], fft: &Arc<dyn rustfft::Fft<f64>>) -> Option<Vec<ConvPartition>> {
        let taps = ir.len().min(CONV_MAX_IR_TAPS);
        if taps == 0 { return None; }
        let k = (taps + CONV_BLOCK_SIZE - 1) / CONV_BLOCK_SIZE;
        let mut parts = Vec::with_capacity(k);
        // Fold 1/N IFFT normalization directly into IR spectra at init time
        let inv_n = 1.0 / CONV_FFT_SIZE as f64;

        for step in 0..k {
            let start = step * CONV_BLOCK_SIZE;
            let len = (taps - start).min(CONV_BLOCK_SIZE);
            let mut buf = vec![Complex64::new(0.0, 0.0); CONV_FFT_SIZE];
            for i in 0..len {
                buf[i].re = ir[start + i] * inv_n;
            }
            fft.process(&mut buf);
            parts.push(ConvPartition { h: buf });
        }

        Some(parts)
    }

    fn process_channel_block(
        ch: &mut ChannelConv,
        k_total: usize,
        fft_fwd: &Arc<dyn rustfft::Fft<f64>>,
        fft_inv: &Arc<dyn rustfft::Fft<f64>>,
    ) {
        let req_scratch = fft_fwd.get_inplace_scratch_len().max(fft_inv.get_inplace_scratch_len());
        if ch.fft_scratch.len() < req_scratch {
            ch.fft_scratch.resize(req_scratch, Complex64::new(0.0, 0.0));
        }
        for i in 0..CONV_FFT_SIZE {
            ch.x_buf[i] = Complex64::new(ch.window[i], 0.0);
        }
        fft_fwd.process_with_scratch(&mut ch.x_buf, &mut ch.fft_scratch);

        ch.ring[ch.ring_pos].copy_from_slice(&ch.x_buf);
        ch.ring_pos = (ch.ring_pos + 1) % k_total;

        let half = CONV_FFT_SIZE / 2;
        let bins = half + 1;
        ch.y_buf[..bins].fill(Complex64::new(0.0, 0.0));

        // Real-input conjugate symmetry: accumulate only DC..Nyquist (N/2 + 1 bins)
        // via AVX2+FMA vectorized complex MAC.
        for k in 0..k_total {
            let x_idx = (ch.ring_pos + 2 * k_total - 1 - k) % k_total;
            let x = &ch.ring[x_idx][..bins];
            let h = &ch.parts[k].h[..bins];
            complex_mul_acc(x, h, &mut ch.y_buf[..bins]);
        }

        // Mirror conjugate-symmetric upper half once before inverse FFT
        for i in 1..half {
            ch.y_buf[CONV_FFT_SIZE - i] = ch.y_buf[i].conj();
        }

        fft_inv.process_with_scratch(&mut ch.y_buf, &mut ch.fft_scratch);

        // Overlap-save: valid linear convolution is the second half (1/N already folded into H)
        for i in 0..CONV_BLOCK_SIZE {
            ch.out[i] = ch.y_buf[CONV_BLOCK_SIZE + i].re;
        }
        ch.out_pos = 0;
        ch.out_len = CONV_BLOCK_SIZE;

        // Slide window: copy cur B to prev B
        ch.window.copy_within(CONV_BLOCK_SIZE..CONV_FFT_SIZE, 0);
    }

    #[inline]
    fn process_block_stereo(&mut self) {
        if let Some(ref worker) = self.worker {
            let left = &mut self.left;
            let right = &mut self.right;
            let k = self.k;
            let fwd = &self.fft_fwd;
            let inv = &self.fft_inv;
            worker.join(
                || Self::process_channel_block(left, k, fwd, inv),
                || Self::process_channel_block(right, k, fwd, inv),
            );
        } else {
            Self::process_channel_block(&mut self.left, self.k, &self.fft_fwd, &self.fft_inv);
            Self::process_channel_block(&mut self.right, self.k, &self.fft_fwd, &self.fft_inv);
        }
        self.left.fill_count = 0;
        self.right.fill_count = 0;
    }

    pub fn process_pair(&mut self, x_l: f64, x_r: f64) -> (f64, f64) {
        let b = CONV_BLOCK_SIZE;
        self.left.window[b + self.left.fill_count] = x_l;
        self.right.window[b + self.right.fill_count] = x_r;
        self.left.fill_count += 1;
        self.right.fill_count += 1;

        if self.left.fill_count == b {
            self.process_block_stereo();
        }

        let mut o_l = 0.0;
        let mut o_r = 0.0;
        if self.left.out_pos < self.left.out_len {
            o_l = self.left.out[self.left.out_pos];
            self.left.out_pos += 1;
        }
        if self.right.out_pos < self.right.out_len {
            o_r = self.right.out[self.right.out_pos];
            self.right.out_pos += 1;
        }

        (o_l, o_r)
    }

    pub fn apply_arrays(&mut self, in_l: &[f64], in_r: &[f64], out_l: &mut [f64], out_r: &mut [f64]) {
        let n = in_l.len().min(in_r.len()).min(out_l.len()).min(out_r.len());
        let b = CONV_BLOCK_SIZE;
        let mut pos = 0usize;

        let drain_prev = |ch: &mut ChannelConv, dst: &mut [f64]| {
            let count = dst.len();
            let avail = ch.out_len.saturating_sub(ch.out_pos);
            let copy_n = count.min(avail);
            if copy_n > 0 {
                dst[..copy_n].copy_from_slice(&ch.out[ch.out_pos..ch.out_pos + copy_n]);
                ch.out_pos += copy_n;
            }
            if copy_n < count {
                dst[copy_n..].fill(0.0);
            }
        };

        while pos < n {
            if self.left.fill_count != self.right.fill_count
                || self.left.out_pos != self.right.out_pos
                || self.left.out_len != self.right.out_len
            {
                let (ol, or) = self.process_pair(in_l[pos], in_r[pos]);
                out_l[pos] = ol;
                out_r[pos] = or;
                pos += 1;
                continue;
            }

            let space = b - self.left.fill_count;
            let rem = n - pos;
            if rem < space {
                let fc = self.left.fill_count;
                self.left.window[b + fc..b + fc + rem].copy_from_slice(&in_l[pos..pos + rem]);
                self.right.window[b + fc..b + fc + rem].copy_from_slice(&in_r[pos..pos + rem]);
                self.left.fill_count += rem;
                self.right.fill_count += rem;
                drain_prev(&mut self.left, &mut out_l[pos..pos + rem]);
                drain_prev(&mut self.right, &mut out_r[pos..pos + rem]);
                pos += rem;
            } else {
                let fc = self.left.fill_count;
                self.left.window[b + fc..b + fc + space].copy_from_slice(&in_l[pos..pos + space]);
                self.right.window[b + fc..b + fc + space].copy_from_slice(&in_r[pos..pos + space]);
                let pre = space - 1;
                if pre > 0 {
                    drain_prev(&mut self.left, &mut out_l[pos..pos + pre]);
                    drain_prev(&mut self.right, &mut out_r[pos..pos + pre]);
                }
                self.process_block_stereo();
                out_l[pos + pre] = self.left.out[0];
                out_r[pos + pre] = self.right.out[0];
                self.left.out_pos = 1;
                self.right.out_pos = 1;
                pos += space;
            }
        }
    }

    /// Convolve a full stereo buffer with exact latency compensation:
    /// flushes the 1-block (CONV_BLOCK_SIZE - 1) overlap-save pipeline delay
    /// so output sample `i` corresponds directly to linear convolution `y[i]`.
    pub fn apply_stereo_aligned(&mut self, in_l: &[f64], in_r: &[f64]) -> (Vec<f64>, Vec<f64>) {
        let n = in_l.len().min(in_r.len());
        let latency = CONV_BLOCK_SIZE - 1;
        let mut out_l = vec![0.0f64; n];
        let mut out_r = vec![0.0f64; n];

        for i in 0..n {
            let (ol, or) = self.process_pair(in_l[i], in_r[i]);
            if i >= latency {
                out_l[i - latency] = ol;
                out_r[i - latency] = or;
            }
        }
        for j in 0..latency {
            let (ol, or) = self.process_pair(0.0, 0.0);
            let idx = n + j;
            if idx >= latency && (idx - latency) < n {
                out_l[idx - latency] = ol;
                out_r[idx - latency] = or;
            }
        }
        (out_l, out_r)
    }
}

/// Response peak of an impulse response set as it is played: the first two channels, or the four of
/// a true-stereo matrix `[LL, LR, RL, RR]` with the paths into each ear added up.
pub fn ir_set_response_peak(channels: &[Vec<f64>]) -> f64 {
    let peak = |i: usize| channels.get(i).map_or(0.0, |c| ir_response_peak(c));
    if channels.len() == 4 {
        (peak(0) + peak(2)).max(peak(1) + peak(3))
    } else {
        peak(0).max(peak(1))
    }
}

/// An impulse response ready for one sample rate.
pub struct PreparedIr {
    /// `[L, R]` or the true-stereo matrix `[LL, LR, RL, RR]`
    channels: Vec<Vec<f64>>,
    /// Samples ahead of the main impulse, as in linear-phase responses. `convolve` removes this delay.
    delay: usize,
    spectra: OnceLock<PartitionedSpectra<f64>>,
    spectra_f32: OnceLock<PartitionedSpectra<f32>>,
}

impl PreparedIr {
    pub(crate) fn new(channels: Vec<Vec<f64>>, delay: usize) -> Self {
        Self { channels, delay, spectra: OnceLock::new(), spectra_f32: OnceLock::new() }
    }

    #[cfg(test)]
    pub(crate) fn first_channel(&self) -> (&[f64], usize) {
        (&self.channels[0], self.delay)
    }

    /// Bring the channels of an IR file to `dst_fs`. Mono serves both sides, and responses that would
    /// amplify are attenuated to unity.
    pub fn prepare(src_fs: u32, mut channels: Vec<Vec<f64>>, dst_fs: u32) -> Option<Self> {
        if channels.len() != 4 {
            channels.truncate(2);
        }
        if src_fs == 0 || dst_fs == 0 || channels.is_empty() || channels.iter().any(|c| c.is_empty()) {
            return None;
        }
        if src_fs != dst_fs {
            channels = std::thread::scope(|s| {
                let jobs: Vec<_> = channels
                    .iter()
                    .map(|c| s.spawn(move || resample_ir_to_rate(c, src_fs as f64, dst_fs as f64).0))
                    .collect();
                jobs.into_iter().map(|j| j.join().ok()).collect::<Option<_>>()
            })?;
        }
        if channels.len() == 1 {
            channels.push(channels[0].clone());
        }
        let peak = ir_set_response_peak(&channels);
        if peak > 1.0 {
            channels.iter_mut().flatten().for_each(|x| *x /= peak);
        }
        let main_impulse = |c: &Vec<f64>| {
            let (at, level) = c.iter().enumerate().fold((0, 0.0f64), |best, (i, v)| {
                if v.abs() > best.1 { (i, v.abs()) } else { best }
            });
            (level > 0.0).then_some(at)
        };
        // One common delay, so that the timing between the channels stays as measured.
        let delay = [channels.first(), channels.last()]
            .into_iter()
            .flatten()
            .filter_map(main_impulse)
            .min()
            .unwrap_or(0);
        Some(Self::new(channels, delay))
    }

    /// `prepare` for a file, with the last results kept. `read` returns the rate and channels.
    pub fn load(path: &str, dst_fs: u32, read: IrReader) -> Option<Arc<Self>> {
        type Key = (String, u32, Option<std::time::SystemTime>);
        static CACHE: Mutex<Vec<(Key, Arc<PreparedIr>)>> = Mutex::new(Vec::new());
        const KEEP: usize = 4;

        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        let key = (path.to_string(), dst_fs, modified);
        // Held while loading, so that parallel callers wait for one result.
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = cache.iter().position(|(k, _)| *k == key) {
            let hit = cache.remove(i);
            let ir = Arc::clone(&hit.1);
            cache.push(hit);
            return Some(ir);
        }
        let (src_fs, channels) = read(path)?;
        let ir = Arc::new(Self::prepare(src_fs, channels, dst_fs)?);
        if cache.len() >= KEEP {
            cache.remove(0);
        }
        cache.push((key, Arc::clone(&ir)));
        Some(ir)
    }

    pub fn delay(&self) -> usize {
        self.delay
    }

    pub fn taps(&self) -> usize {
        self.channels.iter().map(Vec::len).max().unwrap_or(0)
    }

    /// Convolve a whole buffer; output sample `i` belongs to input sample `i`.
    pub fn convolve(&self, in_l: &[f64], in_r: &[f64]) -> (Vec<f64>, Vec<f64>) {
        self.spectra.get_or_init(|| PartitionedSpectra::new(&self.channels)).convolve(in_l, in_r, self.delay)
    }

    /// `convolve` in 32-bit precision (error around -130 dBFS): several times faster on many cores,
    /// because memory bandwidth is the limit. Meant for measuring levels.
    pub fn convolve_f32(&self, in_l: &[f64], in_r: &[f64]) -> (Vec<f64>, Vec<f64>) {
        self.spectra_f32.get_or_init(|| PartitionedSpectra::new(&self.channels)).convolve(in_l, in_r, self.delay)
    }
}

/// Reads an IR file into its sample rate and channels.
pub type IrReader = fn(&str) -> Option<(u32, Vec<Vec<f64>>)>;

/// Spectra of an impulse response cut into blocks that fit the CPU caches.
struct PartitionedSpectra<T: FftNum> {
    block: usize,
    /// Per channel, per partition: bins `0..=block`
    parts: Vec<Vec<Vec<Complex<T>>>>,
    fwd: Arc<dyn rustfft::Fft<T>>,
    inv: Arc<dyn rustfft::Fft<T>>,
}

impl<T: FftNum + Into<f64>> PartitionedSpectra<T> {
    fn num(x: f64) -> T {
        T::from_f64(x).unwrap_or_else(T::zero)
    }

    fn new(channels: &[Vec<f64>]) -> Self {
        let taps = channels.iter().map(Vec::len).max().unwrap_or(1);
        let block = next_pow2(taps.div_ceil(4)).clamp(4096, 32_768);
        let size = 2 * block;
        let mut planner = FftPlanner::<T>::new();
        let fwd = planner.plan_fft_forward(size);
        let inv = planner.plan_fft_inverse(size);
        let parts = channels
            .iter()
            .map(|ch| {
                ch.chunks(block)
                    .map(|part| {
                        let mut buf = vec![Complex::new(T::zero(), T::zero()); size];
                        for (z, x) in buf.iter_mut().zip(part) {
                            z.re = Self::num(x / size as f64);
                        }
                        fwd.process(&mut buf);
                        buf.truncate(block + 1);
                        buf.shrink_to_fit();
                        buf
                    })
                    .collect()
            })
            .collect();
        Self { block, parts, fwd, inv }
    }

    fn convolve(&self, in_l: &[f64], in_r: &[f64], delay: usize) -> (Vec<f64>, Vec<f64>) {
        #[inline(always)]
        fn mul_acc<T: FftNum>(y: &mut [Complex<T>], x: &[Complex<T>], h: &[Complex<T>]) {
            for ((y, x), h) in y.iter_mut().zip(x).zip(h) {
                y.re = y.re + x.re * h.re - x.im * h.im;
                y.im = y.im + x.re * h.im + x.im * h.re;
            }
        }

        let (block, size) = (self.block, 2 * self.block);
        let bins = block + 1;
        let zero = Complex::new(T::zero(), T::zero());
        let half = Self::num(0.5);
        let n = in_l.len().min(in_r.len());
        let (mut out_l, mut out_r) = (vec![0.0f64; n], vec![0.0f64; n]);
        let count = self.parts.iter().map(Vec::len).max().unwrap_or(0);
        let mut ring = vec![(vec![zero; bins], vec![zero; bins]); count];
        let mut buf = vec![zero; size];
        let mut scratch =
            vec![zero; self.fwd.get_inplace_scratch_len().max(self.inv.get_inplace_scratch_len())];
        let (mut y_l, mut y_r) = (vec![zero; bins], vec![zero; bins]);

        for (index, pos) in (0..n + delay).step_by(block).enumerate() {
            for (i, z) in buf.iter_mut().enumerate() {
                *z = match (pos + i).checked_sub(block) {
                    Some(j) if j < n => Complex::new(Self::num(in_l[j]), Self::num(in_r[j])),
                    _ => zero,
                };
            }
            // Two real signals share one complex transform, separated by conjugate symmetry.
            self.fwd.process_with_scratch(&mut buf, &mut scratch);
            let slot = &mut ring[index % count];
            for k in 0..bins {
                let (z, m) = (buf[k], buf[(size - k) % size].conj());
                let d = z - m;
                slot.0[k] = (z + m).scale(half);
                slot.1[k] = Complex::new(d.im * half, T::zero() - d.re * half);
            }
            if pos + block <= delay {
                continue; // nothing of this block is kept
            }

            y_l.fill(zero);
            y_r.fill(zero);
            for p in 0..count.min(index + 1) {
                let (x_l, x_r) = &ring[(index + count - p) % count];
                let paths: &[(usize, bool, bool)] = if self.parts.len() == 4 {
                    &[(0, false, false), (1, false, true), (2, true, false), (3, true, true)]
                } else {
                    &[(0, false, false), (1, true, true)]
                };
                for &(ch, from_right, to_right) in paths {
                    if let Some(h) = self.parts[ch].get(p) {
                        mul_acc(
                            if to_right { &mut y_r } else { &mut y_l },
                            if from_right { x_r } else { x_l },
                            h,
                        );
                    }
                }
            }
            for k in 0..bins {
                let (a, b) = (y_l[k], y_r[k]);
                buf[k] = Complex::new(a.re - b.im, a.im + b.re);
                if k > 0 && k < block {
                    // Both outputs are real, so the mirrored bin follows from this one.
                    buf[size - k] = Complex::new(a.re + b.im, b.re - a.im);
                }
            }
            self.inv.process_with_scratch(&mut buf, &mut scratch);
            for (i, z) in buf[block..].iter().enumerate() {
                match (pos + i).checked_sub(delay) {
                    Some(at) if at < n => {
                        out_l[at] = z.re.into();
                        out_r[at] = z.im.into();
                    }
                    _ => {}
                }
            }
        }
        (out_l, out_r)
    }
}

/// Convolution of a live stream in place. Output lags by `CONV_BLOCK_SIZE - 1` samples plus the
/// delay contained in the impulse response.
pub struct LiveConvolver {
    ir: Arc<PreparedIr>,
    fs: f64,
    engine: LiveEngine,
}

enum LiveEngine {
    Stereo(ConvolutionEngine),
    Matrix(TrueStereoConvolutionEngine),
}

impl LiveConvolver {
    pub fn new(ir: Arc<PreparedIr>, fs: f64) -> Option<Self> {
        let engine = match &ir.channels[..] {
            [ll, lr, rl, rr] => LiveEngine::Matrix(TrueStereoConvolutionEngine::new(fs, ll, lr, rl, rr)?),
            [l, r] => LiveEngine::Stereo(ConvolutionEngine::new(fs, l, r)?),
            _ => return None,
        };
        Some(Self { ir, fs, engine })
    }

    /// Frames from the start of a stream to the main impulse of its first sample.
    pub fn lag(&self) -> usize {
        CONV_BLOCK_SIZE + self.ir.delay
    }

    /// Go on from the audio that `other` has received. `false` when it plays another response.
    pub fn continue_from(&mut self, other: &Self) -> bool {
        if !Arc::ptr_eq(&self.ir, &other.ir) || self.fs != other.fs {
            return false;
        }
        match (&mut self.engine, &other.engine) {
            (LiveEngine::Stereo(a), LiveEngine::Stereo(b)) => {
                a.left.copy_history(&b.left);
                a.right.copy_history(&b.right);
            }
            (LiveEngine::Matrix(a), LiveEngine::Matrix(b)) => {
                a.ll.copy_history(&b.ll);
                a.rr.copy_history(&b.rr);
            }
            _ => return false,
        }
        true
    }

    pub fn reset(&mut self) {
        if let Some(fresh) = Self::new(Arc::clone(&self.ir), self.fs) {
            *self = fresh;
        }
    }

    pub fn process_in_place(&mut self, left: &mut [f64], right: &mut [f64]) {
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            (*l, *r) = match &mut self.engine {
                LiveEngine::Stereo(e) => e.process_pair(*l, *r),
                LiveEngine::Matrix(e) => e.process_pair(*l, *r),
            };
        }
    }
}

/// 4-channel True-Stereo matrix convolution (`LL, LR, RL, RR`):
/// `out_l = conv(in_l, ll) + conv(in_r, rl)`
/// `out_r = conv(in_l, lr) + conv(in_r, rr)`
pub struct TrueStereoConvolutionEngine {
    pub fs: f64,
    pub k: usize,
    pub ll: ChannelConv,
    pub parts_lr: Vec<ConvPartition>,
    pub parts_rl: Vec<ConvPartition>,
    pub rr: ChannelConv,
    fft_fwd: Arc<dyn rustfft::Fft<f64>>,
    fft_inv: Arc<dyn rustfft::Fft<f64>>,
}

impl TrueStereoConvolutionEngine {
    pub fn new(
        fs: f64,
        ir_ll: &[f64],
        ir_lr: &[f64],
        ir_rl: &[f64],
        ir_rr: &[f64],
    ) -> Option<Self> {
        if fs <= 0.0
            || ir_ll.is_empty()
            || ir_lr.is_empty()
            || ir_rl.is_empty()
            || ir_rr.is_empty()
        {
            return None;
        }
        let mut planner = FftPlanner::new();
        let fft_fwd = planner.plan_fft_forward(CONV_FFT_SIZE);
        let fft_inv = planner.plan_fft_inverse(CONV_FFT_SIZE);

        let p_ll = ConvolutionEngine::build_partitions(ir_ll, &fft_fwd)?;
        let mut p_lr = ConvolutionEngine::build_partitions(ir_lr, &fft_fwd)?;
        let mut p_rl = ConvolutionEngine::build_partitions(ir_rl, &fft_fwd)?;
        let p_rr = ConvolutionEngine::build_partitions(ir_rr, &fft_fwd)?;
        let k = p_ll.len().max(p_lr.len()).max(p_rl.len()).max(p_rr.len());
        while p_lr.len() < k {
            p_lr.push(ConvPartition { h: vec![Complex64::new(0.0, 0.0); CONV_FFT_SIZE] });
        }
        while p_rl.len() < k {
            p_rl.push(ConvPartition { h: vec![Complex64::new(0.0, 0.0); CONV_FFT_SIZE] });
        }

        Some(Self {
            fs,
            k,
            ll: ChannelConv::new(p_ll, k),
            parts_lr: p_lr,
            parts_rl: p_rl,
            rr: ChannelConv::new(p_rr, k),
            fft_fwd,
            fft_inv,
        })
    }

    fn process_block_matrix(&mut self) {
        // 2x Forward FFT + 4x Frequency-Domain MAC + 2x Inverse FFT (halves FFT work vs 4 independent ChannelConvs)
        let k_total = self.k;
        let req_scratch = self
            .fft_fwd
            .get_inplace_scratch_len()
            .max(self.fft_inv.get_inplace_scratch_len());
        if self.ll.fft_scratch.len() < req_scratch {
            self.ll.fft_scratch.resize(req_scratch, Complex64::new(0.0, 0.0));
        }
        if self.rr.fft_scratch.len() < req_scratch {
            self.rr.fft_scratch.resize(req_scratch, Complex64::new(0.0, 0.0));
        }

        for i in 0..CONV_FFT_SIZE {
            self.ll.x_buf[i] = Complex64::new(self.ll.window[i], 0.0);
            self.rr.x_buf[i] = Complex64::new(self.rr.window[i], 0.0);
        }
        self.fft_fwd.process_with_scratch(&mut self.ll.x_buf, &mut self.ll.fft_scratch);
        self.fft_fwd.process_with_scratch(&mut self.rr.x_buf, &mut self.rr.fft_scratch);

        self.ll.ring[self.ll.ring_pos].copy_from_slice(&self.ll.x_buf);
        self.rr.ring[self.rr.ring_pos].copy_from_slice(&self.rr.x_buf);
        self.ll.ring_pos = (self.ll.ring_pos + 1) % k_total;
        self.rr.ring_pos = (self.rr.ring_pos + 1) % k_total;

        let half = CONV_FFT_SIZE / 2;
        let bins = half + 1;
        self.ll.y_buf[..bins].fill(Complex64::new(0.0, 0.0));
        self.rr.y_buf[..bins].fill(Complex64::new(0.0, 0.0));

        for k in 0..k_total {
            let x_idx = (self.ll.ring_pos + 2 * k_total - 1 - k) % k_total;
            let xl = &self.ll.ring[x_idx][..bins];
            let xr = &self.rr.ring[x_idx][..bins];
            // out_l = conv(in_l, ll) + conv(in_r, rl)
            complex_mul_acc(xl, &self.ll.parts[k].h[..bins], &mut self.ll.y_buf[..bins]);
            complex_mul_acc(xr, &self.parts_rl[k].h[..bins], &mut self.ll.y_buf[..bins]);
            // out_r = conv(in_l, lr) + conv(in_r, rr)
            complex_mul_acc(xl, &self.parts_lr[k].h[..bins], &mut self.rr.y_buf[..bins]);
            complex_mul_acc(xr, &self.rr.parts[k].h[..bins], &mut self.rr.y_buf[..bins]);
        }

        for i in 1..half {
            self.ll.y_buf[CONV_FFT_SIZE - i] = self.ll.y_buf[i].conj();
            self.rr.y_buf[CONV_FFT_SIZE - i] = self.rr.y_buf[i].conj();
        }

        self.fft_inv.process_with_scratch(&mut self.ll.y_buf, &mut self.ll.fft_scratch);
        self.fft_inv.process_with_scratch(&mut self.rr.y_buf, &mut self.rr.fft_scratch);

        for i in 0..CONV_BLOCK_SIZE {
            self.ll.out[i] = self.ll.y_buf[CONV_BLOCK_SIZE + i].re;
            self.rr.out[i] = self.rr.y_buf[CONV_BLOCK_SIZE + i].re;
        }
        self.ll.out_pos = 0;
        self.ll.out_len = CONV_BLOCK_SIZE;
        self.rr.out_pos = 0;
        self.rr.out_len = CONV_BLOCK_SIZE;

        self.ll.window.copy_within(CONV_BLOCK_SIZE..CONV_FFT_SIZE, 0);
        self.rr.window.copy_within(CONV_BLOCK_SIZE..CONV_FFT_SIZE, 0);
        self.ll.fill_count = 0;
        self.rr.fill_count = 0;
    }

    pub fn process_pair(&mut self, x_l: f64, x_r: f64) -> (f64, f64) {
        let b = CONV_BLOCK_SIZE;
        let fc = self.ll.fill_count;
        self.ll.window[b + fc] = x_l;
        self.rr.window[b + fc] = x_r;
        self.ll.fill_count = fc + 1;
        self.rr.fill_count = fc + 1;

        if self.ll.fill_count == b {
            self.process_block_matrix();
        }

        let o_l = if self.ll.out_pos < self.ll.out_len {
            let v = self.ll.out[self.ll.out_pos];
            self.ll.out_pos += 1;
            v
        } else {
            0.0
        };
        let o_r = if self.rr.out_pos < self.rr.out_len {
            let v = self.rr.out[self.rr.out_pos];
            self.rr.out_pos += 1;
            v
        } else {
            0.0
        };
        (o_l, o_r)
    }

    pub fn apply_stereo_aligned(&mut self, in_l: &[f64], in_r: &[f64]) -> (Vec<f64>, Vec<f64>) {
        let n = in_l.len().min(in_r.len());
        let latency = CONV_BLOCK_SIZE - 1;
        let mut out_l = vec![0.0f64; n];
        let mut out_r = vec![0.0f64; n];

        for i in 0..n {
            let (ol, or) = self.process_pair(in_l[i], in_r[i]);
            if i >= latency {
                out_l[i - latency] = ol;
                out_r[i - latency] = or;
            }
        }
        for j in 0..latency {
            let (ol, or) = self.process_pair(0.0, 0.0);
            let idx = n + j;
            if idx >= latency && (idx - latency) < n {
                out_l[idx - latency] = ol;
                out_r[idx - latency] = or;
            }
        }
        (out_l, out_r)
    }
}

/// Resample an impulse response with a Kaiser-windowed sinc whose response in the pass band stays the
/// same. Returns the samples and how many of them precede the time of the first input sample: a
/// response that starts at full level needs them to keep its bass.
pub fn resample_ir_to_rate(ir: &[f64], src_fs: f64, dst_fs: f64) -> (Vec<f64>, usize) {
    if ir.is_empty() || src_fs <= 0.0 || dst_fs <= 0.0 {
        return (Vec::new(), 0);
    }
    if (src_fs - dst_fs).abs() < 1e-3 {
        return (ir.to_vec(), 0);
    }

    const HALF_WIDTH: f64 = 256.0;
    const BETA: f64 = 12.5;
    let ratio = dst_fs / src_fs;
    let cutoff = ratio.min(1.0);
    let half = (HALF_WIDTH / cutoff).ceil() as usize;
    let gain = cutoff / ratio;
    let before = (half as f64 * ratio) as usize;
    let total = before + ((ir.len() - 1 + half) as f64 * ratio) as usize + 1;

    // Positions repeat every `up` output samples, which are `down` input samples.
    let (mut up, mut rest) = (dst_fs.round() as i64, src_fs.round() as i64);
    let down_hz = rest;
    while rest != 0 {
        (up, rest) = (rest, up % rest);
    }
    let down = down_hz / up;
    let up = dst_fs.round() as i64 / up;

    let i0_beta = crate::fir::bessel_i0(BETA);
    let mut kernel = vec![0.0f64; 2 * half];
    let mut out = vec![0.0f64; total];
    for phase in 0..(up as usize).min(total) {
        let at = (phase as i64 - before as i64) * down;
        let first = at.div_euclid(up) - half as i64 + 1;
        let frac = at.rem_euclid(up) as f64 / up as f64;
        for (i, h) in kernel.iter_mut().enumerate() {
            let x = frac + (half as f64 - 1.0) - i as f64;
            let arg = std::f64::consts::PI * cutoff * x;
            let sinc = if arg.abs() < 1e-12 { 1.0 } else { arg.sin() / arg };
            let u = x / half as f64;
            *h = gain * sinc * crate::fir::bessel_i0(BETA * (1.0 - u * u).max(0.0).sqrt()) / i0_beta;
        }
        for (turn, y) in out[phase..].iter_mut().step_by(up as usize).enumerate() {
            let start = first + turn as i64 * down;
            let skip = (-start).max(0) as usize;
            let from = (start + skip as i64) as usize;
            if skip >= kernel.len() || from >= ir.len() {
                continue;
            }
            let (x, h) = (&ir[from..], &kernel[skip..]);
            let len = x.len().min(h.len());
            let (x8, h8) = (x[..len].chunks_exact(8), h[..len].chunks_exact(8));
            let tail: f64 = x8.remainder().iter().zip(h8.remainder()).map(|(a, b)| a * b).sum();
            let mut acc = [0.0f64; 8];
            for (a, b) in x8.zip(h8) {
                for k in 0..8 {
                    acc[k] += a[k] * b[k];
                }
            }
            *y = tail + acc.iter().sum::<f64>();
        }
    }
    (out, before)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(seed: u64, n: usize) -> Vec<f64> {
        let mut s = seed;
        (0..n)
            .map(|_| {
                s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                (s >> 33) as f64 / 2f64.powi(30) - 1.0
            })
            .collect()
    }

    #[test]
    fn test_prepared_ir_matches_engines_and_removes_delay() {
        for taps in [5000, 40_000] {
            let irs: Vec<Vec<f64>> = (0..4).map(|i| noise(i + 1, taps + 700 * i as usize)).collect();
            for n in [1, 300, 4096, 90_001] {
                let (l, r) = (noise(11, n), noise(12, n));
                for (used, delay) in [(2, 0), (4, 0), (2, 1234), (4, 9000)] {
                    // The engines need trailing zeros to play out the part that the delay moves forward.
                    let pad = |x: &[f64]| [x, &vec![0.0; delay]].concat();
                    let expected = if used == 2 {
                        ConvolutionEngine::new(48000.0, &irs[0], &irs[1]).unwrap().apply_stereo_aligned(&pad(&l), &pad(&r))
                    } else {
                        TrueStereoConvolutionEngine::new(48000.0, &irs[0], &irs[1], &irs[2], &irs[3])
                            .unwrap()
                            .apply_stereo_aligned(&pad(&l), &pad(&r))
                    };
                    let ir = PreparedIr::new(irs[..used].to_vec(), delay);
                    let (got, rough) = (ir.convolve(&l, &r), ir.convolve_f32(&l, &r));
                    assert_eq!(got.0.len(), n);
                    for i in 0..n {
                        assert!((got.0[i] - expected.0[i + delay]).abs() < 1e-8, "L {used} {n} {i}");
                        assert!((got.1[i] - expected.1[i + delay]).abs() < 1e-8, "R {used} {n} {i}");
                        assert!((rough.0[i] - got.0[i]).abs() < 1e-2 && (rough.1[i] - got.1[i]).abs() < 1e-2);
                    }
                }
            }
        }
    }

    #[test]
    fn test_resampled_ir_keeps_response() {
        for (src, dst) in [(44_100.0, 48_000.0), (44_100.0, 96_000.0), (44_100.0, 192_000.0), (48_000.0, 44_100.0), (192_000.0, 44_100.0)] {
            // An impulse right at the start, and one inside the response
            for at in [0usize, 20, 3000] {
                let mut ir = vec![0.0; 4096];
                ir[at] = 1.0;
                let (out, before) = resample_ir_to_rate(&ir, src, dst);
                for f in [20.0, 1000.0, 10_000.0, 20_000.0] {
                    let w = 2.0 * std::f64::consts::PI * f / dst;
                    let origin = before as f64 + at as f64 * dst / src;
                    let sum: Complex64 =
                        out.iter().enumerate().map(|(i, v)| Complex64::from_polar(*v, -w * (i as f64 - origin))).sum();
                    assert!((sum - 1.0).norm() < 0.005, "{src}->{dst} impulse at {at}, {f} Hz: {sum}");
                }
            }
        }
    }

    #[test]
    fn test_long_linear_phase_ir_plays_in_time_at_high_rates() {
        let mut ir = vec![0.0; 131_072];
        ir[65_536] = 0.5;
        let ir = PreparedIr::prepare(44_100, vec![ir], 192_000).unwrap();
        assert!(ir.taps() > 570_000);
        let x: Vec<f64> = (0..60_000).map(|i| (i as f64 * 0.03).sin()).collect();
        let (l, r) = ir.convolve(&x, &x);
        // The centre falls between two samples at the new rate: allow for less than one sample
        for i in 2000..58_000 {
            assert!((l[i] - 0.5 * x[i]).abs() < 0.01 && (l[i] - r[i]).abs() < 1e-9, "sample {i}: {} {}", l[i], x[i]);
        }
    }

    #[test]
    fn test_live_convolver_equals_offline() {
        for used in [2usize, 4] {
            let ir = Arc::new(PreparedIr::new((0..used).map(|i| noise(i as u64 + 1, 6000)).collect(), 0));
            let (x, y) = (noise(21, 20_000), noise(22, 20_000));
            let (l, r) = ir.convolve(&x, &y);
            let mut live = LiveConvolver::new(ir, 48_000.0).unwrap();
            for _ in 0..2 {
                let (mut a, mut b) = (x.clone(), y.clone());
                for (p, q) in a.chunks_mut(352).zip(b.chunks_mut(352)) {
                    live.process_in_place(p, q);
                }
                let lag = CONV_BLOCK_SIZE - 1;
                for i in 0..x.len() - lag {
                    assert!((a[i + lag] - l[i]).abs() < 1e-8 && (b[i + lag] - r[i]).abs() < 1e-8, "{used} {i}");
                }
                live.reset();
            }
        }
    }

    #[test]
    fn test_apply_stereo_aligned_zero_latency() {
        let mut ir_l = vec![0.0; 2600];
        ir_l[5] = 0.75;
        ir_l[2500] = -0.25;
        let mut ir_r = vec![0.0; 2600];
        ir_r[0] = 1.0;

        let mut eng = ConvolutionEngine::new(48000.0, &ir_l, &ir_r).unwrap();
        let mut in_l = vec![0.0; 3000];
        let mut in_r = vec![0.0; 3000];
        in_l[0] = 1.0;
        in_r[10] = 0.5;

        let (out_l, out_r) = eng.apply_stereo_aligned(&in_l, &in_r);
        assert!((out_l[5] - 0.75).abs() < 1e-12, "L tap 5: {}", out_l[5]);
        assert!((out_l[2500] - (-0.25)).abs() < 1e-12, "L tap 2500: {}", out_l[2500]);
        assert!((out_r[10] - 0.5).abs() < 1e-12, "R tap 10: {}", out_r[10]);
    }

    #[test]
    fn test_resample_ir_preserves_dc_gain() {
        // Dirac delta at center of 48kHz IR
        let mut ir = vec![0.0; 129];
        ir[64] = 1.0;
        let (ir_441, _) = resample_ir_to_rate(&ir, 48000.0, 44100.0);
        let sum_441: f64 = ir_441.iter().sum();
        assert!((sum_441 - 1.0).abs() < 1e-3, "DC gain at 44.1kHz = {}", sum_441);

        let (ir_96, _) = resample_ir_to_rate(&ir, 48000.0, 96000.0);
        let sum_96: f64 = ir_96.iter().sum();
        assert!((sum_96 - 1.0).abs() < 1e-3, "DC gain at 96kHz = {}", sum_96);
    }

    #[test]
    fn test_true_stereo_4ch_matrix_convolution() {
        let mut ir_ll = vec![0.0; 2600];
        let mut ir_lr = vec![0.0; 2600];
        let mut ir_rl = vec![0.0; 2600];
        let mut ir_rr = vec![0.0; 2600];
        ir_ll[4] = 0.8;
        ir_lr[7] = -0.25; // L -> R crosstalk
        ir_rl[9] = 0.15;  // R -> L crosstalk
        ir_rr[4] = 0.7;

        let mut eng = TrueStereoConvolutionEngine::new(48000.0, &ir_ll, &ir_lr, &ir_rl, &ir_rr).unwrap();
        let mut in_l = vec![0.0; 3000];
        let mut in_r = vec![0.0; 3000];
        in_l[10] = 1.0;
        in_r[20] = 0.5;

        let (out_l, out_r) = eng.apply_stereo_aligned(&in_l, &in_r);
        assert!((out_l[14] - 0.8).abs() < 1e-12, "LL tap: {}", out_l[14]);
        assert!((out_l[29] - 0.5 * 0.15).abs() < 1e-12, "RL tap: {}", out_l[29]);
        assert!((out_r[17] - (-0.25)).abs() < 1e-12, "LR tap: {}", out_r[17]);
        assert!((out_r[24] - 0.5 * 0.7).abs() < 1e-12, "RR tap: {}", out_r[24]);
    }
}
