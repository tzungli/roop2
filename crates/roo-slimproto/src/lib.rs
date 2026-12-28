//! Plays to Squeezelite and other SlimProto players. The players connect to this program (TCP 3483)
//! and fetch the audio from its stream server as raw PCM or DSD, so nothing is encoded on the way.

mod player;
pub mod protocol;
mod volume;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use roo_streamer::{change_stream_effects, DspStreamOptions, EffectSettings, OnlineAudio, StreamChange};
use serde::Serialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::OwnedReadHalf;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use player::{Action, Playback, Stream};
pub use player::{Event as PlayerEvent, NO_AUDIO_MESSAGE};
use protocol::{AudioFormat, Hello, PcmFormat, Stat};
use volume::Volumes;

pub const CONTROL_PORT: u16 = 3483;
pub const DEVICE_PREFIX: &str = "slim:";

const MAX_CONNECTIONS: usize = 16;
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
/// A player answers every status query, so silence means that it is gone.
const SILENCE_TIMEOUT: Duration = Duration::from_secs(35);
const STATUS_INTERVAL_TICKS: u32 = 5;
/// A player that lost its connection keeps playing what it has buffered and connects again.
const RECONNECT_GRACE: Duration = Duration::from_secs(30);
const SQUEEZELITE: u8 = 12;

#[derive(Debug, Clone, PartialEq)]
pub enum SlimEvent {
    DevicesChanged,
    Player {
        device_id: String,
        event: PlayerEvent,
        /// The address of the episode if this is about a podcast.
        episode: Option<String>,
    },
    /// "previous", "play", "pause" or "next" was pressed on a rooNAA receiver.
    Control { device_id: String, action: String },
    /// How the DAC of a rooNAA receiver gets the audio, and how well it gets there. `Null` when
    /// nothing plays any more.
    Link { device_id: String, quality: serde_json::Value },
}

type Sink = Arc<dyn Fn(SlimEvent) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlimDevice {
    pub id: String,
    pub name: String,
    pub model: String,
    pub ip: String,
    pub max_sample_rate: u32,
    pub takes_dsd: bool,
    /// Bit rate of the highest DSD.
    pub max_dsd_rate: u32,
    /// Reached over Roo Bridge instead of being a SlimProto player.
    pub bridge: bool,
    #[serde(skip)]
    takes_32_bit: bool,
}

/// What a rooNAA receiver shows. Empty fields are left out there.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SongInfo {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Of the source, for example "FLAC 44.1 kHz / 16 bit".
    pub format: String,
    /// Path of its address on the stream server of this program.
    pub cover: Option<String>,
    pub duration_ms: Option<u64>,
    /// Only for a live source; a file has its own position.
    pub position_ms: i64,
    pub speed: f64,
    /// Where the address of the cover leads to.
    pub port: u16,
}

/// A file to play.
#[derive(Debug, Clone)]
pub struct Request {
    /// `dsd_mode` asks for DSD. `target_rate` is the PCM rate where DSD is not possible.
    pub opts: DspStreamOptions,
    /// A DSD file that nothing changes.
    pub direct_dsd: bool,
    /// A podcast episode. Of `opts` only `start_sec` counts then, and `file_path` holds its address.
    pub episode: Option<OnlineAudio>,
    pub info: Option<Arc<SongInfo>>,
}

impl Request {
    pub fn episode(address: &str, audio: OnlineAudio, start_sec: f64) -> Result<Self> {
        let opts = serde_json::from_value(serde_json::json!({ "file_path": address, "start_sec": start_sec }))?;
        Ok(Self { opts, direct_dsd: false, episode: Some(audio), info: None })
    }

    pub fn wants_dsd(&self) -> bool {
        self.direct_dsd || self.opts.dsd_mode.as_deref().is_some_and(|m| !m.trim().is_empty())
    }
}

impl From<DspStreamOptions> for Request {
    fn from(opts: DspStreamOptions) -> Self {
        Self { opts, direct_dsd: false, episode: None, info: None }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlimStatus {
    pub running: bool,
    /// Players find this program by themselves. Otherwise they need its address.
    pub discovery: bool,
    pub players: usize,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlayOutcome {
    /// DSD has 1 bit.
    Playing { rate: u32, bits: u16 },
    /// Another request came first.
    Superseded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueOutcome {
    Queued,
    /// The player already has another next track.
    TooLate,
    Superseded,
}

struct Connection {
    id: u64,
    tx: mpsc::UnboundedSender<Vec<u8>>,
}

struct Player {
    device: SlimDevice,
    connection: Option<Connection>,
    playback: Playback,
    /// Changes with every request that makes earlier preparations pointless.
    request: u64,
    /// Belongs to this program and does not depend on the server for other players.
    internal: bool,
}

struct Server {
    tasks: Vec<AbortHandle>,
    discovery: bool,
}

struct Inner {
    control_port: u16,
    stream_port: u16,
    sink: RwLock<Option<Sink>>,
    players: Mutex<HashMap<String, Player>>,
    server: Mutex<Option<Server>>,
    accepting: AtomicBool,
    internal: Mutex<Option<(u16, AbortHandle)>>,
    /// Two switches in a row must not start the server twice.
    switching: tokio::sync::Mutex<()>,
    last_error: Mutex<Option<String>>,
    volumes: Volumes,
    /// The one rooNAA receiver that can control the playback, and what can be pressed there.
    controls: Mutex<Option<(String, Vec<String>)>>,
    connections: AtomicUsize,
    next_connection: AtomicU64,
}

#[derive(Clone)]
pub struct SlimManager {
    inner: Arc<Inner>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Audio that is ready to be fetched.
struct Prepared {
    token: String,
    format: AudioFormat,
    source: Request,
    start_sec: f64,
    lead_sec: f64,
    total_sec: f64,
    /// Set at the end of an episode, whose length is only an estimate.
    finished: Option<Arc<AtomicBool>>,
}

impl Prepared {
    fn into_stream(self, retries: u8, for_bridge: bool) -> Stream {
        let request = match self.format {
            AudioFormat::Pcm(_) if self.source.episode.is_some() => http_request(&format!("/stream/{}/audio.pcm", self.token), None),
            // The 44-byte WAV header would be heard as a click
            AudioFormat::Pcm(_) => http_request(&format!("/stream/{}/audio.wav", self.token), Some("bytes=44-")),
            AudioFormat::Dsd { .. } => http_request(&format!("/stream/{}/audio.dsf", self.token), None),
        };
        let info = self.source.info.clone().filter(|_| for_bridge);
        let mut s = Stream::new(Some(self.token), request, self.format, Some(self.source));
        s.start_sec = self.start_sec;
        s.lead_sec = self.lead_sec;
        s.total_sec = self.total_sec;
        s.retries = retries;
        s.finished = self.finished;
        s.info = info;
        s
    }
}

fn http_request(path: &str, range: Option<&str>) -> String {
    let range = range.map(|r| format!("Range: {r}\r\n")).unwrap_or_default();
    format!("GET {path} HTTP/1.0\r\nUser-Agent: Squeezelite\r\n{range}Connection: close\r\n\r\n")
}

/// Reads the format from the header that the stream begins with.
fn read_wav_format(path: &std::path::Path) -> Result<PcmFormat> {
    let mut header = [0u8; 44];
    std::io::Read::read_exact(&mut std::fs::File::open(path)?, &mut header)?;
    if &header[..4] != b"RIFF" || &header[36..40] != b"data" {
        bail!("Unexpected stream header");
    }
    Ok(PcmFormat {
        rate: u32::from_le_bytes([header[24], header[25], header[26], header[27]]),
        bits: u16::from_le_bytes([header[34], header[35]]),
    })
}

/// Rate and number of samples from the header that a DSF stream begins with.
fn read_dsf_format(path: &std::path::Path) -> Result<(u32, u64)> {
    let mut header = [0u8; 92];
    std::io::Read::read_exact(&mut std::fs::File::open(path)?, &mut header)?;
    if &header[..4] != b"DSD " || &header[80..84] != b"data" {
        bail!("Unexpected stream header");
    }
    let rate = u32::from_le_bytes([header[56], header[57], header[58], header[59]]);
    let mut samples = [0u8; 8];
    samples.copy_from_slice(&header[64..72]);
    Ok((rate, u64::from_le_bytes(samples)))
}

fn new_token() -> String {
    format!("slim{:032x}", rand::random::<u128>())
}

/// Starts the audio in a format that the player can take. Slow: reads and may measure the whole track.
/// DSD cannot be made quieter, so it is only sent at full volume.
fn prepare(source: &Request, device: &SlimDevice, full_volume: bool, previous: Option<(&str, AudioFormat)>) -> Result<Prepared> {
    if let Some(audio) = &source.episode {
        let token = new_token();
        let i = roo_streamer::register_online_stream(&token, audio, source.opts.start_sec, device.max_sample_rate)?;
        let format = AudioFormat::Pcm(PcmFormat { rate: i.rate, bits: 24 });
        return Ok(Prepared {
            token,
            format,
            source: source.clone(),
            start_sec: i.start_sec,
            lead_sec: 0.0,
            total_sec: i.total_sec,
            finished: Some(i.finished),
        });
    }
    if source.wants_dsd() && full_volume && device.takes_dsd {
        if let Some(p) = prepare_dsd(source, device.max_dsd_rate, previous)? {
            return Ok(p);
        }
    }
    prepare_pcm(source, device, previous)
}

/// `None` if the player supports none of the rates. `max` is a bit rate.
fn prepare_dsd(source: &Request, max: u32, previous: Option<(&str, AudioFormat)>) -> Result<Option<Prepared>> {
    let opts = &source.opts;
    if source.direct_dsd {
        let token = new_token();
        return Ok(match roo_streamer::register_dsd_file_stream(&token, std::path::Path::new(&opts.file_path), opts.start_sec) {
            Ok(i) if i.rate <= max => {
                let format = AudioFormat::Dsd { rate: i.rate };
                Some(Prepared { token, format, source: source.clone(), start_sec: i.start_sec, lead_sec: 0.0, total_sec: i.total_sec, finished: None })
            }
            Ok(_) => {
                roo_streamer::cancel_progressive_stream(&token);
                None
            }
            Err(e) => {
                tracing::warn!("[SlimProto] {} is sent as PCM: {e}", opts.file_path);
                None
            }
        });
    }

    let mode = opts.dsd_mode.as_deref().unwrap_or("").trim().to_lowercase();
    let wanted: u32 = mode.strip_prefix("dsd").and_then(|m| m.parse().ok()).unwrap_or(64);
    let base = |family_48k: bool| if family_48k { 48_000 } else { 44_100 };
    let multiplier = |family_48k: bool| [512, 256, 128, 64].into_iter().find(|m| *m <= wanted && base(family_48k) * m <= max);
    let mut family_48k = opts.dsd_48k == Some(true);
    if family_48k && multiplier(true) < multiplier(false) {
        family_48k = false;
    }
    let Some(multiplier) = multiplier(family_48k) else { return Ok(None) };
    let mut opts = DspStreamOptions {
        dsd_mode: Some(format!("dsd{multiplier}")),
        dop: Some(false),
        dsd_48k: Some(family_48k),
        target_rate: base(family_48k) * multiplier,
        ..opts.clone()
    };
    let mut follows = previous;
    loop {
        opts.gapless = Some(follows.is_some());
        let token = new_token();
        let session = roo_streamer::start_progressive_stream_after(&opts, &token, follows.map(|p| p.0))?;
        let (rate, samples) = match read_dsf_format(&session.temp_file_path) {
            Ok(f) => f,
            Err(e) => {
                roo_streamer::cancel_progressive_stream(&token);
                return Err(e);
            }
        };
        let format = AudioFormat::Dsd { rate };
        if follows.is_some_and(|(_, f)| !format.follows(&f)) {
            follows = None;
            roo_streamer::cancel_progressive_stream(&token);
            continue;
        }
        let lead_sec = if follows.is_some() { 0.0 } else { roo_streamer::stream_lead_in_sec(&opts) };
        let start_sec = opts.start_sec.max(0.0);
        let total_sec = start_sec + samples as f64 / rate as f64 - lead_sec;
        return Ok(Some(Prepared { token, format, source: source.clone(), start_sec, lead_sec, total_sec, finished: None }));
    }
}

fn prepare_pcm(source: &Request, device: &SlimDevice, previous: Option<(&str, AudioFormat)>) -> Result<Prepared> {
    let max = device.max_sample_rate;
    let opts = &source.opts;
    let mut opts = DspStreamOptions { dsd_mode: None, dop: Some(false), dsd_48k: None, ..opts.clone() };
    if opts.pcm_bits == Some(32) && !device.takes_32_bit {
        opts.pcm_bits = Some(24);
    }
    if opts.target_rate != 0 {
        opts.target_rate = protocol::fit_rate(opts.target_rate, max);
    }
    let mut follows = previous;
    for _ in 0..3 {
        opts.gapless = Some(follows.is_some());
        let token = new_token();
        let session = roo_streamer::start_progressive_stream_after(&opts, &token, follows.map(|p| p.0))?;
        let format = match read_wav_format(&session.temp_file_path) {
            Ok(f) => f,
            Err(e) => {
                roo_streamer::cancel_progressive_stream(&token);
                return Err(e);
            }
        };
        if format.rate > max || !format.is_supported() {
            opts.target_rate = protocol::fit_rate(format.rate, max);
        } else if follows.is_some_and(|(_, f)| !AudioFormat::Pcm(format).follows(&f)) {
            // The converter stops while it changes the rate, so the track begins with silence
            follows = None;
        } else {
            let frame = 2 * format.bits as u64 / 8;
            let lead_sec = if follows.is_some() { 0.0 } else { roo_streamer::stream_lead_in_sec(&opts) };
            let secs = (session.total_bytes.saturating_sub(44) / frame) as f64 / format.rate as f64;
            let start_sec = opts.start_sec.max(0.0);
            let format = AudioFormat::Pcm(format);
            return Ok(Prepared { token, format, source: source.clone(), start_sec, lead_sec, total_sec: start_sec + secs - lead_sec, finished: None });
        }
        roo_streamer::cancel_progressive_stream(&token);
    }
    bail!("The player supports no more than {max} Hz")
}

fn is_local_network(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
        IpAddr::V6(_) => false,
    }
}

impl SlimManager {
    /// `volume_file` keeps the volume of every player.
    pub fn new(volume_file: Option<PathBuf>) -> Self {
        Self::with_ports(CONTROL_PORT, 39840, volume_file)
    }

    pub fn with_ports(control_port: u16, stream_port: u16, volume_file: Option<PathBuf>) -> Self {
        Self {
            inner: Arc::new(Inner {
                control_port,
                stream_port,
                sink: RwLock::new(None),
                players: Mutex::new(HashMap::new()),
                server: Mutex::new(None),
                accepting: AtomicBool::new(false),
                internal: Mutex::new(None),
                switching: tokio::sync::Mutex::new(()),
                last_error: Mutex::new(None),
                volumes: Volumes::load(volume_file),
                controls: Mutex::new(None),
                connections: AtomicUsize::new(0),
                next_connection: AtomicU64::new(1),
            }),
        }
    }

    pub fn on_event(&self, sink: impl Fn(SlimEvent) + Send + Sync + 'static) {
        *self.inner.sink.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(sink));
    }

    fn emit(&self, event: SlimEvent) {
        let sink = self.inner.sink.read().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(sink) = sink {
            sink(event);
        }
    }

    pub fn is_slim_id(device_id: &str) -> bool {
        device_id.starts_with(DEVICE_PREFIX)
    }

    pub fn devices(&self) -> Vec<SlimDevice> {
        let mut list: Vec<_> = locked(&self.inner.players).values().map(|p| p.device.clone()).collect();
        list.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        list
    }

    pub fn device(&self, device_id: &str) -> Option<SlimDevice> {
        locked(&self.inner.players).get(device_id).map(|p| p.device.clone())
    }

    pub fn status(&self) -> SlimStatus {
        let (running, discovery) = locked(&self.inner.server).as_ref().map_or((false, false), |s| (true, s.discovery));
        SlimStatus {
            running,
            discovery,
            players: locked(&self.inner.players).values().filter(|p| !p.internal).count(),
            error: locked(&self.inner.last_error).clone(),
        }
    }

    /// Begins to accept players. A port that is taken is reported in the status, nothing else fails.
    pub async fn start_server(&self) -> SlimStatus {
        let _guard = self.inner.switching.lock().await;
        if locked(&self.inner.server).is_none() {
            let result = self.listen().await;
            let mut error = locked(&self.inner.last_error);
            match result {
                Ok(server) => {
                    *error = None;
                    *locked(&self.inner.server) = Some(server);
                }
                Err(e) => {
                    tracing::warn!("[SlimProto] {e:#}");
                    *error = Some(e.to_string());
                }
            }
        }
        self.status()
    }

    async fn listen(&self) -> Result<Server> {
        let port = self.inner.control_port;
        let listener = TcpListener::bind(("0.0.0.0", port)).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                anyhow!("TCP {port} 已被其他程式使用（例如 Lyrion Music Server）")
            } else {
                anyhow!("無法開啟 TCP {port}：{e}")
            }
        })?;
        self.inner.accepting.store(true, Ordering::SeqCst);
        let mut tasks = vec![tokio::spawn(self.clone().accept(listener, false)).abort_handle()];
        let discovery = match UdpSocket::bind(("0.0.0.0", port)).await {
            Ok(socket) => {
                tasks.push(tokio::spawn(answer_discovery(socket)).abort_handle());
                true
            }
            Err(e) => {
                tracing::warn!("[SlimProto] UDP {port} is not available, players need this computer's address: {e}");
                false
            }
        };
        tracing::info!("[SlimProto] Waiting for players on port {port}");
        Ok(Server { tasks, discovery })
    }

    /// Accepts players that are part of this program, on a port that only this computer can reach.
    /// Works without the server for other players. Returns the port.
    pub async fn start_internal(&self) -> Result<u16> {
        let _guard = self.inner.switching.lock().await;
        if let Some((port, _)) = &*locked(&self.inner.internal) {
            return Ok(*port);
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let task = tokio::spawn(self.clone().accept(listener, true)).abort_handle();
        *locked(&self.inner.internal) = Some((port, task));
        Ok(port)
    }

    /// Stops all players and accepts no more, except for those of [`Self::start_internal`].
    pub async fn stop_server(&self) -> SlimStatus {
        let _guard = self.inner.switching.lock().await;
        self.stop_now(false);
        *locked(&self.inner.last_error) = None;
        self.status()
    }

    /// For the end of the program: returns when the players have been told to stop.
    pub async fn shut_down(&self) {
        if self.stop_now(true) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// `false` if there was no player.
    fn stop_now(&self, internal: bool) -> bool {
        if internal {
            if let Some((_, task)) = locked(&self.inner.internal).take() {
                task.abort();
            }
        }
        if let Some(server) = locked(&self.inner.server).take() {
            server.tasks.iter().for_each(AbortHandle::abort);
        }
        let players: Vec<(String, Player)> = {
            let mut players = locked(&self.inner.players);
            self.inner.accepting.store(false, Ordering::SeqCst);
            let ids: Vec<String> = players.iter().filter(|(_, p)| internal || !p.internal).map(|(id, _)| id.clone()).collect();
            ids.into_iter().filter_map(|id| players.remove_entry(&id)).collect()
        };
        if players.is_empty() {
            return false;
        }
        for (id, mut p) in players {
            let actions = p.playback.stop();
            // The connection closes by itself once the last message is written
            send_all(p.connection.as_ref(), &actions);
            self.finish_actions(&id, None, actions);
        }
        self.emit(SlimEvent::DevicesChanged);
        true
    }

    async fn accept(self, listener: TcpListener, internal: bool) {
        loop {
            match listener.accept().await {
                Ok((socket, peer)) => {
                    if !is_local_network(peer.ip()) {
                        tracing::warn!("[SlimProto] Refused a connection from outside the local network: {}", peer.ip());
                        continue;
                    }
                    let open = &self.inner.connections;
                    if open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                        open.fetch_sub(1, Ordering::SeqCst);
                        tracing::warn!("[SlimProto] Too many connections");
                        continue;
                    }
                    let manager = self.clone();
                    tokio::spawn(async move {
                        if let Err(e) = manager.serve(socket, peer, internal).await {
                            tracing::info!("[SlimProto] {}: {e:#}", peer.ip());
                        }
                        manager.inner.connections.fetch_sub(1, Ordering::SeqCst);
                    });
                }
                Err(e) => {
                    tracing::warn!("[SlimProto] accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        }
    }

    async fn serve(&self, socket: TcpStream, peer: SocketAddr, internal: bool) -> Result<()> {
        let _ = socket.set_nodelay(true);
        let (mut reader, mut writer) = socket.into_split();
        let (opcode, data) = tokio::time::timeout(HELLO_TIMEOUT, read_packet(&mut reader))
            .await
            .context("no greeting")??;
        if &opcode != b"HELO" {
            bail!("the first message is not a greeting");
        }
        let hello = Hello::parse(&data)?;
        let device_id = format!("{DEVICE_PREFIX}{}", hello.mac);
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let id = self.inner.next_connection.fetch_add(1, Ordering::Relaxed);
        if !self.connected(&device_id, &hello, peer.ip(), Connection { id, tx }, internal) {
            bail!("the server was switched off");
        }
        tracing::info!("[SlimProto] {} ({}) connected, up to {} Hz", device_id, hello.model, hello.max_rate);

        let read = async {
            loop {
                let (opcode, data) = tokio::time::timeout(SILENCE_TIMEOUT, read_packet(&mut reader))
                    .await
                    .context("the player does not answer")??;
                self.on_packet(&device_id, id, &opcode, &data);
            }
            #[allow(unreachable_code)]
            Ok::<(), anyhow::Error>(())
        };
        let write = async {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut ticks = 0u32;
            loop {
                tokio::select! {
                    msg = rx.recv() => match msg {
                        Some(m) => writer.write_all(&m).await?,
                        // Replaced by a newer connection, or switched off
                        None => {
                            let _ = writer.shutdown().await;
                            return Ok(());
                        }
                    },
                    _ = tick.tick() => {
                        let live = locked(&self.inner.players)
                            .get(&device_id)
                            .is_some_and(|p| p.playback.current.as_ref().is_some_and(player::Stream::is_live));
                        if live || ticks % STATUS_INTERVAL_TICKS == 0 {
                            writer.write_all(&protocol::query_status()).await?;
                        }
                        ticks = ticks.wrapping_add(1);
                        self.with_connection(&device_id, id, |p| p.playback.on_tick(Instant::now()));
                    }
                }
            }
        };
        let result: Result<()> = tokio::select! { r = read => r, r = write => r };
        self.disconnected(&device_id, id);
        result
    }

    /// `false` if the server was switched off in the meantime.
    fn connected(&self, device_id: &str, hello: &Hello, ip: IpAddr, connection: Connection, internal: bool) -> bool {
        let mut greeting = vec![
            protocol::query_name(),
            protocol::enable_outputs(),
            protocol::set_volume(self.inner.volumes.get(device_id)),
        ];
        let mut actions = Vec::new();
        let episode;
        {
            let mut players = locked(&self.inner.players);
            let open = if internal { locked(&self.inner.internal).is_some() } else { self.inner.accepting.load(Ordering::SeqCst) };
            if !open {
                return false;
            }
            let suffix: String = hello.mac.split(':').skip(4).collect::<String>().to_uppercase();
            let player = players.entry(device_id.to_string()).or_insert_with(|| Player {
                device: SlimDevice {
                    id: device_id.to_string(),
                    name: format!("{} {suffix}", hello.model),
                    model: hello.model.clone(),
                    ip: String::new(),
                    max_sample_rate: 0,
                    takes_dsd: false,
                    max_dsd_rate: 0,
                    bridge: internal,
                    takes_32_bit: false,
                },
                connection: None,
                playback: Playback::default(),
                request: 0,
                internal,
            });
            player.internal = internal;
            episode = player.playback.episode.clone();
            player.device.ip = hello.address.filter(|_| internal).unwrap_or(ip).to_string();
            player.device.bridge = internal;
            player.device.max_sample_rate = hello.max_rate;
            player.device.takes_dsd = hello.takes_dsd;
            player.device.max_dsd_rate = if hello.takes_dsd { hello.max_dsd_rate.unwrap_or(hello.max_rate.saturating_mul(32)) } else { 0 };
            player.device.takes_32_bit = hello.device_kind == SQUEEZELITE;
            if hello.reconnect && player.playback.current.is_some() {
                player.playback.reconnected();
            } else {
                // A player that was restarted has nothing left to play
                let was_sounding = player.playback.is_sounding();
                greeting.push(protocol::stop());
                actions = player.playback.release_all();
                if was_sounding {
                    actions.push(Action::Emit(PlayerEvent::Failed("播放器重新啟動".to_string())));
                }
                player.playback = Playback::default();
                player.request += 1;
            }
            if internal {
                greeting.extend(self.controls_message(device_id));
            }
            for m in greeting {
                let _ = connection.tx.send(m);
            }
            player.connection = Some(connection);
        }
        self.finish_actions(device_id, episode, actions);
        self.emit(SlimEvent::DevicesChanged);
        true
    }

    fn disconnected(&self, device_id: &str, connection: u64) {
        {
            let mut players = locked(&self.inner.players);
            let Some(p) = players.get_mut(device_id) else { return };
            if p.connection.as_ref().map(|c| c.id) != Some(connection) {
                return;
            }
            p.connection = None;
        }
        tracing::info!("[SlimProto] {device_id} disconnected");
        let (manager, id) = (self.clone(), device_id.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(RECONNECT_GRACE).await;
            manager.forget_if_gone(&id);
        });
    }

    fn forget_if_gone(&self, device_id: &str) {
        let gone = {
            let mut players = locked(&self.inner.players);
            match players.get(device_id) {
                Some(p) if p.connection.is_none() => players.remove(device_id),
                _ => None,
            }
        };
        let Some(mut p) = gone else { return };
        let was_sounding = p.playback.is_sounding();
        let mut actions = p.playback.release_all();
        if was_sounding {
            actions.push(Action::Emit(PlayerEvent::Failed("播放器已離線".to_string())));
        }
        self.finish_actions(device_id, p.playback.episode, actions);
        self.emit(SlimEvent::DevicesChanged);
    }

    fn on_packet(&self, device_id: &str, connection: u64, opcode: &[u8; 4], data: &[u8]) {
        let port = self.inner.stream_port;
        match opcode {
            b"STAT" => match Stat::parse(data) {
                Ok(stat) => {
                    tracing::trace!("[SlimProto] {device_id} {}", String::from_utf8_lossy(&stat.event));
                    self.with_connection(device_id, connection, |p| p.playback.on_stat(&stat, port, Instant::now()));
                }
                Err(e) => tracing::debug!("[SlimProto] {device_id}: {e}"),
            },
            b"DSCO" => {
                let reason = data.first().copied().unwrap_or(0);
                if reason != 0 {
                    tracing::warn!("[SlimProto] {device_id} lost the audio stream, reason {reason}");
                }
                self.with_connection(device_id, connection, |p| p.playback.on_disconnect(reason));
            }
            // Not part of SlimProto: a player of this program tells what went wrong
            b"RBER" => {
                let text = String::from_utf8_lossy(data).into_owned();
                self.with_connection(device_id, connection, |p| p.playback.on_error(&text));
            }
            b"RBLK" => {
                if let Some(quality) = serde_json::from_slice(data).ok().filter(|_| self.is_bridge(device_id, connection)) {
                    self.emit(SlimEvent::Link { device_id: device_id.to_string(), quality });
                }
            }
            b"RBCT" => {
                if self.is_bridge(device_id, connection) {
                    let action = String::from_utf8_lossy(data).into_owned();
                    self.emit(SlimEvent::Control { device_id: device_id.to_string(), action });
                }
            }
            b"SETD" => {
                let Some(name) = protocol::parse_name(data) else { return };
                let mut changed = false;
                self.with_connection(device_id, connection, |p| {
                    changed = p.device.name != name;
                    p.device.name = name;
                    Vec::new()
                });
                if changed {
                    self.emit(SlimEvent::DevicesChanged);
                }
            }
            _ => {}
        }
    }

    fn is_bridge(&self, device_id: &str, connection: u64) -> bool {
        let mut bridge = false;
        self.with_connection(device_id, connection, |p| {
            bridge = p.device.bridge;
            Vec::new()
        });
        bridge
    }

    /// Runs `f` unless the player has a newer connection.
    fn with_connection(&self, device_id: &str, connection: u64, f: impl FnOnce(&mut Player) -> Vec<Action>) {
        let (episode, actions) = {
            let mut players = locked(&self.inner.players);
            let Some(p) = players.get_mut(device_id) else { return };
            if p.connection.as_ref().map(|c| c.id) != Some(connection) {
                return;
            }
            let actions = f(p);
            send_all(p.connection.as_ref(), &actions);
            (p.playback.episode.clone(), actions)
        };
        self.finish_actions(device_id, episode, actions);
    }

    /// Everything but the messages, which are sent while the player is locked to keep their order.
    fn finish_actions(&self, device_id: &str, episode: Option<String>, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Send(_) => {}
                Action::Release(token) => roo_streamer::cancel_progressive_stream(&token),
                Action::Emit(event) => self.emit(SlimEvent::Player { device_id: device_id.to_string(), event, episode: episode.clone() }),
                Action::Restart { position, retries } => {
                    tracing::warn!("[SlimProto] {device_id}: the transfer broke off, going on from {position:.1} s");
                    let (manager, id) = (self.clone(), device_id.to_string());
                    tokio::spawn(async move {
                        if let Err(e) = manager.restart(&id, position, retries).await {
                            manager.give_up(&id, &e.to_string());
                        }
                    });
                }
            }
        }
    }

    fn give_up(&self, device_id: &str, message: &str) {
        let _ = self.control(device_id, |p| {
            let mut actions = p.playback.stop();
            actions.push(Action::Emit(PlayerEvent::Failed(message.to_string())));
            Ok(actions)
        });
    }

    /// Runs a request for a player that is connected.
    fn control(&self, device_id: &str, f: impl FnOnce(&mut Player) -> Result<Vec<Action>>) -> Result<()> {
        let (episode, actions) = {
            let mut players = locked(&self.inner.players);
            let p = players.get_mut(device_id).filter(|p| p.connection.is_some()).ok_or_else(offline)?;
            let actions = f(p)?;
            send_all(p.connection.as_ref(), &actions);
            (p.playback.episode.clone(), actions)
        };
        self.finish_actions(device_id, episode, actions);
        Ok(())
    }

    /// Plays a file. The DSP options are the same as for the other outputs.
    pub async fn play(&self, device_id: &str, source: impl Into<Request>) -> Result<PlayOutcome> {
        let source = source.into();
        let mut job = None;
        self.control(device_id, |p| {
            p.request += 1;
            let same_file = p.playback.current.as_ref().and_then(|c| c.source.as_ref()).is_some_and(|s| s.opts.file_path == source.opts.file_path);
            // The same file with other settings plays on until the new audio is ready
            let actions = if same_file && source.opts.start_sec > 0.0 {
                p.playback.next.take().and_then(|n| n.token).map(Action::Release).into_iter().collect()
            } else {
                p.playback.stop()
            };
            p.playback.paused = false;
            p.playback.switching = true;
            job = Some((p.request, p.device.clone()));
            Ok(actions)
        })?;
        let (request, device) = job.context("no player")?;
        self.prepare_and_start(device_id, request, device, source, 0).await
    }

    /// Goes over to other effects without interrupting the file that plays, if the format stays.
    pub async fn change_effects(&self, device_id: &str, source: Request) -> Result<StreamChange> {
        let mut token = None;
        self.control(device_id, |p| {
            token = p.playback.current.as_ref().and_then(|c| {
                let old = c.source.as_ref().filter(|s| s.episode.is_none() && !s.direct_dsd && !source.direct_dsd)?;
                let same = old.opts.file_path == source.opts.file_path && old.opts.asks_for_format_of(&source.opts);
                c.token.clone().filter(|_| same)
            });
            Ok(Vec::new())
        })?;
        let Some(token) = token else { return Ok(StreamChange::Impossible) };
        let (stream, mut opts) = (token.clone(), source.opts);
        let effects = EffectSettings::from(&opts);
        let path = opts.file_path.clone();
        // The player may get another format than was asked for, but the same one as before
        let change = tokio::task::spawn_blocking(move || change_stream_effects(&stream, &path, &effects, None)).await?;
        if matches!(change, StreamChange::Changed { .. } | StreamChange::TooLate) {
            self.control(device_id, |p| {
                if let Some(old) = p.playback.current.as_mut().filter(|c| c.token.as_deref() == Some(&token)).and_then(|c| c.source.as_mut()) {
                    opts.start_sec = old.opts.start_sec;
                    old.opts = opts;
                }
                Ok(Vec::new())
            })?;
        }
        Ok(change)
    }

    async fn prepare_and_start(
        &self,
        device_id: &str,
        request: u64,
        device: SlimDevice,
        source: Request,
        retries: u8,
    ) -> Result<PlayOutcome> {
        loop {
            let (source, device) = (source.clone(), device.clone());
            if let Some(outcome) = self.try_start(device_id, request, device, source, retries).await? {
                return Ok(outcome);
            }
        }
    }

    fn full_volume(&self, device_id: &str) -> bool {
        self.inner.volumes.get(device_id) >= 100
    }

    /// `None` if the volume was changed meanwhile and the audio must be prepared again.
    async fn try_start(
        &self,
        device_id: &str,
        request: u64,
        device: SlimDevice,
        source: Request,
        retries: u8,
    ) -> Result<Option<PlayOutcome>> {
        let full = self.full_volume(device_id);
        let wants_dsd = source.wants_dsd();
        let prepared = tokio::task::spawn_blocking(move || prepare(&source, &device, full, None)).await?;
        let mut outcome = Ok(Some(PlayOutcome::Superseded));
        let mut unused = None;
        let done = self.control(device_id, |p| {
            match prepared {
                Ok(new) if p.request != request => {
                    unused = Some(new.token);
                    Ok(Vec::new())
                }
                Err(_) if p.request != request => Ok(Vec::new()),
                Ok(new) if wants_dsd && full != self.full_volume(device_id) => {
                    unused = Some(new.token);
                    outcome = Ok(None);
                    Ok(Vec::new())
                }
                Ok(new) => {
                    let (rate, bits) = match new.format {
                        AudioFormat::Pcm(f) => (f.rate, f.bits),
                        AudioFormat::Dsd { rate } => (rate, 1),
                    };
                    outcome = Ok(Some(PlayOutcome::Playing { rate, bits }));
                    Ok(p.playback.start(new.into_stream(retries, p.device.bridge), self.inner.stream_port, Instant::now()))
                }
                Err(e) => {
                    outcome = Err(e);
                    Ok(p.playback.stop())
                }
            }
        });
        if let Some(token) = unused {
            roo_streamer::cancel_progressive_stream(&token);
        }
        done?;
        outcome
    }

    /// Prepares the track that follows without a gap.
    pub async fn queue_next(&self, device_id: &str, source: impl Into<Request>) -> Result<QueueOutcome> {
        let mut source = source.into();
        source.opts.start_sec = 0.0;
        loop {
            if let Some(outcome) = self.try_queue(device_id, source.clone()).await? {
                return Ok(outcome);
            }
        }
    }

    /// `None` if the volume was changed meanwhile and the audio must be prepared again.
    async fn try_queue(&self, device_id: &str, source: Request) -> Result<Option<QueueOutcome>> {
        let mut job = None;
        self.control(device_id, |p| {
            if p.playback.next_is_sent() {
                return Ok(Vec::new());
            }
            let cur = p.playback.current.as_ref().filter(|c| c.token.is_some()).context("nothing is playing")?;
            job = Some((p.request, p.device.clone(), cur.token.clone().unwrap_or_default(), cur.format));
            Ok(Vec::new())
        })?;
        let Some((request, device, playing, format)) = job else { return Ok(Some(QueueOutcome::TooLate)) };
        let after = playing.clone();
        let full = self.full_volume(device_id);
        let wants_dsd = source.wants_dsd();
        let new = tokio::task::spawn_blocking(move || prepare(&source, &device, full, Some((&after, format)))).await??;

        let mut outcome = Some(QueueOutcome::Superseded);
        let mut unused = None;
        let done = self.control(device_id, |p| {
            let still_playing = p.playback.current.as_ref().and_then(|c| c.token.as_deref()) == Some(playing.as_str());
            if p.request != request || !still_playing || p.playback.next_is_sent() {
                unused = Some(new.token);
                return Ok(Vec::new());
            }
            if wants_dsd && full != self.full_volume(device_id) {
                unused = Some(new.token);
                outcome = None;
                return Ok(Vec::new());
            }
            outcome = Some(QueueOutcome::Queued);
            Ok(p.playback.set_next(new.into_stream(0, p.device.bridge), self.inner.stream_port, Instant::now()))
        });
        if let Some(token) = unused {
            roo_streamer::cancel_progressive_stream(&token);
        }
        done?;
        Ok(outcome)
    }

    /// Plays one of this program's live sources. `path` must give raw samples of a PCM format, or a
    /// DSF stream.
    pub fn play_live(&self, device_id: &str, path: &str, format: AudioFormat) -> Result<()> {
        let full_volume = self.volume(device_id) >= 100;
        self.control(device_id, |p| {
            let max = p.device.max_sample_rate;
            match format {
                AudioFormat::Pcm(f) if f.rate > max || !f.is_supported() => {
                    bail!("播放器最高支援 {} kHz，請調整取樣率轉換", max as f64 / 1000.0)
                }
                AudioFormat::Dsd { rate } if !p.device.takes_dsd || rate > p.device.max_dsd_rate => {
                    bail!("播放器不支援這個 DSD 規格")
                }
                AudioFormat::Dsd { .. } if !full_volume => bail!("音量 100% 時才能傳送 DSD"),
                _ => {}
            }
            p.request += 1;
            p.playback.paused = false;
            let stream = Stream::new(None, http_request(path, None), format, None);
            Ok(p.playback.start(stream, self.inner.stream_port, Instant::now()))
        })
    }

    /// Tells a receiver what a live source or a podcast plays, from now on and for the next start.
    pub fn show_song(&self, device_id: &str, mut info: SongInfo) -> Result<()> {
        info.port = self.inner.stream_port;
        self.control(device_id, |p| Ok(if p.device.bridge { vec![Action::Send(protocol::show_song(&info)?)] } else { Vec::new() }))
    }

    /// What can be pressed on a receiver now. No other receiver can control anything then. It is
    /// kept for a receiver that connects later.
    pub fn set_controls(&self, device_id: Option<&str>, actions: Vec<String>) {
        let new = device_id.map(|id| (id.to_string(), actions));
        let old = std::mem::replace(&mut *locked(&self.inner.controls), new);
        let old = old.map(|o| o.0).filter(|o| Some(o.as_str()) != device_id);
        for id in old.as_deref().into_iter().chain(device_id) {
            // The latest state is read while the player is locked, so that it is also sent last
            let _ = self.control(id, |p| Ok(self.controls_message(id).filter(|_| p.device.bridge).map(Action::Send).into_iter().collect()));
        }
    }

    /// `change` has any of `ms`, `auto` and `max_ms`. Only possible while the receiver plays.
    pub fn set_buffer(&self, device_id: &str, change: &serde_json::Value) -> Result<()> {
        self.control(device_id, |p| Ok(if p.device.bridge { vec![Action::Send(protocol::set_buffer(change)?)] } else { Vec::new() }))
    }

    fn controls_message(&self, device_id: &str) -> Option<Vec<u8>> {
        let controls = locked(&self.inner.controls);
        let actions = controls.as_ref().filter(|c| c.0 == device_id).map_or(&[][..], |c| &c.1);
        protocol::controls(actions).ok()
    }

    pub fn pause(&self, device_id: &str) -> Result<()> {
        self.control(device_id, |p| Ok(p.playback.pause()))
    }

    pub async fn resume(&self, device_id: &str) -> Result<()> {
        let mut restart = None;
        self.control(device_id, |p| {
            if p.playback.current.is_none() && !p.playback.switching {
                bail!("nothing to resume");
            }
            p.playback.paused = false;
            restart = p.playback.restart_at;
            Ok(if restart.is_none() && !p.playback.switching { vec![Action::Send(protocol::resume())] } else { Vec::new() })
        })?;
        match restart {
            Some(position) => self.restart(device_id, position, 0).await,
            None => Ok(()),
        }
    }

    pub fn stop(&self, device_id: &str) -> Result<()> {
        self.control(device_id, |p| {
            p.request += 1;
            Ok(p.playback.stop())
        })
    }

    pub async fn seek(&self, device_id: &str, position: f64) -> Result<()> {
        let position = if position.is_finite() { position.max(0.0) } else { 0.0 };
        let mut playing = false;
        self.control(device_id, |p| {
            let cur = p.playback.current.as_ref().context("nothing is playing")?;
            if cur.source.is_none() {
                bail!("live audio has no position");
            }
            playing = !p.playback.paused;
            Ok(if playing { Vec::new() } else { p.playback.seek_paused(position) })
        })?;
        if playing {
            self.restart(device_id, position, 0).await?;
        }
        Ok(())
    }

    /// Goes on from another position, with the same settings and the same next track.
    async fn restart(&self, device_id: &str, position: f64, retries: u8) -> Result<()> {
        let mut job = None;
        self.control(device_id, |p| {
            let mut source = p.playback.current.as_ref().and_then(|c| c.source.clone()).context("nothing is playing")?;
            source.opts.start_sec = position;
            p.request += 1;
            p.playback.switching = true;
            let next = p.playback.next.take();
            let next_source = next.as_ref().and_then(|n| n.source.clone());
            job = Some((p.request, p.device.clone(), source, next_source));
            Ok(next.and_then(|n| n.token).map(Action::Release).into_iter().collect())
        })?;
        let (request, device, source, next) = job.context("no player")?;
        if self.prepare_and_start(device_id, request, device, source, retries).await? == PlayOutcome::Superseded {
            return Ok(());
        }
        if let Some(next) = next {
            let (manager, id) = (self.clone(), device_id.to_string());
            tokio::spawn(async move {
                if let Err(e) = manager.queue_next(&id, next).await {
                    tracing::warn!("[SlimProto] {id}: the next track could not be prepared again: {e}");
                }
            });
        }
        Ok(())
    }

    pub fn volume(&self, device_id: &str) -> u32 {
        self.inner.volumes.get(device_id)
    }

    pub fn set_volume(&self, device_id: &str, volume: u32) -> Result<()> {
        let volume = volume.min(100);
        let mut restart = None;
        self.control(device_id, |p| {
            self.inner.volumes.set(device_id, volume);
            let (mut actions, position) = p.playback.volume_changed(volume >= 100);
            restart = position;
            actions.push(Action::Send(protocol::set_volume(volume)));
            Ok(actions)
        })?;
        if let Some(position) = restart {
            let (manager, id) = (self.clone(), device_id.to_string());
            tokio::spawn(async move {
                if let Err(e) = manager.restart(&id, position, 0).await {
                    manager.give_up(&id, &e.to_string());
                }
            });
        }
        Ok(())
    }
}

fn offline() -> anyhow::Error {
    anyhow!("播放器未連線")
}

fn send_all(connection: Option<&Connection>, actions: &[Action]) {
    let Some(c) = connection else { return };
    for a in actions {
        if let Action::Send(m) = a {
            let _ = c.tx.send(m.clone());
        }
    }
}

async fn read_packet(reader: &mut OwnedReadHalf) -> Result<([u8; 4], Vec<u8>)> {
    let mut head = [0u8; 8];
    reader.read_exact(&mut head).await?;
    let len = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
    if len > protocol::MAX_CLIENT_PACKET {
        bail!("message of {len} bytes is too long");
    }
    let mut data = vec![0u8; len as usize];
    reader.read_exact(&mut data).await?;
    Ok(([head[0], head[1], head[2], head[3]], data))
}

/// Squeezelite broadcasts a single `e` and connects to whoever answers. Longer questions come from
/// remote-control apps that look for a full music server.
async fn answer_discovery(socket: UdpSocket) {
    let mut buf = [0u8; 64];
    loop {
        match socket.recv_from(&mut buf).await {
            Ok((1, from)) if buf[0] == b'e' && is_local_network(from.ip()) => {
                let _ = socket.send_to(b"E", from).await;
            }
            Ok(_) => {}
            // Windows reports here that an earlier answer could not be delivered
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}
