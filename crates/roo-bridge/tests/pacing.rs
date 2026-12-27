//! How evenly this computer sends. A pretend receiver on the same computer measures the intervals:
//! `cargo test --release -p roo-bridge --test pacing -- --ignored --nocapture`

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use roo_bridge::session::{Format, Session};
use roo_bridge::wire::{self, Header};
use serde_json::{json, Value};

const RATE: u32 = 705_600;

struct Fake {
    address: std::net::SocketAddr,
    /// When packets arrived, and the first frame after each.
    seen: Arc<Mutex<Vec<(Instant, u64)>>>,
}

/// Plays with the clock of this computer as soon as 0.3 s are there.
fn fake_receiver() -> Fake {
    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = tcp.local_addr().unwrap();
    let udp = UdpSocket::bind(address).unwrap();
    let seen: Arc<Mutex<Vec<(Instant, u64)>>> = Default::default();
    std::thread::spawn(move || {
        let (socket, _) = tcp.accept().unwrap();
        for line in BufReader::new(socket.try_clone().unwrap()).lines().map_while(Result::ok) {
            let m: Value = serde_json::from_str(&line).unwrap();
            let answer = match m["op"].as_str().unwrap() {
                "hello" => json!({ "op": "welcome", "version": 1, "session": "1", "resumed": false, "receiver": {}, "transport": {} }),
                "open" => json!({ "op": "opened", "stream": m["stream"], "capacity": RATE * 2 }),
                _ => json!({ "op": "pong" }),
            };
            (&socket).write_all(format!("{answer}\n").as_bytes()).unwrap();
        }
    });
    let list = seen.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 2048];
        let mut out = Vec::new();
        let (mut end, mut began, mut reported) = (0u64, None::<Instant>, Instant::now());
        let origin = Instant::now();
        while let Ok((n, from)) = udp.recv_from(&mut buf) {
            let now = Instant::now();
            let Some((h, payload)) = wire::decode(&buf[..n]).filter(|(h, _)| h.kind == wire::AUDIO) else { continue };
            if !payload.is_empty() {
                end = end.max(h.offset + payload.len() as u64 / 8);
                list.lock().unwrap().push((now, end));
            }
            if end > RATE as u64 * 3 / 10 {
                began.get_or_insert(now);
            }
            if reported.elapsed() >= Duration::from_millis(20) {
                reported = now;
                let played = began.map_or(0, |b| ((b.elapsed().as_secs_f64() * RATE as f64) as u64).min(end));
                let time = origin.elapsed().as_micros() as u64;
                let mut p = vec![if began.is_some() { 2 } else { 1 }, 0, 0, 0, 0, 0, 0, 0];
                for v in [played, time, time, end] {
                    p.extend_from_slice(&v.to_be_bytes());
                }
                wire::encode(&Header { kind: wire::STATUS, stream: h.stream, offset: 0, seq: 0, flags: 0 }, &p, &mut out);
                let _ = udp.send_to(&out, from);
            }
        }
    });
    Fake { address, seen }
}

fn measure(load: usize) {
    let fake = fake_receiver();
    let session = Session::connect(fake.address, "test").unwrap();
    let id = session.open(Format { dsd: true, rate: RATE * 32 }, 1, 300, None).unwrap();
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..load {
            s.spawn(|| {
                let mut x = 1.0f64;
                while !stop.load(Ordering::Relaxed) {
                    for i in 0..10_000 {
                        x = (x + i as f64).sqrt();
                    }
                    std::hint::black_box(x);
                }
            });
        }
        let block = vec![0x69u8; 65_536];
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(8) {
            assert!(session.write(id, &block, &stop));
        }
        stop.store(true, Ordering::SeqCst);
    });
    let seen = fake.seen.lock().unwrap();
    let from = seen[0].0 + Duration::from_secs(3);
    let times: Vec<Instant> = seen.iter().map(|s| s.0).filter(|t| *t > from).collect();
    let mut us: Vec<f64> = times.windows(2).map(|w| w[1].duration_since(w[0]).as_secs_f64() * 1e6).collect();
    let average = us.iter().sum::<f64>() / us.len() as f64;
    us.sort_by(f64::total_cmp);
    let at = |q: f64| us[((us.len() - 1) as f64 * q) as usize];
    println!(
        "{load:>2} busy threads: average {average:.1} us, 1% {:.0}, 5% {:.0}, 50% {:.0}, 95% {:.0}, 99% {:.0}, longest {:.0}",
        at(0.01), at(0.05), at(0.5), at(0.95), at(0.99), at(1.0)
    );
}

#[test]
#[ignore = "a measurement"]
fn dsd512_intervals_of_this_computer() {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    for load in [0, cores / 2, cores] {
        measure(load);
    }
}
