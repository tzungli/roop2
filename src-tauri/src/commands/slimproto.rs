//! Squeezelite players. They share the `dlna_*` commands of the other network outputs; only what
//! differs is here.

use roo_slimproto::protocol::{AudioFormat, PcmFormat};
use roo_slimproto::{PlayOutcome, PlayerEvent, QueueOutcome, Request, SlimDevice, SlimEvent, SlimManager, SlimStatus, SongInfo};
use roo_streamer::{OnlineAudio, OnlineSource, StreamChange};
use serde_json::{json, Value};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};

const LIVE_SOURCES: [&str; 3] = ["/radio-rx/live", "/capture-rx/live", "/airplay-receiver/live"];

pub fn new_manager() -> SlimManager {
    SlimManager::new(dirs::data_local_dir().map(|d| d.join("rooPlayer").join("squeezelite_players.json")))
}

pub fn forward_events(app: AppHandle) {
    let handle = app.clone();
    app.state::<SlimManager>().on_event(move |event| match event {
        SlimEvent::Player { device_id, .. } if handle.state::<super::room_measure::RoomMeasure>().uses(&device_id) => {}
        SlimEvent::Control { device_id, action } => {
            let _ = handle.emit("slim:control", json!({ "deviceId": device_id, "action": action }));
        }
        SlimEvent::Link { device_id, quality } => {
            let _ = handle.emit("slim:link", json!({ "deviceId": device_id, "quality": quality }));
        }
        SlimEvent::DevicesChanged => {
            let _ = handle.emit("slim:status", handle.state::<SlimManager>().status());
            super::dlna::emit_merged_devices(&handle, &handle.state(), &handle.state());
        }
        SlimEvent::Player { event: PlayerEvent::LiveBuffered { stream, ms }, .. } => {
            roo_output::publish_player_buffered_ms(stream, ms);
        }
        // Separate names keep podcasts away from what advances the music queue
        SlimEvent::Player { device_id, event, episode: Some(url) } => {
            let _ = match event {
                PlayerEvent::Progress { position, duration, state } => handle.emit("dlna:liveProgress", json!({
                    "deviceId": device_id,
                    "streamUrl": url,
                    "currentSec": position,
                    "durationSec": duration,
                    "state": state
                })),
                PlayerEvent::Ended | PlayerEvent::Advanced => {
                    handle.emit("dlna:liveEnded", json!({ "deviceId": device_id, "streamUrl": url, "complete": true }))
                }
                PlayerEvent::Failed(error) => {
                    tracing::warn!("[SlimProto] {device_id}: {error}");
                    handle.emit("slim:playbackFailed", json!({ "deviceId": device_id, "streamUrl": url, "error": error }))
                }
                PlayerEvent::LiveBuffered { .. } => Ok(()),
            };
        }
        SlimEvent::Player { device_id, event, episode: None } => {
            let _ = match event {
                PlayerEvent::Progress { position, duration, state } => handle.emit("dlna:progress", json!({
                    "deviceId": device_id,
                    "currentSec": position,
                    "positionSec": position,
                    "durationSec": duration,
                    "maxSec": position,
                    "relTime": format!("{position:.1}"),
                    "trackDuration": format!("{duration:.1}"),
                    "state": state
                })),
                PlayerEvent::Ended => handle.emit("dlna:trackEnded", json!({ "deviceId": device_id })),
                PlayerEvent::Advanced => handle.emit("dlna:gaplessAdvanced", json!({ "deviceId": device_id })),
                PlayerEvent::Failed(error) => {
                    tracing::warn!("[SlimProto] {device_id}: {error}");
                    handle.emit("slim:playbackFailed", json!({ "deviceId": device_id, "error": error }))
                }
                PlayerEvent::LiveBuffered { .. } => Ok(()),
            };
        }
    });
}

/// rooNAA receivers appear as players of the SlimProto server, also while Squeezelite is switched off.
pub fn start_bridge(app: AppHandle) {
    tokio::spawn(async move {
        let started = match app.state::<SlimManager>().start_internal().await {
            Ok(port) => roo_bridge::Bridge::start(port).map_err(anyhow::Error::from),
            Err(e) => Err(e),
        };
        match started {
            Ok(bridge) => {
                app.manage(bridge);
            }
            Err(e) => tracing::error!("[RooBridge] {e:#}"),
        }
    });
}

pub fn unified_json(dev: &SlimDevice) -> Value {
    json!({
        "id": dev.id,
        "name": dev.name,
        "model": dev.model,
        "ip": dev.ip,
        "port": roo_slimproto::CONTROL_PORT,
        "protocol": "slimproto",
        "deviceCategory": "streamer",
        "isLocal": false,
        "maxSampleRate": dev.max_sample_rate,
        "takesDsd": dev.takes_dsd,
        "maxDsdRate": dev.max_dsd_rate,
        "bridge": dev.bridge,
    })
}

/// The DSP options of the other network outputs, and the PCM rate they ask for. Where DSD was chosen
/// but cannot be sent, the player gets the PCM rate that a local device without DSD would get.
fn request(path: &str, track: &Value, dsp: &Option<Value>, start_sec: f64) -> (Request, Option<u32>) {
    let mut dsp = dsp.clone();
    if let Some(d) = dsp.as_mut().and_then(|d| d.as_object_mut()) {
        // Whether DSD travels as DoP is set at the player
        d.insert("dop".to_string(), json!(false));
    }
    let plan = super::dlna::resolve_dlna_dsp_plan(path, track, &dsp, start_sec);
    let mut opts = plan.opts;
    if opts.target_rate >= 2_822_400 {
        opts.target_rate = match plan.track_sample_rate {
            r @ 0..=48_000 => r * 4,
            r @ 48_001..=96_000 => r * 2,
            r => r,
        };
    }
    (Request { opts, direct_dsd: plan.is_direct_dsd, episode: None, info: Some(Arc::new(song_info(track, path))) }, plan.pcm_hz.filter(|_| !plan.is_dsd))
}

/// Chinese texts are shown in Traditional Chinese, as in the player itself.
fn shown_texts(title: &str, artist: &str, album: &str) -> SongInfo {
    let script = roo_library::han_traditional::Script::of([title, artist, album]);
    SongInfo { title: script.text(title), artist: script.name(artist), album: script.text(album), speed: 1.0, ..Default::default() }
}

fn source_format(track: &Value, path: &str) -> String {
    let number = |keys: &[&str]| keys.iter().find_map(|k| track[*k].as_f64()).unwrap_or(0.0);
    let kind = path.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_uppercase());
    let rate = number(&["sampleRate"]);
    if kind == "DSF" || kind == "DFF" {
        let base = if rate as u64 % 44_100 == 0 { 44_100.0 } else { 48_000.0 };
        return if rate >= 2_822_400.0 { format!("{kind} DSD{}", rate / base) } else { kind };
    }
    let bits = number(&["bitDepth", "bitsPerSample"]);
    match (rate > 0.0, bits > 0.0) {
        (true, true) => format!("{kind} {} kHz / {bits} bit", rate / 1000.0),
        (true, false) => format!("{kind} {} kHz", rate / 1000.0),
        _ => kind,
    }
}

/// What a rooNAA receiver shows for a file.
fn song_info(track: &Value, path: &str) -> SongInfo {
    let text = |key: &str| track[key].as_str().unwrap_or("");
    let cover = [text("cover"), text("coverPath")].into_iter().find(|c| !c.is_empty()).map(str::to_string);
    let mut info = shown_texts(text("title"), text("artist"), text("album"));
    info.format = source_format(track, path);
    info.duration_ms = track["duration"].as_f64().filter(|d| *d > 0.0).map(|d| (d * 1000.0) as u64);
    info.cover = roo_streamer::register_screen_cover(cover, Some(path.to_string()));
    info
}

/// What a live source or a podcast plays. The window sends it whenever that changes.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
pub struct LiveSong {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub format: String,
    pub cover: Option<String>,
    pub duration_sec: f64,
    pub position_sec: f64,
    pub speed: f64,
}

impl LiveSong {
    fn info(self) -> SongInfo {
        let mut info = shown_texts(&self.title, &self.artist, &self.album);
        let ms = |s: f64| if s.is_finite() && s > 0.0 { (s * 1000.0) as u64 } else { 0 };
        info.format = self.format;
        info.position_ms = ms(self.position_sec) as i64;
        info.duration_ms = Some(ms(self.duration_sec)).filter(|d| *d > 0);
        info.speed = if self.speed > 0.0 { self.speed } else { 1.0 };
        info.cover = self.cover.and_then(|c| roo_streamer::register_screen_cover(Some(c), None));
        info
    }
}

#[tauri::command]
pub fn slim_show_song(slim: State<'_, SlimManager>, device_id: String, song: LiveSong) -> Result<(), String> {
    slim.show_song(&device_id, song.info()).map_err(|e| e.to_string())
}

/// What can be pressed on the page of a rooNAA receiver. Without a device nothing can.
#[tauri::command]
pub fn slim_set_controls(slim: State<'_, SlimManager>, device_id: Option<String>, actions: Vec<String>) {
    slim.set_controls(device_id.as_deref(), actions);
}

/// The length of the buffer in a rooNAA receiver, which keeps it.
#[tauri::command]
pub fn slim_set_buffer(slim: State<'_, SlimManager>, device_id: String, ms: Option<u32>, auto: Option<bool>) -> Result<(), String> {
    slim.set_buffer(&device_id, &json!({ "ms": ms, "auto": auto })).map_err(|e| e.to_string())
}

fn playable_file(track: &Value) -> Result<&str, String> {
    let path = track.get("filePath").or_else(|| track.get("path")).and_then(|v| v.as_str()).unwrap_or("");
    if path.is_empty() {
        return Err("曲目缺少檔案路徑 (Track has no filePath)".to_string());
    }
    if !std::path::Path::new(path).exists() {
        return Err(format!("找不到音訊檔案（若為網路磁碟請先掛載）：{path}"));
    }
    Ok(path)
}

pub async fn play_track(slim: &SlimManager, device_id: &str, track: &Value, start_sec: f64, dsp: &Option<Value>) -> Result<Value, String> {
    let path = playable_file(track)?;
    let (request, wanted) = request(path, track, dsp, start_sec);
    let wants_dsd = request.wants_dsd();
    Ok(match slim.play(device_id, request).await {
        Ok(PlayOutcome::Playing { rate, bits }) => {
            tracing::info!("[SlimProto] {device_id}: '{path}' from {start_sec:.1} s as {rate} Hz, {bits} bit");
            let mut res = json!({ "success": true, "ok": true, "protocol": "slimproto" });
            if bits == 1 {
                res["dsdHz"] = json!(rate);
            } else if wanted.map_or(true, |w| rate < w) {
                res["fallback"] = json!(true);
                res["fallbackRate"] = json!(rate);
                if wants_dsd && slim.volume(device_id) < 100 {
                    res["fallbackReason"] = json!("volume");
                }
            }
            res
        }
        Ok(PlayOutcome::Superseded) => json!({ "success": false, "ok": false, "cancelled": true }),
        Err(e) => {
            tracing::error!("[SlimProto] play failed on {device_id}: {e:#}");
            json!({ "success": false, "ok": false, "error": e.to_string(), "msg": e.to_string() })
        }
    })
}

pub async fn change_effects(slim: &SlimManager, device_id: &str, track: &Value, dsp: &Option<Value>) -> Result<StreamChange, String> {
    let (request, _) = request(playable_file(track)?, track, dsp, 0.0);
    slim.change_effects(device_id, request).await.map_err(|e| e.to_string())
}

pub async fn queue_next(slim: &SlimManager, device_id: &str, track: &Value, dsp: &Option<Value>) -> Result<Value, String> {
    let Ok(path) = playable_file(track) else {
        return Ok(json!({ "ok": false, "reason": "no filePath" }));
    };
    let (request, _) = request(path, track, dsp, 0.0);
    Ok(match slim.queue_next(device_id, request).await {
        Ok(QueueOutcome::Queued) => json!({ "ok": true }),
        Ok(QueueOutcome::TooLate) => json!({ "ok": false, "alreadyQueued": true }),
        Ok(QueueOutcome::Superseded) => json!({ "ok": false }),
        Err(e) => {
            tracing::warn!("[SlimProto] next track failed on {device_id}: {e:#}");
            json!({ "ok": false })
        }
    })
}

/// Only this program's own live sources can be played, as raw samples.
fn live_request(stream_url: &str, sample_rate: Option<u32>) -> Result<(String, AudioFormat), String> {
    let unsupported = || "Squeezelite 無法播放這個即時串流".to_string();
    let url = reqwest::Url::parse(stream_url).map_err(|e| e.to_string())?;
    let (source, kind) = url.path().rsplit_once('.').ok_or_else(unsupported)?;
    if url.port() != Some(39840) || !LIVE_SOURCES.contains(&source) || !["wav", "dsf"].contains(&kind) {
        return Err(unsupported());
    }
    let number = |key: &str| url.query_pairs().find(|(k, _)| k == key).and_then(|(_, v)| v.parse::<u64>().ok());
    let rate = number("rate").map(|r| r as u32);
    let (format, mut path) = if kind == "dsf" {
        let rate = rate.filter(|r| *r >= 2_822_400).ok_or_else(unsupported)?;
        (AudioFormat::Dsd { rate }, format!("{}?rate={rate}", url.path()))
    } else {
        let rate = rate.or(sample_rate).ok_or_else(unsupported)?;
        (AudioFormat::Pcm(PcmFormat { rate, bits: 24 }), format!("{}?rate={rate}&bits=24&raw=1", url.path()))
    };
    for key in ["sid", "preroll_ms", "song"] {
        if let Some(v) = number(key) {
            path.push_str(&format!("&{key}={v}"));
        }
    }
    Ok((path, format))
}

pub fn play_live(slim: &SlimManager, device_id: &str, stream_url: &str, sample_rate: Option<u32>, song: LiveSong) -> Result<Value, String> {
    let (path, format) = live_request(stream_url, sample_rate)?;
    let _ = slim.show_song(device_id, song.info());
    slim.play_live(device_id, &path, format).map_err(|e| e.to_string())?;
    Ok(json!({ "success": true, "ok": true, "protocol": "slimproto" }))
}

/// Plays an episode from any position, from its download if there is one.
#[tauri::command]
pub async fn slim_play_podcast(
    slim: State<'_, SlimManager>,
    device_id: String,
    stream_url: String,
    episode_key: String,
    start_sec: f64,
    speed: f64,
    voice_boost: bool,
) -> Result<Value, String> {
    let source = match super::podcast::downloaded_episode(&episode_key) {
        Some(path) => OnlineSource::File(path),
        None => OnlineSource::Url(stream_url.clone()),
    };
    let audio = OnlineAudio { source, speed: if speed.is_finite() { speed.clamp(0.5, 3.0) } else { 1.0 }, voice_boost };
    let request = Request::episode(&stream_url, audio, start_sec.max(0.0)).map_err(|e| e.to_string())?;
    match slim.play(&device_id, request).await {
        Ok(outcome) => Ok(json!({ "ok": true, "cancelled": outcome == PlayOutcome::Superseded })),
        Err(e) => {
            tracing::warn!("[SlimProto] podcast failed on {device_id}: {e:#}");
            Err(e.to_string())
        }
    }
}

pub fn volume_json(slim: &SlimManager, device_id: &str) -> Value {
    json!({
        "protocol": "slimproto",
        "supported": true,
        "verified": true,
        "syncable": true,
        "volume": slim.volume(device_id)
    })
}

#[tauri::command]
pub async fn slim_server_start(slim: State<'_, SlimManager>) -> Result<SlimStatus, String> {
    Ok(slim.start_server().await)
}

#[tauri::command]
pub async fn slim_server_stop(slim: State<'_, SlimManager>) -> Result<SlimStatus, String> {
    Ok(slim.stop_server().await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsd_settings_keep_a_pcm_rate_to_fall_back_to() {
        let options = |rate: u64, mode: &str, dop: bool| Some(json!({ "sampleRate": rate, "dsdMode": mode, "dop": dop, "gainDb": -4.0 }));
        let get = |path: &str, rate: u32, o: &Option<Value>| {
            let (r, _) = request(path, &json!({ "sampleRate": rate }), o, 0.0);
            assert_eq!(r.opts.dop, Some(false));
            (r.opts.target_rate, r.opts.dsd_mode, r.direct_dsd, r.opts.gain_db)
        };
        let mode = |m: &str| Some(m.to_string());
        assert_eq!(get("a.flac", 44_100, &options(22_579_200, "dsd512", false)), (176_400, mode("dsd512"), false, Some(-4.0)));
        assert_eq!(get("a.flac", 96_000, &options(11_289_600, "dsd256", true)), (192_000, mode("dsd256"), false, Some(-4.0)));
        assert_eq!(get("a.dsf", 2_822_400, &options(2_822_400, "", true)), (0, None, false, Some(-4.0)));
        for file in ["a.dsf", "a.dff"] {
            assert_eq!(get(file, 2_822_400, &None), (0, None, true, None));
            assert!(get(file, 2_822_400, &Some(json!({ "sampleRate": 2_822_400, "dop": true }))).2);
        }
        assert_eq!(get("a.flac", 44_100, &None), (0, None, false, None));
    }

    #[test]
    fn only_own_live_sources_are_accepted() {
        let pcm = |rate| AudioFormat::Pcm(PcmFormat { rate, bits: 24 });
        let (path, format) = live_request("http://192.168.1.5:39840/capture-rx/live.wav?sid=7&rate=96000&song=1&title=a%0D%0Ab", None).unwrap();
        assert_eq!((path.as_str(), format), ("/capture-rx/live.wav?rate=96000&bits=24&raw=1&sid=7&song=1", pcm(96_000)));
        let (path, format) = live_request("http://192.168.1.5:39840/radio-rx/live.dsf?sid=7&rate=2822400&preroll_ms=400", Some(352_800)).unwrap();
        assert_eq!((path.as_str(), format), ("/radio-rx/live.dsf?rate=2822400&sid=7&preroll_ms=400", AudioFormat::Dsd { rate: 2_822_400 }));
        for url in [
            "http://192.168.1.5:39840/radio-rx/live.dsf?rate=44100",
            "http://192.168.1.5:39840/radio-rx/live.mp3?rate=44100",
            "http://192.168.1.5:39840/sox-stream?path=C%3A%5Ca.wav&rate=44100",
            "https://example.com/radio-rx/live.wav?rate=44100",
        ] {
            assert!(live_request(url, Some(44_100)).is_err(), "{url}");
        }
    }
}
