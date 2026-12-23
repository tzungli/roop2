//! Keeps captured audio in step with the clock of the ASIO device or network player that plays it.
//!
//! The capture runs on the Windows audio clock and the DAC on its own. A difference of 50 ppm
//! fills or drains the ASIO buffer by 180 ms an hour, until it runs dry or overflows.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
static LATEST: Mutex<Option<(u64, f64, Instant)>> = Mutex::new(None);
/// Sessions of network players, apart from those of the ASIO output.
const NETWORK_SESSIONS: u64 = 1 << 63;

/// Identifies one run of the ASIO output.
pub(crate) fn new_output_session() -> u64 {
    NEXT_SESSION.fetch_add(1, Ordering::Relaxed)
}

/// Called by the ASIO output with the audio it still has buffered.
pub(crate) fn publish_buffered_ms(session: u64, ms: f64) {
    *LATEST.lock().unwrap_or_else(|e| e.into_inner()) = Some((session, ms, Instant::now()));
}

/// Called about once a second for a network player that plays live audio.
pub fn publish_player_buffered_ms(stream: u64, ms: f64) {
    publish_buffered_ms(NETWORK_SESSIONS | stream, ms);
}

/// Output session and its buffered audio, unless the output has gone quiet.
pub(crate) fn latest_buffered_ms() -> Option<(u64, f64)> {
    let latest = *LATEST.lock().unwrap_or_else(|e| e.into_inner());
    latest
        .filter(|(session, _, at)| {
            at.elapsed() < Duration::from_secs(if session & NETWORK_SESSIONS != 0 { 3 } else { 1 })
        })
        .map(|(session, ms, _)| (session, ms))
}

const SMOOTHING_SECS: f64 = 5.0;
const SETTLE_SECS: f64 = 15.0;
const LOST_SECS: f64 = 10.0;
const PPM_PER_MS: f64 = 2.0;
const MAX_PPM: f64 = 500.0;
/// The signal stays bit-exact until the buffer has moved this far.
const START_MS: f64 = 60.0;
/// From here on, start even without a quiet moment.
const START_ANYWAY_MS: f64 = 200.0;

#[derive(Default)]
pub(crate) struct DriftControl {
    session: u64,
    age: f64,
    lost: f64,
    smoothed: f64,
    target: Option<f64>,
    correcting: bool,
}

impl DriftControl {
    /// Takes the latest measurement, `dt` seconds after the previous call.
    pub fn update(&mut self, sample: Option<(u64, f64)>, dt: f64) {
        let Some((session, ms)) = sample else {
            self.lost += dt;
            if self.lost >= LOST_SECS {
                self.target = None;
            }
            return;
        };
        if session != self.session || self.lost >= LOST_SECS {
            let correcting = self.correcting;
            *self = Self { session, smoothed: ms, correcting, ..Default::default() };
        }
        self.lost = 0.0;
        self.age += dt;
        self.smoothed += (ms - self.smoothed) * (dt / SMOOTHING_SECS).min(1.0);
        if self.target.is_none() && self.age >= SETTLE_SECS {
            // A network player can have several seconds, which is no reason to change the signal
            let most = if session & NETWORK_SESSIONS != 0 { f64::MAX } else { 1500.0 };
            self.target = Some(self.smoothed.clamp(400.0, most));
        }
    }

    fn error_ms(&self) -> f64 {
        self.target.map_or(0.0, |t| self.smoothed - t)
    }

    /// Trim to use now, or `None` while the signal should stay untouched. The first correction
    /// waits for a quiet moment, because it adds a short delay.
    pub fn trim_ppm(&mut self, quiet: bool) -> Option<f64> {
        let err = self.error_ms();
        if !self.correcting {
            self.correcting = err.abs() >= START_ANYWAY_MS || (quiet && err.abs() >= START_MS);
        }
        self.correcting
            .then(|| (err * PPM_PER_MS).clamp(-MAX_PPM, MAX_PPM))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the loop for `hours` with a clock difference; returns the final and largest error in ms.
    fn simulate(clock_ppm: f64, hours: f64) -> (DriftControl, f64, f64) {
        let mut ctl = DriftControl::default();
        let (mut fill, start) = (720.0, 720.0);
        let mut worst = 0.0f64;
        let mut trim = 0.0;
        for sec in 0..(hours * 3600.0) as usize {
            fill += (clock_ppm - trim) * 1e-3;
            // Chunks and driver buffers make single readings jump around
            let jitter = ((sec * 7919) % 41) as f64 - 20.0;
            ctl.update(Some((1, fill + jitter)), 1.0);
            trim = ctl.trim_ppm(sec % 200 == 0).unwrap_or(0.0);
            worst = worst.max((fill - start).abs());
        }
        (ctl, fill - start, worst)
    }

    #[test]
    fn holds_the_buffer_steady_for_hours() {
        for ppm in [-150.0, -40.0, 40.0, 150.0] {
            let (ctl, last, worst) = simulate(ppm, 10.0);
            assert!(ctl.correcting);
            assert!(worst < 120.0, "{ppm} ppm: worst {worst}");
            assert!((last - ppm / PPM_PER_MS).abs() < 15.0, "{ppm} ppm: settled at {last}");
        }
    }

    #[test]
    fn long_buffer_of_a_network_player_is_kept() {
        let mut ctl = DriftControl::default();
        for _ in 0..600 {
            ctl.update(Some((NETWORK_SESSIONS | 1, 5000.0)), 1.0);
        }
        assert_eq!(ctl.trim_ppm(true), None);
    }

    #[test]
    fn leaves_matching_clocks_alone() {
        let (mut ctl, _, _) = simulate(0.0, 5.0);
        assert_eq!(ctl.trim_ppm(true), None);
    }

    #[test]
    fn waits_for_a_quiet_moment_and_forgets_a_stopped_output() {
        let mut ctl = DriftControl::default();
        for _ in 0..40 {
            ctl.update(Some((1, 700.0)), 1.0);
        }
        for _ in 0..60 {
            ctl.update(Some((1, 800.0)), 1.0);
        }
        assert_eq!(ctl.trim_ppm(false), None);
        assert!(ctl.trim_ppm(true).unwrap() > 150.0);
        for _ in 0..11 {
            ctl.update(None, 1.0);
        }
        assert_eq!(ctl.trim_ppm(false), Some(0.0));
        // Another output starts from its own level
        for _ in 0..40 {
            ctl.update(Some((2, 1000.0)), 1.0);
        }
        assert!(ctl.trim_ppm(false).unwrap().abs() < 1.0);
    }
}
