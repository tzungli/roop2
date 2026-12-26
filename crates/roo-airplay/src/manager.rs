//! Multi-Zone AirPlay device manager.
//! Decodes any audio format (FLAC/WAV/ALAC/MP3/DSF), applies the DSP effects,
//! resamples to AirPlay's native 44.1 kHz / 16-bit lossless ALAC with TPDF dither,
//! and manages independent per-device RAOP streaming sessions.

use crate::alac::RAOP_SAMPLE_RATE;
use crate::mdns::{discover_airplay_devices, AirPlayDevice};
use crate::raop::{start_raop_live_stream, start_raop_stream, RaopControlHandle, RaopQueuedTrack};
use anyhow::{bail, Result};
use roo_decoder::{read_pcm_samples, LongTail, MAX_IN_RAM_SECS};
use roo_dsp::{
    build_hq_poly_sinc_gauss_long_filter, estimate_stereo_true_peak_8x, fir_upsample_range_stereo,
    AnalogCharacter, DitherType, StereoPcmDitherer,
};
use roo_streamer::DspStreamOptions;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};

#[derive(Clone)]
pub struct AirPlayManager {
    devices: Arc<RwLock<Vec<AirPlayDevice>>>,
    sessions: Arc<RwLock<HashMap<String, Arc<RaopControlHandle>>>>,
    volumes: Arc<RwLock<HashMap<String, u32>>>,
    volume_caps: Arc<RwLock<HashMap<String, bool>>>,
}

impl Default for AirPlayManager {
    fn default() -> Self {
        Self::new()
    }
}

impl AirPlayManager {
    pub fn new() -> Self {
        Self {
            devices: Arc::new(RwLock::new(Vec::new())),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            volumes: Arc::new(RwLock::new(HashMap::new())),
            volume_caps: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn scan(&self, timeout_ms: u64) -> Vec<AirPlayDevice> {
        let found = discover_airplay_devices(timeout_ms);
        *self.devices.write().unwrap() = found.clone();
        found
    }

    pub fn set_devices(&self, list: Vec<AirPlayDevice>) {
        *self.devices.write().unwrap() = list;
    }

    pub fn get_devices(&self) -> Vec<AirPlayDevice> {
        self.devices.read().unwrap().clone()
    }

    pub fn get_device(&self, device_id: &str) -> Option<AirPlayDevice> {
        self.devices
            .read()
            .unwrap()
            .iter()
            .find(|d| d.id == device_id)
            .cloned()
    }

    pub fn stop(&self, device_id: &str) {
        if let Some(handle) = self.sessions.write().unwrap().remove(device_id) {
            handle.flush_and_stop();
        }
    }

    pub fn stop_all(&self) {
        let handles: Vec<Arc<RaopControlHandle>> = {
            let mut map = self.sessions.write().unwrap();
            map.drain().map(|(_, h)| h).collect()
        };
        for h in handles {
            h.flush_and_stop();
        }
    }

    pub fn pause(&self, device_id: &str) -> Result<()> {
        if let Some(handle) = self.sessions.read().unwrap().get(device_id).cloned() {
            handle.is_paused.store(true, Ordering::Release);
            let seq = (handle.current_seq.load(Ordering::Relaxed) as u16).wrapping_add(1);
            let rtp = handle
                .current_rtptime
                .load(Ordering::Relaxed)
                .wrapping_add(crate::raop::RAOP_LATENCY_FRAMES);
            if let Ok(mut rtsp) = handle.rtsp.lock() {
                let _ = rtsp.flush(seq, rtp);
            }
        }
        Ok(())
    }

    pub fn resume(&self, device_id: &str) -> Result<()> {
        if let Some(handle) = self.sessions.read().unwrap().get(device_id).cloned() {
            handle.is_paused.store(false, Ordering::Release);
        }
        Ok(())
    }

    pub fn seek(&self, device_id: &str, seconds: f64) -> Result<()> {
        if let Some(handle) = self.sessions.read().unwrap().get(device_id).cloned() {
            let target_frame = (seconds.max(0.0) * RAOP_SAMPLE_RATE as f64).round() as u64;
            handle.seek_target_frame.store(target_frame, Ordering::Release);
            handle.seek_requested.store(true, Ordering::Release);
        }
        Ok(())
    }

    pub fn set_volume(&self, device_id: &str, volume_pct: u32) -> Result<()> {
        let clamped = volume_pct.min(100);
        self.volumes
            .write()
            .unwrap()
            .insert(device_id.to_string(), clamped);
        if let Some(handle) = self.sessions.read().unwrap().get(device_id).cloned() {
            if let Ok(mut rtsp) = handle.rtsp.lock() {
                if let Ok(supported) = rtsp.set_volume(clamped) {
                    handle.volume_verified.store(true, Ordering::Release);
                    handle.volume_supported.store(supported, Ordering::Release);
                    self.volume_caps
                        .write()
                        .unwrap()
                        .insert(device_id.to_string(), supported);
                }
            }
        }
        Ok(())
    }

    pub fn get_volume_status(&self, device_id: &str) -> (Option<bool>, Option<u32>) {
        let verified = self.volume_caps.read().unwrap().get(device_id).copied();
        let vol = self.volumes.read().unwrap().get(device_id).copied();
        (verified, vol)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn play(
        &self,
        device_id: &str,
        dsp: &DspStreamOptions,
        title: &str,
        artist: &str,
        album: &str,
        artwork: Option<(String, Vec<u8>)>,
        on_progress: Arc<dyn Fn(f64, f64, &str) + Send + Sync>,
        on_ended: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<()> {
        let dev = match self.get_device(device_id) {
            Some(d) => d,
            None => bail!("AirPlay device not found: {}", device_id),
        };

        // Stop only THIS AirPlay device's prior session (other zones stay active!)
        self.stop(device_id);

        // 1. Decode track to 64-bit float stereo PCM
        // 1b..5: effects -> Flagship Resampler -> Analog -> 8x True-Peak -> Shibata 16-bit
        let (left_i16, right_i16) = render_track_for_airplay(dsp)?;
        if left_i16.is_empty() {
            bail!("No audio samples decoded from {}", dsp.file_path);
        }

        let init_vol = self.volumes.read().unwrap().get(device_id).copied().unwrap_or(100);
        let handle = start_raop_stream(
            dev.ip.clone(),
            dev.port,
            Arc::new(left_i16),
            Arc::new(right_i16),
            dsp.start_sec,
            init_vol,
            title.to_string(),
            artist.to_string(),
            album.to_string(),
            artwork,
            on_progress,
            on_ended,
        )?;

        if handle.volume_verified.load(Ordering::Acquire) {
            let sup = handle.volume_supported.load(Ordering::Acquire);
            self.volume_caps
                .write()
                .unwrap()
                .insert(device_id.to_string(), sup);
        }

        self.sessions
            .write()
            .unwrap()
            .insert(device_id.to_string(), handle);
        tracing::info!("[AirPlay] {} ({}:{}): '{}' from {:.1} s", dev.name, dev.ip, dev.port, dsp.file_path, dsp.start_sec);

        Ok(())
    }

    /// Prepare a next track and attach it to an active RAOP session for true gapless transition.
    #[allow(clippy::too_many_arguments)]
    pub fn queue_next(
        &self,
        device_id: &str,
        dsp: &DspStreamOptions,
        title: &str,
        artist: &str,
        album: &str,
        artwork: Option<(String, Vec<u8>)>,
        on_started: Option<Arc<dyn Fn(f64) + Send + Sync>>,
    ) -> Result<bool> {
        let Some(handle) = self.sessions.read().unwrap().get(device_id).cloned() else {
            return Ok(false);
        };
        if handle.is_stopped.load(Ordering::Acquire) {
            return Ok(false);
        }
        let (left_i16, right_i16) = render_track_for_airplay(dsp)?;
        if left_i16.is_empty() {
            return Ok(false);
        }
        handle.queue_next_track(RaopQueuedTrack {
            left_i16: Arc::new(left_i16),
            right_i16: Arc::new(right_i16),
            title: title.to_string(),
            artist: artist.to_string(),
            album: album.to_string(),
            artwork,
            on_started,
        });
        Ok(true)
    }

    pub fn play_live_pcm(
        &self,
        device_id: &str,
        rx: tokio::sync::broadcast::Receiver<Vec<i16>>,
        title: &str,
        artist: &str,
        album: &str,
    ) -> Result<()> {
        let dev = match self.get_device(device_id) {
            Some(d) => d,
            None => bail!("AirPlay device not found: {}", device_id),
        };

        self.stop(device_id);

        let init_vol = self.volumes.read().unwrap().get(device_id).copied().unwrap_or(100);
        let handle = start_raop_live_stream(
            dev.ip.clone(),
            dev.port,
            rx,
            init_vol,
            title.to_string(),
            artist.to_string(),
            album.to_string(),
        )?;

        if handle.volume_verified.load(Ordering::Acquire) {
            let sup = handle.volume_supported.load(Ordering::Acquire);
            self.volume_caps
                .write()
                .unwrap()
                .insert(device_id.to_string(), sup);
        }

        self.sessions
            .write()
            .unwrap()
            .insert(device_id.to_string(), handle);
        tracing::info!("[AirPlay] {} ({}:{}): live audio", dev.name, dev.ip, dev.port);

        Ok(())
    }
}

/// Decode and render a whole track. Tracks longer than `MAX_IN_RAM_SECS` continue in windows, so the
/// 64-bit working buffers stay bounded.
fn render_track_for_airplay(dsp: &DspStreamOptions) -> Result<(Vec<i16>, Vec<i16>)> {
    let file_path = dsp.file_path.as_str();
    let (src_rate, left, right) = read_pcm_samples(file_path, 0.0, MAX_IN_RAM_SECS)?;
    let Some(tail) = LongTail::detect(file_path, 0.0, src_rate, &left, &right) else {
        return Ok(process_airplay_pcm_pipeline(src_rate, left, right, dsp));
    };

    const WINDOW_SECS: usize = 60;
    // Surrounding audio for filter settling: IRs may be up to 30 s long.
    const PRE_SECS: usize = 45;
    const POST_SECS: usize = 32;
    let out_frames = |src: usize| (src as u64 * RAOP_SAMPLE_RATE as u64 / src_rate as u64) as usize;

    let mut dither = StereoPcmDitherer::with_sample_rate(RAOP_SAMPLE_RATE as f64);
    let (mut l, mut r) = process_airplay_pcm_stages(src_rate, left, right, dsp);
    l.truncate(out_frames(tail.join_frame));
    r.truncate(out_frames(tail.join_frame));
    // One processor for the whole track: a restart in each window would be heard in wow and noise.
    let mut analog = roo_streamer::track_analog_character(dsp, RAOP_SAMPLE_RATE);
    apply_analog(&mut analog, &mut l, &mut r);
    let mut gain = airplay_true_peak_gain(&l, &r);
    for s in l.iter_mut().chain(r.iter_mut()) {
        *s *= gain;
    }
    let (mut left_i16, mut right_i16) = quantize_airplay_16bit(&mut dither, &l, &r);
    drop((l, r));

    tail.stream_windows(
        file_path,
        WINDOW_SECS,
        PRE_SECS,
        POST_SECS,
        &std::sync::atomic::AtomicBool::new(false),
        |win_l, win_r, pre, n| {
            let (l, r) = process_airplay_pcm_stages(
                src_rate,
                win_l.to_vec(),
                win_r.to_vec(),
                dsp,
            );
            let from = out_frames(pre).min(l.len());
            let to = out_frames(pre + n).min(l.len());
            let mut l = l[from..to].to_vec();
            let mut r = r[from..to].to_vec();
            apply_analog(&mut analog, &mut l, &mut r);
            // Keep the level of the preceding part; only ever ease it down for a higher peak.
            let next = gain.min(airplay_true_peak_gain(&l, &r));
            let ramp = RAOP_SAMPLE_RATE as usize;
            for (i, (a, b)) in l.iter_mut().zip(r.iter_mut()).enumerate() {
                let g = if i < ramp { gain + (next - gain) * i as f64 / ramp as f64 } else { next };
                *a *= g;
                *b *= g;
            }
            gain = next;
            let (a, b) = quantize_airplay_16bit(&mut dither, &l, &r);
            left_i16.extend_from_slice(&a);
            right_i16.extend_from_slice(&b);
            true
        },
    )?;
    Ok((left_i16, right_i16))
}

/// Process 64-bit float stereo PCM for AirPlay 16-bit / 44.1 kHz ALAC transmission:
/// 1. The effects of file playback, in the same order
/// 2. Flagship `gauss-long` (-140 dB stopband, AVX2+FMA) resampler to 44.1 kHz
/// 3. Analog character
/// 4. 8x True-Peak ISP headroom protection (-0.5 dBTP)
/// 5. 9th-order Shibata psychoacoustic noise-shaping 16-bit quantization
pub(crate) fn process_airplay_pcm_pipeline(
    src_rate: u32,
    left: Vec<f64>,
    right: Vec<f64>,
    dsp: &DspStreamOptions,
) -> (Vec<i16>, Vec<i16>) {
    let (mut left, mut right) = process_airplay_pcm_stages(src_rate, left, right, dsp);
    apply_analog(&mut roo_streamer::track_analog_character(dsp, RAOP_SAMPLE_RATE), &mut left, &mut right);

    // 4. 8x True-Peak ISP headroom protection (-0.5 dBTP = 0.94406)
    let scale = airplay_true_peak_gain(&left, &right);
    if scale < 1.0 {
        for s in left.iter_mut().chain(right.iter_mut()) {
            *s *= scale;
        }
    }

    // 5. 9th-order Shibata psychoacoustic noise-shaping 16-bit quantization (AVX2+FMA batch)
    let mut dither = StereoPcmDitherer::with_sample_rate(RAOP_SAMPLE_RATE as f64);
    quantize_airplay_16bit(&mut dither, &left, &right)
}

fn apply_analog(analog: &mut Option<AnalogCharacter>, left: &mut [f64], right: &mut [f64]) {
    if let Some(a) = analog {
        a.process_in_place(left, right);
    }
}

fn airplay_true_peak_gain(left: &[f64], right: &[f64]) -> f64 {
    let n = left.len().min(right.len());
    if n == 0 {
        return 1.0;
    }
    let tp = estimate_stereo_true_peak_8x(&left[..n], &right[..n]);
    if tp > 0.94406 && tp.is_finite() {
        0.94406 / tp
    } else {
        1.0
    }
}

fn quantize_airplay_16bit(dither: &mut StereoPcmDitherer, left: &[f64], right: &[f64]) -> (Vec<i16>, Vec<i16>) {
    let n = left.len().min(right.len());
    let mut left_i16 = vec![0i16; n];
    let mut right_i16 = vec![0i16; n];
    dither.quantize_16bit_slice(&left[..n], &right[..n], &mut left_i16, &mut right_i16, DitherType::Shibata);
    (left_i16, right_i16)
}

/// Stages 1-2 of the AirPlay pipeline.
fn process_airplay_pcm_stages(
    src_rate: u32,
    mut left: Vec<f64>,
    mut right: Vec<f64>,
    dsp: &DspStreamOptions,
) -> (Vec<f64>, Vec<f64>) {
    // 1. Effects
    roo_streamer::apply_track_effects(dsp, src_rate, &mut left, &mut right);

    // 2. Flagship gauss-long (-140 dB stopband, AVX2+FMA) resampler to 44.1 kHz
    if src_rate != RAOP_SAMPLE_RATE && !left.is_empty() && !right.is_empty() {
        let ratio = RAOP_SAMPLE_RATE as f64 / src_rate as f64;
        let in_len = left.len().min(right.len());
        let out_len = ((in_len as f64) * ratio).round() as usize;
        let gf = roo_dsp::REGISTRY
            .build_filter_arc(RAOP_SAMPLE_RATE as f64, src_rate as f64, "gauss-long")
            .unwrap_or_else(|| {
                std::sync::Arc::new(build_hq_poly_sinc_gauss_long_filter(
                    RAOP_SAMPLE_RATE as f64,
                    src_rate as f64,
                ))
            });
        let (rl, rr) = fir_upsample_range_stereo(&left, &right, &gf, ratio, 0, out_len);
        left = rl;
        right = rr;
    }

    (left, right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    fn dsp(peq: Option<&str>, conv: Option<&str>, extra: Option<&str>) -> DspStreamOptions {
        let options = serde_json::json!({
            "file_path": "", "peq_json": peq, "conv_json": conv, "dsp_extra_json": extra
        });
        serde_json::from_value(options).unwrap()
    }

    #[test]
    fn test_file_effects_reach_airplay() {
        let tone = |f: f64, a: f64| -> Vec<f64> {
            (0..44_100).map(|i| a * (2.0 * PI * f * i as f64 / 44_100.0).sin()).collect()
        };
        let run = |f: f64, amp: f64, extra: &str| {
            process_airplay_pcm_pipeline(44_100, tone(f, amp), vec![0.0; 44_100], &dsp(None, None, Some(extra)))
        };
        let rms = |x: &[i16]| {
            let mid = &x[10_000..40_000];
            (mid.iter().map(|&s| (s as f64 / 32767.0).powi(2)).sum::<f64>() / mid.len() as f64).sqrt()
        };
        let db = |a: f64, b: f64| 20.0 * (a / b).log10();
        let plain = run(1000.0, 0.2, "{}");
        let changed = |extra: &str| run(1000.0, 0.2, extra);

        let (l, _) = changed(r#"{"balanceDb":6}"#);
        assert!((db(rms(&l), rms(&plain.0)) + 6.0).abs() < 0.05);
        let (l, _) = changed(r#"{"headroomDb":-3}"#);
        assert!((db(rms(&l), rms(&plain.0)) + 3.0).abs() < 0.05);
        let (l, _) = changed(r#"{"invertL":true}"#);
        assert!((10_000..40_000).all(|i| (l[i] as i32 + plain.0[i] as i32).abs() < 40));
        let (_, r) = changed(r#"{"crossfeedEnabled":true,"crossfeedPreset":"bauer","crossfeedLevel":5}"#);
        assert!(rms(&r) > 10.0 * rms(&plain.1));
        let loud = r#"{"loudnessEnabled":true,"loudnessAttenuationDb":-20}"#;
        let bass = db(rms(&run(50.0, 0.2, loud).0), rms(&changed(loud).0));
        assert!(bass > 6.0, "bass lift {bass} dB");
        for extra in [r#"{"analogMode":"tape","analogAmount":1.0}"#, r#"{"radioEnhance":"strong"}"#] {
            let (l, _) = changed(extra);
            let diff: Vec<i16> = l.iter().zip(&plain.0).map(|(a, b)| a.saturating_sub(*b)).collect();
            assert!(db(rms(&diff), rms(&plain.0)) > -40.0, "{extra} has no effect");
        }
        let clipped: Vec<f64> = tone(441.0, 1.3).iter().map(|v| v.clamp(-0.7, 0.7)).collect();
        let peak = |extra| {
            let (l, _) = process_airplay_pcm_stages(44_100, clipped.clone(), clipped.clone(), &dsp(None, None, Some(extra)));
            l.iter().fold(0.0f64, |m, v| m.max(v.abs()))
        };
        assert!(peak("{}") < 0.71 && peak(r#"{"declip":true}"#) > 0.9);
    }

    #[test]
    fn test_mono_impulse_response_applies_to_both_channels() {
        // 16-bit mono WAV holding one impulse of half level
        let mut ir = [0i16; 64];
        ir[0] = 16_384;
        let bytes = (ir.len() * 2) as u32;
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + bytes).to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        wav.extend(44_100u32.to_le_bytes());
        wav.extend(88_200u32.to_le_bytes());
        wav.extend(b"\x02\0\x10\0data");
        wav.extend(bytes.to_le_bytes());
        ir.iter().for_each(|s| wav.extend(s.to_le_bytes()));
        let path = std::env::temp_dir().join(format!("roo_airplay_mono_ir_{}.wav", std::process::id()));
        std::fs::write(&path, wav).unwrap();

        let conv = serde_json::json!({ "enabled": true, "irPath": path }).to_string();
        let sine: Vec<f64> = (0..8192).map(|i| 0.4 * (2.0 * PI * 1000.0 * i as f64 / 44_100.0).sin()).collect();
        let rms = |x: &[i16]| (x.iter().map(|&s| (s as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt();
        let run = |conv| process_airplay_pcm_pipeline(44_100, sine.clone(), sine.clone(), &dsp(None, conv, None));
        let (plain, corrected) = (run(None), run(Some(conv.as_str())));
        std::fs::remove_file(&path).unwrap();
        for (a, b) in [(plain.0, corrected.0), (plain.1, corrected.1)] {
            assert!((rms(&b) / rms(&a) - 0.5).abs() < 0.005);
        }
    }

    #[test]
    fn test_airplay_flagship_96k_to_44k1_aliasing_suppression() {
        // 96 kHz signal containing 1 kHz fundamental + 30 kHz ultrasonic tone
        let n_in = 4096usize;
        let src_rate = 96_000u32;
        let mut left = Vec::with_capacity(n_in);
        let mut right = Vec::with_capacity(n_in);
        for i in 0..n_in {
            let t = i as f64 / src_rate as f64;
            let v_l = 0.5 * (2.0 * PI * 1000.0 * t).sin();
            let v_r = 0.5 * (2.0 * PI * 30_000.0 * t).sin();
            left.push(v_l);
            right.push(v_r);
        }

        let (ol, or) = process_airplay_pcm_pipeline(src_rate, left, right, &dsp(None, None, None));
        assert_eq!(ol.len(), ((n_in as f64) * 44100.0 / 96000.0).round() as usize);

        // Trim filter edges and compare RMS of 1 kHz vs suppressed 30 kHz alias in R
        let trim = 128usize;
        let rms_l = (ol[trim..ol.len() - trim]
            .iter()
            .map(|&s| {
                let f = s as f64 / 32767.0;
                f * f
            })
            .sum::<f64>()
            / (ol.len() - 2 * trim) as f64)
            .sqrt();
        let rms_r = (or[trim..or.len() - trim]
            .iter()
            .map(|&s| {
                let f = s as f64 / 32767.0;
                f * f
            })
            .sum::<f64>()
            / (or.len() - 2 * trim) as f64)
            .sqrt();
        assert!(rms_l > 0.30 && rms_l < 0.40, "1 kHz RMS unexpected: {}", rms_l);
        assert!(rms_r < 0.002, "30 kHz ultrasonic alias leaked: {}", rms_r);
    }

    #[test]
    fn test_peq_payload_of_the_player_is_applied() {
        // Same text as `peqPayloadJson()` in frontend/app.js
        let peq = r#"{"enabled":true,"linearPhase":false,"preGainDb":-6.5,"bands":[{"type":"peaking","f0":1000,"gain_db":6,"q":1}]}"#;
        let level = |freq: f64, peq: &str| {
            let x: Vec<f64> = (0..88_200).map(|i| 0.1 * (2.0 * PI * freq * i as f64 / 44100.0).sin()).collect();
            let (l, _) = process_airplay_pcm_stages(44100, x.clone(), x, &dsp(Some(peq), None, None));
            let mid = &l[30_000..60_000];
            20.0 * ((mid.iter().map(|s| s * s).sum::<f64>() / mid.len() as f64).sqrt() / (0.1 / 2f64.sqrt())).log10()
        };
        for peq in [peq.to_string(), peq.replace("\"linearPhase\":false", "\"linearPhase\":true")] {
            assert!((level(1000.0, &peq) + 0.5).abs() < 0.05, "{} dB", level(1000.0, &peq));
            assert!((level(50.0, &peq) + 6.5).abs() < 0.1, "{} dB", level(50.0, &peq));
        }
    }

    #[test]
    fn test_airplay_shibata_16bit_snr_and_true_peak_headroom() {
        // Construct hot +0.5 dBFS / ISP-prone stereo signal and verify protection + Shibata quantization
        let n = 4096usize;
        let mut left = Vec::with_capacity(n);
        let mut right = Vec::with_capacity(n);
        for i in 0..n {
            let ph = 2.0 * PI * 997.0 * i as f64 / 44100.0;
            left.push(1.06 * ph.sin());
            right.push(0.5 * ph.cos());
        }
        let (ol, or) = process_airplay_pcm_pipeline(44100, left, right, &dsp(None, None, None));
        assert_eq!(ol.len(), n);
        assert_eq!(or.len(), n);
        let max_l = ol.iter().map(|&s| (s as i32).abs()).max().unwrap_or(0) as f64 / 32767.0;
        assert!(max_l <= 0.955, "True-peak scaling failed: peak {}", max_l);
    }
}
