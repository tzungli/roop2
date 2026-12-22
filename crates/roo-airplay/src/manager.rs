//! Multi-Zone AirPlay device manager.
//! Decodes any audio format (FLAC/WAV/ALAC/MP3/DSF), applies PEQ & Convolution (IR),
//! resamples to AirPlay's native 44.1 kHz / 16-bit lossless ALAC with TPDF dither,
//! and manages independent per-device RAOP streaming sessions.

use crate::alac::RAOP_SAMPLE_RATE;
use crate::mdns::{discover_airplay_devices, AirPlayDevice};
use crate::raop::{start_raop_live_stream, start_raop_stream, RaopControlHandle, RaopQueuedTrack};
use anyhow::{bail, Result};
use roo_decoder::{read_pcm_samples, read_wav_pcm_multichannel, LongTail, MAX_IN_RAM_SECS};
use roo_dsp::{
    build_hq_poly_sinc_gauss_long_filter, estimate_stereo_true_peak_8x, fir_upsample_range_stereo,
    ir_response_peak, resample_ir_to_rate, ConvolutionEngine, DitherType, PeqBand, PeqChain,
    StereoPcmDitherer, TrueStereoConvolutionEngine,
};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};

#[derive(Debug, Deserialize)]
struct PeqConfig {
    #[serde(default)]
    enabled: bool,
    #[serde(rename = "preGainDb", default)]
    pre_gain_db: f64,
    #[serde(default)]
    bands: Vec<PeqBand>,
}

#[derive(Debug, Deserialize)]
struct ConvConfig {
    #[serde(default)]
    enabled: bool,
    #[serde(rename = "irPath", alias = "ir_path", default)]
    ir_path: Option<String>,
}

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
        file_path: &str,
        start_sec: f64,
        title: &str,
        artist: &str,
        album: &str,
        artwork: Option<(String, Vec<u8>)>,
        peq_json: Option<&str>,
        conv_json: Option<&str>,
        gain_db: Option<f64>,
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
        // 1b..5: 64-bit Gain -> PEQ -> 2ch/4ch Convolution -> Flagship Resampler -> 8x True-Peak -> Shibata 16-bit
        let (left_i16, right_i16) = render_track_for_airplay(file_path, peq_json, conv_json, gain_db)?;
        if left_i16.is_empty() {
            bail!("No audio samples decoded from {}", file_path);
        }

        let init_vol = self.volumes.read().unwrap().get(device_id).copied().unwrap_or(100);
        let handle = start_raop_stream(
            dev.ip,
            dev.port,
            Arc::new(left_i16),
            Arc::new(right_i16),
            start_sec,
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

        Ok(())
    }

    /// Prepare a next track and attach it to an active RAOP session for true gapless transition.
    #[allow(clippy::too_many_arguments)]
    pub fn queue_next(
        &self,
        device_id: &str,
        file_path: &str,
        title: &str,
        artist: &str,
        album: &str,
        artwork: Option<(String, Vec<u8>)>,
        peq_json: Option<&str>,
        conv_json: Option<&str>,
        gain_db: Option<f64>,
        on_started: Option<Arc<dyn Fn(f64) + Send + Sync>>,
    ) -> Result<bool> {
        let Some(handle) = self.sessions.read().unwrap().get(device_id).cloned() else {
            return Ok(false);
        };
        if handle.is_stopped.load(Ordering::Acquire) {
            return Ok(false);
        }
        let (left_i16, right_i16) = render_track_for_airplay(file_path, peq_json, conv_json, gain_db)?;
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
            dev.ip,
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

        Ok(())
    }
}

/// Decode and render a whole track. Tracks longer than `MAX_IN_RAM_SECS` continue in windows, so the
/// 64-bit working buffers stay bounded.
fn render_track_for_airplay(
    file_path: &str,
    peq_json: Option<&str>,
    conv_json: Option<&str>,
    gain_db: Option<f64>,
) -> Result<(Vec<i16>, Vec<i16>)> {
    let (src_rate, left, right) = read_pcm_samples(file_path, 0.0, MAX_IN_RAM_SECS)?;
    let Some(tail) = LongTail::detect(file_path, 0.0, src_rate, &left, &right) else {
        return Ok(process_airplay_pcm_pipeline(src_rate, left, right, peq_json, conv_json, gain_db));
    };

    const WINDOW_SECS: usize = 60;
    // Surrounding audio for filter settling: IRs may be up to 30 s long.
    const PRE_SECS: usize = 45;
    const POST_SECS: usize = 32;
    let out_frames = |src: usize| (src as u64 * RAOP_SAMPLE_RATE as u64 / src_rate as u64) as usize;

    let mut dither = StereoPcmDitherer::with_sample_rate(RAOP_SAMPLE_RATE as f64);
    let (mut l, mut r) = process_airplay_pcm_stages(src_rate, left, right, peq_json, conv_json, gain_db);
    let mut gain = airplay_true_peak_gain(&l, &r);
    l.truncate(out_frames(tail.join_frame));
    r.truncate(out_frames(tail.join_frame));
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
                peq_json,
                conv_json,
                gain_db,
            );
            let from = out_frames(pre).min(l.len());
            let to = out_frames(pre + n).min(l.len());
            let mut l = l[from..to].to_vec();
            let mut r = r[from..to].to_vec();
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
/// 1. 64-bit ReplayGain / Preamp
/// 2. Cramp-free PEQ
/// 3. 2-channel or 4-channel True-Stereo IR Convolution
/// 4. Flagship `poly-sinc-gauss-long` (-140 dB stopband, AVX2+FMA) resampler to 44.1 kHz
/// 5. 8x True-Peak ISP headroom protection (-0.5 dBTP)
/// 6. 9th-order Shibata psychoacoustic noise-shaping 16-bit quantization
pub(crate) fn process_airplay_pcm_pipeline(
    src_rate: u32,
    left: Vec<f64>,
    right: Vec<f64>,
    peq_json: Option<&str>,
    conv_json: Option<&str>,
    gain_db: Option<f64>,
) -> (Vec<i16>, Vec<i16>) {
    let (mut left, mut right) =
        process_airplay_pcm_stages(src_rate, left, right, peq_json, conv_json, gain_db);

    // 5. 8x True-Peak ISP headroom protection (-0.5 dBTP = 0.94406)
    let scale = airplay_true_peak_gain(&left, &right);
    if scale < 1.0 {
        for s in left.iter_mut().chain(right.iter_mut()) {
            *s *= scale;
        }
    }

    // 6. 9th-order Shibata psychoacoustic noise-shaping 16-bit quantization (AVX2+FMA batch)
    let mut dither = StereoPcmDitherer::with_sample_rate(RAOP_SAMPLE_RATE as f64);
    quantize_airplay_16bit(&mut dither, &left, &right)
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

/// Stages 1-4 of the AirPlay pipeline: everything ahead of true-peak protection and quantization.
fn process_airplay_pcm_stages(
    src_rate: u32,
    mut left: Vec<f64>,
    mut right: Vec<f64>,
    peq_json: Option<&str>,
    conv_json: Option<&str>,
    gain_db: Option<f64>,
) -> (Vec<f64>, Vec<f64>) {
    // 1. ReplayGain / Preamp
    if let Some(db) = gain_db {
        if db.is_finite() && db.abs() >= 1e-4 {
            let lin = 10.0f64.powf(db.clamp(-60.0, 60.0) / 20.0);
            for s in left.iter_mut() {
                *s *= lin;
            }
            for s in right.iter_mut() {
                *s *= lin;
            }
        }
    }

    // 2. PEQ
    if let Some(peq_str) = peq_json {
        if !peq_str.trim().is_empty() && peq_str.trim() != "null" {
            if let Ok(peq_conf) = serde_json::from_str::<PeqConfig>(peq_str) {
                if peq_conf.enabled && !peq_conf.bands.is_empty() {
                    let chain = PeqChain::new(src_rate as f64, peq_conf.pre_gain_db, &peq_conf.bands);
                    chain.apply_in_place(&mut left, &mut right);
                }
            }
        }
    }

    // 3. 4-ch True-Stereo or 2-ch Stereo IR Convolution
    if let Some(conv_str) = conv_json {
        if !conv_str.trim().is_empty() && conv_str.trim() != "null" {
            if let Ok(conv_conf) = serde_json::from_str::<ConvConfig>(conv_str) {
                if conv_conf.enabled {
                    if let Some(ir_path) = conv_conf.ir_path.filter(|p| !p.trim().is_empty()) {
                        if let Ok((ir_sr, mut chs)) = read_wav_pcm_multichannel(&ir_path, 0.0, 30.0) {
                            if ir_sr != src_rate {
                                for ch in chs.iter_mut() {
                                    if !ch.is_empty() {
                                        *ch = resample_ir_to_rate(ch, ir_sr as f64, src_rate as f64);
                                    }
                                }
                            }
                            if chs.len() >= 4
                                && !chs[0].is_empty()
                                && !chs[1].is_empty()
                                && !chs[2].is_empty()
                                && !chs[3].is_empty()
                            {
                                let peak = chs[0..4]
                                    .iter()
                                    .map(|c| ir_response_peak(c))
                                    .fold(0.0f64, f64::max);
                                if peak > 1.0 {
                                    let s = 1.0 / peak;
                                    for ch in chs[0..4].iter_mut() {
                                        for x in ch.iter_mut() {
                                            *x *= s;
                                        }
                                    }
                                }
                                if let Some(mut eng) = TrueStereoConvolutionEngine::new(
                                    src_rate as f64,
                                    &chs[0],
                                    &chs[1],
                                    &chs[2],
                                    &chs[3],
                                ) {
                                    let (ol, or) = eng.apply_stereo_aligned(&left, &right);
                                    left = ol;
                                    right = or;
                                }
                            } else if chs.len() >= 2 && !chs[0].is_empty() && !chs[1].is_empty() {
                                let peak = ir_response_peak(&chs[0]).max(ir_response_peak(&chs[1]));
                                if peak > 1.0 {
                                    let s = 1.0 / peak;
                                    for ch in chs[0..2].iter_mut() {
                                        for x in ch.iter_mut() {
                                            *x *= s;
                                        }
                                    }
                                }
                                if let Some(mut eng) =
                                    ConvolutionEngine::new(src_rate as f64, &chs[0], &chs[1])
                                {
                                    let (ol, or) = eng.apply_stereo_aligned(&left, &right);
                                    left = ol;
                                    right = or;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 4. Flagship poly-sinc-gauss-long (-140 dB stopband, AVX2+FMA) resampler to 44.1 kHz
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

        let (ol, or) = process_airplay_pcm_pipeline(src_rate, left, right, None, None, None);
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
        let (ol, or) = process_airplay_pcm_pipeline(44100, left, right, None, None, None);
        assert_eq!(ol.len(), n);
        assert_eq!(or.len(), n);
        let max_l = ol.iter().map(|&s| (s as i32).abs()).max().unwrap_or(0) as f64 / 32767.0;
        assert!(max_l <= 0.955, "True-peak scaling failed: peak {}", max_l);
    }
}
