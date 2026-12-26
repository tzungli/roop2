//! Measures the room with a microphone. The test signals go to the output device as files that
//! nothing processes, so the settings of the player need no change. Errors are codes, for which
//! the window holds the wording.

use super::file_dialog::file_dialog;
use super::room_correction::{blocking, check_stamp, write_file};
use roo_dlna::DlnaManager;
use roo_dsp::room_correction::{Problem, Side};
use roo_dsp::room_measure::{
    heard_start, impulses_wav, level_signal, read_level, read_sweep, side_at, signal_wav, sweep_signal, LevelReading,
    FAIR_SNR, FIRST_MARKER, GOOD_SNR, LAST_NEEDED, LEVEL_SECS, LEVEL_STEPS, MEASURE_RATE, SWEEP_SECS,
};
use roo_output::{
    list_capture_devices, microphone_kind, ExclusiveController, ExclusiveStartOptions, MicRecorder, MicRecording,
    SharedOutputController,
};
use roo_slimproto::{PlayOutcome, SlimManager};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};

/// The noise of the room is recorded this long before the level test plays.
const QUIET_SECS: f64 = 1.6;
/// Network players start late, and some fill a large buffer first.
const LATEST_START: f64 = 15.0;
/// More than enough: a louder test would only disturb.
const CLEAR_SNR: f64 = GOOD_SNR + 3.0;

#[derive(Default)]
pub struct RoomMeasure {
    cancel: Mutex<Option<Arc<AtomicBool>>>,
    /// The player that measures. Its events must not reach the music queue.
    device: Mutex<Option<String>>,
}

impl RoomMeasure {
    pub fn uses(&self, device_id: &str) -> bool {
        self.device.lock().unwrap().as_deref() == Some(device_id)
    }

    fn begin(&self, output: &MeasureOutput) -> Result<Arc<AtomicBool>, String> {
        let mut running = self.cancel.lock().unwrap();
        if running.is_some() {
            return Err("busy".to_string());
        }
        *self.device.lock().unwrap() = Some(output.device_id.clone());
        Ok(running.insert(Arc::default()).clone())
    }

    fn end(&self) {
        *self.cancel.lock().unwrap() = None;
        *self.device.lock().unwrap() = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputKind {
    /// DLNA or Squeezelite
    Network,
    /// WASAPI exclusive mode or ASIO
    Exclusive,
    /// The way of all other programs, through the Windows mixer
    Shared,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeasureOutput {
    pub kind: OutputKind,
    #[serde(default)]
    pub device_id: String,
    /// Volume that the player itself applies to music, 0 to 1
    pub volume: f64,
    pub rate: u32,
    pub bits: u16,
}

#[derive(Debug, Serialize)]
pub struct Microphone {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LevelResult {
    #[serde(flatten)]
    pub reading: LevelReading,
    /// good, fair or bad
    pub quality: &'static str,
    /// Windows may change the sound of this microphone.
    pub processed: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SweepResult {
    /// Stereo impulse response, `None` when the measurement has to be repeated
    pub path: Option<String>,
    pub problems: Vec<Problem>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    /// quiet, waiting, level, sweep or calculating
    phase: &'static str,
    progress: f64,
    /// Peak of the microphone in dB
    mic_db: f64,
    side: Option<Side>,
    #[serde(flatten)]
    reading: LevelReading,
}

fn quality(reading: &LevelReading) -> &'static str {
    match reading.snr {
        Some(snr) if snr >= GOOD_SNR => "good",
        Some(snr) if snr >= FAIR_SNR => "fair",
        _ => "bad",
    }
}

fn measurements_dir() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("rooPlayer").join("room-measurements")
}

#[tauri::command]
pub async fn room_measure_mics() -> Result<Vec<Microphone>, String> {
    blocking(|| {
        let mut mics: Vec<Microphone> = list_capture_devices()
            .into_iter()
            .filter(|d| !d.is_loopback)
            .map(|d| Microphone { kind: microphone_kind(&d.name), id: d.id, name: d.name })
            .collect();
        mics.sort_by_key(|m| ["measurement", "unknown", "poor", "virtual"].iter().position(|k| *k == m.kind));
        mics
    })
    .await
}

#[tauri::command]
pub fn room_measure_cancel(measure: State<'_, RoomMeasure>) {
    if let Some(cancel) = &*measure.cancel.lock().unwrap() {
        cancel.store(true, Ordering::Release);
    }
}

#[tauri::command]
pub async fn room_measure_level(app: AppHandle, mic_id: String, output: MeasureOutput) -> Result<LevelResult, String> {
    let job = Job::begin(&app, output)?;
    let result = job.level(mic_id).await;
    job.finish().await;
    result
}

/// `step` comes from the level test, `stamp` names the file.
#[tauri::command]
pub async fn room_measure_sweep(
    app: AppHandle,
    mic_id: String,
    output: MeasureOutput,
    step: usize,
    stamp: String,
) -> Result<SweepResult, String> {
    check_stamp(&stamp)?;
    let job = Job::begin(&app, output)?;
    let result = job.sweep(mic_id, step.min(LEVEL_STEPS - 1), stamp).await;
    job.finish().await;
    result
}

/// Copies a measurement to where the user wants it. `None` when cancelled.
#[tauri::command]
pub async fn room_measure_export(app: AppHandle, path: String) -> Result<Option<String>, String> {
    let source = own_measurement(&path, &measurements_dir()).ok_or("not a measurement")?;
    file_dialog(&app, move |dialog| {
        let name = source.file_name().unwrap_or_default().to_string_lossy().to_string();
        let Some(target) = dialog
            .set_title(crate::ui_language::pick("儲存脈衝響應 WAV", "Save the impulse response WAV"))
            .set_file_name(name)
            .add_filter("WAV", &["wav"])
            .save_file()
        else {
            return Ok(None);
        };
        let bytes = std::fs::read(&source).map_err(|e| e.to_string())?;
        write_file(&target, &bytes)?;
        Ok(Some(target.to_string_lossy().to_string()))
    })
    .await?
}

fn own_measurement(path: &str, dir: &Path) -> Option<PathBuf> {
    let path = Path::new(path).canonicalize().ok()?;
    path.starts_with(dir.canonicalize().ok()?).then_some(path)
}

struct Job {
    app: AppHandle,
    output: MeasureOutput,
    cancel: Arc<AtomicBool>,
    /// The test signal, for as long as the job runs
    file: PathBuf,
    token: String,
    shared: SharedOutputController,
    /// Set when a local device cannot play
    failed: Arc<AtomicBool>,
}

impl Job {
    fn begin(app: &AppHandle, output: MeasureOutput) -> Result<Self, String> {
        if output.device_id.starts_with("airplay:") {
            return Err("airplay".to_string());
        }
        let cancel = app.state::<RoomMeasure>().begin(&output)?;
        let id = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
        let token = format!("measure{id:x}");
        Ok(Self {
            app: app.clone(),
            output,
            cancel,
            file: std::env::temp_dir().join(format!("rooplayer-{token}.wav")),
            token,
            shared: SharedOutputController::new(),
            failed: Arc::default(),
        })
    }

    /// Silence, whatever happened before.
    async fn finish(&self) {
        let id = &self.output.device_id;
        match self.output.kind {
            OutputKind::Shared => self.shared.stop(),
            OutputKind::Exclusive => self.app.state::<ExclusiveController>().stop(),
            OutputKind::Network if SlimManager::is_slim_id(id) => {
                let _ = self.app.state::<SlimManager>().stop(id);
            }
            OutputKind::Network => {
                let dlna = self.app.state::<DlnaManager>();
                let _ = dlna.stop(id).await;
                dlna.take_device_token(id);
            }
        }
        roo_streamer::cancel_progressive_stream(&self.token);
        // Players report the end a little later.
        tokio::time::sleep(Duration::from_millis(400)).await;
        let _ = std::fs::remove_file(&self.file);
        self.app.state::<RoomMeasure>().end();
    }

    fn report(&self, status: Status) {
        let _ = self.app.emit("room-measure:status", status);
    }

    async fn play(&self, signal: impl FnOnce(u32) -> [Vec<f64>; 2] + Send + 'static) -> Result<(), String> {
        let MeasureOutput { kind, volume, rate, bits, .. } = self.output.clone();
        // Music on this device is just as much quieter.
        let volume = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 0.0 };
        let (rate, bits) = if kind == OutputKind::Exclusive { (rate, bits) } else { (MEASURE_RATE, 24) };
        if !(44_100..=384_000).contains(&rate) || ![24, 32].contains(&bits) {
            return Err("outputFailed".to_string());
        }
        let file = self.file.clone();
        blocking(move || {
            let mut channels = signal(rate);
            channels.iter_mut().flatten().for_each(|v| *v *= volume);
            std::fs::write(file, signal_wav(&channels, rate, bits)).map_err(|e| e.to_string())
        })
        .await??;
        if self.cancel.load(Ordering::Acquire) {
            return Err("cancelled".to_string());
        }
        let failed = |e: String| {
            tracing::warn!("[room measurement] {:?} {}: {e}", kind, self.output.device_id);
            "outputFailed".to_string()
        };
        if kind == OutputKind::Network {
            self.play_network().await.map_err(failed)
        } else {
            self.play_local(rate, bits).map_err(failed)
        }
    }

    fn offer(&self) -> Result<(), String> {
        roo_streamer::register_direct_file_stream(&self.token, &self.file, "audio/wav").map(|_| ()).map_err(|e| e.to_string())
    }

    fn play_local(&self, rate: u32, bits: u16) -> Result<(), String> {
        self.offer()?;
        let options = ExclusiveStartOptions {
            url: format!("http://127.0.0.1:39840/stream/{}/audio.wav", self.token),
            rate,
            start_byte: 0,
            device_id: if self.output.kind == OutputKind::Exclusive { self.output.device_id.clone() } else { String::new() },
            dsd_native: false,
            pcm_bits: Some(bits),
        };
        let failed = self.failed.clone();
        let on_event = move |event: serde_json::Value| {
            if event["ev"] == "fail" {
                tracing::warn!("[room measurement] {event}");
                failed.store(true, Ordering::Release);
            }
        };
        if self.output.kind == OutputKind::Exclusive {
            self.app.state::<ExclusiveController>().start(options, on_event)
        } else {
            self.shared.start_stream(options, on_event)
        }
    }

    async fn play_network(&self) -> Result<(), String> {
        let id = &self.output.device_id;
        if SlimManager::is_slim_id(id) {
            let slim = self.app.state::<SlimManager>();
            return match slim.play(id, untouched(&self.file)?).await {
                Ok(PlayOutcome::Playing { .. }) => Ok(()),
                Ok(PlayOutcome::Superseded) => Err("superseded".to_string()),
                Err(e) => Err(e.to_string()),
            };
        }
        let dlna = self.app.state::<DlnaManager>();
        let device = dlna.get_devices().into_iter().find(|d| d.id == *id).ok_or("no such device")?;
        let host = if device.ip.is_empty() { &device.location } else { &device.ip };
        let url =
            format!("http://{}:39840/stream/{}/audio.wav", super::dlna::resolve_local_ip_for_target(host), self.token);
        self.offer()?;
        for old in [dlna.replace_device_token(id, self.token.clone()), dlna.take_device_next_token(id)].into_iter().flatten() {
            roo_streamer::cancel_progressive_stream(&old);
        }
        dlna.play(
            None,
            id,
            &url,
            "Room measurement",
            "rooPlayer",
            "",
            None,
            None,
            Some(MEASURE_RATE),
            Some(24),
            Some(SWEEP_SECS),
            0.0,
            |_, _, _| {},
            || {},
            || {},
        )
        .await
        .map_err(|e| e.to_string())
    }

    /// Starts the microphone and waits for `secs` of the quiet room.
    async fn listen(&self, mic_id: String, secs: f64) -> Result<MicRecorder, String> {
        let mic = blocking(move || MicRecorder::start(&mic_id)).await??;
        let begun = Instant::now();
        while mic.with(MicRecording::secs) < secs {
            self.pause(&mic).await?;
            self.report(Status {
                phase: "quiet",
                progress: (mic.with(MicRecording::secs) / secs).min(1.0),
                mic_db: peak_db(&mic),
                ..Default::default()
            });
            if begun.elapsed().as_secs_f64() > secs + 5.0 {
                return Err("micSilent".to_string());
            }
        }
        // Even a quiet room leaves noise in a working microphone.
        if mic.with(|r| r.peak(secs)) == 0.0 {
            return Err("micSilent".to_string());
        }
        Ok(mic)
    }

    async fn pause(&self, mic: &MicRecorder) -> Result<(), String> {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if self.cancel.load(Ordering::Acquire) {
            return Err("cancelled".to_string());
        }
        if self.failed.load(Ordering::Acquire) {
            return Err("outputFailed".to_string());
        }
        mic.with(|r| r.error).map_or(Ok(()), |code| Err(code.to_string()))
    }

    async fn level(&self, mic_id: String) -> Result<LevelResult, String> {
        let mic = self.listen(mic_id, QUIET_SECS).await?;
        let processed = mic.with(|r| r.processed);
        self.play(level_signal).await?;
        let begun = Instant::now();
        let mut reading = LevelReading::default();
        loop {
            self.pause(&mic).await?;
            let recording = mic.snapshot();
            let now = blocking(move || read_level(&recording.channels, recording.rate, QUIET_SECS - 0.1)).await?;
            // What was heard once stays heard.
            reading = LevelReading {
                heard_left: reading.heard_left || now.heard_left,
                heard_right: reading.heard_right || now.heard_right,
                ..now
            };
            let step = reading.step;
            self.report(Status {
                phase: if reading.heard_left || reading.heard_right { "level" } else { "waiting" },
                progress: step.map_or(0.0, |s| (s + 1) as f64 / LEVEL_STEPS as f64),
                mic_db: peak_db(&mic),
                side: None,
                reading,
            });
            let clear = reading.snr.is_some_and(|snr| snr >= CLEAR_SNR);
            let patience = LEVEL_SECS + if reading.heard_left || reading.heard_right { 6.0 } else { 3.0 };
            if clear || reading.loud || step == Some(LEVEL_STEPS - 1) || begun.elapsed().as_secs_f64() > patience {
                return Ok(LevelResult { quality: quality(&reading), reading, processed });
            }
        }
    }

    async fn sweep(&self, mic_id: String, step: usize, stamp: String) -> Result<SweepResult, String> {
        let mic = self.listen(mic_id, 0.5).await?;
        self.play(move |rate| sweep_signal(rate, step)).await?;
        let begun = Instant::now();
        let mut looked = Instant::now();
        // Position in the recording at which the measurement began
        let mut start = None;
        loop {
            self.pause(&mic).await?;
            let recorded = mic.with(MicRecording::secs);
            if start.is_none() && looked.elapsed() > Duration::from_millis(500) {
                looked = Instant::now();
                let recording = mic.snapshot();
                start = blocking(move || heard_start(&recording.channels, recording.rate)).await?.map(|at| at - FIRST_MARKER);
                if start.is_none() && begun.elapsed().as_secs_f64() > LATEST_START {
                    let problem = Problem { code: "noSignal", fatal: true, index: None, value: None };
                    return Ok(SweepResult { path: None, problems: vec![problem] });
                }
            }
            let at = start.map(|s| recorded - s);
            self.report(Status {
                phase: if start.is_some() { "sweep" } else { "waiting" },
                progress: at.map_or(0.0, |t| (t / LAST_NEEDED).clamp(0.0, 1.0)),
                mic_db: peak_db(&mic),
                side: at.and_then(side_at),
                ..Default::default()
            });
            if at.is_some_and(|t| t > LAST_NEEDED) {
                break;
            }
        }
        let recording = mic.snapshot();
        drop(mic);
        self.report(Status { phase: "calculating", progress: 1.0, ..Default::default() });
        blocking(move || {
            let result = read_sweep(&recording.channels, recording.rate, recording.gaps);
            tracing::info!("[room measurement] clocks differ by {:.1} ppm, {:?}", result.drift_ppm, result.problems);
            let path = match result.impulses {
                Some(impulses) => Some(save(&impulses, &stamp, &measurements_dir())?),
                None => None,
            };
            Ok(SweepResult { path, problems: result.problems })
        })
        .await?
    }
}

fn save(impulses: &[Vec<f64>; 2], stamp: &str, dir: &Path) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("measurement-{stamp}.wav"));
    write_file(&path, &impulses_wav(impulses))?;
    Ok(path.to_string_lossy().to_string())
}

fn peak_db(mic: &MicRecorder) -> f64 {
    20.0 * mic.with(|r| r.peak(0.3)).max(1e-6).log10()
}

/// Options that send the file as it is.
fn untouched(file: &Path) -> Result<roo_streamer::DspStreamOptions, String> {
    serde_json::from_value(serde_json::json!({
        "file_path": file.to_string_lossy(),
        "target_rate": MEASURE_RATE,
        "bits": 24,
        "dither": "none",
    }))
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("roo_room_measure_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The way to a Squeezelite player leaves every sample of the test signal alone.
    #[test]
    fn test_signal_reaches_the_player_unchanged() {
        let dir = temp_dir("stream");
        let file = dir.join("signal.wav");
        let mut channels = level_signal(MEASURE_RATE);
        channels.iter_mut().for_each(|c| c.truncate(4 * MEASURE_RATE as usize));
        let wav = signal_wav(&channels, MEASURE_RATE, 24);
        std::fs::write(&file, &wav).unwrap();
        let session = roo_streamer::start_progressive_stream(&untouched(&file).unwrap(), "room-measure-test").unwrap();
        let begun = Instant::now();
        while !session.is_completed.load(Ordering::Acquire) {
            assert!(begun.elapsed().as_secs() < 30);
            std::thread::sleep(Duration::from_millis(20));
        }
        let sent = std::fs::read(&session.temp_file_path).unwrap();
        roo_streamer::cancel_progressive_stream("room-measure-test");
        // Silence comes first, for devices that miss the beginning.
        let silence = (roo_streamer::stream_lead_in_sec(&untouched(&file).unwrap()) * MEASURE_RATE as f64) as usize * 6;
        let (before, signal) = sent[44..].split_at(silence);
        assert!(before.iter().all(|b| *b == 0));
        assert!(signal == &wav[44..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_own_measurements_are_exported() {
        let dir = temp_dir("export");
        let own = save(&[vec![0.5, 0.0], vec![0.25, 0.0]], "20261223-203000", &dir).unwrap();
        let (fs, ir) = roo_decoder::read_wav_pcm_multichannel(&own, 0.0, 30.0).unwrap();
        assert_eq!((fs, ir), (MEASURE_RATE, vec![vec![0.5, 0.0], vec![0.25, 0.0]]));
        assert!(own_measurement(&own, &dir).is_some());
        let other = temp_dir("other").join("a.wav");
        std::fs::write(&other, b"x").unwrap();
        assert!(own_measurement(&other.to_string_lossy(), &dir).is_none());
        assert!(own_measurement(&dir.join("..").join("a.wav").to_string_lossy(), &dir).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(other.parent().unwrap()).unwrap();
    }

    #[test]
    fn one_measurement_at_a_time() {
        let output: MeasureOutput =
            serde_json::from_str(r#"{"kind":"network","deviceId":"slim:1","volume":1,"rate":48000,"bits":24}"#).unwrap();
        let m = RoomMeasure::default();
        assert!(!m.uses("slim:1"));
        m.begin(&output).unwrap();
        assert!(m.uses("slim:1") && !m.uses("slim:2"));
        assert_eq!(m.begin(&output).unwrap_err(), "busy");
        m.end();
        assert!(!m.uses("slim:1") && m.begin(&output).is_ok());
    }

    #[test]
    fn colours_of_the_light() {
        let of = |snr| quality(&LevelReading { snr, ..Default::default() });
        assert_eq!([Some(30.0), Some(20.0), Some(5.0), None].map(of), ["good", "fair", "bad", "bad"]);
    }
}
