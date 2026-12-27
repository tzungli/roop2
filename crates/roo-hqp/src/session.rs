//! What was sent to HQPlayer, and what its reports say about it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use tokio::sync::{mpsc, oneshot};

use crate::link::{Failure, Link};
use crate::xml::Element;
use crate::{HqpEvent, PlayOutcome, QueueOutcome, Shared, Track, NOT_CONNECTED};

const STOPPED: i64 = 0;
const PAUSED: i64 = 1;
const PLAYING: i64 = 2;
/// Reports come once a second, so the last one before the end can be this early
const END_MARGIN: f64 = 3.0;
/// Closer to the end than this, the next track is already being prepared
const REPLACE_MARGIN: f64 = 5.0;
const SEEK_SETTLE: Duration = Duration::from_secs(4);
const COMMAND_SETTLE: Duration = Duration::from_secs(2);
const STOP_SETTLE: Duration = Duration::from_millis(1500);

type Reply<T> = oneshot::Sender<Result<T>>;

pub enum Command {
    Play { track: Track, at: f64, turn: u64, reply: Reply<()> },
    Queue { track: Track, reply: Reply<QueueOutcome> },
    Pause { reply: Reply<()> },
    Resume { reply: Reply<()> },
    Seek { to: f64, reply: Reply<()> },
    Stop { reply: Reply<()> },
    ShutDown,
}

impl Command {
    fn refuse(self) {
        match self {
            Self::Queue { reply, .. } => drop(reply.send(Err(anyhow!(NOT_CONNECTED)))),
            Self::Play { reply, .. }
            | Self::Pause { reply }
            | Self::Resume { reply }
            | Self::Seek { reply, .. }
            | Self::Stop { reply } => drop(reply.send(Err(anyhow!(NOT_CONNECTED)))),
            Self::ShutDown => {}
        }
    }
}

struct Starting {
    since: Instant,
    at: f64,
    pause: bool,
    reply: Reply<()>,
}

struct Playback {
    track: Track,
    next: Option<Track>,
    /// Place of `track` in the playlist of HQPlayer, from 1
    index: i64,
    count: i64,
    starting: Option<Starting>,
    position: f64,
    duration: f64,
    /// Goes up when HQPlayer reaches a new track or the end of the list, not when someone stops it
    serial: Option<f64>,
    state: i64,
    /// What the listener was told
    playing: bool,
    commanded: Instant,
    seek: Option<(f64, Instant)>,
    /// Stopped since then, and whether the track had come to its end
    gap: Option<(Instant, bool)>,
}

struct Session {
    shared: Arc<Shared>,
    link: Link,
    playback: Option<Playback>,
    /// Stopped in HQPlayer, so that it can go on from there
    left: Option<(Track, f64)>,
}

pub async fn run(shared: Arc<Shared>, mut inbox: mpsc::UnboundedReceiver<Command>) {
    loop {
        if let Ok((link, product)) = Link::open(&shared.addr).await {
            tracing::info!("[HQPlayer] connected to {product}");
            shared.set_product(Some(product));
            let mut session = Session { shared: shared.clone(), link, playback: None, left: None };
            match session.serve(&mut inbox).await {
                Ok(()) => return,
                Err(e) => {
                    tracing::warn!("[HQPlayer] disconnected: {e:#}");
                    session.fail("與 HQPlayer 的連線已中斷");
                    shared.set_product(None);
                }
            }
        }
        let retry = tokio::time::sleep(shared.timing.retry);
        tokio::pin!(retry);
        loop {
            tokio::select! {
                _ = &mut retry => break,
                command = inbox.recv() => match command {
                    None | Some(Command::ShutDown) => return,
                    Some(command) => command.refuse(),
                }
            }
        }
    }
}

/// Letters and digits only: how HQPlayer writes slashes, spaces and other signs does not matter.
fn same_file(uri: &str, path: &str) -> bool {
    let key = |s: &str| s.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect::<String>();
    let uri = uri.strip_prefix("file://").unwrap_or(uri);
    let wanted = key(path);
    key(uri) == wanted || key(&percent_decode(uri)) == wanted
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%').then(|| bytes.get(i + 1..i + 3)).flatten();
        match hex.and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Session {
    /// Until the connection is lost, or `Ok` when it is not needed any more.
    async fn serve(&mut self, inbox: &mut mpsc::UnboundedReceiver<Command>) -> Result<()> {
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        loop {
            while let Some(report) = self.link.reports.pop_front() {
                self.on_report(&report).await?;
            }
            tokio::select! {
                message = self.link.next() => {
                    let message = message?;
                    if message.name == "Status" {
                        self.on_report(&message).await?;
                    }
                }
                command = inbox.recv() => match command {
                    None | Some(Command::ShutDown) => {
                        if self.playback.take().is_some() {
                            let _ = self.link.try_command("Stop").await;
                        }
                        return Ok(());
                    }
                    Some(command) => self.handle(command).await?,
                },
                _ = tick.tick() => self.on_tick().await?,
            }
        }
    }

    fn fail(&mut self, message: &str) {
        self.left = None;
        match self.playback.take() {
            Some(Playback { starting: Some(s), .. }) => {
                let _ = s.reply.send(Err(anyhow!(message.to_string())));
            }
            Some(_) => self.shared.emit(HqpEvent::Failed(message.to_string())),
            None => {}
        }
    }

    async fn handle(&mut self, command: Command) -> Result<()> {
        match command {
            Command::Play { track, at, turn, reply } => self.play(track, at, Some(turn), reply).await?,
            Command::Queue { track, reply } => {
                let outcome = match self.queue(track).await {
                    Ok(outcome) => Ok(outcome),
                    Err(Failure::Refused(e)) => Err(anyhow!("HQPlayer 無法開啟這個檔案：{e}")),
                    Err(Failure::Lost(e)) => return Err(e),
                };
                let _ = reply.send(outcome);
            }
            Command::Pause { reply } => {
                self.pause(true).await?;
                let _ = reply.send(Ok(()));
            }
            Command::Resume { reply } => {
                if self.playback.is_none() {
                    match self.left.take() {
                        Some((track, at)) => self.play(track, at, None, reply).await?,
                        None => drop(reply.send(Err(anyhow!("HQPlayer 已停止播放")))),
                    }
                } else {
                    self.pause(false).await?;
                    let _ = reply.send(Ok(()));
                }
            }
            Command::Seek { to, reply } => {
                self.seek(to).await?;
                let _ = reply.send(Ok(()));
            }
            Command::Stop { reply } => {
                self.left = None;
                if self.playback.take().is_some() {
                    self.link.try_command("Stop").await?;
                }
                let _ = reply.send(Ok(()));
            }
            Command::ShutDown => {}
        }
        Ok(())
    }

    async fn play(&mut self, track: Track, at: f64, turn: Option<u64>, reply: Reply<()>) -> Result<()> {
        // A request that was overtaken gives no answer
        if turn.is_some_and(|t| !self.shared.is_latest(t)) {
            return Ok(());
        }
        self.playback = None;
        self.left = None;
        match self.load(&track, turn).await {
            Ok(PlayOutcome::Superseded) => {}
            Ok(PlayOutcome::Playing) => {
                let now = Instant::now();
                self.playback = Some(Playback {
                    duration: track.duration,
                    track,
                    next: None,
                    index: 1,
                    count: 1,
                    starting: Some(Starting { since: now, at, pause: false, reply }),
                    position: 0.0,
                    serial: None,
                    state: STOPPED,
                    playing: true,
                    commanded: now,
                    seek: None,
                    gap: None,
                });
            }
            Err(Failure::Refused(e)) => {
                tracing::warn!("[HQPlayer] refused '{}': {e}", track.path);
                let _ = reply.send(Err(anyhow!("HQPlayer 無法播放這個檔案：{e}")));
            }
            Err(Failure::Lost(e)) => {
                let _ = reply.send(Err(anyhow!("與 HQPlayer 的連線已中斷")));
                return Err(e);
            }
        }
        Ok(())
    }

    /// While something plays, HQPlayer keeps it in the playlist, so it has to stop first.
    async fn load(&mut self, track: &Track, turn: Option<u64>) -> Result<PlayOutcome, Failure> {
        self.link.try_command("Stop").await?;
        self.link.command("PlaylistClear").await?;
        if turn.is_some_and(|t| !self.shared.is_latest(t)) {
            return Ok(PlayOutcome::Superseded);
        }
        self.link.add(track).await?;
        if let Err(Failure::Lost(e)) = self.link.call("SelectTrack", "<SelectTrack index=\"1\"/>").await {
            return Err(Failure::Lost(e));
        }
        // They are about what played before
        self.link.reports.clear();
        self.link.call("Play", "<Play last=\"0\"/>").await?;
        Ok(PlayOutcome::Playing)
    }

    async fn queue(&mut self, track: Track) -> Result<QueueOutcome, Failure> {
        let Some(p) = self.playback.as_mut().filter(|p| p.starting.is_none()) else {
            return Ok(QueueOutcome::NotPlaying);
        };
        if p.next.as_ref().is_some_and(|n| n.path == track.path) {
            return Ok(QueueOutcome::Queued);
        }
        if p.next.is_some() {
            if p.gap.is_some() || p.duration - p.position < REPLACE_MARGIN {
                return Ok(QueueOutcome::TooLate);
            }
            self.link.call("PlaylistRemove", &format!("<PlaylistRemove index=\"{}\"/>", p.count)).await?;
            p.next = None;
            p.count -= 1;
        }
        self.link.add(&track).await?;
        p.next = Some(track);
        p.count += 1;
        Ok(QueueOutcome::Queued)
    }

    /// The same command pauses and resumes, so it is sent only when it changes the right thing.
    async fn pause(&mut self, pause: bool) -> Result<()> {
        let Some(p) = self.playback.as_mut() else { return Ok(()) };
        if let Some(s) = p.starting.as_mut() {
            s.pause = pause;
            return Ok(());
        }
        let state = match self.link.command("State").await {
            Ok(answer) => answer.number("state").map_or(p.state, |n| n as i64),
            Err(Failure::Refused(_)) => p.state,
            Err(Failure::Lost(e)) => return Err(e),
        };
        if state == if pause { PLAYING } else { PAUSED } {
            self.link.try_command("Pause").await?;
        }
        p.playing = !pause;
        p.commanded = Instant::now();
        Ok(())
    }

    async fn seek(&mut self, to: f64) -> Result<()> {
        let Some(p) = self.playback.as_mut() else {
            if let Some(left) = self.left.as_mut() {
                left.1 = to;
            }
            return Ok(());
        };
        if let Some(s) = p.starting.as_mut() {
            s.at = to;
            return Ok(());
        }
        p.position = to;
        p.seek = Some((to, Instant::now()));
        match self.link.call("Seek", &format!("<Seek position=\"{}\"/>", to as u64)).await {
            Err(Failure::Lost(e)) => Err(e),
            Err(Failure::Refused(e)) => {
                tracing::warn!("[HQPlayer] seek refused: {e}");
                p.seek = None;
                Ok(())
            }
            Ok(_) => Ok(()),
        }
    }

    /// HQPlayer was stopped, or was given something else to play.
    fn leave(&mut self) {
        if let Some(p) = self.playback.take() {
            self.left = Some((p.track, p.position));
            self.shared.emit(HqpEvent::PlayState { playing: false });
        }
    }

    async fn end(&mut self, stop: bool) -> Result<()> {
        self.playback = None;
        if stop {
            self.link.try_command("Stop").await?;
        }
        self.shared.emit(HqpEvent::Ended);
        Ok(())
    }

    async fn on_report(&mut self, report: &Element) -> Result<()> {
        let Some(p) = self.playback.as_mut() else { return Ok(()) };
        let whole = |name: &str| report.number(name).unwrap_or(0.0) as i64;
        let (state, index) = (whole("state"), whole("track"));
        let uri = report.child("metadata").and_then(|m| m.attr("uri")).filter(|u| !u.is_empty());
        let is = |track: &Track| uri.map_or(true, |u| same_file(u, &track.path));
        let serial = report.number("track_serial");
        let audible = matches!(state, PAUSED | PLAYING) && index > 0;

        if p.starting.is_some() {
            if !audible || !is(&p.track) {
                return Ok(());
            }
            let s = p.starting.take().unwrap();
            p.index = index;
            p.state = state;
            p.serial = serial;
            p.commanded = Instant::now();
            if s.at >= 1.0 {
                self.seek(s.at).await?;
            }
            if s.pause {
                self.pause(true).await?;
            }
            let _ = s.reply.send(Ok(()));
            return Ok(());
        }

        if state == STOPPED {
            p.state = state;
            let moved_on = matches!((serial, p.serial), (Some(now), Some(before)) if now > before);
            let ended = moved_on || (p.duration > 0.0 && p.position >= p.duration - END_MARGIN);
            if ended && p.next.is_none() {
                return self.end(false).await;
            }
            if p.gap.map_or(true, |(_, before)| ended && !before) {
                p.gap = Some((Instant::now(), ended));
            }
            return Ok(());
        }
        if !audible {
            return Ok(());
        }

        p.gap = None;
        p.state = state;
        let raw = report.number("position").unwrap_or(0.0);
        if index > p.index && p.next.as_ref().is_some_and(is) {
            p.track = p.next.take().unwrap();
            p.index = index;
            p.duration = p.track.duration;
            p.seek = None;
            self.shared.emit(HqpEvent::Advanced);
        } else if index != p.index || !is(&p.track) {
            tracing::info!("[HQPlayer] plays something else now");
            self.leave();
            return Ok(());
        } else if serial != p.serial && raw < END_MARGIN && p.position > p.duration - 2.0 * END_MARGIN && p.duration > 20.0 {
            // Set to repeat in HQPlayer
            return self.end(true).await;
        }
        p.serial = serial;
        if let Some(length) = report.number("length").filter(|l| *l > 0.0) {
            p.duration = length;
        }
        // What was handed to the output is ahead of what can be heard
        let position = (raw - report.number("output_delay").unwrap_or(0.0).max(0.0) / 1e6).max(0.0);
        if let Some((target, since)) = p.seek {
            if (position - target).abs() > END_MARGIN && since.elapsed() < SEEK_SETTLE {
                return Ok(());
            }
            p.seek = None;
        }
        p.position = position;
        self.shared.emit(HqpEvent::Progress { position, duration: p.duration, playing: state == PLAYING });
        Ok(())
    }

    async fn on_tick(&mut self) -> Result<()> {
        let timing = self.shared.timing;
        let Some(p) = self.playback.as_mut() else { return Ok(()) };
        if let Some(s) = &p.starting {
            if s.since.elapsed() >= timing.start {
                tracing::warn!("[HQPlayer] did not start '{}'", p.track.path);
                self.link.try_command("Stop").await?;
                self.fail("HQPlayer 沒有開始播放，請在 HQPlayer 確認輸出裝置與這個檔案的格式");
            }
            return Ok(());
        }
        match p.gap {
            // It must not start the next track after all while another one is loaded
            Some((since, true)) if since.elapsed() >= timing.gap => return self.end(true).await,
            Some((since, false)) if since.elapsed() >= STOP_SETTLE => self.leave(),
            Some(_) => {}
            None => {
                let playing = p.state == PLAYING;
                if playing != p.playing && p.commanded.elapsed() >= COMMAND_SETTLE {
                    p.playing = playing;
                    self.shared.emit(HqpEvent::PlayState { playing });
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_recognised_however_they_are_written() {
        let path = r"D:\Music\R&B 100%\01 起风了 (Live).flac";
        for uri in [
            r"file://D:\Music\R&B 100%\01 起风了 (Live).flac",
            "file:///D:/Music/R&B%20100%25/01%20%E8%B5%B7%E9%A3%8E%E4%BA%86%20(Live).flac",
            "d:/music/R&B 100%/01 起风了 (live).FLAC",
        ] {
            assert!(same_file(uri, path), "{uri}");
        }
        assert!(!same_file(r"file://D:\Music\R&B 100%\02 起风了 (Live).flac", path));
    }
}
