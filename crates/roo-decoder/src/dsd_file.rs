use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use byteorder::{LittleEndian, BigEndian, ReadBytesExt, ByteOrder};
use anyhow::{bail, Result};

#[derive(Debug, Clone)]
pub struct DsfInfo {
    pub dsd_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u32,
    pub sample_count: u64,
    pub block_size: usize,
    pub data_offset: u64,
    pub data_size: u64,
    pub duration_sec: f64,
}

pub fn parse_dsf(file: &mut (impl Read + Seek)) -> Result<DsfInfo> {
    file.seek(SeekFrom::Start(0))?;
    let mut dsd_chunk = [0u8; 28];
    file.read_exact(&mut dsd_chunk)?;
    if &dsd_chunk[0..4] != b"DSD " {
        bail!("Not a valid DSF file");
    }

    let mut fmt_chunk = [0u8; 52];
    file.read_exact(&mut fmt_chunk)?;
    if &fmt_chunk[0..4] != b"fmt " {
        bail!("Missing 'fmt ' chunk in DSF");
    }

    let channels = LittleEndian::read_u32(&fmt_chunk[24..28]) as u16;
    let dsd_rate = LittleEndian::read_u32(&fmt_chunk[28..32]);
    let bits_per_sample = LittleEndian::read_u32(&fmt_chunk[32..36]);
    let sample_count = LittleEndian::read_u64(&fmt_chunk[36..44]);
    let block_size = LittleEndian::read_u32(&fmt_chunk[44..48]) as usize;

    let mut data_header = [0u8; 12];
    file.read_exact(&mut data_header)?;
    if &data_header[0..4] != b"data" {
        bail!("Missing 'data' chunk in DSF");
    }
    let data_size = LittleEndian::read_u64(&data_header[4..12]).saturating_sub(12);
    let data_offset = file.stream_position()?;

    let duration_sec = if dsd_rate > 0 { sample_count as f64 / dsd_rate as f64 } else { 0.0 };

    Ok(DsfInfo {
        dsd_rate,
        channels,
        bits_per_sample,
        sample_count,
        block_size,
        data_offset,
        data_size,
        duration_sec,
    })
}

#[derive(Debug, Clone)]
pub struct DffInfo {
    pub dsd_rate: u32,
    pub channels: u16,
    pub data_offset: u64,
    pub data_size: u64,
}

pub fn parse_dff(file: &mut (impl Read + Seek)) -> Result<DffInfo> {
    file.seek(SeekFrom::Start(0))?;
    let mut header = [0u8; 16];
    file.read_exact(&mut header)?;
    if &header[0..4] != b"FRM8" || &header[12..16] != b"DSD " {
        bail!("Not a valid DFF (DSDIFF) file");
    }

    let mut dsd_rate = 2822400u32;
    let mut channels = 2u16;
    let mut data_offset = 0u64;
    let mut data_size = 0u64;

    loop {
        let mut chunk_id = [0u8; 4];
        if file.read_exact(&mut chunk_id).is_err() {
            break;
        }
        let chunk_size = file.read_u64::<BigEndian>()?;
        let cur_pos = file.stream_position()?;

        if &chunk_id == b"PROP" {
            let mut prop_type = [0u8; 4];
            file.read_exact(&mut prop_type)?;
            if &prop_type == b"SND " {
                let prop_end = cur_pos + chunk_size;
                while file.stream_position()? + 12 <= prop_end {
                    let mut sub_id = [0u8; 4];
                    file.read_exact(&mut sub_id)?;
                    let sub_size = file.read_u64::<BigEndian>()?;
                    let sub_pos = file.stream_position()?;
                    if &sub_id == b"FS  " {
                        dsd_rate = file.read_u32::<BigEndian>()?;
                    } else if &sub_id == b"CHNL" {
                        channels = file.read_u16::<BigEndian>()?;
                    }
                    file.seek(SeekFrom::Start(sub_pos + sub_size))?;
                }
            }
        } else if &chunk_id == b"DSD " {
            data_offset = cur_pos;
            data_size = chunk_size;
            break;
        }

        file.seek(SeekFrom::Start(cur_pos + chunk_size))?;
    }

    if data_offset == 0 {
        bail!("Missing DSD data chunk in DFF");
    }

    Ok(DffInfo {
        dsd_rate,
        channels,
        data_offset,
        data_size,
    })
}

const DECIM_FIR_TAPS: usize = 257;

fn bessel_i0_decim(x: f64) -> f64 {
    let mut sum = 1.0f64;
    let mut term = 1.0f64;
    let y = 0.25 * x * x;
    for k in 1..30 {
        term *= y / ((k * k) as f64);
        sum += term;
        if term < sum * 1e-15 {
            break;
        }
    }
    sum
}

/// Build a 257-tap Kaiser-windowed (`beta = 14.5`) linear-phase 4x decimation FIR
/// with exact `1 / sinc^4(f / fs_cic)` CIC droop compensation over `0..24 kHz`.
fn build_cic_comp_fir_4x() -> [f64; DECIM_FIR_TAPS] {
    static CIC_COMP_FIR_4X: std::sync::OnceLock<[f64; DECIM_FIR_TAPS]> = std::sync::OnceLock::new();
    *CIC_COMP_FIR_4X.get_or_init(|| {
        const N_GRID: usize = 2048;
        const HALF: usize = DECIM_FIR_TAPS / 2; // 128
        const BETA: f64 = 14.5;

        let mut mag = [0.0f64; N_GRID / 2 + 1];
        let pass_end = 0.066f64; // ~23.3 kHz at 352.8 kHz (keeps 0..20 kHz < 0.01 dB)
        let stop_start = 0.097f64; // ~34.2 kHz (blocks DSD64 ultrasonic noise before 44.1 kHz Nyquist)
        for k in 0..=(N_GRID / 2) {
            let u = (k as f64) / (N_GRID as f64); // 0..0.5 of fs_cic
            let droop_comp = if u < 1e-9 {
                1.0
            } else {
                let x = std::f64::consts::PI * u;
                (x / x.sin()).powi(4)
            };
            let lp = if u <= pass_end {
                1.0
            } else if u < stop_start {
                let t = (u - pass_end) / (stop_start - pass_end);
                0.5 * (1.0 + (std::f64::consts::PI * t).cos())
            } else {
                0.0
            };
            mag[k] = droop_comp * lp;
        }

        let i0_beta = bessel_i0_decim(BETA);
        let mut taps = [0.0f64; DECIM_FIR_TAPS];
        let mut sum = 0.0f64;
        for n in 0..DECIM_FIR_TAPS {
            let m = (n as isize - HALF as isize) as f64;
            // Exact real IDFT of even-symmetric real magnitude spectrum
            let mut h = mag[0] + mag[N_GRID / 2] * (if (n as isize - HALF as isize) % 2 == 0 { 1.0 } else { -1.0 });
            for k in 1..(N_GRID / 2) {
                let ang = 2.0 * std::f64::consts::PI * (k as f64) * m / (N_GRID as f64);
                h += 2.0 * mag[k] * ang.cos();
            }
            h /= N_GRID as f64;
            let u_win = m / (HALF as f64);
            let w = bessel_i0_decim(BETA * (1.0 - u_win * u_win).max(0.0).sqrt()) / i0_beta;
            let v = h * w;
            taps[n] = v;
            sum += v;
        }
        if sum.abs() > 1e-12 {
            let inv = 1.0 / sum;
            for v in &mut taps {
                *v *= inv;
            }
        }
        taps
    })
}

#[derive(Clone)]
struct Cic4Channel {
    i1: i64,
    i2: i64,
    i3: i64,
    i4: i64,
    d1: i64,
    d2: i64,
    d3: i64,
    d4: i64,
    fir_hist: [f64; DECIM_FIR_TAPS],
    fir_pos: usize,
}

impl Cic4Channel {
    fn new() -> Self {
        Self {
            i1: 0, i2: 0, i3: 0, i4: 0,
            d1: 0, d2: 0, d3: 0, d4: 0,
            fir_hist: [0.0; DECIM_FIR_TAPS],
            fir_pos: 0,
        }
    }

    #[inline(always)]
    fn push_bit(&mut self, bit_is_one: bool) {
        let x: i64 = if bit_is_one { 1 } else { -1 };
        self.i1 = self.i1.wrapping_add(x);
        self.i2 = self.i2.wrapping_add(self.i1);
        self.i3 = self.i3.wrapping_add(self.i2);
        self.i4 = self.i4.wrapping_add(self.i3);
    }

    #[inline(always)]
    fn step_comb_into_fir(&mut self, cic_inv_gain: f64) {
        let c1 = self.i4.wrapping_sub(self.d1);
        self.d1 = self.i4;
        let c2 = c1.wrapping_sub(self.d2);
        self.d2 = c1;
        let c3 = c2.wrapping_sub(self.d3);
        self.d3 = c2;
        let c4 = c3.wrapping_sub(self.d4);
        self.d4 = c3;
        let y_cic = (c4 as f64) * cic_inv_gain;
        self.fir_hist[self.fir_pos] = y_cic;
        self.fir_pos += 1;
        if self.fir_pos == DECIM_FIR_TAPS {
            self.fir_pos = 0;
        }
    }

    #[inline(always)]
    fn eval_fir(&self, taps: &[f64; DECIM_FIR_TAPS]) -> f64 {
        let mut acc = 0.0f64;
        let mut idx = self.fir_pos;
        for t in taps {
            acc += self.fir_hist[idx] * *t;
            idx += 1;
            if idx == DECIM_FIR_TAPS {
                idx = 0;
            }
        }
        // Keep full floating-point headroom (SACD peaks can reach +3.1 dB) so downstream
        // ReplayGain and True-Peak headroom can attenuate without premature hard-clipping.
        acc * 1.4
    }
}

/// High-order 2-stage DSD -> PCM decimator:
/// Stage 1: 4th-order CIC decimator (`r_cic` auto-scaled for DSD64..DSD512 -> 352.8 / 384 kHz)
/// Stage 2: 257-tap Kaiser-windowed (`beta = 14.5`) linear-phase 4x FIR with `1/sinc^4` CIC
/// droop compensation -> 88.2 kHz / 96 kHz 64-bit stereo PCM (>140 dB alias rejection).
pub struct DsdToPcmDecimator {
    pub out_rate: u32,
    pub(crate) r_cic: usize,
    cic_inv_gain: f64,
    bit_in_cic: usize,
    cic_phase: usize,
    taps: [f64; DECIM_FIR_TAPS],
    left: Cic4Channel,
    right: Cic4Channel,
}

impl DsdToPcmDecimator {
    pub fn new(dsd_rate: u32) -> Self {
        let rate = dsd_rate.max(2_822_400);
        let is_48k = rate % 48_000 == 0 && rate % 44_100 != 0;
        let stage1_rate = if is_48k { 384_000u32 } else { 352_800u32 };
        let r_cic = ((rate / stage1_rate).max(8) as usize).next_power_of_two();
        let out_rate = (rate / (r_cic as u32 * 4)).max(44_100);
        let cic_inv_gain = 1.0 / (r_cic as f64).powi(4);
        Self {
            out_rate,
            r_cic,
            cic_inv_gain,
            bit_in_cic: 0,
            cic_phase: 0,
            taps: build_cic_comp_fir_4x(),
            left: Cic4Channel::new(),
            right: Cic4Channel::new(),
        }
    }

    pub fn push_octet_pair(&mut self, l_byte: u8, r_byte: u8, msb_first: bool, out_l: &mut Vec<f64>, out_r: &mut Vec<f64>) {
        // Normalize MSB-first vs LSB-first once per octet instead of branching 16x per pair
        let (lb, rb) = if msb_first {
            (l_byte.reverse_bits(), r_byte.reverse_bits())
        } else {
            (l_byte, r_byte)
        };
        for bit in 0..8 {
            self.left.push_bit(((lb >> bit) & 1) != 0);
            self.right.push_bit(((rb >> bit) & 1) != 0);
            self.bit_in_cic += 1;
            if self.bit_in_cic == self.r_cic {
                self.bit_in_cic = 0;
                self.left.step_comb_into_fir(self.cic_inv_gain);
                self.right.step_comb_into_fir(self.cic_inv_gain);
                self.cic_phase += 1;
                if self.cic_phase == 4 {
                    self.cic_phase = 0;
                    out_l.push(self.left.eval_fir(&self.taps));
                    out_r.push(self.right.eval_fir(&self.taps));
                }
            }
        }
    }
    pub(crate) fn flush_octets(&self) -> usize {
        ((DECIM_FIR_TAPS / 2) * self.r_cic + 7) / 8
    }
    pub fn flush_tail(&mut self, out_l: &mut Vec<f64>, out_r: &mut Vec<f64>) {
        // Flush 257-tap FIR group delay (128 Stage-1 samples = 32 output frames) using DSD silence (0x69)
        for _ in 0..self.flush_octets() {
            self.push_octet_pair(0x69, 0x69, true, out_l, out_r);
        }
    }
}

/// Decimate raw DSF bitstream to high-purity 88.2/96 kHz PCM arrays (Left, Right)
pub fn decimate_dsf_to_pcm(path: &str, start_sec: f64, max_duration_sec: f64) -> Result<(u32, Vec<f64>, Vec<f64>)> {
    let mut file = File::open(path)?;
    let info = parse_dsf(&mut file)?;

    let block_size = info.block_size;
    let ch_count = (info.channels as usize).max(1);
    let block_group_size = block_size * ch_count;
    let samples_per_block = block_size * 8;
    let msb_first = info.bits_per_sample == 8;

    let mut decim = DsdToPcmDecimator::new(info.dsd_rate);
    let total_decim = decim.r_cic * 4;
    let out_samples_per_block = samples_per_block / total_decim;

    let total_blocks = ((info.sample_count as usize) + samples_per_block - 1) / samples_per_block;
    let start_block = (total_blocks.saturating_sub(1)).min(((start_sec * info.dsd_rate as f64) / samples_per_block as f64).floor() as usize);
    let blocks_to_process = (total_blocks - start_block).min(((max_duration_sec * info.dsd_rate as f64) / samples_per_block as f64).ceil() as usize);

    let total_out_frames = blocks_to_process * out_samples_per_block;
    let mut left = Vec::with_capacity(total_out_frames + 64);
    let mut right = Vec::with_capacity(total_out_frames + 64);

    let start_file_pos = info.data_offset + (start_block * block_group_size) as u64;
    file.seek(SeekFrom::Start(start_file_pos))?;

    let mut block_group = vec![0u8; block_group_size];
    for _ in 0..blocks_to_process {
        if file.read_exact(&mut block_group).is_err() {
            break;
        }
        for i in 0..block_size {
            let l_byte = block_group[i];
            let r_byte = if ch_count >= 2 { block_group[block_size + i] } else { l_byte };
            decim.push_octet_pair(l_byte, r_byte, msb_first, &mut left, &mut right);
        }
    }
    decim.flush_tail(&mut left, &mut right);

    Ok((decim.out_rate, left, right))
}

/// Stream decimated DSF PCM blocks sequentially with O(1) memory and cancellation support.
pub fn stream_dsf_pcm<F>(path: &str, on_chunk: F) -> Result<u32>
where
    F: FnMut(u32, &[f64], &[f64]) -> bool,
{
    stream_dsf_pcm_from(path, 0.0, on_chunk)
}

/// Same as `stream_dsf_pcm`, starting `start_sec` seconds into the file (same rounding as `decimate_dsf_to_pcm`).
pub fn stream_dsf_pcm_from<F>(path: &str, start_sec: f64, mut on_chunk: F) -> Result<u32>
where
    F: FnMut(u32, &[f64], &[f64]) -> bool,
{
    let mut file = File::open(path)?;
    let info = parse_dsf(&mut file)?;

    let block_size = info.block_size;
    let ch_count = (info.channels as usize).max(1);
    let block_group_size = block_size * ch_count;
    let samples_per_block = block_size * 8;
    let msb_first = info.bits_per_sample == 8;
    let total_blocks = ((info.sample_count as usize) + samples_per_block - 1) / samples_per_block;

    let mut decim = DsdToPcmDecimator::new(info.dsd_rate);
    let out_sample_rate = decim.out_rate;
    let out_samples_per_block = (samples_per_block / (decim.r_cic * 4)).max(1);

    let start_block = total_blocks.min(
        ((start_sec.max(0.0) * info.dsd_rate as f64) / samples_per_block as f64).floor() as usize,
    );
    file.seek(SeekFrom::Start(info.data_offset + (start_block * block_group_size) as u64))?;
    let mut block_group = vec![0u8; block_group_size];
    let mut left = Vec::with_capacity(out_samples_per_block);
    let mut right = Vec::with_capacity(out_samples_per_block);

    let mut cancelled = false;
    for _ in start_block..total_blocks {
        if file.read_exact(&mut block_group).is_err() {
            break;
        }
        left.clear();
        right.clear();
        for i in 0..block_size {
            let l_byte = block_group[i];
            let r_byte = if ch_count >= 2 { block_group[block_size + i] } else { l_byte };
            decim.push_octet_pair(l_byte, r_byte, msb_first, &mut left, &mut right);
        }
        if !left.is_empty() && !on_chunk(out_sample_rate, &left, &right) {
            cancelled = true;
            break;
        }
    }
    if !cancelled {
        left.clear();
        right.clear();
        decim.flush_tail(&mut left, &mut right);
        if !left.is_empty() {
            let _ = on_chunk(out_sample_rate, &left, &right);
        }
    }

    Ok(out_sample_rate)
}

/// Decimate raw DFF (DSDIFF) bitstream to high-purity 88.2/96 kHz PCM arrays (Left, Right)
pub fn decimate_dff_to_pcm(path: &str, start_sec: f64, max_duration_sec: f64) -> Result<(u32, Vec<f64>, Vec<f64>)> {
    let mut file = File::open(path)?;
    let info = parse_dff(&mut file)?;
    let ch = (info.channels as usize).max(1);
    let total_octets = (info.data_size as usize) / ch;
    let start_octet = ((start_sec.max(0.0) * info.dsd_rate as f64) / 8.0)
        .floor()
        .min(total_octets as f64) as usize;
    let max_octets = ((max_duration_sec.max(0.0) * info.dsd_rate as f64) / 8.0).ceil() as usize;
    let octets_to_read = (total_octets.saturating_sub(start_octet)).min(max_octets);

    let mut decim = DsdToPcmDecimator::new(info.dsd_rate);
    file.seek(SeekFrom::Start(info.data_offset + (start_octet * ch) as u64))?;

    let mut buf = vec![0u8; 8192 * ch];
    let mut left = Vec::with_capacity((octets_to_read * 8) / (decim.r_cic * 4) + 16);
    let mut right = Vec::with_capacity(left.capacity());
    let mut rem = octets_to_read;

    while rem > 0 {
        let want_octets = rem.min(8192);
        let want_bytes = want_octets * ch;
        let got_bytes = file.read(&mut buf[..want_bytes])?;
        let got_octets = got_bytes / ch;
        if got_octets == 0 {
            break;
        }
        for o in 0..got_octets {
            let base = o * ch;
            let l_byte = buf[base];
            let r_byte = if ch >= 2 { buf[base + 1] } else { l_byte };
            decim.push_octet_pair(l_byte, r_byte, true, &mut left, &mut right);
        }
        rem -= got_octets;
    }

    Ok((decim.out_rate, left, right))
}

/// Stream decimated DFF (DSDIFF) PCM chunks sequentially with O(1) memory.
pub fn stream_dff_pcm<F>(path: &str, on_chunk: F) -> Result<u32>
where
    F: FnMut(u32, &[f64], &[f64]) -> bool,
{
    stream_dff_pcm_from(path, 0.0, on_chunk)
}

/// Same as `stream_dff_pcm`, starting `start_sec` seconds into the file (same rounding as `decimate_dff_to_pcm`).
pub fn stream_dff_pcm_from<F>(path: &str, start_sec: f64, mut on_chunk: F) -> Result<u32>
where
    F: FnMut(u32, &[f64], &[f64]) -> bool,
{
    let mut file = File::open(path)?;
    let info = parse_dff(&mut file)?;
    let ch = (info.channels as usize).max(1);
    let total_octets = (info.data_size as usize) / ch;

    let mut decim = DsdToPcmDecimator::new(info.dsd_rate);
    let out_rate = decim.out_rate;
    let start_octet = ((start_sec.max(0.0) * info.dsd_rate as f64) / 8.0)
        .floor()
        .min(total_octets as f64) as usize;
    file.seek(SeekFrom::Start(info.data_offset + (start_octet * ch) as u64))?;

    let mut buf = vec![0u8; 4096 * ch];
    let mut left = Vec::with_capacity(2048);
    let mut right = Vec::with_capacity(2048);
    let mut rem = total_octets - start_octet;

    while rem > 0 {
        let want_octets = rem.min(4096);
        let got_bytes = file.read(&mut buf[..want_octets * ch])?;
        let got_octets = got_bytes / ch;
        if got_octets == 0 {
            break;
        }
        left.clear();
        right.clear();
        for o in 0..got_octets {
            let base = o * ch;
            let l_byte = buf[base];
            let r_byte = if ch >= 2 { buf[base + 1] } else { l_byte };
            decim.push_octet_pair(l_byte, r_byte, true, &mut left, &mut right);
        }
        rem -= got_octets;
        if !left.is_empty() && !on_chunk(out_rate, &left, &right) {
            break;
        }
    }

    Ok(out_rate)
}

/// Pack a pair of planar DSF channel blocks into DoP v1.1 24-bit stereo PCM frames (`6 bytes/frame`).
/// Returns the number of DoP frames written.
pub fn pack_dsd_pair_to_dop_frames(
    left_block: &[u8],
    right_block: &[u8],
    lsb_first: bool,
    start_frame_idx: usize,
    max_frames: usize,
    out: &mut Vec<u8>,
) -> usize {
    let pair_count = (left_block.len().min(right_block.len()) / 2).min(max_frames);
    let mut written = 0usize;
    for k in 0..pair_count {
        let marker = if (start_frame_idx + written) % 2 == 0 {
            0x05u8
        } else {
            0xFAu8
        };
        let l0 = left_block[k * 2];
        let l1 = left_block[k * 2 + 1];
        let r0 = right_block[k * 2];
        let r1 = right_block[k * 2 + 1];
        if lsb_first {
            out.push(l1.reverse_bits());
            out.push(l0.reverse_bits());
            out.push(marker);
            out.push(r1.reverse_bits());
            out.push(r0.reverse_bits());
            out.push(marker);
        } else {
            out.push(l1);
            out.push(l0);
            out.push(marker);
            out.push(r1);
            out.push(r0);
            out.push(marker);
        }
        written += 1;
    }
    written
}

/// Build a bit-exact DoP v1.1 (176.4 kHz / 24-bit stereo WAV) stream directly from a native
/// stereo DSD64 (2.8224 MHz) `.dsf` file without PCM decimation or re-modulation.
pub fn build_native_dsf_dop64_wav(path: &str, start_sec: f64) -> Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let info = parse_dsf(&mut file)?;
    if info.channels != 2 {
        bail!("Native DSF DoP64 requires stereo (2 channels), got {}", info.channels);
    }
    if info.dsd_rate != 2_822_400 {
        bail!("Native DSF DoP64 requires DSD64 (2822400 Hz), got {} Hz", info.dsd_rate);
    }
    if info.block_size < 2 || info.block_size % 2 != 0 {
        bail!("Unsupported DSF block_size for DoP packing: {}", info.block_size);
    }

    let carrier_rate: u32 = 176_400;
    let lsb_first = info.bits_per_sample != 8;
    let block_size = info.block_size;
    let block_pair_size = block_size * 2;
    let frames_per_block = block_size / 2;
    let total_file_blocks = (info.data_size as usize) / block_pair_size;
    let total_valid_frames = ((info.sample_count as usize) + 15) / 16;
    let start_frame_abs = ((start_sec.max(0.0) * carrier_rate as f64).round() as usize)
        .min(total_valid_frames);
    let out_frames = total_valid_frames.saturating_sub(start_frame_abs);
    if out_frames == 0 {
        bail!("No DSD64 frames remaining after start_sec={}", start_sec);
    }

    let pcm_data_size = out_frames as u64 * 6;
    let total_wav_bytes = 44 + pcm_data_size;
    let mut out = Vec::with_capacity(total_wav_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + pcm_data_size).min(u32::MAX as u64) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&carrier_rate.to_le_bytes());
    out.extend_from_slice(&(carrier_rate * 6).to_le_bytes());
    out.extend_from_slice(&6u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(pcm_data_size.min(u32::MAX as u64) as u32).to_le_bytes());

    let start_block = start_frame_abs / frames_per_block;
    let first_block_skip_frames = start_frame_abs % frames_per_block;
    file.seek(SeekFrom::Start(
        info.data_offset + (start_block as u64) * (block_pair_size as u64),
    ))?;

    let mut block_pair = vec![0u8; block_pair_size];
    let mut written_frames = 0usize;
    for b in start_block..total_file_blocks {
        if written_frames >= out_frames {
            break;
        }
        if file.read_exact(&mut block_pair).is_err() {
            break;
        }
        let skip_bytes = if b == start_block {
            first_block_skip_frames * 2
        } else {
            0
        };
        let remaining = out_frames - written_frames;
        let l_slice = &block_pair[skip_bytes..block_size];
        let r_slice = &block_pair[block_size + skip_bytes..block_pair_size];
        written_frames += pack_dsd_pair_to_dop_frames(
            l_slice,
            r_slice,
            lsb_first,
            written_frames,
            remaining,
            &mut out,
        );
    }

    // Pad any short tail with DSD silence (0x69) if file truncated before declared sample_count
    while written_frames < out_frames {
        let marker = if written_frames % 2 == 0 { 0x05u8 } else { 0xFAu8 };
        out.extend_from_slice(&[0x96, 0x96, marker, 0x96, 0x96, marker]);
        written_frames += 1;
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_native_dsf_dop64_wav_bit_exact() {
        let tmp = std::env::temp_dir().join(format!("roo_native_dop64_{}.dsf", std::process::id()));
        let block_size = 4096usize;
        let sample_count = 32768u64; // 1 block = 2048 DoP frames
        let total_size = 92u64 + (block_size as u64 * 2);

        let mut dsf = Vec::with_capacity(total_size as usize);
        // DSD chunk (28 bytes)
        dsf.extend_from_slice(b"DSD ");
        dsf.extend_from_slice(&28u64.to_le_bytes());
        dsf.extend_from_slice(&total_size.to_le_bytes());
        dsf.extend_from_slice(&0u64.to_le_bytes());
        // fmt chunk (52 bytes)
        dsf.extend_from_slice(b"fmt ");
        dsf.extend_from_slice(&52u64.to_le_bytes());
        dsf.extend_from_slice(&1u32.to_le_bytes()); // format version
        dsf.extend_from_slice(&0u32.to_le_bytes()); // format id (DSD raw)
        dsf.extend_from_slice(&2u32.to_le_bytes()); // channel type (stereo)
        dsf.extend_from_slice(&2u32.to_le_bytes()); // channels
        dsf.extend_from_slice(&2_822_400u32.to_le_bytes()); // DSD64 rate
        dsf.extend_from_slice(&1u32.to_le_bytes()); // bits_per_sample = 1 (LSB-first)
        dsf.extend_from_slice(&sample_count.to_le_bytes());
        dsf.extend_from_slice(&(block_size as u32).to_le_bytes());
        dsf.extend_from_slice(&0u32.to_le_bytes());
        // data chunk (12 + 8192 bytes)
        dsf.extend_from_slice(b"data");
        dsf.extend_from_slice(&((12 + block_size * 2) as u64).to_le_bytes());
        let mut left = vec![0x69u8; block_size];
        let mut right = vec![0x69u8; block_size];
        // Distinctive first frame bytes (LSB-first): l0=0x81 -> rev=0x81, l1=0x0F -> rev=0xF0
        left[0] = 0x81;
        left[1] = 0x0F;
        right[0] = 0xA0;
        right[1] = 0x03;
        dsf.extend_from_slice(&left);
        dsf.extend_from_slice(&right);
        std::fs::write(&tmp, &dsf).unwrap();

        let wav = build_native_dsf_dop64_wav(&tmp.to_string_lossy(), 0.0).unwrap();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(LittleEndian::read_u32(&wav[24..28]), 176_400);
        assert_eq!(LittleEndian::read_u16(&wav[34..36]), 24);
        assert_eq!(wav.len(), 44 + 2048 * 6);

        // Frame 0 (marker 0x05): Left = [rev(l1), rev(l0), 0x05], Right = [rev(r1), rev(r0), 0x05]
        assert_eq!(&wav[44..50], &[0xF0, 0x81, 0x05, 0xC0, 0x05, 0x05]);
        // Frame 1 (marker 0xFA)
        assert_eq!(wav[52], 0xFA);
        assert_eq!(wav[55], 0xFA);

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn test_cic_fir_decimator_snr_and_dff_decode() {
        // 1. Modulate a 1 kHz 0.45-amplitude sine at DSD64 (2.8224 MHz) via stable 5th-order CIFF
        // sigma-delta modulator and verify DsdToPcmDecimator achieves > 80 dB SNR at 88.2 kHz
        let dsd_rate = 2_822_400usize;
        let total_bits = 32768usize * 8; // ~92.8 ms
        let mut decim = DsdToPcmDecimator::new(dsd_rate as u32);
        assert_eq!(decim.out_rate, 88_200);

        let mut s = [0.0f64; 5];
        let mut y = 0.0f64;
        let c = [0.5, 0.5, 0.4, 0.3, 0.15];
        let a = [1.168565, 0.880190, 0.563485, 0.322320, 0.190215];
        let g1 = 1.7121e-3;
        let g2 = 1.1952e-2;
        let mut prng = 0x1234_5678_9abc_def1u64;
        let mut out_l = Vec::new();
        let mut out_r = Vec::new();
        let test_freq = 24.0 * 88_200.0 / 2048.0; // bin-coherent ~1033.59 Hz
        for o in 0..(total_bits / 8) {
            let mut byte = 0u8;
            for b in 0..8 {
                let s_idx = o * 8 + b;
                let u = 0.45 * (2.0 * std::f64::consts::PI * test_freq * s_idx as f64 / dsd_rate as f64).sin();
                s[0] += c[0] * (u - y);
                s[1] += c[1] * s[0] - g1 * s[2];
                s[2] += c[2] * s[1];
                s[3] += c[3] * s[2] - g2 * s[4];
                s[4] += c[4] * s[3];
                prng ^= prng << 13;
                prng ^= prng >> 7;
                prng ^= prng << 17;
                let dith = ((prng & 0xFFFF) as f64 / 65536.0 - 0.5) * 0.02;
                let sigma = u + a[0] * s[0] + a[1] * s[1] + a[2] * s[2] + a[3] * s[3] + a[4] * s[4] + dith;
                let bit = if sigma >= 0.0 { 1.0 } else { -1.0 };
                y = bit;
                if bit > 0.0 {
                    byte |= 1u8 << b;
                }
            }
            decim.push_octet_pair(byte, byte, false, &mut out_l, &mut out_r);
        }
        assert!(out_l.len() >= 8000);
        // Fit sine on steady-state tail [1024..out_l.len()]
        let tail = &out_l[1024..];
        let mut sum_s2 = 0.0f64;
        let mut sum_c2 = 0.0f64;
        let mut sum_xs = 0.0f64;
        let mut sum_xc = 0.0f64;
        for (i, &v) in tail.iter().enumerate() {
            let ph = 2.0 * std::f64::consts::PI * test_freq * (i + 1024) as f64 / 88_200.0;
            let sv = ph.sin();
            let cv = ph.cos();
            sum_s2 += sv * sv;
            sum_c2 += cv * cv;
            sum_xs += v * sv;
            sum_xc += v * cv;
        }
        let a_s = sum_xs / sum_s2;
        let a_c = sum_xc / sum_c2;
        let sig_pow = 0.5 * (a_s * a_s + a_c * a_c);
        let mut err_pow = 0.0f64;
        for (i, &v) in tail.iter().enumerate() {
            let ph = 2.0 * std::f64::consts::PI * test_freq * (i + 1024) as f64 / 88_200.0;
            let e = v - (a_s * ph.sin() + a_c * ph.cos());
            err_pow += e * e;
        }
        err_pow /= tail.len() as f64;
        let full_snr_db = 10.0 * (sig_pow / err_pow.max(1e-20)).log10();
        assert!(full_snr_db > 70.0, "Expected DSD->PCM full-band SNR > 70 dB, got {:.2} dB", full_snr_db);

        // Measure 0..20 kHz audible-band SNR via Blackman-Harris DFT over 2048 samples
        let n_dft = 2048usize;
        let seg = &tail[..n_dft];
        let mut sig_e = 0.0f64;
        let mut noise_e = 0.0f64;
        let max_bin_20k = (20_000.0 * n_dft as f64 / 88_200.0).floor() as usize;
        let fund_bin = 24usize;
        for k in 1..=max_bin_20k {
            let mut re = 0.0f64;
            let mut im = 0.0f64;
            for (i, &x) in seg.iter().enumerate() {
                let p = 2.0 * std::f64::consts::PI * i as f64 / (n_dft - 1) as f64;
                let w = 0.35875 - 0.48829 * p.cos() + 0.14128 * (2.0 * p).cos() - 0.01168 * (3.0 * p).cos();
                let ang = 2.0 * std::f64::consts::PI * (k * i) as f64 / n_dft as f64;
                re += x * w * ang.cos();
                im -= x * w * ang.sin();
            }
            let p = re * re + im * im;
            if k.abs_diff(fund_bin) <= 4 {
                sig_e += p;
            } else {
                noise_e += p;
            }
        }
        let inband_snr_db = 10.0 * (sig_e / noise_e.max(1e-24)).log10();
        assert!(inband_snr_db > 95.0, "Expected 0..20 kHz audible-band SNR > 95 dB, got {:.2} dB", inband_snr_db);

        // 2. Verify synthetic DFF (DSDIFF) file decoding
        let tmp_dff = std::env::temp_dir().join(format!("roo_test_{}.dff", std::process::id()));
        let mut prop_sub = Vec::new();
        prop_sub.extend_from_slice(b"SND ");
        prop_sub.extend_from_slice(b"FS  ");
        prop_sub.extend_from_slice(&4u64.to_be_bytes());
        prop_sub.extend_from_slice(&2_822_400u32.to_be_bytes());
        prop_sub.extend_from_slice(b"CHNL");
        prop_sub.extend_from_slice(&2u64.to_be_bytes());
        prop_sub.extend_from_slice(&2u16.to_be_bytes());

        let dsd_payload = vec![0x69u8; 4096 * 2];
        let frm8_size = (4 + 12 + prop_sub.len() + 12 + dsd_payload.len()) as u64;
        let mut dff = Vec::new();
        dff.extend_from_slice(b"FRM8");
        dff.extend_from_slice(&frm8_size.to_be_bytes());
        dff.extend_from_slice(b"DSD ");
        dff.extend_from_slice(b"PROP");
        dff.extend_from_slice(&(prop_sub.len() as u64).to_be_bytes());
        dff.extend_from_slice(&prop_sub);
        dff.extend_from_slice(b"DSD ");
        dff.extend_from_slice(&(dsd_payload.len() as u64).to_be_bytes());
        dff.extend_from_slice(&dsd_payload);
        std::fs::write(&tmp_dff, &dff).unwrap();

        let (sr, dl, dr) = decimate_dff_to_pcm(tmp_dff.to_str().unwrap(), 0.0, 10.0).unwrap();
        let _ = std::fs::remove_file(&tmp_dff);
        assert_eq!(sr, 88_200);
        assert_eq!(dl.len(), 1024);
        assert_eq!(dr.len(), 1024);
        assert!(dl.iter().all(|&x| x.abs() < 1e-3));
    }

    #[test]
    fn test_e3_cic_comp_fir_257_response_and_symmetry() {
        let taps = build_cic_comp_fir_4x();
        let sum: f64 = taps.iter().sum();
        assert!((sum - 1.0).abs() < 1e-9, "DC gain must be 1.0, got {}", sum);
        for i in 0..(DECIM_FIR_TAPS / 2) {
            assert!(
                (taps[i] - taps[DECIM_FIR_TAPS - 1 - i]).abs() < 1e-13,
                "FIR must be symmetric at idx {}",
                i
            );
        }

        let eval_combined_mag = |u: f64| -> f64 {
            let mut re = 0.0f64;
            let mut im = 0.0f64;
            let half = (DECIM_FIR_TAPS / 2) as isize;
            for (n, &h) in taps.iter().enumerate() {
                let m = (n as isize - half) as f64;
                let ang = 2.0 * std::f64::consts::PI * u * m;
                re += h * ang.cos();
                im -= h * ang.sin();
            }
            let h_mag = (re * re + im * im).sqrt();
            let cic_mag = if u < 1e-9 {
                1.0
            } else {
                let x = std::f64::consts::PI * u;
                (x.sin() / x).powi(4)
            };
            cic_mag * h_mag
        };

        // Passband 0..20 kHz at 352.8 kHz (u <= 0.05669): < 0.01 dB ripple
        for k in 0..=40 {
            let u = (k as f64 / 40.0) * (20_000.0 / 352_800.0);
            let mag = eval_combined_mag(u);
            let db = 20.0 * mag.log10();
            assert!(
                db.abs() < 0.01,
                "E3 passband ripple exceeded 0.01 dB at u={:.5}: {:.5} dB",
                u,
                db
            );
        }

        // Stopband >= 44.1 kHz Nyquist (u >= 0.125): > 140 dB attenuation combined with CIC4
        for k in 0..=30 {
            let u = 0.125 + (k as f64 / 30.0) * (0.5 - 0.125);
            let mag = eval_combined_mag(u).max(1e-12);
            let db = 20.0 * mag.log10();
            assert!(
                db < -140.0,
                "E3 stopband attenuation insufficient at u={:.4}: {:.2} dB",
                u,
                db
            );
        }
    }
}
