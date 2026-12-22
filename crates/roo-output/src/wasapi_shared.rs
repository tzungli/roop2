use anyhow::Result;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};

use roo_dsp::{
    build_precise_linear_filter, estimate_stereo_true_peak_8x, FirFilter,
    StereoTruePeakLimiter,
};
#[cfg(target_os = "windows")]
use roo_dsp::live_bridge::{try_open_local_url, LiveByteReader};

#[cfg(target_os = "windows")]
use windows::core::Interface;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE};
#[cfg(target_os = "windows")]
use windows::Win32::Media::Audio::{
    eConsole, eRender, AudioCategory_Media, AudioClientProperties, IAudioClient, IAudioClient2,
    IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMOPTIONS_RAW, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetThreadPriority, WaitForSingleObject,
    THREAD_PRIORITY_TIME_CRITICAL,
};

#[cfg(target_os = "windows")]
use crate::mmcss::{LockFreeByteRing, MmcssGuard};
#[cfg(target_os = "windows")]
use crate::probe::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use crate::wasapi_exclusive::ExclusiveStartOptions;

/// Target -0.5 dBTP True-Peak ceiling (0.9440608762859234) to strictly prevent
/// triggering Windows' built-in shared-mode `CAudioLimiter` (-0.14 dBFS threshold).
pub(crate) const SHARED_CAUDIO_LIMITER_CEILING: f64 = 0.94406;

/// Convert interleaved 24-bit (6 bytes/frame) or 32-bit (8 bytes/frame) little-endian stereo PCM
/// into normalized 64-bit float stereo channels `[-1.0, 1.0]`, reusing caller buffers.
pub(crate) fn pcm_bytes_to_f64_stereo_into(
    raw: &[u8],
    bytes_per_frame: usize,
    left: &mut Vec<f64>,
    right: &mut Vec<f64>,
) {
    left.clear();
    right.clear();
    if bytes_per_frame != 6 && bytes_per_frame != 8 {
        return;
    }
    let frames = raw.len() / bytes_per_frame;
    left.reserve(frames);
    right.reserve(frames);
    if bytes_per_frame == 8 {
        const INV_I32: f64 = 1.0 / 2_147_483_648.0;
        for f in 0..frames {
            let base = f * 8;
            let l = i32::from_le_bytes([raw[base], raw[base + 1], raw[base + 2], raw[base + 3]]);
            let r =
                i32::from_le_bytes([raw[base + 4], raw[base + 5], raw[base + 6], raw[base + 7]]);
            left.push(l as f64 * INV_I32);
            right.push(r as f64 * INV_I32);
        }
    } else {
        const INV_I24_SHIFT8: f64 = 1.0 / 2_147_483_648.0;
        for f in 0..frames {
            let base = f * 6;
            let l = i32::from_le_bytes([0, raw[base], raw[base + 1], raw[base + 2]]);
            let r = i32::from_le_bytes([0, raw[base + 3], raw[base + 4], raw[base + 5]]);
            left.push(l as f64 * INV_I24_SHIFT8);
            right.push(r as f64 * INV_I24_SHIFT8);
        }
    }
}

#[cfg(test)]
pub(crate) fn pcm_bytes_to_f64_stereo(raw: &[u8], bytes_per_frame: usize) -> (Vec<f64>, Vec<f64>) {
    let mut left = Vec::new();
    let mut right = Vec::new();
    pcm_bytes_to_f64_stereo_into(raw, bytes_per_frame, &mut left, &mut right);
    (left, right)
}

/// Apply 8x True-Peak overshoot protection targeting `-0.5 dBTP` (`0.94406`) so Windows
/// shared-mode `CAudioLimiter` never activates, then apply algebraic soft-knee guard on transients.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn apply_shared_headroom_protection(left: &mut [f64], right: &mut [f64]) {
    let n = left.len().min(right.len());
    if n == 0 {
        return;
    }
    let tp = estimate_stereo_true_peak_8x(&left[..n], &right[..n]);
    if tp > SHARED_CAUDIO_LIMITER_CEILING && tp.is_finite() {
        let scale = SHARED_CAUDIO_LIMITER_CEILING / tp;
        for s in left[..n].iter_mut() {
            *s *= scale;
        }
        for s in right[..n].iter_mut() {
            *s *= scale;
        }
    }
    // Gentle C1 soft-knee clamp below CAudioLimiter trigger
    const KNEE: f64 = 0.935;
    const MARGIN: f64 = SHARED_CAUDIO_LIMITER_CEILING - KNEE;
    for i in 0..n {
        let al = left[i].abs();
        if al > KNEE {
            let d = (al - KNEE) / MARGIN;
            left[i] = (KNEE + MARGIN * (d / (1.0 + d))).copysign(left[i]);
        }
        let ar = right[i].abs();
        if ar > KNEE {
            let d = (ar - KNEE) / MARGIN;
            right[i] = (KNEE + MARGIN * (d / (1.0 + d))).copysign(right[i]);
        }
    }
}

/// Pack 64-bit float stereo channels into interleaved 32-bit IEEE float (`f32`) byte frames
/// for WASAPI Shared Engine input (supporting 2+ channels by mapping stereo to FL/FR and zeroing extra channels).
pub(crate) fn pack_f64_stereo_to_f32_bytes(
    left: &[f64],
    right: &[f64],
    out_channels: usize,
    dst: &mut [u8],
) -> usize {
    let ch = out_channels.max(2);
    let bpf = ch * 4;
    let frames = left.len().min(right.len()).min(dst.len() / bpf);
    for f in 0..frames {
        let l_bytes = (left[f] as f32).to_le_bytes();
        let r_bytes = (right[f] as f32).to_le_bytes();
        let base = f * bpf;
        dst[base..base + 4].copy_from_slice(&l_bytes);
        dst[base + 4..base + 8].copy_from_slice(&r_bytes);
        if ch > 2 {
            dst[base + 8..base + bpf].fill(0);
        }
    }
    frames
}

/// High-precision chunked resampler from `src_rate` to WASAPI Shared mix `dst_rate` using
/// cached `roo-dsp` 140 dB Kaiser polyphase linear-phase FIR (`precise-linear`), with zero
/// per-chunk thread spawning and reusable internal buffers.
#[cfg(target_os = "windows")]
struct SharedChunkResampler {
    filter: Arc<FirFilter>,
    ratio: f64,
    out_cursor: f64,
    hist_l: Vec<f64>,
    hist_r: Vec<f64>,
}

#[cfg(target_os = "windows")]
impl SharedChunkResampler {
    fn new(src_rate: u32, dst_rate: u32) -> Self {
        let filter = roo_dsp::REGISTRY
            .build_filter_arc(dst_rate as f64, src_rate as f64, "precise-linear")
            .unwrap_or_else(|| Arc::new(build_precise_linear_filter(dst_rate as f64, src_rate as f64)));
        let ratio = dst_rate as f64 / src_rate as f64;
        Self {
            filter,
            ratio,
            out_cursor: 0.0,
            hist_l: Vec::with_capacity(8192),
            hist_r: Vec::with_capacity(8192),
        }
    }

    fn process_into(&mut self, in_l: &[f64], in_r: &[f64], out_l: &mut Vec<f64>, out_r: &mut Vec<f64>) {
        out_l.clear();
        out_r.clear();
        if in_l.is_empty() || in_r.is_empty() {
            return;
        }
        let guard_pad = ((-self.filter.lo).max(self.filter.hi) as f64 / self.ratio.max(0.1)).ceil()
            as usize
            + 64;
        self.hist_l.extend_from_slice(in_l);
        self.hist_r.extend_from_slice(in_r);

        let total_len = self.hist_l.len();
        let safe_in_end = total_len.saturating_sub(guard_pad);
        let start_out = self.out_cursor.floor() as usize;
        let target_out = ((safe_in_end as f64) * self.ratio).floor() as usize;

        if target_out > start_out {
            let n_out = target_out - start_out;
            out_l.resize(n_out, 0.0);
            out_r.resize(n_out, 0.0);
            // Single-threaded polyphase evaluation (zero OS thread spawn per 4096-frame chunk)
            let in_len = total_len;
            if let Some(ref phases) = self.filter.poly_phases {
                let p = phases.p;
                let q = phases.q;
                for i in 0..n_out {
                    let out_idx = start_out + i;
                    let phi = out_idx % p;
                    let entry = &phases.entries[phi];
                    let k_base = entry.k0 + (out_idx / p) as i32 * q as i32;
                    let t = entry.t;
                    if k_base >= 0 && (k_base as usize + t) <= in_len {
                        let start = k_base as usize;
                        let (l, r) = roo_dsp::fir::polyphase_dot_product_stereo(
                            &self.hist_l[start..start + t],
                            &self.hist_r[start..start + t],
                            &entry.g,
                        );
                        out_l[i] = l;
                        out_r[i] = r;
                    } else {
                        out_l[i] = roo_dsp::fir::fir_sample(&self.hist_l, in_len, out_idx, self.ratio, &self.filter);
                        out_r[i] = roo_dsp::fir::fir_sample(&self.hist_r, in_len, out_idx, self.ratio, &self.filter);
                    }
                }
            } else {
                for i in 0..n_out {
                    let out_idx = start_out + i;
                    out_l[i] = roo_dsp::fir::fir_sample(&self.hist_l, in_len, out_idx, self.ratio, &self.filter);
                    out_r[i] = roo_dsp::fir::fir_sample(&self.hist_r, in_len, out_idx, self.ratio, &self.filter);
                }
            }
            let keep_from = total_len.saturating_sub(guard_pad * 2);
            if keep_from > 0 {
                self.hist_l.drain(..keep_from);
                self.hist_r.drain(..keep_from);
            }
            let next_cursor = (target_out as f64) - (keep_from as f64 * self.ratio);
            self.out_cursor = next_cursor.max(0.0);
        }
    }
}

pub struct SharedOutputController {
    running: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    stop_signal: Arc<AtomicBool>,
    current_rate: Arc<Mutex<u32>>,
}

impl Default for SharedOutputController {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedOutputController {
    pub fn new() -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            paused: Arc::new(AtomicBool::new(false)),
            stop_signal: Arc::new(AtomicBool::new(false)),
            current_rate: Arc::new(Mutex::new(0)),
        }
    }

    pub fn start(&self) -> Result<()> {
        Ok(())
    }

    pub fn is_busy(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn pause(&self) -> bool {
        if self.running.load(Ordering::SeqCst) {
            self.paused.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    pub fn resume(&self) -> bool {
        if self.running.load(Ordering::SeqCst) {
            self.paused.store(false, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    pub fn stop(&self) {
        self.stop_signal.store(true, Ordering::SeqCst);
        self.running.store(false, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
        *self.current_rate.lock().unwrap() = 0;
    }

    pub fn start_stream<F>(&self, opts: ExclusiveStartOptions, emit_event: F) -> Result<(), String>
    where
        F: Fn(serde_json::Value) + Send + Sync + 'static,
    {
        self.stop();
        self.running.store(true, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
        self.stop_signal.store(false, Ordering::SeqCst);
        *self.current_rate.lock().unwrap() = opts.rate;

        let running = self.running.clone();
        let paused = self.paused.clone();
        let stop_signal = self.stop_signal.clone();

        thread::spawn(move || {
            let res = run_wasapi_shared_loop(&opts, &paused, &stop_signal, &emit_event);
            running.store(false, Ordering::SeqCst);
            if let Err(e) = res {
                emit_event(serde_json::json!({
                    "ev": "fail",
                    "code": "RP-WASAPI-SHARED-ERR",
                    "msg": e
                }));
            }
        });
        Ok(())
    }
}

#[cfg(target_os = "windows")]
enum SharedFeedSource {
    Direct(Box<dyn LiveByteReader>),
    Http(reqwest::blocking::Response),
}

#[cfg(target_os = "windows")]
impl SharedFeedSource {
    fn read_at(&mut self, offset: u64, dst: &mut [u8], stop: &AtomicBool) -> std::io::Result<usize> {
        match self {
            Self::Direct(reader) => reader.read_at(offset, dst, stop),
            Self::Http(resp) => resp.read(dst),
        }
    }
}

#[cfg(target_os = "windows")]
static LAST_WASAPI_SHARED_SIG: Mutex<Option<(String, u32)>> = Mutex::new(None);

#[cfg(target_os = "windows")]
fn run_wasapi_shared_loop<F>(
    opts: &ExclusiveStartOptions,
    paused: &Arc<AtomicBool>,
    stop_signal: &Arc<AtomicBool>,
    emit_event: &F,
) -> Result<(), String>
where
    F: Fn(serde_json::Value),
{
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let _mmcss_guard = MmcssGuard::enter_pro_audio();

        let src_bits: u16 = if opts.pcm_bits == Some(32) || opts.url.contains("bits=32") {
            32
        } else {
            24
        };
        let src_bpf = if src_bits == 32 { 8usize } else { 6usize };

        let mut source = if let Some(direct_reader) = try_open_local_url(&opts.url) {
            SharedFeedSource::Direct(direct_reader)
        } else {
            let resp = reqwest::blocking::Client::new()
                .get(&opts.url)
                .send()
                .map_err(|e| format!("Failed to connect shared audio stream: {}", e))?;
            SharedFeedSource::Http(resp)
        };

        // Read 44-byte WAV header if present
        let mut hdr = [0u8; 44];
        let mut got = 0usize;
        let hdr_stop = AtomicBool::new(false);
        while got < 44 && !stop_signal.load(Ordering::SeqCst) {
            match source.read_at(got as u64, &mut hdr[got..], &hdr_stop) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::Interrupted
                        || e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(format!("Failed reading shared stream WAV header: {}", e)),
            }
        }
        let mut leftover = Vec::new();
        let (detected_bpf, mut src_offset) = if got == 44 && &hdr[0..4] == b"RIFF" && &hdr[8..12] == b"WAVE" {
            let b = u16::from_le_bytes([hdr[34], hdr[35]]);
            let bpf = if b == 32 { 8 } else { 6 };
            (bpf, 44u64)
        } else {
            leftover.extend_from_slice(&hdr[..got]);
            (src_bpf, got as u64)
        };

        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("CoCreateInstance MMDeviceEnumerator failed: {}", e))?;

        let device = if !opts.device_id.is_empty() {
            let h_id: windows::core::HSTRING = opts.device_id.as_str().into();
            enumerator.GetDevice(&h_id).unwrap_or_else(|_| {
                enumerator.GetDefaultAudioEndpoint(eRender, eConsole).unwrap()
            })
        } else {
            enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| format!("GetDefaultAudioEndpoint failed: {}", e))?
        };

        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("Activate IAudioClient failed: {}", e))?;

        // Best-effort Raw mode to bypass OS / motherboard APO enhancements
        if let Ok(client2) = client.cast::<IAudioClient2>() {
            let props = AudioClientProperties {
                cbSize: std::mem::size_of::<AudioClientProperties>() as u32,
                bIsOffload: BOOL(0),
                eCategory: AudioCategory_Media,
                Options: AUDCLNT_STREAMOPTIONS_RAW,
            };
            let _ = client2.SetClientProperties(&props);
        }

        let mix_ptr = client
            .GetMixFormat()
            .map_err(|e| format!("GetMixFormat failed: {}", e))?;
        let mix_rate = (*mix_ptr).nSamplesPerSec.max(44_100);
        let mix_channels = (*mix_ptr).nChannels.max(2) as usize;
        CoTaskMemFree(Some(mix_ptr as *const _));

        let out_bpf = (mix_channels * 4) as u16;
        let mut wf = WAVEFORMATEXTENSIBLE::default();
        wf.Format.wFormatTag = 0xFFFE;
        wf.Format.nChannels = mix_channels as u16;
        wf.Format.nSamplesPerSec = mix_rate;
        wf.Format.wBitsPerSample = 32;
        wf.Format.nBlockAlign = out_bpf;
        wf.Format.nAvgBytesPerSec = mix_rate * out_bpf as u32;
        wf.Format.cbSize = 22;
        wf.Samples.wValidBitsPerSample = 32;
        wf.dwChannelMask = if mix_channels == 2 { 0x3 } else { 0 };
        wf.SubFormat = KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;

        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                200_000, // 20 ms low-latency shared buffer
                0,
                &wf as *const _ as *const WAVEFORMATEX,
                None,
            )
            .map_err(|e| format!("Initialize WASAPI shared mode failed: {}", e))?;

        let audio_event: HANDLE =
            CreateEventW(None, false, false, None).map_err(|e| format!("CreateEventW: {}", e))?;
        if let Err(e) = client.SetEventHandle(audio_event) {
            let _ = CloseHandle(audio_event);
            return Err(format!("SetEventHandle failed: {}", e));
        }

        let buffer_frame_count = match client.GetBufferSize() {
            Ok(n) => n,
            Err(e) => {
                let _ = CloseHandle(audio_event);
                return Err(format!("GetBufferSize failed: {}", e));
            }
        };

        let render_client: IAudioRenderClient = match client.GetService() {
            Ok(rc) => rc,
            Err(e) => {
                let _ = CloseHandle(audio_event);
                return Err(format!("GetService IAudioRenderClient failed: {}", e));
            }
        };

        emit_event(serde_json::json!({
            "ev": "ready",
            "mode": "shared-raw",
            "rate": mix_rate,
            "srcRate": opts.rate,
            "bits": 32,
            "channels": mix_channels
        }));

        // Ring carries converted 32-bit IEEE float frames matching mix_rate & mix_channels
        let ring_cap = ((mix_rate as usize) * (out_bpf as usize) * 2).max(256 * 1024);
        let ring = Arc::new(LockFreeByteRing::new(ring_cap));
        let reader_ring = ring.clone();
        let reader_stop = Arc::new(AtomicBool::new(false));
        let r_stop = reader_stop.clone();
        let src_rate = opts.rate.max(8_000);

        let reader_handle = thread::Builder::new()
            .name("wasapi-shared-dsp-reader".to_string())
            .spawn(move || {
                let mut raw_chunk = vec![0u8; detected_bpf * 4096];
                let mut carry = leftover;
                let mut resampler = if src_rate != mix_rate {
                    Some(SharedChunkResampler::new(src_rate, mix_rate))
                } else {
                    None
                };
                let mut limiter = StereoTruePeakLimiter::new(SHARED_CAUDIO_LIMITER_CEILING, mix_rate as f64);
                let mut src_l = Vec::with_capacity(4096);
                let mut src_r = Vec::with_capacity(4096);
                let mut rs_l = Vec::with_capacity(4096);
                let mut rs_r = Vec::with_capacity(4096);
                let mut out_bytes = Vec::new();
                // The limiter delays its output: drop the silence it starts with, flush it at the end.
                let mut skip = limiter.latency();
                let mut push = |out_l: &[f64], out_r: &[f64]| {
                    roo_dsp::vu_meter::feed_stereo(out_l, out_r);
                    let need_b = out_l.len() * (out_bpf as usize);
                    if out_bytes.len() < need_b {
                        out_bytes.resize(need_b, 0);
                    }
                    let packed_frames =
                        pack_f64_stereo_to_f32_bytes(out_l, out_r, mix_channels, &mut out_bytes[..need_b]);
                    let total_push = packed_frames * (out_bpf as usize);
                    let mut pushed = 0usize;
                    while pushed < total_push && !r_stop.load(Ordering::Relaxed) {
                        let w = reader_ring.push_slice(&out_bytes[pushed..total_push]);
                        if w == 0 {
                            thread::sleep(Duration::from_millis(2));
                        } else {
                            pushed += w;
                        }
                    }
                };

                while !r_stop.load(Ordering::Relaxed) {
                    if reader_ring.available_write() < (mix_channels * 4 * 4096) {
                        thread::sleep(Duration::from_millis(3));
                        continue;
                    }
                    match source.read_at(src_offset, &mut raw_chunk, &r_stop) {
                        Ok(0) => {
                            let mut tail_l = vec![0.0; limiter.latency()];
                            let mut tail_r = tail_l.clone();
                            limiter.process_block(&mut tail_l, &mut tail_r);
                            let from = skip.min(tail_l.len());
                            push(&tail_l[from..], &tail_r[from..]);
                            reader_ring.set_eof(true);
                            break;
                        }
                        Ok(n) => {
                            src_offset += n as u64;
                            carry.extend_from_slice(&raw_chunk[..n]);
                            let aligned = (carry.len() / detected_bpf) * detected_bpf;
                            if aligned == 0 {
                                continue;
                            }
                            pcm_bytes_to_f64_stereo_into(&carry[..aligned], detected_bpf, &mut src_l, &mut src_r);
                            carry.drain(..aligned);

                            let (out_l, out_r): (&mut Vec<f64>, &mut Vec<f64>) = if let Some(ref mut rs) = resampler {
                                rs.process_into(&src_l, &src_r, &mut rs_l, &mut rs_r);
                                (&mut rs_l, &mut rs_r)
                            } else {
                                (&mut src_l, &mut src_r)
                            };
                            if out_l.is_empty() {
                                continue;
                            }
                            limiter.process_block(out_l, out_r);
                            let from = skip.min(out_l.len());
                            skip -= from;
                            push(&out_l[from..], &out_r[from..]);
                        }
                        Err(ref e)
                            if e.kind() == std::io::ErrorKind::Interrupted
                                || e.kind() == std::io::ErrorKind::WouldBlock =>
                        {
                            continue;
                        }
                        Err(_) => {
                            reader_ring.set_eof(true);
                            break;
                        }
                    }
                }
            })
            .map_err(|e| {
                let _ = CloseHandle(audio_event);
                format!("Failed to spawn shared reader thread: {}", e)
            })?;

        // Pre-buffer ~300ms before starting shared output
        let prebuf = (((mix_rate as usize).saturating_mul(300) / 1000) * (out_bpf as usize))
            .min(ring.capacity() / 2);
        let reprime_bytes = (((mix_rate as usize).saturating_mul(200) / 1000) * (out_bpf as usize))
            .min(prebuf);
        let deadline = Instant::now() + Duration::from_millis(3000);
        while ring.available_read() < prebuf
            && !ring.is_eof()
            && !stop_signal.load(Ordering::SeqCst)
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(4));
        }

        // Pre-fill silent shared buffer before starting clock
        if render_client.GetBuffer(buffer_frame_count).is_ok() {
            let _ = render_client.ReleaseBuffer(buffer_frame_count, 0x2);
        }

        if let Err(e) = client.Start() {
            reader_stop.store(true, Ordering::Release);
            let _ = reader_handle.join();
            let _ = CloseHandle(audio_event);
            return Err(format!("shared client.Start failed: {}", e));
        }

        let shared_sig = (opts.device_id.clone(), mix_rate);
        let sig_changed = {
            let mut guard = LAST_WASAPI_SHARED_SIG.lock().unwrap();
            let changed = guard.as_ref().map(|prev| *prev != shared_sig).unwrap_or(true);
            *guard = Some(shared_sig);
            changed
        };
        let preroll_ms = crate::compute_dac_preroll_ms(
            sig_changed,
            false,
            crate::is_live_input_url(&opts.url),
            opts.start_byte > 0,
        )
        .min(250);
        let mut preroll_frames_remaining: u64 = (mix_rate as u64).saturating_mul(preroll_ms) / 1000;
        let mut audio_started = opts.start_byte > 0;
        let start_wait_deadline = Instant::now() + Duration::from_millis(2500);
        let mut repriming = false;

        let mut total_frames_played = 0u64;
        let mut last_report = Instant::now();
        let out_bpf_usize = out_bpf as usize;

        while !stop_signal.load(Ordering::SeqCst) {
            if WaitForSingleObject(audio_event, 2000).0 != 0 {
                continue;
            }
            let padding = client.GetCurrentPadding().unwrap_or(0);
            let avail_frames = buffer_frame_count.saturating_sub(padding);
            if avail_frames == 0 {
                continue;
            }

            let Ok(ptr) = render_client.GetBuffer(avail_frames) else {
                continue;
            };
            if paused.load(Ordering::SeqCst) {
                let _ = render_client.ReleaseBuffer(avail_frames, 0x2);
                continue;
            }

            if preroll_frames_remaining > 0 {
                let _ = render_client.ReleaseBuffer(avail_frames, 0x2);
                preroll_frames_remaining =
                    preroll_frames_remaining.saturating_sub(avail_frames as u64);
                continue;
            }

            if !audio_started {
                if !ring.is_eof()
                    && ring.available_read() < prebuf
                    && Instant::now() < start_wait_deadline
                {
                    let _ = render_client.ReleaseBuffer(avail_frames, 0x2);
                    continue;
                }
                audio_started = true;
            }

            if repriming {
                if ring.available_read() >= reprime_bytes || ring.is_eof() {
                    repriming = false;
                } else {
                    let _ = render_client.ReleaseBuffer(avail_frames, 0x2);
                    continue;
                }
            }

            let dst_bytes =
                std::slice::from_raw_parts_mut(ptr, avail_frames as usize * out_bpf_usize);
            let (read_bytes, is_eof) = ring.pop_aligned(out_bpf_usize, dst_bytes);
            if read_bytes == 0 && is_eof {
                let _ = render_client.ReleaseBuffer(avail_frames, 0x2);
                emit_event(serde_json::json!({ "ev": "eof" }));
                break;
            }
            let frames_written = read_bytes / out_bpf_usize;
            if frames_written < avail_frames as usize {
                dst_bytes[read_bytes..].fill(0);
                if !is_eof {
                    repriming = true;
                }
            }
            let _ = render_client.ReleaseBuffer(avail_frames, 0);
            total_frames_played += frames_written as u64;

            if last_report.elapsed() >= Duration::from_millis(250) {
                emit_event(serde_json::json!({
                    "ev": "pos",
                    "audible": total_frames_played,
                    "sec": total_frames_played as f64 / mix_rate as f64
                }));
                last_report = Instant::now();
            }
        }

        reader_stop.store(true, Ordering::Release);
        let _ = reader_handle.join();
        let _ = client.Stop();
        let _ = client.Reset();
        let _ = CloseHandle(audio_event);
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn run_wasapi_shared_loop<F>(
    _opts: &ExclusiveStartOptions,
    _paused: &Arc<AtomicBool>,
    _stop_signal: &Arc<AtomicBool>,
    _emit_event: &F,
) -> Result<(), String>
where
    F: Fn(serde_json::Value),
{
    Err("WASAPI shared mode is only available on Windows".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_shared_limiter_headroom_and_pcm_to_f32_pack() {
        // Construct hot stereo PCM24 frames near full scale that would trigger CAudioLimiter (> -0.14 dBFS)
        // 0.99 * 8388607 = 8304721 = 0x7EB851 -> LE bytes [0x51, 0xB8, 0x7E]
        let mut raw_pcm24 = Vec::new();
        for i in 0..64 {
            let phase = (i as f64 * 0.2).sin();
            let s = ((phase * 0.99) * 8_388_607.0).round() as i32;
            let be = (s << 8).to_le_bytes();
            raw_pcm24.extend_from_slice(&[be[1], be[2], be[3], be[1], be[2], be[3]]);
        }

        let (mut l, mut r) = pcm_bytes_to_f64_stereo(&raw_pcm24, 6);
        assert_eq!(l.len(), 64);
        assert_eq!(r.len(), 64);

        apply_shared_headroom_protection(&mut l, &mut r);
        let tp = estimate_stereo_true_peak_8x(&l, &r);
        assert!(
            tp <= SHARED_CAUDIO_LIMITER_CEILING + 1e-4,
            "8x True-Peak {} exceeded CAudioLimiter ceiling {}",
            tp,
            SHARED_CAUDIO_LIMITER_CEILING
        );

        let mut dst = vec![0u8; 64 * 8];
        let packed = pack_f64_stereo_to_f32_bytes(&l, &r, 2, &mut dst);
        assert_eq!(packed, 64);
    }

    #[test]
    fn test_e5_shared_stateful_limiter_smooth_across_chunks() {
        let mut limiter = StereoTruePeakLimiter::new(SHARED_CAUDIO_LIMITER_CEILING, 48_000.0);
        // Chunk 1: loud transient exceeding CAudioLimiter threshold (~1.05 peak)
        let mut c1_l: Vec<f64> = (0..512)
            .map(|i| 1.05 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 48_000.0).sin())
            .collect();
        let mut c1_r = c1_l.clone();
        limiter.process_block(&mut c1_l, &mut c1_r);
        let peak1 = c1_l.iter().map(|v| v.abs()).fold(0.0f64, f64::max);
        assert!(
            peak1 <= SHARED_CAUDIO_LIMITER_CEILING + 1e-4,
            "E5 chunk 1 exceeded ceiling: {}",
            peak1
        );

        // Chunk 2: moderate 0.5 sine immediately following transient — smooth exponential recovery, no hard step
        let mut c2_l: Vec<f64> = (0..512)
            .map(|i| 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 48_000.0).sin())
            .collect();
        let mut c2_r = c2_l.clone();
        limiter.process_block(&mut c2_l, &mut c2_r);
        // The first `latency` samples still belong to chunk 1, whose tone ends mid-cycle
        let lag = limiter.latency();
        let max_step = c2_l[lag..]
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f64, f64::max);
        let peak2_start = c2_l[lag..lag + 64].iter().map(|v| v.abs()).fold(0.0f64, f64::max);
        let peak2_end = c2_l[448..].iter().map(|v| v.abs()).fold(0.0f64, f64::max);
        assert!(peak2_start <= 0.5 + 1e-6);
        assert!(peak2_end >= peak2_start, "gain should recover smoothly toward unity");
        assert!(max_step < 0.08, "unexpected discontinuity in recovery: {}", max_step);
    }
}
