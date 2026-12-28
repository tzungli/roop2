//! What one connected player is doing. No I/O: messages and events are returned to the caller.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::protocol::{self, AudioFormat, Stat, StreamStart};
use crate::{Request, SongInfo};

/// A player that has everything decoded but never starts holds less audio than it wants to buffer.
const NEVER_STARTS: Duration = Duration::from_secs(5);
/// A player that cannot fetch the audio reports nothing at all in some cases.
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// Audio still missing at the end that counts as an interrupted transfer.
const CUT_SHORT_SECS: f64 = 3.0;
const MAX_RETRIES: u8 = 3;
/// A live source goes on at its own pace, so a buffer that ran dry stays nearly empty and every
/// delay in the network would be heard. With less than this, it is filled up again.
const LIVE_LOW_MS: f64 = 80.0;
const REFILL_INTERVAL: Duration = Duration::from_secs(5);

pub const NO_AUDIO_MESSAGE: &str = "播放器沒有收到音訊，請確認防火牆允許 rooPlayer（TCP 39840）";
const LOST_AUDIO_MESSAGE: &str = "音訊傳送中斷";

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Progress { position: f64, duration: f64, state: &'static str },
    Ended,
    Advanced,
    Failed(String),
    /// Live audio that the player still has. `stream` differs for every start and refill.
    LiveBuffered { stream: u64, ms: f64 },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Send(Vec<u8>),
    Emit(Event),
    /// The audio with this token is no longer needed.
    Release(String),
    /// The transfer broke off; go on from this position.
    Restart { position: f64, retries: u8 },
}

#[derive(Debug, Clone)]
pub struct Stream {
    /// `None` for live audio, which this program does not own.
    pub token: Option<String>,
    pub request: String,
    pub format: AudioFormat,
    /// What was asked for, to prepare the audio again. `None` for live audio.
    pub source: Option<Request>,
    pub start_sec: f64,
    /// Silence before the first sample.
    pub lead_sec: f64,
    /// End of the track; 0 for live audio.
    pub total_sec: f64,
    pub retries: u8,
    /// For a podcast episode: set once it was handed over to its end.
    pub finished: Option<Arc<AtomicBool>>,
    /// Only for a receiver that shows it.
    pub info: Option<Arc<SongInfo>>,
    sent_at: Option<Instant>,
    started: bool,
    decoded_at: Option<Instant>,
    broken: bool,
    position: f64,
    refilled_at: Option<Instant>,
}

impl Stream {
    pub fn new(token: Option<String>, request: String, format: AudioFormat, source: Option<Request>) -> Self {
        Self {
            token,
            request,
            format,
            source,
            start_sec: 0.0,
            lead_sec: 0.0,
            total_sec: 0.0,
            retries: 0,
            finished: None,
            info: None,
            sent_at: None,
            started: false,
            decoded_at: None,
            broken: false,
            position: 0.0,
            refilled_at: None,
        }
    }

    pub(crate) fn is_live(&self) -> bool {
        self.source.is_none()
    }

    /// DSD was asked for, but this is PCM.
    fn could_be_dsd(&self) -> bool {
        !self.format.is_dsd() && self.source.as_ref().is_some_and(Request::wants_dsd)
    }

    fn position_at(&self, elapsed_ms: u32) -> f64 {
        let pos = self.start_sec + (elapsed_ms as f64 / 1000.0 - self.lead_sec).max(0.0) * self.speed();
        if self.total_sec > 0.0 { pos.min(self.total_sec) } else { pos }
    }

    /// What a live stream starts with, in tenths of a second. The default buffer of the player holds
    /// 0.6 s of DSD512 and 1.2 s of DSD256.
    fn live_reserve_tenths(&self) -> u8 {
        match self.format {
            AudioFormat::Dsd { rate } if rate > 12_288_000 => 4,
            AudioFormat::Dsd { rate } if rate > 6_144_000 => 8,
            _ => 10,
        }
    }

    fn buffered_ms(&self, stat: &Stat) -> f64 {
        // The player holds 8 bytes for a sample of both channels, or for 32 bits of DSD of each
        let (incoming, decoded) = match self.format {
            AudioFormat::Pcm(f) => (f.rate as f64 * 2.0 * f.bits as f64 / 8.0, f.rate as f64 * 8.0),
            AudioFormat::Dsd { rate } => (rate as f64 / 4.0, rate as f64 / 4.0),
        };
        (stat.stream_fullness as f64 / incoming + stat.output_fullness as f64 / decoded) * 1000.0
    }

    fn speed(&self) -> f64 {
        self.source.as_ref().and_then(|s| s.episode.as_ref()).map_or(1.0, |e| e.speed)
    }

    fn was_cut_short(&self) -> bool {
        if let Some(finished) = &self.finished {
            return !finished.load(Ordering::SeqCst);
        }
        !self.is_live() && self.position + CUT_SHORT_SECS < self.total_sec
    }
}

#[derive(Default)]
pub struct Playback {
    pub current: Option<Stream>,
    pub next: Option<Stream>,
    pub paused: bool,
    /// A new stream is being prepared; reports about the old one would confuse the display.
    pub switching: bool,
    /// Where to start when playback resumes, after a jump during the pause.
    pub restart_at: Option<f64>,
    /// The address of the podcast episode that plays or played last.
    pub episode: Option<String>,
    /// Counts the starts and refills of live streams, after which the level of the buffer is another.
    live_levels: u64,
    /// Start messages the player has not confirmed yet. Until then its reports are about an older stream.
    unconfirmed: u32,
}

impl Playback {
    fn start_message(stream: &mut Stream, stream_port: u16, now: Instant) -> Option<Action> {
        let live = stream.is_live();
        let left = if stream.finished.is_some() && stream.total_sec <= 0.0 {
            f64::INFINITY
        } else {
            (stream.total_sec - stream.start_sec) / stream.speed() + stream.lead_sec
        };
        // Half a second of DSD512 nearly fills the default buffer of the player
        let reserve = if matches!(stream.format, AudioFormat::Dsd { rate } if rate > 6_144_000) { 3 } else { 5 };
        let msg = protocol::start_stream(&StreamStart {
            format: stream.format,
            threshold_kb: if live { 100 } else { 128 },
            // Live audio arrives no faster than it plays, so it needs a reserve
            output_threshold: if live { stream.live_reserve_tenths() } else if left < 2.0 { 1 } else { reserve },
            port: stream_port,
            request: &stream.request,
        });
        match msg {
            Ok(m) => {
                stream.sent_at = Some(now);
                let info = stream.info.as_ref().map(|i| SongInfo {
                    position_ms: ((stream.start_sec - stream.lead_sec * stream.speed()) * 1000.0) as i64,
                    duration_ms: i.duration_ms.or((stream.total_sec > 0.0).then_some((stream.total_sec * 1000.0) as u64)),
                    speed: stream.speed(),
                    port: stream_port,
                    ..SongInfo::clone(i)
                });
                // In one message, so that nothing comes between
                let announced = info.and_then(|i| protocol::announce_song(&i).ok()).unwrap_or_default();
                Some(Action::Send([announced, m].concat()))
            }
            Err(e) => {
                tracing::error!("[SlimProto] {e}");
                None
            }
        }
    }

    /// Replaces whatever is playing.
    pub fn start(&mut self, mut stream: Stream, stream_port: u16, now: Instant) -> Vec<Action> {
        let mut out = self.release_all();
        self.switching = false;
        self.restart_at = None;
        self.live_levels += 1;
        self.episode = stream.source.as_ref().filter(|s| s.episode.is_some()).map(|s| s.opts.file_path.clone());
        out.push(Action::Send(protocol::stop()));
        if self.paused {
            // Paused while the audio was being prepared
            self.restart_at = Some(stream.start_sec);
        } else if let Some(send) = Self::start_message(&mut stream, stream_port, now) {
            out.push(send);
            self.unconfirmed += 1;
        }
        self.current = Some(stream);
        out
    }

    pub fn set_next(&mut self, stream: Stream, stream_port: u16, now: Instant) -> Vec<Action> {
        let mut out: Vec<Action> = self.next.take().and_then(|s| s.token).map(Action::Release).into_iter().collect();
        self.next = Some(stream);
        out.extend(self.send_next_when_ready(stream_port, now));
        out
    }

    pub fn next_is_sent(&self) -> bool {
        self.next.as_ref().is_some_and(|n| n.sent_at.is_some())
    }

    /// The player decodes the next track behind the current one once that is decoded completely.
    fn send_next_when_ready(&mut self, stream_port: u16, now: Instant) -> Option<Action> {
        let cur = self.current.as_ref()?;
        if !cur.started || cur.decoded_at.is_none() || cur.broken || self.switching || self.restart_at.is_some() {
            return None;
        }
        let next = self.next.as_mut().filter(|n| n.sent_at.is_none())?;
        let send = Self::start_message(next, stream_port, now)?;
        self.unconfirmed += 1;
        Some(send)
    }

    pub fn release_all(&mut self) -> Vec<Action> {
        [self.current.take(), self.next.take()]
            .into_iter()
            .flatten()
            .filter_map(|s| s.token)
            .map(Action::Release)
            .collect()
    }

    pub fn stop(&mut self) -> Vec<Action> {
        let mut out = vec![Action::Send(protocol::stop())];
        out.extend(self.release_all());
        self.paused = false;
        self.switching = false;
        self.restart_at = None;
        out
    }

    pub fn pause(&mut self) -> Vec<Action> {
        self.paused = true;
        let mut out = vec![Action::Send(protocol::pause())];
        out.extend(self.progress().map(Action::Emit));
        out
    }

    /// A jump during a pause takes effect when playback resumes.
    pub fn seek_paused(&mut self, position: f64) -> Vec<Action> {
        let Some(cur) = self.current.as_mut() else { return Vec::new() };
        cur.position = position;
        self.restart_at = Some(position);
        if let Some(n) = self.next.as_mut() {
            n.sent_at = None;
        }
        let mut out = vec![Action::Send(protocol::stop())];
        out.extend(self.progress().map(Action::Emit));
        out
    }

    fn progress(&self) -> Option<Event> {
        let cur = self.current.as_ref().filter(|c| !c.is_live())?;
        Some(Event::Progress {
            position: cur.position,
            duration: cur.total_sec,
            state: if self.paused { "PAUSED_PLAYBACK" } else { "PLAYING" },
        })
    }

    /// DSD has no volume, so another volume can need another stream. Returns where to go on.
    pub fn volume_changed(&mut self, full: bool) -> (Vec<Action>, Option<f64>) {
        let is_dsd = |s: &Option<Stream>| s.as_ref().is_some_and(|s| s.format.is_dsd());
        let other = if full {
            self.current.as_ref().is_some_and(Stream::could_be_dsd)
        } else {
            is_dsd(&self.current) || is_dsd(&self.next)
        };
        let Some(cur) = self.current.as_ref().filter(|_| other && !self.switching) else { return (Vec::new(), None) };
        let position = self.restart_at.unwrap_or(cur.position);
        if cur.is_live() {
            // The source changes to PCM and is started again from outside
            let mut out = vec![Action::Send(protocol::stop())];
            out.extend(self.release_all());
            return (out, None);
        }
        if self.paused {
            return (self.seek_paused(position), None);
        }
        // Not a moment longer at full level
        (if full { Vec::new() } else { vec![Action::Send(protocol::stop())] }, Some(position))
    }

    pub fn is_sounding(&self) -> bool {
        self.current.is_some() && !self.paused
    }

    /// The connection came back. Confirmations sent in the meantime are lost.
    pub fn reconnected(&mut self) {
        self.unconfirmed = 0;
    }

    fn fail(&mut self, message: &str) -> Vec<Action> {
        let mut out = self.stop();
        out.push(Action::Emit(Event::Failed(message.to_string())));
        out
    }

    pub fn on_error(&mut self, message: &str) -> Vec<Action> {
        if self.current.is_none() { Vec::new() } else { self.fail(message) }
    }

    fn advance(&mut self) -> Vec<Action> {
        let Some(mut next) = self.next.take() else { return Vec::new() };
        next.started = true;
        next.position = next.start_sec;
        let old = self.current.replace(next);
        let mut out: Vec<Action> = old.and_then(|s| s.token).map(Action::Release).into_iter().collect();
        out.push(Action::Emit(Event::Advanced));
        out
    }

    /// The player has played everything it had.
    fn ran_dry(&mut self) -> Vec<Action> {
        let Some(cur) = self.current.as_ref() else { return Vec::new() };
        if cur.was_cut_short() {
            if cur.retries < MAX_RETRIES {
                return vec![Action::Restart { position: cur.position, retries: cur.retries + 1 }];
            }
            return self.fail(LOST_AUDIO_MESSAGE);
        }
        if self.next.is_some() {
            // The next track was not ready in time or did not arrive
            let mut out = self.advance();
            out.push(Action::Restart { position: 0.0, retries: 1 });
            return out;
        }
        let mut out = self.release_all();
        out.push(Action::Emit(Event::Ended));
        out
    }

    /// Fills up the buffer of a live stream that runs dry, and reports how full it is.
    fn on_live_stat(&mut self, stat: &Stat, now: Instant) -> Vec<Action> {
        let (stream, paused) = (self.live_levels, self.paused);
        let Some(cur) = self.current.as_mut().filter(|_| !paused) else { return Vec::new() };
        let ms = cur.buffered_ms(stat);
        let reserve = cur.live_reserve_tenths() as u32 * 100;
        let mut out = vec![Action::Emit(Event::LiveBuffered { stream, ms })];
        if ms < LIVE_LOW_MS && cur.refilled_at.is_none_or(|t| now.duration_since(t) >= REFILL_INTERVAL) {
            cur.refilled_at = Some(now);
            self.live_levels += 1;
            out.push(Action::Send(protocol::pause_for(reserve)));
        }
        out
    }

    fn ignores_reports(&self) -> bool {
        self.current.is_none() || self.switching || self.restart_at.is_some() || self.unconfirmed > 0
    }

    pub fn on_stat(&mut self, stat: &Stat, stream_port: u16, now: Instant) -> Vec<Action> {
        if &stat.event == b"STMc" {
            self.unconfirmed = self.unconfirmed.saturating_sub(1);
            return Vec::new();
        }
        if self.ignores_reports() {
            return Vec::new();
        }
        let next_sent = self.next_is_sent();
        let Some(cur) = self.current.as_mut() else { return Vec::new() };
        match &stat.event {
            b"STMs" => {
                if cur.started && next_sent {
                    return self.advance();
                }
                cur.started = true;
                self.send_next_when_ready(stream_port, now).into_iter().collect()
            }
            b"STMd" => {
                let stream = if next_sent { self.next.as_mut() } else { Some(cur) };
                if let Some(s) = stream {
                    s.decoded_at.get_or_insert(now);
                }
                self.send_next_when_ready(stream_port, now).into_iter().collect()
            }
            b"STMu" => {
                if cur.started {
                    self.ran_dry()
                } else {
                    Vec::new()
                }
            }
            b"STMn" => {
                if next_sent {
                    if let Some(n) = self.next.as_mut() {
                        n.broken = true;
                    }
                    Vec::new()
                } else {
                    self.fail(LOST_AUDIO_MESSAGE)
                }
            }
            b"STMo" if cur.started && cur.is_live() => self.on_live_stat(stat, now),
            // More exact than the last report before
            b"STMp" | b"STMr" if cur.started && !cur.is_live() => {
                let position = cur.position_at(stat.elapsed_ms);
                if position < cur.position {
                    return Vec::new();
                }
                cur.position = position;
                self.progress().map(Action::Emit).into_iter().collect()
            }
            b"STMt" => {
                if !cur.started {
                    return Vec::new();
                }
                let position = cur.position_at(stat.elapsed_ms);
                // The report of the change was lost with the connection
                if next_sent && position + 2.0 < cur.position {
                    return self.advance();
                }
                if cur.decoded_at.is_some() && stat.output_fullness == 0 && !next_sent && !self.paused {
                    return self.ran_dry();
                }
                cur.position = position;
                if cur.is_live() {
                    return self.on_live_stat(stat, now);
                }
                self.progress().map(Action::Emit).into_iter().collect()
            }
            _ => Vec::new(),
        }
    }

    /// The player closed its connection for the audio. 2 to 4 mean that it was not on purpose.
    pub fn on_disconnect(&mut self, reason: u8) -> Vec<Action> {
        if !(2..=4).contains(&reason) || self.ignores_reports() {
            return Vec::new();
        }
        let next_sent = self.next_is_sent();
        let Some(cur) = self.current.as_mut() else { return Vec::new() };
        if next_sent {
            if let Some(n) = self.next.as_mut() {
                n.broken = true;
            }
        } else if cur.started {
            cur.broken = true;
        } else {
            return self.fail(NO_AUDIO_MESSAGE);
        }
        Vec::new()
    }

    /// Called about once a second for players that say nothing.
    pub fn on_tick(&mut self, now: Instant) -> Vec<Action> {
        if self.paused || self.switching || self.restart_at.is_some() {
            return Vec::new();
        }
        let Some(cur) = self.current.as_ref().filter(|c| !c.started) else { return Vec::new() };
        if cur.decoded_at.is_some_and(|t| now.duration_since(t) > NEVER_STARTS) {
            let mut out = self.release_all();
            out.push(Action::Emit(Event::Ended));
            return out;
        }
        if cur.decoded_at.is_none() && cur.sent_at.is_some_and(|t| now.duration_since(t) > START_TIMEOUT) {
            return self.fail(NO_AUDIO_MESSAGE);
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORT: u16 = 39840;

    fn source(dsd_mode: Option<&str>) -> Request {
        let opts = serde_json::json!({ "file_path": "a.flac", "dsd_mode": dsd_mode });
        serde_json::from_value::<roo_streamer::DspStreamOptions>(opts).unwrap().into()
    }

    fn track(token: &str, total: f64) -> Stream {
        let format = AudioFormat::Pcm(crate::protocol::PcmFormat { rate: 44_100, bits: 24 });
        let mut s = Stream::new(Some(token.into()), format!("GET /stream/{token}/audio.wav HTTP/1.0\r\n\r\n"), format, Some(source(None)));
        s.total_sec = total;
        s
    }

    fn stat(event: &[u8; 4], elapsed_ms: u32) -> Stat {
        Stat { event: *event, stream_fullness: 0, output_fullness: 1000, elapsed_ms }
    }

    fn starts(actions: &[Action]) -> usize {
        actions.iter().filter(|a| matches!(a, Action::Send(m) if &m[2..7] == b"strms")).count()
    }

    fn report(p: &mut Playback, event: &[u8; 4], ms: u32) -> Vec<Action> {
        p.on_stat(&stat(event, ms), PORT, Instant::now())
    }

    fn playing(total: f64) -> Playback {
        let mut p = Playback::default();
        assert_eq!(starts(&p.start(track("a", total), PORT, Instant::now())), 1);
        report(&mut p, b"STMc", 0);
        report(&mut p, b"STMs", 0);
        p
    }

    #[test]
    fn next_track_is_sent_after_decoding_and_announced_when_it_sounds() {
        let mut p = playing(100.0);
        assert_eq!(starts(&p.set_next(track("b", 50.0), PORT, Instant::now())), 0);
        assert_eq!(starts(&report(&mut p, b"STMd", 90_000)), 1);
        report(&mut p, b"STMc", 0);
        assert_eq!(report(&mut p, b"STMt", 95_000), [Action::Emit(Event::Progress { position: 95.0, duration: 100.0, state: "PLAYING" })]);
        report(&mut p, b"STMd", 99_000);
        assert_eq!(report(&mut p, b"STMs", 0), [Action::Release("a".into()), Action::Emit(Event::Advanced)]);
        report(&mut p, b"STMt", 49_500);
        assert_eq!(report(&mut p, b"STMu", 50_000), [Action::Release("b".into()), Action::Emit(Event::Ended)]);
    }

    #[test]
    fn next_track_prepared_late_is_sent_at_once() {
        let mut p = playing(10.0);
        report(&mut p, b"STMd", 1_000);
        assert_eq!(starts(&p.set_next(track("b", 50.0), PORT, Instant::now())), 1);
        assert!(p.next_is_sent());
    }

    #[test]
    fn reports_about_the_replaced_track_are_ignored() {
        let mut p = playing(100.0);
        p.start(track("b", 80.0), PORT, Instant::now());
        for e in [b"STMs", b"STMd", b"STMu", b"STMt"] {
            assert_eq!(report(&mut p, e, 99_000), []);
        }
        report(&mut p, b"STMc", 0);
        report(&mut p, b"STMs", 0);
        assert!(matches!(report(&mut p, b"STMt", 1_000)[0], Action::Emit(Event::Progress { position, .. }) if position == 1.0));
    }

    #[test]
    fn position_counts_from_the_start_without_the_silence() {
        let mut p = Playback::default();
        let mut s = track("a", 200.0);
        (s.start_sec, s.lead_sec) = (0.0, 0.8);
        p.start(s, PORT, Instant::now());
        report(&mut p, b"STMc", 0);
        report(&mut p, b"STMs", 0);
        for (ms, pos) in [(500, 0.0), (1_800, 1.0), (900_000, 200.0)] {
            let Action::Emit(Event::Progress { position, .. }) = report(&mut p, b"STMt", ms)[0].clone() else { panic!() };
            assert!((position - pos).abs() < 1e-9);
        }
    }

    #[test]
    fn a_pause_shows_where_it_really_stopped() {
        let mut p = playing(100.0);
        report(&mut p, b"STMt", 10_000);
        p.pause();
        assert_eq!(report(&mut p, b"STMp", 10_900), [Action::Emit(Event::Progress { position: 10.9, duration: 100.0, state: "PAUSED_PLAYBACK" })]);
        assert_eq!(report(&mut p, b"STMp", 0), []);
    }

    #[test]
    fn interrupted_transfer_resumes_but_not_forever() {
        let mut p = playing(100.0);
        report(&mut p, b"STMt", 40_000);
        p.on_disconnect(2);
        p.set_next(track("b", 50.0), PORT, Instant::now());
        assert_eq!(starts(&report(&mut p, b"STMd", 40_000)), 0, "the next track must not cut the rest off");
        assert_eq!(report(&mut p, b"STMu", 41_000), [Action::Restart { position: 40.0, retries: 1 }]);

        p.current.as_mut().unwrap().retries = MAX_RETRIES;
        let out = report(&mut p, b"STMu", 41_000);
        assert!(out.contains(&Action::Emit(Event::Failed(LOST_AUDIO_MESSAGE.into()))));
    }

    #[test]
    fn unreachable_audio_is_reported() {
        let mut p = Playback::default();
        p.start(track("a", 100.0), PORT, Instant::now());
        report(&mut p, b"STMc", 0);
        assert!(p.on_disconnect(3).contains(&Action::Emit(Event::Failed(NO_AUDIO_MESSAGE.into()))));

        let mut q = Playback::default();
        let t0 = Instant::now();
        q.start(track("a", 100.0), PORT, t0);
        assert_eq!(q.on_tick(t0 + Duration::from_secs(19)), []);
        assert!(q.on_tick(t0 + Duration::from_secs(21)).contains(&Action::Emit(Event::Failed(NO_AUDIO_MESSAGE.into()))));
    }

    #[test]
    fn jump_during_pause_waits_for_resume() {
        let mut p = playing(100.0);
        report(&mut p, b"STMt", 10_000);
        p.pause();
        let out = p.seek_paused(60.0);
        assert!(out.contains(&Action::Emit(Event::Progress { position: 60.0, duration: 100.0, state: "PAUSED_PLAYBACK" })));
        assert_eq!(starts(&out), 0);
        assert_eq!(report(&mut p, b"STMt", 0), []);
        assert_eq!(p.restart_at, Some(60.0));
    }

    #[test]
    fn dsd_stops_when_the_volume_is_lowered_and_returns_at_full_volume() {
        let dsd = |token: &str| {
            let mut s = track(token, 100.0);
            (s.format, s.source) = (AudioFormat::Dsd { rate: 2_822_400 }, Some(source(Some("dsd64"))));
            s
        };
        let mut p = Playback::default();
        p.start(dsd("a"), PORT, Instant::now());
        report(&mut p, b"STMc", 0);
        report(&mut p, b"STMs", 0);
        report(&mut p, b"STMt", 30_000);
        assert_eq!(p.volume_changed(true), (vec![], None));
        assert_eq!(p.volume_changed(false), (vec![Action::Send(protocol::stop())], Some(30.0)));

        p.current.as_mut().unwrap().format = track("a", 1.0).format;
        assert_eq!(p.volume_changed(false), (vec![], None));
        assert_eq!(p.volume_changed(true), (vec![], Some(30.0)));
        p.pause();
        assert_eq!(p.volume_changed(true).1, None);
        assert_eq!(p.restart_at, Some(30.0));

        let mut q = playing(100.0);
        assert_eq!(q.volume_changed(true), (vec![], None), "nobody asked for DSD");
        q.set_next(dsd("b"), PORT, Instant::now());
        assert_eq!(q.volume_changed(false).1, Some(0.0));
    }

    #[test]
    fn live_dsd_stops_for_a_lower_volume_and_fills_up_when_it_runs_dry() {
        let mut p = Playback::default();
        let t = Instant::now();
        let rate = 22_579_200;
        p.start(Stream::new(None, String::new(), AudioFormat::Dsd { rate }, None), PORT, t);
        report(&mut p, b"STMc", 0);
        report(&mut p, b"STMs", 0);
        let at = |p: &mut Playback, ms: u32, secs: u64| {
            let bytes = (rate as u64 / 4 * ms as u64 / 1000) as u32;
            let s = Stat { event: *b"STMt", stream_fullness: bytes / 2, output_fullness: bytes - bytes / 2, elapsed_ms: 1 };
            let out = p.on_stat(&s, PORT, t + Duration::from_secs(secs));
            assert!(matches!(out[0], Action::Emit(Event::LiveBuffered { ms: m, .. }) if (m - ms as f64).abs() < 1.0));
            out[1..].to_vec()
        };
        assert_eq!(at(&mut p, 400, 1), []);
        assert_eq!(at(&mut p, 10, 2), [Action::Send(protocol::pause_for(400))]);
        assert_eq!(at(&mut p, 10, 3), []);
        assert_eq!(at(&mut p, 10, 8), [Action::Send(protocol::pause_for(400))]);
        assert_eq!(p.volume_changed(true), (vec![], None));
        assert_eq!(p.volume_changed(false), (vec![Action::Send(protocol::stop())], None));
        assert!(p.current.is_none());
    }

    #[test]
    fn paused_while_preparing_does_not_start() {
        let mut p = Playback { paused: true, ..Default::default() };
        let mut s = track("a", 100.0);
        s.start_sec = 12.0;
        assert_eq!(starts(&p.start(s, PORT, Instant::now())), 0);
        assert_eq!(p.restart_at, Some(12.0));
    }

    #[test]
    fn track_change_during_a_lost_connection_is_noticed() {
        let mut p = playing(100.0);
        report(&mut p, b"STMt", 90_000);
        p.set_next(track("b", 50.0), PORT, Instant::now());
        report(&mut p, b"STMd", 90_000);
        p.reconnected();
        assert!(report(&mut p, b"STMt", 3_000).contains(&Action::Emit(Event::Advanced)));
    }

    #[test]
    fn very_short_track_counts_as_played() {
        let mut p = Playback::default();
        p.start(track("a", 0.05), PORT, Instant::now());
        report(&mut p, b"STMc", 0);
        report(&mut p, b"STMd", 0);
        assert_eq!(p.on_tick(Instant::now()), []);
        assert!(p.on_tick(Instant::now() + Duration::from_secs(6)).contains(&Action::Emit(Event::Ended)));
    }
}
