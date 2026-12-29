//! The connection to one receiver: opens streams and sends their audio at an even pace.
//!
//! The DAC's clock is the master. The receiver reports what it has played, and the interval between
//! packets is adjusted so that its buffer stays at the same level. The samples are never changed.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::clock::{self, Waiter};
use crate::transport::{Pacing, Timing, Transport};
use crate::wifi::{self, Radio};
use crate::wire::{self, Header, State, Status};

const ANSWER_TIMEOUT: Duration = Duration::from_secs(4);
/// The answer also tells how good the network of the receiver is, which is shown live.
const PING: Duration = Duration::from_secs(1);
const SILENCE: Duration = Duration::from_secs(7);
/// The receiver keeps a stream this long for a sender that lost the connection, and a bit more.
const RECONNECT: Duration = Duration::from_secs(12);
/// Full volume, which changes nothing.
pub(crate) const UNITY: u32 = 65536;
/// From silence to full volume.
const RAMP_S: f64 = 0.01;
const DSD_SILENCE: u8 = 0x69;
/// Audio kept for sending again, beyond the longest buffer.
const HISTORY_MS: u64 = 6500;
/// Audio taken from the source ahead of time.
const AHEAD_MS: u64 = 1000;
const RESEND_AGAIN: Duration = Duration::from_millis(4);
/// Audio the sending thread holds itself. While it has some, no other thread can make it wait.
const IN_HAND: f64 = 0.012;

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub dsd: bool,
    /// For DSD the bit rate.
    pub rate: u32,
}

/// What can be pressed on the page of the receiver.
pub const CONTROLS: [&str; 4] = ["previous", "play", "pause", "next"];

/// Two channels of 32 bits: PCM little-endian, or DSD with the oldest bit first.
pub const FRAME: usize = 8;

impl Format {
    pub fn frame_rate(&self) -> u32 {
        if self.dsd { self.rate / 32 } else { self.rate }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub state: State,
    /// Frames heard by now.
    pub played: u64,
    pub written: u64,
    pub sent: u64,
    pub underruns: u32,
    pub ended: bool,
    pub failed: Option<String>,
    /// Difference between the clocks that the pace makes up for, in millionths.
    pub drift_ppm: f64,
}

struct Out {
    id: u32,
    rate: f64,
    ring: Vec<u8>,
    cap: u64,
    written: u64,
    /// Handed to the sending thread.
    taken: u64,
    /// Really sent. Only the sending thread changes it, without the lock.
    sent: Arc<AtomicU64>,
    /// The receiver has everything before this.
    acked: u64,
    end: Option<u64>,
    paused: bool,
    capacity: u64,
    /// Nothing is sent before this much is there.
    hold: u64,
    not_before: Instant,
    /// What the receiver should hold, if less than set there.
    target_ms: Option<u32>,
    status: Status,
    played_at: Instant,
    /// The least audio the receiver had since this was last asked for, in frames.
    lowest: Option<f64>,
    /// The buffer was full once. While it fills up, only the present level counts.
    filled: bool,
    ended: bool,
    failed: Option<String>,
    resend: VecDeque<(u64, u32)>,
    asked: Vec<(u64, Instant)>,
    error_avg: f64,
    drift: f64,
    steered_at: Option<Instant>,
    format: Format,
    bits: u16,
    /// The volume at the last frame that was taken over, 16.16 fixed point.
    gain: u32,
    /// What the receiver answered: how the DAC gets the audio.
    opened: Value,
    /// What the receiver was told to show, to tell it again after an interruption.
    songs: Vec<Value>,
}

impl Out {
    fn new(id: u32, rate: u64, cap: u64, capacity: u64) -> Self {
        let now = Instant::now();
        Self {
            id,
            rate: rate as f64,
            ring: vec![0; cap as usize * FRAME],
            cap,
            written: 0,
            taken: 0,
            sent: Default::default(),
            acked: 0,
            end: None,
            paused: false,
            capacity,
            hold: 0,
            not_before: now,
            target_ms: None,
            status: Status::default(),
            played_at: now,
            lowest: None,
            filled: false,
            ended: false,
            failed: None,
            resend: VecDeque::new(),
            asked: Vec::new(),
            error_avg: 0.0,
            drift: 0.0,
            steered_at: None,
            format: Format { dsd: false, rate: rate as u32 },
            bits: 0,
            gain: UNITY,
            opened: Value::Null,
            songs: Vec::new(),
        }
    }

    fn sent(&self) -> u64 {
        self.sent.load(Ordering::Acquire)
    }

    fn played_now(&self, now: Instant) -> f64 {
        let since = if self.status.state == State::Playing { now.saturating_duration_since(self.played_at).as_secs_f64().min(0.5) } else { 0.0 };
        (self.status.played as f64 + since * self.rate).min(self.sent() as f64)
    }

    fn target(&self, t: &Transport) -> f64 {
        let ms = self.target_ms.map_or(t.buffer_ms, |m| m.min(t.buffer_ms));
        (ms as f64 / 1000.0 * self.rate).min(self.capacity as f64 * 0.8)
    }

    /// Moves the volume of the next frames to `goal`, in steps too small to be heard. The receiver only
    /// puts out what it gets, and a frame that is sent again is the same as before. DSD can only be
    /// muted.
    fn adjust(&mut self, from: u64, frames: usize, goal: u32) {
        if from == 0 {
            self.gain = goal;
        }
        if self.gain == UNITY && goal == UNITY {
            return;
        }
        let step = ((UNITY as f64 / (self.rate * RAMP_S)) as u32).max(1);
        for i in 0..frames as u64 {
            self.gain = if self.gain < goal { (self.gain + step).min(goal) } else { self.gain.saturating_sub(step).max(goal) };
            let at = ((from + i) % self.cap) as usize * FRAME;
            for sample in self.ring[at..at + FRAME].chunks_exact_mut(4) {
                let value = if !self.format.dsd {
                    let v = i32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]) as i64;
                    (((v * self.gain as i64 + 32768) >> 16) as i32).to_le_bytes()
                } else if goal == 0 {
                    [DSD_SILENCE; 4]
                } else {
                    continue;
                };
                sample.copy_from_slice(&value);
            }
        }
    }

    fn copy(&self, from: u64, frames: usize, out: &mut Vec<u8>) {
        out.clear();
        let mut at = (from % self.cap) as usize * FRAME;
        let mut left = frames * FRAME;
        while left > 0 {
            let n = left.min(self.ring.len() - at);
            out.extend_from_slice(&self.ring[at..at + n]);
            left -= n;
            at = 0;
        }
    }

    fn on_status(&mut self, s: Status, t: &Transport, now: Instant) {
        let age = Duration::from_micros(s.now_us.saturating_sub(s.played_at_us).min(500_000));
        self.played_at = now.checked_sub(age).unwrap_or(now);
        self.acked = self.acked.max(s.contiguous.min(self.sent()));
        self.asked.retain(|a| now.duration_since(a.1) < RESEND_AGAIN);
        for &(start, frames) in &s.missing {
            let end = (start + frames as u64).min(self.sent());
            if start < self.acked || start >= end || self.asked.iter().any(|a| a.0 == start) {
                continue;
            }
            self.asked.push((start, now));
            self.resend.push_back((start, (end - start) as u32));
        }
        // The state changes when the last frame is handed to the DAC; it is still to be heard then
        self.ended |= s.state == State::Ended && s.played >= s.contiguous;
        self.status = s;
        let level = (self.status.contiguous as f64 - self.played_now(now)).max(0.0);
        self.lowest = Some(self.lowest.filter(|_| self.filled).map_or(level, |l| l.min(level)));
        self.filled |= level > self.target(t) * 0.8;

        // Slow and smooth, so that the packets stay evenly spaced
        let dt = self.steered_at.map_or(0.0, |t| now.duration_since(t).as_secs_f64()).min(0.5);
        self.steered_at = Some(now);
        let error = (self.sent() as f64 - self.played_now(now) - self.target(t)) / self.rate;
        if self.status.state != State::Playing || error.abs() > 0.02 {
            self.error_avg = error;
            return;
        }
        self.error_avg += (error - self.error_avg) * (dt / 0.3).min(1.0);
        // Large errors come from the start or a pause and say nothing about the clocks
        if self.error_avg.abs() < 0.002 {
            self.drift = (self.drift - self.error_avg * 0.05 * dt).clamp(-0.0005, 0.0005);
        }
    }

    /// How much faster than the sample rate to send.
    fn speed(&self, t: &Transport, now: Instant) -> f64 {
        let error = (self.sent() as f64 - self.played_now(now) - self.target(t)) / self.rate;
        if error.abs() > 0.02 || self.status.state != State::Playing {
            return 1.0 + (-error * 8.0).clamp(-0.5, 4.0);
        }
        let strength = if self.error_avg.abs() < 0.002 { 0.5 } else { 2.0 };
        1.0 + self.drift - self.error_avg * strength
    }
}

struct Shared {
    out: Option<Out>,
    transport: Transport,
    /// The same as the receiver sent it, with more than what the sending needs.
    settings: Value,
    receiver: Value,
    /// Since the connection was made.
    dropouts: u32,
    resends: u64,
    /// The network on the side of the receiver, if it tells, and on this side.
    link: Value,
    radio: Option<Radio>,
    /// The volume, applied before sending.
    gain: u32,
    lost: bool,
}

impl Shared {
    fn supports(&self, feature: &str) -> bool {
        self.receiver["features"].as_array().is_some_and(|f| f.iter().any(|f| f == feature))
    }
}

struct Inner {
    peer: SocketAddr,
    name: String,
    shared: Mutex<Shared>,
    changed: Condvar,
    writer: Mutex<Option<TcpStream>>,
    token: Mutex<String>,
    answers: Mutex<mpsc::Receiver<Value>>,
    quit: AtomicBool,
    /// The largest packet that is known to arrive.
    largest: u16,
    next_stream: Mutex<u32>,
    /// The address of this computer that the receiver can reach.
    own_ip: Mutex<IpAddr>,
    /// What can be pressed now, as far as it is known. Locked while it is sent, to keep the order.
    controls: Mutex<Option<Vec<String>>>,
    pressed: Mutex<VecDeque<&'static str>>,
}

/// Closes the connection when it is dropped.
pub struct Session {
    inner: Arc<Inner>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.inner.quit.store(true, Ordering::SeqCst);
        self.inner.changed.notify_all();
        if let Some(s) = locked(&self.inner.writer).take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

fn read_line(reader: &mut BufReader<TcpStream>) -> Result<Value> {
    let mut line = Vec::new();
    if reader.by_ref().take(64 * 1024).read_until(b'\n', &mut line)? == 0 {
        bail!("the receiver closed the connection");
    }
    Ok(serde_json::from_slice(&line)?)
}

fn greet(peer: SocketAddr, name: &str, resume: Option<&str>) -> Result<(TcpStream, BufReader<TcpStream>, Value)> {
    let socket = TcpStream::connect_timeout(&peer, Duration::from_secs(3))?;
    socket.set_nodelay(true)?;
    socket.set_read_timeout(Some(ANSWER_TIMEOUT))?;
    socket.set_write_timeout(Some(Duration::from_secs(2)))?;
    let hello = json!({ "op": "hello", "versions": [wire::VERSION], "name": name, "resume": resume });
    (&socket).write_all(format!("{hello}\n").as_bytes())?;
    let mut reader = BufReader::new(socket.try_clone()?);
    let welcome = read_line(&mut reader)?;
    if welcome["op"] != "welcome" {
        bail!("{}", error_text(welcome["code"].as_str().unwrap_or("")));
    }
    socket.set_read_timeout(Some(SILENCE))?;
    Ok((socket, reader, welcome))
}

/// What the person sees.
pub fn error_text(code: &str) -> String {
    match code {
        "busy" => "rooNAA 正由另一台電腦使用".into(),
        "version" => "rooNAA 的版本不相容，請更新 rooPlayer 或 rooNAA".into(),
        "no_device" => "rooNAA 沒有找到 DAC，請確認 DAC 已開機並接上 USB".into(),
        "format" => "DAC 不支援這個取樣率或 DSD 規格".into(),
        "device_lost" => "DAC 已中斷連線".into(),
        "device_error" => "rooNAA 無法開啟 DAC".into(),
        "taken_over" => "rooNAA 已改播其他來源".into(),
        "connection" => "與 rooNAA 的連線中斷".into(),
        other => format!("rooNAA 回報錯誤（{other}）"),
    }
}

impl Session {
    pub fn connect(peer: SocketAddr, name: &str) -> Result<Self> {
        let (socket, reader, welcome) = greet(peer, name, None)?;
        let transport = parse_transport(&welcome["transport"]);
        let udp = UdpSocket::bind(if peer.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" })?;
        udp.connect(peer)?;
        udp.set_read_timeout(Some(Duration::from_millis(200)))?;
        clock::forbid_fragments(&udp);
        let largest = [transport.mtu, 4000, 1500].into_iter().find(|m| *m <= 1500 || (*m <= transport.mtu && arrives(&udp, *m))).unwrap_or(1500);
        if largest < transport.mtu {
            tracing::warn!("[RooBridge] packets of {} bytes do not arrive, using {largest}", transport.mtu);
        }
        let own_ip = socket.local_addr()?.ip();
        let (tx, answers) = mpsc::channel();
        let inner = Arc::new(Inner {
            peer,
            name: name.to_string(),
            shared: Mutex::new(Shared { out: None, transport, settings: welcome["transport"].clone(), receiver: welcome["receiver"].clone(), dropouts: 0, resends: 0, link: Value::Null, radio: None, gain: UNITY, lost: false }),
            changed: Condvar::new(),
            writer: Mutex::new(Some(socket)),
            token: Mutex::new(welcome["session"].as_str().unwrap_or("").to_string()),
            answers: Mutex::new(answers),
            quit: AtomicBool::new(false),
            largest: largest.max(1500),
            next_stream: Mutex::new(1),
            own_ip: Mutex::new(own_ip),
            controls: Mutex::new(None),
            pressed: Default::default(),
        });
        let spawn = |name: &str, f: Box<dyn FnOnce(Arc<Inner>) + Send>| {
            let inner = inner.clone();
            std::thread::Builder::new().name(name.into()).spawn(move || f(inner))
        };
        let session = Self { inner: inner.clone() };
        let receive = udp.try_clone()?;
        spawn("bridge-control", Box::new(move |i| i.control(reader, tx)))?;
        spawn("bridge-ping", Box::new(|i| i.ping()))?;
        spawn("bridge-status", Box::new(move |i| i.receive(receive)))?;
        spawn("bridge-send", Box::new(move |i| i.send(udp)))?;
        Ok(session)
    }

    pub fn is_lost(&self) -> bool {
        locked(&self.inner.shared).lost
    }

    pub fn peer(&self) -> IpAddr {
        self.inner.peer.ip()
    }

    fn request(&self, message: Value, done: impl Fn(&Value) -> bool) -> Result<Value> {
        let answers = locked(&self.inner.answers);
        while answers.try_recv().is_ok() {}
        self.inner.tell(&message)?;
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        loop {
            let a = answers.recv_timeout(deadline.saturating_duration_since(Instant::now())).map_err(|_| anyhow!("rooNAA 沒有回應"))?;
            if a["op"] == "error" {
                bail!("{}", error_text(a["code"].as_str().unwrap_or("")));
            }
            if done(&a) {
                return Ok(a);
            }
        }
    }

    /// Replaces the stream that is open. `reserve_ms` is for live sources, which give audio no faster
    /// than it is played: this much is collected first, and half of it stays here.
    pub fn open(&self, format: Format, bits: u16, start_ms: u32, reserve_ms: Option<u32>) -> Result<u32> {
        let id = {
            let mut n = locked(&self.inner.next_stream);
            *n = n.wrapping_add(1).max(1);
            *n
        };
        let t = locked(&self.inner.shared).transport.clone();
        // A lower volume needs the bits below those of the source
        let wide = if format.dsd || locked(&self.inner.shared).gain == UNITY { bits } else { bits.max(24) };
        let target_ms = reserve_ms.map(|r| (r / 2).max(50));
        let level = target_ms.map_or(t.buffer_ms, |m| m.min(t.buffer_ms));
        let opened = self.request(
            json!({
                "op": "open", "stream": id, "encoding": if format.dsd { "dsd_u32be" } else { "s32le" }, "rate": format.rate,
                "channels": 2, "bits": wide, "start_ms": start_ms.min(level * 4 / 5), "buffer_ms": level,
            }),
            |a| a["op"] == "opened" && a["stream"] == id,
        )?;
        let rate = format.frame_rate() as u64;
        let cap = rate * (HISTORY_MS + reserve_ms.unwrap_or(0) as u64) / 1000;
        let mut out = Out::new(id, rate, cap, opened["capacity"].as_u64().context("capacity")?);
        out.hold = rate * reserve_ms.unwrap_or(0) as u64 / 1000;
        out.not_before += Duration::from_millis(t.start_delay_ms as u64);
        out.target_ms = target_ms;
        (out.format, out.bits, out.opened) = (format, bits, opened);
        locked(&self.inner.shared).out = Some(out);
        self.inner.changed.notify_all();
        Ok(id)
    }

    /// Takes whole frames and waits while there is no room. `Ok(false)` if `stop` was set or the
    /// stream is not open any more.
    pub fn write(&self, id: u32, mut data: &[u8], stop: &AtomicBool) -> bool {
        let mut shared = locked(&self.inner.shared);
        while !data.is_empty() {
            if stop.load(Ordering::SeqCst) || shared.lost {
                return false;
            }
            let Some(o) = shared.out.as_mut().filter(|o| o.id == id && o.failed.is_none() && !o.ended) else { return false };
            let ahead = (o.rate as u64 * AHEAD_MS / 1000).max(o.hold * 2);
            let room = (o.taken + ahead).min(o.acked + o.cap).saturating_sub(o.written);
            let n = room.min((data.len() / FRAME) as u64) as usize;
            if n == 0 {
                shared = self.inner.changed.wait_timeout(shared, Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
                continue;
            }
            let at = (o.written % o.cap) as usize * FRAME;
            let bytes = (n * FRAME).min(o.ring.len() - at);
            o.ring[at..at + bytes].copy_from_slice(&data[..bytes]);
            o.written += (bytes / FRAME) as u64;
            data = &data[bytes..];
            self.inner.changed.notify_all();
        }
        true
    }

    /// `true`: nothing follows. `false`: more follows after all; returns `false` if it is too late.
    pub fn set_end(&self, id: u32, end: bool) -> bool {
        let frames = {
            let mut shared = locked(&self.inner.shared);
            let Some(o) = shared.out.as_mut().filter(|o| o.id == id) else { return false };
            o.end = end.then_some(o.written);
            o.end
        };
        self.inner.changed.notify_all();
        let r = self.request(json!({ "op": "end", "stream": id, "frames": frames }), |a| a["op"] == "end_set" && a["stream"] == id);
        end || r.is_ok_and(|a| a["ended"] == false)
    }

    pub fn pause(&self, id: u32, paused: bool) {
        if let Some(o) = locked(&self.inner.shared).out.as_mut().filter(|o| o.id == id) {
            o.paused = paused;
        }
        let _ = self.inner.tell(&json!({ "op": if paused { "pause" } else { "resume" }, "stream": id }));
    }

    /// Heard after what the receiver holds already.
    pub fn set_gain(&self, gain: u32) {
        locked(&self.inner.shared).gain = gain.min(UNITY);
    }

    /// Tells the receiver which of [`CONTROLS`] can be pressed now. Older ones do not know them.
    pub fn set_controls(&self, actions: &[String]) {
        let mut controls = locked(&self.inner.controls);
        if controls.as_deref() == Some(actions) {
            return;
        }
        *controls = Some(actions.to_vec());
        self.inner.tell_controls(&controls);
    }

    /// The next of [`CONTROLS`] that was pressed on the receiver.
    pub fn take_pressed(&self) -> Option<&'static str> {
        locked(&self.inner.pressed).pop_front()
    }

    /// Tells the receiver what plays from a frame of the stream on, or from now on. The path of the
    /// cover becomes an address of this computer.
    pub fn show(&self, id: u32, from: Option<u64>, song: &Value) {
        let own = *locked(&self.inner.own_ip);
        let cover = song["cover"].as_str().map(|c| format!("http://{}:{}{c}", own.to_canonical(), song["port"]));
        let mut m = json!({ "op": "now_playing", "stream": id, "from": from, "cover": cover });
        for key in ["title", "artist", "album", "format", "duration_ms", "position_ms", "speed"] {
            if !song[key].is_null() {
                m[key] = song[key].clone();
            }
        }
        {
            let mut shared = locked(&self.inner.shared);
            if !shared.supports("now_playing") {
                return;
            }
            let Some(o) = shared.out.as_mut().filter(|o| o.id == id) else { return };
            let mut kept = m.clone();
            let at = from.unwrap_or(o.played_now(Instant::now()) as u64);
            kept["from"] = json!(at);
            o.songs.retain(|s| s["from"].as_u64() < Some(at));
            // The one that is heard and the one behind it
            if o.songs.len() > 1 {
                o.songs.remove(0);
            }
            o.songs.push(kept);
        }
        let _ = self.inner.tell(&m);
    }

    /// How the DAC gets the audio, and how well it gets to the receiver. `None` while nothing is open.
    /// `level` is the lowest since the last call.
    pub fn quality(&self) -> Option<Value> {
        let mut s = locked(&self.inner.shared);
        let lowest = s.out.as_mut()?.lowest.take();
        let o = s.out.as_ref()?;
        let ms = |frames: f64| (frames.max(0.0) * 1000.0 / o.rate).round() as u64;
        let level = lowest.unwrap_or_else(|| o.sent() as f64 - o.played_now(Instant::now()));
        // The person's own setting comes without the buffer of the DAC, which is always there
        let usb = s.settings["buffer_ms"].as_u64().zip(s.settings["buffer_now_ms"].as_u64()).map_or(0, |(all, now)| all.saturating_sub(now));
        let device = json!({ "format": o.opened["device_format"], "rate": o.opened["device_rate"], "dop": o.opened["dop"], "exact": o.opened["exact"] });
        Some(json!({
            "source": { "dsd": o.format.dsd, "rate": o.format.rate, "bits": o.bits },
            "device": device,
            // Older ones may do their own upsampling
            "outputOnly": s.supports("buffer"),
            "level": ms(level).saturating_sub(usb), "wanted": ms(o.target(&s.transport)).saturating_sub(usb),
            "buffer": s.supports("buffer").then(|| json!({
                "set": s.settings["buffer_set_ms"], "now": s.settings["buffer_now_ms"], "auto": s.settings["buffer_auto"],
                "max": s.settings["buffer_max_ms"], "grown": s.settings["buffer_grown_ms"],
            })),
            "dropouts": s.dropouts, "resends": s.resends,
            "receiver": s.link,
            "computer": s.radio.map(|r| json!({ "signal": r.signal_dbm, "speed": r.speed_mbps })),
        }))
    }

    /// `change` has any of `ms`, `auto` and `max_ms`. The receiver keeps it and tells the new length.
    pub fn set_buffer(&self, change: &Value) {
        if locked(&self.inner.shared).supports("buffer") {
            let _ = self.inner.tell(&json!({ "op": "set_buffer", "ms": change["ms"], "auto": change["auto"], "max_ms": change["max_ms"] }));
        }
    }

    pub fn close(&self) {
        let id = locked(&self.inner.shared).out.take().map(|o| o.id);
        self.inner.changed.notify_all();
        if let Some(id) = id {
            let _ = self.inner.tell(&json!({ "op": "close", "stream": id }));
        }
    }

    pub fn snapshot(&self, id: u32) -> Option<Snapshot> {
        let shared = locked(&self.inner.shared);
        let o = shared.out.as_ref().filter(|o| o.id == id)?;
        Some(Snapshot {
            state: o.status.state,
            played: if o.ended { o.status.played } else { o.played_now(Instant::now()) as u64 },
            written: o.written,
            sent: o.sent(),
            underruns: o.status.underruns,
            ended: o.ended,
            failed: o.failed.clone().or_else(|| shared.lost.then(|| error_text("connection"))),
            drift_ppm: o.drift * 1e6,
        })
    }
}

const PACKET_OVERHEAD: usize = wire::IP_OVERHEAD + wire::HEADER + wire::TRAILER;

/// Tries whether packets of this size get through the network cards and the switch.
fn arrives(udp: &UdpSocket, mtu: u16) -> bool {
    let size = mtu as usize - PACKET_OVERHEAD;
    let mut packet = Vec::new();
    let mut buf = [0u8; 2048];
    for seq in 0..3 {
        wire::encode(&Header { kind: wire::PROBE, stream: 0, offset: 0, seq, flags: 0 }, &vec![0; size], &mut packet);
        if udp.send(&packet).is_err() {
            return false;
        }
        while let Ok(n) = udp.recv(&mut buf) {
            if wire::decode(&buf[..n]).is_some_and(|(h, p)| h.kind == wire::PROBE_ANSWER && p == (size as u16).to_be_bytes()) {
                return true;
            }
        }
    }
    false
}

fn parse_transport(v: &Value) -> Transport {
    serde_json::from_value::<Transport>(v.clone()).unwrap_or_default().checked()
}

impl Inner {
    fn quits(&self) -> bool {
        self.quit.load(Ordering::SeqCst)
    }

    fn tell(&self, message: &Value) -> Result<()> {
        let mut w = locked(&self.writer);
        let s = w.as_mut().ok_or_else(|| anyhow!("{}", error_text("connection")))?;
        s.write_all(format!("{message}\n").as_bytes())?;
        Ok(())
    }

    fn tell_controls(&self, controls: &Option<Vec<String>>) {
        if let Some(actions) = controls.as_ref().filter(|_| locked(&self.shared).supports("controls")) {
            let _ = self.tell(&json!({ "op": "controls", "actions": actions }));
        }
    }

    fn ping(&self) {
        while !self.quits() {
            let _ = self.tell(&json!({ "op": "ping" }));
            let radio = wifi::radio(*locked(&self.own_ip));
            locked(&self.shared).radio = radio;
            std::thread::sleep(PING);
        }
    }

    fn control(&self, mut reader: BufReader<TcpStream>, answers: mpsc::Sender<Value>) {
        loop {
            match read_line(&mut reader) {
                Ok(m) => self.on_message(m, &answers),
                Err(_) if self.quits() => return,
                Err(e) => {
                    tracing::info!("[RooBridge] {}: {e}", self.peer.ip());
                    *locked(&self.writer) = None;
                    match self.reconnect() {
                        Some(r) => reader = r,
                        None => {
                            locked(&self.shared).lost = true;
                            self.changed.notify_all();
                            return;
                        }
                    }
                }
            }
        }
    }

    fn reconnect(&self) -> Option<BufReader<TcpStream>> {
        let deadline = Instant::now() + RECONNECT;
        while !self.quits() && Instant::now() < deadline {
            let token = locked(&self.token).clone();
            match greet(self.peer, &self.name, Some(&token)) {
                Ok((socket, reader, welcome)) if welcome["resumed"] == true => {
                    tracing::info!("[RooBridge] {} is back", self.peer.ip());
                    self.set_transport(&welcome["transport"]);
                    if let Ok(a) = socket.local_addr() {
                        *locked(&self.own_ip) = a.ip();
                    }
                    *locked(&self.writer) = Some(socket);
                    self.tell_state();
                    return Some(reader);
                }
                // It was restarted and knows nothing about the stream
                Ok(_) => return None,
                Err(_) => std::thread::sleep(Duration::from_millis(400)),
            }
        }
        None
    }

    /// What was said while the connection was cut did not arrive.
    fn tell_state(&self) {
        let latest = locked(&self.next_stream).wrapping_sub(1);
        let mut messages = Vec::new();
        {
            let shared = locked(&self.shared);
            match &shared.out {
                Some(o) => {
                    messages.push(json!({ "op": if o.paused { "pause" } else { "resume" }, "stream": o.id }));
                    messages.push(json!({ "op": "end", "stream": o.id, "frames": o.end }));
                    messages.extend(o.songs.iter().cloned());
                }
                None => messages.push(json!({ "op": "close", "stream": latest })),
            }
        }
        for m in messages {
            let _ = self.tell(&m);
        }
        self.tell_controls(&locked(&self.controls));
    }

    fn set_transport(&self, settings: &Value) {
        let mut shared = locked(&self.shared);
        shared.transport = parse_transport(settings);
        shared.settings = settings.clone();
    }

    fn on_message(&self, m: Value, answers: &mpsc::Sender<Value>) {
        match m["op"].as_str().unwrap_or("") {
            "transport" => {
                self.set_transport(&m["transport"]);
                tracing::info!("[RooBridge] {}: {}", self.peer.ip(), m["transport"]);
            }
            "pong" => {
                locked(&self.shared).link = m["link"].clone();
                return;
            }
            "device" => locked(&self.shared).receiver = m["receiver"].clone(),
            op @ ("failed" | "ended") => {
                let mut shared = locked(&self.shared);
                if let Some(o) = shared.out.as_mut().filter(|o| m["stream"] == o.id) {
                    if op == "ended" {
                        o.ended = true;
                        o.status.played = o.end.unwrap_or(o.status.played);
                    } else {
                        o.failed = Some(error_text(m["code"].as_str().unwrap_or("")));
                    }
                }
            }
            "control" => {
                if let Some(action) = CONTROLS.into_iter().find(|c| m["action"] == *c) {
                    locked(&self.pressed).push_back(action);
                }
                return;
            }
            "opened" | "error" | "end_set" => {
                let _ = answers.send(m);
            }
            _ => return,
        }
        self.changed.notify_all();
    }

    fn receive(&self, socket: UdpSocket) {
        let mut buf = [0u8; 2048];
        while !self.quits() {
            // Windows reports here that an earlier packet was refused
            let Ok(n) = socket.recv(&mut buf) else {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            };
            let now = Instant::now();
            let Some((h, payload)) = wire::decode(&buf[..n]).filter(|(h, _)| h.kind == wire::STATUS) else { continue };
            let Some(status) = Status::decode(payload) else { continue };
            let mut shared = locked(&self.shared);
            let t = shared.transport.clone();
            let mut wake = false;
            if let Some(o) = shared.out.as_mut().filter(|o| o.id == h.stream) {
                let (ran_dry, waiting) = (o.status.underruns, o.resend.len());
                o.on_status(status, &t, now);
                let news = (o.status.underruns.saturating_sub(ran_dry), o.resend.len().saturating_sub(waiting) as u64);
                shared.dropouts += news.0;
                shared.resends += news.1;
                wake = true;
            }
            drop(shared);
            if wake {
                self.changed.notify_all();
            }
        }
    }

    fn send(&self, socket: UdpSocket) {
        clock::raise_priority();
        let waiter = Waiter::new();
        let mut pace = Pace::default();
        let mut cpu = -1;
        let mut seq = 0u32;
        let mut packet = Vec::new();
        let mut last_sent = Instant::now();
        let mut hand = Hand::default();
        let mut transmit = |id: u32, offset: u64, flags: u16, payload: &[u8]| {
            wire::encode(&Header { kind: wire::AUDIO, stream: id, offset, seq, flags }, payload, &mut packet);
            seq = seq.wrapping_add(1);
            let _ = socket.send(&packet);
        };
        while !self.quits() {
            if hand.groups.is_empty() || hand.frames < hand.low {
                // Another thread may hold the lock and not run for a while, so it is only waited for
                // when there is nothing left to send
                let shared = if hand.groups.is_empty() { Some(locked(&self.shared)) } else { self.shared.try_lock().ok() };
                if let Some(mut shared) = shared {
                    let took = hand.refill(&mut shared, &mut pace, self.largest, last_sent);
                    if !took && hand.groups.is_empty() && hand.resend.is_empty() {
                        let id = shared.out.as_ref().filter(|o| !o.ended && o.failed.is_none()).map(|o| o.id);
                        let info = Duration::from_micros(hand.transport.info_us as u64);
                        pace.next = None;
                        if let Some(id) = id.filter(|_| last_sent.elapsed() >= info) {
                            // Tells the receiver what it should have, and keeps the path open
                            drop(shared);
                            transmit(id, hand.sent.load(Ordering::Acquire), 0, &[]);
                            last_sent = Instant::now();
                        } else {
                            let time = if id.is_some() { info.min(Duration::from_millis(5)) } else { Duration::from_millis(200) };
                            drop(self.changed.wait_timeout(shared, time));
                        }
                        continue;
                    }
                    drop(shared);
                    if took {
                        self.changed.notify_all();
                    }
                }
            }
            if let Some((start, data)) = hand.resend.pop_front() {
                transmit(hand.stream, start, wire::FLAG_RESENT, &data);
            }
            let Some((start, data)) = hand.groups.pop_front() else { continue };
            let t = &hand.transport;
            if t.sender_cpu != cpu {
                cpu = t.sender_cpu;
                clock::use_cpu(cpu);
            }
            let moment = pace.next.unwrap_or_else(Instant::now);
            let precise = t.timing == Timing::Precise;
            // Lost time is made up step by step, but not where the waiting itself is coarse
            waiter.wait_until(pace.earliest.filter(|_| precise).map_or(moment, |e| e.max(moment)), precise);
            let began = Instant::now();
            let mut at = start;
            for part in data.chunks(hand.max * FRAME) {
                transmit(hand.stream, at, 0, part);
                at += (part.len() / FRAME) as u64;
                hand.sent.store(at, Ordering::Release);
            }
            last_sent = Instant::now();
            hand.frames -= at - start;
            pace.sent(moment, (at - start) as f64 / (hand.rate * hand.speed), began, last_sent, &hand.transport);
            hand.spare.push(data);
        }
    }
}

/// What the sending thread has taken over to send.
#[derive(Default)]
struct Hand {
    stream: u32,
    transport: Transport,
    sent: Arc<AtomicU64>,
    rate: f64,
    speed: f64,
    /// Frames per packet.
    max: usize,
    /// First frame and samples of what is sent at one moment.
    groups: VecDeque<(u64, Vec<u8>)>,
    frames: u64,
    /// More is taken below this.
    low: u64,
    resend: VecDeque<(u64, Vec<u8>)>,
    spare: Vec<Vec<u8>>,
}

impl Hand {
    /// Takes over what is due next. `false` if there was nothing to take.
    fn refill(&mut self, shared: &mut Shared, pace: &mut Pace, largest: u16, last_sent: Instant) -> bool {
        self.transport = shared.transport.clone();
        let t = &self.transport;
        let gain = shared.gain;
        self.max = t.payload().min(largest as usize - PACKET_OVERHEAD) / FRAME;
        let out = shared.out.as_mut().filter(|o| !o.ended && o.failed.is_none());
        if out.as_ref().is_none_or(|o| o.id != self.stream) {
            self.groups.clear();
            self.resend.clear();
            (self.frames, self.low) = (0, 1);
        }
        let Some(o) = out else { return false };
        if o.id != self.stream {
            self.stream = o.id;
            self.sent = o.sent.clone();
            *pace = Pace::default();
        }
        let now = Instant::now();
        (self.rate, self.speed) = (o.rate, o.speed(t, now));
        self.low = ((IN_HAND * o.rate) as u64).max(1);

        while self.resend.len() < 32 {
            let Some((start, frames)) = o.resend.pop_front() else { break };
            let n = (frames as usize).min(self.max);
            if frames as usize > n {
                o.resend.push_front((start + n as u64, frames - n as u32));
            }
            if start >= o.acked {
                let mut data = Vec::new();
                o.copy(start, n, &mut data);
                self.resend.push_back((start, data));
            }
        }

        if o.taken == 0 && (now < o.not_before || (o.written < o.hold && o.end.is_none())) {
            return false;
        }
        let target = o.target(t);
        let played = o.played_now(now);
        // A stopped DAC takes nothing, so its buffer is only filled up
        let most = if o.status.state == State::Playing { target * 1.2 } else { target };
        let mut took = false;
        while self.frames < self.low * 2 && (o.taken as f64 - played) < most {
            let group = pace.frames(t, o.rate, self.max);
            let waiting = (o.written - o.taken) as usize;
            let little = waiting < group.min(self.max) && o.end.is_none();
            if waiting == 0 || (little && (!self.groups.is_empty() || last_sent.elapsed() < Duration::from_millis(20))) {
                break;
            }
            let n = group.min(waiting);
            let mut data = self.spare.pop().unwrap_or_default();
            o.adjust(o.taken, n, gain);
            o.copy(o.taken, n, &mut data);
            self.groups.push_back((o.taken, data));
            o.taken += n as u64;
            self.frames += n as u64;
            pace.planned = 0;
            took = true;
        }
        took
    }
}

/// When to send how much.
struct Pace {
    next: Option<Instant>,
    /// Keeps some distance to the last packet when time was lost.
    earliest: Option<Instant>,
    /// Part of a frame that is left over from the last interval.
    rest: f64,
    planned: usize,
    random: u64,
    /// Doubled while the computer cannot keep up.
    groups: usize,
    cycles: u32,
    /// Cycles in which sending took most of the interval.
    slow: u32,
    checked_at: Instant,
    calm: u32,
}

impl Default for Pace {
    fn default() -> Self {
        Self { next: None, earliest: None, rest: 0.0, planned: 0, random: 0x9E37_79B9_7F4A_7C15, groups: 1, cycles: 0, slow: 0, checked_at: Instant::now(), calm: 0 }
    }
}

impl Pace {
    /// Frames for the next interval. The same answer until something was sent.
    fn frames(&mut self, t: &Transport, rate: f64, max: usize) -> usize {
        if self.planned > 0 {
            return self.planned;
        }
        let limit = (t.limit_us as f64 * self.groups as f64).min(20_000.0);
        let us = match t.pacing {
            Pacing::Auto => {
                let packet = max as f64 / rate * 1e6;
                self.planned = (limit / packet - 0.05).ceil().max(1.0) as usize * max;
                return self.planned;
            }
            Pacing::Fixed => t.interval_us as f64,
            Pacing::Random => {
                self.random ^= self.random << 13;
                self.random ^= self.random >> 7;
                self.random ^= self.random << 17;
                let part = (self.random >> 11) as f64 / (1u64 << 53) as f64;
                t.interval_min_us as f64 + part * (t.interval_us - t.interval_min_us) as f64
            }
        };
        let exact = us.max(limit) * rate / 1e6 + self.rest;
        self.planned = (exact as usize).max(1);
        if t.single_packet {
            self.planned = self.planned.min(max.max(1));
        }
        self.rest = (exact - self.planned as f64).max(0.0);
        self.planned
    }

    fn sent(&mut self, moment: Instant, seconds: f64, began: Instant, now: Instant, t: &Transport) {
        let next = moment + Duration::from_secs_f64(seconds);
        self.earliest = Some(now + Duration::from_secs_f64(seconds / 2.0));
        let behind = now.saturating_duration_since(next);
        // After a long interruption the rest is not sent in one go
        self.next = Some(if behind > Duration::from_millis(20) { now } else { next });

        self.cycles += 1;
        self.slow += (now.duration_since(began).as_secs_f64() > seconds * 0.6) as u32;
        if now.duration_since(self.checked_at) > Duration::from_secs(1) {
            // Moments that were missed now and then do not count: larger groups would not help there
            let overloaded = self.slow * 2 > self.cycles;
            if overloaded && self.groups < 32 {
                self.groups *= 2;
                self.calm = 0;
                tracing::info!("[RooBridge] sending takes too long, at least {} us between packets now", t.limit_us as usize * self.groups);
            } else if !overloaded {
                self.calm += 1;
                if self.calm >= 15 && self.groups > 1 {
                    self.groups /= 2;
                    self.calm = 0;
                }
            }
            (self.cycles, self.slow, self.checked_at) = (0, 0, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A DAC that is 80 ppm fast, seen through reports with some delay.
    #[test]
    fn pace_follows_the_clock_of_the_dac() {
        let t = Transport::default();
        let rate = 705_600.0;
        let mut o = Out::new(1, 1000, 1, 1 << 40);
        o.rate = rate;
        let start = Instant::now();
        let at = |s: f64| start + Duration::from_secs_f64(s);
        let (mut time, mut sent, mut played, mut report) = (0.0, 0.0f64, 0.0f64, 0.0);
        let mut noise = 1u32;
        while time < 60.0 {
            time += 180.0 / (rate * o.speed(&t, at(time)));
            sent += 180.0;
            o.sent.store(sent as u64, Ordering::Release);
            let playing = sent > 0.3 * rate || played > 0.0;
            if time >= report {
                noise = noise.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let age = 0.004 * (noise >> 16 & 0xFF) as f64 / 255.0;
                let status = Status {
                    state: if playing { State::Playing } else { State::Buffering },
                    played: (played - age * rate).max(0.0) as u64,
                    played_at_us: 0,
                    now_us: (age * 1e6) as u64,
                    contiguous: sent as u64,
                    ..Default::default()
                };
                o.on_status(status, &t, at(time));
                report += 0.02;
            }
            if playing {
                played += 180.0 * rate * 1.000_08 / (rate * o.speed(&t, at(time)));
            }
            if time > 30.0 {
                assert!((sent - played - o.target(&t)).abs() < 0.001 * rate, "{} frames off at {time}", sent - played - o.target(&t));
                assert!((o.drift * 1e6 - 80.0).abs() < 40.0, "{} ppm", o.drift * 1e6);
                assert!((o.speed(&t, at(time)) - 1.0).abs() < 0.0008);
            }
        }
    }

    #[test]
    fn packets_carry_what_the_interval_needs() {
        let rate = 705_600.0;
        let mut t = Transport::default();
        let max = t.payload() / FRAME;
        assert_eq!(max, 180);
        let plan = |t: &Transport, p: &mut Pace, rate: f64| {
            p.planned = 0;
            p.frames(t, rate, max)
        };
        let mut p = Pace::default();
        assert_eq!(plan(&t, &mut p, rate), 180, "255 us, above the limit");
        t.limit_us = 300;
        assert_eq!(plan(&t, &mut p, rate), 360);
        t.limit_us = 200;
        (t.pacing, t.interval_us) = (Pacing::Fixed, 1000);
        let mut p = Pace::default();
        let sum: usize = (0..1000).map(|_| plan(&t, &mut p, 44_100.0)).sum();
        assert_eq!(sum, 44_100, "parts of frames are carried over");
        (t.pacing, t.interval_min_us, t.interval_us) = (Pacing::Random, 500, 1500);
        let n: Vec<usize> = (0..5000).map(|_| plan(&t, &mut p, rate)).collect();
        assert!(n.iter().all(|n| (352..=1059).contains(n)));
        assert!((n.iter().sum::<usize>() as f64 / 5000.0 - 705.6).abs() < 15.0);
    }

    #[test]
    fn single_packet_cycle_time_emits_one_micro_packet_per_cycle() {
        let mut t = Transport {
            pacing: Pacing::Fixed,
            single_packet: true,
            interval_us: 100,
            limit_us: 50,
            mtu: 1500,
            ..Transport::default()
        }.checked();
        let max = t.payload() / FRAME;
        let mut p = Pace::default();
        let pcm_sum: usize = (0..100).map(|_| { let n = p.frames(&t, 44_100.0, max); p.planned = 0; assert!(n <= max && (4..=5).contains(&n)); n }).sum();
        assert!((440..=442).contains(&pcm_sum), "100x100us at 44.1k should sum to 441 frames, got {pcm_sum}");

        t.interval_us = 50;
        let mut p50 = Pace::default();
        let dsd_sum: usize = (0..100).map(|_| { let n = p50.frames(&t, 705_600.0, max); p50.planned = 0; assert!(n <= max && (35..=36).contains(&n)); n }).sum();
        assert!((3527..=3529).contains(&dsd_sum), "100x50us at DSD512 should sum to 3528 frames, got {dsd_sum}");

        t.mtu = 128;
        t.interval_us = 1000;
        let t = t.checked();
        assert_eq!(t.mtu, 128);
        let micro_max = t.payload() / FRAME;
        assert_eq!(micro_max, 9);
        let mut pm = Pace::default();
        assert_eq!(pm.frames(&t, 44_100.0, micro_max), micro_max);
    }
}
