//! Appears to rooPlayer's own SlimProto server as a player, and passes everything on to a receiver.
//! This way each source, DSP option and queue function works without knowing about the receiver.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::discovery::Found;
use crate::session::{error_text, Format, Session, Snapshot, FRAME, UNITY};
use crate::wire::State;

const TICK: Duration = Duration::from_millis(20);
/// How often the program is told how well the audio gets there.
const REPORT: Duration = Duration::from_secs(1);
/// The receiver becomes free for other computers after this time without playback.
const RELEASE: Duration = Duration::from_secs(30);

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Pcm { rate: u32, bytes: usize },
    Dsf,
}

#[derive(Debug, Clone)]
struct Start {
    kind: Kind,
    /// What to collect before the first sample is played.
    start_ms: u32,
    live: bool,
    port: u16,
    request: Vec<u8>,
    /// For the display of the receiver, if the start came with it.
    song: Option<Value>,
}

struct Track {
    /// Stream of the receiver and first frame in it.
    stream: u32,
    first: u64,
    rate: u32,
    live: bool,
    sounding: bool,
    /// It was announced with the start, so messages about live sources are not about it.
    own_song: bool,
}

enum Report {
    Connected,
    Began(Track),
    /// All audio was handed over. The reason is that of the DSCO message, 0 for a complete track.
    Done { reason: u8 },
    Failed(String),
}

struct Shared {
    session: Mutex<Option<Arc<Session>>>,
    gain: Mutex<u32>,
    /// What a live source plays, and since when that is known.
    live_song: Mutex<Option<(Value, Instant)>>,
    /// What can be pressed on the receiver.
    controls: Mutex<Vec<String>>,
}

fn pcm_rate(code: u8) -> Option<u32> {
    Some(match code {
        b'3' => 44_100,
        b'4' => 48_000,
        b'2' => 32_000,
        b'9' => 96_000,
        b':' => 88_200,
        b';' => 176_400,
        b'<' => 192_000,
        b'=' => 352_800,
        b'>' => 384_000,
        b'@' => 705_600,
        b'A' => 768_000,
        b'1' => 22_050,
        b'8' => 24_000,
        _ => return None,
    })
}

fn parse_start(d: &[u8]) -> Result<Start> {
    if d.len() < 24 {
        bail!("start message is too short");
    }
    let kind = match d[2] {
        b'p' => Kind::Pcm { rate: pcm_rate(d[4]).context("rate")?, bytes: (d[3].wrapping_sub(b'0') as usize + 1).clamp(2, 4) },
        b'd' => Kind::Dsf,
        other => bail!("format {other}"),
    };
    let request = d[24..].to_vec();
    let text = String::from_utf8_lossy(&request);
    let live = text.split_whitespace().nth(1).is_some_and(|p| !p.starts_with("/stream/"));
    Ok(Start { kind, start_ms: d[12] as u32 * 100, live, port: u16::from_be_bytes([d[18], d[19]]), request, song: None })
}

/// Reads whole frames of 32-bit samples, or of 32 bits of DSD.
struct Source<R> {
    input: R,
    kind: Kind,
    lsb_first: bool,
    block: usize,
    /// DSD bytes per channel that are left.
    left: u64,
}

impl<R: Read> Source<R> {
    fn open(mut input: R, kind: Kind) -> Result<(Self, Format, u16)> {
        match kind {
            Kind::Pcm { rate, bytes } => {
                Ok((Self { input, kind, lsb_first: false, block: 0, left: 0 }, Format { dsd: false, rate }, bytes as u16 * 8))
            }
            Kind::Dsf => {
                let mut h = [0u8; 92];
                input.read_exact(&mut h)?;
                let u32_at = |i: usize| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
                if &h[..4] != b"DSD " || &h[80..84] != b"data" || u32_at(52) != 2 {
                    bail!("not a stereo DSF stream");
                }
                let samples = u32_at(64) as u64 | (u32_at(68) as u64) << 32;
                let block = u32_at(72) as usize;
                if !(4..=1 << 20).contains(&block) || block % 4 != 0 {
                    bail!("block size {block}");
                }
                let source = Self { input, kind, lsb_first: u32_at(60) == 1, block, left: samples.div_ceil(8) };
                Ok((source, Format { dsd: true, rate: u32_at(56) }, 1))
            }
        }
    }

    /// `false` at the end. An interrupted transfer is an error.
    fn next(&mut self, out: &mut Vec<u8>) -> std::io::Result<bool> {
        out.clear();
        match self.kind {
            Kind::Pcm { bytes, .. } => {
                let mut buf = [0u8; 12 * 1024];
                let frame = bytes * 2;
                let mut n = 0;
                loop {
                    let k = self.input.read(&mut buf[n..])?;
                    n += k;
                    if k == 0 || n % frame == 0 {
                        break;
                    }
                }
                for s in buf[..n / frame * frame].chunks_exact(bytes) {
                    let mut v = [0u8; 4];
                    v[4 - bytes..].copy_from_slice(s);
                    out.extend_from_slice(&v);
                }
                Ok(!out.is_empty())
            }
            Kind::Dsf => {
                if self.left == 0 {
                    return Ok(false);
                }
                let mut buf = vec![0u8; self.block * 2];
                let mut n = 0;
                while n < buf.len() {
                    let k = self.input.read(&mut buf[n..])?;
                    if k == 0 {
                        break;
                    }
                    n += k;
                }
                if n < buf.len() {
                    // Without the second half there is no right channel
                    return if n == 0 && self.left > u32::MAX as u64 { Ok(false) } else { Err(std::io::ErrorKind::UnexpectedEof.into()) };
                }
                let valid = self.left.min(self.block as u64) as usize;
                self.left -= valid as u64;
                if self.lsb_first {
                    buf.iter_mut().for_each(|b| *b = b.reverse_bits());
                }
                let (l, r) = buf.split_at_mut(self.block);
                l[valid..].fill(0x69);
                r[valid..].fill(0x69);
                let used = valid.div_ceil(4) * 4;
                for (a, b) in l[..used].chunks_exact(4).zip(r[..used].chunks_exact(4)) {
                    out.extend_from_slice(a);
                    out.extend_from_slice(b);
                }
                Ok(true)
            }
        }
    }
}

struct Fetcher {
    found: Found,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    reports: mpsc::Sender<Report>,
}

impl Fetcher {
    fn session(&self) -> Result<Arc<Session>> {
        let mut s = locked(&self.shared.session);
        if let Some(s) = s.as_ref().filter(|s| !s.is_lost()) {
            return Ok(s.clone());
        }
        let host = std::env::var("COMPUTERNAME").unwrap_or_default();
        let new = Arc::new(Session::connect(self.found.address, format!("rooPlayer {host}").trim())?);
        new.set_gain(*locked(&self.shared.gain));
        new.set_controls(&locked(&self.shared.controls));
        *s = Some(new.clone());
        Ok(new)
    }

    /// Plays one track after the other until it is stopped.
    fn run(self, starts: mpsc::Receiver<Start>) {
        let mut open: Option<(u32, Format)> = None;
        while let Ok(start) = starts.recv() {
            if self.stop.load(Ordering::SeqCst) {
                return;
            }
            let reason = match self.play(&start, &mut open) {
                Ok(()) => 0,
                Err(e) if e.is::<std::io::Error>() => {
                    tracing::warn!("[RooBridge] the audio broke off: {e}");
                    2
                }
                Err(e) => {
                    let _ = self.reports.send(Report::Failed(e.to_string()));
                    return;
                }
            };
            if self.stop.load(Ordering::SeqCst) {
                return;
            }
            if let (Some((id, _)), Some(s)) = (open, locked(&self.shared.session).clone()) {
                s.set_end(id, true);
            }
            let _ = self.reports.send(Report::Done { reason });
        }
    }

    fn play(&self, start: &Start, open: &mut Option<(u32, Format)>) -> Result<()> {
        let mut http = TcpStream::connect(("127.0.0.1", start.port))?;
        http.set_read_timeout(Some(Duration::from_millis(500)))?;
        http.write_all(&start.request)?;
        let mut input = BufReader::with_capacity(256 * 1024, Patient { socket: http, stop: self.stop.clone() });
        let mut line = String::new();
        input.read_line(&mut line)?;
        if !matches!(line.split_whitespace().nth(1), Some("200" | "206")) {
            return Err(std::io::Error::other(format!("answer {}", line.trim())).into());
        }
        while input.read_line(&mut line)? > 2 {}
        let _ = self.reports.send(Report::Connected);
        let (mut source, format, bits) = Source::open(input, start.kind)?;

        let session = self.session()?;
        let goes_on = match *open {
            Some((id, f)) if f == format && !start.live => session.set_end(id, false).then_some(id),
            _ => None,
        };
        let id = match goes_on {
            Some(id) => id,
            None => {
                if let Some((id, _)) = *open {
                    // The rest of the track before is played first
                    while session.snapshot(id).is_some_and(|s| !s.ended && s.failed.is_none()) {
                        if self.stop.load(Ordering::SeqCst) {
                            return Ok(());
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                let id = session.open(format, bits, start.start_ms, start.live.then_some(start.start_ms.max(200)))?;
                *open = Some((id, format));
                id
            }
        };
        let first = session.snapshot(id).map_or(0, |s| s.written);
        match (&start.song, &*locked(&self.shared.live_song)) {
            (Some(song), _) => session.show(id, Some(first), song),
            (None, Some((song, since))) => {
                let mut song = song.clone();
                let ms = since.elapsed().as_secs_f64() * 1000.0 * song["speed"].as_f64().unwrap_or(1.0);
                song["position_ms"] = json!(song["position_ms"].as_i64().unwrap_or(0) + ms as i64);
                session.show(id, Some(first), &song);
            }
            _ => {}
        }
        let own_song = start.song.is_some();
        let _ = self.reports.send(Report::Began(Track { stream: id, first, rate: format.frame_rate(), live: start.live, sounding: false, own_song }));
        let mut frames = Vec::new();
        while source.next(&mut frames)? {
            debug_assert_eq!(frames.len() % FRAME, 0);
            if !session.write(id, &frames, &self.stop) {
                if self.stop.load(Ordering::SeqCst) {
                    return Ok(());
                }
                bail!("{}", session.snapshot(id).and_then(|s| s.failed).unwrap_or_else(|| error_text("connection")));
            }
        }
        Ok(())
    }
}

/// Keeps waiting for a slow source, but not after a stop.
struct Patient {
    socket: TcpStream,
    stop: Arc<AtomicBool>,
}

impl Read for Patient {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let began = Instant::now();
        loop {
            match self.socket.read(buf) {
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    if self.stop.load(Ordering::SeqCst) || began.elapsed() > Duration::from_secs(30) {
                        return Err(e);
                    }
                }
                other => return other,
            }
        }
    }
}

/// One queue of tracks. A stop ends it, and the next start begins another one.
struct Run {
    starts: mpsc::Sender<Start>,
    reports: mpsc::Receiver<Report>,
    stop: Arc<AtomicBool>,
}

pub struct Player {
    found: Found,
    shared: Arc<Shared>,
    socket: TcpStream,
    run: Option<Run>,
    tracks: VecDeque<Track>,
    /// Tracks that were asked for and are not handed over completely.
    pending: usize,
    pause_until: Option<Instant>,
    paused: bool,
    underruns: u32,
    ended: bool,
    last_used: Instant,
    reported: Option<Instant>,
    /// For the next start.
    announced: Option<Value>,
}

impl Player {
    fn send(&mut self, opcode: &[u8; 4], data: &[u8]) -> Result<()> {
        let mut m = opcode.to_vec();
        m.extend_from_slice(&(data.len() as u32).to_be_bytes());
        m.extend_from_slice(data);
        self.socket.write_all(&m)?;
        Ok(())
    }

    fn session(&self) -> Option<Arc<Session>> {
        locked(&self.shared.session).clone()
    }

    fn current(&self) -> Option<(&Track, Snapshot)> {
        let t = self.tracks.front()?;
        Some((t, self.session()?.snapshot(t.stream)?))
    }

    fn stat(&mut self, event: &[u8; 4]) -> Result<()> {
        let (elapsed, buffered) = self.current().map_or((0, 0), |(t, s)| {
            let elapsed = s.played.saturating_sub(t.first) * 1000 / t.rate as u64;
            (elapsed as u32, s.written.saturating_sub(s.played))
        });
        let mut d = [0u8; 53];
        d[..4].copy_from_slice(event);
        d[33..37].copy_from_slice(&((buffered * FRAME as u64).min(u32::MAX as u64) as u32).to_be_bytes());
        d[43..47].copy_from_slice(&elapsed.to_be_bytes());
        self.send(b"STAT", &d)
    }

    fn halt(&mut self) {
        if let Some(r) = self.run.take() {
            r.stop.store(true, Ordering::SeqCst);
        }
        if let Some(s) = self.session() {
            s.close();
        }
        self.tracks.clear();
        self.pending = 0;
        self.pause_until = None;
        self.paused = false;
        self.underruns = 0;
        self.ended = false;
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if let (Some(t), Some(s)) = (self.tracks.front(), self.session()) {
            s.pause(t.stream, paused);
        }
    }

    fn start(&mut self, d: &[u8]) -> Result<()> {
        let song = self.announced.take();
        let start = Start { song, ..parse_start(d)? };
        self.last_used = Instant::now();
        self.pending += 1;
        if self.run.is_none() {
            let (starts, rx) = mpsc::channel();
            let (tx, reports) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let f = Fetcher { found: self.found.clone(), shared: self.shared.clone(), stop: stop.clone(), reports: tx };
            std::thread::Builder::new().name("bridge-fetch".into()).spawn(move || f.run(rx))?;
            self.run = Some(Run { starts, reports, stop });
        }
        if let Some(r) = &self.run {
            let _ = r.starts.send(start);
        }
        Ok(())
    }

    fn on_message(&mut self, m: &[u8]) -> Result<()> {
        let (op, d) = m.split_at(4);
        match op {
            b"strm" => match d.first() {
                Some(b's') => {
                    if let Err(e) = self.start(d) {
                        tracing::warn!("[RooBridge] {e}");
                        self.stat(b"STMc")?;
                        self.stat(b"STMn")?;
                    }
                }
                Some(b'q' | b'f') => {
                    self.halt();
                    self.stat(b"STMf")?;
                }
                Some(b'p') => {
                    let ms = d.get(14..18).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
                    self.set_paused(true);
                    self.pause_until = (ms > 0).then(|| Instant::now() + Duration::from_millis(ms as u64));
                    if ms == 0 {
                        self.stat(b"STMp")?;
                    }
                }
                Some(b'u') => {
                    self.pause_until = None;
                    self.set_paused(false);
                    self.stat(b"STMr")?;
                }
                Some(b't') => self.stat(b"STMt")?,
                _ => {}
            },
            b"setd" if d == [0] => {
                let mut answer = vec![0];
                answer.extend_from_slice(self.found.name.as_bytes());
                answer.push(0);
                self.send(b"SETD", &answer)?;
            }
            b"rbnp" => self.announced = serde_json::from_slice(d).ok(),
            b"rbnl" => {
                let Ok(song) = serde_json::from_slice::<Value>(d) else { return Ok(()) };
                if let (Some(t), Some(s)) = (self.tracks.back().filter(|t| !t.own_song), self.session()) {
                    s.show(t.stream, None, &song);
                }
                *locked(&self.shared.live_song) = Some((song, Instant::now()));
            }
            b"rbct" => {
                let Ok(actions) = serde_json::from_slice::<Vec<String>>(d) else { return Ok(()) };
                *locked(&self.shared.controls) = actions.clone();
                if let Some(s) = self.session() {
                    s.set_controls(&actions);
                }
            }
            b"rbbf" => {
                if let (Ok(change), Some(s)) = (serde_json::from_slice::<Value>(d), self.session()) {
                    s.set_buffer(&change);
                    // The answer shall not wait for its turn
                    self.reported = self.reported.and_then(|t| t.checked_sub(REPORT * 3 / 4));
                }
            }
            b"audg" => {
                if let Some(g) = d.get(10..14) {
                    let gain = u32::from_be_bytes([g[0], g[1], g[2], g[3]]).min(UNITY);
                    *locked(&self.shared.gain) = gain;
                    if let Some(s) = self.session() {
                        s.set_gain(gain);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn fail(&mut self, text: &str) -> Result<()> {
        tracing::warn!("[RooBridge] {}: {text}", self.found.name);
        self.halt();
        self.send(b"RBER", text.as_bytes())
    }

    /// `null` when playing has ended.
    fn report_quality(&mut self) -> Result<()> {
        if self.reported.is_some_and(|t| t.elapsed() < REPORT) {
            return Ok(());
        }
        let quality = self.session().and_then(|s| s.quality());
        if quality.is_none() && (self.reported.is_none() || self.run.is_some()) {
            return Ok(());
        }
        self.reported = quality.is_some().then(Instant::now);
        self.send(b"RBLK", json!(quality).to_string().as_bytes())
    }

    fn tick(&mut self) -> Result<()> {
        if self.pause_until.is_some_and(|t| Instant::now() >= t) {
            self.pause_until = None;
            self.set_paused(false);
        }
        while let Some(action) = self.session().and_then(|s| s.take_pressed()) {
            self.send(b"RBCT", action.as_bytes())?;
        }
        self.report_quality()?;
        while let Some(report) = self.run.as_ref().and_then(|r| r.reports.try_recv().ok()) {
            match report {
                Report::Connected => self.stat(b"STMc")?,
                Report::Began(t) => {
                    self.ended = false;
                    self.tracks.push_back(t);
                    if self.paused {
                        self.set_paused(true);
                    }
                }
                Report::Done { reason } => {
                    self.pending = self.pending.saturating_sub(1);
                    self.send(b"DSCO", &[reason])?;
                    self.stat(b"STMd")?;
                }
                Report::Failed(text) => return self.fail(&text),
            }
        }
        if self.tracks.is_empty() && self.run.is_none() {
            if self.last_used.elapsed() > RELEASE {
                *locked(&self.shared.session) = None;
            }
            return Ok(());
        }
        self.last_used = Instant::now();
        // The next track sounds as soon as its first frame was played
        if let (Some(next), Some(s)) = (self.tracks.get(1), self.session()) {
            let began = s.snapshot(next.stream).is_some_and(|s| s.played >= next.first && (next.first > 0 || s.played > 0));
            if began {
                self.tracks.pop_front();
            }
        }
        let Some((t, s)) = self.current().map(|(t, s)| ((t.sounding, t.live, t.first), s)) else { return Ok(()) };
        if let Some(text) = s.failed {
            return self.fail(&text);
        }
        if !t.0 && (s.played > t.2 || s.state == State::Playing || s.ended) {
            if let Some(t) = self.tracks.front_mut() {
                t.sounding = true;
            }
            self.stat(b"STMs")?;
        }
        if s.underruns > self.underruns {
            tracing::warn!("[RooBridge] {}: the buffer ran dry", self.found.name);
            self.underruns = s.underruns;
            if t.1 {
                self.stat(b"STMo")?;
            }
        }
        if s.ended && self.pending == 0 && self.tracks.len() == 1 && !self.ended {
            self.ended = true;
            self.stat(b"STMu")?;
        }
        Ok(())
    }

    pub fn is_idle(&self) -> bool {
        self.run.is_none()
    }
}

/// Stays connected to the SlimProto server on this computer until `quit`, or until `current` gives
/// another description of the receiver while nothing is playing.
pub fn serve(found: Found, server: u16, quit: &AtomicBool, current: impl Fn() -> Option<Found>) -> Result<()> {
    let socket = TcpStream::connect(("127.0.0.1", server))?;
    socket.set_nodelay(true)?;
    let mac: Vec<u8> = found.id.split(':').filter_map(|p| u8::from_str_radix(p, 16).ok()).collect();
    let mut hello = vec![12, 0];
    hello.extend_from_slice(&mac);
    hello.extend_from_slice(&[0; 28]);
    let dsd = if found.max_dsd_rate > 0 { "dsf,dff," } else { "" };
    // Without a DAC the device is still shown, and playing tells what is wrong
    let rate = if found.max_pcm_rate > 0 { found.max_pcm_rate } else { 192_000 };
    hello.extend_from_slice(format!("Model=rooNAA,ModelName=rooNAA,MaxSampleRate={rate},MaxDsdRate={},Address={},{dsd}pcm", found.max_dsd_rate, found.address.ip()).as_bytes());

    let mut reader = socket.try_clone()?;
    let (tx, messages) = mpsc::channel();
    std::thread::Builder::new().name("bridge-player".into()).spawn(move || loop {
        let mut len = [0u8; 2];
        if reader.read_exact(&mut len).is_err() {
            return;
        }
        let mut m = vec![0u8; u16::from_be_bytes(len) as usize];
        if m.len() < 4 || reader.read_exact(&mut m).is_err() || tx.send(m).is_err() {
            return;
        }
    })?;
    let mut player = Player {
        found: found.clone(),
        shared: Arc::new(Shared { session: Mutex::new(None), gain: Mutex::new(UNITY), live_song: Mutex::new(None), controls: Default::default() }),
        socket,
        run: None,
        tracks: VecDeque::new(),
        pending: 0,
        pause_until: None,
        paused: false,
        underruns: 0,
        ended: false,
        last_used: Instant::now(),
        reported: None,
        announced: None,
    };
    player.send(b"HELO", &hello)?;
    let result = (|| {
        while !quit.load(Ordering::SeqCst) {
            match messages.recv_timeout(TICK) {
                Ok(m) => player.on_message(&m)?,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => bail!("the server closed the connection"),
            }
            player.tick()?;
            if player.is_idle() && current().as_ref() != Some(&found) {
                break;
            }
        }
        Ok(())
    })();
    player.halt();
    let _ = player.socket.shutdown(Shutdown::Both);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsf_blocks_become_frames_with_the_oldest_bit_first() {
        let mut f = b"DSD ".to_vec();
        f.resize(92, 0);
        f[52..56].copy_from_slice(&2u32.to_le_bytes());
        f[56..60].copy_from_slice(&2_822_400u32.to_le_bytes());
        f[60..64].copy_from_slice(&1u32.to_le_bytes());
        f[64..72].copy_from_slice(&80u64.to_le_bytes());
        f[72..76].copy_from_slice(&8u32.to_le_bytes());
        f[80..84].copy_from_slice(b"data");
        // Ten bytes of each channel in blocks of eight
        f.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88]);
        f.extend_from_slice(&[9, 10, 0, 0, 0, 0, 0, 0, 0x89, 0x8A, 0, 0, 0, 0, 0, 0]);
        let (mut s, format, _) = Source::open(&f[..], Kind::Dsf).unwrap();
        assert_eq!(format, Format { dsd: true, rate: 2_822_400 });
        let mut all = Vec::new();
        let mut out = Vec::new();
        while s.next(&mut out).unwrap() {
            all.extend_from_slice(&out);
        }
        let r = |v: [u8; 4]| v.map(u8::reverse_bits);
        let want = [r([1, 2, 3, 4]), r([0x81, 0x82, 0x83, 0x84]), r([5, 6, 7, 8]), r([0x85, 0x86, 0x87, 0x88])].concat();
        assert_eq!(all[..16], want);
        assert_eq!(all[16..], [0x90, 0x50, 0x69, 0x69, 0x91, 0x51, 0x69, 0x69]);
    }
}
