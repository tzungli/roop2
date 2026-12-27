//! Plays files in HQPlayer on this computer over its control connection. Only the location of a
//! file is sent; HQPlayer opens the untouched original by itself.
//!
//! One task owns the connection, so that commands reach HQPlayer one after the other. HQPlayer
//! reports its state about once a second, and what it reports decides what is playing.

mod link;
mod session;
pub mod xml;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{anyhow, Result};
use serde::Serialize;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use session::Command;

pub const CONTROL_PORT: u16 = 4321;
pub const DEVICE_ID: &str = "hqp:local";
const NOT_CONNECTED: &str = "HQPlayer 未連線";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Track {
    pub path: String,
    /// Seconds, 0 when unknown
    pub duration: f64,
    /// For files that do not carry their own tags
    pub tags: Option<Tags>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tags {
    pub song: String,
    pub artist: String,
    pub album: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlayOutcome {
    Playing,
    /// A later request took over
    Superseded,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum QueueOutcome {
    Queued,
    /// The track queued before is about to start
    TooLate,
    NotPlaying,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HqpEvent {
    ConnectionChanged,
    Progress { position: f64, duration: f64, playing: bool },
    /// Paused, resumed or stopped in HQPlayer itself
    PlayState { playing: bool },
    Advanced,
    Ended,
    Failed(String),
}

#[derive(Debug, Clone, Serialize)]
pub struct HqpStatus {
    pub enabled: bool,
    pub connected: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Between two attempts to connect
    pub retry: Duration,
    /// For HQPlayer to report that a file plays
    pub start: Duration,
    /// Between two tracks, where HQPlayer can look stopped for a moment
    pub gap: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self { retry: Duration::from_secs(5), start: Duration::from_secs(30), gap: Duration::from_secs(8) }
    }
}

type Sink = Box<dyn Fn(HqpEvent) + Send + Sync>;

struct Shared {
    addr: String,
    timing: Timing,
    sink: OnceLock<Sink>,
    enabled: AtomicBool,
    /// Product and version, while connected
    product: Mutex<Option<String>>,
    /// The latest request to play or stop
    turn: AtomicU64,
}

impl Shared {
    fn emit(&self, event: HqpEvent) {
        if let Some(sink) = self.sink.get() {
            sink(event);
        }
    }

    fn set_product(&self, product: Option<String>) {
        *self.product.lock().unwrap() = product;
        self.emit(HqpEvent::ConnectionChanged);
    }

    fn is_latest(&self, turn: u64) -> bool {
        self.turn.load(Ordering::Acquire) == turn
    }
}

struct Running {
    commands: mpsc::UnboundedSender<Command>,
    task: JoinHandle<()>,
}

pub struct HqpManager {
    shared: Arc<Shared>,
    running: Mutex<Option<Running>>,
}

impl Default for HqpManager {
    fn default() -> Self {
        Self::new(&format!("127.0.0.1:{CONTROL_PORT}"), Timing::default())
    }
}

impl HqpManager {
    pub fn new(addr: &str, timing: Timing) -> Self {
        let shared = Shared {
            addr: addr.to_string(),
            timing,
            sink: OnceLock::new(),
            enabled: AtomicBool::new(false),
            product: Mutex::new(None),
            turn: AtomicU64::new(0),
        };
        Self { shared: Arc::new(shared), running: Mutex::new(None) }
    }

    pub fn is_hqp_id(id: &str) -> bool {
        id.starts_with("hqp:")
    }

    pub fn on_event(&self, sink: impl Fn(HqpEvent) + Send + Sync + 'static) {
        let _ = self.shared.sink.set(Box::new(sink));
    }

    /// Product and version of HQPlayer, while it is connected.
    pub fn product(&self) -> Option<String> {
        self.shared.product.lock().unwrap().clone()
    }

    pub fn status(&self) -> HqpStatus {
        HqpStatus { enabled: self.shared.enabled.load(Ordering::Acquire), connected: self.product().is_some() }
    }

    /// Looks for HQPlayer from now on and stays connected to it.
    pub fn start(&self) -> HqpStatus {
        let mut running = self.running.lock().unwrap();
        if running.is_none() {
            let (commands, inbox) = mpsc::unbounded_channel();
            let task = tokio::spawn(session::run(self.shared.clone(), inbox));
            *running = Some(Running { commands, task });
            self.shared.enabled.store(true, Ordering::Release);
        }
        drop(running);
        self.status()
    }

    /// Ends what was started from here and disconnects.
    pub async fn shut_down(&self) -> HqpStatus {
        let running = self.running.lock().unwrap().take();
        if let Some(Running { commands, mut task }) = running {
            self.shared.enabled.store(false, Ordering::Release);
            self.shared.turn.fetch_add(1, Ordering::AcqRel);
            let _ = commands.send(Command::ShutDown);
            if tokio::time::timeout(Duration::from_millis(1200), &mut task).await.is_err() {
                task.abort();
            }
            self.shared.set_product(None);
        }
        self.status()
    }

    async fn ask<T>(&self, command: impl FnOnce(oneshot::Sender<Result<T>>) -> Command) -> Result<Option<T>> {
        let (reply, answer) = oneshot::channel();
        let sent = match &*self.running.lock().unwrap() {
            Some(r) => r.commands.send(command(reply)).is_ok(),
            None => false,
        };
        if !sent {
            return Err(anyhow!(NOT_CONNECTED));
        }
        // Dropped without an answer when a later request took over
        answer.await.ok().transpose()
    }

    /// Replaces the playlist of HQPlayer with this track. Returns once it plays.
    pub async fn play(&self, track: Track, start_sec: f64) -> Result<PlayOutcome> {
        let turn = self.shared.turn.fetch_add(1, Ordering::AcqRel) + 1;
        let at = if start_sec.is_finite() { start_sec.max(0.0) } else { 0.0 };
        let played = self.ask(|reply| Command::Play { track, at, turn, reply }).await?;
        Ok(played.map_or(PlayOutcome::Superseded, |()| PlayOutcome::Playing))
    }

    /// Lets this track follow the current one without a gap. It replaces one queued before.
    pub async fn queue_next(&self, track: Track) -> Result<QueueOutcome> {
        Ok(self.ask(|reply| Command::Queue { track, reply }).await?.unwrap_or(QueueOutcome::NotPlaying))
    }

    pub async fn pause(&self) -> Result<()> {
        self.ask(|reply| Command::Pause { reply }).await.map(|_| ())
    }

    pub async fn resume(&self) -> Result<()> {
        self.ask(|reply| Command::Resume { reply }).await.map(|_| ())
    }

    pub async fn seek(&self, seconds: f64) -> Result<()> {
        let to = if seconds.is_finite() { seconds.max(0.0) } else { 0.0 };
        self.ask(|reply| Command::Seek { to, reply }).await.map(|_| ())
    }

    /// Stops HQPlayer if it is still playing what was sent from here.
    pub async fn stop(&self) -> Result<()> {
        self.shared.turn.fetch_add(1, Ordering::AcqRel);
        self.ask(|reply| Command::Stop { reply }).await.map(|_| ())
    }
}
