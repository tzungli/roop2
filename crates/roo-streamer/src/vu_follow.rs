//! Level meter for files that reach the player without passing the DSP engine: unprocessed playback on
//! System Output, native DSD and files sent to a device as they are. While the meter asks for levels
//! that no stream has recorded, the file is decoded a little ahead of the playing position.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use roo_dsp::vu_meter::{
    extend_timeline_from_stereo, remove_timeline, set_timeline_from_stereo, snapshot_at, VuMeterSnapshot,
};

/// Decoded ahead of the playing position. Long tracks and DSD would take long to decode as a whole.
const AHEAD_SECS: f64 = 30.0;
/// The meter was closed or playback paused.
const IDLE: Duration = Duration::from_secs(5);

struct Progress {
    pos: f64,
    asked: Instant,
    decoded_to: f64,
    finished: bool,
}

struct Follower {
    path: String,
    start: f64,
    stop: Arc<AtomicBool>,
    progress: Arc<Mutex<Progress>>,
}

impl Follower {
    fn spawn(path: &str, pos: f64) -> Self {
        let start = (pos - 1.0).floor().max(0.0);
        let stop = Arc::new(AtomicBool::new(false));
        let progress =
            Arc::new(Mutex::new(Progress { pos, asked: Instant::now(), decoded_to: start, finished: false }));
        let worker = (path.to_string(), stop.clone(), progress.clone());
        std::thread::spawn(move || {
            let (path, stop, progress) = worker;
            decode(&path, start, &stop, &progress);
        });
        Self { path: path.to_string(), start, stop, progress }
    }

    /// Note the playing position. False when this decoder will not reach it soon.
    fn follow(&self, path: &str, pos: f64) -> bool {
        if self.path != path || pos < self.start {
            return false;
        }
        let mut p = self.progress.lock().unwrap();
        if p.finished {
            // Nothing more to come; before its end, newer streams have pushed the levels out
            return pos >= p.decoded_to;
        }
        p.pos = pos;
        p.asked = Instant::now();
        !self.stop.load(Ordering::Relaxed) && pos < p.decoded_to + AHEAD_SECS
    }
}

fn decode(path: &str, start: f64, stop: &AtomicBool, progress: &Mutex<Progress>) {
    let (mut l, mut r) = (Vec::new(), Vec::new());
    let mut rate = 0u32;
    let mut id = 0u64;
    let mut done = 0usize; // whole seconds recorded
    let mut record = |l: &[f64], r: &[f64], rate: u32, done: usize| {
        if id == 0 {
            id = set_timeline_from_stereo(path, l, r, rate, start);
        } else {
            extend_timeline_from_stereo(l, r, rate, id, done as f64);
        }
    };
    let result = roo_decoder::stream_pcm_chunks_from(path, start, |sr, cl, cr| {
        rate = sr;
        l.extend_from_slice(cl);
        r.extend_from_slice(cr);
        let sec = sr as usize;
        while sec > 0 && l.len() >= sec {
            record(&l[..sec], &r[..sec], sr, done);
            l.drain(..sec);
            r.drain(..sec);
            done += 1;
        }
        loop {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            {
                let mut p = progress.lock().unwrap();
                p.decoded_to = start + done as f64;
                if p.decoded_to < p.pos + AHEAD_SECS {
                    return true;
                }
                if p.asked.elapsed() > IDLE {
                    stop.store(true, Ordering::Relaxed);
                    return false;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    if let Err(e) = result {
        tracing::warn!("[VuMeter] Failed to decode '{}': {}", path, e);
    }
    if stop.load(Ordering::Relaxed) {
        remove_timeline(id);
        return;
    }
    if !l.is_empty() {
        record(&l, &r, rate, done);
    }
    let mut p = progress.lock().unwrap();
    p.decoded_to = start + done as f64 + l.len() as f64 / rate.max(1) as f64;
    p.finished = true;
}

/// Levels at `pos_ms` of the file that is playing. Without a path, those of the latest stream.
pub fn vu_snapshot(pos_ms: Option<f64>, path: Option<&str>) -> VuMeterSnapshot {
    static FOLLOWER: Mutex<Option<Follower>> = Mutex::new(None);

    let snap = snapshot_at(pos_ms, path);
    if let (Some(ms), Some(path)) = (pos_ms.filter(|ms| ms.is_finite() && *ms >= 0.0), path) {
        let mut current = FOLLOWER.lock().unwrap();
        let following = current.as_ref().is_some_and(|f| f.follow(path, ms / 1000.0));
        if !following && !snap.active {
            if let Some(old) = current.replace(Follower::spawn(path, ms / 1000.0)) {
                old.stop.store(true, Ordering::Relaxed);
            }
        }
    }
    snap
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `secs` seconds whose left level rises by 0.1 every 5 seconds; the right one is half of it.
    fn write_wav(name: &str, secs: usize) -> String {
        const RATE: usize = 8000;
        let path = std::env::temp_dir().join(format!("{}_{}.wav", name, std::process::id()));
        let mut data = Vec::new();
        for i in 0..secs * RATE {
            let v = (1 + i / (5 * RATE)) as f64 * 0.1 * if i % 2 == 0 { 1.0 } else { -1.0 };
            data.extend_from_slice(&((v * 32767.0) as i16).to_le_bytes());
            data.extend_from_slice(&((v * 0.5 * 32767.0) as i16).to_le_bytes());
        }
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
        wav.extend_from_slice(&(RATE as u32).to_le_bytes());
        wav.extend_from_slice(&(RATE as u32 * 4).to_le_bytes());
        wav.extend_from_slice(b"\x04\0\x10\0data");
        wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
        wav.extend_from_slice(&data);
        std::fs::write(&path, wav).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn level(path: &str, sec: f64) -> VuMeterSnapshot {
        let t0 = Instant::now();
        loop {
            let snap = vu_snapshot(Some(sec * 1000.0), Some(path));
            if snap.active || t0.elapsed() > Duration::from_secs(5) {
                return snap;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn test_unprocessed_file_moves_the_meter_wherever_it_plays() {
        let song = write_wav("vu_follow_song", 45);
        let next = write_wav("vu_follow_next", 10);

        // From the start, further on, after seeking far ahead and back
        for (sec, want) in [(2.0, 0.1), (7.0, 0.2), (42.0, 0.9), (12.0, 0.3)] {
            let snap = level(&song, sec);
            assert!(snap.active, "no level at {sec} s");
            assert!((snap.rms_l - want).abs() < 0.02, "{} at {sec} s", snap.rms_l);
            assert!((snap.rms_r - want * 0.5).abs() < 0.02, "{} at {sec} s", snap.rms_r);
        }

        // The next track, prepared while this one still plays, does not take over the meter
        let quiet = vec![0.01; 8000];
        set_timeline_from_stereo(&next, &quiet, &quiet, 8000, 0.0);
        assert!((level(&song, 12.0).rms_l - 0.3).abs() < 0.02);
        assert!((level(&next, 0.5).rms_l - 0.01).abs() < 0.01);
        // Past what its stream has recorded
        assert!((level(&next, 7.0).rms_l - 0.2).abs() < 0.02);

        // Six newer streams push the levels of an earlier track out
        assert!((level(&next, 7.0).rms_l - 0.2).abs() < 0.02);
        for i in 0..6 {
            set_timeline_from_stereo(&format!("other{i}"), &quiet, &quiet, 8000, 0.0);
        }
        assert!((level(&next, 7.0).rms_l - 0.2).abs() < 0.02);

        // After the end and for a file that cannot be read the needles rest
        assert!(!vu_snapshot(Some(60_000.0), Some(&next)).active);
        assert!(!vu_snapshot(Some(0.0), Some("Z:/missing/file.flac")).active);
        let _ = std::fs::remove_file(song);
        let _ = std::fs::remove_file(next);
    }
}
