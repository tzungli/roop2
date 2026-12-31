//! Tauri commands for built-in Spotify Basic Pitch ONNX note recognition & Piano Jianpu caching.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use roo_score::ScoreResult;
use sha2::{Digest, Sha256};

static IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn score_cache_dir() -> PathBuf {
    let base = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("rooPlayer").join("score_cache");
    let _ = fs::create_dir_all(&dir);
    dir
}

fn cache_key(path: &Path, vocal_isolated: bool) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let len = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut h = Sha256::new();
    h.update(if vocal_isolated { b"basic-pitch-v3-vocal|".as_slice() } else { b"basic-pitch-v3|".as_slice() });
    h.update(path.to_string_lossy().as_bytes());
    h.update(format!("|{len}|{mtime}").as_bytes());
    Some(format!("{:x}", h.finalize()))
}

#[cfg(target_os = "windows")]
fn lower_thread_priority() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

#[cfg(not(target_os = "windows"))]
fn lower_thread_priority() {}

/// Transcribes a local audio file into a cached Piano Jianpu `ScoreResult` using Basic Pitch ONNX.
/// Runs on a low-priority blocking thread so playback & DSP are never interrupted.
#[tauri::command]
pub async fn score_transcribe_track(file_path: String) -> Result<ScoreResult, String> {
    let trimmed = file_path.trim();
    if trimmed.is_empty() {
        return Err("empty_path".into());
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") || trimmed.starts_with("tidal://") {
        return Err("remote_unsupported".into());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_file() {
        return Err("file_not_found".into());
    }

    let mdx_assets = super::karaoke::installed_assets_paths();
    let key = cache_key(&path, mdx_assets.is_some()).ok_or_else(|| "file_not_found".to_string())?;
    let cache_file = score_cache_dir().join(format!("{key}.json"));

    // Fast path: cache hit (< 1 ms)
    if let Ok(bytes) = fs::read(&cache_file) {
        if let Ok(score) = serde_json::from_slice::<ScoreResult>(&bytes) {
            return Ok(score);
        }
    }

    // Wait briefly if another task is already analyzing this exact file
    let set = IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()));
    loop {
        {
            let mut g = set.lock().unwrap_or_else(|e| e.into_inner());
            if !g.contains(&key) {
                g.insert(key.clone());
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
        if let Ok(bytes) = fs::read(&cache_file) {
            if let Ok(score) = serde_json::from_slice::<ScoreResult>(&bytes) {
                return Ok(score);
            }
        }
    }

    let key_guard = key.clone();
    let res = tokio::task::spawn_blocking(move || {
        lower_thread_priority();
        // When UVR MDX-Net assets are installed, isolate the lead vocal stem on DirectML GPU (~2-3s)
        // before running Basic Pitch, eliminating drums/bass/chords for a crystal-clear lead melody.
        // Pure instrumental songs (vocal_ratio < 0.08) automatically fall back to full-mix analysis.
        let score = if let Some((dll_path, model_path)) = mdx_assets {
            match roo_karaoke::extract_vocals_mono_44k(&dll_path, &model_path, &path) {
                Ok(stem) if stem.vocal_ratio >= 0.08 => {
                    match roo_score::transcribe_vocal_samples_44k(&stem.mono_44k, stem.duration_s) {
                        Ok(s) if s.notes.len() >= 5 => s,
                        _ => roo_score::transcribe_file(&path).map_err(|e| format!("transcribe: {e}"))?,
                    }
                }
                _ => roo_score::transcribe_file(&path).map_err(|e| format!("transcribe: {e}"))?,
            }
        } else {
            roo_score::transcribe_file(&path).map_err(|e| format!("transcribe: {e}"))?
        };
        if let Ok(json) = serde_json::to_vec(&score) {
            let tmp = cache_file.with_extension("json.tmp");
            if fs::write(&tmp, &json).is_ok() {
                let _ = fs::rename(&tmp, &cache_file);
            }
        }
        Ok::<ScoreResult, String>(score)
    })
    .await
    .map_err(|e| format!("join: {e}"))?;

    if let Ok(mut g) = set.lock() {
        g.remove(&key_guard);
    }

    res
}
