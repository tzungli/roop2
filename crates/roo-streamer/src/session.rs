use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Once, RwLock};
use roo_dsp::live_bridge::{register_live_reader_factory, LiveByteReader};
use roo_dsp::{
    build_dff_header, build_dsf_header, dsf_blocks_to_dff, DsdModulator, DitherType,
    PeqBand, PeqChain, PreparedIr, REGISTRY,
};
use roo_decoder::{
    build_native_dsf_dop64_wav, pack_dsd_pair_to_dop_frames, read_impulse_response,
    read_pcm_samples, LongTail, PcmSource, MAX_IN_RAM_SECS,
};
use anyhow::{bail, Result};
use crate::live_change::{ChangeSlot, Changed, Changer, Source, StreamFacts};
use crate::seam::{continued_stream, resampled_rate, RawEnds, SeamSlot, Seams, DSD_LEAD_FRAMES};
use crate::track_stream::{spawn_windows, whole_track_true_peak};

const PROGRESSIVE_RAM_WINDOW_BYTES: usize = 36 * 1024 * 1024;
const PROGRESSIVE_RAM_KEEP_BEHIND_BYTES: u64 = 2 * 1024 * 1024;
const PROGRESSIVE_WRITER_AHEAD_CAP_BYTES: u64 = 24 * 1024 * 1024;

fn compute_progressive_lead_in_sec(
    start_sec: f64,
    gapless: bool,
    is_dsd: bool,
    dsd_multiplier: u32,
) -> f64 {
    if start_sec > 0.0 || gapless {
        0.0
    } else if is_dsd && dsd_multiplier >= 256 {
        1.4
    } else if is_dsd {
        1.0
    } else {
        0.8
    }
}

/// Silence at the start of a stream with these options, unless it continues another stream.
pub fn stream_lead_in_sec(opts: &DspStreamOptions) -> f64 {
    let mode = opts.dsd_mode.as_deref().unwrap_or("").trim().to_lowercase();
    let multiplier = mode.strip_prefix("dsd").and_then(|m| m.parse().ok()).unwrap_or(64);
    compute_progressive_lead_in_sec(opts.start_sec, opts.gapless.unwrap_or(false), !mode.is_empty(), multiplier)
}

/// Bounded sliding RAM window for `ProgressiveSession` so sequential HTTP/WASAPI playback
/// reads directly from memory (zero disk read stalls) while capping RAM at 24 MB.
pub struct ProgressiveRamWindow {
    header: Vec<u8>,
    window_start: u64,
    data: VecDeque<u8>,
    max_bytes: usize,
    reader_pos: u64,
}

impl ProgressiveRamWindow {
    pub fn new(header: Vec<u8>, max_bytes: usize) -> Self {
        let hdr_len = header.len() as u64;
        Self {
            header,
            window_start: hdr_len,
            data: VecDeque::with_capacity(max_bytes.min(4 * 1024 * 1024)),
            max_bytes: max_bytes.max(512),
            reader_pos: hdr_len,
        }
    }

    pub fn window_range(&self) -> (u64, u64) {
        (self.window_start, self.window_start + self.data.len() as u64)
    }

    pub fn push_sequential(&mut self, offset: u64, bytes: &[u8], reader_pos: u64) {
        if bytes.is_empty() {
            return;
        }
        self.reader_pos = self.reader_pos.max(reader_pos);
        let keep_from = self.reader_pos.saturating_sub(PROGRESSIVE_RAM_KEEP_BEHIND_BYTES);
        if keep_from > self.window_start && !self.data.is_empty() {
            let evict = ((keep_from - self.window_start) as usize).min(self.data.len());
            self.data.drain(..evict);
            self.window_start += evict as u64;
        }

        if self.data.is_empty() && offset > self.window_start {
            self.window_start = offset;
        }
        let window_end = self.window_start + self.data.len() as u64;
        if offset != window_end {
            return;
        }
        let room = self.max_bytes.saturating_sub(self.data.len());
        if room == 0 {
            return;
        }
        let take = bytes.len().min(room);
        self.data.extend(&bytes[..take]);
    }

    fn available_at(&self, pos: u64) -> usize {
        let hdr_len = self.header.len() as u64;
        if pos < hdr_len {
            return self.header.len() - pos as usize;
        }
        if pos < self.window_start {
            return 0;
        }
        let rel = (pos - self.window_start) as usize;
        self.data.len().saturating_sub(rel)
    }

    pub fn read_into(&mut self, pos: u64, dst: &mut [u8]) -> Option<usize> {
        let avail = self.available_at(pos).min(dst.len());
        if avail == 0 {
            return None;
        }
        let hdr_len = self.header.len() as u64;
        if pos < hdr_len {
            let rel = pos as usize;
            dst[..avail].copy_from_slice(&self.header[rel..rel + avail]);
        } else {
            let rel = (pos - self.window_start) as usize;
            let (s1, s2) = self.data.as_slices();
            if rel < s1.len() {
                let first = avail.min(s1.len() - rel);
                dst[..first].copy_from_slice(&s1[rel..rel + first]);
                if avail > first {
                    let second = avail - first;
                    dst[first..avail].copy_from_slice(&s2[..second]);
                }
            } else {
                let s2_off = rel - s1.len();
                dst[..avail].copy_from_slice(&s2[s2_off..s2_off + avail]);
            }
        }
        self.reader_pos = self.reader_pos.max(pos + avail as u64);
        Some(avail)
    }

    pub fn read_vec(&mut self, pos: u64, max_len: usize) -> Option<Vec<u8>> {
        let avail = self.available_at(pos).min(max_len);
        if avail == 0 {
            return None;
        }
        let mut out = vec![0u8; avail];
        self.read_into(pos, &mut out);
        Some(out)
    }
}

pub struct ProgressiveSession {
    pub token: String,
    pub temp_file_path: PathBuf,
    pub mime_type: &'static str,
    pub total_bytes: u64,
    pub bytes_written: Arc<AtomicU64>,
    pub is_completed: Arc<AtomicBool>,
    pub is_cancelled: Arc<AtomicBool>,
    pub notify: Arc<tokio::sync::Notify>,
    pub std_notify: Arc<(Mutex<()>, Condvar)>,
    pub ram_window: Arc<Mutex<ProgressiveRamWindow>>,
    pub reader_pos: Arc<AtomicU64>,
    pub reader_active: Arc<AtomicBool>,
    pub is_temp_file: bool,
    pub(crate) seam: SeamSlot,
    pub(crate) change: ChangeSlot,
}

/// Bytes of audio per second, from the header of a WAV or DSF stream.
fn bytes_per_sec(header: &[u8]) -> Option<f64> {
    let number = |at: usize| Some(u32::from_le_bytes(header.get(at..at + 4)?.try_into().ok()?));
    let rate = match header.get(..4)? {
        b"DSD " => number(56)? as f64 * 2.0 / 8.0,
        _ => number(28)? as f64,
    };
    (rate > 0.0).then_some(rate)
}

/// Whether a player can go to `sec` of the stream `token` without waiting for more than a second. The
/// audio is rendered only a little ahead of what plays. `true` for streams that are not rendered here.
pub fn stream_reaches(token: &str, sec: f64) -> bool {
    let Some(session) = get_progressive_session(token) else { return true };
    if session.is_completed.load(Ordering::Acquire) {
        return true;
    }
    let Some((rate, start)) = session.ram_window.lock().ok().and_then(|w| Some((bytes_per_sec(&w.header)?, w.header.len()))) else {
        return true;
    };
    let audio = session.bytes_written.load(Ordering::Acquire).saturating_sub(start as u64);
    sec <= audio as f64 / rate + 1.0
}

/// [`stream_reaches`] for the stream at `url`.
pub fn stream_url_reaches(url: &str, sec: f64) -> bool {
    let token = url.split("/stream/").nth(1).and_then(|rest| rest.split(['/', '?']).next());
    token.is_none_or(|token| stream_reaches(token, sec))
}

impl ProgressiveSession {
    #[allow(clippy::too_many_arguments)]
    fn build(
        token: &str,
        temp_file_path: PathBuf,
        mime_type: &'static str,
        total_bytes: u64,
        bytes_written: Arc<AtomicU64>,
        is_completed: Arc<AtomicBool>,
        is_cancelled: Arc<AtomicBool>,
        notify: Arc<tokio::sync::Notify>,
        header: Vec<u8>,
        initial_offset: u64,
        initial_payload: &[u8],
        is_temp_file: bool,
    ) -> Arc<Self> {
        let hdr_len = header.len() as u64;
        let mut win = ProgressiveRamWindow::new(header, PROGRESSIVE_RAM_WINDOW_BYTES);
        if !initial_payload.is_empty() {
            win.push_sequential(initial_offset, initial_payload, hdr_len);
        }
        Arc::new(Self {
            token: token.to_string(),
            temp_file_path,
            mime_type,
            total_bytes,
            bytes_written,
            is_completed,
            is_cancelled,
            notify,
            std_notify: Arc::new((Mutex::new(()), Condvar::new())),
            ram_window: Arc::new(Mutex::new(win)),
            reader_pos: Arc::new(AtomicU64::new(hdr_len)),
            reader_active: Arc::new(AtomicBool::new(false)),
            is_temp_file,
            seam: SeamSlot::default(),
            change: ChangeSlot::default(),
        })
    }

    pub fn notify_all_waiters(&self) {
        self.notify.notify_waiters();
        self.std_notify.1.notify_all();
    }

    pub fn record_external_read(&self, end_pos: u64) {
        self.reader_active.store(true, Ordering::Relaxed);
        self.reader_pos.fetch_max(end_pos, Ordering::Relaxed);
    }

    pub fn try_read_ram_into(&self, pos: u64, dst: &mut [u8]) -> Option<usize> {
        self.reader_active.store(true, Ordering::Relaxed);
        let mut guard = self.ram_window.lock().ok()?;
        let n = guard.read_into(pos, dst)?;
        self.reader_pos.fetch_max(guard.reader_pos, Ordering::Relaxed);
        Some(n)
    }

    pub fn try_read_ram_vec(&self, pos: u64, max_len: usize) -> Option<Vec<u8>> {
        self.reader_active.store(true, Ordering::Relaxed);
        let mut guard = self.ram_window.lock().ok()?;
        let v = guard.read_vec(pos, max_len)?;
        self.reader_pos.fetch_max(guard.reader_pos, Ordering::Relaxed);
        Some(v)
    }
}

impl Drop for ProgressiveSession {
    fn drop(&mut self) {
        self.is_cancelled.store(true, Ordering::Relaxed);
        self.std_notify.1.notify_all();
        if self.is_temp_file {
            let _ = std::fs::remove_file(&self.temp_file_path);
        }
    }
}

struct ProgressiveSessionReader {
    session: Arc<ProgressiveSession>,
    disk_file: Option<std::fs::File>,
}

impl LiveByteReader for ProgressiveSessionReader {
    fn read_at(&mut self, offset: u64, dst: &mut [u8], stop: &AtomicBool) -> std::io::Result<usize> {
        if dst.is_empty()
            || offset >= self.session.total_bytes
            || stop.load(Ordering::Relaxed)
            || self.session.is_cancelled.load(Ordering::Acquire)
        {
            return Ok(0);
        }
        self.session.reader_active.store(true, Ordering::Relaxed);

        let max_want = dst.len().min((self.session.total_bytes - offset) as usize);
        loop {
            if stop.load(Ordering::Relaxed) || self.session.is_cancelled.load(Ordering::Acquire) {
                return Ok(0);
            }
            let written = self.session.bytes_written.load(Ordering::Acquire);
            if offset < written {
                break;
            }
            if self.session.is_completed.load(Ordering::Acquire) {
                // The last part may have been written since `written` was read
                if offset >= self.session.bytes_written.load(Ordering::Acquire) {
                    return Ok(0);
                }
                break;
            }
            let (lock, cvar) = &*self.session.std_notify;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if self.session.bytes_written.load(Ordering::Acquire) > offset
                || self.session.is_completed.load(Ordering::Acquire)
                || self.session.is_cancelled.load(Ordering::Acquire)
                || stop.load(Ordering::Relaxed)
            {
                break;
            }
            let _ = cvar.wait_timeout(guard, std::time::Duration::from_millis(50));
        }

        let written = self.session.bytes_written.load(Ordering::Acquire);
        let avail = written.saturating_sub(offset).min(max_want as u64) as usize;
        if avail == 0 {
            return Ok(0);
        }

        if let Some(n) = self.session.try_read_ram_into(offset, &mut dst[..avail]) {
            return Ok(n);
        }

        use std::io::{Read, Seek, SeekFrom};
        if self.disk_file.is_none() {
            self.disk_file = Some(std::fs::File::open(&self.session.temp_file_path)?);
        }
        let file = self.disk_file.as_mut().unwrap();
        file.seek(SeekFrom::Start(offset))?;
        let n = file.read(&mut dst[..avail])?;
        self.session.record_external_read(offset + n as u64);
        Ok(n)
    }
}

static PROGRESSIVE_SESSIONS: LazyLock<RwLock<HashMap<String, Arc<ProgressiveSession>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
static PROGRESSIVE_SESSION_ORDER: LazyLock<Mutex<VecDeque<String>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));
const MAX_PROGRESSIVE_SESSIONS: usize = 6;

static REGISTER_STREAM_BRIDGE: Once = Once::new();

fn ensure_stream_bridge_registered() {
    REGISTER_STREAM_BRIDGE.call_once(|| {
        register_live_reader_factory(
            "/stream/",
            Arc::new(|path_and_query| {
                let path = path_and_query.split('?').next()?;
                let rest = path.strip_prefix("/stream/")?;
                let token = rest.split('/').next().filter(|t| !t.is_empty())?;
                let session = get_progressive_session(token)?;
                if session.mime_type != "audio/wav" {
                    return None;
                }
                Some(Box::new(ProgressiveSessionReader {
                    session,
                    disk_file: None,
                }))
            }),
        );
    });
}

fn insert_progressive_session(token: &str, session: Arc<ProgressiveSession>) {
    ensure_stream_bridge_registered();
    let evicted: Vec<Arc<ProgressiveSession>> = {
        let mut sessions = PROGRESSIVE_SESSIONS.write().unwrap();
        let mut order = PROGRESSIVE_SESSION_ORDER.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed = Vec::new();
        if let Some(prev) = sessions.insert(token.to_string(), session) {
            removed.push(prev);
        }
        order.retain(|t| t != token);
        order.push_back(token.to_string());
        while sessions.len() > MAX_PROGRESSIVE_SESSIONS {
            if let Some(oldest) = order.pop_front() {
                if oldest == token {
                    order.push_back(oldest);
                    break;
                }
                if let Some(old_sess) = sessions.remove(&oldest) {
                    removed.push(old_sess);
                }
            } else {
                break;
            }
        }
        removed
    };
    for old in evicted {
        old.is_cancelled.store(true, Ordering::Relaxed);
        old.notify_all_waiters();
    }
}

pub fn get_progressive_session(token: &str) -> Option<Arc<ProgressiveSession>> {
    PROGRESSIVE_SESSIONS.read().unwrap().get(token).cloned()
}

pub fn cancel_all_progressive_streams() {
    crate::dsd_file_stream::cancel_all();
    crate::online_stream::cancel_all();
    let mut write = PROGRESSIVE_SESSIONS.write().unwrap();
    for session in write.values() {
        session.is_cancelled.store(true, Ordering::Relaxed);
        session.notify_all_waiters();
    }
    write.clear();
    if let Ok(mut order) = PROGRESSIVE_SESSION_ORDER.lock() {
        order.clear();
    }
}

pub fn cancel_progressive_stream(token: &str) {
    crate::dsd_file_stream::cancel(token);
    crate::online_stream::cancel(token);
    let mut write = PROGRESSIVE_SESSIONS.write().unwrap();
    if let Some(session) = write.remove(token) {
        session.is_cancelled.store(true, Ordering::Relaxed);
        session.notify_all_waiters();
    }
    for other in write.values() {
        other.seam.forget(token);
    }
    if let Ok(mut order) = PROGRESSIVE_SESSION_ORDER.lock() {
        order.retain(|t| t != token);
    }
}

#[derive(Debug, Clone, PartialEq)]
struct AnalogParams {
    mode: roo_dsp::AnalogMode,
    amount: f64,
    tuning: roo_dsp::AnalogTuning,
}

impl From<&DspExtraConfig> for AnalogParams {
    fn from(extra: &DspExtraConfig) -> Self {
        Self {
            mode: roo_dsp::AnalogMode::from_str_lossy(&extra.analog_mode),
            amount: if extra.analog_amount.is_finite() { extra.analog_amount.clamp(0.1, 1.0) } else { 0.65 },
            tuning: extra.analog_tuning(),
        }
    }
}

/// The analog character of one stream, applied piece by piece ahead of the resampler.
pub(crate) struct AnalogCursor {
    src_rate: f64,
    params: AnalogParams,
    processed_until: usize,
    processor: roo_dsp::AnalogCharacter,
    peq_4x_cfg: Option<(f64, Vec<roo_dsp::PeqBand>)>,
}

impl AnalogCursor {
    fn build_processor(
        src_rate: f64,
        p: &AnalogParams,
        peq_4x_cfg: &Option<(f64, Vec<roo_dsp::PeqBand>)>,
    ) -> roo_dsp::AnalogCharacter {
        let proc = roo_dsp::AnalogCharacter::with_tuning(src_rate, p.mode, p.amount, p.tuning);
        if let Some((pre_gain_db, bands)) = peq_4x_cfg.as_ref() {
            proc.with_peq_4x(*pre_gain_db, bands)
        } else {
            proc
        }
    }

    fn new(src_rate: u32, extra: &DspExtraConfig, peq_4x_cfg: Option<(f64, Vec<roo_dsp::PeqBand>)>) -> Self {
        let params = AnalogParams::from(extra);
        let processor = Self::build_processor(src_rate as f64, &params, &peq_4x_cfg);
        Self { src_rate: src_rate as f64, params, processed_until: 0, processor, peq_4x_cfg }
    }

    /// First frame of the buffers that is not processed yet.
    pub(crate) fn settled_from(&self) -> usize {
        self.processed_until
    }

    /// From frame `at` on, `new` takes the place of the buffers over `fade` frames. Its first `run_in`
    /// frames lie before `at`. The equalizer may move into the analog character or out of it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn change(
        &mut self,
        left: &mut Vec<f64>,
        right: &mut Vec<f64>,
        at: usize,
        fade: usize,
        extra: &DspExtraConfig,
        peq_4x_cfg: Option<(f64, Vec<roo_dsp::PeqBand>)>,
        new: (Vec<f64>, Vec<f64>),
        run_in: usize,
    ) {
        self.advance_to(left, right, at);
        let end = at + fade;
        left.truncate(end);
        right.truncate(end);
        let (mut new_l, mut new_r) = new;
        let rest = (new_l.split_off(run_in + fade), new_r.split_off(run_in + fade));

        let params = AnalogParams::from(extra);
        let off = |p: &AnalogParams| !p.mode.is_active();
        let same = (off(&params) && off(&self.params)) || (params == self.params && peq_4x_cfg == self.peq_4x_cfg);
        if !same {
            // Both sides run through their own devices, and the outputs are mixed
            let mut next = Self::build_processor(self.src_rate, &params, &peq_4x_cfg);
            if self.processor.is_active() {
                self.processor.process_in_place(&mut left[at..end], &mut right[at..end]);
            }
            if next.is_active() {
                next.process_in_place(&mut new_l, &mut new_r);
            }
            self.processor = next;
            self.processed_until = end;
        }
        self.params = params;
        self.peq_4x_cfg = peq_4x_cfg;
        for (old, new) in [(&mut *left, new_l), (&mut *right, new_r)] {
            for (i, (a, b)) in old[at..end].iter_mut().zip(&new[run_in..]).enumerate() {
                let w = fade_in_weight(i + 1, fade);
                *a = *a * (1.0 - w) + b * w;
            }
        }
        left.extend_from_slice(&rest.0);
        right.extend_from_slice(&rest.1);
    }

    /// Process the buffers from where the last call ended up to `need_end`.
    pub(crate) fn advance_to(&mut self, left: &mut [f64], right: &mut [f64], need_end: usize) {
        let end = need_end.min(left.len()).min(right.len());
        let from = self.processed_until;
        if end <= from {
            return;
        }
        if self.processor.is_active() {
            self.processor.process_in_place(&mut left[from..end], &mut right[from..end]);
        }
        self.processed_until = end;
    }
}

pub fn register_direct_file_stream(
    token: &str,
    file_path: &std::path::Path,
    mime_type: &'static str,
) -> Result<Arc<ProgressiveSession>> {
    cancel_progressive_stream(token);
    let meta = std::fs::metadata(file_path)?;
    let total_bytes = meta.len();
    let session = ProgressiveSession::build(
        token,
        file_path.to_path_buf(),
        mime_type,
        total_bytes,
        Arc::new(AtomicU64::new(total_bytes)),
        Arc::new(AtomicBool::new(true)),
        Arc::new(AtomicBool::new(false)),
        Arc::new(tokio::sync::Notify::new()),
        Vec::new(),
        0,
        &[],
        false,
    );
    insert_progressive_session(token, session.clone());
    Ok(session)
}

/// Register a short self-contained generated stream (e.g. 2-second DSD test tone)
/// backed by a temporary file that is automatically deleted when the session drops.
pub fn register_memory_stream(
    token: &str,
    mime_type: &'static str,
    ext: &str,
    data: &[u8],
) -> Result<Arc<ProgressiveSession>> {
    cancel_progressive_stream(token);
    let cache_dir = std::env::temp_dir().join("rooplayer_progressive");
    let _ = std::fs::create_dir_all(&cache_dir);
    let path = cache_dir.join(format!("test_{}.{}", token, ext));
    std::fs::write(&path, data)?;
    let total_bytes = data.len() as u64;
    let session = ProgressiveSession::build(
        token,
        path,
        mime_type,
        total_bytes,
        Arc::new(AtomicU64::new(total_bytes)),
        Arc::new(AtomicBool::new(true)),
        Arc::new(AtomicBool::new(false)),
        Arc::new(tokio::sync::Notify::new()),
        Vec::new(),
        0,
        &[],
        true,
    );
    insert_progressive_session(token, session.clone());
    Ok(session)
}

fn publish_progressive_chunk(session: &ProgressiveSession, offset: u64, bytes: &[u8]) {
    if let Ok(mut win) = session.ram_window.lock() {
        let rpos = session.reader_pos.load(Ordering::Relaxed);
        win.push_sequential(offset, bytes, rpos);
    }
    session
        .bytes_written
        .store(offset + bytes.len() as u64, Ordering::Release);
    session.notify_all_waiters();
}

fn pace_background_writer(
    session: &ProgressiveSession,
    written_bytes: u64,
    written_secs: f64,
    bg_start: std::time::Instant,
    limit_secs: f64,
    min_reader_lead_bytes: u64,
    ahead_bytes_cap: u64,
    mut while_waiting: impl FnMut(),
) -> bool {
    loop {
        if session.is_cancelled.load(Ordering::Relaxed) {
            return true;
        }
        let reader_active = session.reader_active.load(Ordering::Relaxed);
        let unread_bytes = if reader_active {
            written_bytes.saturating_sub(session.reader_pos.load(Ordering::Relaxed))
        } else {
            0
        };
        // Never starve an active reader (e.g. DLNA/WebView2 burst prefetch or fast seek)
        if reader_active && unread_bytes < min_reader_lead_bytes {
            return false;
        }
        let ahead_secs = written_secs - bg_start.elapsed().as_secs_f64();
        let ahead_bytes_exceeded = reader_active && ahead_secs > 10.0 && unread_bytes > ahead_bytes_cap;
        // A paused player must not get far behind, or it would play old settings for as long
        let far_ahead = reader_active && unread_bytes > 6 * min_reader_lead_bytes;
        if ahead_secs <= limit_secs && !ahead_bytes_exceeded && !far_ahead {
            return false;
        }
        while_waiting();
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

/// Stage-1 Polyphase FIR upsampler for Two-Stage DSD architecture (src_rate -> 352.8 kHz).
/// Eliminates all ultrasonic images between 22.05 kHz and 330.75 kHz by >130 dB before
/// Stage-2 Hermite interpolation + Delta-Sigma modulation, using minimal RAM per batch.
fn upsample_stage1_stereo(
    left: &[f64],
    right: &[f64],
    gf: &roo_dsp::FirFilter,
    ratio: f64,
    start_idx: usize,
    end_idx: usize,
) -> (Vec<f64>, Vec<f64>) {
    roo_dsp::fir_upsample_range_stereo(left, right, gf, ratio, start_idx, end_idx)
}

pub(crate) enum StageResampler {
    Fir(Arc<roo_dsp::FirFilter>),
    SincM(roo_dsp::SincMFftResampler),
}

impl StageResampler {
    pub(crate) fn build(fs_out: f64, src_rate: f64, phase_id: &str) -> Option<Self> {
        if let Some(preset) = roo_dsp::sinc_long_preset_for_phase(phase_id) {
            if let Some(fft_resampler) = roo_dsp::SincMFftResampler::new_with_preset(fs_out, src_rate, preset) {
                return Some(Self::SincM(fft_resampler));
            }
        }
        REGISTRY.build_filter_arc(fs_out, src_rate, phase_id).map(Self::Fir)
    }

    /// Source frames on either side of a position that its output depends on.
    pub(crate) fn reach(&self) -> usize {
        match self {
            Self::Fir(f) => (f.hi.max(-f.lo) as f64 / f.ratio).ceil() as usize + 2,
            Self::SincM(resampler) => resampler.reach(),
        }
    }

    pub(crate) fn upsample_range_stereo(
        &self,
        left: &[f64],
        right: &[f64],
        ratio: f64,
        start_idx: usize,
        end_idx: usize,
    ) -> (Vec<f64>, Vec<f64>) {
        match self {
            Self::Fir(gf) => upsample_stage1_stereo(left, right, gf, ratio, start_idx, end_idx),
            Self::SincM(resampler) => resampler.upsample_range_stereo(left, right, start_idx, end_idx),
        }
    }
}

const POST_UPSAMPLE_CEILING: f64 = 0.98855; // -0.1 dBTP post-upsample true-peak safety guard

/// PCM decimated from a DSD file is never bit-perfect: it still needs headroom and dither.
fn is_dsd_source(opts: &DspStreamOptions) -> bool {
    let path = opts.file_path.to_ascii_lowercase();
    path.ends_with(".dsf") || path.ends_with(".dff")
}

/// Frames to feed the limiter so that its output, once `limit_in_place` has removed the start-up
/// delay, is exactly `start_f..end_f`.
fn limiter_input_range(lim: &roo_dsp::StereoTruePeakLimiter, start_f: usize, end_f: usize) -> (usize, usize) {
    let ahead = lim.latency();
    (if lim.is_fresh() { start_f } else { start_f + ahead }, end_f + ahead)
}

fn limit_in_place(
    lim: &mut roo_dsp::StereoTruePeakLimiter,
    mut l: Vec<f64>,
    mut r: Vec<f64>,
) -> (Vec<f64>, Vec<f64>) {
    let skip = if lim.is_fresh() { lim.latency() } else { 0 };
    lim.process_block(&mut l, &mut r);
    l.drain(..skip.min(l.len()));
    r.drain(..skip.min(r.len()));
    (l, r)
}

#[allow(clippy::too_many_arguments)]
fn render_pcm_range_helper(
    left: &[f64],
    right: &[f64],
    resampler: Option<&StageResampler>,
    target_rate: u32,
    src_rate: u32,
    ratio: f64,
    start_f: usize,
    end_f: usize,
    out_bits: u16,
    dac_bits: u8,
    dither_type: roo_dsp::DitherType,
    ditherer: &mut roo_dsp::StereoPcmDitherer,
    mut post_limiter: Option<&mut roo_dsp::StereoTruePeakLimiter>,
    seams: &Seams,
    base_frames: usize,
    next_resampler: Option<&StageResampler>,
    limiter_fade: Option<LimiterFade>,
    buf: &mut [u8],
) {
    if target_rate != src_rate {
        if let Some(res) = resampler {
            let upsample = |from: usize, to: usize| {
                let (mut l, mut r) = upsample_changing(res, next_resampler, left, right, ratio, from, to, 0);
                seams.add_resampled(&mut l, &mut r, (base_frames + from) as i64);
                (l, r)
            };
            let (up_l, up_r) = match post_limiter.as_deref_mut() {
                Some(lim) => {
                    let (from, to) = limiter_input_range(lim, start_f, end_f);
                    let (l, r) = upsample(from, to);
                    limit_in_place(lim, l, r)
                }
                None => upsample(start_f, end_f),
            };
            ditherer.quantize_pcm_into_le_slice(&up_l, &up_r, out_bits, dac_bits, dither_type, buf);
            return;
        }
    }

    if let Some(lim) = post_limiter.as_deref_mut() {
        let (from, to) = limiter_input_range(lim, start_f, end_f);
        let max_idx = left.len().saturating_sub(1);
        let (tmp_l, tmp_r) = (from..to).map(|i| (left[i.min(max_idx)], right[i.min(max_idx)])).unzip();
        let (mut tmp_l, mut tmp_r) = limit_in_place(lim, tmp_l, tmp_r);
        if let Some(fade) = limiter_fade {
            let n = tmp_l.len();
            for (limited, plain) in [(&mut tmp_l, left), (&mut tmp_r, right)] {
                for (i, s) in limited.iter_mut().enumerate() {
                    let w = fade_in_weight(i + 1, n);
                    let w = if fade == LimiterFade::Out { w } else { 1.0 - w };
                    *s = *s * (1.0 - w) + plain[(start_f + i).min(max_idx)] * w;
                }
            }
        }
        ditherer.quantize_pcm_into_le_slice(&tmp_l, &tmp_r, out_bits, dac_bits, dither_type, buf);
        return;
    }

    if end_f <= left.len() && end_f <= right.len() && start_f < end_f {
        ditherer.quantize_pcm_into_le_slice(
            &left[start_f..end_f],
            &right[start_f..end_f],
            out_bits,
            dac_bits,
            dither_type,
            buf,
        );
        return;
    }

    let len = end_f.saturating_sub(start_f);
    let max_idx = left.len().min(right.len()).saturating_sub(1);
    let mut tmp_l = Vec::with_capacity(len);
    let mut tmp_r = Vec::with_capacity(len);
    for i in start_f..end_f {
        let idx = i.min(max_idx);
        tmp_l.push(left[idx]);
        tmp_r.push(right[idx]);
    }
    ditherer.quantize_pcm_into_le_slice(&tmp_l, &tmp_r, out_bits, dac_bits, dither_type, buf);
}

pub(crate) fn parse_dsp_extra(opts: &DspStreamOptions) -> DspExtraConfig {
    opts.dsp_extra_json
        .as_deref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && *s != "null")
        .and_then(|s| serde_json::from_str::<DspExtraConfig>(s).ok())
        .unwrap_or_default()
}

/// The options without a DAC bit depth that has no effect: DSD has none, the stream may have no more bits
/// than that anyway, and an unprocessed file may already fit.
pub(crate) fn without_idle_dac_bits(opts: &DspStreamOptions) -> Cow<'_, DspStreamOptions> {
    let mut extra = parse_dsp_extra(opts);
    let dac_bits = std::mem::take(&mut extra.dac_bits) as u16;
    if dac_bits == 0 {
        return Cow::Borrowed(opts);
    }
    let plain = DspStreamOptions { dsp_extra_json: serde_json::to_string(&extra).ok(), ..opts.clone() };
    let out_bits = if opts.pcm_bits == Some(32) { 32 } else { 24 };
    let is_dsd = opts.dop == Some(true) || opts.dsd_mode.as_deref().is_some_and(|m| !m.trim().is_empty());
    let file_fits = || {
        !is_dsd_source(opts)
            && !has_active_dsp_or_gain(&plain)
            && roo_decoder::probe_pcm_bits(&opts.file_path)
                .is_some_and(|(rate, bits)| bits <= dac_bits && is_bit_perfect(&plain, rate))
    };
    if dac_bits < 8 || dac_bits >= out_bits || is_dsd || file_fits() {
        Cow::Owned(plain)
    } else {
        Cow::Borrowed(opts)
    }
}

/// A batch that goes from the untouched samples to the limiter, or back.
#[derive(Debug, Clone, Copy, PartialEq)]
enum LimiterFade {
    In,
    Out,
}

/// Raised cosine from 0 to 1 over `len` frames.
pub(crate) fn fade_in_weight(i: usize, len: usize) -> f64 {
    let t = (i as f64 / len.max(1) as f64).min(1.0);
    0.5 * (1.0 - (std::f64::consts::PI * t).cos())
}

/// Resample, and go over to the filter `next` within the range if there is one. The first and last
/// `flat` frames are left to one filter alone, as the neighbouring batches read them too.
#[allow(clippy::too_many_arguments)]
fn upsample_changing(
    current: &StageResampler,
    next: Option<&StageResampler>,
    left: &[f64],
    right: &[f64],
    ratio: f64,
    from: usize,
    to: usize,
    flat: usize,
) -> (Vec<f64>, Vec<f64>) {
    let (mut l, mut r) = current.upsample_range_stereo(left, right, ratio, from, to);
    if let Some(next) = next {
        let (new_l, new_r) = next.upsample_range_stereo(left, right, ratio, from, to);
        let len = l.len().saturating_sub(2 * flat);
        for (old, new) in [(&mut l, new_l), (&mut r, new_r)] {
            for (i, (a, b)) in old.iter_mut().zip(new).enumerate().skip(flat) {
                let w = fade_in_weight(i + 1 - flat, len);
                *a = *a * (1.0 - w) + b * w;
            }
        }
    }
    (l, r)
}

fn resolve_pcm_dither(opts: &DspStreamOptions, out_bits: u16, is_bit_perfect: bool) -> DitherType {
    if is_bit_perfect {
        DitherType::None
    } else {
        opts.dither
            .as_deref()
            .and_then(DitherType::from_str_opt)
            .unwrap_or(if out_bits == 32 {
                DitherType::Shibata
            } else {
                DitherType::Tpdf
            })
    }
}

pub(crate) fn has_active_dsp_or_gain(opts: &DspStreamOptions) -> bool {
    let has_peq = opts
        .peq_json
        .as_deref()
        .map(|s| {
            let t = s.trim();
            !t.is_empty()
                && t != "null"
                && serde_json::from_str::<PeqConfig>(t)
                    .map(|c| c.enabled && !c.bands.is_empty())
                    .unwrap_or(false)
        })
        .unwrap_or(false);
    let has_conv = opts
        .conv_json
        .as_deref()
        .map(|s| {
            let t = s.trim();
            !t.is_empty()
                && t != "null"
                && serde_json::from_str::<ConvConfig>(t)
                    .map(|c| {
                        c.enabled
                            && c.ir_path
                                .as_deref()
                                .map(|p| !p.trim().is_empty())
                                .unwrap_or(false)
                    })
                    .unwrap_or(false)
        })
        .unwrap_or(false);
    let has_gain = opts
        .gain_db
        .map(|g| g.is_finite() && g.abs() >= 1e-4)
        .unwrap_or(false);
    let has_extra = parse_dsp_extra(opts).is_active();
    has_peq || has_conv || has_gain || has_extra
}

#[allow(clippy::too_many_arguments)]
fn run_dsd_upsample_stage2_batch(
    modulator: &mut DsdModulator,
    src_l: &[f64],
    src_r: &[f64],
    s1_gf: Option<&StageResampler>,
    next_s1_gf: Option<&StageResampler>,
    stage1_ratio: f64,
    stage2_ratio: usize,
    dsd_multiplier: u32,
    inv_ratio: f64,
    start_bit: usize,
    blocks_to_run: usize,
    seams: &Seams,
    base_bits: usize,
    out_slice: &mut [u8],
) {
    const SAMPLES_PER_BLOCK: usize = 32768;
    if let Some(gf) = s1_gf {
        let num_bits = blocks_to_run * SAMPLES_PER_BLOCK;
        let start_s1 = start_bit / stage2_ratio;
        let num_s1 = num_bits / stage2_ratio;
        let pad_start = start_s1.saturating_sub(32);
        let pad_end = start_s1 + num_s1 + 34;

        let (mut s1_l, mut s1_r) = upsample_changing(gf, next_s1_gf, src_l, src_r, stage1_ratio, pad_start, pad_end, 80);
        let mut position = (base_bits / stage2_ratio + pad_start) as i64;
        if position == 0 && seams.continues_resampling() {
            // The end of the previous track takes the place of silence.
            for ch in [&mut s1_l, &mut s1_r] {
                ch.splice(..0, [0.0; DSD_LEAD_FRAMES]);
            }
            position = -(DSD_LEAD_FRAMES as i64);
        }
        let lead_pad = ((base_bits / stage2_ratio + start_s1) as i64 - position) as usize;
        seams.add_resampled(&mut s1_l, &mut s1_r, position);
        let hb_stages: u32 = if dsd_multiplier >= 256 { 2 } else { 1 };
        let hb_factor = 1usize << hb_stages;
        let stage2_ratio_eff = (stage2_ratio / hb_factor).max(1);
        let stage2_inv_ratio_eff = 1.0 / stage2_ratio_eff as f64;

        let (h1_l, h1_r) = roo_dsp::upsample_halfband_2x_stereo(&s1_l, &s1_r, 47);
        let (final_l, final_r) = if hb_stages == 2 {
            roo_dsp::upsample_halfband_2x_stereo(&h1_l, &h1_r, 23)
        } else {
            (h1_l, h1_r)
        };

        modulator.run_blocks(
            &final_l,
            &final_r,
            final_l.len(),
            lead_pad * hb_factor * stage2_ratio_eff,
            blocks_to_run,
            stage2_inv_ratio_eff,
            out_slice,
        );
    } else {
        modulator.run_blocks(
            src_l,
            src_r,
            src_l.len(),
            start_bit,
            blocks_to_run,
            inv_ratio,
            out_slice,
        );
    }
}

/// WAV size fields are 32-bit; streams past 4 GiB carry the "unknown length" value instead of wrapping.
pub(crate) fn wav_size_field(bytes: u64) -> u32 {
    bytes.min(u32::MAX as u64) as u32
}

fn build_dop_wav_header(carrier_rate: u32, num_frames: usize) -> Vec<u8> {
    let pcm_data_size = num_frames as u64 * 6;
    let mut header = Vec::with_capacity(44);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&wav_size_field(36 + pcm_data_size).to_le_bytes());
    header.extend_from_slice(b"WAVE");
    header.extend_from_slice(b"fmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes());
    header.extend_from_slice(&2u16.to_le_bytes());
    header.extend_from_slice(&carrier_rate.to_le_bytes());
    header.extend_from_slice(&(carrier_rate * 6).to_le_bytes());
    header.extend_from_slice(&6u16.to_le_bytes());
    header.extend_from_slice(&24u16.to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&wav_size_field(pcm_data_size).to_le_bytes());
    header
}

fn pack_dsd_blocks_to_dop_pcm(
    block_data: &[u8],
    num_blocks: usize,
    start_frame_idx: usize,
    max_frames: usize,
    out: &mut Vec<u8>,
) -> usize {
    let mut written = 0usize;
    for b in 0..num_blocks {
        if written >= max_frames {
            break;
        }
        let left_off = b * 8192;
        let right_off = left_off + 4096;
        if right_off + 4096 > block_data.len() {
            break;
        }
        let remaining = max_frames - written;
        written += pack_dsd_pair_to_dop_frames(
            &block_data[left_off..left_off + 4096],
            &block_data[right_off..right_off + 4096],
            true,
            start_frame_idx + written,
            remaining,
            out,
        );
    }
    written
}

static LAST_CACHE_CLEANUP_SECS: AtomicU64 = AtomicU64::new(0);

/// Decoded audio kept for the next seek. Stored as `f32` when that is lossless, which it is for
/// lossy codecs and up to 24-bit PCM.
enum CachedPcm {
    F32(Vec<f32>, Vec<f32>),
    F64(Vec<f64>, Vec<f64>),
}

impl CachedPcm {
    /// About 20 minutes at 44.1 kHz.
    const MAX_BYTES: usize = 432 << 20;

    fn new(left: &[f64], right: &[f64]) -> Option<Self> {
        let samples = left.len() + right.len();
        if samples * 4 > Self::MAX_BYTES {
            return None;
        }
        let fits = |ch: &[f64]| ch.iter().all(|&x| x as f32 as f64 == x);
        if fits(left) && fits(right) {
            let pack = |ch: &[f64]| ch.iter().map(|&x| x as f32).collect();
            return Some(Self::F32(pack(left), pack(right)));
        }
        (samples * 8 <= Self::MAX_BYTES).then(|| Self::F64(left.to_vec(), right.to_vec()))
    }

    fn len(&self) -> usize {
        match self {
            Self::F32(l, _) => l.len(),
            Self::F64(l, _) => l.len(),
        }
    }

    fn range(&self, range: std::ops::Range<usize>) -> (Vec<f64>, Vec<f64>) {
        let widen = |ch: &[f32]| ch.iter().map(|&x| x as f64).collect();
        match self {
            Self::F32(l, r) => (widen(&l[range.clone()]), widen(&r[range])),
            Self::F64(l, r) => (l[range.clone()].to_vec(), r[range].to_vec()),
        }
    }
}

struct DecodedPcmCacheEntry {
    file_path: String,
    file_len: u64,
    mtime_ms: u128,
    sample_rate: u32,
    pcm: CachedPcm,
}

static DECODED_PCM_CACHE: LazyLock<Mutex<Option<DecodedPcmCacheEntry>>> =
    LazyLock::new(|| Mutex::new(None));

pub(crate) fn read_pcm_samples_cached(path: &str, start_sec: f64, max_duration_sec: f64) -> Result<(u32, Vec<f64>, Vec<f64>)> {
    let meta = std::fs::metadata(path).ok();
    let (file_len, mtime_ms) = meta
        .as_ref()
        .map(|m| {
            let mt = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis())
                .unwrap_or(0);
            (m.len(), mt)
        })
        .unwrap_or((0, 0));

    if file_len > 0 {
        if let Ok(guard) = DECODED_PCM_CACHE.lock() {
            if let Some(ref entry) = *guard {
                if entry.file_path == path && entry.file_len == file_len && entry.mtime_ms == mtime_ms {
                    let sr = entry.sample_rate;
                    let start_frame = ((start_sec.max(0.0)) * sr as f64).round() as usize;
                    let max_frames = ((max_duration_sec.max(0.0)) * sr as f64).round() as usize;
                    if start_frame < entry.pcm.len() {
                        let end_frame = (start_frame.saturating_add(max_frames)).min(entry.pcm.len());
                        let (left, right) = entry.pcm.range(start_frame..end_frame);
                        return Ok((sr, left, right));
                    }
                }
            }
        }
    }

    let (sr, left, right) = read_pcm_samples(path, start_sec, max_duration_sec)?;
    // Cache full-track decodes (start_sec == 0)
    if start_sec <= 0.01 && file_len > 0 {
        if let Some(pcm) = CachedPcm::new(&left, &right) {
            if let Ok(mut guard) = DECODED_PCM_CACHE.lock() {
                *guard = Some(DecodedPcmCacheEntry {
                    file_path: path.to_string(),
                    file_len,
                    mtime_ms,
                    sample_rate: sr,
                    pcm,
                });
            }
        }
    }
    Ok((sr, left, right))
}

/// Supplies audio that is decoded and processed in windows by a worker thread, while the writer
/// keeps only a sliding section of the track in RAM.
pub(crate) struct LongTrackFeeder {
    /// Length of the whole source in frames, including lead-in silence.
    total_frames: usize,
    /// Frames already dropped from the front of the source buffers.
    pub(crate) base: usize,
    src_rate: usize,
    worker: Option<LongTrackWorker>,
    rx: Option<std::sync::mpsc::Receiver<(Vec<f64>, Vec<f64>)>>,
}

struct LongTrackWorker {
    opts: DspStreamOptions,
    tail: LongTail,
    skip_peq: bool,
    headroom_gain: Option<f64>,
    vu_id: u64,
}

impl LongTrackFeeder {
    const WINDOW_SECS: usize = 60;
    /// Start decoding the next section this long before it is needed.
    const PREFETCH_SECS: usize = 600;
    /// Played audio kept as history for long resampling filters.
    const HISTORY_SECS: usize = 10;
    /// Look-ahead of the longest resampling filter plus its FFT block.
    const LOOKAHEAD_FRAMES: usize = 262_144;

    fn new(
        opts: &DspStreamOptions,
        src_rate: u32,
        tail: LongTail,
        in_ram_frames: usize,
        skip_peq: bool,
        headroom_gain: Option<f64>,
        vu_id: u64,
    ) -> Self {
        Self {
            total_frames: in_ram_frames + tail.frames,
            base: 0,
            src_rate: src_rate as usize,
            worker: Some(LongTrackWorker { opts: opts.clone(), tail, skip_peq, headroom_gain, vu_id }),
            rx: None,
        }
    }

    /// Feed from windows that are already being produced.
    fn streaming(total_frames: usize, src_rate: u32, rx: std::sync::mpsc::Receiver<(Vec<f64>, Vec<f64>)>) -> Self {
        Self::going_on(total_frames, 0, src_rate, rx)
    }

    /// The same for buffers whose first `base` frames have been dropped already.
    pub(crate) fn going_on(
        total_frames: usize,
        base: usize,
        src_rate: u32,
        rx: std::sync::mpsc::Receiver<(Vec<f64>, Vec<f64>)>,
    ) -> Self {
        Self { total_frames, base, src_rate: src_rate as usize, worker: None, rx: Some(rx) }
    }

    /// Make sure the buffers cover the source up to `need_end` plus filter look-ahead. `done` is the
    /// first source frame that still has to be rendered. Returns `false` when cancelled.
    pub(crate) fn ensure(
        &mut self,
        left: &mut Vec<f64>,
        right: &mut Vec<f64>,
        analog: &mut AnalogCursor,
        done: usize,
        need_end: usize,
        cancelled: &Arc<AtomicBool>,
    ) -> bool {
        if self.worker.is_some() && done + Self::PREFETCH_SECS * self.src_rate >= self.base + left.len() {
            self.rx = self.worker.take().map(|w| w.spawn(self.src_rate as u32, Arc::clone(cancelled)));
        }
        let want = (need_end + Self::LOOKAHEAD_FRAMES).min(self.total_frames);
        while self.base + left.len() < want {
            let (l, r) = loop {
                use std::sync::mpsc::RecvTimeoutError;
                let Some(rx) = self.rx.as_ref() else {
                    break Default::default();
                };
                match rx.recv_timeout(std::time::Duration::from_millis(100)) {
                    Ok(section) => break section,
                    Err(RecvTimeoutError::Timeout) if cancelled.load(Ordering::Relaxed) => return false,
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => self.rx = None,
                }
            };

            // Whole seconds are a whole number of samples at every rate involved.
            let played = (done - self.base).saturating_sub(Self::HISTORY_SECS * self.src_rate);
            let trim = played / self.src_rate * self.src_rate;
            if trim > 0 {
                left.drain(..trim);
                right.drain(..trim);
                let spare = left.len() + 2 * l.len();
                left.shrink_to(spare);
                right.shrink_to(spare);
                analog.processed_until = analog.processed_until.saturating_sub(trim);
                self.base += trim;
            }

            let room = self.total_frames - self.base - left.len();
            if l.is_empty() {
                // The file ended earlier than its headers announced: finish with silence.
                let pad = room.min(self.src_rate * Self::WINDOW_SECS);
                left.resize(left.len() + pad, 0.0);
                right.resize(right.len() + pad, 0.0);
            } else {
                let n = l.len().min(room);
                left.extend_from_slice(&l[..n]);
                right.extend_from_slice(&r[..n]);
            }
        }
        true
    }
}

impl LongTrackWorker {
    fn spawn(self, src_rate: u32, cancelled: Arc<AtomicBool>) -> std::sync::mpsc::Receiver<(Vec<f64>, Vec<f64>)> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            roo_dsp::set_macos_dsp_thread_qos();
            let Self { opts, tail, skip_peq, headroom_gain, vu_id } = self;
            // Surrounding audio for filter settling: IRs may be up to 30 s long.
            let (pre_secs, post_secs) = if has_active_dsp_or_gain(&opts) { (45, 32) } else { (0, 0) };
            let headroom_target = headroom_gain.and_then(|_| true_peak_headroom_target(&opts, src_rate));
            let mut gain = headroom_gain.unwrap_or(1.0);
            let mut offset = tail.join_frame;
            let result = tail.stream_windows(
                &opts.file_path,
                LongTrackFeeder::WINDOW_SECS,
                pre_secs,
                post_secs,
                &cancelled,
                |raw_l, raw_r, pre, n| {
                    let (mut l, mut r) = (raw_l.to_vec(), raw_r.to_vec());
                    apply_declipper_if_enabled(&opts, &mut l, &mut r);
                    apply_gain_db_stereo(&mut l, &mut r, total_gain_db(&opts));
                    roo_dsp::vu_meter::extend_timeline_from_stereo(
                        &l[pre..pre + n],
                        &r[pre..pre + n],
                        src_rate,
                        vu_id,
                        offset as f64 / src_rate as f64,
                    );
                    apply_pre_upsample_dsp(&opts, src_rate, &mut l, &mut r, false, skip_peq, false);
                    let mut l = l[pre..pre + n].to_vec();
                    let mut r = r[pre..pre + n].to_vec();
                    if let Some(target) = headroom_target {
                        // Keep the level of the preceding part; only ever ease it down for a higher peak.
                        let tp = roo_dsp::estimate_stereo_true_peak_8x(&l, &r);
                        let next = if tp.is_finite() && tp * gain > target { target / tp } else { gain };
                        let step = (next - gain) / src_rate as f64;
                        for (i, (a, b)) in l.iter_mut().zip(r.iter_mut()).enumerate() {
                            let g = if i < src_rate as usize { gain + step * i as f64 } else { next };
                            *a *= g;
                            *b *= g;
                        }
                        gain = next;
                    }
                    offset += n;
                    tx.send((l, r)).is_ok()
                },
            );
            if let Err(e) = result {
                tracing::warn!("[LongTrack] Failed to decode the rest of '{}': {}", opts.file_path, e);
            }
        });
        rx
    }
}

/// The equalizer, if it runs inside the analog character: native PCM only.
pub(crate) fn analog_peq(opts: &DspStreamOptions, src_rate: u32) -> Option<(f64, Vec<PeqBand>)> {
    let extra = parse_dsp_extra(opts);
    let is_dsd = opts.dsd_mode.as_ref().is_some_and(|s| !s.trim().is_empty());
    let is_upsampling = opts.target_rate != 0 && opts.target_rate != src_rate;
    let active = roo_dsp::AnalogMode::from_str_lossy(&extra.analog_mode).is_active() && extra.analog_amount > 1e-4;
    opts.peq_json
        .as_deref()
        .filter(|s| !is_dsd && !is_upsampling && active && !s.trim().is_empty() && *s != "null")
        .and_then(|s| serde_json::from_str::<PeqConfig>(s).ok())
        .filter(|c| c.enabled && !c.linear_phase && !c.bands.is_empty())
        .map(|c| (c.pre_gain_db, c.bands))
}

/// All effects ahead of the resampler for a track that was read into RAM, after `lead_in` frames of
/// silence. `after_gain` gets the audio ahead of the filters. Returns the headroom, if it was needed.
pub(crate) fn process_whole(
    opts: &DspStreamOptions,
    src_rate: u32,
    lead_in: usize,
    peq_in_analog: bool,
    left: &mut Vec<f64>,
    right: &mut Vec<f64>,
    after_gain: impl FnOnce(&[f64], &[f64]),
) -> Option<f64> {
    // E1: Run the declipper on untouched raw PCM before ReplayGain/gain scaling or padding
    apply_declipper_if_enabled(opts, left, right);
    apply_gain_db_stereo(left, right, total_gain_db(opts));
    after_gain(left, right);
    if lead_in > 0 {
        for ch in [&mut *left, &mut *right] {
            ch.splice(..0, std::iter::repeat(0.0).take(lead_in));
        }
    }
    apply_pre_upsample_dsp(opts, src_rate, left, right, false, peq_in_analog, false);
    (!peq_in_analog).then(|| apply_true_peak_headroom(opts, src_rate, left, right))
}

pub fn start_progressive_stream(opts: &DspStreamOptions, token: &str) -> Result<Arc<ProgressiveSession>> {
    start_progressive_stream_after(opts, token, None)
}

/// `previous` is the stream that this one will follow without a gap. Convolution then continues
/// across the join.
pub fn start_progressive_stream_after(
    opts: &DspStreamOptions,
    token: &str,
    previous: Option<&str>,
) -> Result<Arc<ProgressiveSession>> {
    let opts = &*without_idle_dac_bits(opts);
    cancel_progressive_stream(token);

    let cache_dir = std::env::temp_dir().join("rooplayer_dsp_cache");
    let _ = std::fs::create_dir_all(&cache_dir);

    // Clean up older cache files (> 1 hour) asynchronously at most once every 5 minutes
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let prev = LAST_CACHE_CLEANUP_SECS.load(Ordering::Relaxed);
    if now_secs.saturating_sub(prev) >= 300
        && LAST_CACHE_CLEANUP_SECS
            .compare_exchange(prev, now_secs, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        let cleanup_dir = cache_dir.clone();
        let _ = std::thread::Builder::new()
            .name("roo-cache-cleanup".to_string())
            .spawn(move || {
                if let Ok(entries) = std::fs::read_dir(&cleanup_dir) {
                    for entry in entries.flatten() {
                        if let Ok(meta) = entry.metadata() {
                            if let Ok(elapsed) = meta.modified().and_then(|m| {
                                m.elapsed().map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
                            }) {
                                if elapsed.as_secs() > 3600 {
                                    let _ = std::fs::remove_file(entry.path());
                                }
                            }
                        }
                    }
                }
            });
    }

    // Fast path: Bit-exact Native DSD64 (.dsf) -> DoP v1.1 (176.4 kHz / 24-bit WAV) without PCM decimation
    if opts.dop == Some(true)
        && opts.file_path.to_lowercase().ends_with(".dsf")
        && !has_active_dsp_or_gain(opts)
    {
        if let Ok(dop_wav) = build_native_dsf_dop64_wav(&opts.file_path, opts.start_sec) {
            let total_bytes = dop_wav.len() as u64;
            let temp_file_path = cache_dir.join(format!(
                "stream_dop_{}_{}.wav",
                token,
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()
            ));
            std::fs::write(&temp_file_path, &dop_wav)?;
            let dop_hdr = dop_wav[..44.min(dop_wav.len())].to_vec();
            let dop_body = if dop_wav.len() > 44 { &dop_wav[44..] } else { &[] };
            let session = ProgressiveSession::build(
                token,
                temp_file_path,
                "audio/wav",
                total_bytes,
                Arc::new(AtomicU64::new(total_bytes)),
                Arc::new(AtomicBool::new(true)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(tokio::sync::Notify::new()),
                dop_hdr,
                44,
                dop_body,
                true,
            );
            insert_progressive_session(token, session.clone());
            return Ok(session);
        }
    }

    // 1. Formats of known length are decoded while they play. Others are read into RAM first (reusing
    // the cached decode on same-track seek / live DSP change).
    let source = PcmSource::open(&opts.file_path).filter(|s| s.frames_from(opts.start_sec) > 0);
    let (src_rate, mut left, mut right) = match &source {
        Some(s) => (s.sample_rate, Vec::new(), Vec::new()),
        None => read_pcm_samples_cached(&opts.file_path, opts.start_sec, MAX_IN_RAM_SECS)?,
    };
    if source.is_none() && left.is_empty() {
        bail!("No audio samples read from file: {}", opts.file_path);
    }

    let is_dsd = opts.dsd_mode.as_ref().map(|s| !s.trim().is_empty()).unwrap_or(false);
    let use_dop = opts.dop.unwrap_or(false);
    let dsd_multiplier: u32 = if !is_dsd {
        0
    } else if use_dop {
        64 // DSD64 DoP v1.1 (176.4 kHz / 24-bit WAV carrier)
    } else {
        match opts.dsd_mode.as_ref().unwrap().to_lowercase().as_str() {
            "dsd128" => 128,
            "dsd256" => 256,
            "dsd512" => 512,
            _ => 64,
        }
    };

    // 2. Resync lead-in silence padding for DLNA streaming from start (start_sec == 0),
    // omitted for True Gapless seamless next-track transitions so musical flow is sample-accurate.
    let previous = continued_stream(previous, opts, src_rate);
    let lead_in_sec = compute_progressive_lead_in_sec(
        opts.start_sec,
        opts.gapless.unwrap_or(false) || previous.is_some(),
        is_dsd,
        dsd_multiplier,
    );
    let lead_in_frames = (lead_in_sec * src_rate as f64).round() as usize;
    // 3-4. Apply PEQ and Convolution (IR).
    // Analog Character is applied incrementally per batch via AnalogCursor.
    //
    // Native-PCM Analog Exclusive Path ONLY (never touches PCM->DSD or PCM->PCM upsampling!):
    // When Analog Character is active at native PCM rate and PEQ is minimum-phase, execute
    // Analog Source -> 4x Cramp-Free PEQ inside the same 4x oversampled domain with single
    // post-stage true-peak safety (eliminating double headroom attenuation and PEQ->saturation coupling).
    let analog_4x_peq = analog_peq(opts, src_rate);

    let peq_in_analog = analog_4x_peq.is_some();
    let headroom_target = if peq_in_analog { None } else { true_peak_headroom_target(opts, src_rate) };
    // The level is fixed before the first sample plays; without a measurement the track is read into RAM.
    let source = source.and_then(|src| match headroom_target {
        None => Some((src, 1.0)),
        Some(target) => whole_track_true_peak(&src, opts, false, &AtomicBool::new(false)).map(|tp| (src, headroom_scale(target, tp))),
    });
    let mut raw_ends = None;
    let level;
    let vu_id = Arc::new(AtomicU64::new(0));
    let mut can_change = true;
    let mut feeder = if let Some((src, gain)) = source {
        level = gain;
        let total_frames = lead_in_frames + src.frames_from(opts.start_sec);
        let (first, rx) = spawn_windows(src, opts, lead_in_frames, 0, peq_in_analog, gain, vu_id.clone())?;
        (left, right) = first;
        Some(LongTrackFeeder::streaming(total_frames, src_rate, rx))
    } else {
        if left.is_empty() {
            (_, left, right) = read_pcm_samples_cached(&opts.file_path, opts.start_sec, MAX_IN_RAM_SECS)?;
        }
        let long_tail = LongTail::detect(&opts.file_path, opts.start_sec, src_rate, &left, &right);
        raw_ends = RawEnds::keep(opts, src_rate, &left, &right, long_tail.is_none());
        let headroom_gain =
            process_whole(opts, src_rate, lead_in_frames, peq_in_analog, &mut left, &mut right, |l, r| {
                let id = roo_dsp::vu_meter::set_timeline_from_stereo(&opts.file_path, l, r, src_rate, opts.start_sec);
                vu_id.store(id, Ordering::Relaxed);
            });
        level = headroom_gain.unwrap_or(1.0);
        can_change = long_tail.is_none();
        long_tail.map(|tail| {
            left.truncate(lead_in_frames + tail.join_frame);
            right.truncate(lead_in_frames + tail.join_frame);
            let vu_id = vu_id.load(Ordering::Relaxed);
            LongTrackFeeder::new(opts, src_rate, tail, left.len(), peq_in_analog, headroom_gain, vu_id)
        })
    };
    let total_src_frames = feeder.as_ref().map_or(left.len(), |f| f.total_frames);
    let facts = StreamFacts {
        opts: opts.clone(),
        src_rate,
        lead_in: lead_in_frames,
        total_frames: total_src_frames,
        vu_id,
    };
    let mut seams = Seams::new(opts, src_rate, total_src_frames, level, raw_ends, previous.as_deref(), token);

    let mut live_analog = AnalogCursor::new(src_rate, &parse_dsp_extra(opts), analog_4x_peq);

    if is_dsd {
        let use_dsd_48k = opts.dsd_48k.unwrap_or(false) && !use_dop && (src_rate % 48_000 == 0);
        let dsd_base: u32 = if use_dsd_48k { 48_000 } else { 44_100 };
        let dsd_rate: u32 = dsd_base * dsd_multiplier;
        let ratio = dsd_rate as f64 / src_rate as f64;
        let inv_ratio = 1.0 / ratio;

        // Players take 32 bits at a time and would fill up an incomplete group, a tick before the next track
        let total_dsd_samples = (total_src_frames as f64 * ratio).floor() as usize / 32 * 32;
        let samples_per_block = 32768usize;
        let num_blocks = (total_dsd_samples + samples_per_block - 1) / samples_per_block;
        let total_dop_frames = (total_dsd_samples + 15) / 16;
        let use_dff = !use_dop && wants_dsd_dff(opts);

        let (header, header_len, total_file_bytes, temp_file_path, mime_type): (Vec<u8>, u64, u64, PathBuf, &'static str) = if use_dop {
            let carrier_rate = dsd_rate / 16; // 176400 Hz
            let hdr = build_dop_wav_header(carrier_rate, total_dop_frames);
            let total_bytes = 44 + (total_dop_frames as u64) * 6;
            let path = cache_dir.join(format!(
                "stream_dop_{}_{}.wav",
                token,
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()
            ));
            (hdr, 44, total_bytes, path, "audio/wav")
        } else if use_dff {
            let data_bytes = (num_blocks * 8192) as u64;
            let hdr = build_dff_header(dsd_rate, data_bytes);
            let hdr_len = hdr.len() as u64;
            let total_bytes = hdr_len + data_bytes;
            let path = cache_dir.join(format!(
                "stream_{}_{}.dff",
                token,
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()
            ));
            (hdr, hdr_len, total_bytes, path, "audio/x-dff")
        } else {
            let total_bytes = 92 + (num_blocks * 8192) as u64;
            // Without the padding of the last block, which would be a pause before a following track
            let samples = total_dsd_samples.next_multiple_of(8) as u64;
            let hdr = build_dsf_header(total_bytes, dsd_rate, samples, 4096);
            let path = cache_dir.join(format!(
                "stream_{}_{}.dsf",
                token,
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()
            ));
            (hdr, 92, total_bytes, path, "audio/x-dsf")
        };

        {
            use std::io::{Seek, SeekFrom, Write};
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .open(&temp_file_path)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&header)?;
            file.flush()?;
        }

        // Two-stage audiophile DSD upsampling:
        // Stage 1: Polyphase FIR anti-imaging filter (176.4 kHz for DSD64, 352.8 kHz for DSD128/256/512)
        // Stage 2: Forward-difference 64-bit Hermite + parallel L/R AVX2+FMA CLANS modulator.
        let stage1_rate = resampled_rate(opts, src_rate);
        let use_stage1 = src_rate != stage1_rate;
        let stage1_gf = if use_stage1 {
            StageResampler::build(stage1_rate as f64, src_rate as f64, &opts.filter_phase)
        } else {
            None
        };
        let stage1_ratio = stage1_rate as f64 / src_rate as f64;
        let stage2_ratio: usize = (dsd_rate / stage1_rate) as usize; // exact integer: 8, 16, 32, or 64

        let mut modulator = DsdModulator::new(opts.dsd_order, &opts.filter_phase, DitherType::Gauss, None);
        modulator.set_dsd_rate(dsd_rate);

        // Render only the first 0.6s synchronously, on a cold start as on a seek or DSP switch: heavy
        // modulators at DSD512 take most of a second per second of audio, and the background worker
        // renders ahead from here while the renderer fills its buffer.
        let initial_dsd_secs = 0.6;
        let target_initial_blocks = ((initial_dsd_secs * dsd_rate as f64) / samples_per_block as f64).ceil() as usize;
        let initial_blocks = num_blocks.min(target_initial_blocks.max(16));
        let mut initial_data = vec![0u8; initial_blocks * 8192];
        let mut initial_dop_frames = 0usize;
        let mut initial_payload_ram = Vec::new();
        let src_margin = 4096usize;
        let initial_bytes_written: u64 = if initial_blocks > 0 {
            let init_src_end = (((initial_blocks * samples_per_block) as f64) * inv_ratio).ceil() as usize + src_margin;
            if let Some(f) = feeder.as_mut() {
                f.ensure(&mut left, &mut right, &mut live_analog, 0, init_src_end, &Arc::new(AtomicBool::new(false)));
            }
            seams.apply(None, &mut left, &mut right, 0, (0, 0), init_src_end);
            live_analog.advance_to(&mut left, &mut right, init_src_end);
            run_dsd_upsample_stage2_batch(
                &mut modulator,
                &left,
                &right,
                stage1_gf.as_ref(),
                None,
                stage1_ratio,
                stage2_ratio,
                dsd_multiplier,
                inv_ratio,
                0,
                initial_blocks,
                &seams,
                0,
                &mut initial_data,
            );
            use std::io::{Seek, SeekFrom, Write};
            let mut file = std::fs::OpenOptions::new().read(true).write(true).open(&temp_file_path)?;
            file.seek(SeekFrom::Start(header_len))?;
            if use_dop {
                let mut dop_buf = Vec::with_capacity(initial_blocks * 2048 * 6);
                initial_dop_frames = pack_dsd_blocks_to_dop_pcm(
                    &initial_data,
                    initial_blocks,
                    0,
                    total_dop_frames,
                    &mut dop_buf,
                );
                file.write_all(&dop_buf)?;
                let written = header_len + (initial_dop_frames as u64) * 6;
                initial_payload_ram = dop_buf;
                written
            } else if use_dff {
                let dff_init = dsf_blocks_to_dff(&initial_data);
                file.write_all(&dff_init)?;
                let written = header_len + dff_init.len() as u64;
                initial_payload_ram = dff_init;
                written
            } else {
                file.write_all(&initial_data)?;
                initial_payload_ram = initial_data;
                header_len + (initial_blocks * 8192) as u64
            }
        } else {
            header_len
        };

        let bytes_written = Arc::new(AtomicU64::new(initial_bytes_written));
        let is_completed = Arc::new(AtomicBool::new(initial_blocks >= num_blocks));
        let is_cancelled = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(tokio::sync::Notify::new());

        let session = ProgressiveSession::build(
            token,
            temp_file_path.clone(),
            mime_type,
            total_file_bytes,
            bytes_written,
            is_completed,
            is_cancelled,
            notify,
            header,
            header_len,
            &initial_payload_ram,
            true,
        );

        seams.publish(&session);
        insert_progressive_session(token, session.clone());

        if initial_blocks < num_blocks {
            let bg_session = session.clone();
            let bg_file_path = temp_file_path.clone();
            let mut source = Source { left, right, feeder, analog: live_analog, seams };
            let mut changer = Changer::new(session.clone(), facts, can_change);
            let mut stage1_gf = stage1_gf;
            let mut next_stage1_gf: Option<StageResampler> = None;
            let mut modulator = modulator;

            std::thread::spawn(move || {
                roo_dsp::set_macos_dsp_thread_qos();
                use std::io::{Seek, SeekFrom, Write};
                let Ok(mut file) = std::fs::OpenOptions::new().read(true).write(true).open(&bg_file_path) else {
                    return;
                };
                if file.seek(SeekFrom::Start(initial_bytes_written)).is_err() {
                    return;
                }

                // Scale batch size with DSD multiplier (~0.37s per batch) to minimize OS thread-spawn overhead
                let batch_blocks = ((dsd_multiplier as usize) / 2).max(32);
                let mut curr_block = initial_blocks;
                let mut frames_written = initial_dop_frames;
                let mut batch_buf = vec![0u8; batch_blocks * 8192];
                let mut dop_buf = if use_dop {
                    Vec::with_capacity(batch_blocks * 2048 * 6)
                } else {
                    Vec::new()
                };
                let bg_start = std::time::Instant::now();

                while curr_block < num_blocks {
                    if bg_session.is_cancelled.load(Ordering::Relaxed) {
                        return;
                    }
                    let blocks_to_run = (num_blocks - curr_block).min(batch_blocks);
                    let slice = &mut batch_buf[..blocks_to_run * 8192];
                    let need_src_end = ((((curr_block + blocks_to_run) * samples_per_block) as f64) * inv_ratio).ceil() as usize + src_margin;
                    let done_src = (((curr_block * samples_per_block) as f64) * inv_ratio) as usize;
                    if !source.advance(&bg_session, (done_src, curr_block * samples_per_block / stage2_ratio), need_src_end) {
                        return;
                    }
                    let base_bits = (source.base() as u64 / src_rate as u64 * dsd_rate as u64) as usize;
                    run_dsd_upsample_stage2_batch(
                        &mut modulator,
                        &source.left,
                        &source.right,
                        stage1_gf.as_ref(),
                        next_stage1_gf.as_ref(),
                        stage1_ratio,
                        stage2_ratio,
                        dsd_multiplier,
                        inv_ratio,
                        curr_block * samples_per_block - base_bits,
                        blocks_to_run,
                        &source.seams,
                        base_bits,
                        slice,
                    );
                    if next_stage1_gf.is_some() {
                        stage1_gf = next_stage1_gf.take();
                    }
                    let written_total = if use_dop {
                        let chunk_offset = header_len + (frames_written as u64) * 6;
                        dop_buf.clear();
                        let remaining = total_dop_frames.saturating_sub(frames_written);
                        let added = pack_dsd_blocks_to_dop_pcm(
                            slice,
                            blocks_to_run,
                            frames_written,
                            remaining,
                            &mut dop_buf,
                        );
                        if !dop_buf.is_empty() && file.write_all(&dop_buf).is_err() {
                            return;
                        }
                        frames_written += added;
                        curr_block += blocks_to_run;
                        publish_progressive_chunk(&bg_session, chunk_offset, &dop_buf);
                        header_len + (frames_written as u64) * 6
                    } else if use_dff {
                        let chunk_offset = header_len + (curr_block * 8192) as u64;
                        let dff_chunk = dsf_blocks_to_dff(slice);
                        if file.write_all(&dff_chunk).is_err() {
                            return;
                        }
                        curr_block += blocks_to_run;
                        publish_progressive_chunk(&bg_session, chunk_offset, &dff_chunk);
                        header_len + (curr_block * 8192) as u64
                    } else {
                        let chunk_offset = header_len + (curr_block * 8192) as u64;
                        if file.write_all(slice).is_err() {
                            return;
                        }
                        curr_block += blocks_to_run;
                        publish_progressive_chunk(&bg_session, chunk_offset, slice);
                        header_len + (curr_block * 8192) as u64
                    };

                    // Keep steady-state CPU low and memory window synced with active reader
                    // so live Analog Character hot-swaps remain active throughout the entire track.
                    let written_secs = (curr_block * samples_per_block) as f64 / dsd_rate as f64;
                    let dsd_bytes_per_sec = (dsd_rate as u64) / 4;
                    let min_reader_lead = dsd_bytes_per_sec.saturating_mul(2);
                    let ahead_bytes_cap = dsd_bytes_per_sec
                        .saturating_mul(12)
                        .max(PROGRESSIVE_WRITER_AHEAD_CAP_BYTES);
                    let done_src = (((curr_block * samples_per_block) as f64) * inv_ratio) as usize;
                    let mut check_changes = || {
                        let reach = [&stage1_gf, &next_stage1_gf].into_iter().flatten().map(|f| f.reach()).max();
                        if let Some(change) = changer.poll(&mut source, done_src, reach.unwrap_or(0)) {
                            modulator.switch_order(change.opts.dsd_order);
                            next_stage1_gf = change.resampler.or(next_stage1_gf.take());
                        }
                    };
                    if curr_block < num_blocks {
                        check_changes();
                        if pace_background_writer(
                            &bg_session, written_total, written_secs, bg_start, 3.5, min_reader_lead, ahead_bytes_cap, check_changes,
                        ) {
                            return;
                        }
                    }
                }
                let _ = file.flush();
                bg_session.is_completed.store(true, Ordering::Release);
                bg_session.notify_all_waiters();
            });
        }

        Ok(session)
    } else {
        let target_rate = if opts.target_rate == 0 { src_rate } else { opts.target_rate };
        let out_bits: u16 = if opts.pcm_bits == Some(32) { 32 } else { 24 };
        let frame_bytes: usize = if out_bits == 32 { 8 } else { 6 };
        let frame_bytes_u64 = frame_bytes as u64;
        let ratio = target_rate as f64 / src_rate as f64;
        let out_frames = (total_src_frames as f64 * ratio).floor() as usize;

        let data_size = out_frames as u64 * frame_bytes_u64;
        let total_file_bytes = 44 + data_size;

        let temp_file_path = cache_dir.join(format!(
            "stream_{}_{}.wav",
            token,
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()
        ));

        let mut header = Vec::with_capacity(44);
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&wav_size_field(36 + data_size).to_le_bytes());
        header.extend_from_slice(b"WAVE");
        header.extend_from_slice(b"fmt ");
        header.extend_from_slice(&16u32.to_le_bytes());
        header.extend_from_slice(&1u16.to_le_bytes());
        header.extend_from_slice(&2u16.to_le_bytes());
        header.extend_from_slice(&target_rate.to_le_bytes());
        header.extend_from_slice(&(target_rate * frame_bytes as u32).to_le_bytes());
        header.extend_from_slice(&(frame_bytes as u16).to_le_bytes());
        header.extend_from_slice(&out_bits.to_le_bytes());
        header.extend_from_slice(b"data");
        header.extend_from_slice(&wav_size_field(data_size).to_le_bytes());

        {
            use std::io::{Seek, SeekFrom, Write};
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .open(&temp_file_path)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&header)?;
            file.flush()?;
        }

        let psg_long_1x = opts.target_rate > 0 && target_rate == src_rate && roo_dsp::uses_dual_path_gauss_16x(&opts.filter_phase);
        let gf = if target_rate != src_rate || psg_long_1x {
            StageResampler::build(target_rate as f64, src_rate as f64, &opts.filter_phase)
        } else {
            None
        };

        let is_bit_perfect = is_bit_perfect(opts, src_rate);
        let mut post_limiter = if !is_bit_perfect {
            Some(roo_dsp::StereoTruePeakLimiter::new(
                POST_UPSAMPLE_CEILING,
                target_rate as f64,
            ))
        } else {
            None
        };
        let dac_bits = parse_dsp_extra(opts).dac_bits;
        let dither_type = resolve_pcm_dither(opts, out_bits, is_bit_perfect);
        let mut ditherer = roo_dsp::StereoPcmDitherer::with_sample_rate(target_rate as f64);
        // Shorten initial synchronous PCM pre-render: 0.5s on mid-track DSP switches/seeks (start_sec > 0),
        // 1.0s on cold track start, while background thread immediately fills ahead up to 25s.
        let initial_pcm_frames = if opts.start_sec > 0.0 {
            (target_rate as usize / 2).max(16384)
        } else {
            target_rate as usize
        };
        let initial_frames = out_frames.min(initial_pcm_frames);
        let src_margin = 8192usize; // filter reach plus the look-ahead of the limiter
        let mut initial_bytes = vec![0u8; initial_frames * frame_bytes];
        if initial_frames > 0 {
            let init_src_end = ((initial_frames as f64) / ratio).ceil() as usize + src_margin;
            if let Some(f) = feeder.as_mut() {
                f.ensure(&mut left, &mut right, &mut live_analog, 0, init_src_end, &Arc::new(AtomicBool::new(false)));
            }
            seams.apply(None, &mut left, &mut right, 0, (0, 0), init_src_end);
            live_analog.advance_to(&mut left, &mut right, init_src_end);
            render_pcm_range_helper(
                &left,
                &right,
                gf.as_ref(),
                target_rate,
                src_rate,
                ratio,
                0,
                initial_frames,
                out_bits,
                dac_bits,
                dither_type,
                &mut ditherer,
                post_limiter.as_mut(),
                &seams,
                0,
                None,
                None,
                &mut initial_bytes,
            );
            use std::io::{Seek, SeekFrom, Write};
            let mut file = std::fs::OpenOptions::new().read(true).write(true).open(&temp_file_path)?;
            file.seek(SeekFrom::Start(44))?;
            file.write_all(&initial_bytes)?;
        }

        let bytes_written = Arc::new(AtomicU64::new(44 + initial_bytes.len() as u64));
        let is_completed = Arc::new(AtomicBool::new(initial_frames >= out_frames));
        let is_cancelled = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(tokio::sync::Notify::new());

        let session = ProgressiveSession::build(
            token,
            temp_file_path.clone(),
            "audio/wav",
            total_file_bytes,
            bytes_written,
            is_completed,
            is_cancelled,
            notify,
            header,
            44,
            &initial_bytes,
            true,
        );

        seams.publish(&session);
        insert_progressive_session(token, session.clone());

        if initial_frames < out_frames {
            let bg_session = session.clone();
            let bg_file_path = temp_file_path.clone();
            let mut source = Source { left, right, feeder, analog: live_analog, seams };
            let mut changer = Changer::new(session.clone(), facts, can_change);
            let mut stages = PcmStages {
                src_rate,
                target_rate,
                out_bits,
                resampler: gf,
                next_resampler: None,
                limiter: post_limiter,
                limiter_is_new: false,
                dither_type,
                dac_bits,
                untouched_from: None,
            };

            std::thread::spawn(move || {
                roo_dsp::set_macos_dsp_thread_qos();
                use std::io::{Seek, SeekFrom, Write};
                let Ok(mut file) = std::fs::OpenOptions::new().read(true).write(true).open(&bg_file_path) else {
                    return;
                };
                let start_offset = 44 + (initial_frames as u64 * frame_bytes_u64);
                if file.seek(SeekFrom::Start(start_offset)).is_err() {
                    return;
                }

                // Scale batch size with target sample rate (~0.5s per batch) to reduce write syscalls
                let batch_frames = ((target_rate as usize) / 2).max(32768);
                let mut curr_frame = initial_frames;
                let mut batch_buf = vec![0u8; batch_frames * frame_bytes];
                let bg_start = std::time::Instant::now();

                while curr_frame < out_frames {
                    if bg_session.is_cancelled.load(Ordering::Relaxed) {
                        return;
                    }
                    let frames_to_run = (out_frames - curr_frame).min(batch_frames);
                    let slice = &mut batch_buf[..frames_to_run * frame_bytes];
                    let need_src_end = (((curr_frame + frames_to_run) as f64) / ratio).ceil() as usize + src_margin;
                    let done_src = ((curr_frame as f64) / ratio) as usize;
                    if !source.advance(&bg_session, (done_src, curr_frame), need_src_end) {
                        return;
                    }
                    let base_frames = (source.base() as u64 / src_rate as u64 * target_rate as u64) as usize;
                    let limiter_fade = stages.limiter_fade(done_src);
                    render_pcm_range_helper(
                        &source.left,
                        &source.right,
                        stages.resampler.as_ref(),
                        target_rate,
                        src_rate,
                        ratio,
                        curr_frame - base_frames,
                        curr_frame - base_frames + frames_to_run,
                        out_bits,
                        stages.dac_bits,
                        stages.dither_type,
                        &mut ditherer,
                        stages.limiter.as_mut(),
                        &source.seams,
                        base_frames,
                        stages.next_resampler.as_ref(),
                        limiter_fade,
                        slice,
                    );
                    stages.batch_done(limiter_fade);
                    let chunk_offset = 44 + (curr_frame as u64 * frame_bytes_u64);
                    if file.write_all(slice).is_err() {
                        return;
                    }
                    curr_frame += frames_to_run;
                    let written_total = 44 + (curr_frame as u64 * frame_bytes_u64);
                    publish_progressive_chunk(&bg_session, chunk_offset, slice);

                    // True pacing (~3s ahead of real-time) so even lightweight 44.1 kHz PCM
                    // stays live throughout the track for zero-pause Analog Character hot-swaps.
                    let written_secs = curr_frame as f64 / target_rate as f64;
                    let pcm_bytes_per_sec = (target_rate as u64) * frame_bytes_u64;
                    let min_reader_lead = pcm_bytes_per_sec.saturating_mul(2);
                    let ahead_bytes_cap = pcm_bytes_per_sec
                        .saturating_mul(12)
                        .max(PROGRESSIVE_WRITER_AHEAD_CAP_BYTES);
                    let done_src = ((curr_frame as f64) / ratio) as usize;
                    let mut check_changes = || {
                        if let Some(change) = changer.poll(&mut source, done_src, stages.reach()) {
                            stages.change(change);
                        }
                    };
                    if curr_frame < out_frames {
                        check_changes();
                        if pace_background_writer(
                            &bg_session, written_total, written_secs, bg_start, 3.0, min_reader_lead, ahead_bytes_cap, check_changes,
                        ) {
                            return;
                        }
                    }
                }
                let _ = file.flush();
                bg_session.is_completed.store(true, Ordering::Release);
                bg_session.notify_all_waiters();
            });
        }

        Ok(session)
    }
}

fn is_bit_perfect(opts: &DspStreamOptions, src_rate: u32) -> bool {
    let same_rate = opts.target_rate == 0 || opts.target_rate == src_rate;
    let psg_1x = opts.target_rate > 0 && opts.target_rate == src_rate && roo_dsp::uses_dual_path_gauss_16x(&opts.filter_phase);
    same_rate && !psg_1x && !has_active_dsp_or_gain(opts) && !is_dsd_source(opts)
}

/// Everything behind the source of a PCM stream that its settings decide about.
struct PcmStages {
    src_rate: u32,
    target_rate: u32,
    out_bits: u16,
    resampler: Option<StageResampler>,
    /// Takes over within the next batch
    next_resampler: Option<StageResampler>,
    limiter: Option<roo_dsp::StereoTruePeakLimiter>,
    limiter_is_new: bool,
    dither_type: DitherType,
    dac_bits: u8,
    /// Source frame from which on nothing may be changed any more
    untouched_from: Option<usize>,
}

impl PcmStages {
    fn reach(&self) -> usize {
        [&self.resampler, &self.next_resampler].into_iter().flatten().map(|r| r.reach()).max().unwrap_or(0)
    }

    fn change(&mut self, change: Changed) {
        self.next_resampler = change.resampler.or(self.next_resampler.take());
        if is_bit_perfect(&change.opts, self.src_rate) {
            self.untouched_from = self.limiter.is_some().then_some(change.settled);
            return;
        }
        self.untouched_from = None;
        if self.limiter.is_none() {
            self.limiter = Some(roo_dsp::StereoTruePeakLimiter::new(POST_UPSAMPLE_CEILING, self.target_rate as f64));
            self.limiter_is_new = true;
        }
        self.dither_type = resolve_pcm_dither(&change.opts, self.out_bits, false);
        self.dac_bits = parse_dsp_extra(&change.opts).dac_bits;
    }

    fn limiter_fade(&self, done: usize) -> Option<LimiterFade> {
        if self.limiter_is_new {
            return Some(LimiterFade::In);
        }
        self.untouched_from.filter(|from| done >= *from).map(|_| LimiterFade::Out)
    }

    fn batch_done(&mut self, limiter_fade: Option<LimiterFade>) {
        self.limiter_is_new = false;
        if self.next_resampler.is_some() {
            self.resampler = self.next_resampler.take();
        }
        if limiter_fade == Some(LimiterFade::Out) {
            self.untouched_from = None;
            self.limiter = None;
            self.dither_type = DitherType::None;
            self.dac_bits = 0;
        }
    }
}

fn wants_dsd_dff(opts: &DspStreamOptions) -> bool {
    opts.dsp_extra_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .and_then(|v| v.get("dsdWire").and_then(|w| w.as_str()).map(|s| s.eq_ignore_ascii_case("dff")))
        .unwrap_or(false)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DspStreamOptions {
    pub file_path: String,
    #[serde(default)]
    pub start_sec: f64,
    #[serde(default = "default_rate")]
    pub target_rate: u32,
    pub dsd_mode: Option<String>,
    #[serde(default = "default_order")]
    pub dsd_order: u8,
    #[serde(default = "default_phase")]
    pub filter_phase: String,
    pub peq_json: Option<String>,
    pub conv_json: Option<String>,
    #[serde(default)]
    pub dop: Option<bool>,
    #[serde(default)]
    pub dsd_48k: Option<bool>,
    #[serde(default)]
    pub dither: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_f64")]
    pub gain_db: Option<f64>,
    #[serde(default, rename = "bits")]
    pub pcm_bits: Option<u16>,
    #[serde(default)]
    pub gapless: Option<bool>,
    #[serde(default)]
    pub dsp_extra_json: Option<String>,
}

impl DspStreamOptions {
    /// Whether both ask for the same output format, whatever the source is.
    pub fn asks_for_format_of(&self, other: &Self) -> bool {
        let format = |o: &Self| {
            let mode = o.dsd_mode.as_deref().unwrap_or("").trim().to_lowercase();
            let flags = (o.dop.unwrap_or(false), o.dsd_48k.unwrap_or(false));
            (o.target_rate, mode, flags, o.pcm_bits.unwrap_or(24))
        };
        format(self) == format(other)
    }

    pub fn cache_key(&self) -> String {
        let peq = self.peq_json.as_deref().unwrap_or("").trim();
        let conv = self.conv_json.as_deref().unwrap_or("").trim();
        let dsd = self.dsd_mode.as_deref().unwrap_or("").trim();
        let dop = self.dop.unwrap_or(false);
        let dsd_48k = self.dsd_48k.unwrap_or(false);
        let dither = self.dither.as_deref().unwrap_or("").trim();
        let gain_q = (self.gain_db.filter(|g| g.is_finite()).unwrap_or(0.0) * 100.0).round() as i64;
        let bits = self.pcm_bits.unwrap_or(24);
        let gapless = self.gapless.unwrap_or(false);
        let extra = self.dsp_extra_json.as_deref().unwrap_or("").trim();

        format!(
            "{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
            self.file_path,
            (self.start_sec * 10.0).round() as i64,
            self.target_rate,
            dsd,
            self.dsd_order,
            self.filter_phase,
            peq,
            conv,
            dop,
            dsd_48k,
            dither,
            gain_q,
            bits,
            gapless,
            extra
        )
    }
}

fn deserialize_opt_f64<'de, D>(deserializer: D) -> std::result::Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val: Option<serde_json::Value> = Option::deserialize(deserializer)?;
    let Some(v) = val else { return Ok(None); };
    let parsed = match v {
        serde_json::Value::Null => None,
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => {
            let t = s.trim();
            if t.is_empty() || t.eq_ignore_ascii_case("null") {
                None
            } else {
                t.parse::<f64>().ok()
            }
        }
        _ => None,
    };
    Ok(parsed.filter(|x| x.is_finite()))
}

/// True-peak ceiling enforced ahead of the resampler / modulator, or `None` for untouched PCM.
pub(crate) fn true_peak_headroom_target(opts: &DspStreamOptions, src_rate: u32) -> Option<f64> {
    let is_dsd = opts
        .dsd_mode
        .as_ref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let is_upsampling = opts.target_rate != 0 && opts.target_rate != src_rate;
    if !is_dsd && !is_upsampling && !has_active_dsp_or_gain(opts) && !is_dsd_source(opts) {
        return None;
    }
    let extra = parse_dsp_extra(opts);
    Some(if is_dsd {
        // All modulators are bit-transparent up to -2.85 dBFS (0.72), so -3.0 dBTP fits cleanly without compression
        let db = extra.dsd_headroom_db.unwrap_or(-3.0).clamp(-6.0, -0.5);
        10.0f64.powf(db / 20.0)
    } else if is_upsampling
        && matches!(
            opts.filter_phase.as_str(),
            "sinc-m" | "sinc-M" | "hqp-sinc-m" | "sinc-l" | "sinc-L" | "hqp-sinc-l" | "poly-ext3" | "poly-sinc-ext3" | "hqp-ps-ext3" | "poly-ext2" | "hqp-ps-ext2" | "gauss-xla" | "poly-sinc-gauss-xla" | "hqp-gauss-xla"
        )
    {
        0.8912509381337456 // -1.0 dBTP for steep brickwall FIR filters
    } else {
        0.9440608762859234 // -0.5 dBTP
    })
}

pub(crate) fn headroom_scale(target_tp: f64, tp: f64) -> f64 {
    if tp > target_tp && tp.is_finite() { target_tp / tp } else { 1.0 }
}

/// Returns the gain that was applied (1.0 when the audio already fits).
fn apply_true_peak_headroom(
    opts: &DspStreamOptions,
    src_rate: u32,
    left: &mut [f64],
    right: &mut [f64],
) -> f64 {
    let Some(target_tp) = true_peak_headroom_target(opts, src_rate) else {
        return 1.0;
    };
    let scale = headroom_scale(target_tp, roo_dsp::estimate_stereo_true_peak_8x(left, right));
    if scale < 1.0 {
        for s in left.iter_mut() {
            *s *= scale;
        }
        for s in right.iter_mut() {
            *s *= scale;
        }
        return scale;
    }
    1.0
}

/// ReplayGain and the headroom setting together.
pub(crate) fn total_gain_db(opts: &DspStreamOptions) -> Option<f64> {
    let headroom = parse_dsp_extra(opts).headroom_db.clamp(-12.0, 0.0);
    let gain = opts.gain_db.filter(|g| g.is_finite()).unwrap_or(0.0) + headroom;
    (gain.abs() >= 1e-4).then_some(gain)
}

pub(crate) fn apply_gain_db_stereo(left: &mut [f64], right: &mut [f64], gain_db: Option<f64>) {
    if let Some(db) = gain_db {
        if db.is_finite() && db.abs() >= 1e-4 {
            let lin = 10.0f64.powf(db.clamp(-60.0, 60.0) / 20.0);
            for s in left.iter_mut() {
                *s *= lin;
            }
            for s in right.iter_mut() {
                *s *= lin;
            }
        }
    }
}

fn default_rate() -> u32 { 0 }
fn default_order() -> u8 { 5 }
fn default_phase() -> String { "roo-gauss-pro".to_string() }

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DspExtraConfig {
    #[serde(alias = "dsd_headroom_db", default)]
    pub dsd_headroom_db: Option<f64>,
    /// Fixed attenuation ahead of the processors, `-12.0..=0.0`
    #[serde(alias = "headroom_db", default)]
    pub headroom_db: f64,
    #[serde(default)]
    pub declip: bool,
    #[serde(alias = "delay_l_ms", default)]
    pub delay_l_ms: f64,
    #[serde(alias = "delay_r_ms", default)]
    pub delay_r_ms: f64,
    #[serde(alias = "balance_db", default)]
    pub balance_db: f64,
    #[serde(alias = "invert_l", default)]
    pub invert_l: bool,
    #[serde(alias = "invert_r", default)]
    pub invert_r: bool,
    #[serde(alias = "loudness_enabled", default)]
    pub loudness_enabled: bool,
    #[serde(alias = "loudness_attenuation_db", default)]
    pub loudness_attenuation_db: f64,
    #[serde(alias = "crossfeed_enabled", default)]
    pub crossfeed_enabled: bool,
    #[serde(alias = "crossfeed_preset", default)]
    pub crossfeed_preset: String,
    #[serde(alias = "crossfeed_level", default)]
    pub crossfeed_level: f64,
    #[serde(alias = "dacBits", alias = "dac_bits", default)]
    pub dac_bits: u8,
    #[serde(alias = "radio_enhance", default)]
    pub radio_enhance: String,
    #[serde(alias = "analog_mode", default)]
    pub analog_mode: String,
    #[serde(alias = "analog_amount", default = "default_analog_amount")]
    pub analog_amount: f64,
    #[serde(alias = "analog_texture", default)]
    pub analog_texture: bool,
    #[serde(alias = "analog_core", default)]
    pub analog_core: Option<f64>,
    #[serde(alias = "analog_harmonics", default)]
    pub analog_harmonics: Option<f64>,
    #[serde(alias = "analog_noise", default)]
    pub analog_noise: Option<f64>,
    #[serde(alias = "analog_wow", default)]
    pub analog_wow: Option<f64>,
    #[serde(alias = "analog_warmth", default)]
    pub analog_warmth: Option<f64>,
    #[serde(alias = "analog_air", default)]
    pub analog_air: Option<f64>,
}

fn default_analog_amount() -> f64 {
    0.65
}

impl DspExtraConfig {
    pub fn analog_tuning(&self) -> roo_dsp::AnalogTuning {
        let fb_tex = if self.analog_texture { 0.65 } else { 0.0 };
        let clamp_opt = |v: Option<f64>, fb: f64, lo: f64, hi: f64| -> f64 {
            match v {
                Some(x) if x.is_finite() => x.clamp(lo, hi),
                _ => fb,
            }
        };
        roo_dsp::AnalogTuning {
            core_sat: clamp_opt(self.analog_core, 0.65, 0.0, 1.0),
            harmonics: clamp_opt(self.analog_harmonics, 0.65, 0.0, 1.0),
            noise_level: clamp_opt(self.analog_noise, fb_tex, 0.0, 1.0),
            wow_flutter: clamp_opt(self.analog_wow, fb_tex, 0.0, 1.0),
            warmth: clamp_opt(self.analog_warmth, 0.65, 0.0, 1.0),
            air_silk: clamp_opt(self.analog_air, 0.0, -1.0, 1.0),
        }
    }
    pub fn is_active(&self) -> bool {
        self.has_effects() || self.dac_bits >= 8
    }

    /// Whether anything but the DAC bit depth is on. That alone is no reason to turn DSD into PCM.
    pub fn has_effects(&self) -> bool {
        self.declip
            || self.headroom_db <= -1e-4
            || self.delay_l_ms.abs() >= 1e-4
            || self.delay_r_ms.abs() >= 1e-4
            || self.balance_db.abs() >= 1e-4
            || self.invert_l
            || self.invert_r
            || (self.loudness_enabled && self.loudness_attenuation_db < -0.5)
            || self.crossfeed_enabled
            || roo_dsp::RadioEnhancerMode::from_str_lossy(&self.radio_enhance).is_active()
            || (roo_dsp::AnalogMode::from_str_lossy(&self.analog_mode).is_active()
                && self.analog_amount > 1e-4)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeqConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(rename = "preGainDb", alias = "pre_gain_db", default)]
    pub pre_gain_db: f64,
    #[serde(default)]
    pub bands: Vec<PeqBand>,
    #[serde(rename = "linearPhase", alias = "linear_phase", default)]
    pub linear_phase: bool,
}

#[derive(Debug, Deserialize)]
pub struct ConvConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(rename = "irPath", alias = "ir_path", default)]
    pub ir_path: Option<String>,
}

pub(crate) fn apply_declipper_if_enabled(opts: &DspStreamOptions, left: &mut [f64], right: &mut [f64]) {
    if parse_dsp_extra(opts).declip {
        roo_dsp::apply_declipper_stereo(left, right);
    }
}

/// All effects ahead of the resampler except the analog character, for outputs that render a track
/// themselves.
pub fn apply_track_effects(opts: &DspStreamOptions, src_rate: u32, left: &mut Vec<f64>, right: &mut Vec<f64>) {
    apply_declipper_if_enabled(opts, left, right);
    apply_gain_db_stereo(left, right, total_gain_db(opts));
    apply_pre_upsample_dsp(opts, src_rate, left, right, false, false, false);
}

/// The configured analog character, `None` when it is off.
pub fn track_analog_character(opts: &DspStreamOptions, rate: u32) -> Option<roo_dsp::AnalogCharacter> {
    let extra = parse_dsp_extra(opts);
    let mode = roo_dsp::AnalogMode::from_str_lossy(&extra.analog_mode);
    (mode.is_active() && extra.analog_amount > 1e-4).then(|| {
        roo_dsp::AnalogCharacter::with_tuning(rate as f64, mode, extra.analog_amount, extra.analog_tuning())
    })
}

/// `measuring` allows small rounding errors where that saves time.
pub(crate) fn apply_pre_upsample_dsp(
    opts: &DspStreamOptions,
    src_rate: u32,
    left: &mut Vec<f64>,
    right: &mut Vec<f64>,
    apply_analog: bool,
    skip_peq: bool,
    measuring: bool,
) {
    let extra = parse_dsp_extra(opts);

    // 0. Radio / Lo-Fi Audio Enhancer (FM pilot notch, adaptive de-hiss, harmonic BWE, micro-dynamic expansion)
    let radio_mode = roo_dsp::RadioEnhancerMode::from_str_lossy(&extra.radio_enhance);
    if radio_mode.is_active() {
        let mut enh = roo_dsp::RadioEnhancer::new(src_rate as f64, radio_mode);
        enh.process_in_place(left, right);
    }

    // 0b. Analog Character Simulator (Vinyl / Open-Reel Tape / Cassette + optional physical texture)
    if apply_analog {
        if let Some(mut analog) = track_analog_character(opts, src_rate) {
            analog.process_in_place(left, right);
        }
    }

    // 1. Parametric EQ (Cramp-Free matched IIR or zero-phase Linear-Phase FIR)
    // (The declipper runs earlier on raw PCM before ReplayGain/gain attenuation.)
    if !skip_peq {
        if let Some(peq_str) = &opts.peq_json {
            if !peq_str.trim().is_empty() && peq_str != "null" {
                if let Ok(peq_conf) = serde_json::from_str::<PeqConfig>(peq_str) {
                    if peq_conf.enabled && !peq_conf.bands.is_empty() {
                        let chain = PeqChain::new(src_rate as f64, peq_conf.pre_gain_db, &peq_conf.bands);
                        if peq_conf.linear_phase {
                            chain.apply_linear_phase_in_place(left, right);
                        } else {
                            chain.apply_in_place(left, right);
                        }
                    }
                }
            }
        }
    }

    // 3. ISO 226 perceptual loudness compensation
    if extra.loudness_enabled && extra.loudness_attenuation_db < -0.5 {
        roo_dsp::apply_iso226_loudness_stereo(left, right, src_rate as f64, extra.loudness_attenuation_db);
    }

    // 4. 64-bit Stereo Headphone Crossfeed
    if extra.crossfeed_enabled {
        roo_dsp::apply_crossfeed_stereo(
            left,
            right,
            src_rate as f64,
            &extra.crossfeed_preset,
            extra.crossfeed_level,
        );
    }

    // 5. Partitioned Convolution (2ch stereo or 4ch True-Stereo LL/LR/RL/RR)
    if let Some(ir) = configured_ir(&opts.conv_json, src_rate) {
        (*left, *right) = if measuring { ir.convolve_f32(left, right) } else { ir.convolve(left, right) };
    }

    // 6. Microsecond time alignment, balance, and polarity inversion
    if extra.delay_l_ms.abs() >= 1e-4
        || extra.delay_r_ms.abs() >= 1e-4
        || extra.balance_db.abs() >= 1e-4
        || extra.invert_l
        || extra.invert_r
    {
        roo_dsp::apply_time_alignment_stereo(
            left,
            right,
            src_rate as f64,
            extra.delay_l_ms,
            extra.delay_r_ms,
            extra.balance_db,
            extra.invert_l,
            extra.invert_r,
        );
    }

}

/// The configured impulse response at `src_rate`, `None` when convolution is off or the file is unusable.
pub(crate) fn configured_ir(conv_json: &Option<String>, src_rate: u32) -> Option<Arc<PreparedIr>> {
    let path = conv_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<ConvConfig>(s.trim()).ok())
        .filter(|c| c.enabled)
        .and_then(|c| c.ir_path)
        .filter(|p| !p.trim().is_empty())?;
    let ir = PreparedIr::load(&path, src_rate, read_impulse_response);
    if ir.is_none() {
        tracing::warn!("[Convolution] Cannot use IR '{}', bypassing", path);
    }
    ir
}

pub struct GeneratedStream {
    pub mime_type: &'static str,
    pub total_bytes: u64,
    pub data: Arc<Vec<u8>>,
}

pub fn generate_audio_stream(opts: &DspStreamOptions) -> Result<GeneratedStream> {
    let opts = &*without_idle_dac_bits(opts);
    // Fast path: Bit-exact Native DSD64 (.dsf) -> DoP v1.1 (176.4 kHz / 24-bit WAV)
    if opts.dop == Some(true)
        && opts.file_path.to_lowercase().ends_with(".dsf")
        && !has_active_dsp_or_gain(opts)
    {
        if let Ok(dop_wav) = build_native_dsf_dop64_wav(&opts.file_path, opts.start_sec) {
            let total_bytes = dop_wav.len() as u64;
            return Ok(GeneratedStream {
                mime_type: "audio/wav",
                total_bytes,
                data: Arc::new(dop_wav),
            });
        }
    }

    // 1. Read input audio PCM samples (reusing cached full-track decode on same-track Seek / live DSP change)
    let (src_rate, mut left, mut right) = read_pcm_samples_cached(&opts.file_path, opts.start_sec, MAX_IN_RAM_SECS)?;
    if left.is_empty() {
        bail!("No audio samples read from file");
    }
    // E1: Run the declipper on untouched raw PCM before ReplayGain/gain scaling
    apply_declipper_if_enabled(opts, &mut left, &mut right);
    apply_gain_db_stereo(&mut left, &mut right, total_gain_db(opts));

    // 2. Apply PEQ and Convolution (IR)
    apply_pre_upsample_dsp(opts, src_rate, &mut left, &mut right, true, false, false);
    apply_true_peak_headroom(opts, src_rate, &mut left, &mut right);

    // 3. Check if DSD modulation requested
    let is_dsd = opts.dsd_mode.as_ref().map(|s| !s.trim().is_empty()).unwrap_or(false);

    if is_dsd {

        let dsd_mode_str = opts.dsd_mode.as_ref().unwrap();
        let use_dop = opts.dop.unwrap_or(false);

        let dsd_multiplier: u32 = if use_dop {
            64 // DSD64 DoP v1.1 (176.4 kHz / 24-bit WAV carrier)
        } else {
            match dsd_mode_str.to_lowercase().as_str() {
                "dsd128" => 128,
                "dsd256" => 256,
                "dsd512" => 512,
                _ => 64,
            }
        };
        let use_dsd_48k = opts.dsd_48k.unwrap_or(false) && !use_dop && (src_rate % 48_000 == 0);
        let dsd_base: u32 = if use_dsd_48k { 48_000 } else { 44_100 };
        let dsd_rate: u32 = dsd_base * dsd_multiplier;

        let ratio = dsd_rate as f64 / src_rate as f64;
        let inv_ratio = 1.0 / ratio;

        let stage1_rate: u32 = if roo_dsp::uses_dual_path_gauss_16x(&opts.filter_phase) {
            dsd_base * 16
        } else if dsd_multiplier == 64 && src_rate < dsd_base * 4 {
            dsd_base * 4
        } else {
            dsd_base * 8
        };
        let stage1_gf = if src_rate != stage1_rate {
            StageResampler::build(stage1_rate as f64, src_rate as f64, &opts.filter_phase)
        } else {
            None
        };
        let stage1_ratio = stage1_rate as f64 / src_rate as f64;
        let stage2_ratio: usize = (dsd_rate / stage1_rate) as usize;

        let mut modulator = DsdModulator::new(opts.dsd_order, &opts.filter_phase, DitherType::Gauss, None);
        modulator.set_dsd_rate(dsd_rate);

        let total_dsd_samples = (left.len() as f64 * ratio).round() as usize;
        let samples_per_block = 32768usize;
        let num_blocks = (total_dsd_samples + samples_per_block - 1) / samples_per_block;

        let data_bytes = num_blocks * 4096 * 2;
        let mut block_data = vec![0u8; data_bytes];
        if stage1_gf.is_some() {
            let batch_blocks = 32usize;
            let mut curr_block = 0usize;
            while curr_block < num_blocks {
                let blocks_to_run = (num_blocks - curr_block).min(batch_blocks);
                let slice = &mut block_data[curr_block * 8192..(curr_block + blocks_to_run) * 8192];
                run_dsd_upsample_stage2_batch(
                    &mut modulator,
                    &left,
                    &right,
                    stage1_gf.as_ref(),
                    None,
                    stage1_ratio,
                    stage2_ratio,
                    dsd_multiplier,
                    inv_ratio,
                    curr_block * samples_per_block,
                    blocks_to_run,
                    &Seams::default(),
                    0,
                    slice,
                );
                curr_block += blocks_to_run;
            }
        } else {
            modulator.run_blocks(&left, &right, left.len(), 0, num_blocks, inv_ratio, &mut block_data);
        }

        if use_dop {
            // Pack DSD stream into DoP (DSD over PCM Standard v1.1) 24-bit stereo WAV container
            let carrier_rate: u32 = dsd_rate / 16;
            let num_frames = (total_dsd_samples + 15) / 16;
            let pcm_data_size = num_frames as u64 * 6;
            let total_file_bytes = 44 + pcm_data_size;

            let mut out_buf = Vec::with_capacity(total_file_bytes as usize);
            // RIFF header
            out_buf.extend_from_slice(b"RIFF");
            out_buf.extend_from_slice(&wav_size_field(36 + pcm_data_size).to_le_bytes());
            out_buf.extend_from_slice(b"WAVE");
            // fmt chunk
            out_buf.extend_from_slice(b"fmt ");
            out_buf.extend_from_slice(&16u32.to_le_bytes()); // Chunk size 16
            out_buf.extend_from_slice(&1u16.to_le_bytes()); // Format 1 = PCM
            out_buf.extend_from_slice(&2u16.to_le_bytes()); // 2 channels
            out_buf.extend_from_slice(&carrier_rate.to_le_bytes()); // Sample rate (176400 or 352800)
            out_buf.extend_from_slice(&(carrier_rate * 6).to_le_bytes()); // Byte rate
            out_buf.extend_from_slice(&6u16.to_le_bytes()); // Block align = 6
            out_buf.extend_from_slice(&24u16.to_le_bytes()); // 24 bits per sample
            // data chunk
            out_buf.extend_from_slice(b"data");
            out_buf.extend_from_slice(&wav_size_field(pcm_data_size).to_le_bytes());

            let mut frame_count = 0usize;
            'dop_loop: for b in 0..num_blocks {
                let left_off = b * 8192;
                let right_off = left_off + 4096;

                for k in 0..2048 {
                    if frame_count >= num_frames {
                        break 'dop_loop;
                    }

                    let marker = if frame_count % 2 == 0 { 0x05u8 } else { 0xFAu8 };

                    // Left channel (3 bytes: Byte 0 = LSB, Byte 1 = MID, Byte 2 = MSB/marker)
                    let l0 = block_data[left_off + k * 2];
                    let l1 = block_data[left_off + k * 2 + 1];
                    out_buf.push(l1.reverse_bits());
                    out_buf.push(l0.reverse_bits());
                    out_buf.push(marker);

                    // Right channel (3 bytes: Byte 0 = LSB, Byte 1 = MID, Byte 2 = MSB/marker)
                    let r0 = block_data[right_off + k * 2];
                    let r1 = block_data[right_off + k * 2 + 1];
                    out_buf.push(r1.reverse_bits());
                    out_buf.push(r0.reverse_bits());
                    out_buf.push(marker);

                    frame_count += 1;
                }
            }

            Ok(GeneratedStream {
                mime_type: "audio/wav",
                total_bytes: total_file_bytes,
                data: Arc::new(out_buf),
            })
        } else if wants_dsd_dff(opts) {
            let dff_payload = dsf_blocks_to_dff(&block_data);
            let dff_header = build_dff_header(dsd_rate, dff_payload.len() as u64);
            let total_file_bytes = (dff_header.len() + dff_payload.len()) as u64;
            let mut out_buf = Vec::with_capacity(total_file_bytes as usize);
            out_buf.extend_from_slice(&dff_header);
            out_buf.extend_from_slice(&dff_payload);

            Ok(GeneratedStream {
                mime_type: "audio/x-dff",
                total_bytes: total_file_bytes,
                data: Arc::new(out_buf),
            })
        } else {
            // Raw DSF format
            let total_file_bytes = 92 + data_bytes as u64;
            let mut out_buf = Vec::with_capacity(total_file_bytes as usize);
            let dsf_header = build_dsf_header(total_file_bytes, dsd_rate, (num_blocks * samples_per_block) as u64, 4096);
            out_buf.extend_from_slice(&dsf_header);
            out_buf.extend_from_slice(&block_data);

            Ok(GeneratedStream {
                mime_type: "audio/x-dsf",
                total_bytes: total_file_bytes,
                data: Arc::new(out_buf),
            })
        }
    } else {
        // PCM path: if target_rate is 0 or matches source (except unified psg-long 1:1 filter), keep original rate
        let target_rate = if opts.target_rate == 0 { src_rate } else { opts.target_rate };
        let psg_long_1x = opts.target_rate > 0 && target_rate == src_rate && roo_dsp::uses_dual_path_gauss_16x(&opts.filter_phase);
        let (mut up_l, mut up_r) = if target_rate == src_rate && !psg_long_1x {
            (left, right)
        } else {
            let ratio = target_rate as f64 / src_rate as f64;
            let out_frames = (left.len() as f64 * ratio).floor() as usize;

            let resampler = StageResampler::build(target_rate as f64, src_rate as f64, &opts.filter_phase);
            if let Some(res) = resampler {
                res.upsample_range_stereo(&left, &right, ratio, 0, out_frames)
            } else {
                let mut l_vec = Vec::with_capacity(out_frames);
                let mut r_vec = Vec::with_capacity(out_frames);
                for i in 0..out_frames {
                    l_vec.push(left[i.min(left.len() - 1)]);
                    r_vec.push(right[i.min(right.len() - 1)]);
                }
                (l_vec, r_vec)
            }
        };

        // E2: Post-upsample 8x True-Peak safety guard for non-bit-perfect DSP paths
        let is_bit_perfect = target_rate == src_rate && !psg_long_1x && !has_active_dsp_or_gain(opts) && !is_dsd_source(opts);
        if !is_bit_perfect {
            let mut post_lim =
                roo_dsp::StereoTruePeakLimiter::new(POST_UPSAMPLE_CEILING, target_rate as f64);
            let padded = up_l.len() + post_lim.latency();
            up_l.resize(padded, 0.0);
            up_r.resize(padded, 0.0);
            (up_l, up_r) = limit_in_place(&mut post_lim, up_l, up_r);
        }

        let out_frames = up_l.len();
        let out_bits: u16 = if opts.pcm_bits == Some(32) { 32 } else { 24 };
        let frame_bytes: usize = if out_bits == 32 { 8 } else { 6 };
        let data_size = out_frames as u64 * frame_bytes as u64;
        let total_file_bytes = 44 + data_size;
        let mut out_buf = Vec::with_capacity(total_file_bytes as usize);

        // WAV Header
        out_buf.extend_from_slice(b"RIFF");
        out_buf.extend_from_slice(&wav_size_field(36 + data_size).to_le_bytes());
        out_buf.extend_from_slice(b"WAVE");
        out_buf.extend_from_slice(b"fmt ");
        out_buf.extend_from_slice(&16u32.to_le_bytes());
        out_buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out_buf.extend_from_slice(&2u16.to_le_bytes()); // 2 channels
        out_buf.extend_from_slice(&target_rate.to_le_bytes());
        out_buf.extend_from_slice(&(target_rate * frame_bytes as u32).to_le_bytes()); // Byte rate
        out_buf.extend_from_slice(&(frame_bytes as u16).to_le_bytes()); // Block align
        out_buf.extend_from_slice(&out_bits.to_le_bytes());
        out_buf.extend_from_slice(b"data");
        out_buf.extend_from_slice(&wav_size_field(data_size).to_le_bytes());

        // 24-bit or 32-bit PCM samples: strict zero-modification bit-perfect when no DSP/resample active,
        // else 32-bit defaults to Shibata noise-shaping and 24-bit defaults to TPDF.
        let dac_bits = parse_dsp_extra(opts).dac_bits;
        let dither_type = resolve_pcm_dither(opts, out_bits, is_bit_perfect);
        let mut ditherer = roo_dsp::StereoPcmDitherer::with_sample_rate(target_rate as f64);

        if out_bits == 32 {
            ditherer.quantize_32bit_with_dac_bits_to_le_bytes(
                &up_l[..out_frames],
                &up_r[..out_frames],
                dither_type,
                dac_bits,
                &mut out_buf,
            );
        } else {
            ditherer.quantize_24bit_with_dac_bits_to_le_bytes(
                &up_l[..out_frames],
                &up_r[..out_frames],
                dither_type,
                dac_bits,
                &mut out_buf,
            );
        }

        Ok(GeneratedStream {
            mime_type: "audio/wav",
            total_bytes: total_file_bytes,
            data: Arc::new(out_buf),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dsd_stream_generation() {
        // Create a 1-second 44.1kHz stereo WAV file in temp
        let temp_wav = std::env::temp_dir().join("test_dsd_stream.wav");
        let num_samples = 44100usize;
        let mut wav_data = Vec::new();
        wav_data.extend_from_slice(b"RIFF");
        let data_size = (num_samples * 4) as u32;
        wav_data.extend_from_slice(&((36 + data_size) as u32).to_le_bytes());
        wav_data.extend_from_slice(b"WAVE");
        wav_data.extend_from_slice(b"fmt ");
        wav_data.extend_from_slice(&16u32.to_le_bytes());
        wav_data.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav_data.extend_from_slice(&2u16.to_le_bytes()); // 2 channels
        wav_data.extend_from_slice(&44100u32.to_le_bytes());
        wav_data.extend_from_slice(&(44100u32 * 4).to_le_bytes());
        wav_data.extend_from_slice(&4u16.to_le_bytes());
        wav_data.extend_from_slice(&16u16.to_le_bytes()); // 16-bit
        wav_data.extend_from_slice(b"data");
        wav_data.extend_from_slice(&data_size.to_le_bytes());
        for i in 0..num_samples {
            let val = ((i as f64 * 440.0 * 2.0 * std::f64::consts::PI / 44100.0).sin() * 10000.0) as i16;
            wav_data.extend_from_slice(&val.to_le_bytes());
            wav_data.extend_from_slice(&val.to_le_bytes());
        }
        std::fs::write(&temp_wav, &wav_data).unwrap();

        // 1. Test DoP WAV generation (default for DLNA streaming)
        let opts_dop = DspStreamOptions {
            file_path: temp_wav.to_string_lossy().to_string(),
            start_sec: 0.0,
            target_rate: 176400,
            dsd_mode: Some("dsd64".to_string()),
            dsd_order: 5,
            filter_phase: "precise-linear".to_string(),
            peq_json: None,
            conv_json: None,
            dop: Some(true),
            dsd_48k: None,
            dither: None,
            gain_db: None,
            pcm_bits: None,
            gapless: None,
            dsp_extra_json: None,
        };

        let res_dop = generate_audio_stream(&opts_dop);
        assert!(res_dop.is_ok());
        let stream_dop = res_dop.unwrap();
        assert_eq!(stream_dop.mime_type, "audio/wav");
        assert!(stream_dop.total_bytes > 44);
        assert_eq!(&stream_dop.data[0..4], b"RIFF");
        assert_eq!(&stream_dop.data[8..12], b"WAVE");
        // Verify DoP marker in the first frame (byte offset 44 + 2 for Left MSB, offset 44 + 5 for Right MSB)
        assert_eq!(stream_dop.data[44 + 2], 0x05);
        assert_eq!(stream_dop.data[44 + 5], 0x05);
        // Verify DoP marker in the second frame (byte offset 44 + 6 + 2 = 52, 44 + 6 + 5 = 55)
        assert_eq!(stream_dop.data[44 + 6 + 2], 0xFA);
        assert_eq!(stream_dop.data[44 + 6 + 5], 0xFA);

        // 2. Test raw DSF generation
        let opts_dsf = DspStreamOptions {
            file_path: temp_wav.to_string_lossy().to_string(),
            start_sec: 0.0,
            target_rate: 0,
            dsd_mode: Some("dsd64".to_string()),
            dsd_order: 5,
            filter_phase: "precise-linear".to_string(),
            peq_json: None,
            conv_json: None,
            dop: Some(false),
            dsd_48k: None,
            dither: None,
            gain_db: None,
            pcm_bits: None,
            gapless: None,
            dsp_extra_json: None,
        };

        let res_dsf = generate_audio_stream(&opts_dsf);
        let _ = std::fs::remove_file(temp_wav);
        assert!(res_dsf.is_ok());
        let stream_dsf = res_dsf.unwrap();
        assert_eq!(stream_dsf.mime_type, "audio/x-dsf");
        assert!(stream_dsf.total_bytes > 0);
        assert_eq!(&stream_dsf.data[0..4], b"DSD ");

        // 3. Test canonical cache_key equivalence (None vs Some(""))
        let mut opts1 = opts_dop.clone();
        opts1.peq_json = None;
        opts1.conv_json = None;

        let mut opts2 = opts_dop.clone();
        opts2.peq_json = Some("".to_string());
        opts2.conv_json = Some("  ".to_string());

        assert_eq!(opts1.cache_key(), opts2.cache_key());
    }

    #[tokio::test]
    async fn test_progressive_dsd_stream() {
        let temp_wav = std::env::temp_dir().join("test_prog_dsd.wav");
        let num_samples = 44100usize * 3; // 3 seconds
        let mut wav_data = Vec::new();
        wav_data.extend_from_slice(b"RIFF");
        let data_size = (num_samples * 4) as u32;
        wav_data.extend_from_slice(&((36 + data_size) as u32).to_le_bytes());
        wav_data.extend_from_slice(b"WAVE");
        wav_data.extend_from_slice(b"fmt ");
        wav_data.extend_from_slice(&16u32.to_le_bytes());
        wav_data.extend_from_slice(&1u16.to_le_bytes());
        wav_data.extend_from_slice(&2u16.to_le_bytes());
        wav_data.extend_from_slice(&44100u32.to_le_bytes());
        wav_data.extend_from_slice(&(44100u32 * 4).to_le_bytes());
        wav_data.extend_from_slice(&4u16.to_le_bytes());
        wav_data.extend_from_slice(&16u16.to_le_bytes());
        wav_data.extend_from_slice(b"data");
        wav_data.extend_from_slice(&data_size.to_le_bytes());
        for i in 0..num_samples {
            let val = ((i as f64 * 440.0 * 2.0 * std::f64::consts::PI / 44100.0).sin() * 8000.0) as i16;
            wav_data.extend_from_slice(&val.to_le_bytes());
            wav_data.extend_from_slice(&val.to_le_bytes());
        }
        std::fs::write(&temp_wav, &wav_data).unwrap();

        let opts = DspStreamOptions {
            file_path: temp_wav.to_string_lossy().to_string(),
            start_sec: 0.0,
            target_rate: 0,
            dsd_mode: Some("dsd64".to_string()),
            dsd_order: 5,
            filter_phase: "precise-linear".to_string(),
            peq_json: None,
            conv_json: None,
            dop: Some(false),
            dsd_48k: None,
            dither: None,
            gain_db: None,
            pcm_bits: None,
            gapless: None,
            dsp_extra_json: None,
        };

        let t0 = std::time::Instant::now();
        let session = start_progressive_stream(&opts, "test_token_123").expect("Failed to start progressive stream");
        let init_time = t0.elapsed();
        println!("start_progressive_stream took: {:?}", init_time);
        let max_allowed = if cfg!(debug_assertions) { 4000 } else { 500 };
        assert!(init_time.as_millis() < max_allowed, "Progressive stream init took too long: {:?}", init_time);
        assert_eq!(session.mime_type, "audio/x-dsf");
        assert!(session.bytes_written.load(Ordering::Acquire) >= 92);

        // Verify session is retrievable
        let fetched = get_progressive_session("test_token_123");
        assert!(fetched.is_some());

        // Wait brief moment for background writer
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(session.bytes_written.load(Ordering::Acquire) >= 92);

        // Clean up
        cancel_progressive_stream("test_token_123");
        let _ = std::fs::remove_file(temp_wav);
    }

    #[tokio::test]
    async fn test_progressive_dsd64_dop_stream() {
        let temp_wav = std::env::temp_dir().join("test_prog_dsd64_dop.wav");
        let num_samples = 44100usize; // 1 second
        let mut wav_data = Vec::new();
        wav_data.extend_from_slice(b"RIFF");
        let data_size = (num_samples * 4) as u32;
        wav_data.extend_from_slice(&((36 + data_size) as u32).to_le_bytes());
        wav_data.extend_from_slice(b"WAVE");
        wav_data.extend_from_slice(b"fmt ");
        wav_data.extend_from_slice(&16u32.to_le_bytes());
        wav_data.extend_from_slice(&1u16.to_le_bytes());
        wav_data.extend_from_slice(&2u16.to_le_bytes());
        wav_data.extend_from_slice(&44100u32.to_le_bytes());
        wav_data.extend_from_slice(&(44100u32 * 4).to_le_bytes());
        wav_data.extend_from_slice(&4u16.to_le_bytes());
        wav_data.extend_from_slice(&16u16.to_le_bytes());
        wav_data.extend_from_slice(b"data");
        wav_data.extend_from_slice(&data_size.to_le_bytes());
        for i in 0..num_samples {
            let val = ((i as f64 * 440.0 * 2.0 * std::f64::consts::PI / 44100.0).sin() * 8000.0) as i16;
            wav_data.extend_from_slice(&val.to_le_bytes());
            wav_data.extend_from_slice(&val.to_le_bytes());
        }
        std::fs::write(&temp_wav, &wav_data).unwrap();

        let opts = DspStreamOptions {
            file_path: temp_wav.to_string_lossy().to_string(),
            start_sec: 0.0,
            target_rate: 176400,
            dsd_mode: Some("dsd64".to_string()),
            dsd_order: 5,
            filter_phase: "precise-linear".to_string(),
            peq_json: None,
            conv_json: None,
            dop: Some(true),
            dsd_48k: None,
            dither: None,
            gain_db: None,
            pcm_bits: None,
            gapless: None,
            dsp_extra_json: None,
        };

        let session = start_progressive_stream(&opts, "test_token_dop64").expect("Failed to start progressive DoP stream");
        assert_eq!(session.mime_type, "audio/wav");
        assert_eq!(bytes_per_sec(&session.ram_window.lock().unwrap().header), Some(176_400.0 * 6.0));

        for _ in 0..100 {
            if session.is_completed.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(session.is_completed.load(Ordering::Acquire), "Progressive DoP stream did not complete in time");

        let out = std::fs::read(&session.temp_file_path).expect("Failed to read progressive DoP output");
        assert!(out.len() > 44 + 6 * 4096);
        assert_eq!(&out[0..4], b"RIFF");
        assert_eq!(&out[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(out[24..28].try_into().unwrap()), 176400);
        assert_eq!(u16::from_le_bytes(out[34..36].try_into().unwrap()), 24);
        // Verify alternating DoP v1.1 markers across batch boundary (0..5000 frames)
        for frame in 0..5000usize {
            let expected = if frame % 2 == 0 { 0x05u8 } else { 0xFAu8 };
            let off = 44 + frame * 6;
            assert_eq!(out[off + 2], expected, "Left DoP marker mismatch at frame {}", frame);
            assert_eq!(out[off + 5], expected, "Right DoP marker mismatch at frame {}", frame);
        }

        cancel_progressive_stream("test_token_dop64");
        let _ = std::fs::remove_file(temp_wav);
    }

    #[test]
    fn test_peq_payload_of_the_player_is_applied() {
        // Same text as `peqPayloadJson()` in frontend/app.js
        let peq = r#"{"enabled":true,"linearPhase":false,"preGainDb":-6.5,"bands":[{"type":"peaking","f0":1000,"gain_db":6,"q":1}]}"#;
        let dir = std::env::temp_dir().join(format!("roo_peq_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Level of the generated 24-bit WAV relative to the same stream without PEQ
        let rms = |freq: f64, peq: Option<String>| {
            let path = dir.join(format!("{freq}.wav"));
            let mut wav = Vec::new();
            let data_size = 88_200u32 * 4;
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&(36 + data_size).to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&2u16.to_le_bytes());
            wav.extend_from_slice(&44100u32.to_le_bytes());
            wav.extend_from_slice(&(44100u32 * 4).to_le_bytes());
            wav.extend_from_slice(&4u16.to_le_bytes());
            wav.extend_from_slice(&16u16.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&data_size.to_le_bytes());
            for i in 0..88_200 {
                let v = ((2.0 * std::f64::consts::PI * freq * i as f64 / 44100.0).sin() * 3000.0) as i16;
                wav.extend_from_slice(&v.to_le_bytes());
                wav.extend_from_slice(&v.to_le_bytes());
            }
            std::fs::write(&path, &wav).unwrap();
            let opts = DspStreamOptions {
                file_path: path.to_string_lossy().to_string(),
                start_sec: 0.0,
                target_rate: 44100,
                dsd_mode: None,
                dsd_order: 5,
                filter_phase: "precise-linear".to_string(),
                peq_json: peq,
                conv_json: None,
                dop: Some(false),
                dsd_48k: None,
                dither: None,
                gain_db: None,
                pcm_bits: Some(24),
                gapless: None,
                dsp_extra_json: None,
            };
            let out = generate_audio_stream(&opts).unwrap().data;
            let sum: f64 = out[44 + 30_000 * 6..44 + 60_000 * 6]
                .chunks_exact(6)
                .map(|f| (i32::from_le_bytes([0, f[0], f[1], f[2]]) as f64 / 2_147_483_648.0).powi(2))
                .sum();
            (sum / 30_000.0).sqrt()
        };
        for peq in [peq.to_string(), peq.replace("\"linearPhase\":false", "\"linearPhase\":true")] {
            for (freq, expected) in [(1000.0, -0.5), (50.0, -6.5)] {
                let db = 20.0 * (rms(freq, Some(peq.clone())) / rms(freq, None)).log10();
                assert!((db - expected).abs() < 0.1, "{freq} Hz: {db} dB, expected {expected}: {peq}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_replaygain_attenuation_in_stream() {
        let mut left = vec![0.8_f64; 16];
        let mut right = vec![-0.4_f64; 16];
        apply_gain_db_stereo(&mut left, &mut right, Some(-6.0206));
        assert!((left[0] - 0.4).abs() < 1e-3, "expected ~0.4 after -6.02dB, got {}", left[0]);
        assert!((right[0] + 0.2).abs() < 1e-3, "expected ~-0.2 after -6.02dB, got {}", right[0]);

        let mut opts_a = DspStreamOptions {
            file_path: "dummy.flac".to_string(),
            start_sec: 0.0,
            target_rate: 44100,
            dsd_mode: None,
            dsd_order: 5,
            filter_phase: "precise-linear".to_string(),
            peq_json: None,
            conv_json: None,
            dop: Some(false),
            dsd_48k: None,
            dither: Some("none".to_string()),
            gain_db: None,
            pcm_bits: None,
            gapless: None,
            dsp_extra_json: None,
        };
        let key_zero = opts_a.cache_key();
        opts_a.gain_db = Some(-6.5);
        assert_ne!(key_zero, opts_a.cache_key(), "gain_db must differentiate stream cache key");
    }

    #[test]
    fn test_progressive_ram_window_sliding_and_header_read() {
        let mut win = ProgressiveRamWindow::new(vec![0xAAu8; 44], 1024);
        let mut hdr = [0u8; 44];
        assert_eq!(win.read_into(0, &mut hdr), Some(44));
        assert!(hdr.iter().all(|&b| b == 0xAA));

        // Append up to window capacity (1024)
        let part1: Vec<u8> = (0..1024).map(|i| (i & 0xFF) as u8).collect();
        win.push_sequential(44, &part1, 44);
        assert_eq!(win.window_range(), (44, 44 + 1024));

        // Unread head must not be evicted if pushed again past capacity
        let extra = [0xBBu8; 64];
        win.push_sequential(44 + 1024, &extra, 44);
        assert_eq!(win.window_range(), (44, 44 + 1024));

        // Reading first 512 bytes advances reader_pos -> stays in keep-behind window
        let mut dst = vec![0u8; 512];
        assert_eq!(win.read_into(44, &mut dst), Some(512));
        assert_eq!(&dst[..16], &part1[..16]);
        assert!(win.read_vec(44 + 512, 256).is_some());
    }

    #[tokio::test]
    async fn test_progressive_session_live_bridge_direct_read() {
        let temp_wav = std::env::temp_dir().join("test_prog_bridge_pcm.wav");
        let num_samples = 4410usize;
        let mut wav_data = Vec::new();
        wav_data.extend_from_slice(b"RIFF");
        let data_size = (num_samples * 4) as u32;
        wav_data.extend_from_slice(&((36 + data_size) as u32).to_le_bytes());
        wav_data.extend_from_slice(b"WAVEfmt ");
        wav_data.extend_from_slice(&16u32.to_le_bytes());
        wav_data.extend_from_slice(&1u16.to_le_bytes());
        wav_data.extend_from_slice(&2u16.to_le_bytes());
        wav_data.extend_from_slice(&44100u32.to_le_bytes());
        wav_data.extend_from_slice(&(44100u32 * 4).to_le_bytes());
        wav_data.extend_from_slice(&4u16.to_le_bytes());
        wav_data.extend_from_slice(&16u16.to_le_bytes());
        wav_data.extend_from_slice(b"data");
        wav_data.extend_from_slice(&data_size.to_le_bytes());
        for i in 0..num_samples {
            let val = ((i as f64 * 880.0 * 2.0 * std::f64::consts::PI / 44100.0).sin() * 6000.0) as i16;
            wav_data.extend_from_slice(&val.to_le_bytes());
            wav_data.extend_from_slice(&val.to_le_bytes());
        }
        std::fs::write(&temp_wav, &wav_data).unwrap();

        let opts = DspStreamOptions {
            file_path: temp_wav.to_string_lossy().to_string(),
            start_sec: 0.0,
            target_rate: 88200,
            dsd_mode: None,
            dsd_order: 5,
            filter_phase: "gauss".to_string(),
            peq_json: None,
            conv_json: None,
            dop: Some(false),
            dsd_48k: None,
            dither: Some("none".to_string()),
            gain_db: None,
            pcm_bits: None,
            gapless: None,
            dsp_extra_json: None,
        };

        let token = "test_token_bridge_pcm";
        let session = start_progressive_stream(&opts, token).expect("start progressive PCM stream");
        let mut reader = roo_dsp::live_bridge::try_open_local_url(&format!(
            "http://127.0.0.1:44444/stream/{}/upsampled.wav",
            token
        ))
        .expect("direct bridge must resolve /stream/<token>/<filename>");

        let stop = AtomicBool::new(false);
        let mut got = Vec::new();
        let mut buf = vec![0u8; 4096];
        let mut pos = 0u64;
        loop {
            let n = reader.read_at(pos, &mut buf, &stop).unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
            pos += n as u64;
        }
        assert_eq!(got.len() as u64, session.total_bytes);
        let disk_bytes = std::fs::read(&session.temp_file_path).unwrap();
        assert_eq!(got, disk_bytes);

        cancel_progressive_stream(token);
        let _ = std::fs::remove_file(temp_wav);
    }

    #[test]
    fn test_192k_dsd64_stage1_and_dsd48k_header() {
        let make_wav = |name: &str, rate: u32, frames: usize| -> PathBuf {
            let p = std::env::temp_dir().join(name);
            let mut wav = Vec::new();
            wav.extend_from_slice(b"RIFF");
            let data_size = (frames * 4) as u32;
            wav.extend_from_slice(&((36 + data_size) as u32).to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&2u16.to_le_bytes());
            wav.extend_from_slice(&rate.to_le_bytes());
            wav.extend_from_slice(&(rate * 4).to_le_bytes());
            wav.extend_from_slice(&4u16.to_le_bytes());
            wav.extend_from_slice(&16u16.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&data_size.to_le_bytes());
            for i in 0..frames {
                let v = ((i as f64 * 1000.0 * 2.0 * std::f64::consts::PI / rate as f64).sin() * 8000.0) as i16;
                wav.extend_from_slice(&v.to_le_bytes());
                wav.extend_from_slice(&v.to_le_bytes());
            }
            std::fs::write(&p, &wav).unwrap();
            p
        };

        // 192 kHz -> DSD64 (44.1k family) uses Stage 1 = 352.8 kHz (147/80)
        let wav_192 = make_wav("test_192k_dsd64.wav", 192_000, 19_200);
        let opts_192 = DspStreamOptions {
            file_path: wav_192.to_string_lossy().to_string(),
            start_sec: 0.0,
            target_rate: 0,
            dsd_mode: Some("dsd64".to_string()),
            dsd_order: 5,
            filter_phase: "precise-linear".to_string(),
            peq_json: None,
            conv_json: None,
            dop: Some(false),
            dsd_48k: Some(false),
            dither: None,
            gain_db: None,
            pcm_bits: None,
            gapless: None,
            dsp_extra_json: None,
        };
        let s192 = generate_audio_stream(&opts_192).expect("192k->DSD64 DSF");
        let _ = std::fs::remove_file(wav_192);
        assert_eq!(&s192.data[0..4], b"DSD ");
        assert_eq!(u32::from_le_bytes(s192.data[56..60].try_into().unwrap()), 2_822_400);

        // 48 kHz -> DSD64 with 48k family enabled writes 3,072,000 Hz DSF header
        let wav_48 = make_wav("test_48k_dsd64_48kfam.wav", 48_000, 9_600);
        let opts_48 = DspStreamOptions {
            file_path: wav_48.to_string_lossy().to_string(),
            start_sec: 0.0,
            target_rate: 0,
            dsd_mode: Some("dsd64".to_string()),
            dsd_order: 5,
            filter_phase: "precise-linear".to_string(),
            peq_json: None,
            conv_json: None,
            dop: Some(false),
            dsd_48k: Some(true),
            dither: None,
            gain_db: None,
            pcm_bits: None,
            gapless: None,
            dsp_extra_json: None,
        };
        let s48 = generate_audio_stream(&opts_48).expect("48k->DSD64x48 DSF");
        let _ = std::fs::remove_file(wav_48);
        assert_eq!(&s48.data[0..4], b"DSD ");
        assert_eq!(u32::from_le_bytes(s48.data[56..60].try_into().unwrap()), 3_072_000);
    }

    #[test]
    fn test_pace_writer_and_ram_window_reanchor_for_dsd512() {
        let header = vec![0u8; 92];
        let mut win = ProgressiveRamWindow::new(header.clone(), 1024);
        let chunk = vec![0x5Au8; 512];
        win.push_sequential(92, &chunk, 92);
        assert_eq!(win.window_range(), (92, 92 + 512));

        // Simulate reader advancing past window while keep-behind evicts everything in data
        let mut win2 = ProgressiveRamWindow::new(header.clone(), 1024);
        win2.window_start = 10_000_000;
        assert!(win2.data.is_empty());
        win2.push_sequential(20_000_000, &chunk, 20_000_000);
        assert_eq!(win2.window_range(), (20_000_000, 20_000_512));

        // Verify pace_background_writer never sleeps when ahead_secs <= 10.0 even if byte gap > cap
        let is_cancelled = Arc::new(AtomicBool::new(false));
        let session = ProgressiveSession::build(
            "test_pace_dsd512",
            std::env::temp_dir().join("test_pace_dsd512.dsf"),
            "audio/x-dsf",
            100_000_000,
            Arc::new(AtomicU64::new(50_000_000)),
            Arc::new(AtomicBool::new(false)),
            is_cancelled.clone(),
            Arc::new(tokio::sync::Notify::new()),
            header,
            92,
            &[],
            false,
        );
        session.reader_active.store(true, Ordering::Relaxed);
        let t0 = std::time::Instant::now();
        let cancelled = pace_background_writer(&session, 60_000_000, 5.0, t0, 20.0, 11_289_600, 18 * 1024 * 1024, || ());
        assert!(!cancelled);
        assert!(t0.elapsed() < std::time::Duration::from_millis(40), "must not sleep when ahead_secs <= 10s");
    }

    #[test]
    fn test_dac_bits_leave_audio_that_fits_alone() {
        let dir = std::env::temp_dir().join(format!("roo_dac_bits_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = |name: &str, bits: u16| {
            let frames = 44_100u32;
            let frame = bits as u32 / 4;
            let mut out = b"RIFF".to_vec();
            out.extend((36 + frames * frame).to_le_bytes());
            out.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
            out.extend(44_100u32.to_le_bytes());
            out.extend((44_100 * frame).to_le_bytes());
            out.extend((frame as u16).to_le_bytes());
            out.extend(bits.to_le_bytes());
            out.extend(b"data");
            out.extend((frames * frame).to_le_bytes());
            for i in 0..frames {
                let v = (i as f64 * 0.1).sin() * 0.99 * 2f64.powi(bits as i32 - 1);
                let b = (v as i32).to_le_bytes();
                out.extend_from_slice(&b[..bits as usize / 8]);
                out.extend_from_slice(&b[..bits as usize / 8]);
            }
            let path = dir.join(name);
            std::fs::write(&path, out).unwrap();
            path.to_string_lossy().to_string()
        };
        let render = |path: &str, container: u16, dac_bits: u8, gain: Option<f64>| {
            let opts: DspStreamOptions = serde_json::from_value(serde_json::json!({
                "file_path": path, "bits": container, "dither": "tpdf", "gain_db": gain,
                "dsp_extra_json": serde_json::json!({ "dacBits": dac_bits }).to_string(),
            }))
            .unwrap();
            let whole = generate_audio_stream(&opts).unwrap().data[44..].to_vec();
            let token = format!("dac_{container}_{dac_bits}");
            let s = start_progressive_stream(&opts, &token).unwrap();
            let progressive = s.temp_file_path.clone();
            while !s.is_completed.load(Ordering::Acquire) {
                s.record_external_read(s.bytes_written.load(Ordering::Acquire));
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            let progressive = std::fs::read(progressive).unwrap()[44..].to_vec();
            cancel_progressive_stream(&token);
            (whole, progressive)
        };
        // Bits in use at the top of each sample
        let used = |bytes: &[u8], container: u16| {
            let any = bytes.chunks_exact(container as usize / 8).fold(0u32, |any, b| {
                any | b.iter().enumerate().fold(0, |v, (i, b)| v | (*b as u32) << (8 * i))
            });
            container as u32 - any.trailing_zeros()
        };

        let (cd, hires, deep) = (wav("16.wav", 16), wav("24.wav", 24), wav("32.wav", 32));
        for (path, container, dac_bits) in
            [(&hires, 24, 24), (&hires, 24, 32), (&hires, 32, 24), (&hires, 32, 32), (&cd, 24, 16), (&cd, 32, 18), (&deep, 32, 32)]
        {
            assert!(render(path, container, dac_bits, None) == render(path, container, 0, None), "{path} {container} {dac_bits}");
        }
        for (path, container, dac_bits, gain) in
            [(&hires, 24, 16, None), (&hires, 32, 20, None), (&deep, 32, 24, None), (&cd, 24, 16, Some(-3.0)), (&hires, 32, 24, Some(-3.0))]
        {
            let (whole, progressive) = render(path, container, dac_bits, gain);
            assert_eq!((used(&whole, container), used(&progressive, container)), (dac_bits as u32, dac_bits as u32), "{path} {container}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_dac_bits_do_not_apply_to_dsd_output() {
        for format in [serde_json::json!({ "dsd_mode": "dsd256" }), serde_json::json!({ "dop": true })] {
            let mut v = serde_json::json!({ "file_path": "a.dsf", "dsp_extra_json": r#"{"dacBits":16}"# });
            v.as_object_mut().unwrap().extend(format.as_object().unwrap().clone());
            let opts: DspStreamOptions = serde_json::from_value(v).unwrap();
            assert!(has_active_dsp_or_gain(&opts) && !has_active_dsp_or_gain(&without_idle_dac_bits(&opts)));
        }
        // A DSD file that is played as PCM keeps it
        let pcm: DspStreamOptions =
            serde_json::from_value(serde_json::json!({ "file_path": "a.dsf", "dsp_extra_json": r#"{"dacBits":16}"# })).unwrap();
        assert_eq!(parse_dsp_extra(&without_idle_dac_bits(&pcm)).dac_bits, 16);
    }

    #[test]
    fn test_retired_ultrasonic_guard_setting_is_ignored() {
        let opts: DspStreamOptions = serde_json::from_value(serde_json::json!({
            "file_path": "dummy.flac", "ultrasonic_filter": "30k", "ultrasonicFilter": "40k"
        }))
        .unwrap();
        assert!(!has_active_dsp_or_gain(&opts));
        assert!(true_peak_headroom_target(&opts, 96_000).is_none());
    }

    #[test]
    fn test_dsd_source_keeps_headroom() {
        let opts: DspStreamOptions =
            serde_json::from_value(serde_json::json!({ "file_path": "dummy.DSF" })).unwrap();
        assert!(true_peak_headroom_target(&opts, 88_200).is_some());
        let opts: DspStreamOptions =
            serde_json::from_value(serde_json::json!({ "file_path": "dummy.flac" })).unwrap();
        assert!(true_peak_headroom_target(&opts, 88_200).is_none());
    }

    /// Error in dB of a full-scale mix upsampled to DSD, up to 20 kHz, relative to the mix.
    fn full_scale_dsd_error_db(mode: &str, order: u8, filter: &str, extra: Option<&str>) -> f64 {
        const TONES: [(f64, f64); 3] = [(60.0, 0.5), (1000.0, 0.3), (7000.0, 0.2)];
        let rate = 44_100u32;
        let ratio = match mode { "dsd64" => 64usize, "dsd128" => 128, _ => 256 };
        let path = std::env::temp_dir().join(format!(
            "roo_dsd_error_{}_{mode}_{order}_{filter}_{}.wav", std::process::id(), extra.map_or(0, str::len)
        ));
        let mix: Vec<f64> = (0..rate)
            .map(|i| {
                let t = i as f64 * std::f64::consts::TAU / rate as f64;
                TONES.iter().map(|(f, a)| a * (t * f).sin()).sum()
            })
            .collect();
        let max = mix.iter().fold(0.0f64, |m, v| m.max(v.abs()));
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + rate * 6).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 6).to_le_bytes());
        wav.extend_from_slice(&6u16.to_le_bytes());
        wav.extend_from_slice(&24u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(rate * 6).to_le_bytes());
        for v in &mix {
            let q = ((v / max * 8_388_607.0).round() as i32).to_le_bytes();
            wav.extend_from_slice(&q[..3]);
            wav.extend_from_slice(&q[..3]);
        }
        std::fs::write(&path, &wav).unwrap();
        let opts = DspStreamOptions {
            file_path: path.to_string_lossy().to_string(),
            start_sec: 0.0,
            target_rate: 0,
            dsd_mode: Some(mode.to_string()),
            dsd_order: order,
            filter_phase: filter.to_string(),
            peq_json: None,
            conv_json: None,
            dop: Some(false),
            dsd_48k: None,
            dither: None,
            gain_db: None,
            pcm_bits: None,
            gapless: None,
            dsp_extra_json: extra.map(str::to_string),
        };
        let gen = generate_audio_stream(&opts).unwrap();
        std::fs::remove_file(&path).ok();

        // Left channel of the DSF blocks, low-passed at 21 kHz and reduced to 88.2 kHz
        let left: Vec<u8> = gen.data[92..].chunks(8192).flat_map(|b| b[..b.len().min(4096)].iter().copied()).collect();
        let half = 64 * ratio;
        let fc = 21_000.0 / (rate as f64 * ratio as f64);
        let taps: Vec<f64> = (0..2 * half)
            .map(|k| {
                let x = k as f64 - half as f64;
                let sinc = if x == 0.0 { 2.0 * fc } else { (std::f64::consts::TAU * fc * x).sin() / (std::f64::consts::PI * x) };
                let w = std::f64::consts::PI * k as f64 / half as f64;
                sinc * (0.35875 - 0.48829 * w.cos() + 0.14128 * (2.0 * w).cos() - 0.01168 * (3.0 * w).cos())
            })
            .collect();
        // 0.2 s hold a whole number of periods of every tone
        let n = rate as usize * 2 / 5;
        let start = rate as usize * ratio / 4;
        let out: Vec<f64> = (0..n)
            .map(|i| {
                let from = start + i * ratio / 2 - half;
                (0..2 * half)
                    .map(|k| if left[(from + k) >> 3] >> ((from + k) & 7) & 1 == 1 { taps[k] } else { -taps[k] })
                    .sum()
            })
            .collect();
        let mut rest = out.clone();
        let mut signal = 0.0;
        for (f, _) in TONES {
            let angle = |i: usize| i as f64 * f * std::f64::consts::TAU / (2.0 * rate as f64);
            let part = |g: fn(f64) -> f64| out.iter().enumerate().map(|(i, v)| v * g(angle(i))).sum::<f64>() * 2.0 / n as f64;
            let (s, c) = (part(f64::sin), part(f64::cos));
            rest.iter_mut().enumerate().for_each(|(i, v)| *v -= s * angle(i).sin() + c * angle(i).cos());
            signal += (s * s + c * c) / 2.0;
        }
        let mean = rest.iter().sum::<f64>() / n as f64;
        10.0 * (rest.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n as f64 / signal).log10()
    }

    #[test]
    fn test_default_dsd_headroom_avoids_compression_at_full_scale() {
        let default = full_scale_dsd_error_db("dsd128", 7, "precise-linear", None);
        let less = full_scale_dsd_error_db("dsd128", 7, "precise-linear", Some(r#"{"dsdHeadroomDb":-0.5}"#));
        assert!(default < -110.0, "default (-3 dB): {default:.1} dB");
        assert!(less > -60.0, "-0.5 dB: {less:.1} dB");
    }

    #[test]
    fn test_p0_p1_p2_dsp_extra_and_dsd_headroom() {
        // 1. Bit-Perfect bypass when dsp_extra_json only specifies dsdHeadroomDb (no active DSP)
        let mut opts_bp = DspStreamOptions {
            file_path: "dummy.flac".to_string(),
            start_sec: 0.0,
            target_rate: 0,
            dsd_mode: None,
            dsd_order: 5,
            filter_phase: "precise-linear".to_string(),
            peq_json: None,
            conv_json: None,
            dop: Some(false),
            dsd_48k: None,
            dither: None,
            gain_db: None,
            pcm_bits: None,
            gapless: None,
            dsp_extra_json: Some(r#"{"dsdHeadroomDb":-3.0}"#.to_string()),
        };
        assert!(!has_active_dsp_or_gain(&opts_bp));

        // 2. Enabling declip or crossfeed marks DSP active
        opts_bp.dsp_extra_json = Some(r#"{"dsdHeadroomDb":-3.0,"declip":true,"invertR":true}"#.to_string());
        assert!(has_active_dsp_or_gain(&opts_bp));

        // 3. DSD mode automatically scales full-scale signal to -3.0 dBTP (~0.7079)
        opts_bp.dsd_mode = Some("dsd256".to_string());
        opts_bp.dsp_extra_json = Some(r#"{"dsdHeadroomDb":-3.0}"#.to_string());
        let mut l = vec![0.99f64; 64];
        let mut r = vec![-0.99f64; 64];
        apply_true_peak_headroom(&opts_bp, 44100, &mut l, &mut r);
        assert!((l[32] - 0.707945).abs() < 1e-3, "Expected -3 dBTP scaling (~0.708), got {}", l[32]);
    }

    #[test]
    fn test_cross_family_dsd_stage1_always_enabled_for_downsample_rates() {
        // 384 kHz -> 44.1k DSD64 (stage1_rate = 352.8k) must run Stage-1 anti-aliasing instead of bypassing
        let src_rate = 384_000u32;
        let dsd_base = 44_100u32;
        let dsd_multiplier = 64u32;
        let stage1_rate = if dsd_multiplier == 64 && src_rate < dsd_base * 4 {
            dsd_base * 4
        } else {
            dsd_base * 8
        };
        assert_eq!(stage1_rate, 352_800);
        assert!(src_rate != stage1_rate);
        let resampler = StageResampler::build(stage1_rate as f64, src_rate as f64, "gauss-long")
            .expect("384k->352.8k Stage-1 anti-aliasing filter must build cleanly");
        let in_l = vec![0.1f64; 1024];
        let in_r = vec![-0.1f64; 1024];
        let (out_l, out_r) = resampler.upsample_range_stereo(&in_l, &in_r, stage1_rate as f64 / src_rate as f64, 0, 512);
        assert_eq!(out_l.len(), 512);
        assert_eq!(out_r.len(), 512);
    }

    #[test]
    fn test_headroom_setting_lowers_the_level_once() {
        let rate = 44_100u32;
        let render = |name: &str, amp: f64, extra: &str, gain_db: Option<f64>| {
            let path = std::env::temp_dir().join(format!("roo_headroom_{}_{name}.wav", std::process::id()));
            let mut wav = Vec::new();
            let frames = rate as usize;
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&(36 + frames as u32 * 6).to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&2u16.to_le_bytes());
            wav.extend_from_slice(&rate.to_le_bytes());
            wav.extend_from_slice(&(rate * 6).to_le_bytes());
            wav.extend_from_slice(&6u16.to_le_bytes());
            wav.extend_from_slice(&24u16.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&(frames as u32 * 6).to_le_bytes());
            for i in 0..frames {
                let v = amp * (i as f64 * 441.0 * std::f64::consts::TAU / rate as f64).sin();
                let q = ((v * 8_388_607.0).round() as i32).to_le_bytes();
                wav.extend_from_slice(&q[..3]);
                wav.extend_from_slice(&q[..3]);
            }
            std::fs::write(&path, &wav).unwrap();
            let opts: DspStreamOptions = serde_json::from_value(serde_json::json!({
                "filePath": path.to_string_lossy(), "file_path": path.to_string_lossy(),
            }))
            .map(|o: DspStreamOptions| DspStreamOptions {
                dither: Some("none".to_string()),
                gain_db,
                dsp_extra_json: Some(extra.to_string()),
                ..o
            })
            .unwrap();
            let gen = generate_audio_stream(&opts).unwrap();
            std::fs::remove_file(&path).ok();
            let peak = gen.data[44..]
                .chunks_exact(3)
                .map(|b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8).unsigned_abs())
                .max()
                .unwrap();
            20.0 * (peak as f64 / 8_388_607.0).log10()
        };
        let on = r#"{"headroomDb":-3.0}"#;
        assert!((render("a", 0.5, on, None) - (-6.02 - 3.0)).abs() < 0.02);
        // Together with ReplayGain
        assert!((render("b", 0.5, on, Some(-4.0)) - (-6.02 - 7.0)).abs() < 0.02);
        // The room is already there, so the true-peak protection adds nothing
        assert!((render("c", 1.0, on, None) - (-3.0)).abs() < 0.02);
        // Off: untouched
        assert!((render("d", 0.5, r#"{"headroomDb":0.0}"#, None) - (-6.02)).abs() < 0.01);
    }

    #[test]
    fn test_e1_declipper_runs_before_replaygain() {
        let p = std::env::temp_dir().join("test_e1_declipper_rg.wav");
        let rate = 44_100u32;
        let frames = 4410usize;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        let data_size = (frames * 6) as u32;
        wav.extend_from_slice(&((36 + data_size) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 6).to_le_bytes());
        wav.extend_from_slice(&6u16.to_le_bytes());
        wav.extend_from_slice(&24u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_size.to_le_bytes());

        // 1.5 kHz sine boosted to 1.35 and hard-clipped at +-0.999
        for i in 0..frames {
            let phase = i as f64 * 1500.0 * 2.0 * std::f64::consts::PI / rate as f64;
            let raw = (phase.sin() * 1.35).clamp(-0.999, 0.999);
            let q = (raw * 8_388_607.0).round() as i32;
            let b = q.to_le_bytes();
            wav.extend_from_slice(&b[..3]);
            wav.extend_from_slice(&b[..3]);
        }
        std::fs::write(&p, &wav).unwrap();

        let opts = DspStreamOptions {
            file_path: p.to_string_lossy().to_string(),
            start_sec: 0.0,
            target_rate: 0,
            dsd_mode: None,
            dsd_order: 5,
            filter_phase: "gauss".to_string(),
            peq_json: None,
            conv_json: None,
            dop: Some(false),
            dsd_48k: None,
            dither: Some("none".to_string()),
            gain_db: Some(-6.0),
            pcm_bits: Some(24),
            gapless: None,
            dsp_extra_json: Some(r#"{"declip":true}"#.to_string()),
        };

        let gen = generate_audio_stream(&opts).expect("generate audio stream");
        let bytes = &gen.data[44..];
        let mut peak = 0.0f64;
        for f in 0..(bytes.len() / 6) {
            let b = &bytes[f * 6..f * 6 + 3];
            let s = i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8;
            peak = peak.max((s as f64 / 8_388_608.0).abs());
        }
        let _ = std::fs::remove_file(&p);
        assert!(
            peak > 0.52,
            "E1 declipper must run BEFORE -6 dB gain; reconstructed peak={:.4} (un-declipped ceiling ~0.501)",
            peak
        );
    }

    #[test]
    fn test_e2_post_upsample_true_peak_guard() {
        let write_wav = |name: &str, gen_sample: &dyn Fn(usize) -> f64| -> PathBuf {
            let p = std::env::temp_dir().join(name);
            let rate = 44_100u32;
            let frames = 4410usize;
            let mut wav = Vec::new();
            wav.extend_from_slice(b"RIFF");
            let data_size = (frames * 6) as u32;
            wav.extend_from_slice(&((36 + data_size) as u32).to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&2u16.to_le_bytes());
            wav.extend_from_slice(&rate.to_le_bytes());
            wav.extend_from_slice(&(rate * 6).to_le_bytes());
            wav.extend_from_slice(&6u16.to_le_bytes());
            wav.extend_from_slice(&24u16.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&data_size.to_le_bytes());
            for i in 0..frames {
                let q = (gen_sample(i) * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
                let b = q.to_le_bytes();
                wav.extend_from_slice(&b[..3]);
                wav.extend_from_slice(&b[..3]);
            }
            std::fs::write(&p, &wav).unwrap();
            p
        };

        // 1. Full-scale +-0.99 square burst upsampled with sinc-M must stay unclipped <= 1.0
        let p_burst = write_wav("test_e2_burst.wav", &|i| if (i / 4) % 2 == 0 { 0.99 } else { -0.99 });
        let opts_burst = DspStreamOptions {
            file_path: p_burst.to_string_lossy().to_string(),
            start_sec: 0.0,
            target_rate: 176_400,
            dsd_mode: None,
            dsd_order: 5,
            filter_phase: "sinc-m".to_string(),
            peq_json: None,
            conv_json: None,
            dop: Some(false),
            dsd_48k: None,
            dither: Some("none".to_string()),
            gain_db: None,
            pcm_bits: Some(24),
            gapless: None,
            dsp_extra_json: None,
        };
        let gen_burst = generate_audio_stream(&opts_burst).expect("generate burst stream");
        let _ = std::fs::remove_file(&p_burst);
        let max_burst = gen_burst.data[44..]
            .chunks_exact(3)
            .map(|b| ((i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f64 / 8_388_608.0).abs())
            .fold(0.0f64, f64::max);
        assert!(
            max_burst <= 0.992,
            "E2 post-upsample guard must keep steep sinc-M burst unclipped: max_burst={:.5}",
            max_burst
        );

        // 2. -6 dBFS 1 kHz sine upsampled with sinc-M must remain untouched by post-upsample limiter
        let p_sine = write_wav("test_e2_sine.wav", &|i| {
            (i as f64 * 1000.0 * 2.0 * std::f64::consts::PI / 44_100.0).sin() * 0.5
        });
        let opts_sine = DspStreamOptions {
            file_path: p_sine.to_string_lossy().to_string(),
            ..opts_burst
        };
        let gen_sine = generate_audio_stream(&opts_sine).expect("generate sine stream");
        let _ = std::fs::remove_file(&p_sine);
        let sine_samples: Vec<f64> = gen_sine.data[44..]
            .chunks_exact(6)
            .map(|b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f64 / 8_388_608.0)
            .collect();
        let trim = 1024usize;
        let max_sine = sine_samples[trim..sine_samples.len() - trim]
            .iter()
            .map(|v| v.abs())
            .fold(0.0f64, f64::max);
        assert!(
            (max_sine - 0.5).abs() < 0.015,
            "E2 post-upsample guard must leave -6 dBFS sine untouched: max_sine={:.5}",
            max_sine
        );
    }

    #[test]
    fn test_limiter_delay_leaves_no_shift_or_seam_between_batches() {
        let src = 44_100u32;
        let n = 40_000usize;
        // Quiet at first, then loud enough to be limited
        let left: Vec<f64> = (0..n)
            .map(|i| (if i < 20_000 { 0.4 } else { 1.2 }) * (i as f64 * 0.0713).sin())
            .collect();
        let right: Vec<f64> = left.iter().map(|v| -v).collect();
        for target in [44_100u32, 176_400] {
            let ratio = target as f64 / src as f64;
            let res = if target != src {
                StageResampler::build(target as f64, src as f64, "precise-linear")
            } else {
                None
            };
            let total = 30_000 * (target / src) as usize;
            let render = |batches: &[usize], limited: bool| {
                let mut lim = roo_dsp::StereoTruePeakLimiter::new(POST_UPSAMPLE_CEILING, target as f64);
                let mut ditherer = roo_dsp::StereoPcmDitherer::with_sample_rate(target as f64);
                let mut out = Vec::new();
                let mut start = 0;
                for &len in batches {
                    let mut buf = vec![0u8; len * 6];
                    render_pcm_range_helper(
                        &left,
                        &right,
                        res.as_ref(),
                        target,
                        src,
                        ratio,
                        start,
                        start + len,
                        24,
                        24,
                        roo_dsp::DitherType::None,
                        &mut ditherer,
                        limited.then_some(&mut lim),
                        &Seams::default(),
                        0,
                        None,
                        None,
                        &mut buf,
                    );
                    out.extend(buf);
                    start += len;
                }
                out
            };
            let sample = |b: &[u8], i: usize| (i32::from_le_bytes([0, b[i * 6], b[i * 6 + 1], b[i * 6 + 2]]) >> 8) as i64;
            let whole = render(&[total], true);
            let split = render(&[7000, 1, 8192, total - 7000 - 1 - 8192], true);
            let plain = render(&[total], false);
            for i in 0..total {
                assert!((sample(&whole, i) - sample(&split, i)).abs() <= 1, "{target}: seam at {i}");
            }
            for i in 0..total / 2 {
                assert!((sample(&whole, i) - sample(&plain, i)).abs() <= 1, "{target}: shifted at {i}");
            }
        }
    }

    #[test]
    fn test_e6_bit_perfect_passthrough_zero_modification() {
        let p = std::env::temp_dir().join("test_e6_bit_perfect_24bit.wav");
        let rate = 44_100u32;
        let frames = 512usize;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        let data_size = (frames * 6) as u32;
        wav.extend_from_slice(&((36 + data_size) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 6).to_le_bytes());
        wav.extend_from_slice(&6u16.to_le_bytes());
        wav.extend_from_slice(&24u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_size.to_le_bytes());

        let mut expected_bytes = Vec::with_capacity(data_size as usize);
        for i in 0..frames {
            let v = ((i as f64 * 997.0 * 2.0 * std::f64::consts::PI / rate as f64).sin() * 0.7)
                .clamp(-0.99, 0.99);
            let q = (v * 8_388_607.0).round() as i32;
            let b = q.to_le_bytes();
            expected_bytes.extend_from_slice(&b[..3]);
            expected_bytes.extend_from_slice(&b[..3]);
        }
        wav.extend_from_slice(&expected_bytes);
        std::fs::write(&p, &wav).unwrap();

        // Even if caller specifies dither="shibata", bit-perfect path (same rate, 0 DSP/gain) must force zero modification
        let opts = DspStreamOptions {
            file_path: p.to_string_lossy().to_string(),
            start_sec: 0.0,
            target_rate: 0,
            dsd_mode: None,
            dsd_order: 5,
            filter_phase: "gauss".to_string(),
            peq_json: None,
            conv_json: None,
            dop: Some(false),
            dsd_48k: None,
            dither: Some("shibata".to_string()),
            gain_db: None,
            pcm_bits: Some(24),
            gapless: None,
            dsp_extra_json: None,
        };

        let gen = generate_audio_stream(&opts).expect("generate bit-perfect WAV");
        let _ = std::fs::remove_file(&p);
        assert_eq!(gen.data.len(), 44 + expected_bytes.len());
        assert_eq!(
            &gen.data[44..],
            expected_bytes.as_slice(),
            "E6 bit-perfect pass-through altered raw 24-bit PCM bytes"
        );
    }

    #[test]
    fn test_e6_32bit_dsp_default_shibata() {
        let p = std::env::temp_dir().join("test_e6_32bit_dsp_shibata.wav");
        let rate = 48_000u32;
        let frames = 1024usize;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        let data_size = (frames * 6) as u32;
        wav.extend_from_slice(&((36 + data_size) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 6).to_le_bytes());
        wav.extend_from_slice(&6u16.to_le_bytes());
        wav.extend_from_slice(&24u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_size.to_le_bytes());
        for i in 0..frames {
            let v = (i as f64 * 1000.0 * 2.0 * std::f64::consts::PI / rate as f64).sin() * 0.8;
            let q = (v * 8_388_607.0).round() as i32;
            let b = q.to_le_bytes();
            wav.extend_from_slice(&b[..3]);
            wav.extend_from_slice(&b[..3]);
        }
        std::fs::write(&p, &wav).unwrap();

        let opts = DspStreamOptions {
            file_path: p.to_string_lossy().to_string(),
            start_sec: 0.0,
            target_rate: 48_000,
            dsd_mode: None,
            dsd_order: 5,
            filter_phase: "gauss".to_string(),
            peq_json: None,
            conv_json: None,
            dop: Some(false),
            dsd_48k: None,
            dither: None,
            gain_db: Some(-3.0),
            pcm_bits: Some(32),
            gapless: None,
            dsp_extra_json: None,
        };

        assert_eq!(resolve_pcm_dither(&opts, 32, false), DitherType::Shibata);
        let gen = generate_audio_stream(&opts).expect("generate 32-bit DSP WAV");
        let _ = std::fs::remove_file(&p);
        assert_eq!(u16::from_le_bytes([gen.data[34], gen.data[35]]), 32);
        assert_eq!(gen.data.len(), 44 + frames * 8);

        let expected_peak = 0.8 * 10.0f64.powf(-3.0 / 20.0);
        let mut peak = 0.0f64;
        for chunk in gen.data[44..].chunks_exact(4) {
            let s = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            peak = peak.max((s as f64 / 2_147_483_648.0).abs());
        }
        assert!(
            (peak - expected_peak).abs() < 0.01,
            "32-bit -3 dB output peak mismatch: got {:.4}, expected {:.4}",
            peak,
            expected_peak
        );
    }

    #[test]
    fn test_compute_progressive_lead_in_sec() {
        assert_eq!(compute_progressive_lead_in_sec(12.5, false, true, 512), 0.0);
        assert_eq!(compute_progressive_lead_in_sec(0.0, true, true, 512), 0.0);
        assert_eq!(compute_progressive_lead_in_sec(0.0, false, true, 512), 1.4);
        assert_eq!(compute_progressive_lead_in_sec(0.0, false, true, 256), 1.4);
        assert_eq!(compute_progressive_lead_in_sec(0.0, false, true, 64), 1.0);
        assert_eq!(compute_progressive_lead_in_sec(0.0, false, false, 0), 0.8);
    }
}

