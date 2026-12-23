//! Plays two tracks through the real Squeezelite, which writes the samples to a pipe instead of a
//! sound card. Needs its program file:
//! `SQUEEZELITE_EXE=<path> cargo test -p roo-slimproto --test squeezelite -- --ignored --nocapture`

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use roo_slimproto::{PlayerEvent, QueueOutcome, SlimEvent, SlimManager};
use roo_streamer::DspStreamOptions;

const ID: &str = "slim:02:00:00:00:00:02";
const RATE: usize = 44_100;
const FRAME: usize = 6;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// Noise without silent frames, so that silence in the output is always a gap.
fn noise(seed: u64, frames: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..frames * FRAME)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 32) as u8 | 1
        })
        .collect()
}

fn wav(name: &str, data: &[u8]) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("roo_squeezelite_{}_{name}.wav", std::process::id()));
    let mut w = b"RIFF".to_vec();
    w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    w.extend_from_slice(&(RATE as u32).to_le_bytes());
    w.extend_from_slice(&((RATE * FRAME) as u32).to_le_bytes());
    w.extend_from_slice(b"\x06\0\x18\0data");
    w.extend_from_slice(&(data.len() as u32).to_le_bytes());
    w.extend_from_slice(data);
    std::fs::write(&path, w).unwrap();
    path
}

fn opts(path: &std::path::Path) -> DspStreamOptions {
    serde_json::from_value(serde_json::json!({ "file_path": path, "target_rate": 0, "dsd_mode": null, "peq_json": null, "conv_json": null })).unwrap()
}

struct Player(std::process::Child);

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs SQUEEZELITE_EXE"]
async fn squeezelite_outputs_the_file_samples_without_a_gap() {
    let exe = std::env::var("SQUEEZELITE_EXE").expect("SQUEEZELITE_EXE");
    let (control, stream) = (free_port(), free_port());
    tokio::spawn(async move { roo_streamer::StreamServer::new(stream).run().await.unwrap() });
    let manager = SlimManager::with_ports(control, stream, None);
    let (tx, events) = mpsc::channel();
    manager.on_event(move |e| {
        if let SlimEvent::Player { event, .. } = e {
            let _ = tx.send(event);
        }
    });
    assert_eq!(manager.start_server().await.error, None);

    let mut player = Player(
        Command::new(exe)
            .args(["-s", &format!("127.0.0.1:{control}"), "-m", "02:00:00:00:00:02", "-n", "test", "-o", "-", "-a", "24", "-r", "44100-192000"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let mut pipe = player.0.stdout.take().unwrap();
    let (out_tx, out) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        // A pipe has no clock. At about four times normal speed the player's buffers stay filled.
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 || out_tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    });

    let deadline = Instant::now() + Duration::from_secs(20);
    while manager.devices().is_empty() {
        assert!(Instant::now() < deadline, "the player did not connect");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    println!("{:?}", manager.devices());
    manager.set_volume(ID, 100).unwrap();

    let (a, b) = (noise(1, RATE * 20), noise(2, RATE * 5));
    let (fa, fb) = (wav("a", &a), wav("b", &b));
    println!("{:?}", manager.play(ID, opts(&fa)).await.unwrap());
    assert_eq!(manager.queue_next(ID, opts(&fb)).await.unwrap(), QueueOutcome::Queued);

    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    while seen.last() != Some(&PlayerEvent::Ended) {
        assert!(Instant::now() < deadline, "no end: {seen:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
        seen.extend(events.try_iter().filter(|e| !matches!(e, PlayerEvent::Progress { .. })));
    }
    drop(player);
    let _ = std::fs::remove_file(fa);
    let _ = std::fs::remove_file(fb);
    assert_eq!(seen, [PlayerEvent::Advanced, PlayerEvent::Ended]);

    let mut got: Vec<u8> = out.iter().flatten().collect();
    if cfg!(windows) {
        // The pipe is in text mode there: every 0A was written as 0D 0A.
        let mut plain = Vec::with_capacity(got.len());
        for byte in got {
            if byte == b'\n' {
                assert_eq!(plain.pop(), Some(b'\r'));
            }
            plain.push(byte);
        }
        got = plain;
    }
    let want = [a, b].concat();
    let start = got.chunks(FRAME).position(|f| f.iter().any(|v| *v != 0)).expect("only silence") * FRAME;
    let got = &got[start..];
    let same = got.iter().zip(&want).take_while(|(x, y)| x == y).count();
    println!("{same} of {} bytes are identical, starting after {:.2} s of silence", want.len(), (start / FRAME) as f64 / RATE as f64);
    assert_eq!(same, want.len());
}
