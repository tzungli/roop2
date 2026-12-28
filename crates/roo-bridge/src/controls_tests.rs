//! The buttons on the page of a receiver. A pretend receiver on the same computer shows what it is told
//! and presses them.

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use roo_slimproto::{SlimEvent, SlimManager};
use serde_json::{json, Value};

use crate::player;
use crate::session::{Session, CONTROLS};
use crate::Found;

struct Fake {
    address: SocketAddr,
    /// The connection of the player.
    socket: Arc<Mutex<Option<TcpStream>>>,
    /// Everything the player sent except pings.
    told: mpsc::Receiver<Value>,
    refuse: Arc<AtomicBool>,
}

fn fake(features: &'static [&'static str]) -> Fake {
    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = tcp.local_addr().unwrap();
    let (tx, told) = mpsc::channel();
    let (socket, refuse): (Arc<Mutex<Option<TcpStream>>>, Arc<AtomicBool>) = Default::default();
    let (current, refusing) = (socket.clone(), refuse.clone());
    std::thread::spawn(move || {
        for s in tcp.incoming().flatten() {
            if refusing.load(Ordering::SeqCst) {
                continue;
            }
            *current.lock().unwrap() = Some(s.try_clone().unwrap());
            let tx = tx.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(s.try_clone().unwrap()).lines().map_while(Result::ok) {
                    let m: Value = serde_json::from_str(&line).unwrap();
                    let answer = match m["op"].as_str().unwrap() {
                        "hello" => json!({ "op": "welcome", "version": 1, "session": "1", "resumed": !m["resume"].is_null(),
                            "receiver": { "features": features }, "transport": {} }),
                        "open" => json!({ "op": "opened", "stream": m["stream"], "capacity": 1_000_000 }),
                        "ping" => json!({ "op": "pong" }),
                        _ => Value::Null,
                    };
                    if !answer.is_null() {
                        (&s).write_all(format!("{answer}\n").as_bytes()).unwrap();
                    }
                    if m["op"] != "ping" {
                        let _ = tx.send(m);
                    }
                }
            });
        }
    });
    Fake { address, socket, told, refuse }
}

impl Fake {
    fn say(&self, m: Value) {
        self.socket.lock().unwrap().as_ref().unwrap().write_all(format!("{m}\n").as_bytes()).unwrap();
    }

    fn press(&self, action: &str) {
        self.say(json!({ "op": "control", "action": action }));
    }

    /// The next message of this kind, however long it takes.
    fn next(&self, op: &str) -> Value {
        loop {
            let m = self.told.recv_timeout(Duration::from_secs(15)).unwrap_or_else(|_| panic!("no {op}"));
            if m["op"] == op {
                return m;
            }
        }
    }

    fn controls(&self) -> Value {
        self.next("controls")["actions"].clone()
    }

    /// Whether a list comes within a short time.
    fn is_told_controls(&self) -> bool {
        std::thread::sleep(Duration::from_millis(400));
        self.told.try_iter().any(|m| m["op"] == "controls")
    }

    fn connect(&self) -> Session {
        let s = Session::connect(self.address, "test").unwrap();
        s.set_gain(1);
        s
    }
}

fn list(actions: &[&str]) -> Vec<String> {
    actions.iter().map(|a| a.to_string()).collect()
}

fn pressed(s: &Session) -> Option<&'static str> {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Some(a) = s.take_pressed() {
            return Some(a);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

#[test]
fn the_list_is_sent_first_and_on_every_change() {
    let r = fake(&["now_playing", "controls"]);
    let s = r.connect();
    s.set_controls(&[]);
    assert_eq!(r.controls(), json!([]), "also an empty one");
    s.set_controls(&list(&["previous", "pause", "next"]));
    assert_eq!(r.controls(), json!(["previous", "pause", "next"]));
    s.set_controls(&list(&["previous", "pause", "next"]));
    assert!(!r.is_told_controls(), "nothing changed");
    s.set_controls(&list(&["play"]));
    assert_eq!(r.controls(), json!(["play"]));
}

#[test]
fn the_latest_list_is_sent_again_after_an_interruption() {
    let r = fake(&["controls"]);
    let s = r.connect();
    s.set_controls(&list(&["pause"]));
    assert_eq!(r.controls(), json!(["pause"]));
    r.refuse.store(true, Ordering::SeqCst);
    r.socket.lock().unwrap().take().unwrap().shutdown(Shutdown::Both).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    s.set_controls(&list(&["play", "next"]));
    r.refuse.store(false, Ordering::SeqCst);
    assert_eq!(r.next("hello")["resume"], "1");
    assert_eq!(r.controls(), json!(["play", "next"]));
    r.press("play");
    assert_eq!(pressed(&s), Some("play"));
}

#[test]
fn a_receiver_without_the_feature_is_told_nothing() {
    let r = fake(&["now_playing"]);
    let s = r.connect();
    s.set_controls(&list(&["pause"]));
    s.set_controls(&list(&["play"]));
    assert!(!r.is_told_controls());
    r.socket.lock().unwrap().take().unwrap().shutdown(Shutdown::Both).unwrap();
    assert_eq!(r.next("hello")["resume"], "1");
    assert!(!r.is_told_controls());
}

#[test]
fn every_button_arrives_once_and_unknown_messages_do_nothing() {
    let r = fake(&["controls"]);
    let s = r.connect();
    s.set_controls(&list(&CONTROLS));
    r.controls();
    r.press("shuffle");
    r.say(json!({ "op": "control" }));
    r.say(json!({ "op": "control", "action": 3 }));
    r.say(json!({ "op": "something_new", "action": "next" }));
    for a in ["previous", "play", "pause", "next", "next"] {
        r.press(a);
    }
    let all: Vec<_> = (0..5).map(|_| pressed(&s).unwrap()).collect();
    assert_eq!(all, ["previous", "play", "pause", "next", "next"]);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(s.take_pressed(), None);
    assert!(!s.is_lost());
}

/// From the program that plays to the receiver, and back.
#[tokio::test(flavor = "multi_thread")]
async fn buttons_reach_the_player_of_this_receiver() {
    let r = fake(&["controls"]);
    let free = || TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let stream = free();
    tokio::spawn(async move { roo_streamer::StreamServer::new(stream).run().await.unwrap() });
    let manager = SlimManager::with_ports(free(), stream, None);
    let (tx, events) = mpsc::channel();
    manager.on_event(move |e| {
        if let SlimEvent::Control { device_id, action } = e {
            let _ = tx.send((device_id, action));
        }
    });
    let id = "slim:02:00:00:00:00:07";
    // Known before the receiver is there
    manager.set_controls(Some(id), list(&["pause", "next"]));
    let found = Found { id: "02:00:00:00:00:07".into(), name: "Fake".into(), address: r.address, dac: None, max_pcm_rate: 48_000, max_dsd_rate: 0 };
    let (server, quit) = (manager.start_internal().await.unwrap(), Arc::new(AtomicBool::new(false)));
    let stop = quit.clone();
    let bridge = std::thread::spawn(move || player::serve(found.clone(), server, &stop, || Some(found.clone())));
    let deadline = Instant::now() + Duration::from_secs(15);
    while manager.device(id).is_none() {
        assert!(Instant::now() < deadline, "not in the device list");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let wav = std::env::temp_dir().join(format!("roo_controls_{}.wav", std::process::id()));
    let data = vec![1u8; 44_100 * 4 * 20];
    let mut w = b"RIFF".to_vec();
    w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    w.extend_from_slice(&44_100u32.to_le_bytes());
    w.extend_from_slice(&176_400u32.to_le_bytes());
    w.extend_from_slice(b"\x04\0\x10\0data");
    w.extend_from_slice(&(data.len() as u32).to_le_bytes());
    w.extend_from_slice(&data);
    std::fs::write(&wav, w).unwrap();
    let opts: roo_streamer::DspStreamOptions =
        serde_json::from_value(json!({ "file_path": wav, "target_rate": 0, "dsd_mode": null, "peq_json": null, "conv_json": null })).unwrap();
    manager.play(id, opts).await.unwrap();

    assert_eq!(r.controls(), json!(["pause", "next"]));
    for a in CONTROLS {
        r.press(a);
        assert_eq!(events.recv_timeout(Duration::from_secs(5)).unwrap(), (id.to_string(), a.to_string()));
    }
    manager.set_controls(Some(id), list(&["play"]));
    assert_eq!(r.controls(), json!(["play"]));
    // Another output was chosen in the player
    manager.set_controls(None, Vec::new());
    assert_eq!(r.controls(), json!([]));
    manager.set_controls(Some(id), list(&["play"]));
    assert_eq!(r.controls(), json!(["play"]));
    manager.set_controls(Some("slim:02:00:00:00:00:08"), list(&["play"]));
    assert_eq!(r.controls(), json!([]));
    manager.stop(id).unwrap();
    quit.store(true, Ordering::SeqCst);
    bridge.join().unwrap().unwrap();
    let _ = std::fs::remove_file(&wav);
}
