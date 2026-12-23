//! Podcast episodes for players that cannot fetch or decode the original themselves. An episode is
//! read, decoded and sent as fast as the player takes it, so its length costs neither memory nor disk.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use roo_decoder::{MediaSource, PullDecoder};
use roo_dsp::{StreamingHermiteResampler, TempoStretcher, VoiceBoost};
use tokio::runtime::Handle;
use tokio::sync::mpsc;

const CHUNK: usize = 32 * 1024;
/// A website that sends nothing for this long is asked again.
const READ_TIMEOUT: Duration = Duration::from_secs(20);
const RETRY_DELAYS_MS: [u64; 5] = [300, 1_000, 2_000, 4_000, 8_000];
/// Reading on is quicker than another request up to this distance.
const READ_ON: u64 = 256 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum OnlineSource {
    Url(String),
    File(PathBuf),
}

#[derive(Debug, Clone, PartialEq)]
pub struct OnlineAudio {
    pub source: OnlineSource,
    pub speed: f64,
    pub voice_boost: bool,
}

#[derive(Debug, Clone)]
pub struct OnlineStreamInfo {
    /// Stereo with 24 bits at this rate, without a header.
    pub rate: u32,
    pub start_sec: f64,
    /// 0 if unknown.
    pub total_sec: f64,
    /// Set when everything up to the end of the episode was handed over.
    pub finished: Arc<AtomicBool>,
}

struct Entry {
    /// Taken by the first request.
    audio: Mutex<Option<Pipeline>>,
    cancelled: Arc<AtomicBool>,
}

static STREAMS: LazyLock<Mutex<HashMap<String, Arc<Entry>>>> = LazyLock::new(Default::default);

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn exists(token: &str) -> bool {
    locked(&STREAMS).contains_key(token)
}

pub(crate) fn cancel(token: &str) {
    let entry = locked(&STREAMS).remove(token);
    if let Some(e) = entry {
        e.cancelled.store(true, Ordering::Relaxed);
    }
}

pub(crate) fn cancel_all() {
    for (_, e) in locked(&STREAMS).drain() {
        e.cancelled.store(true, Ordering::Relaxed);
    }
}

/// Offers an episode once at `/stream/{token}/…`. Blocks while the beginning is fetched, so it must
/// run on a blocking thread of the async runtime.
pub fn register_online_stream(token: &str, audio: &OnlineAudio, start_sec: f64, max_rate: u32) -> Result<OnlineStreamInfo> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let decoder = match &audio.source {
        OnlineSource::File(path) => PullDecoder::open(Box::new(std::fs::File::open(path)?), start_sec, true)?,
        OnlineSource::Url(url) => PullDecoder::open(Box::new(HttpSource::open(url, cancelled.clone())?), start_sec, false)?,
    };
    let finished = Arc::new(AtomicBool::new(false));
    let rate = output_rate(decoder.rate(), max_rate);
    let info = OnlineStreamInfo {
        rate,
        start_sec: decoder.start_sec(),
        total_sec: decoder.duration().unwrap_or(0.0),
        finished: finished.clone(),
    };
    let audio = Pipeline::new(decoder, rate, audio, finished);
    locked(&STREAMS).insert(token.to_string(), Arc::new(Entry { audio: Mutex::new(Some(audio)), cancelled }));
    Ok(info)
}

/// Unchanged where every DAC supports the rate. The low rates of some episodes are not among them.
fn output_rate(rate: u32, max: u32) -> u32 {
    if rate <= max && [44_100, 48_000, 88_200, 96_000].contains(&rate) {
        rate
    } else if rate % 11_025 == 0 {
        44_100
    } else {
        48_000.min(max)
    }
}

struct Pipeline {
    decoder: PullDecoder,
    tempo: Option<TempoStretcher>,
    voice: Option<VoiceBoost>,
    resampler: Option<StreamingHermiteResampler>,
    finished: Arc<AtomicBool>,
    at_end: bool,
    left: Vec<f64>,
    right: Vec<f64>,
}

impl Pipeline {
    fn new(decoder: PullDecoder, rate: u32, audio: &OnlineAudio, finished: Arc<AtomicBool>) -> Self {
        let source_rate = decoder.rate();
        Self {
            tempo: ((audio.speed - 1.0).abs() > 0.001).then(|| TempoStretcher::new(source_rate, audio.speed)),
            voice: audio.voice_boost.then(|| VoiceBoost::new(source_rate)),
            resampler: (source_rate != rate).then(|| StreamingHermiteResampler::new(source_rate, rate)),
            decoder,
            finished,
            at_end: false,
            left: Vec::new(),
            right: Vec::new(),
        }
    }

    /// `None` after the end.
    fn next_chunk(&mut self) -> Result<Option<Bytes>> {
        let mut out = Vec::with_capacity(CHUNK + CHUNK / 2);
        while out.len() < CHUNK && !self.at_end {
            self.left.clear();
            self.right.clear();
            self.at_end = !self.decoder.next(&mut self.left, &mut self.right)?;
            if let Some(t) = self.tempo.as_mut() {
                let (mut l, mut r) = (Vec::new(), Vec::new());
                t.process(&self.left, &self.right, &mut l, &mut r);
                if self.at_end {
                    t.finish(&mut l, &mut r);
                }
                (self.left, self.right) = (l, r);
            }
            if let Some(v) = self.voice.as_mut() {
                v.process(&mut self.left, &mut self.right);
            }
            if let Some(rs) = self.resampler.as_mut() {
                let (mut l, mut r) = (Vec::new(), Vec::new());
                rs.process(&self.left, &self.right, &mut l, &mut r);
                (self.left, self.right) = (l, r);
            }
            for (l, r) in self.left.iter().zip(&self.right) {
                for v in [l, r] {
                    let s = (v * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
                    out.extend_from_slice(&s.to_le_bytes()[..3]);
                }
            }
        }
        Ok((!out.is_empty()).then(|| out.into()))
    }

    fn run(mut self, tx: mpsc::Sender<Bytes>, cancelled: &AtomicBool) {
        loop {
            let mut chunk = match self.next_chunk() {
                Ok(Some(c)) => c,
                Ok(None) => {
                    self.finished.store(true, Ordering::SeqCst);
                    return;
                }
                Err(e) => {
                    if !cancelled.load(Ordering::Relaxed) {
                        tracing::warn!("[Podcast] The episode broke off: {e:#}");
                    }
                    return;
                }
            };
            loop {
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                match tx.try_send(chunk) {
                    Ok(()) => break,
                    Err(mpsc::error::TrySendError::Closed(_)) => return,
                    // The player has enough for now, or is paused
                    Err(mpsc::error::TrySendError::Full(c)) => chunk = c,
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

pub(crate) fn serve(token: &str, method: Method) -> Response {
    if method != Method::GET {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let Some(entry) = locked(&STREAMS).get(token).cloned() else { return StatusCode::NOT_FOUND.into_response() };
    let Some(audio) = locked(&entry.audio).take() else { return StatusCode::CONFLICT.into_response() };
    let (tx, rx) = mpsc::channel(4);
    let cancelled = entry.cancelled.clone();
    if std::thread::Builder::new().name("podcast-stream".into()).spawn(move || audio.run(tx, &cancelled)).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let body = futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|c| (Ok::<_, io::Error>(c), rx)) });
    let mut resp = axum::body::Body::from_stream(body).into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    resp
}

/// Where a website sent the last request. Some insert other advertisements for every request, so the
/// parts of an episode must all come from the same place or they do not fit together.
#[derive(Clone)]
struct Resolved {
    url: String,
    target: String,
    len: u64,
}

static LAST_RESOLVED: Mutex<Option<Resolved>> = Mutex::new(None);

/// A file on a website that is read like a local one.
struct HttpSource {
    runtime: Handle,
    client: reqwest::Client,
    url: String,
    target: Option<String>,
    len: Option<u64>,
    ranges: bool,
    pos: u64,
    /// The running answer and its position. The lock is only for `Sync`.
    body: Mutex<Option<(reqwest::Response, u64)>>,
    buf: Bytes,
    cancelled: Arc<AtomicBool>,
}

enum Failure {
    /// Another try makes no sense.
    Final(String),
    Retry(String),
}

impl HttpSource {
    fn open(url: &str, cancelled: Arc<AtomicBool>) -> Result<Self> {
        if !url.starts_with("http://") && !url.starts_with("https://") {
            bail!("Not a web address");
        }
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::limited(10))
            .user_agent(concat!("rooPlayer/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let known = locked(&LAST_RESOLVED).clone().filter(|r| r.url == url);
        let mut s = Self {
            runtime: Handle::try_current().context("no async runtime")?,
            client,
            url: url.to_string(),
            target: known.as_ref().map(|r| r.target.clone()),
            len: known.as_ref().map(|r| r.len),
            ranges: false,
            pos: 0,
            body: Mutex::new(None),
            buf: Bytes::new(),
            cancelled,
        };
        if known.is_some() {
            if s.request(0).is_ok() {
                return Ok(s);
            }
            // The address was only valid for a while
            (s.target, s.len) = (None, None);
        }
        match s.request(0) {
            Ok(()) => {}
            Err(Failure::Final(e)) => bail!(e),
            Err(Failure::Retry(_)) => {
                std::thread::sleep(Duration::from_millis(500));
                if let Err(Failure::Final(e) | Failure::Retry(e)) = s.request(0) {
                    bail!(e);
                }
            }
        }
        *locked(&LAST_RESOLVED) = match (&s.target, s.len) {
            (Some(target), Some(len)) if s.ranges => Some(Resolved { url: s.url.clone(), target: target.clone(), len }),
            _ => None,
        };
        Ok(s)
    }

    fn body(&mut self) -> &mut Option<(reqwest::Response, u64)> {
        self.body.get_mut().unwrap_or_else(|e| e.into_inner())
    }

    fn request(&mut self, from: u64) -> Result<(), Failure> {
        *self.body() = None;
        self.buf = Bytes::new();
        let request = self
            .client
            .get(self.target.as_deref().unwrap_or(&self.url))
            .header(header::RANGE, format!("bytes={from}-"))
            .header(header::ACCEPT_ENCODING, "identity");
        let resp = self
            .runtime
            .block_on(async { tokio::time::timeout(READ_TIMEOUT, request.send()).await })
            .map_err(|_| Failure::Retry("節目網站沒有回應".to_string()))?
            .map_err(|e| Failure::Retry(format!("無法連線到節目網站：{}", e.without_url())))?;
        let status = resp.status();
        let (at, len) = if status == reqwest::StatusCode::PARTIAL_CONTENT {
            let range = resp.headers().get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()).and_then(parse_content_range);
            let Some((start, total)) = range.filter(|(s, _)| *s == from) else {
                return Err(Failure::Final("節目網站的回應不正確".to_string()));
            };
            self.ranges = true;
            (start, total)
        } else if status == reqwest::StatusCode::OK {
            (0, resp.content_length())
        } else {
            let e = format!("節目網站回應錯誤：{status}");
            let temporary = status.is_server_error() || [408, 429].contains(&status.as_u16());
            return Err(if temporary { Failure::Retry(e) } else { Failure::Final(e) });
        };
        if self.len.is_some() && len.is_some() && len != self.len {
            return Err(Failure::Final("節目檔案的內容已變更".to_string()));
        }
        self.len = self.len.or(len);
        self.target = Some(resp.url().to_string());
        *self.body() = Some((resp, at));
        Ok(())
    }

    /// Data from the current position. Empty at the end.
    fn fetch(&mut self) -> Result<Bytes, Failure> {
        let pos = self.pos;
        let reachable = self.body().as_ref().is_some_and(|(_, at)| *at <= pos && pos - at <= READ_ON);
        if !reachable {
            self.request(pos)?;
        }
        loop {
            let runtime = self.runtime.clone();
            let len = self.len;
            let Some((resp, at)) = self.body().as_mut() else { return Err(Failure::Retry("沒有資料".to_string())) };
            let read = runtime.block_on(async { tokio::time::timeout(READ_TIMEOUT, resp.chunk()).await });
            match read {
                Ok(Ok(Some(mut data))) => {
                    let start = *at;
                    *at += data.len() as u64;
                    if *at > pos {
                        return Ok(data.split_off((pos.saturating_sub(start)) as usize));
                    }
                }
                Ok(Ok(None)) if len.is_none_or(|l| *at >= l) => return Ok(Bytes::new()),
                Ok(Ok(None)) => return Err(Failure::Retry("連線提早結束".to_string())),
                Ok(Err(e)) => return Err(Failure::Retry(e.without_url().to_string())),
                Err(_) => return Err(Failure::Retry("節目網站停止傳送".to_string())),
            }
        }
    }
}

fn parse_content_range(v: &str) -> Option<(u64, Option<u64>)> {
    let (range, total) = v.trim().strip_prefix("bytes")?.trim_start().split_once('/')?;
    Some((range.split_once('-')?.0.trim().parse().ok()?, total.trim().parse().ok()))
}

impl Read for HttpSource {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() || self.len.is_some_and(|l| self.pos >= l) {
            return Ok(0);
        }
        let mut tries = 0;
        while self.buf.is_empty() {
            if self.cancelled.load(Ordering::Relaxed) {
                return Err(io::Error::other("cancelled"));
            }
            match self.fetch() {
                Ok(data) if data.is_empty() => return Ok(0),
                Ok(data) => self.buf = data,
                Err(Failure::Final(e)) => return Err(io::Error::other(e)),
                Err(Failure::Retry(e)) => {
                    let Some(delay) = RETRY_DELAYS_MS.get(tries) else { return Err(io::Error::other(e)) };
                    tracing::info!("[Podcast] {e}, trying again");
                    *self.body() = None;
                    std::thread::sleep(Duration::from_millis(*delay));
                    tries += 1;
                }
            }
        }
        let n = out.len().min(self.buf.len());
        out[..n].copy_from_slice(&self.buf.split_to(n));
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for HttpSource {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self.len.and_then(|l| l.checked_add_signed(d)),
        }
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let ahead = target.checked_sub(self.pos).filter(|d| *d <= self.buf.len() as u64);
        self.buf = ahead.map_or_else(Bytes::new, |d| self.buf.split_off(d as usize));
        self.pos = target;
        Ok(target)
    }
}

impl MediaSource for HttpSource {
    fn is_seekable(&self) -> bool {
        self.ranges && self.len.is_some()
    }

    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::sync::atomic::AtomicUsize;

    const RATE: u32 = 44_100;

    /// Every sample tells its position.
    fn wav(frames: u32) -> Vec<u8> {
        let mut w = Vec::new();
        for part in [&b"RIFF"[..], &(36 + frames * 4).to_le_bytes(), b"WAVEfmt ", &16u32.to_le_bytes(), &1u16.to_le_bytes(), &2u16.to_le_bytes()] {
            w.extend_from_slice(part);
        }
        for part in [&RATE.to_le_bytes()[..], &(RATE * 4).to_le_bytes(), &4u16.to_le_bytes(), &16u16.to_le_bytes(), b"data", &(frames * 4).to_le_bytes()] {
            w.extend_from_slice(part);
        }
        for i in 0..frames {
            w.extend_from_slice(&i.to_le_bytes());
        }
        w
    }

    struct Site {
        url: String,
        requests: Arc<AtomicUsize>,
        bytes: Arc<AtomicUsize>,
    }

    /// A website behind a redirect. Answers end after `cut` bytes, as if the connection broke off.
    fn site(data: Vec<u8>, ranges: bool, cut: usize) -> Site {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (requests, bytes) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let site = Site { url: format!("{base}/episode"), requests: requests.clone(), bytes: bytes.clone() };
        let data = Arc::new(data);
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let (mut socket, data, base) = (socket.unwrap(), data.clone(), base.clone());
                let (requests, bytes) = (requests.clone(), bytes.clone());
                std::thread::spawn(move || {
                    let mut lines = BufReader::new(socket.try_clone().unwrap()).lines().map_while(Result::ok);
                    let first = lines.next().unwrap_or_default();
                    let head: Vec<String> = lines.take_while(|l| !l.is_empty()).collect();
                    if first.contains("/episode") {
                        let _ = write!(socket, "HTTP/1.1 302 Found\r\nLocation: {base}/file\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        return;
                    }
                    requests.fetch_add(1, Ordering::SeqCst);
                    let from = head
                        .iter()
                        .find_map(|l| l.to_lowercase().strip_prefix("range: bytes=").and_then(|r| r.trim_end_matches('-').parse::<usize>().ok()))
                        .filter(|_| ranges)
                        .unwrap_or(0);
                    let len = data.len();
                    let _ = if ranges {
                        write!(socket, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{}/{len}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", len - 1, len - from)
                    } else {
                        write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n")
                    };
                    for part in data[from..from.saturating_add(cut).min(len)].chunks(16 * 1024) {
                        if socket.write_all(part).is_err() {
                            return;
                        }
                        bytes.fetch_add(part.len(), Ordering::SeqCst);
                    }
                });
            }
        });
        site
    }

    fn plain(url: &str) -> OnlineAudio {
        OnlineAudio { source: OnlineSource::Url(url.to_string()), speed: 1.0, voice_boost: false }
    }

    /// The numbers of the frames that a player receives.
    fn received(token: &str) -> Vec<u32> {
        let entry = locked(&STREAMS).get(token).cloned().unwrap();
        let mut audio = locked(&entry.audio).take().unwrap();
        let mut all = Vec::new();
        while let Some(c) = audio.next_chunk().unwrap() {
            all.extend_from_slice(&c);
        }
        cancel(token);
        // 16-bit samples fill the upper two of three bytes
        all.chunks_exact(6).map(|f| u32::from_le_bytes([f[1], f[2], f[4], f[5]])).collect()
    }

    async fn check(token: &'static str, url: String, start: f64, frames: u32) {
        tokio::task::spawn_blocking(move || {
            let info = register_online_stream(token, &plain(&url), start, 192_000).unwrap();
            assert_eq!((info.rate, info.start_sec), (RATE, start));
            assert!((info.total_sec - frames as f64 / RATE as f64).abs() < 0.001);
            let got = received(token);
            let first = (start * RATE as f64) as u32;
            assert_eq!(got.len(), (frames - first) as usize);
            assert!(got.iter().copied().eq(first..frames));
        })
        .await
        .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn episode_is_complete_although_the_connection_breaks_off() {
        let frames = RATE * 20;
        let s = site(wav(frames), true, 1_000_000);
        check("t-broken", s.url, 0.0, frames).await;
        assert!(s.requests.load(Ordering::SeqCst) >= 4);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn start_in_the_middle_does_not_load_what_comes_before() {
        let frames = RATE * 200;
        let s = site(wav(frames), true, usize::MAX);
        check("t-middle", s.url, 190.0, frames).await;
        let bytes = s.bytes.load(Ordering::SeqCst);
        assert!(bytes < 12_000_000, "{bytes} bytes were sent");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn website_without_ranges_works_too() {
        let frames = RATE * 20;
        let s = site(wav(frames), false, usize::MAX);
        check("t-plain", s.url, 12.0, frames).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn other_addresses_and_missing_episodes_are_refused() {
        tokio::task::spawn_blocking(|| {
            for url in ["file:///C:/Windows/win.ini", "C:\\a.mp3", "ftp://example.com/a.mp3"] {
                assert!(register_online_stream("t-bad", &plain(url), 0.0, 48_000).is_err());
            }
            let s = site(b"<html>not audio</html>".repeat(500), true, usize::MAX);
            assert!(register_online_stream("t-bad", &plain(&s.url), 0.0, 48_000).is_err());
            assert!(!exists("t-bad"));
        })
        .await
        .unwrap();
    }

    /// `EPISODE_DIR=… cargo test --release -p roo-streamer real_files -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn real_files_start_quickly_at_any_position() {
        tokio::task::spawn_blocking(|| {
            for file in std::fs::read_dir(std::env::var("EPISODE_DIR").unwrap()).unwrap() {
                let path = file.unwrap().path();
                let s = site(std::fs::read(&path).unwrap(), true, usize::MAX);
                let total = register_online_stream("t-real", &plain(&s.url), 0.0, 192_000).unwrap().total_sec;
                cancel("t-real");
                for start in [0.0, total / 2.0, total - 5.0] {
                    let before = (s.requests.load(Ordering::SeqCst), s.bytes.load(Ordering::SeqCst));
                    let t = std::time::Instant::now();
                    let info = register_online_stream("t-real", &plain(&s.url), start, 192_000).unwrap();
                    let ready = t.elapsed();
                    let entry = locked(&STREAMS).get("t-real").cloned().unwrap();
                    let mut audio = locked(&entry.audio).take().unwrap();
                    let mut frames = 0;
                    while let Some(c) = audio.next_chunk().unwrap() {
                        frames += c.len() / 6;
                        if start < total - 10.0 && frames > info.rate as usize * 10 {
                            break;
                        }
                    }
                    println!(
                        "{:?} {total:.1}s @{start:.1}: start {:.3}, {} Hz, ready in {ready:?}, {} requests, {} KB, {:.2} s heard",
                        path.file_name().unwrap(), info.start_sec, info.rate,
                        s.requests.load(Ordering::SeqCst) - before.0, (s.bytes.load(Ordering::SeqCst) - before.1) / 1024,
                        frames as f64 / info.rate as f64,
                    );
                    cancel("t-real");
                }
            }
        })
        .await
        .unwrap();
    }

    #[test]
    fn low_rates_are_raised_to_one_that_every_dac_has() {
        let all = [(44_100, 192_000), (48_000, 192_000), (22_050, 192_000), (24_000, 192_000), (16_000, 48_000), (96_000, 48_000)];
        assert_eq!(all.map(|(r, m)| output_rate(r, m)), [44_100, 48_000, 44_100, 48_000, 48_000, 48_000]);
    }
}
