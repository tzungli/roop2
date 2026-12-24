//! Lock-free real-time stereo VU meter telemetry + pre-rendered Progressive timeline envelope.
//!
//! Two complementary sources feed the frontend VU meters:
//! 1. **Live real-time audio** (`feed_stereo`): WASAPI Exclusive/Shared, AirPlay, Spotify Connect
//!    loopback, and `realtime.rs` streams write L/R RMS & peak into atomics (0 overhead when disabled).
//! 2. **Progressive timeline envelope** (`set_timeline_from_stereo`): DLNA / Progressive PCM & DSD
//!    streams pre-render faster than real time; recording a compact 20 Hz (50 ms/bucket) stereo
//!    envelope lets `snapshot_at(Some(pos_ms), path)` return frame-accurate L/R VU levels at any playback
//!    timestamp or seek position. Envelopes belong to their file: the next track is often prepared,
//!    or another device plays something else, while the shown track still sounds.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

static VU_ENABLED: AtomicBool = AtomicBool::new(false);
static VU_RMS_L: AtomicU32 = AtomicU32::new(0);
static VU_RMS_R: AtomicU32 = AtomicU32::new(0);
static VU_PEAK_L: AtomicU32 = AtomicU32::new(0);
static VU_PEAK_R: AtomicU32 = AtomicU32::new(0);
static VU_LAST_MS: AtomicU64 = AtomicU64::new(0);

const BUCKET_MS: f64 = 50.0; // 20 Hz timeline resolution (~24 KB per 5-min track)
const AMP_SCALE: f64 = 1.25;

struct VuTimeline {
    id: u64,
    path: String,
    start_ms: f64,
    // Each bucket: [rms_l, rms_r, peak_l, peak_r] quantized to 0..255 over 0.0..AMP_SCALE
    buckets: Vec<[u8; 4]>,
}

/// The latest envelopes, newest last.
const MAX_TIMELINES: usize = 6;
static VU_TIMELINES: OnceLock<RwLock<VecDeque<VuTimeline>>> = OnceLock::new();

fn timeline_lock() -> &'static RwLock<VecDeque<VuTimeline>> {
    VU_TIMELINES.get_or_init(Default::default)
}

#[inline]
fn quantize_amp(v: f64) -> u8 {
    ((v.clamp(0.0, AMP_SCALE) / AMP_SCALE) * 255.0).round() as u8
}

#[inline]
fn dequantize_amp(b: u8) -> f32 {
    (b as f32 / 255.0) * (AMP_SCALE as f32)
}

#[inline]
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[inline]
fn lin_to_db(v: f32) -> f32 {
    if v <= 1e-6 {
        -60.0
    } else {
        (20.0 * v.log10()).clamp(-60.0, 6.0)
    }
}

/// Enable or disable real-time atomic VU metering globally.
#[inline]
pub fn set_enabled(enabled: bool) {
    VU_ENABLED.store(enabled, Ordering::Relaxed);
    if !enabled {
        VU_RMS_L.store(0, Ordering::Relaxed);
        VU_RMS_R.store(0, Ordering::Relaxed);
        VU_PEAK_L.store(0, Ordering::Relaxed);
        VU_PEAK_R.store(0, Ordering::Relaxed);
    }
}

/// Check whether live atomic VU metering is currently enabled.
#[inline]
pub fn is_enabled() -> bool {
    VU_ENABLED.load(Ordering::Relaxed)
}

fn build_buckets(l: &[f64], r: &[f64], sample_rate: u32) -> Vec<[u8; 4]> {
    let n = l.len().min(r.len());
    let samples_per_bucket = ((sample_rate as f64) * (BUCKET_MS / 1000.0)).round() as usize;
    if samples_per_bucket == 0 {
        return Vec::new();
    }
    let num_buckets = (n + samples_per_bucket - 1) / samples_per_bucket;
    let mut buckets = Vec::with_capacity(num_buckets);
    let step = (samples_per_bucket / 32).max(1);

    for b in 0..num_buckets {
        let start = b * samples_per_bucket;
        let end = (start + samples_per_bucket).min(n);
        let mut sum_sq_l = 0.0f64;
        let mut sum_sq_r = 0.0f64;
        let mut pk_l = 0.0f64;
        let mut pk_r = 0.0f64;
        let mut count = 0usize;

        let mut i = start;
        while i < end {
            let sl = l[i].abs();
            let sr = r[i].abs();
            sum_sq_l += sl * sl;
            sum_sq_r += sr * sr;
            if sl > pk_l {
                pk_l = sl;
            }
            if sr > pk_r {
                pk_r = sr;
            }
            count += 1;
            i += step;
        }

        if count > 0 {
            let rms_l = (sum_sq_l / count as f64).sqrt();
            let rms_r = (sum_sq_r / count as f64).sqrt();
            buckets.push([
                quantize_amp(rms_l),
                quantize_amp(rms_r),
                quantize_amp(pk_l),
                quantize_amp(pk_r),
            ]);
        } else {
            buckets.push([0, 0, 0, 0]);
        }
    }
    buckets
}

/// Record a compact 20 Hz stereo VU envelope of the file `path` from decoded PCM (used by Progressive
/// PCM / DSD streams).
pub fn set_timeline_from_stereo(path: &str, l: &[f64], r: &[f64], sample_rate: u32, start_sec: f64) -> u64 {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    if l.is_empty() || r.is_empty() || sample_rate == 0 {
        return 0;
    }
    let buckets = build_buckets(l, r, sample_rate);
    if buckets.is_empty() {
        return 0;
    }
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut guard) = timeline_lock().write() {
        while guard.len() >= MAX_TIMELINES {
            guard.pop_front();
        }
        guard.push_back(VuTimeline {
            id,
            path: path.to_string(),
            start_ms: start_sec.max(0.0) * 1000.0,
            buckets,
        });
    }
    id
}

/// Continue the envelope `id` returned by `set_timeline_from_stereo` at `offset_sec` into it.
/// Ignored when newer streams have pushed that envelope out in the meantime.
pub fn extend_timeline_from_stereo(l: &[f64], r: &[f64], sample_rate: u32, id: u64, offset_sec: f64) {
    let at = (offset_sec * 1000.0 / BUCKET_MS).round() as usize;
    let more = build_buckets(l, r, sample_rate);
    if let Ok(mut guard) = timeline_lock().write() {
        if let Some(tl) = guard.iter_mut().find(|tl| tl.id == id) {
            if tl.buckets.len() >= at {
                tl.buckets.truncate(at);
                tl.buckets.extend(more);
            }
        }
    }
}

/// Drop the envelope `id`.
pub fn remove_timeline(id: u64) {
    if let Ok(mut guard) = timeline_lock().write() {
        guard.retain(|tl| tl.id != id);
    }
}

/// Feed a live stereo `f64` audio block into the global atomic VU meter.
/// No-op when metering is disabled.
#[inline]
pub fn feed_stereo(l: &[f64], r: &[f64]) {
    if !VU_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let n = l.len().min(r.len());
    if n == 0 {
        return;
    }

    let step = (n / 256).max(1);
    let mut sum_sq_l = 0.0f64;
    let mut sum_sq_r = 0.0f64;
    let mut pk_l = 0.0f64;
    let mut pk_r = 0.0f64;
    let mut count = 0usize;

    let mut i = 0usize;
    while i < n {
        let sl = l[i].abs();
        let sr = r[i].abs();
        sum_sq_l += sl * sl;
        sum_sq_r += sr * sr;
        if sl > pk_l {
            pk_l = sl;
        }
        if sr > pk_r {
            pk_r = sr;
        }
        count += 1;
        i += step;
    }

    if count == 0 {
        return;
    }

    let rms_l = (sum_sq_l / count as f64).sqrt().min(2.0) as f32;
    let rms_r = (sum_sq_r / count as f64).sqrt().min(2.0) as f32;
    let peak_l = pk_l.min(2.0) as f32;
    let peak_r = pk_r.min(2.0) as f32;

    VU_RMS_L.store(rms_l.to_bits(), Ordering::Relaxed);
    VU_RMS_R.store(rms_r.to_bits(), Ordering::Relaxed);
    VU_PEAK_L.store(peak_l.to_bits(), Ordering::Relaxed);
    VU_PEAK_R.store(peak_r.to_bits(), Ordering::Relaxed);
    VU_LAST_MS.store(now_ms(), Ordering::Relaxed);
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VuMeterSnapshot {
    pub rms_l: f32,
    pub rms_r: f32,
    pub peak_l: f32,
    pub peak_r: f32,
    pub db_l: f32,
    pub db_r: f32,
    pub active: bool,
}

/// Read the latest VU meter levels.
/// Prefers live real-time audio if active within 600 ms; otherwise queries the Progressive
/// timeline envelope at `pos_ms` (with linear interpolation between 50 ms buckets): the newest one of
/// the file `path` that reaches this position, or the newest of all without a path.
pub fn snapshot_at(pos_ms: Option<f64>, path: Option<&str>) -> VuMeterSnapshot {
    let last = VU_LAST_MS.load(Ordering::Relaxed);
    let now = now_ms();
    if last > 0 && now.saturating_sub(last) < 600 {
        let rms_l = f32::from_bits(VU_RMS_L.load(Ordering::Relaxed));
        let rms_r = f32::from_bits(VU_RMS_R.load(Ordering::Relaxed));
        let peak_l = f32::from_bits(VU_PEAK_L.load(Ordering::Relaxed));
        let peak_r = f32::from_bits(VU_PEAK_R.load(Ordering::Relaxed));
        return VuMeterSnapshot {
            rms_l,
            rms_r,
            peak_l,
            peak_r,
            db_l: lin_to_db(rms_l),
            db_r: lin_to_db(rms_r),
            active: true,
        };
    }

    if let Some(ms) = pos_ms {
        if ms.is_finite() && ms >= 0.0 {
            if let Ok(guard) = timeline_lock().read() {
                let of_file = guard.iter().rev().filter(|tl| path.map_or(true, |p| tl.path == p));
                for tl in of_file.take(if path.is_some() { MAX_TIMELINES } else { 1 }) {
                    let rel_ms = ms - tl.start_ms;
                    if rel_ms >= 0.0 && !tl.buckets.is_empty() {
                        let fidx = rel_ms / BUCKET_MS;
                        let idx0 = fidx.floor() as usize;
                        if idx0 < tl.buckets.len() {
                            let idx1 = (idx0 + 1).min(tl.buckets.len() - 1);
                            let frac = (fidx - idx0 as f64) as f32;
                            let b0 = tl.buckets[idx0];
                            let b1 = tl.buckets[idx1];
                            let lerp = |a: u8, b: u8| -> f32 {
                                let fa = dequantize_amp(a);
                                let fb = dequantize_amp(b);
                                fa + (fb - fa) * frac
                            };
                            let rms_l = lerp(b0[0], b1[0]);
                            let rms_r = lerp(b0[1], b1[1]);
                            let peak_l = lerp(b0[2], b1[2]);
                            let peak_r = lerp(b0[3], b1[3]);
                            return VuMeterSnapshot {
                                rms_l,
                                rms_r,
                                peak_l,
                                peak_r,
                                db_l: lin_to_db(rms_l),
                                db_r: lin_to_db(rms_r),
                                active: true,
                            };
                        }
                    }
                }
            }
        }
    }

    VuMeterSnapshot {
        rms_l: 0.0,
        rms_r: 0.0,
        peak_l: 0.0,
        peak_r: 0.0,
        db_l: -60.0,
        db_r: -60.0,
        active: false,
    }
}

/// Backward-compatible live-only snapshot helper.
pub fn snapshot() -> VuMeterSnapshot {
    snapshot_at(None, None)
}
