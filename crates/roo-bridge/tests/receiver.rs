//! Plays files through the real queue, stream server and network to the real rooNAA program, whose
//! simulated DAC writes to a file what a DAC would get.
//! `ROONA_EXE=<path> cargo test -p roo-bridge --test receiver -- --ignored`

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use roo_bridge::session::{Format, Session};
use roo_bridge::{discovery, wire, Bridge};
use roo_slimproto::{PlayOutcome, PlayerEvent, QueueOutcome, Request, SlimEvent, SlimManager, SongInfo};
use roo_streamer::DspStreamOptions;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn noise(seed: u64, bytes: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..bytes)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8 | 1
        })
        .collect()
}

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!("roo_bridge_{}_{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Self(d)
    }

    fn wav(&self, name: &str, rate: u32, bits: u16, data: &[u8]) -> PathBuf {
        let frame = 2 * bits as u32 / 8;
        let mut w = b"RIFF".to_vec();
        w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
        w.extend_from_slice(&rate.to_le_bytes());
        w.extend_from_slice(&(rate * frame).to_le_bytes());
        w.extend_from_slice(&(frame as u16).to_le_bytes());
        w.extend_from_slice(&bits.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(data.len() as u32).to_le_bytes());
        w.extend_from_slice(data);
        let path = self.0.join(name);
        std::fs::write(&path, w).unwrap();
        path
    }

    /// Returns the file and what the DAC must get.
    fn dsf(&self, name: &str, rate: u32, blocks: usize) -> (PathBuf, Vec<u8>) {
        let data = noise(rate as u64, blocks * 8192);
        let mut f = b"DSD \x1c\0\0\0\0\0\0\0".to_vec();
        f.extend_from_slice(&(92 + data.len() as u64).to_le_bytes());
        f.extend_from_slice(&0u64.to_le_bytes());
        f.extend_from_slice(b"fmt \x34\0\0\0\0\0\0\0");
        for v in [1, 0, 2, 2, rate, 1] {
            f.extend_from_slice(&u32::to_le_bytes(v));
        }
        f.extend_from_slice(&(blocks as u64 * 4096 * 8).to_le_bytes());
        f.extend_from_slice(&4096u32.to_le_bytes());
        f.extend_from_slice(&[0; 4]);
        f.extend_from_slice(b"data");
        f.extend_from_slice(&(12 + data.len() as u64).to_le_bytes());
        f.extend_from_slice(&data);
        let path = self.0.join(name);
        std::fs::write(&path, f).unwrap();
        let want = data
            .chunks(8192)
            .flat_map(|b| b[..4096].chunks(4).zip(b[4096..].chunks(4)).flat_map(|(l, r)| [l, r].concat()).collect::<Vec<u8>>())
            .map(u8::reverse_bits)
            .collect();
        (path, want)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Receiver {
    child: Child,
    port: u16,
    web: u16,
    heard: PathBuf,
}

impl Drop for Receiver {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Receiver {
    fn start(dir: &Dir, ppm: i32, settings: &str) -> Self {
        let exe = std::env::var("ROONA_EXE").expect("ROONA_EXE");
        let (port, web, heard) = (free_port(), free_port(), dir.0.join("heard.raw"));
        std::fs::write(dir.0.join("roona.json"), settings).unwrap();
        let child = Command::new(exe)
            .env("ROONA_PORT", port.to_string())
            .env("ROONA_WEB_PORT", web.to_string())
            .env("ROONA_DATA", &dir.0)
            .env("ROONA_SIMULATED_DAC", &heard)
            .env("ROONA_SIMULATED_PPM", ppm.to_string())
            .env("ROONA_MTU", "9000")
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while discovery::search(port, &[], Duration::from_millis(200)).iter().all(|f| f.dac.is_none()) {
            assert!(Instant::now() < deadline, "the receiver does not answer");
        }
        Self { child, port, web, heard }
    }

    fn page(&self, path: &str) -> String {
        use std::io::{Read, Write};
        let mut s = std::net::TcpStream::connect(("127.0.0.1", self.web)).unwrap();
        s.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes()).unwrap();
        let mut all = String::new();
        s.read_to_string(&mut all).unwrap();
        all.split_once("\r\n\r\n").unwrap().1.to_string()
    }

    /// What the receiver shows at the moment.
    fn now(&self) -> serde_json::Value {
        serde_json::from_str::<serde_json::Value>(&self.page("/api/status")).unwrap()["now"].clone()
    }

    fn until(&self, what: &str, f: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let n = self.now();
            if f(&n) {
                return n;
            }
            assert!(Instant::now() < deadline, "{what}: {n}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// Everything the DAC got, without the silence before the first sound.
    fn heard(&self, silence: u8) -> Vec<u8> {
        let all = std::fs::read(&self.heard).unwrap();
        let start = all.chunks(8).position(|f| f.iter().any(|b| *b != silence)).expect("only silence") * 8;
        all[start..].to_vec()
    }
}

struct Setup {
    manager: SlimManager,
    events: mpsc::Receiver<PlayerEvent>,
    links: mpsc::Receiver<serde_json::Value>,
    id: String,
    _bridge: Bridge,
}

async fn connect(r: &Receiver) -> Setup {
    let stream = free_port();
    tokio::spawn(async move { roo_streamer::StreamServer::new(stream).run().await.unwrap() });
    let manager = SlimManager::with_ports(free_port(), stream, None);
    let (tx, events) = mpsc::channel();
    let (told, links) = mpsc::channel();
    manager.on_event(move |e| match e {
        SlimEvent::Player { event, .. } => drop(tx.send(event)),
        SlimEvent::Link { quality, .. } => drop(told.send(quality)),
        _ => {}
    });
    let bridge = Bridge::start_on(manager.start_internal().await.unwrap(), r.port).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while manager.devices().first().is_none_or(|d| !d.name.starts_with("rooNA")) {
        assert!(Instant::now() < deadline, "not in the device list");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let id = manager.devices()[0].id.clone();
    manager.set_volume(&id, 100).unwrap();
    Setup { manager, events, links, id, _bridge: bridge }
}

impl Setup {
    async fn until_end(&self) -> Vec<PlayerEvent> {
        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(40);
        while seen.last() != Some(&PlayerEvent::Ended) {
            assert!(Instant::now() < deadline, "no end: {seen:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
            seen.extend(self.events.try_iter().filter(|e| !matches!(e, PlayerEvent::Progress { .. })));
        }
        seen
    }
}

fn opts(path: &Path) -> DspStreamOptions {
    serde_json::from_value(serde_json::json!({ "file_path": path, "target_rate": 0, "dsd_mode": null, "peq_json": null, "conv_json": null })).unwrap()
}

fn same(got: &[u8], want: &[u8]) {
    let n = got.iter().zip(want).take_while(|(a, b)| a == b).count();
    assert!(n >= want.len(), "byte {n} of {} differs", want.len());
}

fn widened(data: &[u8], bytes: usize) -> Vec<u8> {
    data.chunks(bytes).flat_map(|s| [vec![0; 4 - bytes], s.to_vec()].concat()).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ROONA_EXE"]
async fn two_tracks_arrive_bit_for_bit_without_a_gap() {
    let dir = Dir::new("pcm");
    let r = Receiver::start(&dir, 80, "{}");
    let s = connect(&r).await;
    let (a, b) = (noise(1, 96_000 * 6 * 3), noise(2, 96_000 * 4 * 2));
    assert_eq!(s.manager.play(&s.id, opts(&dir.wav("a.wav", 96_000, 24, &a))).await.unwrap(), PlayOutcome::Playing { rate: 96_000, bits: 24 });
    assert_eq!(s.manager.queue_next(&s.id, opts(&dir.wav("b.wav", 96_000, 16, &b))).await.unwrap(), QueueOutcome::Queued);
    assert_eq!(s.until_end().await, [PlayerEvent::Advanced, PlayerEvent::Ended]);
    same(&r.heard(0), &[widened(&a, 3), widened(&b, 2)].concat());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ROONA_EXE"]
async fn dsd512_arrives_bit_for_bit() {
    let dir = Dir::new("dsd");
    let r = Receiver::start(&dir, -60, "{}");
    let s = connect(&r).await;
    let (file, want) = dir.dsf("a.dsf", 22_579_200, 22_579_200 / 8 / 4096 * 4);
    let request = Request { opts: opts(&file), direct_dsd: true, episode: None, info: None };
    assert_eq!(s.manager.play(&s.id, request).await.unwrap(), PlayOutcome::Playing { rate: 22_579_200, bits: 1 });
    assert_eq!(s.until_end().await, [PlayerEvent::Ended]);
    same(&r.heard(0x69), &want);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ROONA_EXE"]
async fn pause_jump_volume_and_another_rate() {
    let dir = Dir::new("control");
    let r = Receiver::start(&dir, 0, "{}");
    let s = connect(&r).await;
    let (a, b) = (noise(3, 44_100 * 6 * 10), noise(4, 48_000 * 6 * 2));
    s.manager.play(&s.id, opts(&dir.wav("a.wav", 44_100, 24, &a))).await.unwrap();
    let position = |s: &Setup| {
        s.events.try_iter().filter_map(|e| if let PlayerEvent::Progress { position, .. } = e { Some(position) } else { None }).last()
    };
    tokio::time::sleep(Duration::from_millis(3500)).await;
    s.manager.pause(&s.id).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    position(&s);
    let len = std::fs::metadata(&r.heard).unwrap().len();
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(std::fs::metadata(&r.heard).unwrap().len() > len, "the DAC keeps getting silence");
    let tail = std::fs::read(&r.heard).unwrap();
    assert!(tail[tail.len() - 40_000..].iter().all(|b| *b == 0));
    s.manager.resume(&s.id).await.unwrap();
    s.manager.seek(&s.id, 8.0).await.unwrap();
    assert_eq!(s.until_end().await, [PlayerEvent::Ended]);
    let all = r.heard(0);
    let end = widened(&a[44_100 * 6 * 8..], 3);
    assert!(all.windows(end.len()).step_by(8).any(|w| w[..64] == end[..64] && w == end), "the part after the jump is complete");

    s.manager.play(&s.id, opts(&dir.wav("b.wav", 48_000, 24, &b))).await.unwrap();
    s.manager.queue_next(&s.id, opts(&dir.wav("c.wav", 96_000, 24, &b))).await.unwrap();
    assert_eq!(s.until_end().await, [PlayerEvent::Advanced, PlayerEvent::Ended]);

    s.manager.set_volume(&s.id, 50).unwrap();
    s.manager.play(&s.id, opts(&dir.wav("e.wav", 48_000, 24, &b))).await.unwrap();
    assert_eq!(s.until_end().await, [PlayerEvent::Ended]);
    let all = r.heard(0);
    let gain = roo_slimproto::protocol::volume_gain(50) as i64;
    let quiet: Vec<u8> = widened(&b, 3).chunks_exact(4).flat_map(|v| {
        let v = i32::from_le_bytes([v[0], v[1], v[2], v[3]]) as i64;
        (((v * gain + 32768) >> 16) as i32).to_le_bytes()
    }).collect();
    assert!(all.windows(quiet.len()).step_by(8).any(|w| w[..64] == quiet[..64] && w == quiet), "the volume is in what is sent");

    s.manager.set_volume(&s.id, 0).unwrap();
    let before = std::fs::metadata(&r.heard).unwrap().len() as usize;
    s.manager.play(&s.id, opts(&dir.wav("d.wav", 48_000, 24, &b))).await.unwrap();
    s.until_end().await;
    assert!(std::fs::read(&r.heard).unwrap()[before + 200_000..].iter().all(|b| *b == 0), "silent at volume 0");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ROONA_EXE"]
async fn position_and_network_are_told_every_second() {
    let dir = Dir::new("live");
    let r = Receiver::start(&dir, 0, "{}");
    let s = connect(&r).await;
    let a = dir.wav("a.wav", 48_000, 16, &noise(1, 48_000 * 4 * 30));
    s.manager.play(&s.id, opts(&a)).await.unwrap();
    let begun = Instant::now();
    let (mut positions, mut links) = (Vec::new(), Vec::new());
    let mut jumped = false;
    while begun.elapsed() < Duration::from_secs(12) {
        let at = begun.elapsed().as_secs_f64();
        if at > 6.0 && !jumped {
            jumped = true;
            s.manager.seek(&s.id, 20.0).await.unwrap();
        }
        positions.extend(s.events.try_iter().filter_map(|e| if let PlayerEvent::Progress { position, .. } = e { Some((at, position)) } else { None }));
        links.extend(s.links.try_iter().map(|q| (at, q["level"].as_u64())));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for all in [positions.iter().map(|p| p.0).collect::<Vec<_>>(), links.iter().map(|l| l.0).collect()] {
        // The jump takes a moment itself
        assert!(all.len() >= 9 && all.windows(2).all(|w| w[1] - w[0] < 2.5), "{positions:?} {links:?}");
    }
    assert!(positions.iter().all(|p| p.1 < 7.0 || (20.0..27.0).contains(&p.1)), "{positions:?}");
    assert!(positions.last().unwrap().1 > 23.0, "{positions:?}");
    assert!(links.iter().filter(|l| (3.0..6.0).contains(&l.0)).all(|l| l.1 > Some(400)), "{links:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ROONA_EXE"]
async fn songs_are_shown_while_they_are_heard() {
    let dir = Dir::new("songs");
    let r = Receiver::start(&dir, 0, "{}");
    let s = connect(&r).await;
    let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../frontend/icon.png");
    std::fs::create_dir_all(dir.0.join("art")).unwrap();
    std::fs::copy(icon, dir.0.join("art/a.png")).unwrap();
    roo_streamer::register_cover_dirs(vec![dir.0.join("art")]);
    let song = |title: &str, file: &Path, cover: Option<&str>| {
        let cover = cover.map(|c| dir.0.join("art").join(c).to_string_lossy().into_owned());
        let info = SongInfo { title: title.into(), artist: "歌手".into(), format: "WAV".into(), cover: roo_streamer::register_screen_cover(cover, Some(file.to_string_lossy().into())), ..Default::default() };
        Request { info: Some(Arc::new(info)), ..opts(file).into() }
    };
    let (a, b) = (dir.wav("a.wav", 48_000, 16, &noise(1, 48_000 * 4 * 5)), dir.wav("b.wav", 48_000, 16, &noise(2, 48_000 * 4 * 4)));
    s.manager.play(&s.id, song("A", &a, Some("a.png"))).await.unwrap();
    s.manager.queue_next(&s.id, song("B", &b, None)).await.unwrap();
    let began = Instant::now();
    let n = r.until("the first song", |n| n["title"] == "A" && n["cover"].is_string());
    assert_eq!((&n["artist"], &n["duration_s"], n["format"].as_str()), (&"歌手".into(), &5.0.into(), Some("WAV")));
    let n = r.until("the second song", |n| n["title"] == "B");
    assert!(n["position_s"].as_f64().unwrap() < 0.5 && began.elapsed() > Duration::from_secs(3), "{n}, after {:?}", began.elapsed());
    assert!(n["cover"].is_null());
    s.manager.seek(&s.id, 2.0).await.unwrap();
    r.until("the position after a jump", |n| n["title"] == "B" && n["position_s"].as_f64().is_some_and(|p| (1.9..3.0).contains(&p)));
    s.until_end().await;
    r.until("nothing after the end", |n| n.is_null());

    // Podcasts and live sources tell their titles separately, before the start or during it
    let live = |title: &str, position_ms| SongInfo { title: title.into(), speed: 1.0, position_ms, duration_ms: Some(60_000), ..Default::default() };
    s.manager.show_song(&s.id, live("C", 30_000)).unwrap();
    s.manager.play(&s.id, opts(&a)).await.unwrap();
    r.until("a title from before the start", |n| n["title"] == "C" && n["position_s"].as_f64().is_some_and(|p| (30.0..34.0).contains(&p)));
    s.manager.show_song(&s.id, live("D", 0)).unwrap();
    r.until("the next title", |n| n["title"] == "D" && n["position_s"].as_f64().is_some_and(|p| p < 1.0));
}

/// Passes on UDP and TCP. Drops, repeats and reorders UDP packets, and cuts the TCP connections.
struct BadNetwork {
    port: u16,
    cut: Arc<AtomicBool>,
    /// Holds everything back for a moment again and again, as Wi-Fi does. Milliseconds.
    stall: Arc<AtomicU64>,
    /// Largest IP packet that gets through, as with a switch without jumbo frames.
    limit: Arc<AtomicU64>,
    dropped: Arc<AtomicU64>,
}

impl BadNetwork {
    fn start(to: u16) -> Self {
        use std::net::{TcpListener, TcpStream, UdpSocket};
        let port = free_port();
        let (cut, dropped, stall) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let limit = Arc::new(AtomicU64::new(9000));
        let front = UdpSocket::bind(("127.0.0.1", port)).unwrap();
        let back = UdpSocket::bind("127.0.0.1:0").unwrap();
        back.connect(("127.0.0.1", to)).unwrap();
        let sender = Arc::new(std::sync::Mutex::new(None));
        {
            let (front, back, sender) = (front.try_clone().unwrap(), back.try_clone().unwrap(), sender.clone());
            let (dropped, cut, stall, limit) = (dropped.clone(), cut.clone(), stall.clone(), limit.clone());
            std::thread::spawn(move || {
                let mut buf = [0u8; 9000];
                let mut held: Option<Vec<u8>> = None;
                let mut n = 0u64;
                let mut stalled = Instant::now();
                while let Ok((len, from)) = front.recv_from(&mut buf) {
                    if stalled.elapsed() > Duration::from_millis(700) {
                        std::thread::sleep(Duration::from_millis(stall.load(Ordering::SeqCst)));
                        stalled = Instant::now();
                    }
                    *sender.lock().unwrap() = Some(from);
                    if len as u64 + 28 > limit.load(Ordering::SeqCst) {
                        continue;
                    }
                    n += 1;
                    let x = n.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56;
                    if x < 8 || cut.load(Ordering::SeqCst) {
                        dropped.fetch_add(1, Ordering::SeqCst);
                    } else if x < 12 && held.is_none() {
                        held = Some(buf[..len].to_vec());
                    } else {
                        let _ = back.send(&buf[..len]);
                        if x > 250 {
                            let _ = back.send(&buf[..len]);
                        }
                        if let Some(h) = held.take() {
                            let _ = back.send(&h);
                        }
                    }
                }
            });
        }
        std::thread::spawn(move || {
            let mut buf = [0u8; 9000];
            loop {
                let Ok(len) = back.recv(&mut buf) else { continue };
                if let Some(to) = *sender.lock().unwrap() {
                    let _ = front.send_to(&buf[..len], to);
                }
            }
        });
        let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
        let cut2 = cut.clone();
        std::thread::spawn(move || {
            for a in listener.incoming().flatten() {
                if cut2.load(Ordering::SeqCst) {
                    continue;
                }
                let b = TcpStream::connect(("127.0.0.1", to)).unwrap();
                for (mut x, mut y) in [(a.try_clone().unwrap(), b.try_clone().unwrap()), (b.try_clone().unwrap(), a.try_clone().unwrap())] {
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut x, &mut y);
                        let _ = y.shutdown(std::net::Shutdown::Both);
                    });
                }
                let cut = cut2.clone();
                std::thread::spawn(move || {
                    while !cut.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let _ = a.shutdown(std::net::Shutdown::Both);
                    let _ = b.shutdown(std::net::Shutdown::Both);
                });
            }
        });
        Self { port, cut, stall, limit, dropped }
    }
}

fn send_all(session: &Session, format: Format, bits: u16, data: &[u8], during: impl FnOnce()) -> roo_bridge::session::Snapshot {
    let id = session.open(format, bits, 300, None).unwrap();
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            for part in data.chunks(8000) {
                assert!(session.write(id, part, &stop), "{:?}", session.snapshot(id));
            }
            assert!(session.set_end(id, true));
        });
        during();
    });
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let s = session.snapshot(id).unwrap();
        assert_eq!(s.failed, None);
        if s.ended {
            return s;
        }
        assert!(Instant::now() < deadline, "{s:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "needs ROONA_EXE"]
fn a_title_that_changes_during_an_interruption_is_shown_after_it() {
    let dir = Dir::new("cut_title");
    let r = Receiver::start(&dir, 0, "{}");
    let net = BadNetwork::start(r.port);
    let session = Session::connect(([127, 0, 0, 1], net.port).into(), "test").unwrap();
    let id = session.open(Format { dsd: false, rate: 48_000 }, 16, 300, None).unwrap();
    let song = |title: &str| serde_json::json!({ "title": title, "speed": 1.0, "position_ms": 0, "port": 1 });
    let (stop, began) = (AtomicBool::new(false), Instant::now());
    std::thread::scope(|t| {
        t.spawn(|| while began.elapsed() < Duration::from_secs(15) && session.write(id, &[0; 8000], &stop) {});
        session.show(id, Some(0), &song("before"));
        r.until("the first title", |n| n["title"] == "before");
        net.cut.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(300));
        session.show(id, None, &song("during"));
        net.cut.store(false, Ordering::SeqCst);
        r.until("the title from the interruption", |n| n["title"] == "during");
        stop.store(true, Ordering::SeqCst);
    });
}

/// 3% of the packets are lost, and the cable is out for a moment.
#[test]
#[ignore = "needs ROONA_EXE"]
fn losses_and_a_cut_connection_are_not_heard() {
    let dir = Dir::new("bad");
    let r = Receiver::start(&dir, 100, r#"{"transport":{"buffer_ms":2000}}"#);
    let net = BadNetwork::start(r.port);
    let session = Session::connect(format!("127.0.0.1:{}", net.port).parse().unwrap(), "test").unwrap();
    let data = noise(5, 192_000 * 8 * 6);
    let s = send_all(&session, Format { dsd: false, rate: 192_000 }, 32, &data, || {
        std::thread::sleep(Duration::from_millis(2500));
        net.cut.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(600));
        net.cut.store(false, Ordering::SeqCst);
    });
    assert!(net.dropped.load(Ordering::SeqCst) > 100);
    assert_eq!(s.underruns, 0);
    same(&r.heard(0), &data);
}

/// Jumbo frames are used as far as the network carries them, otherwise smaller packets.
#[test]
#[ignore = "needs ROONA_EXE"]
fn large_packets_only_where_they_arrive() {
    let data = noise(7, 22_579_200 / 4 * 2);
    for (limit, expected) in [(9000, 9000), (4200, 4000), (1500, 1500)] {
        let dir = Dir::new(&format!("jumbo{limit}"));
        let r = Receiver::start(&dir, 0, r#"{"network":{"jumbo":true},"transport":{"mtu":9000}}"#);
        let net = BadNetwork::start(r.port);
        net.limit.store(limit, Ordering::SeqCst);
        let session = Session::connect(format!("127.0.0.1:{}", net.port).parse().unwrap(), "test").unwrap();
        let mut largest = 0;
        let s = send_all(&session, Format { dsd: true, rate: 22_579_200 }, 1, &data, || {
            std::thread::sleep(Duration::from_millis(300));
            let v: serde_json::Value = serde_json::from_str(&r.page("/api/status")).unwrap();
            largest = v["stream"]["largest"].as_u64().unwrap();
        });
        // Only full frames are sent
        assert!((expected - 16..=expected).contains(&largest), "{limit}: {largest}");
        assert_eq!(s.underruns, 0);
        same(&r.heard(0x69), &data);
    }
}

/// The settings of 低延遲 on the page of rooNAA.
#[test]
#[ignore = "needs ROONA_EXE"]
fn low_latency_survives_the_stalls_of_wifi() {
    let dir = Dir::new("stall");
    let buffer = std::env::var("ROONA_BUFFER").unwrap_or("200".into());
    let r = Receiver::start(&dir, 0, &format!(r#"{{"transport":{{"buffer_ms":{buffer},"info_us":5000}}}}"#));
    let net = BadNetwork::start(r.port);
    net.stall.store(80, Ordering::SeqCst);
    let session = Session::connect(format!("127.0.0.1:{}", net.port).parse().unwrap(), "test").unwrap();
    let data = noise(6, 192_000 * 8 * 6);
    let s = send_all(&session, Format { dsd: false, rate: 192_000 }, 32, &data, || {});
    assert_eq!(s.underruns, 0);
    same(&r.heard(0), &data);
}

/// Prints what the receiver measured. For numbers of a computer run it there in release mode.
#[test]
#[ignore = "needs ROONA_EXE"]
fn measured_intervals() {
    let cases = [
        ("44.1 kHz, even", false, 44_100, r#""pacing":"auto""#),
        ("44.1 kHz, fixed 1000 us", false, 44_100, r#""pacing":"fixed","interval_us":1000"#),
        ("DSD256, even", true, 11_289_600, r#""pacing":"auto""#),
        ("DSD512, even", true, 22_579_200, r#""pacing":"auto""#),
        ("DSD512, power saving", true, 22_579_200, r#""pacing":"auto","limit_us":1000,"timing":"light""#),
        ("DSD512, random 300-1500 us", true, 22_579_200, r#""pacing":"random","interval_min_us":300,"interval_us":1500"#),
        ("DSD512, bursts", true, 22_579_200, r#""pacing":"fixed","interval_us":20000"#),
    ];
    for (name, dsd, rate, transport) in cases {
        let dir = Dir::new("interval");
        let r = Receiver::start(&dir, 50, &format!(r#"{{"transport":{{{transport}}}}}"#));
        let session = Session::connect(format!("127.0.0.1:{}", r.port).parse().unwrap(), "test").unwrap();
        let format = Format { dsd, rate };
        let id = session.open(format, 32, 300, None).unwrap();
        let stop = AtomicBool::new(false);
        let block = noise(1, 8000);
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(6) {
            assert!(session.write(id, &block, &stop));
        }
        let v: serde_json::Value = serde_json::from_str(&r.page("/api/status")).unwrap();
        let s = session.snapshot(id).unwrap();
        println!("{name}: {} | lost {} underruns {} drift {:.0} ppm buffer {:.0} ms", v["intervals"], v["stream"]["lost"], s.underruns, s.drift_ppm, v["stream"]["buffer_ms"].as_f64().unwrap());
        assert_eq!((s.underruns, v["stream"]["largest"].as_u64().unwrap() <= 1500), (0, true));
        assert_eq!(wire::VERSION, 1);
    }
}

/// Plays 48 kHz noise into a receiver that is already running, and leaves what was sent in ROONA_SENT.
#[test]
#[ignore = "needs ROONA_ADDRESS"]
fn plays_into_a_running_receiver() {
    let address = std::env::var("ROONA_ADDRESS").expect("ROONA_ADDRESS").parse().unwrap();
    let data = widened(&noise(11, 48_000 * 4 * 8), 2);
    let session = Session::connect(address, "test").unwrap();
    let s = send_all(&session, Format { dsd: false, rate: 48_000 }, 16, &data, || {});
    println!("{s:?}");
    if let Ok(path) = std::env::var("ROONA_SENT") {
        std::fs::write(path, &data).unwrap();
    }
}
