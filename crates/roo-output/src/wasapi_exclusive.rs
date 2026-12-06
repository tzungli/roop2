use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Condvar, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};
use serde::{Deserialize, Serialize};
#[cfg(target_os = "windows")]
use roo_dsp::live_bridge::{try_open_local_url, LiveByteReader};
#[cfg(target_os = "windows")]
use windows::Win32::Media::Audio::{
    IMMDeviceEnumerator, MMDeviceEnumerator, IAudioClient, IAudioRenderClient,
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
use crate::probe::KSDATAFORMAT_SUBTYPE_PCM;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExclusiveStartOptions {
    pub url: String,
    pub rate: u32,
    #[serde(default, rename = "startByte")]
    pub start_byte: u64,
    #[serde(default, rename = "deviceId")]
    pub device_id: String,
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
    stop_signal: Arc<AtomicBool>,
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
            stop_signal: Arc::new(AtomicBool::new(false)),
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
        // 24-bit stereo block align = 6 bytes, 44 bytes WAV header
        let byte_pos = 44 + (stream_seconds.max(0.0) * rate as f64 * 6.0).round() as u64;
        self.seek_byte.store(byte_pos, Ordering::SeqCst);
        true
    }

    pub fn stop(&self) {
        self.stop_signal.store(true, Ordering::SeqCst);
        self.running.store(false, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
        *self.current_rate.lock().unwrap() = 0;
    }

    pub fn start<F>(&self, opts: ExclusiveStartOptions, emit_event: F) -> Result<(), String>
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
        let seek_byte = self.seek_byte.clone();
        let stop_signal = self.stop_signal.clone();

        thread::spawn(move || {
            let res = if opts.device_id.starts_with("asio:") {
                crate::asio::run_asio_playback_loop(&opts, &running, &paused, &seek_byte, &stop_signal, &emit_event)
            } else {
                run_wasapi_playback_loop(&opts, &running, &paused, &seek_byte, &stop_signal, &emit_event)
            };
            running.store(false, Ordering::SeqCst);
            if let Err(e) = res {
                emit_event(serde_json::json!({
                    "ev": "fail",
                    "code": "RP-WASAPI-ERR",
                    "msg": e
                }));
            }
        });

        Ok(())
    }
}

#[cfg(target_os = "windows")]
struct StreamFifo {
    buf: VecDeque<u8>,
    eof: bool,
    pending_seek: Option<u64>,
    stop: bool,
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
    shared: &(Mutex<StreamFifo>, Condvar),
    reader_stop: &AtomicBool,
) -> std::io::Result<usize> {
    let (lock, _) = shared;
    let mut read_total = 0usize;
    while read_total < dst.len() {
        {
            let fifo = lock.lock().unwrap();
            if fifo.stop || fifo.pending_seek.is_some() {
                reader_stop.store(true, Ordering::Relaxed);
                return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "header interrupted"));
            }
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
fn calc_fifo_buffer_ms(fifo_bytes: usize, rate: u32, bytes_per_frame: usize) -> u32 {
    let bps = (rate as u64).saturating_mul(bytes_per_frame as u64).max(1);
    ((fifo_bytes as u64).saturating_mul(1000) / bps) as u32
}

#[cfg(target_os = "windows")]
fn run_stream_reader_thread(
    url: String,
    initial_start_byte: u64,
    initial_source: ByteFeedSource,
    rate: u32,
    bytes_per_frame: usize,
    max_buf_bytes: usize,
    shared: Arc<(Mutex<StreamFifo>, Condvar)>,
) {
    let (lock, cvar) = &*shared;
    let http_client = reqwest::blocking::Client::new();
    let mut source = initial_source;
    let mut current_offset = initial_start_byte;
    let mut need_header_check = current_offset == 0;
    let mut chunk = vec![0u8; 65_536];
    let reader_stop = AtomicBool::new(false);
    let mut last_report_at = Instant::now();

    loop {
        let mut fifo_len_snapshot;
        // Check stop or seek before reading
        {
            let mut fifo = lock.lock().unwrap();
            if fifo.stop {
                reader_stop.store(true, Ordering::Relaxed);
                cvar.notify_all();
                return;
            }
            if let Some(seek_pos) = fifo.pending_seek.take() {
                fifo.buf.clear();
                fifo.eof = false;
                fifo_len_snapshot = 0;
                drop(fifo);
                match &mut source {
                    ByteFeedSource::Direct(_) => {
                        current_offset = seek_pos;
                        need_header_check = current_offset == 0;
                    }
                    ByteFeedSource::Http(_) => {
                        match http_client
                            .get(&url)
                            .header("Range", format!("bytes={}-", seek_pos))
                            .send()
                        {
                            Ok(new_resp) => {
                                source = ByteFeedSource::Http(new_resp);
                                current_offset = seek_pos;
                                need_header_check = current_offset == 0;
                            }
                            Err(e) => {
                                tracing::warn!("WASAPI exclusive seek HTTP failed: {}", e);
                                let mut fifo = lock.lock().unwrap();
                                fifo.eof = true;
                                cvar.notify_all();
                                return;
                            }
                        }
                    }
                }
                if last_report_at.elapsed() >= Duration::from_millis(80) {
                    source.report_consumer_buffer_ms(calc_fifo_buffer_ms(
                        fifo_len_snapshot,
                        rate,
                        bytes_per_frame,
                    ));
                    last_report_at = Instant::now();
                }
                continue;
            }
            while fifo.buf.len() >= max_buf_bytes && !fifo.stop && fifo.pending_seek.is_none() {
                let buf_ms = calc_fifo_buffer_ms(fifo.buf.len(), rate, bytes_per_frame);
                drop(fifo);
                source.report_consumer_buffer_ms(buf_ms);
                last_report_at = Instant::now();
                let guard = lock.lock().unwrap();
                let (next_fifo, _) = cvar.wait_timeout(guard, Duration::from_millis(60)).unwrap();
                fifo = next_fifo;
            }
            if fifo.stop {
                reader_stop.store(true, Ordering::Relaxed);
                cvar.notify_all();
                return;
            }
            if fifo.pending_seek.is_some() {
                continue;
            }
            fifo_len_snapshot = fifo.buf.len();
        }

        if last_report_at.elapsed() >= Duration::from_millis(80) {
            source.report_consumer_buffer_ms(calc_fifo_buffer_ms(
                fifo_len_snapshot,
                rate,
                bytes_per_frame,
            ));
            last_report_at = Instant::now();
        }

        if need_header_check {
            need_header_check = false;
            let mut hdr = [0u8; 44];
            match read_header_exact_source(&mut source, current_offset, &mut hdr, &shared, &reader_stop) {
                Ok(n) if n > 0 => {
                    current_offset += n as u64;
                    if !(n == 44 && is_riff_wav_header(&hdr)) {
                        let mut fifo = lock.lock().unwrap();
                        if !fifo.stop && fifo.pending_seek.is_none() {
                            fifo.buf.extend(&hdr[..n]);
                            cvar.notify_all();
                        }
                    }
                }
                Ok(_) => {
                    let mut fifo = lock.lock().unwrap();
                    fifo.eof = true;
                    cvar.notify_all();
                    while fifo.pending_seek.is_none() && !fifo.stop {
                        fifo = cvar.wait(fifo).unwrap();
                    }
                    continue;
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    tracing::warn!("WASAPI exclusive stream header read failed: {}", e);
                    let mut fifo = lock.lock().unwrap();
                    fifo.eof = true;
                    cvar.notify_all();
                    return;
                }
            }
            continue;
        }

        match source.read_at(current_offset, &mut chunk, &reader_stop) {
            Ok(0) => {
                let mut fifo = lock.lock().unwrap();
                fifo.eof = true;
                cvar.notify_all();
                while fifo.pending_seek.is_none() && !fifo.stop {
                    fifo = cvar.wait(fifo).unwrap();
                }
            }
            Ok(n) => {
                current_offset += n as u64;
                let mut fifo = lock.lock().unwrap();
                if fifo.stop {
                    reader_stop.store(true, Ordering::Relaxed);
                    cvar.notify_all();
                    return;
                }
                if fifo.pending_seek.is_none() {
                    fifo.buf.extend(&chunk[..n]);
                    fifo_len_snapshot = fifo.buf.len();
                    cvar.notify_all();
                } else {
                    fifo_len_snapshot = fifo.buf.len();
                }
                drop(fifo);
                if last_report_at.elapsed() >= Duration::from_millis(80) {
                    source.report_consumer_buffer_ms(calc_fifo_buffer_ms(
                        fifo_len_snapshot,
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
                let buf_ms = {
                    let fifo = lock.lock().unwrap();
                    calc_fifo_buffer_ms(fifo.buf.len(), rate, bytes_per_frame)
                };
                source.report_consumer_buffer_ms(buf_ms);
                last_report_at = Instant::now();
                continue;
            }
            Err(_) => {
                let mut fifo = lock.lock().unwrap();
                fifo.eof = true;
                cvar.notify_all();
                while fifo.pending_seek.is_none() && !fifo.stop {
                    fifo = cvar.wait(fifo).unwrap();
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
    emit_event: &F,
) -> Result<(), String>
where
    F: Fn(serde_json::Value),
{
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("CoCreateInstance MMDeviceEnumerator failed: {}", e))?;

        let device = if !opts.device_id.is_empty() {
            let h_id: windows::core::HSTRING = opts.device_id.as_str().into();
            enumerator.GetDevice(&h_id).unwrap_or_else(|_| {
                enumerator.GetDefaultAudioEndpoint(eRender, eConsole).unwrap()
            })
        } else {
            enumerator.GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|e| format!("GetDefaultAudioEndpoint failed: {}", e))?
        };

        let mut client: IAudioClient = device.Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("Activate IAudioClient failed: {}", e))?;

        let rate = opts.rate;
        let bits = 24u16;
        let block_align = 2 * (32 / 8); // 24-bit in 32-bit container

        let mut wf = WAVEFORMATEXTENSIBLE::default();
        wf.Format.wFormatTag = 0xFFFE;
        wf.Format.nChannels = 2;
        wf.Format.nSamplesPerSec = rate;
        wf.Format.wBitsPerSample = 32;
        wf.Format.nBlockAlign = block_align;
        wf.Format.nAvgBytesPerSec = rate * block_align as u32;
        wf.Format.cbSize = 22;
        wf.Samples.wValidBitsPerSample = bits;
        wf.dwChannelMask = 0x3;
        wf.SubFormat = KSDATAFORMAT_SUBTYPE_PCM;

        let p_fmt = &wf as *const _ as *const WAVEFORMATEX;
        let mut buffer_duration_hns: i64 = 500000; // 50 ms

        let init_res = client.Initialize(
            AUDCLNT_SHAREMODE_EXCLUSIVE,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            buffer_duration_hns,
            buffer_duration_hns,
            p_fmt,
            None,
        );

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
                    p_fmt,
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

        emit_event(serde_json::json!({
            "ev": "ready",
            "rate": rate,
            "bufferMs": buffer_duration_hns / 10000
        }));

        let bytes_per_frame = 6usize; // 24-bit stereo in stream
        let initial_start = if opts.start_byte == 0 {
            0
        } else {
            44 + ((opts.start_byte.saturating_sub(44)) / bytes_per_frame as u64)
                * bytes_per_frame as u64
        };

        // Connect directly via in-memory loopback bridge when available, falling back to HTTP
        let initial_source = if let Some(direct_reader) = try_open_local_url(&opts.url) {
            tracing::debug!("WASAPI exclusive direct bridge opened for {}", opts.url);
            ByteFeedSource::Direct(direct_reader)
        } else {
            let http_client = reqwest::blocking::Client::new();
            let initial_resp = match http_client
                .get(&opts.url)
                .header("Range", format!("bytes={}-", initial_start))
                .send()
            {
                Ok(r) => r,
                Err(e) => {
                    let _ = CloseHandle(audio_event);
                    return Err(format!("Failed to connect to audio stream: {}", e));
                }
            };
            ByteFeedSource::Http(initial_resp)
        };

        let max_buf_bytes = (rate as usize).saturating_mul(bytes_per_frame).saturating_mul(3).max(256 * 1024);
        let prebuf_bytes = ((((rate as usize).saturating_mul(350) / 1000) * bytes_per_frame)
            / bytes_per_frame)
            * bytes_per_frame;
        let reprime_bytes = ((((rate as usize).saturating_mul(40) / 1000)
            .max(buffer_frame_count as usize))
            * bytes_per_frame)
            .min(prebuf_bytes);

        let shared = Arc::new((
            Mutex::new(StreamFifo {
                buf: VecDeque::with_capacity(max_buf_bytes.min(2 * 1024 * 1024)),
                eof: false,
                pending_seek: None,
                stop: false,
            }),
            Condvar::new(),
        ));

        let reader_shared = shared.clone();
        let reader_url = opts.url.clone();
        let reader_handle = thread::Builder::new()
            .name("wasapi-stream-reader".to_string())
            .spawn(move || {
                run_stream_reader_thread(
                    reader_url,
                    initial_start,
                    initial_source,
                    rate,
                    bytes_per_frame,
                    max_buf_bytes,
                    reader_shared,
                );
            })
            .map_err(|e| {
                let _ = CloseHandle(audio_event);
                format!("Failed to spawn stream reader thread: {}", e)
            })?;

        // Pre-buffer ~350ms before starting WASAPI hardware clock (or timeout at 2000ms)
        {
            let (lock, cvar) = &*shared;
            let prebuf_deadline = Instant::now() + Duration::from_millis(2000);
            let mut fifo = lock.lock().unwrap();
            while fifo.buf.len() < prebuf_bytes
                && !fifo.eof
                && !stop_signal.load(Ordering::SeqCst)
            {
                let now = Instant::now();
                if now >= prebuf_deadline {
                    break;
                }
                let wait_dur = (prebuf_deadline - now).min(Duration::from_millis(50));
                let (next_fifo, _) = cvar.wait_timeout(fifo, wait_dur).unwrap();
                fifo = next_fifo;
            }
        }

        if let Err(e) = client.Start() {
            {
                let (lock, cvar) = &*shared;
                let mut fifo = lock.lock().unwrap();
                fifo.stop = true;
                cvar.notify_all();
            }
            let _ = reader_handle.join();
            let _ = CloseHandle(audio_event);
            return Err(format!("client.Start failed: {}", e));
        }

        let mut total_bytes_streamed = if opts.start_byte == 0 { 44 } else { initial_start };
        let mut last_progress_report = Instant::now();
        let mut raw_buf = vec![0u8; buffer_frame_count as usize * bytes_per_frame];
        let mut underruns: u64 = 0;
        let mut repriming = false;

        while !stop_signal.load(Ordering::SeqCst) {
            // Check if seek requested
            let req_seek = seek_byte.swap(0, Ordering::SeqCst);
            if req_seek > 0 {
                let aligned_seek = 44
                    + ((req_seek.saturating_sub(44)) / bytes_per_frame as u64)
                        * bytes_per_frame as u64;
                let (lock, cvar) = &*shared;
                let mut fifo = lock.lock().unwrap();
                fifo.pending_seek = Some(aligned_seek);
                fifo.buf.clear();
                fifo.eof = false;
                cvar.notify_all();
                repriming = false;
                total_bytes_streamed = aligned_seek;
            }

            if paused.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(50));
                continue;
            }

            let wait_res = WaitForSingleObject(audio_event, 2000);
            if wait_res.0 != 0 {
                continue;
            }

            let dest_buf_ptr = match render_client.GetBuffer(buffer_frame_count) {
                Ok(ptr) => ptr,
                Err(_) => continue,
            };

            let bytes_needed = buffer_frame_count as usize * bytes_per_frame;
            if raw_buf.len() < bytes_needed {
                raw_buf.resize(bytes_needed, 0);
            }

            let (valid_bytes, is_eof) = {
                let (lock, cvar) = &*shared;
                let mut fifo = lock.lock().unwrap();
                if repriming {
                    if fifo.buf.len() >= reprime_bytes || fifo.eof {
                        repriming = false;
                    }
                }
                let aligned = if repriming {
                    0
                } else {
                    drain_fifo_aligned(&mut fifo.buf, bytes_per_frame, &mut raw_buf[..bytes_needed])
                };
                if aligned == 0 && !fifo.eof && fifo.buf.len() < bytes_per_frame {
                    repriming = true;
                }
                let eof_now = fifo.eof && fifo.buf.len() < bytes_per_frame;
                if aligned > 0 {
                    cvar.notify_all();
                }
                (aligned, eof_now)
            };

            if valid_bytes == 0 && is_eof {
                let _ = render_client.ReleaseBuffer(buffer_frame_count, 0x2); // AUDCLNT_BUFFERFLAGS_SILENT
                emit_event(serde_json::json!({ "ev": "eof" }));
                break;
            }

            if valid_bytes < bytes_needed {
                underruns = underruns.saturating_add(1);
                if valid_bytes == 0 {
                    let _ = render_client.ReleaseBuffer(buffer_frame_count, 0x2);
                    continue;
                }
            }

            let frames_read = (valid_bytes / bytes_per_frame) as u32;

            // Pack 24-bit into 32-bit container (Left 3 bytes -> 4 bytes, Right 3 bytes -> 4 bytes)
            let dest_slice = std::slice::from_raw_parts_mut(dest_buf_ptr, buffer_frame_count as usize * 8);
            for f in 0..frames_read as usize {
                let src_base = f * 6;
                let dst_base = f * 8;

                dest_slice[dst_base] = 0;
                dest_slice[dst_base + 1] = raw_buf[src_base];
                dest_slice[dst_base + 2] = raw_buf[src_base + 1];
                dest_slice[dst_base + 3] = raw_buf[src_base + 2];

                dest_slice[dst_base + 4] = 0;
                dest_slice[dst_base + 5] = raw_buf[src_base + 3];
                dest_slice[dst_base + 6] = raw_buf[src_base + 4];
                dest_slice[dst_base + 7] = raw_buf[src_base + 5];
            }

            // Zero fill remainder on partial period / graceful live underrun recovery
            if frames_read < buffer_frame_count {
                for item in dest_slice
                    .iter_mut()
                    .take(buffer_frame_count as usize * 8)
                    .skip(frames_read as usize * 8)
                {
                    *item = 0;
                }
            }

            let _ = render_client.ReleaseBuffer(buffer_frame_count, 0);
            total_bytes_streamed += valid_bytes as u64;

            if last_progress_report.elapsed() >= Duration::from_millis(250) {
                let audible_frames = total_bytes_streamed.saturating_sub(44) / bytes_per_frame as u64;
                let sec = total_bytes_streamed.saturating_sub(44) as f64 / (rate as f64 * bytes_per_frame as f64);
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

        {
            let (lock, cvar) = &*shared;
            let mut fifo = lock.lock().unwrap();
            fifo.stop = true;
            cvar.notify_all();
        }
        let _ = reader_handle.join();
        let _ = client.Stop();
        let _ = client.Reset();
        let _ = CloseHandle(audio_event);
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
    _emit_event: &F,
) -> Result<(), String>
where
    F: Fn(serde_json::Value),
{
    Err("WASAPI exclusive mode is only available on Windows".to_string())
}

#[cfg(test)]
mod tests {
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
}
