//! A player that keeps what it receives, connected to the real server and the real audio streams.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use roo_slimproto::protocol::{AudioFormat, PcmFormat};
use roo_slimproto::{PlayOutcome, PlayerEvent, QueueOutcome, SlimEvent, SlimManager};
use roo_streamer::DspStreamOptions;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

const ID: &str = "slim:02:00:00:00:00:01";

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn samples(seed: u64, frames: usize, bits: u16) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..frames * 2 * bits as usize / 8)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8
        })
        .collect()
}

struct TempWav(PathBuf);

impl TempWav {
    fn new(name: &str, rate: u32, bits: u16, data: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!("roo_slim_{}_{name}.wav", std::process::id()));
        let frame = 2 * bits as u32 / 8;
        let mut w = Vec::new();
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&2u16.to_le_bytes());
        w.extend_from_slice(&rate.to_le_bytes());
        w.extend_from_slice(&(rate * frame).to_le_bytes());
        w.extend_from_slice(&(frame as u16).to_le_bytes());
        w.extend_from_slice(&bits.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(data.len() as u32).to_le_bytes());
        w.extend_from_slice(data);
        std::fs::write(&path, w).unwrap();
        Self(path)
    }

    fn opts(&self) -> DspStreamOptions {
        opts(&self.0)
    }
}

impl Drop for TempWav {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn opts(path: &Path) -> DspStreamOptions {
    serde_json::from_value(serde_json::json!({ "file_path": path, "target_rate": 0, "dsd_mode": null, "peq_json": null, "conv_json": null })).unwrap()
}

struct Setup {
    manager: SlimManager,
    events: UnboundedReceiver<PlayerEvent>,
    control: u16,
    stream: u16,
}

async fn setup() -> Setup {
    let (control, stream) = (free_port(), free_port());
    tokio::spawn(async move { roo_streamer::StreamServer::new(stream).run().await.unwrap() });
    let manager = SlimManager::with_ports(control, stream, None);
    let (tx, events) = unbounded_channel();
    manager.on_event(move |e| {
        if let SlimEvent::Player { event, .. } = e {
            let _ = tx.send(event);
        }
    });
    assert_eq!(manager.start_server().await.error, None);
    Setup { manager, events, control, stream }
}

struct FakePlayer {
    socket: TcpStream,
    stream_port: u16,
}

impl FakePlayer {
    async fn connect(s: &Setup, max_rate: u32) -> Self {
        let mut socket = TcpStream::connect(("127.0.0.1", s.control)).await.unwrap();
        let mut hello = vec![12, 0, 2, 0, 0, 0, 0, 1];
        hello.extend_from_slice(&[0; 28]);
        hello.extend_from_slice(format!("Model=squeezelite,ModelName=SqueezeLite,MaxSampleRate={max_rate},dsf,dff,pcm").as_bytes());
        socket.write_all(b"HELO").await.unwrap();
        socket.write_all(&(hello.len() as u32).to_be_bytes()).await.unwrap();
        socket.write_all(&hello).await.unwrap();
        let mut p = Self { socket, stream_port: s.stream };
        p.expect(b"setd").await;
        p.expect(b"aude").await;
        p.expect(b"audg").await;
        assert_eq!(p.expect(b"strm").await[0], b'q');
        p
    }

    async fn message(&mut self) -> ([u8; 4], Vec<u8>) {
        tokio::time::timeout(Duration::from_secs(20), async {
            let len = self.socket.read_u16().await.unwrap() as usize;
            let mut d = vec![0u8; len];
            self.socket.read_exact(&mut d).await.unwrap();
            ([d[0], d[1], d[2], d[3]], d[4..].to_vec())
        })
        .await
        .expect("no message from the server")
    }

    /// The next message, without the periodic status queries.
    async fn expect(&mut self, opcode: &[u8; 4]) -> Vec<u8> {
        loop {
            let (op, data) = self.message().await;
            if &op == b"strm" && data[0] == b't' {
                continue;
            }
            assert_eq!(std::str::from_utf8(&op), std::str::from_utf8(opcode));
            return data;
        }
    }

    async fn stat(&mut self, event: &[u8; 4], elapsed_ms: u32) {
        let mut d = vec![0u8; 53];
        d[..4].copy_from_slice(event);
        d[33..37].copy_from_slice(&1000u32.to_be_bytes());
        d[43..47].copy_from_slice(&elapsed_ms.to_be_bytes());
        self.socket.write_all(b"STAT").await.unwrap();
        self.socket.write_all(&53u32.to_be_bytes()).await.unwrap();
        self.socket.write_all(&d).await.unwrap();
    }

    /// Fetches the audio of the next start message. Returns its format codes and the samples.
    async fn fetch(&mut self) -> (String, Vec<u8>) {
        let strm = loop {
            let d = self.expect(b"strm").await;
            if d[0] == b's' {
                break d;
            }
        };
        assert_eq!(u16::from_be_bytes([strm[18], strm[19]]), self.stream_port);
        let mut http = TcpStream::connect(("127.0.0.1", self.stream_port)).await.unwrap();
        http.write_all(&strm[24..]).await.unwrap();
        self.stat(b"STMc", 0).await;
        let mut all = Vec::new();
        http.read_to_end(&mut all).await.unwrap();
        let body = all.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let status = String::from_utf8_lossy(&all[..12]).into_owned();
        assert!(status.ends_with("206") || status.ends_with("200"), "{status}");
        (String::from_utf8_lossy(&strm[1..7]).into_owned(), all[body..].to_vec())
    }
}

async fn next_event(s: &mut Setup) -> PlayerEvent {
    tokio::time::timeout(Duration::from_secs(10), s.events.recv()).await.unwrap().unwrap()
}

fn same(got: &[u8], want: &[u8]) {
    assert_eq!(got.len(), want.len(), "length");
    if let Some(i) = got.iter().zip(want).position(|(a, b)| a != b) {
        panic!("byte {i} differs: got {:?}, want {:?}", &got[i / 6 * 6..][..6], &want[i / 6 * 6..][..6]);
    }
}

fn lead_in(rate: usize, frame: usize) -> usize {
    rate * 8 / 10 * frame
}

#[tokio::test(flavor = "multi_thread")]
async fn untouched_samples_arrive_and_the_next_track_follows_without_a_gap() {
    let mut s = setup().await;
    let (a, b) = (samples(1, 44_100 * 3, 24), samples(2, 44_100 * 2, 24));
    let (fa, fb) = (TempWav::new("a", 44_100, 24, &a), TempWav::new("b", 44_100, 24, &b));
    let mut p = FakePlayer::connect(&s, 192_000).await;
    assert_eq!(s.manager.devices()[0].id, ID);

    assert_eq!(s.manager.play(ID, fa.opts()).await.unwrap(), PlayOutcome::Playing { rate: 44_100, bits: 24 });
    let (format, got) = p.fetch().await;
    assert_eq!(format, "1p2321");
    let lead = lead_in(44_100, 6);
    assert!(got[..lead].iter().all(|b| *b == 0));
    same(&got[lead..], &a);

    p.stat(b"STMs", 0).await;
    assert_eq!(s.manager.queue_next(ID, fb.opts()).await.unwrap(), QueueOutcome::Queued);
    p.stat(b"STMd", 500).await;
    let (_, got) = p.fetch().await;
    same(&got, &b);
    assert_eq!(s.manager.queue_next(ID, fa.opts()).await.unwrap(), QueueOutcome::TooLate);

    p.stat(b"STMt", 2_800).await;
    let PlayerEvent::Progress { position, duration, .. } = next_event(&mut s).await else { panic!() };
    assert!((position - 2.0).abs() < 1e-6 && (duration - 3.0).abs() < 1e-6, "{position} of {duration}");
    p.stat(b"STMd", 3_500).await;
    p.stat(b"STMs", 0).await;
    assert_eq!(next_event(&mut s).await, PlayerEvent::Advanced);
    p.stat(b"STMu", 2_000).await;
    assert_eq!(next_event(&mut s).await, PlayerEvent::Ended);
}

#[tokio::test(flavor = "multi_thread")]
async fn sixteen_and_thirty_two_bits_keep_their_values() {
    let s = setup().await;
    let mut p = FakePlayer::connect(&s, 384_000).await;

    let a = samples(3, 48_000, 16);
    let f = TempWav::new("16", 48_000, 16, &a);
    s.manager.play(ID, f.opts()).await.unwrap();
    let (format, got) = p.fetch().await;
    assert_eq!(format, "1p2421");
    let widened: Vec<u8> = a.chunks(2).flat_map(|c| [0, c[0], c[1]]).collect();
    same(&got[lead_in(48_000, 6)..], &widened);

    let a = samples(4, 384_000, 32);
    let f = TempWav::new("32", 384_000, 32, &a);
    s.manager.play(ID, DspStreamOptions { pcm_bits: Some(32), ..f.opts() }).await.unwrap();
    let (format, got) = p.fetch().await;
    assert_eq!(format, "1p3>21");
    same(&got[lead_in(384_000, 8)..], &a);
}

#[tokio::test(flavor = "multi_thread")]
async fn jump_starts_at_the_position_also_after_a_pause() {
    let mut s = setup().await;
    let a = samples(5, 44_100 * 4, 24);
    let f = TempWav::new("seek", 44_100, 24, &a);
    let mut p = FakePlayer::connect(&s, 192_000).await;
    s.manager.play(ID, f.opts()).await.unwrap();
    p.fetch().await;
    p.stat(b"STMs", 0).await;
    p.stat(b"STMt", 1_800).await;
    next_event(&mut s).await;

    s.manager.seek(ID, 2.0).await.unwrap();
    let (_, got) = p.fetch().await;
    same(&got, &a[44_100 * 2 * 6..]);
    p.stat(b"STMs", 0).await;

    s.manager.pause(ID).unwrap();
    assert_eq!(p.expect(b"strm").await[0], b'p');
    s.manager.seek(ID, 3.0).await.unwrap();
    assert_eq!(p.expect(b"strm").await[0], b'q');
    s.manager.resume(ID).await.unwrap();
    let (_, got) = p.fetch().await;
    same(&got, &a[44_100 * 3 * 6..]);

    s.manager.pause(ID).unwrap();
    s.manager.resume(ID).await.unwrap();
    assert_eq!(p.expect(b"strm").await[0], b'p');
    assert_eq!(p.expect(b"strm").await[0], b'u');
    s.manager.stop(ID).unwrap();
    assert_eq!(p.expect(b"strm").await[0], b'q');
}

#[tokio::test(flavor = "multi_thread")]
async fn other_effects_reach_the_player_in_the_same_stream() {
    let s = setup().await;
    // Quiet enough for the limiter to leave it alone
    let mut a = samples(9, 96_000 * 60, 24);
    a.chunks_mut(3).for_each(|s| s[2] = ((s[2] as i8) >> 3) as u8);
    let f = TempWav::new("effects", 96_000, 24, &a);
    let mut p = FakePlayer::connect(&s, 192_000).await;
    s.manager.play(ID, f.opts()).await.unwrap();
    let strm = loop {
        let d = p.expect(b"strm").await;
        if d[0] == b's' {
            break d;
        }
    };
    let mut http = TcpStream::connect(("127.0.0.1", p.stream_port)).await.unwrap();
    http.write_all(&strm[24..]).await.unwrap();
    let mut got = vec![0u8; 100_000];
    http.read_exact(&mut got).await.unwrap();
    p.stat(b"STMc", 0).await;
    p.stat(b"STMs", 0).await;

    let mut quiet = f.opts();
    quiet.gain_db = Some(-20.0);
    let change = s.manager.change_effects(ID, quiet.clone().into()).await.unwrap();
    let roo_streamer::StreamChange::Changed { at_sec } = change else { panic!("{change:?}") };
    let mut other_rate = quiet;
    other_rate.target_rate = 192_000;
    assert_eq!(s.manager.change_effects(ID, other_rate.into()).await.unwrap(), roo_streamer::StreamChange::Impossible);
    http.read_to_end(&mut got).await.unwrap();

    let body = got.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let got = &got[body..];
    let lead = got.len() - a.len();
    let at = (at_sec * 96_000.0) as usize * 6;
    same(&got[lead..][..96_000 * 6], &a[..96_000 * 6]);
    let value = |b: &[u8]| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f64;
    for (g, w) in got[lead..][..at].chunks(3).zip(a.chunks(3)) {
        assert!((value(g) - value(w)).abs() < 4.0, "{} {}", value(g), value(w));
    }
    let after = at + 96_000 / 2 * 6;
    for (g, w) in got[lead + after..].chunks(3).zip(a[after..].chunks(3)) {
        assert!((value(g) - value(w) * 0.1).abs() < 4.0, "{} {}", value(g), value(w));
    }
    s.manager.stop(ID).unwrap();
    assert_eq!(p.expect(b"strm").await[0], b'q');
}

#[tokio::test(flavor = "multi_thread")]
async fn rate_stays_within_what_the_player_supports() {
    let s = setup().await;
    let f = TempWav::new("hi", 192_000, 24, &samples(6, 192_000, 24));
    let mut p = FakePlayer::connect(&s, 96_000).await;
    assert_eq!(s.manager.play(ID, f.opts()).await.unwrap(), PlayOutcome::Playing { rate: 96_000, bits: 24 });
    assert_eq!(p.fetch().await.0, "1p2921");
}

#[tokio::test(flavor = "multi_thread")]
async fn track_at_another_rate_begins_with_silence() {
    let s = setup().await;
    let b = samples(8, 48_000, 24);
    let (fa, fb) = (TempWav::new("r1", 44_100, 24, &samples(7, 44_100, 24)), TempWav::new("r2", 48_000, 24, &b));
    let mut p = FakePlayer::connect(&s, 192_000).await;
    s.manager.play(ID, fa.opts()).await.unwrap();
    p.fetch().await;
    p.stat(b"STMs", 0).await;
    p.stat(b"STMd", 100).await;
    s.manager.queue_next(ID, fb.opts()).await.unwrap();
    let (format, got) = p.fetch().await;
    assert_eq!(format, "1p2421");
    same(&got[lead_in(48_000, 6)..], &b);
}

fn dsf_info(data: &[u8]) -> roo_decoder::DsfInfo {
    let i = roo_decoder::parse_dsf(&mut std::io::Cursor::new(data)).unwrap();
    assert_eq!(i.data_size as usize, data.len() - 92);
    assert_eq!(i.sample_count % 32, 0);
    i
}

fn dsd(f: &TempWav, mode: &str) -> DspStreamOptions {
    DspStreamOptions { dsd_mode: Some(mode.into()), target_rate: 88_200, ..f.opts() }
}

#[tokio::test(flavor = "multi_thread")]
async fn dsd_is_sent_as_far_as_the_player_takes_it() {
    let s = setup().await;
    let f = TempWav::new("d1", 48_000, 24, &samples(11, 12_000, 24));
    let mut p = FakePlayer::connect(&s, 705_600).await;
    s.manager.set_volume(ID, 100).unwrap();
    p.expect(b"audg").await;
    for (opts, rate) in [
        (dsd(&f, "dsd512"), 22_579_200),
        // DSD512 of the 48 kHz family needs 768 kHz
        (DspStreamOptions { dsd_48k: Some(true), ..dsd(&f, "dsd512") }, 22_579_200),
        (DspStreamOptions { dsd_48k: Some(true), ..dsd(&f, "dsd256") }, 12_288_000),
    ] {
        assert_eq!(s.manager.play(ID, opts).await.unwrap(), PlayOutcome::Playing { rate, bits: 1 });
        let (format, got) = p.fetch().await;
        assert_eq!(format, "1d????");
        assert_eq!(dsf_info(&got).dsd_rate, rate);
    }
    drop(p);

    let mut p = FakePlayer::connect(&s, 384_000).await;
    assert_eq!(s.manager.play(ID, dsd(&f, "dsd512")).await.unwrap(), PlayOutcome::Playing { rate: 11_289_600, bits: 1 });
    p.fetch().await;
    drop(p);
    let mut p = FakePlayer::connect(&s, 48_000).await;
    assert_eq!(s.manager.play(ID, dsd(&f, "dsd64")).await.unwrap(), PlayOutcome::Playing { rate: 44_100, bits: 24 });
    assert_eq!(p.fetch().await.0, "1p2321");
}

#[tokio::test(flavor = "multi_thread")]
async fn dsd_tracks_join_and_the_volume_decides_about_dsd() {
    let mut s = setup().await;
    let (fa, fb) = (TempWav::new("d2", 44_100, 24, &samples(12, 44_100, 24)), TempWav::new("d3", 44_100, 24, &samples(13, 44_100, 24)));
    let mut p = FakePlayer::connect(&s, 705_600).await;
    // A new player starts below full volume
    assert_eq!(s.manager.play(ID, dsd(&fa, "dsd64")).await.unwrap(), PlayOutcome::Playing { rate: 88_200, bits: 24 });
    p.fetch().await;
    p.stat(b"STMs", 0).await;

    s.manager.set_volume(ID, 100).unwrap();
    p.expect(b"audg").await;
    let (format, got) = p.fetch().await;
    assert_eq!((format.as_str(), dsf_info(&got).sample_count), ("1d????", 2 * 2_822_400));
    p.stat(b"STMs", 0).await;
    p.stat(b"STMt", 1_400).await;
    let PlayerEvent::Progress { position, duration, .. } = next_event(&mut s).await else { panic!() };
    assert!((position - 0.4).abs() < 1e-3 && (duration - 1.0).abs() < 1e-3, "{position} of {duration}");

    assert_eq!(s.manager.queue_next(ID, dsd(&fb, "dsd64")).await.unwrap(), QueueOutcome::Queued);
    p.stat(b"STMd", 1_400).await;
    let (_, got) = p.fetch().await;
    assert_eq!(dsf_info(&got).sample_count, 2_822_400, "no silence before the next track");

    s.manager.set_volume(ID, 60).unwrap();
    assert_eq!(p.expect(b"strm").await[0], b'q', "DSD would stay at full level");
    p.expect(b"audg").await;
    assert_eq!(p.fetch().await.0, "1p2:21");
}

#[tokio::test(flavor = "multi_thread")]
async fn dsd_files_arrive_untouched_from_any_position() {
    let s = setup().await;
    let data = samples(14, 8192 * 200 / 2, 8);
    let mut file = roo_dsp::build_dsf_header(92 + data.len() as u64, 2_822_400, 200 * 32_768, 4096);
    file.extend_from_slice(&data);
    let path = std::env::temp_dir().join(format!("roo_slim_{}_direct.dsf", std::process::id()));
    std::fs::write(&path, &file).unwrap();
    let f = TempWav(path);
    let request = roo_slimproto::Request { opts: f.opts(), direct_dsd: true, episode: None, info: None };

    let mut p = FakePlayer::connect(&s, 705_600).await;
    s.manager.set_volume(ID, 100).unwrap();
    p.expect(b"audg").await;
    assert_eq!(s.manager.play(ID, request.clone()).await.unwrap(), PlayOutcome::Playing { rate: 2_822_400, bits: 1 });
    let (format, got) = p.fetch().await;
    assert_eq!(format, "1d????");
    same(&got[92..], &data);
    p.stat(b"STMs", 0).await;
    assert_eq!(s.manager.queue_next(ID, request).await.unwrap(), QueueOutcome::Queued);
    p.stat(b"STMd", 1_000).await;
    same(&p.fetch().await.1[92..], &data);

    s.manager.seek(ID, 1.0).await.unwrap();
    let (_, got) = p.fetch().await;
    same(&got[92..], &data[2_822_400 / 32_768 * 8192..]);
    dsf_info(&got);

    s.manager.set_volume(ID, 99).unwrap();
    assert_eq!(p.expect(b"strm").await[0], b'q');
    p.expect(b"audg").await;
    assert_eq!(&p.fetch().await.0[..2], "1p");
}

#[tokio::test(flavor = "multi_thread")]
async fn podcast_episode_reports_its_own_position_and_goes_on_after_a_break() {
    let mut s = setup().await;
    let f = TempWav::new("episode", 44_100, 24, &samples(5, 44_100 * 60, 24));
    let whole = std::fs::read(&f.0).unwrap()[44..].to_vec();
    let audio = |speed| roo_streamer::OnlineAudio { source: roo_streamer::OnlineSource::File(f.0.clone()), speed, voice_boost: false };
    let request = |speed, start| roo_slimproto::Request::episode("https://example.com/1.mp3", audio(speed), start).unwrap();
    let mut p = FakePlayer::connect(&s, 192_000).await;

    assert_eq!(s.manager.play(ID, request(1.0, 40.0)).await.unwrap(), PlayOutcome::Playing { rate: 44_100, bits: 24 });
    let (format, got) = p.fetch().await;
    assert_eq!(format, "1p2321");
    same(&got, &whole[44_100 * 40 * 6..]);
    p.stat(b"STMs", 0).await;

    // Twice the speed from 30 s: one second at the player is two of the episode
    assert_eq!(s.manager.play(ID, request(2.0, 30.0)).await.unwrap(), PlayOutcome::Playing { rate: 44_100, bits: 24 });
    let (_, got) = p.fetch().await;
    assert!((got.len() as f64 / 6.0 / 44_100.0 - 15.0).abs() < 0.05);
    p.stat(b"STMs", 0).await;
    p.stat(b"STMt", 5_000).await;
    assert_eq!(next_event(&mut s).await, PlayerEvent::Progress { position: 40.0, duration: 60.0, state: "PLAYING" });

    s.manager.seek(ID, 50.0).await.unwrap();
    let strm = loop {
        let d = p.expect(b"strm").await;
        if d[0] == b's' {
            break d;
        }
    };
    // Only the beginning is fetched, then the connection breaks off
    let mut http = TcpStream::connect(("127.0.0.1", p.stream_port)).await.unwrap();
    http.write_all(&strm[24..]).await.unwrap();
    let mut part = vec![0u8; 1000];
    http.read_exact(&mut part).await.unwrap();
    drop(http);
    p.stat(b"STMc", 0).await;
    p.stat(b"STMs", 0).await;
    p.stat(b"STMt", 1_000).await;
    assert_eq!(next_event(&mut s).await, PlayerEvent::Progress { position: 52.0, duration: 60.0, state: "PLAYING" });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let finished_early = tokio::time::timeout(Duration::from_millis(1), s.events.recv()).await;
    assert!(finished_early.is_err());
    p.stat(b"STMd", 1_100).await;
    p.stat(b"STMu", 1_200).await;
    let (_, got) = p.fetch().await;
    assert!((got.len() as f64 / 6.0 / 44_100.0 - 4.0).abs() < 0.05);
    p.stat(b"STMs", 0).await;
    p.stat(b"STMd", 4_000).await;
    p.stat(b"STMu", 4_000).await;
    assert_eq!(next_event(&mut s).await, PlayerEvent::Ended);
}

#[tokio::test(flavor = "multi_thread")]
async fn live_audio_has_no_header() {
    let s = setup().await;
    use roo_dsp::{LiveChunk, LiveFormat};
    let (tx, _keep) = tokio::sync::broadcast::channel::<LiveChunk>(64);
    let pcm = |rate| AudioFormat::Pcm(PcmFormat { rate, bits: 24 });
    let n = |v| Arc::new(AtomicU32::new(v));
    roo_streamer::register_audio_capture_source(tx.clone(), n(48_000), n(0), Arc::new(std::sync::atomic::AtomicU16::new(24)));
    let mut p = FakePlayer::connect(&s, 48_000).await;
    assert!(s.manager.play_live(ID, "/capture-rx/live.wav?rate=96000&raw=1", pcm(96_000)).is_err());
    s.manager.play_live(ID, "/capture-rx/live.wav?rate=48000&raw=1", pcm(48_000)).unwrap();
    let sent = samples(9, 100, 24);
    let format = LiveFormat { rate: 48_000, dsd_rate: 0, bits: 24 };
    let feed = LiveChunk { format, data: sent.clone() };
    let again = tx.clone();
    let done = Arc::new(AtomicU32::new(0));
    let flag = done.clone();
    tokio::spawn(async move {
        while roo_streamer::capture_client_count() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        tx.send(feed).unwrap();
        tx.send(LiveChunk::default()).unwrap();
        flag.store(1, Ordering::SeqCst);
    });
    assert!(p.fetch().await.1 == sent);
    assert_eq!(done.load(Ordering::SeqCst), 1);

    // DSD only at full volume and within what the player can take
    let dsd = |rate| AudioFormat::Dsd { rate };
    let path = "/capture-rx/live.dsf?rate=2822400";
    assert!(s.manager.play_live(ID, path, dsd(2_822_400)).is_err(), "48 kHz are too few");
    drop(p);
    let mut p = FakePlayer::connect(&s, 192_000).await;
    s.manager.set_volume(ID, 99).unwrap();
    p.expect(b"audg").await;
    assert!(s.manager.play_live(ID, path, dsd(2_822_400)).is_err());
    s.manager.set_volume(ID, 100).unwrap();
    p.expect(b"audg").await;
    s.manager.play_live(ID, path, dsd(2_822_400)).unwrap();
    let wanted: Vec<u8> = (0..8192u32 * 3).map(|i| (i % 251) as u8).collect();
    let feed: Vec<Vec<u8>> = wanted.chunks(8192).map(<[u8]>::to_vec).collect();
    tokio::spawn(async move {
        while roo_streamer::capture_client_count() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let dsd = LiveFormat { rate: 352_800, dsd_rate: 2_822_400, bits: 24 };
        // PCM from before and after the change of the source never reaches the player
        for data in feed {
            again.send(LiveChunk { format, data: vec![0x55; 24_576] }).unwrap();
            again.send(LiveChunk { format: dsd, data }).unwrap();
        }
        again.send(LiveChunk { format, data: vec![0x55; 24_576] }).unwrap();
        again.send(LiveChunk::default()).unwrap();
    });
    let (format, got) = p.fetch().await;
    assert_eq!(&format[..2], "1d");
    assert_eq!(&got[..4], b"DSD ");
    assert!(got[92..] == wanted);
}

#[tokio::test(flavor = "multi_thread")]
async fn port_in_use_is_reported_and_can_be_retried() {
    let port = free_port();
    let taken = tokio::net::TcpListener::bind(("0.0.0.0", port)).await.unwrap();
    let m = SlimManager::with_ports(port, 1, None);
    let st = m.start_server().await;
    assert!(!st.running && st.error.unwrap().contains(&port.to_string()));
    drop(taken);
    let st = m.start_server().await;
    assert!(st.running && st.error.is_none());
    assert!(!m.stop_server().await.running);
}

#[tokio::test(flavor = "multi_thread")]
async fn restarted_player_stops_the_display_and_a_short_dropout_does_not() {
    let mut s = setup().await;
    let f = TempWav::new("re", 44_100, 24, &samples(10, 44_100 * 2, 24));
    let mut p = FakePlayer::connect(&s, 192_000).await;
    s.manager.play(ID, f.opts()).await.unwrap();
    p.fetch().await;
    p.stat(b"STMs", 0).await;
    drop(p);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.manager.devices().len(), 1, "it may come back");
    assert!(s.manager.pause(ID).is_err());
    let _p = FakePlayer::connect(&s, 192_000).await;
    assert!(matches!(next_event(&mut s).await, PlayerEvent::Failed(_)));
}

#[tokio::test(flavor = "multi_thread")]
async fn nonsense_is_not_accepted() {
    let s = setup().await;
    for bytes in [&b"GET / HTTP/1.1\r\n\r\n"[..], b"HELO\xff\xff\xff\xff", b"HELO\0\0\0\x02ab"] {
        let mut c = TcpStream::connect(("127.0.0.1", s.control)).await.unwrap();
        c.write_all(bytes).await.unwrap();
        let mut rest = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), c.read_to_end(&mut rest)).await.expect("still connected");
        assert!(rest.is_empty());
    }
    assert!(s.manager.devices().is_empty());

    let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut buf = [0u8; 16];
    udp.send_to(b"eIPAD\0", ("127.0.0.1", s.control)).await.unwrap();
    udp.send_to(b"e", ("127.0.0.1", s.control)).await.unwrap();
    let n = tokio::time::timeout(Duration::from_secs(5), udp.recv(&mut buf)).await.unwrap().unwrap();
    assert_eq!(&buf[..n], b"E");
    assert!(tokio::time::timeout(Duration::from_millis(200), udp.recv(&mut buf)).await.is_err());
}
