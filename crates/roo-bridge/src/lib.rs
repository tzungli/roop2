//! Plays to rooNAA receivers over the Roo Bridge protocol: finds them, and sends them audio in small,
//! evenly spaced packets that follow the clock of the DAC.
//!
//! The protocol is described in PROTOCOL.md of the rooNAA project. Nothing else is shared with it.

pub mod clock;
#[cfg(test)]
mod controls_tests;
#[cfg(test)]
mod quality_tests;
pub mod discovery;
mod player;
pub mod session;
pub mod transport;
mod wifi;
pub mod wire;

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub use discovery::Found;

const SEARCH_INTERVAL: Duration = Duration::from_secs(5);
/// A receiver that did not answer for this long is gone.
const GONE: Duration = Duration::from_secs(18);

type Devices = Arc<Mutex<HashMap<String, (Found, Instant)>>>;

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Receivers that were noticed in another way, for networks where the broadcast does not arrive.
static NOTICED: Mutex<Vec<IpAddr>> = Mutex::new(Vec::new());

/// Asks this address as well when receivers are searched for.
pub fn notice(ip: IpAddr) {
    let mut all = locked(&NOTICED);
    if !all.contains(&ip) {
        all.push(ip);
    }
}

/// Connects every receiver that is found to the SlimProto server on a port of this computer. Ends
/// when it is dropped.
pub struct Bridge {
    quit: Arc<AtomicBool>,
}

impl Bridge {
    pub fn start(server: u16) -> std::io::Result<Self> {
        Self::start_on(server, wire::PORT)
    }

    /// `port` is that of the receivers.
    pub fn start_on(server: u16, port: u16) -> std::io::Result<Self> {
        let quit = Arc::new(AtomicBool::new(false));
        let stop = quit.clone();
        std::thread::Builder::new().name("bridge-search".into()).spawn(move || search(server, port, stop))?;
        Ok(Self { quit })
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::SeqCst);
    }
}

fn search(server: u16, port: u16, quit: Arc<AtomicBool>) {
    let devices: Devices = Default::default();
    let running: Arc<Mutex<HashSet<String>>> = Default::default();
    while !quit.load(Ordering::SeqCst) {
        let mut known: Vec<_> = locked(&devices).values().map(|d| d.0.address).collect();
        known.extend(locked(&NOTICED).iter().map(|ip| SocketAddr::new(*ip, port)));
        let found = discovery::search(port, &known, Duration::from_millis(600));
        let now = Instant::now();
        let list: Vec<Found> = {
            let mut d = locked(&devices);
            for f in found {
                d.insert(f.id.clone(), (f, now));
            }
            d.retain(|_, v| now.duration_since(v.1) < GONE);
            d.values().map(|v| v.0.clone()).collect()
        };
        for found in list {
            if !locked(&running).insert(found.id.clone()) {
                continue;
            }
            tracing::info!("[RooBridge] {} at {}, DAC: {}", found.name, found.address, found.dac.as_deref().unwrap_or("-"));
            let (devices, running, quit) = (devices.clone(), running.clone(), quit.clone());
            let id = found.id.clone();
            let start = std::thread::Builder::new().name("bridge-device".into()).spawn({
                let running = running.clone();
                move || {
                    let latest = || locked(&devices).get(&found.id).map(|d| d.0.clone());
                    if let Err(e) = player::serve(found.clone(), server, &quit, latest) {
                        tracing::info!("[RooBridge] {}: {e}", found.name);
                    }
                    locked(&running).remove(&found.id);
                }
            });
            if let Err(e) = start {
                tracing::warn!("[RooBridge] {e}");
                locked(&running).remove(&id);
            }
        }
        let until = Instant::now() + SEARCH_INTERVAL;
        while Instant::now() < until && !quit.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
