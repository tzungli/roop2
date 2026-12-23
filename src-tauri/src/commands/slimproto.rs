//! Squeezelite players. They share the `dlna_*` commands of the other network outputs; only what
//! differs is here.

use roo_slimproto::{PlayOutcome, PlayerEvent, QueueOutcome, Request, SlimDevice, SlimEvent, SlimManager, SlimStatus};
use roo_streamer::{OnlineAudio, OnlineSource};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};

const LIVE_PATHS: [&str; 3] = ["/radio-rx/live.wav", "/capture-rx/live.wav", "/airplay-receiver/live.wav"];

pub fn new_manager() -> SlimManager {
    SlimManager::new(dirs::data_local_dir().map(|d| d.join("rooPlayer").join("squeezelite_players.json")))
}

pub fn forward_events(app: AppHandle) {
    let handle = app.clone();
    app.state::<SlimManager>().on_event(move |event| match event {
        SlimEvent::DevicesChanged => {
            let _ = handle.emit("slim:status", handle.state::<SlimManager>().status());
            super::dlna::emit_merged_devices(&handle, &handle.state(), &handle.state());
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
            };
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
    (Request { opts, direct_dsd: plan.is_direct_dsd, episode: None }, plan.pcm_hz.filter(|_| !plan.is_dsd))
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
fn live_request(stream_url: &str, sample_rate: Option<u32>) -> Result<(String, u32), String> {
    let unsupported = || "Squeezelite 輸出目前只支援 PCM 即時串流".to_string();
    let url = reqwest::Url::parse(stream_url).map_err(|e| e.to_string())?;
    if url.port() != Some(39840) || !LIVE_PATHS.contains(&url.path()) {
        return Err(unsupported());
    }
    let number = |key: &str| url.query_pairs().find(|(k, _)| k == key).and_then(|(_, v)| v.parse::<u64>().ok());
    let rate = number("rate").map(|r| r as u32).or(sample_rate).ok_or_else(unsupported)?;
    let mut path = format!("{}?rate={rate}&bits=24&raw=1", url.path());
    for key in ["sid", "preroll_ms", "song"] {
        if let Some(v) = number(key) {
            path.push_str(&format!("&{key}={v}"));
        }
    }
    Ok((path, rate))
}

pub fn play_live(slim: &SlimManager, device_id: &str, stream_url: &str, sample_rate: Option<u32>) -> Result<Value, String> {
    let (path, rate) = live_request(stream_url, sample_rate)?;
    slim.play_live(device_id, &path, rate).map_err(|e| e.to_string())?;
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
        let (path, rate) = live_request("http://192.168.1.5:39840/capture-rx/live.wav?sid=7&rate=96000&song=1&title=a%0D%0Ab", None).unwrap();
        assert_eq!((path.as_str(), rate), ("/capture-rx/live.wav?rate=96000&bits=24&raw=1&sid=7&song=1", 96_000));
        for url in [
            "http://192.168.1.5:39840/radio-rx/live.dsf?rate=2822400",
            "http://192.168.1.5:39840/sox-stream?path=C%3A%5Ca.wav&rate=44100",
            "https://example.com/radio-rx/live.wav?rate=44100",
        ] {
            assert!(live_request(url, Some(44_100)).is_err(), "{url}");
        }
    }
}
