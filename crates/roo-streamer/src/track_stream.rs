//! Decodes and processes a track in windows while it plays, so that neither the time to first sound
//! nor memory use grows with the length of the track.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::{Arc, LazyLock, Mutex};
use anyhow::{Context, Result};
use roo_decoder::PcmSource;

use crate::session::{
    apply_declipper_if_enabled, apply_gain_db_stereo, apply_pre_upsample_dsp, configured_ir,
    has_active_dsp_or_gain, parse_dsp_extra, total_gain_db, DspStreamOptions,
};

pub(crate) type StereoWindow = (Vec<f64>, Vec<f64>);

/// Covers the first rendered batch plus the look-ahead of the longest resampling filter.
const FIRST_WINDOW_SECS: usize = 8;
const WINDOW_SECS: usize = 10;
/// Audio given to the filters ahead of a window so that their state matches continuous processing.
const SETTLE_SECS: usize = 10;
/// The same for measuring the peak, where far smaller precision is enough.
pub(crate) const SCAN_SETTLE_SECS: usize = 2;

/// Settings that change the samples between the decoder and the true-peak measurement, without the
/// plain gain. `None` when there are none.
fn processing_before_peak(opts: &DspStreamOptions) -> Option<DspStreamOptions> {
    let mut extra = parse_dsp_extra(opts);
    extra.dsd_headroom_db = None;
    extra.headroom_db = 0.0;
    extra.dac_bits = 0;
    extra.analog_mode = String::new(); // runs after the measurement
    let mut only = opts.clone();
    only.gain_db = None;
    only.dsp_extra_json = serde_json::to_string(&extra).ok();
    has_active_dsp_or_gain(&only).then_some(only)
}

/// Seconds of audio needed ahead of and after a window for the enabled filters.
pub(crate) fn context_secs(opts: &DspStreamOptions, src_rate: u32, settle: usize) -> (usize, usize) {
    if processing_before_peak(opts).is_none() {
        return (0, 0);
    }
    let secs = |samples: usize| samples.div_ceil(src_rate.max(1) as usize);
    configured_ir(&opts.conv_json, src_rate)
        .map_or((settle, 1), |ir| (settle + secs(ir.taps() - ir.delay()), 1 + secs(ir.delay())))
}

fn process_for_measuring(opts: &DspStreamOptions, src_rate: u32, l: &mut Vec<f64>, r: &mut Vec<f64>) {
    apply_declipper_if_enabled(opts, l, r);
    apply_gain_db_stereo(l, r, total_gain_db(opts));
    apply_pre_upsample_dsp(opts, src_rate, l, r, false, false, true);
}

/// Start decoding at `opts.start_sec`. The first window begins with `lead_in` frames of silence. Windows arrive ready for the resampler, scaled by `gain`;
/// the sender stops when the receiver is dropped. Returns once the first window is ready.
///
/// A stream that already plays leaves out the first `skip` frames of its track instead. The level
/// meter `vu_id` then goes on.
pub(crate) fn spawn_windows(
    src: PcmSource,
    opts: &DspStreamOptions,
    lead_in: usize,
    skip: usize,
    skip_peq: bool,
    gain: f64,
    vu_id: Arc<AtomicU64>,
) -> Result<(StereoWindow, Receiver<StereoWindow>)> {
    let (tx, rx) = sync_channel(1);
    let opts = opts.clone();
    std::thread::spawn(move || {
        roo_dsp::set_macos_dsp_thread_qos();
        let rate = src.sample_rate;
        let sr = rate as usize;
        let (pre_secs, post_secs) = context_secs(&opts, rate, SETTLE_SECS);
        let chunk = WINDOW_SECS.max(pre_secs) * sr;
        let (start_sec, mut offset) = match skip {
            0 => (opts.start_sec, 0),
            // Filters settle in the audio ahead
            _ => src.skip_frames(opts.start_sec, skip.saturating_sub(pre_secs.max(1) * sr)),
        };
        let mut settling = skip - offset;
        let result = src.stream_windows(
            start_sec,
            settling + FIRST_WINDOW_SECS * sr,
            chunk,
            pre_secs * sr,
            post_secs * sr,
            |raw_l, raw_r, pre, n| {
                let (mut l, mut r) = (raw_l.to_vec(), raw_r.to_vec());
                apply_declipper_if_enabled(&opts, &mut l, &mut r);
                apply_gain_db_stereo(&mut l, &mut r, total_gain_db(&opts));
                let cut = std::mem::take(&mut settling).min(n);
                offset += cut;
                let (pre, n) = (pre + cut, n - cut);
                let (own_l, own_r) = (&l[pre..pre + n], &r[pre..pre + n]);
                if offset == 0 {
                    let id = roo_dsp::vu_meter::set_timeline_from_stereo(&opts.file_path, own_l, own_r, rate, opts.start_sec);
                    vu_id.store(id, Ordering::Relaxed);
                } else {
                    let at = offset as f64 / rate as f64;
                    roo_dsp::vu_meter::extend_timeline_from_stereo(own_l, own_r, rate, vu_id.load(Ordering::Relaxed), at);
                }
                let mut len = n;
                if offset == 0 && lead_in > 0 {
                    // Filters run in from this silence, and their pre-ringing sounds in it.
                    for ch in [&mut l, &mut r] {
                        ch.splice(..0, std::iter::repeat(0.0).take(lead_in));
                    }
                    len += lead_in;
                }
                offset += n;
                apply_pre_upsample_dsp(&opts, rate, &mut l, &mut r, false, skip_peq, false);
                for ch in [&mut l, &mut r] {
                    ch.truncate(pre + len);
                    ch.drain(..pre);
                    if gain != 1.0 {
                        ch.iter_mut().for_each(|s| *s *= gain);
                    }
                }
                tx.send((l, r)).is_ok()
            },
        );
        if let Err(e) = result {
            tracing::warn!("[TrackStream] Failed to decode '{}': {}", opts.file_path, e);
        }
    });
    let first = rx.recv().context("No audio samples read from file")?;
    Ok((first, rx))
}

/// True peak of the whole track as it reaches the resampler. Measuring all of it, wherever playback
/// starts, keeps the level the same after seeking. Known tracks are answered from memory. `while_playing`
/// leaves most of the processor to other work, and `stop` ends the measurement without a result.
pub(crate) fn whole_track_true_peak(
    src: &PcmSource,
    opts: &DspStreamOptions,
    while_playing: bool,
    stop: &AtomicBool,
) -> Option<f64> {
    static KNOWN: LazyLock<Mutex<HashMap<String, f64>>> = LazyLock::new(Default::default);

    let gain = total_gain_db(opts)
        .map_or(1.0, |db| 10.0f64.powf(db.clamp(-60.0, 60.0) / 20.0));
    let mut measured = processing_before_peak(opts);
    if let Some(m) = measured.as_mut() {
        m.gain_db = total_gain_db(opts); // not every processor is linear
    }
    let meta = std::fs::metadata(&opts.file_path).ok()?;
    let settings = measured.as_ref().map(|m| {
        (&m.peq_json, &m.conv_json, &m.dsp_extra_json, m.gain_db.map(f64::to_bits))
    });
    let key = format!("{}|{}|{:?}|{settings:?}", opts.file_path, meta.len(), meta.modified().ok());
    let after_scan = if measured.is_some() { 1.0 } else { gain };
    if let Some(peak) = KNOWN.lock().ok()?.get(&key) {
        return Some(peak * after_scan);
    }
    let peak = scan_true_peak(src, measured.as_ref(), while_playing || opts.gapless.unwrap_or(false), stop)?;
    let mut known = KNOWN.lock().ok()?;
    if known.len() >= 4096 {
        known.clear();
    }
    known.insert(key, peak);
    Some(peak * after_scan)
}

fn scan_true_peak(
    src: &PcmSource,
    dsp: Option<&DspStreamOptions>,
    in_background: bool,
    stop: &AtomicBool,
) -> Option<f64> {
    const MEMORY_BUDGET: usize = 512 << 20;
    /// Extra seconds decoded around a section: decoders settle in it, and sections overlap.
    const LEAD: f64 = 0.25;
    const OVERLAP: f64 = 0.05;

    let rate = src.sample_rate as f64;
    let total = src.frames_from(0.0) as f64 / rate;
    let (pre, post) = dsp.map_or((0, 0), |o| context_secs(o, src.sample_rate, SCAN_SETTLE_SECS));
    let section = if dsp.is_some() { WINDOW_SECS.max(pre) } else { 5 };
    let sections = (total / section as f64).ceil() as usize;

    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    // Preparing the next track must not disturb the one that is playing.
    let wanted = if in_background { (cores / 4).clamp(1, 3) } else { (cores * 3 / 4).clamp(2, 12) };
    // Convolution writes a second copy of the section.
    let copies = if dsp.is_some_and(|o| configured_ir(&o.conv_json, src.sample_rate).is_some()) { 2 } else { 1 };
    let section_bytes = (section + pre + post + 1) * src.sample_rate as usize * 16 * copies;
    let threads = wanted.min(MEMORY_BUDGET / section_bytes).clamp(1, sections.max(1));

    src.warm_os_cache();
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let worker = || {
        let (mut l, mut r) = (Vec::new(), Vec::new());
        let mut peak = 0.0f64;
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if stop.load(Ordering::Relaxed) {
                failed.store(true, Ordering::Relaxed);
            }
            if i >= sections || failed.load(Ordering::Relaxed) {
                return peak;
            }
            let start = (i * section) as f64;
            let open_at = (start - pre as f64 - LEAD).max(0.0);
            let end = start + section as f64;
            let need = ((end - open_at + post as f64 + LEAD) * rate) as usize;
            l.clear();
            r.clear();
            let decoded = src.stream_from(open_at, |a, b| {
                l.extend_from_slice(a);
                r.extend_from_slice(b);
                l.len() < need
            });
            if decoded.is_err() {
                failed.store(true, Ordering::Relaxed);
                return peak;
            }
            if let Some(opts) = dsp {
                process_for_measuring(opts, src.sample_rate, &mut l, &mut r);
            }
            let from = (((start - open_at - OVERLAP) * rate).max(0.0) as usize).min(l.len());
            let to = (((end - open_at + OVERLAP) * rate) as usize).min(l.len());
            peak = peak.max(roo_dsp::estimate_stereo_true_peak_8x(&l[from..to], &r[from..to]));
        }
    };
    let peak = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads).map(|_| s.spawn(worker)).collect();
        handles.into_iter().try_fold(0.0f64, |peak, h| h.join().ok().map(|p| peak.max(p)))
    })?;
    (!failed.load(Ordering::Relaxed)).then_some(peak)
}
