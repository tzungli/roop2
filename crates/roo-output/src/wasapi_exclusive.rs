use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};
use serde::{Deserialize, Serialize};
#[cfg(target_os = "windows")]
use roo_dsp::live_bridge::{try_open_local_url, LiveByteReader};
#[cfg(target_os = "windows")]
use windows::Win32::Media::Audio::{
    IMMDeviceEnumerator, MMDeviceEnumerator, IAudioClient, IAudioClock, IAudioRenderClient,
    eRender, eConsole, AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::{CoInitializeEx, CoCreateInstance, CLSCTX_ALL, COINIT_MULTITHREADED};
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetThreadPriority, WaitForSingleObject,
    THREAD_PRIORITY_TIME_CRITICAL,
};
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{CloseHandle, HANDLE};
#[cfg(target_os = "windows")]
use windows::core::HRESULT;
#[cfg(target_os = "windows")]
use crate::mmcss::{pin_current_thread_off_core0, LockFreeByteRing, MmcssGuard};
#[cfg(target_os = "windows")]
use crate::probe::KSDATAFORMAT_SUBTYPE_PCM;

static LAST_WASAPI_EX_SIG: Mutex<Option<(String, u32)>> = Mutex::new(None);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExclusiveStartOptions {
    pub url: String,
    pub rate: u32,
    #[serde(default, rename = "startByte")]
    pub start_byte: u64,
    #[serde(default, rename = "deviceId")]
    pub device_id: String,
    #[serde(default, rename = "dsdNative")]
    pub dsd_native: bool,
    #[serde(default, rename = "pcmBits")]
    pub pcm_bits: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExclusiveGaplessNext {
    pub url: String,
    pub rate: u32,
    #[serde(default, rename = "dsdNative")]
    pub dsd_native: bool,
    #[serde(default, rename = "pcmBits")]
    pub pcm_bits: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExclusiveState {
    pub busy: bool,
    pub rate: u32,
    pub paused: bool,
}

pub struct ExclusiveController {
    running: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    seek_byte: Arc<AtomicU64>,
    current_rate: Arc<Mutex<u32>>,
    frame_bytes: Arc<Mutex<u16>>,
    dsd_native: Arc<AtomicBool>,
    next_track: Arc<Mutex<Option<ExclusiveGaplessNext>>>,
    stream_id: Arc<AtomicU64>,
    active_stop: Mutex<Option<Arc<AtomicBool>>>,
    active_done: Mutex<Option<Arc<(Mutex<bool>, std::sync::Condvar)>>>,
}

impl Default for ExclusiveController {
    fn default() -> Self {
        Self::new()
    }
}

impl ExclusiveController {
    pub fn new() -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            paused: Arc::new(AtomicBool::new(false)),
            seek_byte: Arc::new(AtomicU64::new(0)),
            current_rate: Arc::new(Mutex::new(0)),
            frame_bytes: Arc::new(Mutex::new(6)),
            dsd_native: Arc::new(AtomicBool::new(false)),
            next_track: Arc::new(Mutex::new(None)),
            stream_id: Arc::new(AtomicU64::new(0)),
            active_stop: Mutex::new(None),
            active_done: Mutex::new(None),
        }
    }

    pub fn is_busy(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn state(&self) -> ExclusiveState {
        ExclusiveState {
            busy: self.running.load(Ordering::SeqCst),
            rate: *self.current_rate.lock().unwrap(),
            paused: self.paused.load(Ordering::SeqCst),
        }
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

    pub fn seek(&self, stream_seconds: f64) -> bool {
        let rate = *self.current_rate.lock().unwrap();
        if rate == 0 || !self.running.load(Ordering::SeqCst) {
            return false;
        }
        *self.next_track.lock().unwrap() = None;
        if self.dsd_native.load(Ordering::SeqCst) {
            let bit_pos = (stream_seconds.max(0.0) * rate as f64).round() as u64;
            self.seek_byte.store(bit_pos.max(1), Ordering::SeqCst);
        } else {
            let bpf = (*self.frame_bytes.lock().unwrap()).max(6) as f64;
            let byte_pos = 44 + (stream_seconds.max(0.0) * rate as f64 * bpf).round() as u64;
            self.seek_byte.store(byte_pos, Ordering::SeqCst);
        }
        true
    }

    pub fn queue_next(&self, next: ExclusiveGaplessNext) -> bool {
        if !self.running.load(Ordering::SeqCst) {
            return false;
        }
        let active_rate = *self.current_rate.lock().unwrap();
        let active_dsd = self.dsd_native.load(Ordering::SeqCst);
        if active_rate == 0 || active_rate != next.rate || active_dsd != next.dsd_native {
            return false;
        }
        *self.next_track.lock().unwrap() = Some(next);
        true
    }

    /// Withdraw the queued track, or only the one with `url` if given. Returns the URL of what was removed.
    pub fn clear_next(&self, url: Option<&str>) -> Option<String> {
        let mut next = self.next_track.lock().unwrap();
        next.take_if(|n| url.is_none_or(|u| u == n.url)).map(|n| n.url)
    }

    pub fn stop(&self) {
        self.stream_id.fetch_add(1, Ordering::SeqCst);
        if let Some(prev_stop) = self.active_stop.lock().unwrap_or_else(|e| e.into_inner()).take() {
            prev_stop.store(true, Ordering::SeqCst);
        }
        self.running.store(false, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
        *self.current_rate.lock().unwrap() = 0;
        *self.next_track.lock().unwrap() = None;
    }

    pub fn start<F>(&self, opts: ExclusiveStartOptions, emit_event: F) -> Result<(), String>
    where
        F: Fn(serde_json::Value) + Send + Sync + 'static,
    {
        self.stop();

        // Wait briefly for the previous WASAPI/ASIO worker thread to release the exclusive device handle
        if let Some(prev_done) = self.active_done.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let (lock, cvar) = &*prev_done;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if !*guard {
                let _ = cvar.wait_timeout_while(
                    guard,
                    std::time::Duration::from_millis(600),
                    |done| !*done,
                );
            }
        }

        let is_dsd_native = opts.dsd_native || opts.rate >= 2_822_400;
        let init_bpf: u16 = if opts.pcm_bits == Some(32) || opts.url.contains("bits=32") {
            8
        } else {
            6
        };

        let my_stream_id = self.stream_id.fetch_add(1, Ordering::SeqCst) + 1;
        let my_stop = Arc::new(AtomicBool::new(false));
        let my_done = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        *self.active_stop.lock().unwrap_or_else(|e| e.into_inner()) = Some(my_stop.clone());
        *self.active_done.lock().unwrap_or_else(|e| e.into_inner()) = Some(my_done.clone());

        self.running.store(true, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
        self.dsd_native.store(is_dsd_native, Ordering::SeqCst);
        *self.current_rate.lock().unwrap() = opts.rate;
        *self.frame_bytes.lock().unwrap() = init_bpf;
        *self.next_track.lock().unwrap() = None;

        let running = self.running.clone();
        let paused = self.paused.clone();
        let seek_byte = self.seek_byte.clone();
        let frame_bytes = self.frame_bytes.clone();
        let next_track = self.next_track.clone();
        let stream_id_ref = self.stream_id.clone();

        thread::spawn(move || {
            struct DoneGuard(Arc<(Mutex<bool>, std::sync::Condvar)>);
            impl Drop for DoneGuard {
                fn drop(&mut self) {
                    let (lock, cvar) = &*self.0;
                    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    cvar.notify_all();
                }
            }
            let _done_guard = DoneGuard(my_done);

            let stream_id_for_emit = stream_id_ref.clone();
            let gen_emit = move |mut ev: serde_json::Value| {
                if stream_id_for_emit.load(Ordering::Acquire) != my_stream_id {
                    return;
                }
                if let Some(obj) = ev.as_object_mut() {
                    obj.insert("streamId".to_string(), serde_json::json!(my_stream_id));
                }
                emit_event(ev);
            };

            let res = if opts.device_id.starts_with("asio:") {
                crate::asio::run_asio_playback_loop(
                    &opts,
                    &running,
                    &paused,
                    &seek_byte,
                    &my_stop,
                    &frame_bytes,
                    &next_track,
                    &gen_emit,
                )
            } else {
                run_wasapi_playback_loop(
                    &opts,
                    &running,
                    &paused,
                    &seek_byte,
                    &my_stop,
                    &frame_bytes,
                    &next_track,
                    &gen_emit,
                )
            };
            if stream_id_ref.load(Ordering::Acquire) == my_stream_id {
                running.store(false, Ordering::SeqCst);
                if let Err(e) = res {
                    gen_emit(serde_json::json!({
                        "ev": "fail",
                        "code": if e == DEVICE_LOST { "RP-DEVICE-LOST" } else { "RP-WASAPI-ERR" },
                        "msg": e
                    }));
                }
            }
        });

        Ok(())
    }
}

/// Error of a playback loop whose device has gone away.
pub(crate) const DEVICE_LOST: &str = "輸出裝置已中斷連線";

/// Tells a device that has gone away from a hiccup.
#[cfg(target_os = "windows")]
#[derive(Default)]
struct LostDevice {
    timeouts: u32,
    refusals: u32,
}

#[cfg(target_os = "windows")]
impl LostDevice {
    /// The device did not ask for audio within two seconds.
    fn timed_out(&mut self, state: windows::core::Result<u32>) -> bool {
        self.timeouts += 1;
        state.is_err() || self.timeouts >= 3
    }

    /// The device asked for audio but takes none.
    fn refused(&mut self, code: HRESULT) -> bool {
        self.refusals += 1;
        // AUDCLNT_E_DEVICE_INVALIDATED, _SERVICE_NOT_RUNNING, _RESOURCES_INVALIDATED
        matches!(code.0 as u32, 0x8889_0004 | 0x8889_0010 | 0x8889_0026) || self.refusals >= 40
    }

    fn works(&mut self) {
        *self = Self::default();
    }
}

fn is_riff_wav_header(buf: &[u8]) -> bool {
    buf.len() >= 44 && &buf[0..4] == b"RIFF" && &buf[8..12] == b"WAVE"
}

#[cfg(test)]
fn read_exact_or_eof(reader: &mut impl Read, dst: &mut [u8]) -> std::io::Result<usize> {
    let mut read_total = 0usize;
    while read_total < dst.len() {
        match reader.read(&mut dst[read_total..]) {
            Ok(0) => break,
            Ok(n) => read_total += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(read_total)
}

#[cfg(test)]
fn drain_fifo_aligned(fifo: &mut VecDeque<u8>, bytes_per_frame: usize, dst: &mut [u8]) -> usize {
    let available = fifo.len().min(dst.len());
    let aligned = (available / bytes_per_frame) * bytes_per_frame;
    if aligned == 0 {
        return 0;
    }
    let (s1, s2) = fifo.as_slices();
    let first = aligned.min(s1.len());
    dst[..first].copy_from_slice(&s1[..first]);
    if aligned > first {
        let second = aligned - first;
        dst[first..aligned].copy_from_slice(&s2[..second]);
    }
    fifo.drain(..aligned);
    aligned
}

/// Zero-copy single-pass pack of ring wrap-around slices `(s1, s2)` directly into a WASAPI
/// 32-bit container stereo destination buffer (`buffer_frames * 8` bytes).
/// Handles frames straddling the wrap boundary via an 8-byte stack buffer and zero-fills any trailing frames.
/// Returns the number of audio frames packed from `(s1, s2)`.
pub(crate) fn pack_split_slices_to_wasapi(
    s1: &[u8],
    s2: &[u8],
    buffer_frames: usize,
    bytes_per_frame: usize,
    dst: &mut [u8],
) -> usize {
    if buffer_frames == 0 || (bytes_per_frame != 6 && bytes_per_frame != 8) {
        return 0;
    }
    let needed_dst = buffer_frames * 8;
    if dst.len() < needed_dst {
        return 0;
    }

    let pack_chunk = |src: &[u8], frames: usize, out_off_frames: usize, dst: &mut [u8]| {
        if frames == 0 {
            return;
        }
        if bytes_per_frame == 8 {
            let copy_bytes = frames * 8;
            let dst_start = out_off_frames * 8;
            dst[dst_start..dst_start + copy_bytes].copy_from_slice(&src[..copy_bytes]);
        } else {
            for f in 0..frames {
                let s = f * 6;
                let d = (out_off_frames + f) * 8;
                dst[d] = 0;
                dst[d + 1] = src[s];
                dst[d + 2] = src[s + 1];
                dst[d + 3] = src[s + 2];
                dst[d + 4] = 0;
                dst[d + 5] = src[s + 3];
                dst[d + 6] = src[s + 4];
                dst[d + 7] = src[s + 5];
            }
        }
    };

    let f1 = (s1.len() / bytes_per_frame).min(buffer_frames);
    pack_chunk(s1, f1, 0, dst);

    let rem1 = s1.len() % bytes_per_frame;
    let (s2_rest, mut frames_written) =
        if rem1 > 0 && f1 < buffer_frames && s2.len() >= bytes_per_frame - rem1 {
            let rem2 = bytes_per_frame - rem1;
            let mut split_frame = [0u8; 8];
            split_frame[..rem1].copy_from_slice(&s1[f1 * bytes_per_frame..]);
            split_frame[rem1..bytes_per_frame].copy_from_slice(&s2[..rem2]);
            pack_chunk(&split_frame[..bytes_per_frame], 1, f1, dst);
            (&s2[rem2..], f1 + 1)
        } else {
            (s2, f1)
        };

    if frames_written < buffer_frames {
        let f2 = (s2_rest.len() / bytes_per_frame).min(buffer_frames - frames_written);
        pack_chunk(s2_rest, f2, frames_written, dst);
        frames_written += f2;
    }

    if frames_written < buffer_frames {
        dst[frames_written * 8..needed_dst].fill(0);
    }

    frames_written
}

#[cfg(target_os = "windows")]
enum ByteFeedSource {
    Direct(Box<dyn LiveByteReader>),
    Http(reqwest::blocking::Response),
}

#[cfg(target_os = "windows")]
impl ByteFeedSource {
    fn read_at(&mut self, offset: u64, dst: &mut [u8], stop: &AtomicBool) -> std::io::Result<usize> {
        match self {
            Self::Direct(reader) => reader.read_at(offset, dst, stop),
            Self::Http(resp) => resp.read(dst),
        }
    }

    fn report_consumer_buffer_ms(&self, ms: u32) {
        if let Self::Direct(reader) = self {
            reader.report_consumer_buffer_ms(ms);
        }
    }
}

#[cfg(target_os = "windows")]
fn read_header_exact_source(
    source: &mut ByteFeedSource,
    start_offset: u64,
    dst: &mut [u8],
    reader_stop: &AtomicBool,
    pending_seek_req: &AtomicU64,
) -> std::io::Result<usize> {
    let mut read_total = 0usize;
    while read_total < dst.len() {
        if reader_stop.load(Ordering::Relaxed) || pending_seek_req.load(Ordering::Relaxed) > 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "header interrupted",
            ));
        }
        match source.read_at(start_offset + read_total as u64, &mut dst[read_total..], reader_stop) {
            Ok(0) => break,
            Ok(n) => read_total += n,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::Interrupted
                    || e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                source.report_consumer_buffer_ms(0);
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(read_total)
}

#[cfg(target_os = "windows")]
fn calc_ring_buffer_ms(ring_bytes: usize, rate: u32, bytes_per_frame: usize) -> u32 {
    let bps = (rate as u64).saturating_mul(bytes_per_frame as u64).max(1);
    ((ring_bytes as u64).saturating_mul(1000) / bps) as u32
}

#[cfg(target_os = "windows")]
#[allow(clippy::too_many_arguments)]
fn run_stream_reader_thread(
    mut url: String,
    initial_start_byte: u64,
    initial_need_header_check: bool,
    initial_source: ByteFeedSource,
    rate: u32,
    bytes_per_frame: usize,
    ring: Arc<LockFreeByteRing>,
    pending_seek_req: Arc<AtomicU64>,
    reader_stop: Arc<AtomicBool>,
    next_track: Arc<Mutex<Option<ExclusiveGaplessNext>>>,
    gapless_boundaries: Arc<Mutex<VecDeque<(u64, String)>>>,
) {
    let _ = pin_current_thread_off_core0(1);
    let http_client = reqwest::blocking::Client::new();
    let mut source = initial_source;
    let mut current_offset = initial_start_byte;
    let mut need_header_check = initial_need_header_check;
    let mut chunk = vec![0u8; 65_536];
    let mut last_report_at = Instant::now();
    let mut frames_fed_total: u64 = initial_start_byte.saturating_sub(44) / bytes_per_frame as u64;
    let expected_bits: u16 = if bytes_per_frame == 8 { 32 } else { 24 };

    let push_all = |bytes: &[u8], ring: &LockFreeByteRing, stop: &AtomicBool, seek_req: &AtomicU64| -> bool {
        let mut pushed = 0usize;
        while pushed < bytes.len() {
            if stop.load(Ordering::Relaxed) || seek_req.load(Ordering::Relaxed) > 0 {
                return false;
            }
            let n = ring.push_slice(&bytes[pushed..]);
            if n == 0 {
                thread::sleep(Duration::from_millis(2));
            } else {
                pushed += n;
            }
        }
        true
    };

    while !reader_stop.load(Ordering::Relaxed) {
        let req_seek = pending_seek_req.swap(0, Ordering::SeqCst);
        if req_seek > 0 {
            ring.request_flush();
            let deadline = Instant::now() + Duration::from_millis(80);
            while ring.is_flush_pending()
                && !reader_stop.load(Ordering::Relaxed)
                && Instant::now() < deadline
            {
                thread::sleep(Duration::from_millis(1));
            }
            let aligned_seek = 44
                + ((req_seek.saturating_sub(44)) / bytes_per_frame as u64) * bytes_per_frame as u64;
            frames_fed_total = aligned_seek.saturating_sub(44) / bytes_per_frame as u64;
            match &mut source {
                ByteFeedSource::Direct(_) => {
                    current_offset = aligned_seek;
                    need_header_check = current_offset == 0;
                }
                ByteFeedSource::Http(_) => {
                    match http_client
                        .get(&url)
                        .header("Range", format!("bytes={}-", aligned_seek))
                        .send()
                    {
                        Ok(new_resp) => {
                            source = ByteFeedSource::Http(new_resp);
                            current_offset = aligned_seek;
                            need_header_check = current_offset == 0;
                        }
                        Err(e) => {
                            tracing::warn!("WASAPI exclusive seek HTTP failed: {}", e);
                            ring.set_eof(true);
                            return;
                        }
                    }
                }
            }
            if last_report_at.elapsed() >= Duration::from_millis(40) {
                source.report_consumer_buffer_ms(calc_ring_buffer_ms(
                    ring.available_read(),
                    rate,
                    bytes_per_frame,
                ));
                last_report_at = Instant::now();
            }
            continue;
        }

        if ring.available_write() < chunk.len() {
            if last_report_at.elapsed() >= Duration::from_millis(40) {
                source.report_consumer_buffer_ms(calc_ring_buffer_ms(
                    ring.available_read(),
                    rate,
                    bytes_per_frame,
                ));
                last_report_at = Instant::now();
            }
            thread::sleep(Duration::from_millis(3));
            continue;
        }

        if need_header_check {
            need_header_check = false;
            let mut hdr = [0u8; 44];
            match read_header_exact_source(
                &mut source,
                current_offset,
                &mut hdr,
                &reader_stop,
                &pending_seek_req,
            ) {
                Ok(n) if n > 0 => {
                    current_offset += n as u64;
                    if !(n == 44 && is_riff_wav_header(&hdr))
                        && push_all(&hdr[..n], &ring, &reader_stop, &pending_seek_req)
                    {
                        frames_fed_total += (n / bytes_per_frame) as u64;
                    }
                }
                Ok(_) => {
                    ring.set_eof(true);
                    while !reader_stop.load(Ordering::Relaxed)
                        && pending_seek_req.load(Ordering::Relaxed) == 0
                    {
                        thread::sleep(Duration::from_millis(20));
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    tracing::warn!("WASAPI exclusive stream header read failed: {}", e);
                    ring.set_eof(true);
                    return;
                }
            }
            continue;
        }

        match source.read_at(current_offset, &mut chunk, &reader_stop) {
            Ok(0) => {
                // Attempt True Gapless handoff before marking EOF
                let next_opt = if reader_stop.load(Ordering::Relaxed)
                    || pending_seek_req.load(Ordering::Relaxed) > 0
                {
                    None
                } else {
                    next_track.lock().unwrap().take()
                };
                if let Some(next) = next_opt {
                    if next.rate == rate && !next.dsd_native {
                        let opened = if let Some(direct) = try_open_local_url(&next.url) {
                            Some(ByteFeedSource::Direct(direct))
                        } else {
                            http_client.get(&next.url).send().ok().map(ByteFeedSource::Http)
                        };
                        if let Some(mut next_src) = opened {
                            let mut next_hdr = [0u8; 44];
                            if let Ok(44) = read_header_exact_source(
                                &mut next_src,
                                0,
                                &mut next_hdr,
                                &reader_stop,
                                &pending_seek_req,
                            ) {
                                if is_riff_wav_header(&next_hdr) {
                                    let hdr_rate = u32::from_le_bytes([
                                        next_hdr[24],
                                        next_hdr[25],
                                        next_hdr[26],
                                        next_hdr[27],
                                    ]);
                                    let hdr_bits = u16::from_le_bytes([next_hdr[34], next_hdr[35]]);
                                    let norm_bits = if hdr_bits == 32 { 32 } else { 24 };
                                    if hdr_rate == rate && norm_bits == expected_bits {
                                        let transition_frame = frames_fed_total;
                                        gapless_boundaries
                                            .lock()
                                            .unwrap()
                                            .push_back((transition_frame, next.url.clone()));
                                        url = next.url;
                                        source = next_src;
                                        current_offset = 44;
                                        need_header_check = false;
                                        ring.set_eof(false);
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                }

                ring.set_eof(true);
                while !reader_stop.load(Ordering::Relaxed)
                    && pending_seek_req.load(Ordering::Relaxed) == 0
                {
                    thread::sleep(Duration::from_millis(20));
                }
            }
            Ok(n) => {
                current_offset += n as u64;
                if push_all(&chunk[..n], &ring, &reader_stop, &pending_seek_req) {
                    frames_fed_total += (n / bytes_per_frame) as u64;
                }
                if last_report_at.elapsed() >= Duration::from_millis(40) {
                    source.report_consumer_buffer_ms(calc_ring_buffer_ms(
                        ring.available_read(),
                        rate,
                        bytes_per_frame,
                    ));
                    last_report_at = Instant::now();
                }
            }
            Err(ref e)
                if e.kind() == std::io::ErrorKind::Interrupted
                    || e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                source.report_consumer_buffer_ms(calc_ring_buffer_ms(
                    ring.available_read(),
                    rate,
                    bytes_per_frame,
                ));
                last_report_at = Instant::now();
                continue;
            }
            Err(_) => {
                ring.set_eof(true);
                while !reader_stop.load(Ordering::Relaxed)
                    && pending_seek_req.load(Ordering::Relaxed) == 0
                {
                    thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn run_wasapi_playback_loop<F>(
    opts: &ExclusiveStartOptions,
    _running: &Arc<AtomicBool>,
    paused: &Arc<AtomicBool>,
    seek_byte: &Arc<AtomicU64>,
    stop_signal: &Arc<AtomicBool>,
    active_frame_bytes: &Arc<Mutex<u16>>,
    next_track: &Arc<Mutex<Option<ExclusiveGaplessNext>>>,
    emit_event: &F,
) -> Result<(), String>
where
    F: Fn(serde_json::Value),
{
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let _mmcss_guard = MmcssGuard::enter_pro_audio();
        let _ = pin_current_thread_off_core0(0);

        let hint_bits: u16 = if opts.pcm_bits == Some(32) || opts.url.contains("bits=32") {
            32
        } else {
            24
        };
        let hint_bpf = if hint_bits == 32 { 8usize } else { 6usize };
        let initial_req_offset = if opts.start_byte == 0 {
            0
        } else {
            44 + ((opts.start_byte.saturating_sub(44)) / hint_bpf as u64) * hint_bpf as u64
        };

        let mut initial_source = if let Some(direct_reader) = try_open_local_url(&opts.url) {
            tracing::debug!("WASAPI exclusive direct bridge opened for {}", opts.url);
            ByteFeedSource::Direct(direct_reader)
        } else {
            let http_client = reqwest::blocking::Client::new();
            let initial_resp = http_client
                .get(&opts.url)
                .header("Range", format!("bytes={}-", initial_req_offset))
                .send()
                .map_err(|e| format!("Failed to connect to audio stream: {}", e))?;
            ByteFeedSource::Http(initial_resp)
        };

        let mut detected_bits = hint_bits;
        let mut initial_start = initial_req_offset;
        let mut initial_need_header_check = false;
        let mut hdr_leftover: Vec<u8> = Vec::new();
        if initial_req_offset == 0 {
            let mut hdr = [0u8; 44];
            let mut got = 0usize;
            let hdr_stop = AtomicBool::new(false);
            while got < 44 && !stop_signal.load(Ordering::SeqCst) {
                match initial_source.read_at(got as u64, &mut hdr[got..], &hdr_stop) {
                    Ok(0) => break,
                    Ok(n) => got += n,
                    Err(ref e)
                        if e.kind() == std::io::ErrorKind::Interrupted
                            || e.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        initial_source.report_consumer_buffer_ms(0);
                    }
                    Err(e) => return Err(format!("Failed reading WAV header: {}", e)),
                }
            }
            if got == 44 && is_riff_wav_header(&hdr) {
                let b = u16::from_le_bytes([hdr[34], hdr[35]]);
                detected_bits = if b == 32 { 32 } else { 24 };
                initial_start = 44;
            } else {
                initial_start = got as u64;
                hdr_leftover.extend_from_slice(&hdr[..got]);
                initial_need_header_check = false;
            }
        }

        let bytes_per_frame = if detected_bits == 32 { 8usize } else { 6usize };
        *active_frame_bytes.lock().unwrap() = bytes_per_frame as u16;

        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("CoCreateInstance MMDeviceEnumerator failed: {}", e))?;

        let device = if !opts.device_id.is_empty() {
            let h_id: windows::core::HSTRING = opts.device_id.as_str().into();
            enumerator.GetDevice(&h_id)
                .or_else(|_| enumerator.GetDefaultAudioEndpoint(eRender, eConsole))
                .map_err(|e| format!("GetDefaultAudioEndpoint failed: {}", e))?
        } else {
            enumerator.GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| format!("GetDefaultAudioEndpoint failed: {}", e))?
        };

        let mut client: IAudioClient = device.Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("Activate IAudioClient failed: {}", e))?;

        let rate = opts.rate;
        let mut valid_bits = detected_bits;
        let block_align = 8u16; // Stereo 32-bit container (24-bit padded or full 32-bit)

        let build_wf = |vbits: u16| -> WAVEFORMATEXTENSIBLE {
            let mut wf = WAVEFORMATEXTENSIBLE::default();
            wf.Format.wFormatTag = 0xFFFE;
            wf.Format.nChannels = 2;
            wf.Format.nSamplesPerSec = rate;
            wf.Format.wBitsPerSample = 32;
            wf.Format.nBlockAlign = block_align;
            wf.Format.nAvgBytesPerSec = rate * block_align as u32;
            wf.Format.cbSize = 22;
            wf.Samples.wValidBitsPerSample = vbits;
            wf.dwChannelMask = 0x3;
            wf.SubFormat = KSDATAFORMAT_SUBTYPE_PCM;
            wf
        };

        let mut wf = build_wf(valid_bits);
        let mut buffer_duration_hns: i64 = 500000; // 50 ms

        let mut init_res = client.Initialize(
            AUDCLNT_SHAREMODE_EXCLUSIVE,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            buffer_duration_hns,
            buffer_duration_hns,
            &wf as *const _ as *const WAVEFORMATEX,
            None,
        );

        // Some USB receivers only accept wValidBitsPerSample=24 in 32-bit container; degrade container negotiation cleanly while keeping 32-bit stream unpack
        if let Err(ref e) = init_res {
            if valid_bits == 32 && e.code() == HRESULT(0x88890008u32 as i32) {
                valid_bits = 24;
                wf = build_wf(valid_bits);
                init_res = client.Initialize(
                    AUDCLNT_SHAREMODE_EXCLUSIVE,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    buffer_duration_hns,
                    buffer_duration_hns,
                    &wf as *const _ as *const WAVEFORMATEX,
                    None,
                );
            }
        }

        if let Err(e) = init_res {
            if e.code() == HRESULT(0x88890019u32 as i32) {
                let actual_frames = client.GetBufferSize().unwrap_or(2048);
                buffer_duration_hns = ((actual_frames as i64 * 10_000_000) + (rate as i64 / 2)) / rate as i64;
                let client2: IAudioClient = device.Activate(CLSCTX_ALL, None)
                    .map_err(|e| format!("Re-activate failed: {}", e))?;
                client2.Initialize(
                    AUDCLNT_SHAREMODE_EXCLUSIVE,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    buffer_duration_hns,
                    buffer_duration_hns,
                    &wf as *const _ as *const WAVEFORMATEX,
                    None,
                ).map_err(|e| format!("WASAPI aligned init failed: {}", e))?;
                client = client2;
            } else {
                return Err(format!("Initialize exclusive mode failed: {}", e));
            }
        }

        let audio_event: HANDLE = CreateEventW(None, false, false, None)
            .map_err(|e| format!("CreateEventW failed: {}", e))?;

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

        let audio_clock: Option<IAudioClock> = client.GetService().ok();
        let clock_freq: u64 = audio_clock
            .as_ref()
            .and_then(|c| c.GetFrequency().ok())
            .unwrap_or(0);

        emit_event(serde_json::json!({
            "ev": "ready",
            "rate": rate,
            "bits": detected_bits,
            "bufferMs": buffer_duration_hns / 10000
        }));

        let ring_target_bytes = (rate as usize)
            .saturating_mul(bytes_per_frame)
            .saturating_mul(3)
            .max(256 * 1024)
            .min(24 * 1024 * 1024);
        let ring = Arc::new(LockFreeByteRing::new(ring_target_bytes));
        let prebuf_bytes = (((rate as usize).saturating_mul(600) / 1000)
            .max(buffer_frame_count as usize * 4))
            .saturating_mul(bytes_per_frame)
            .min(ring.capacity() / 2);
        let reprime_bytes = ((((rate as usize).saturating_mul(250) / 1000)
            .max(buffer_frame_count as usize * 4))
            * bytes_per_frame)
            .min(prebuf_bytes);

        if !hdr_leftover.is_empty() {
            let _ = ring.push_slice(&hdr_leftover);
        }

        let gapless_boundaries: Arc<Mutex<VecDeque<(u64, String)>>> =
            Arc::new(Mutex::new(VecDeque::new()));
        let pending_seek_req = Arc::new(AtomicU64::new(0));
        let reader_stop = Arc::new(AtomicBool::new(false));

        let reader_ring = ring.clone();
        let reader_seek = pending_seek_req.clone();
        let reader_stop_flag = reader_stop.clone();
        let reader_url = opts.url.clone();
        let reader_next = next_track.clone();
        let reader_bounds = gapless_boundaries.clone();
        let reader_handle = thread::Builder::new()
            .name("wasapi-stream-reader".to_string())
            .spawn(move || {
                run_stream_reader_thread(
                    reader_url,
                    initial_start,
                    initial_need_header_check,
                    initial_source,
                    rate,
                    bytes_per_frame,
                    reader_ring,
                    reader_seek,
                    reader_stop_flag,
                    reader_next,
                    reader_bounds,
                );
            })
            .map_err(|e| {
                let _ = CloseHandle(audio_event);
                format!("Failed to spawn stream reader thread: {}", e)
            })?;

        // Pre-buffer ~600ms before starting WASAPI hardware clock (or timeout at 4000ms)
        let prebuf_deadline = Instant::now() + Duration::from_millis(4000);
        while ring.available_read() < prebuf_bytes
            && !ring.is_eof()
            && !stop_signal.load(Ordering::SeqCst)
            && Instant::now() < prebuf_deadline
        {
            thread::sleep(Duration::from_millis(5));
        }

        // Pre-fill 1 silent hardware period before starting clock so DMA never starts empty
        let mut total_dma_frames: u64 = 0;
        if render_client.GetBuffer(buffer_frame_count).is_ok() {
            if render_client.ReleaseBuffer(buffer_frame_count, 0x2).is_ok() {
                total_dma_frames = buffer_frame_count as u64;
            }
        }

        if let Err(e) = client.Start() {
            reader_stop.store(true, Ordering::Release);
            let _ = reader_handle.join();
            let _ = CloseHandle(audio_event);
            return Err(format!("client.Start failed: {}", e));
        }

        let sig = (opts.device_id.clone(), rate);
        let rate_changed = {
            let mut guard = LAST_WASAPI_EX_SIG.lock().unwrap();
            let changed = guard.as_ref().map(|prev| *prev != sig).unwrap_or(true);
            *guard = Some(sig);
            changed
        };
        let preroll_ms = crate::compute_dac_preroll_ms(
            rate_changed,
            false,
            crate::is_live_input_url(&opts.url),
            opts.start_byte > 0,
        );

        let mut total_bytes_streamed = if opts.start_byte == 0 { 44 } else { initial_start };
        let mut total_frames_played: u64 = total_bytes_streamed.saturating_sub(44) / bytes_per_frame as u64;
        let mut preroll_frames_remaining: u64 = (rate as u64).saturating_mul(preroll_ms) / 1000;
        let mut audio_started = opts.start_byte > 0;
        let start_wait_deadline = Instant::now() + Duration::from_millis(3000);
        let mut track_base_frame: u64 = 0;
        let mut last_progress_report = Instant::now();
        let mut underruns: u64 = 0;
        let mut repriming = false;
        let mut exited_on_eof = false;
        let mut lost = LostDevice::default();
        let mut device_lost = false;

        while !stop_signal.load(Ordering::SeqCst) {
            // Check if seek requested
            let req_seek = seek_byte.swap(0, Ordering::SeqCst);
            if req_seek > 0 {
                let aligned_seek = 44
                    + ((req_seek.saturating_sub(44)) / bytes_per_frame as u64)
                        * bytes_per_frame as u64;
                pending_seek_req.store(aligned_seek, Ordering::SeqCst);
                repriming = false;
                preroll_frames_remaining = 0;
                audio_started = true;
                if let Ok(mut bounds) = gapless_boundaries.lock() {
                    bounds.clear();
                }
                total_bytes_streamed = aligned_seek;
                total_frames_played = aligned_seek.saturating_sub(44) / bytes_per_frame as u64;
                track_base_frame = 0;
            }

            let wait_res = WaitForSingleObject(audio_event, 2000);
            if wait_res.0 != 0 {
                if lost.timed_out(client.GetCurrentPadding()) {
                    device_lost = true;
                    break;
                }
                continue;
            }

            let dest_buf_ptr = match render_client.GetBuffer(buffer_frame_count) {
                Ok(ptr) => ptr,
                Err(e) => {
                    if lost.refused(e.code()) {
                        tracing::warn!("WASAPI exclusive device lost: {}", e);
                        device_lost = true;
                        break;
                    }
                    continue;
                }
            };
            lost.works();

            if paused.load(Ordering::SeqCst) {
                ring.ack_flush_if_pending();
                let _ = render_client.ReleaseBuffer(buffer_frame_count, 0x2); // AUDCLNT_BUFFERFLAGS_SILENT
                total_dma_frames += buffer_frame_count as u64;
                continue;
            }

            if preroll_frames_remaining > 0 {
                ring.ack_flush_if_pending();
                let _ = render_client.ReleaseBuffer(buffer_frame_count, 0x2); // AUDCLNT_BUFFERFLAGS_SILENT
                preroll_frames_remaining =
                    preroll_frames_remaining.saturating_sub(buffer_frame_count as u64);
                total_dma_frames += buffer_frame_count as u64;
                continue;
            }

            if !audio_started {
                if !ring.is_eof()
                    && ring.available_read() < prebuf_bytes
                    && Instant::now() < start_wait_deadline
                {
                    ring.ack_flush_if_pending();
                    let _ = render_client.ReleaseBuffer(buffer_frame_count, 0x2);
                    total_dma_frames += buffer_frame_count as u64;
                    continue;
                }
                audio_started = true;
            }

            if repriming {
                if ring.available_read() >= reprime_bytes || ring.is_eof() {
                    repriming = false;
                } else {
                    ring.ack_flush_if_pending();
                    let _ = render_client.ReleaseBuffer(buffer_frame_count, 0x2);
                    total_dma_frames += buffer_frame_count as u64;
                    continue;
                }
            }

            let bytes_needed = buffer_frame_count as usize * bytes_per_frame;
            let dest_slice =
                std::slice::from_raw_parts_mut(dest_buf_ptr, buffer_frame_count as usize * 8);

            let mut frames_read = 0usize;
            let (valid_bytes, is_eof) =
                ring.pop_slices_aligned(bytes_per_frame, bytes_needed, |s1, s2| {
                    if !s1.is_empty() || !s2.is_empty() {
                        frames_read = pack_split_slices_to_wasapi(
                            s1,
                            s2,
                            buffer_frame_count as usize,
                            bytes_per_frame,
                            dest_slice,
                        );
                    }
                });

            if valid_bytes == 0 && is_eof {
                let _ = render_client.ReleaseBuffer(buffer_frame_count, 0x2); // AUDCLNT_BUFFERFLAGS_SILENT
                emit_event(serde_json::json!({ "ev": "eof" }));
                exited_on_eof = true;
                break;
            }

            if valid_bytes < bytes_needed {
                underruns = underruns.saturating_add(1);
                if !is_eof {
                    repriming = true;
                }
                if valid_bytes == 0 {
                    let _ = render_client.ReleaseBuffer(buffer_frame_count, 0x2);
                    total_dma_frames += buffer_frame_count as u64;
                    continue;
                }
            }

            let _ = render_client.ReleaseBuffer(buffer_frame_count, 0);
            total_dma_frames += buffer_frame_count as u64;
            total_bytes_streamed += valid_bytes as u64;
            total_frames_played += frames_read as u64;

            if let Ok(mut bounds) = gapless_boundaries.try_lock() {
                while let Some((boundary_frame, _)) = bounds.front() {
                    if total_frames_played >= *boundary_frame {
                        let (bf, next_url) = bounds.pop_front().unwrap();
                        track_base_frame = bf;
                        emit_event(serde_json::json!({
                            "ev": "gapless_advance",
                            "url": next_url
                        }));
                    } else {
                        break;
                    }
                }
            }

            if last_progress_report.elapsed() >= Duration::from_millis(250) {
                let hw_latency_frames = if clock_freq > 0 {
                    if let Some(ref clk) = audio_clock {
                        let mut hw_pos = 0u64;
                        if clk.GetPosition(&mut hw_pos, None).is_ok() {
                            let hw_frames = ((hw_pos as u128 * rate as u128) / clock_freq as u128) as u64;
                            total_dma_frames
                                .saturating_sub(hw_frames)
                                .min((rate as u64).saturating_mul(2))
                        } else {
                            0
                        }
                    } else {
                        0
                    }
                } else {
                    0
                };
                let audible_frames = total_frames_played
                    .saturating_sub(track_base_frame)
                    .saturating_sub(hw_latency_frames);
                let sec = audible_frames as f64 / rate as f64;
                emit_event(serde_json::json!({
                    "ev": "pos",
                    "audible": audible_frames,
                    "sec": sec,
                    "bytes": total_bytes_streamed,
                    "underruns": underruns
                }));
                last_progress_report = Instant::now();
            }
        }

        // Graceful double-buffer silence mute before halting WASAPI clock to avoid click/pop
        if !exited_on_eof && !device_lost {
            if WaitForSingleObject(audio_event, 60).0 == 0 {
                if render_client.GetBuffer(buffer_frame_count).is_ok() {
                    let _ = render_client.ReleaseBuffer(buffer_frame_count, 0x2);
                }
            }
            let period_ms = ((buffer_frame_count as u64 * 1000) / (rate as u64).max(1)).clamp(10, 35);
            thread::sleep(Duration::from_millis(period_ms));
        }

        reader_stop.store(true, Ordering::Release);
        let _ = reader_handle.join();
        let _ = client.Stop();
        let _ = client.Reset();
        let _ = CloseHandle(audio_event);
        if device_lost {
            return Err(DEVICE_LOST.to_string());
        }
    }

    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn run_wasapi_playback_loop<F>(
    _opts: &ExclusiveStartOptions,
    _running: &Arc<AtomicBool>,
    _paused: &Arc<AtomicBool>,
    _seek_byte: &Arc<AtomicU64>,
    _stop_signal: &Arc<AtomicBool>,
    _active_frame_bytes: &Arc<Mutex<u16>>,
    _next_track: &Arc<Mutex<Option<ExclusiveGaplessNext>>>,
    _emit_event: &F,
) -> Result<(), String>
where
    F: Fn(serde_json::Value),
{
    Err("WASAPI exclusive mode is only available on Windows".to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(target_os = "windows")]
    fn a_device_that_went_away_is_told_from_a_hiccup() {
        use super::{LostDevice, HRESULT};
        let refused = HRESULT(0x8889_0006u32 as i32);
        let mut d = LostDevice::default();
        assert!(!d.timed_out(Ok(0)) && !d.refused(refused));
        d.works();
        assert!(!d.timed_out(Ok(0)) && !d.timed_out(Ok(0)));
        assert!(d.timed_out(Ok(0)));
        assert!(LostDevice::default().refused(HRESULT(0x8889_0004u32 as i32)));
        assert!(LostDevice::default().timed_out(Err(HRESULT(0x8889_0004u32 as i32).into())));
        let mut d = LostDevice::default();
        assert!((0..39).all(|_| !d.refused(refused)) && d.refused(refused));
    }

    use super::*;
    use std::io::Cursor;

    #[test]
    fn test_is_riff_wav_header() {
        let mut hdr = vec![0u8; 44];
        hdr[0..4].copy_from_slice(b"RIFF");
        hdr[8..12].copy_from_slice(b"WAVE");
        assert!(is_riff_wav_header(&hdr));
        assert!(!is_riff_wav_header(&hdr[..43]));
        hdr[8..12].copy_from_slice(b"TEST");
        assert!(!is_riff_wav_header(&hdr));
    }

    #[test]
    fn test_read_exact_or_eof_partial_and_full() {
        let data = vec![1u8; 10];
        let mut cursor = Cursor::new(data);
        let mut dst = [0u8; 44];
        let n = read_exact_or_eof(&mut cursor, &mut dst).unwrap();
        assert_eq!(n, 10);

        let full = vec![7u8; 60];
        let mut cursor2 = Cursor::new(full);
        let n2 = read_exact_or_eof(&mut cursor2, &mut dst).unwrap();
        assert_eq!(n2, 44);
        assert!(dst.iter().all(|&b| b == 7));
    }

    #[test]
    fn test_drain_fifo_aligned_wraps_ringbuffer_slices() {
        let mut fifo = VecDeque::with_capacity(16);
        fifo.extend(0u8..14u8);
        fifo.drain(..10);
        // Push past physical capacity to force non-contiguous wrap in VecDeque slices
        fifo.extend(14u8..26u8);
        assert_eq!(fifo.len(), 16);

        let mut dst = vec![0u8; 16];
        // Frame size 6 -> aligns 16 down to 12 bytes
        let drained = drain_fifo_aligned(&mut fifo, 6, &mut dst[..15]);
        assert_eq!(drained, 12);
        let expected: Vec<u8> = (10u8..22u8).collect();
        assert_eq!(&dst[..12], expected.as_slice());
        assert_eq!(fifo.into_iter().collect::<Vec<u8>>(), vec![22, 23, 24, 25]);
    }

    #[test]
    fn test_pack_split_slices_to_wasapi_24bit_and_32bit_wraparound() {
        // 24-bit (6 bytes/frame) split right inside frame 1 (4 bytes in s1, 2 bytes in s2)
        // Frame 0: L=[0x11,0x22,0x33], R=[0x44,0x55,0x66]
        // Frame 1: L=[0x77,0x88,0x99], R=[0xAA,0xBB,0xCC]
        let s1 = [0x11u8, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA];
        let s2 = [0xBBu8, 0xCC];
        let mut dst = vec![0xFFu8; 3 * 8]; // 3 buffer frames -> frame 2 must be zero-filled
        let frames = pack_split_slices_to_wasapi(&s1, &s2, 3, 6, &mut dst);
        assert_eq!(frames, 2);
        assert_eq!(&dst[0..8], &[0, 0x11, 0x22, 0x33, 0, 0x44, 0x55, 0x66]);
        assert_eq!(&dst[8..16], &[0, 0x77, 0x88, 0x99, 0, 0xAA, 0xBB, 0xCC]);
        assert_eq!(&dst[16..24], &[0u8; 8]);

        // 32-bit (8 bytes/frame) split inside frame 0 (5 bytes in s1, 3 bytes in s2)
        let s1_32 = [1u8, 2, 3, 4, 5];
        let s2_32 = [6u8, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let mut dst32 = vec![0xEEu8; 2 * 8];
        let frames32 = pack_split_slices_to_wasapi(&s1_32, &s2_32, 2, 8, &mut dst32);
        assert_eq!(frames32, 2);
        let expected32: Vec<u8> = (1u8..=16u8).collect();
        assert_eq!(dst32, expected32);
    }
}
