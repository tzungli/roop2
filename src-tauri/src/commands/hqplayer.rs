//! HQPlayer on this computer, over its control connection. It shares the `dlna_*` commands of the
//! network outputs. Files are never processed here, so the DSP options of those commands are ignored.

use roo_hqp::{HqpEvent, HqpManager, HqpStatus, PlayOutcome, QueueOutcome, Tags, Track, CONTROL_PORT, DEVICE_ID};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};

/// What HQPlayer cannot decode
const UNSUPPORTED: [&str; 9] = ["m4a", "m4b", "mp4", "aac", "alac", "ape", "wma", "tak", "tta"];

pub fn forward_events(app: AppHandle) {
    let handle = app.clone();
    app.state::<HqpManager>().on_event(move |event| {
        let _ = match event {
            HqpEvent::ConnectionChanged => {
                super::dlna::emit_merged_devices(&handle, &handle.state(), &handle.state());
                handle.emit("hqp:status", handle.state::<HqpManager>().status())
            }
            HqpEvent::Progress { position, duration, playing } => handle.emit("dlna:progress", json!({
                "deviceId": DEVICE_ID,
                "currentSec": position,
                "positionSec": position,
                "durationSec": duration,
                "maxSec": position,
                "relTime": format!("{position:.1}"),
                "trackDuration": format!("{duration:.1}"),
                "state": if playing { "PLAYING" } else { "PAUSED_PLAYBACK" }
            })),
            HqpEvent::PlayState { playing } => handle.emit("hqp:playState", json!({ "deviceId": DEVICE_ID, "playing": playing })),
            HqpEvent::Advanced => handle.emit("dlna:gaplessAdvanced", json!({ "deviceId": DEVICE_ID })),
            HqpEvent::Ended => handle.emit("dlna:trackEnded", json!({ "deviceId": DEVICE_ID })),
            HqpEvent::Failed(error) => handle.emit("hqp:playbackFailed", json!({ "deviceId": DEVICE_ID, "error": error })),
        };
    });
}

/// The output device, while HQPlayer is connected.
pub fn unified_json(hqp: &HqpManager) -> Option<Value> {
    hqp.product().map(|product| {
        json!({
            "id": DEVICE_ID,
            "name": "HQPlayer（指令控制）",
            "model": product,
            "ip": "127.0.0.1",
            "port": CONTROL_PORT,
            "protocol": "hqplayer",
            "deviceCategory": "bridge",
            "isLocal": false,
        })
    })
}

fn original_file(track: &Value) -> Result<Track, String> {
    let text = |key: &str| track.get(key).and_then(Value::as_str).unwrap_or("").to_string();
    let path = Some(text("filePath")).filter(|p| !p.is_empty()).unwrap_or_else(|| text("path"));
    if path.is_empty() {
        return Err("曲目缺少檔案路徑 (Track has no filePath)".to_string());
    }
    let file = std::path::Path::new(&path);
    let kind = file.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if UNSUPPORTED.contains(&kind.as_str()) {
        return Err(format!("HQPlayer 不支援 {} 格式", kind.to_uppercase()));
    }
    if !file.exists() {
        return Err(format!("找不到音訊檔案（若為網路磁碟請先掛載）：{path}"));
    }
    // Files from the TIDAL cache have no tags of their own
    let tags = track.get("isTidal").and_then(Value::as_bool).unwrap_or(false).then(|| Tags {
        song: text("title"),
        artist: text("artist"),
        album: text("album"),
    });
    Ok(Track { path, duration: track.get("duration").and_then(Value::as_f64).unwrap_or(0.0), tags })
}

pub async fn play_track(hqp: &HqpManager, track: &Value, start_sec: f64) -> Result<Value, String> {
    let failed = |e: String| {
        tracing::warn!("[HQPlayer] play failed: {e}");
        json!({ "success": false, "ok": false, "error": e, "msg": e })
    };
    let file = match original_file(track) {
        Ok(file) => file,
        Err(e) => return Ok(failed(e)),
    };
    tracing::info!("[HQPlayer] '{}' from {start_sec:.1} s", file.path);
    Ok(match hqp.play(file, start_sec).await {
        Ok(PlayOutcome::Playing) => json!({ "success": true, "ok": true, "protocol": "hqplayer" }),
        Ok(PlayOutcome::Superseded) => json!({ "success": false, "ok": false, "cancelled": true }),
        Err(e) => failed(e.to_string()),
    })
}

pub async fn queue_next(hqp: &HqpManager, track: &Value) -> Value {
    let queued = match original_file(track) {
        Ok(file) => hqp.queue_next(file).await.map_err(|e| e.to_string()),
        Err(e) => Err(e),
    };
    match queued {
        Ok(QueueOutcome::Queued) => json!({ "ok": true }),
        Ok(QueueOutcome::TooLate) => json!({ "ok": false, "alreadyQueued": true }),
        Ok(QueueOutcome::NotPlaying) => json!({ "ok": false }),
        // Reported when its turn to play comes
        Err(e) => {
            tracing::warn!("[HQPlayer] next track not queued: {e}");
            json!({ "ok": false })
        }
    }
}

/// Changing the volume here would change the setting in HQPlayer.
pub fn volume_json() -> Value {
    json!({ "protocol": "hqplayer", "supported": false, "verified": true, "syncable": false, "volume": null })
}

#[tauri::command]
pub async fn hqp_start(hqp: State<'_, HqpManager>) -> Result<HqpStatus, String> {
    Ok(hqp.start())
}

#[tauri::command]
pub async fn hqp_stop(hqp: State<'_, HqpManager>) -> Result<HqpStatus, String> {
    Ok(hqp.shut_down().await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_that_hqplayer_can_open_are_sent() {
        let dir = std::env::temp_dir().join(format!("roo-hqp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, b"x").unwrap();
            path.to_str().unwrap().to_string()
        };
        let (flac, m4a) = (file("歌.flac"), file("a.M4A"));
        let song = json!({ "filePath": flac, "title": "T", "artist": "A", "album": "B", "duration": 12.5 });
        assert_eq!(original_file(&song).unwrap(), Track { path: flac.clone(), duration: 12.5, tags: None });
        let tidal = json!({ "filePath": flac, "title": "T", "artist": "A", "album": "B", "isTidal": true });
        assert_eq!(original_file(&tidal).unwrap().tags, Some(Tags { song: "T".into(), artist: "A".into(), album: "B".into() }));
        assert_eq!(original_file(&json!({ "filePath": m4a })).unwrap_err(), "HQPlayer 不支援 M4A 格式");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(original_file(&song).unwrap_err().starts_with("找不到音訊檔案"));
        assert!(original_file(&json!({})).is_err());
    }
}
