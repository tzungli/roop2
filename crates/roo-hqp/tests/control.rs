//! Drives the control connection against a stand-in for HQPlayer.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use roo_hqp::xml::{escape, take_element, Element};
use roo_hqp::{HqpEvent, HqpManager, PlayOutcome, QueueOutcome, Tags, Timing, Track};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

#[derive(Default)]
struct Player {
    playlist: Vec<String>,
    state: i32,
    track: usize,
    serial: u32,
    position: f64,
    length: f64,
    /// Everything received except polls
    log: Vec<String>,
    refuse_files: bool,
    never_starts: bool,
    out: Option<mpsc::UnboundedSender<String>>,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<Player>>);

impl Fake {
    async fn start() -> (Self, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let fake = Self(Arc::new(Mutex::new(Player { length: 200.0, ..Default::default() })));
        let me = fake.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (out, mut lines) = mpsc::unbounded_channel::<String>();
                me.0.lock().unwrap().out = Some(out);
                let mut buffer = Vec::new();
                loop {
                    tokio::select! {
                        n = socket.read_buf(&mut buffer) => {
                            if n.unwrap_or(0) == 0 { break }
                            while let Some(command) = take_element(&mut buffer) {
                                me.answer(&command);
                            }
                        }
                        line = lines.recv() => {
                            // Closed by the test
                            let Some(line) = line else { break };
                            // Split where a reader could trip over it
                            let (a, b) = line.as_bytes().split_at(line.len() / 2);
                            socket.write_all(a).await.unwrap();
                            socket.flush().await.unwrap();
                            tokio::task::yield_now().await;
                            socket.write_all(b).await.unwrap();
                        }
                    }
                }
            }
        });
        (fake, addr)
    }

    fn send(&self, text: String) {
        if let Some(out) = &self.0.lock().unwrap().out {
            let _ = out.send(format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n{text}\n"));
        }
    }

    fn status(&self) -> String {
        let p = self.0.lock().unwrap();
        let meta = match p.playlist.get(p.track.wrapping_sub(1)) {
            Some(uri) if p.state != 0 => format!("<metadata uri=\"{}\"/>", escape(&format!("file://{uri}"))),
            _ => String::new(),
        };
        format!(
            "<Status state=\"{}\" track=\"{}\" tracks_total=\"{}\" track_serial=\"{}\" position=\"{}\" length=\"{}\" output_delay=\"500000\">{meta}</Status>",
            p.state, p.track, p.playlist.len(), p.serial, p.position, p.length
        )
    }

    fn report(&self) {
        self.send(self.status());
    }

    /// Changes the state and reports it, as HQPlayer does by itself.
    fn change(&self, f: impl FnOnce(&mut Player)) {
        f(&mut self.0.lock().unwrap());
        self.report();
    }

    fn answer(&self, command: &Element) {
        let ok = format!("<{} result=\"OK\"/>", command.name);
        let number = |name: &str| command.number(name).unwrap_or(0.0);
        let mut logged = command.name.clone();
        let mut p = self.0.lock().unwrap();
        let (mut answer, mut report) = (ok, false);
        match command.name.as_str() {
            "GetInfo" => answer = "<GetInfo name=\"PC\" product=\"HQPlayer Desktop\" version=\"6\"/>".into(),
            "Status" => {
                drop(p);
                return self.report();
            }
            "State" => answer = format!("<State state=\"{}\"/>", p.state),
            "PlaylistAdd" if p.refuse_files => answer = "<PlaylistAdd result=\"Error\">cannot open</PlaylistAdd>".into(),
            "PlaylistAdd" => {
                assert_eq!(["queued", "clear", "start", "freewheel"].map(number), [0.0; 4]);
                let uri = command.attr("uri").unwrap().to_string();
                logged = format!("PlaylistAdd {uri}");
                if let Some(m) = command.child("metadata") {
                    logged += &format!(" [{}|{}|{}]", m.attr("song").unwrap(), m.attr("artist").unwrap(), m.attr("album").unwrap());
                }
                p.playlist.push(uri);
            }
            "PlaylistClear" => p.playlist.clear(),
            "PlaylistRemove" => {
                p.playlist.remove(number("index") as usize - 1);
            }
            "Play" => {
                assert_eq!(p.state, 0, "Play without Stop");
                if !p.never_starts {
                    (p.state, p.track, p.position) = (2, 1, 0.0);
                    p.serial += 1;
                    report = true;
                }
            }
            "Stop" => (p.state, p.track) = (0, 0),
            "Pause" => {
                p.state = 3 - p.state;
                report = true;
            }
            "Seek" => {
                logged = format!("Seek {}", number("position"));
                p.position = number("position");
                report = true;
            }
            "SelectTrack" => {}
            other => panic!("unexpected {other}"),
        }
        if !matches!(command.name.as_str(), "GetInfo" | "State") {
            p.log.push(logged);
        }
        drop(p);
        // A report can come before the answer
        if command.name == "PlaylistAdd" {
            self.report();
        }
        self.send(answer);
        if report {
            self.report();
        }
    }

    fn take_log(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap().log)
    }
}

struct Bench {
    fake: Fake,
    manager: Arc<HqpManager>,
    events: mpsc::UnboundedReceiver<HqpEvent>,
}

impl Bench {
    async fn new() -> Self {
        let (fake, addr) = Fake::start().await;
        let timing = Timing { retry: Duration::from_millis(100), start: Duration::from_millis(700), gap: Duration::from_millis(600) };
        let manager = Arc::new(HqpManager::new(&addr, timing));
        let (tx, events) = mpsc::unbounded_channel();
        manager.on_event(move |e| drop(tx.send(e)));
        manager.start();
        let mut bench = Self { fake, manager, events };
        bench.expect(HqpEvent::ConnectionChanged).await;
        assert_eq!(bench.manager.product().as_deref(), Some("HQPlayer Desktop 6"));
        bench
    }

    async fn playing(track: Track) -> Self {
        let bench = Self::new().await;
        assert_eq!(bench.manager.play(track, 0.0).await.unwrap(), PlayOutcome::Playing);
        bench.fake.take_log();
        bench
    }

    async fn event(&mut self) -> HqpEvent {
        tokio::time::timeout(Duration::from_secs(4), self.events.recv()).await.expect("no event").unwrap()
    }

    /// The next event that is not about the position.
    async fn expect(&mut self, wanted: HqpEvent) {
        loop {
            match self.event().await {
                HqpEvent::Progress { .. } => {}
                e => return assert_eq!(e, wanted),
            }
        }
    }

    async fn progress(&mut self) -> (f64, f64, bool) {
        match self.event().await {
            HqpEvent::Progress { position, duration, playing } => (position, duration, playing),
            e => panic!("{e:?}"),
        }
    }

    async fn silent(&mut self, ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        while let Ok(e) = self.events.try_recv() {
            assert!(matches!(e, HqpEvent::Progress { .. }), "{e:?}");
        }
    }
}

fn track(path: &str) -> Track {
    Track { path: path.to_string(), duration: 200.0, tags: None }
}

const A: &str = r"D:\音樂\R&B 'x'\01 A.flac";
const B: &str = r"D:\音樂\R&B 'x'\02 B.dsf";
const C: &str = r"D:\音樂\R&B 'x'\03 C.wav";

#[tokio::test]
async fn sends_only_the_location_of_the_original() {
    let mut b = Bench::new().await;
    let tags = Tags { song: "<1>".into(), artist: "\"2\"".into(), album: "3".into() };
    assert_eq!(b.manager.play(track(&format!(r"\\?\{A}")), 0.0).await.unwrap(), PlayOutcome::Playing);
    assert_eq!(b.fake.take_log(), ["Stop", "PlaylistClear", &format!("PlaylistAdd {A}"), "SelectTrack", "Play"]);
    b.manager.play(Track { tags: Some(tags), ..track(B) }, 63.7).await.unwrap();
    assert_eq!(
        b.fake.take_log(),
        ["Stop", "PlaylistClear", &format!("PlaylistAdd {B} [<1>|\"2\"|3]"), "SelectTrack", "Play", "Seek 63"]
    );
    // Heard half a second later than handed over
    b.fake.change(|p| p.position = 64.5);
    let (mut position, duration, playing) = b.progress().await;
    while position < 64.0 {
        assert!(position > 60.0, "{position}");
        position = b.progress().await.0;
    }
    assert_eq!((position, duration, playing), (64.0, 200.0, true));
}

#[tokio::test]
async fn pause_is_sent_only_when_it_changes_something() {
    let mut b = Bench::playing(track(A)).await;
    b.manager.resume().await.unwrap();
    assert!(b.fake.take_log().is_empty());
    b.manager.pause().await.unwrap();
    b.manager.pause().await.unwrap();
    assert_eq!(b.fake.take_log(), ["Pause"]);
    b.manager.seek(30.0).await.unwrap();
    b.manager.resume().await.unwrap();
    assert_eq!(b.fake.take_log(), ["Seek 30", "Pause"]);
    b.silent(2300).await;
    // In HQPlayer itself
    b.fake.change(|p| p.state = 1);
    b.expect(HqpEvent::PlayState { playing: false }).await;
    b.fake.change(|p| p.state = 2);
    b.expect(HqpEvent::PlayState { playing: true }).await;
}

#[tokio::test]
async fn next_track_follows_without_a_new_start() {
    let mut b = Bench::playing(track(A)).await;
    assert_eq!(b.manager.queue_next(track(B)).await.unwrap(), QueueOutcome::Queued);
    assert_eq!(b.manager.queue_next(track(B)).await.unwrap(), QueueOutcome::Queued);
    // The queue was edited
    assert_eq!(b.manager.queue_next(track(C)).await.unwrap(), QueueOutcome::Queued);
    assert_eq!(b.fake.take_log(), [&format!("PlaylistAdd {B}"), "PlaylistRemove", &format!("PlaylistAdd {C}")]);
    b.fake.change(|p| p.position = 197.0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(b.manager.queue_next(track(B)).await.unwrap(), QueueOutcome::TooLate);
    // Another sample rate: it looks stopped for a moment
    b.fake.change(|p| (p.state, p.track) = (0, 0));
    b.silent(300).await;
    b.fake.change(|p| {
        (p.state, p.track, p.position) = (2, 2, 0.2);
        p.serial += 1;
    });
    b.expect(HqpEvent::Advanced).await;
    assert_eq!(b.progress().await.0, 0.0);
    // The same file again
    b.manager.queue_next(track(C)).await.unwrap();
    b.fake.change(|p| {
        (p.track, p.position) = (3, 1.0);
        p.serial += 1;
    });
    b.expect(HqpEvent::Advanced).await;
    b.fake.change(|p| {
        (p.state, p.track) = (0, 0);
        p.serial += 1;
    });
    b.expect(HqpEvent::Ended).await;
}

#[tokio::test]
async fn ends_when_the_next_track_does_not_come() {
    let mut b = Bench::playing(track(A)).await;
    b.manager.queue_next(track(B)).await.unwrap();
    b.fake.take_log();
    b.fake.change(|p| p.position = 199.0);
    b.fake.change(|p| (p.state, p.track) = (0, 0));
    b.expect(HqpEvent::Ended).await;
    assert_eq!(b.fake.take_log(), ["Stop"]);
}

#[tokio::test]
async fn repeat_in_hqplayer_does_not_trap_the_queue() {
    let mut b = Bench::playing(track(A)).await;
    b.fake.change(|p| p.position = 199.0);
    b.fake.change(|p| {
        p.position = 0.5;
        p.serial += 1;
    });
    b.expect(HqpEvent::Ended).await;
    assert_eq!(b.fake.take_log(), ["Stop"]);
}

#[tokio::test]
async fn stopped_in_hqplayer_goes_on_from_there() {
    let mut b = Bench::playing(track(A)).await;
    b.fake.change(|p| p.position = 80.5);
    b.fake.change(|p| (p.state, p.track) = (0, 0));
    b.expect(HqpEvent::PlayState { playing: false }).await;
    b.manager.resume().await.unwrap();
    assert_eq!(b.fake.take_log().last().unwrap(), "Seek 80");
}

#[tokio::test]
async fn something_else_in_hqplayer_is_left_alone() {
    let mut b = Bench::playing(track(A)).await;
    b.fake.change(|p| p.playlist = vec![r"E:\other.flac".to_string()]);
    b.expect(HqpEvent::PlayState { playing: false }).await;
    b.manager.pause().await.unwrap();
    b.manager.stop().await.unwrap();
    b.manager.shut_down().await;
    assert!(b.fake.take_log().is_empty());
}

#[tokio::test]
async fn problems_are_reported() {
    let mut b = Bench::new().await;
    b.fake.0.lock().unwrap().refuse_files = true;
    let e = b.manager.play(track(A), 0.0).await.unwrap_err().to_string();
    assert!(e.contains("cannot open"), "{e}");
    b.fake.change(|p| (p.refuse_files, p.never_starts) = (false, true));
    let e = b.manager.play(track(A), 0.0).await.unwrap_err().to_string();
    assert!(e.contains("沒有開始播放"), "{e}");

    // The last request wins
    let (first, second) = tokio::join!(b.manager.play(track(A), 0.0), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        b.fake.0.lock().unwrap().never_starts = false;
        b.manager.play(track(B), 0.0).await
    });
    assert_eq!((first.unwrap(), second.unwrap()), (PlayOutcome::Superseded, PlayOutcome::Playing));

    b.fake.0.lock().unwrap().out = None;
    b.expect(HqpEvent::Failed("與 HQPlayer 的連線已中斷".into())).await;
    b.expect(HqpEvent::ConnectionChanged).await;
    b.expect(HqpEvent::ConnectionChanged).await;
    assert!(b.manager.status().connected);

    b.manager.play(track(C), 0.0).await.unwrap();
    b.fake.take_log();
    assert!(!b.manager.shut_down().await.enabled);
    assert_eq!(b.fake.take_log(), ["Stop"]);
    assert!(b.manager.play(track(C), 0.0).await.is_err());
}
