use rustfft::{FftPlanner, num_complex::Complex64};
use std::sync::Arc;

pub const CONV_FFT_SIZE: usize = 4096;
pub const CONV_BLOCK_SIZE: usize = CONV_FFT_SIZE / 2; // 2048
pub const CONV_MAX_IR_TAPS: usize = 262144;

pub fn next_pow2(n: usize) -> usize {
    if n <= 1 { return 1; }
    let mut p = 1;
    while p < n {
        p <<= 1;
    }
    p
}

pub fn ir_response_peak(ir: &[f64]) -> f64 {
    let taps = ir.len().min(CONV_MAX_IR_TAPS);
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

/// Linear convolution of a whole buffer, equal to `apply_stereo_aligned` of the engines but much
/// faster for long impulse responses, because no low latency is needed.
/// `irs` holds `[L, R]` or the true-stereo matrix `[LL, LR, RL, RR]`.
pub fn convolve_stereo_offline(in_l: &[f64], in_r: &[f64], irs: &[&[f64]]) -> Option<(Vec<f64>, Vec<f64>)> {
    let zero = Complex64::new(0.0, 0.0);
    let (ll, lr, rl, rr): (&[f64], &[f64], &[f64], &[f64]) = match irs {
        [l, r] => (l, &[], &[], r),
        [ll, lr, rl, rr] => (ll, lr, rl, rr),
        _ => return None,
    };
    if irs.iter().any(|ir| ir.is_empty()) {
        return None;
    }
    let taps = irs.iter().map(|ir| ir.len().min(CONV_MAX_IR_TAPS)).max()?;
    let size = next_pow2(4 * taps).max(CONV_FFT_SIZE);
    let hop = size - taps + 1;
    let mut planner = FftPlanner::new();
    let fwd = planner.plan_fft_forward(size);
    let inv = planner.plan_fft_inverse(size);
    let mut scratch = vec![zero; fwd.get_inplace_scratch_len().max(inv.get_inplace_scratch_len())];

    // Two real signals share one complex transform: `a + i*b`, separated by conjugate symmetry.
    let split = |z: Complex64, mirrored: Complex64| {
        let m = mirrored.conj();
        let d = z - m;
        ((z + m) * 0.5, Complex64::new(d.im * 0.5, -d.re * 0.5))
    };
    let mut spectrum = |a: &[f64], b: &[f64]| {
        let mut buf = vec![zero; size];
        let norm = 1.0 / size as f64;
        a.iter().take(taps).zip(&mut buf).for_each(|(&x, z)| z.re = x * norm);
        b.iter().take(taps).zip(&mut buf).for_each(|(&x, z)| z.im = x * norm);
        fwd.process_with_scratch(&mut buf, &mut scratch);
        buf
    };
    let direct = spectrum(ll, rr);
    let cross = (irs.len() == 4).then(|| spectrum(lr, rl));

    let n = in_l.len().min(in_r.len());
    let (mut out_l, mut out_r) = (vec![0.0f64; n], vec![0.0f64; n]);
    let mut buf = vec![zero; size];
    for pos in (0..n).step_by(hop) {
        let lead = taps - 1;
        for (i, z) in buf.iter_mut().enumerate() {
            *z = match (pos + i).checked_sub(lead) {
                Some(j) if j < n => Complex64::new(in_l[j], in_r[j]),
                _ => zero,
            };
        }
        fwd.process_with_scratch(&mut buf, &mut scratch);
        for k in 0..=size / 2 {
            let m = (size - k) % size;
            let (xl, xr) = split(buf[k], buf[m]);
            let (h_ll, h_rr) = split(direct[k], direct[m]);
            let (mut yl, mut yr) = (xl * h_ll, xr * h_rr);
            if let Some(cross) = &cross {
                let (h_lr, h_rl) = split(cross[k], cross[m]);
                yl += xr * h_rl;
                yr += xl * h_lr;
            }
            // Both outputs are real, so the mirrored bin follows from this one.
            buf[k] = Complex64::new(yl.re - yr.im, yl.im + yr.re);
            buf[m] = Complex64::new(yl.re + yr.im, yr.re - yl.im);
        }
        inv.process_with_scratch(&mut buf, &mut scratch);
        for (i, z) in buf[lead..].iter().take(n - pos).enumerate() {
            out_l[pos + i] = z.re;
            out_r[pos + i] = z.im;
        }
    }
    Some((out_l, out_r))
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

/// Resample an impulse response from `src_fs` to `dst_fs` using a 129-tap Kaiser-windowed
/// sinc interpolator (`beta = 12.5`), scaling amplitude by `src_fs / dst_fs` so frequency-domain gain stays invariant.
pub fn resample_ir_to_rate(ir: &[f64], src_fs: f64, dst_fs: f64) -> Vec<f64> {
    if ir.is_empty() || src_fs <= 0.0 || dst_fs <= 0.0 {
        return Vec::new();
    }
    if (src_fs - dst_fs).abs() < 1e-3 {
        return ir.iter().copied().take(CONV_MAX_IR_TAPS).collect();
    }

    let ratio = dst_fs / src_fs;
    let out_len = ((ir.len() as f64 * ratio).round() as usize).clamp(1, CONV_MAX_IR_TAPS);
    let cutoff = ratio.min(1.0);
    let half_win: isize = 64;
    const BETA: f64 = 12.5;
    let i0_beta = crate::fir::bessel_i0(BETA);
    let inv_ratio = src_fs / dst_fs;
    let gain_scale = inv_ratio * cutoff; // preserves unity passband gain
    let mut out = vec![0.0f64; out_len];

    for n in 0..out_len {
        let pos = n as f64 * inv_ratio;
        let center = pos.floor() as isize;
        let mut acc = 0.0f64;
        for m in (center - half_win + 1)..=(center + half_win) {
            if m < 0 || (m as usize) >= ir.len() {
                continue;
            }
            let x = pos - m as f64;
            let sinc_arg = std::f64::consts::PI * cutoff * x;
            let sinc = if sinc_arg.abs() < 1e-12 {
                1.0
            } else {
                sinc_arg.sin() / sinc_arg
            };
            let u = x / (half_win as f64);
            let win = if u.abs() >= 1.0 {
                0.0
            } else {
                crate::fir::bessel_i0(BETA * (1.0 - u * u).max(0.0).sqrt()) / i0_beta
            };
            acc += ir[m as usize] * sinc * win;
        }
        out[n] = acc * gain_scale;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_offline_convolution_matches_engines() {
        let noise = |seed: u64, n: usize| -> Vec<f64> {
            let mut s = seed;
            (0..n)
                .map(|_| {
                    s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                    (s >> 33) as f64 / 2f64.powi(30) - 1.0
                })
                .collect()
        };
        let irs: Vec<Vec<f64>> = (0..4).map(|i| noise(i + 1, 5000 + 700 * i as usize)).collect();
        for n in [1, 300, 2048, 90_001] {
            let (l, r) = (noise(11, n), noise(12, n));
            let mut stereo = ConvolutionEngine::new(48000.0, &irs[0], &irs[1]).unwrap();
            let mut matrix = TrueStereoConvolutionEngine::new(48000.0, &irs[0], &irs[1], &irs[2], &irs[3]).unwrap();
            for (expected, used) in [(stereo.apply_stereo_aligned(&l, &r), 2), (matrix.apply_stereo_aligned(&l, &r), 4)] {
                let refs: Vec<&[f64]> = irs[..used].iter().map(|v| v.as_slice()).collect();
                let got = convolve_stereo_offline(&l, &r, &refs).unwrap();
                assert_eq!(got.0.len(), n);
                for i in 0..n {
                    assert!((got.0[i] - expected.0[i]).abs() < 1e-9, "L {used} {n} {i}");
                    assert!((got.1[i] - expected.1[i]).abs() < 1e-9, "R {used} {n} {i}");
                }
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
        let ir_441 = resample_ir_to_rate(&ir, 48000.0, 44100.0);
        let sum_441: f64 = ir_441.iter().sum();
        assert!((sum_441 - 1.0).abs() < 1e-3, "DC gain at 44.1kHz = {}", sum_441);

        let ir_96 = resample_ir_to_rate(&ir, 48000.0, 96000.0);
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
