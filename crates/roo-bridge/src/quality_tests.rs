//! What the player tells about the way to the DAC, with a pretend receiver.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::session::{Format, Session};

/// Answers like a receiver, and keeps what it is told. The setting it is given becomes its own.
fn receiver(features: &'static [&'static str], device: &'static str, rate: u32, exact: bool) -> (SocketAddr, Arc<Mutex<Vec<Value>>>) {
    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = tcp.local_addr().unwrap();
    let told: Arc<Mutex<Vec<Value>>> = Default::default();
    let all = told.clone();
    let settings = |set: u64, grown: u64| {
        json!({ "buffer_ms": set.max(grown) + 100, "buffer_set_ms": set, "buffer_now_ms": set.max(grown), "buffer_auto": true, "buffer_max_ms": 2000, "buffer_grown_ms": grown })
    };
    std::thread::spawn(move || {
        let (s, _) = tcp.accept().unwrap();
        for line in BufReader::new(s.try_clone().unwrap()).lines().map_while(Result::ok) {
            let m: Value = serde_json::from_str(&line).unwrap();
            let answer = match m["op"].as_str().unwrap() {
                "hello" => json!({ "op": "welcome", "version": 1, "session": "1", "resumed": false, "receiver": { "features": features },
                    "transport": if features.is_empty() { json!({ "buffer_ms": 600 }) } else { settings(500, 1000) } }),
                "open" => json!({ "op": "opened", "stream": m["stream"], "capacity": 1_000_000, "device_format": device, "device_rate": rate, "dop": false, "exact": exact }),
                "ping" if features.is_empty() => json!({ "op": "pong" }),
                "ping" => json!({ "op": "pong", "link": { "wifi": true, "signal": -61, "speed": 72, "frequency": 2437 }, "lost": 3, "resent": 3 }),
                "set_buffer" => json!({ "op": "transport", "transport": settings(m["ms"].as_u64().unwrap(), 0) }),
                _ => Value::Null,
            };
            if !answer.is_null() {
                (&s).write_all(format!("{answer}\n").as_bytes()).unwrap();
            }
            all.lock().unwrap().push(m);
        }
    });
    (address, told)
}

fn wait(s: &Session, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let q = s.quality().unwrap();
        if done(&q) {
            return q;
        }
        assert!(Instant::now() < deadline, "{q}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn the_format_of_the_dac_and_the_buffer_are_told() {
    let (address, told) = receiver(&["buffer", "link"], "S32_LE", 96_000, true);
    let s = Session::connect(address, "test").unwrap();
    assert_eq!(s.quality(), None);
    s.open(Format { dsd: false, rate: 96_000 }, 24, 300, None).unwrap();
    let q = wait(&s, |q| q["receiver"]["wifi"] == true);
    assert_eq!(q["source"], json!({ "dsd": false, "rate": 96_000, "bits": 24 }));
    assert_eq!(q["device"], json!({ "format": "S32_LE", "rate": 96_000, "dop": false, "exact": true }));
    assert_eq!((&q["outputOnly"], &q["wanted"], &q["dropouts"]), (&json!(true), &json!(1000), &json!(0)));
    assert_eq!(q["buffer"], json!({ "set": 500, "now": 1000, "auto": true, "max": 2000, "grown": 1000 }));
    assert_eq!(q["receiver"]["signal"], -61);
    s.set_buffer(&json!({ "ms": 800 }));
    let q = wait(&s, |q| q["buffer"]["set"] == 800);
    assert_eq!((&q["wanted"], &q["buffer"]["grown"]), (&json!(800), &json!(0)));
    let m = told.lock().unwrap().iter().find(|m| m["op"] == "set_buffer").cloned();
    assert_eq!(m, Some(json!({ "op": "set_buffer", "ms": 800, "auto": null, "max_ms": null })));
}

#[test]
fn an_older_receiver_is_not_asked_for_what_it_does_not_know() {
    let (address, told) = receiver(&[], "DSD_U32_BE", 352_800, false);
    let s = Session::connect(address, "test").unwrap();
    s.open(Format { dsd: false, rate: 44_100 }, 16, 300, None).unwrap();
    s.set_buffer(&json!({ "ms": 800 }));
    let q = s.quality().unwrap();
    assert_eq!((&q["outputOnly"], &q["buffer"], &q["wanted"], &q["receiver"]), (&json!(false), &Value::Null, &json!(600), &Value::Null));
    assert_eq!(q["device"]["format"], "DSD_U32_BE");
    std::thread::sleep(Duration::from_millis(200));
    assert!(told.lock().unwrap().iter().all(|m| m["op"] != "set_buffer"));
}

#[test]
fn the_volume_is_not_left_to_the_receiver() {
    let (address, told) = receiver(&["buffer", "link", "gain"], "S32_LE", 44_100, true);
    let s = Session::connect(address, "test").unwrap();
    s.set_gain(30_000);
    s.open(Format { dsd: false, rate: 44_100 }, 16, 300, None).unwrap();
    s.set_gain(20_000);
    std::thread::sleep(Duration::from_millis(200));
    let told = told.lock().unwrap();
    assert!(told.iter().all(|m| m["op"] != "gain"));
    assert_eq!(told.iter().find(|m| m["op"] == "open").unwrap()["bits"], 24, "room for a lower volume");
}
