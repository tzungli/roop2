use lofty::prelude::AudioFile;
use roo_dlna::{DlnaReceiverController, DlnaReceiverStatus};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use tauri::State;
use tokio::io::AsyncWriteExt;

#[tauri::command]
pub async fn dlna_receiver_start(
    ctrl: State<'_, DlnaReceiverController>,
    friendly_name: Option<String>,
) -> Result<DlnaReceiverStatus, String> {
    let ctrl = ctrl.inner().clone();
    tokio::task::spawn_blocking(move || ctrl.start(friendly_name))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn dlna_receiver_stop(
    ctrl: State<'_, DlnaReceiverController>,
) -> Result<DlnaReceiverStatus, String> {
    let ctrl = ctrl.inner().clone();
    tokio::task::spawn_blocking(move || ctrl.stop())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn dlna_receiver_status(
    ctrl: State<'_, DlnaReceiverController>,
) -> Result<DlnaReceiverStatus, String> {
    Ok(ctrl.status())
}

#[tauri::command]
pub fn dlna_receiver_disconnect_client(
    ctrl: State<'_, DlnaReceiverController>,
) -> Result<DlnaReceiverStatus, String> {
    Ok(ctrl.disconnect_client())
}

#[tauri::command]
pub fn dlna_receiver_update_playback_state(
    ctrl: State<'_, DlnaReceiverController>,
    position_sec: f64,
    duration_sec: f64,
    transport_state: Option<String>,
    volume: Option<u32>,
) -> Result<(), String> {
    ctrl.update_playback_state(position_sec, duration_sec, transport_state, volume);
    Ok(())
}

fn infer_audio_ext(uri: &str, content_type: Option<&str>) -> (&'static str, &'static str) {
    let ct = content_type.unwrap_or("").to_ascii_lowercase();
    if ct.contains("flac") {
        return ("flac", "FLAC");
    }
    if ct.contains("wav") || ct.contains("wave") || ct.contains("l16") {
        return ("wav", "WAV");
    }
    if ct.contains("dsf") || ct.contains("dsd") {
        return ("dsf", "DSF");
    }
    if ct.contains("aiff") {
        return ("aiff", "AIFF");
    }
    if ct.contains("mpeg") || ct.contains("mp3") {
        return ("mp3", "MP3");
    }
    if ct.contains("mp4") || ct.contains("aac") || ct.contains("m4a") {
        return ("m4a", "AAC");
    }
    if ct.contains("ogg") || ct.contains("vorbis") {
        return ("ogg", "OGG");
    }

    let clean_uri = uri.split('?').next().unwrap_or(uri).to_ascii_lowercase();
    if clean_uri.ends_with(".dsf") {
        ("dsf", "DSF")
    } else if clean_uri.ends_with(".wav") {
        ("wav", "WAV")
    } else if clean_uri.ends_with(".aiff") || clean_uri.ends_with(".aif") {
        ("aiff", "AIFF")
    } else if clean_uri.ends_with(".mp3") {
        ("mp3", "MP3")
    } else if clean_uri.ends_with(".m4a") || clean_uri.ends_with(".mp4") {
        ("m4a", "AAC")
    } else if clean_uri.ends_with(".ogg") {
        ("ogg", "OGG")
    } else {
        ("flac", "FLAC")
    }
}

fn prune_dlna_rx_cache(dir: &PathBuf, keep_max: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            if !p.is_file() {
                return None;
            }
            let modified = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(std::time::UNIX_EPOCH);
            Some((modified, p))
        })
        .collect();
    if files.len() <= keep_max {
        return;
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old_path) in files.into_iter().skip(keep_max) {
        let _ = std::fs::remove_file(old_path);
    }
}

#[tauri::command]
pub async fn dlna_receiver_cache_uri(uri: String) -> Result<serde_json::Value, String> {
    let trimmed = uri.trim();
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err("僅支援 HTTP / HTTPS DLNA 串流網址".to_string());
    }

    let cache_dir = dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rooPlayer")
        .join("dlna_rx_cache");
    std::fs::create_dir_all(&cache_dir).map_err(|e| e.to_string())?;

    let client = crate::commands::http::shared_http_client();
    let mut resp = client
        .get(trimmed)
        .timeout(std::time::Duration::from_secs(180))
        .send()
        .await
        .map_err(|e| format!("下載 DLNA 串流失敗: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("DLNA 媒體伺服器回傳 HTTP {}", resp.status()));
    }

    let ctype = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let (ext, fmt_label) = infer_audio_ext(trimmed, ctype.as_deref());

    let mut hasher = DefaultHasher::new();
    trimmed.hash(&mut hasher);
    let url_hash = hasher.finish();
    let dest_path = cache_dir.join(format!("dlna_{:016x}.{}", url_hash, ext));
    let tmp_path = cache_dir.join(format!("dlna_{:016x}.{}.part", url_hash, ext));

    if !dest_path.exists() {
        let f = tokio::fs::File::create(&tmp_path)
            .await
            .map_err(|e| format!("建立暫存檔失敗: {}", e))?;
        let mut writer = tokio::io::BufWriter::with_capacity(128 * 1024, f);
        let mut total_written: usize = 0;
        const MAX_CACHE_BYTES: usize = 768 * 1024 * 1024;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("讀取串流資料失敗: {}", e))?
        {
            total_written = total_written.saturating_add(chunk.len());
            if total_written > MAX_CACHE_BYTES {
                drop(writer);
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err("DLNA 串流檔案超過 768 MB 暫存上限".to_string());
            }
            writer
                .write_all(&chunk)
                .await
                .map_err(|e| format!("寫入暫存檔失敗: {}", e))?;
        }
        writer.flush().await.map_err(|e| e.to_string())?;
        drop(writer);
        let _ = std::fs::rename(&tmp_path, &dest_path);
        prune_dlna_rx_cache(&cache_dir, 6);
    }

    let mut sample_rate: u32 = 44100;
    let mut bits_per_sample: u32 = 16;
    let mut duration: f64 = 0.0;

    if let Ok(tagged) = lofty::probe::Probe::open(&dest_path)
        .and_then(|pr| pr.read().map_err(Into::into))
    {
        let props = tagged.properties();
        if let Some(sr) = props.sample_rate() {
            if sr > 0 {
                sample_rate = sr;
            }
        }
        if let Some(bd) = props.bit_depth() {
            if bd > 0 {
                bits_per_sample = bd as u32;
            }
        }
        duration = props.duration().as_secs_f64();
    }

    Ok(serde_json::json!({
        "filePath": dest_path.to_string_lossy().to_string(),
        "formatName": fmt_label,
        "sampleRate": sample_rate,
        "bitsPerSample": bits_per_sample,
        "duration": duration
    }))
}
