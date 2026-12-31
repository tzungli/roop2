//! Tauri commands for UVR MDX-Net Karaoke vocal removal with on-demand DirectML & model download
//! and 2 GB LRU instrumental cache under `%APPDATA%/rooPlayer/`.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};

const MODEL_FILENAME: &str = "UVR-MDX-NET-Inst_HQ_3.onnx";
const MODEL_URL: &str = "https://github.com/TRvlvr/model_repo/releases/download/all_public_uvr_models/UVR-MDX-NET-Inst_HQ_3.onnx";
const ORT_DML_NUPKG_URL: &str = "https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime.directml/1.20.1/microsoft.ml.onnxruntime.directml.1.20.1.nupkg";
const DIRECTML_NUPKG_URL: &str = "https://api.nuget.org/v3-flatcontainer/microsoft.ai.directml/1.15.4/microsoft.ai.directml.1.15.4.nupkg";

const MAX_CACHE_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GB LRU cap

static IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static DOWNLOADING: OnceLock<Mutex<bool>> = OnceLock::new();

fn app_root() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("rooPlayer")
}

fn models_dir() -> PathBuf {
    let d = app_root().join("models");
    let _ = fs::create_dir_all(&d);
    d
}

fn runtime_dir() -> PathBuf {
    let d = app_root().join("runtime");
    let _ = fs::create_dir_all(&d);
    d
}

fn cache_dir() -> PathBuf {
    let d = app_root().join("karaoke_cache");
    let _ = fs::create_dir_all(&d);
    d
}

fn model_path() -> PathBuf {
    models_dir().join(MODEL_FILENAME)
}

fn ort_dll_path() -> PathBuf {
    runtime_dir().join("onnxruntime.dll")
}

fn dml_dll_path() -> PathBuf {
    runtime_dir().join("DirectML.dll")
}

fn assets_ready() -> bool {
    model_path().is_file() && ort_dll_path().is_file() && dml_dll_path().is_file()
}

/// Returns `(onnxruntime_dll_path, model_path)` when UVR MDX-Net assets are already installed.
/// Used by `score_transcribe_track` to isolate lead vocals before Basic Pitch transcription.
pub(crate) fn installed_assets_paths() -> Option<(PathBuf, PathBuf)> {
    if assets_ready() {
        Some((ort_dll_path(), model_path()))
    } else {
        None
    }
}

fn emit_progress(app: &AppHandle, stage: &str, progress: f32, detail: &str) {
    let _ = app.emit(
        "karaoke-progress",
        serde_json::json!({
            "stage": stage,
            "progress": progress.clamp(0.0, 1.0),
            "detail": detail,
        }),
    );
}

#[derive(Debug, Clone, Serialize)]
pub struct KaraokeStatus {
    pub ready: bool,
    pub model_exists: bool,
    pub runtime_exists: bool,
    pub cache_files: usize,
    pub cache_bytes: u64,
    pub models_dir: String,
    pub cache_dir: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct KaraokeResult {
    pub instrumental_path: String,
    pub cached: bool,
    pub provider: String,
    pub elapsed_s: f32,
}

#[tauri::command]
pub fn karaoke_status() -> KaraokeStatus {
    let mut cache_files = 0usize;
    let mut cache_bytes = 0u64;
    if let Ok(entries) = fs::read_dir(cache_dir()) {
        for e in entries.flatten() {
            if let Ok(m) = e.metadata() {
                if m.is_file() && e.path().extension().and_then(|x| x.to_str()) == Some("wav") {
                    cache_files += 1;
                    cache_bytes += m.len();
                }
            }
        }
    }
    KaraokeStatus {
        ready: assets_ready(),
        model_exists: model_path().is_file(),
        runtime_exists: ort_dll_path().is_file() && dml_dll_path().is_file(),
        cache_files,
        cache_bytes,
        models_dir: models_dir().to_string_lossy().into_owned(),
        cache_dir: cache_dir().to_string_lossy().into_owned(),
    }
}

#[tauri::command]
pub fn karaoke_clear_cache() -> Result<u64, String> {
    let mut freed = 0u64;
    if let Ok(entries) = fs::read_dir(cache_dir()) {
        for e in entries.flatten() {
            let p = e.path();
            if p.is_file() {
                if let Ok(m) = e.metadata() {
                    freed += m.len();
                }
                let _ = fs::remove_file(&p);
            }
        }
    }
    Ok(freed)
}

fn download_to_vec(url: &str, app: &AppHandle, stage: &str, p_start: f32, p_span: f32, label: &str) -> Result<Vec<u8>, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(300))
        .user_agent("rooPlayer/0.4")
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let mut resp = client.get(url).send().map_err(|e| format!("download {label}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("download {label}: HTTP {}", resp.status()));
    }
    let total = resp.content_length().unwrap_or(0);
    let mut out = Vec::with_capacity(total.min(80 << 20) as usize);
    let mut buf = [0u8; 64 * 1024];
    let mut last_pct = -1i32;
    loop {
        let n = resp.read(&mut buf).map_err(|e| format!("read {label}: {e}"))?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        if total > 0 {
            let frac = (out.len() as f32 / total as f32).min(1.0);
            let pct = (frac * 100.0) as i32;
            if pct != last_pct {
                last_pct = pct;
                emit_progress(app, stage, p_start + frac * p_span, &format!("{label} ({pct}%)"));
            }
        }
    }
    Ok(out)
}

fn extract_dll_from_nupkg(nupkg_bytes: &[u8], target_filename: &str, dest: &Path) -> Result<(), String> {
    let reader = Cursor::new(nupkg_bytes);
    let mut zip = zip::ZipArchive::new(reader).map_err(|e| format!("zip open: {e}"))?;
    let wanted_lower = target_filename.to_ascii_lowercase();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| format!("zip entry: {e}"))?;
        let name = entry.name().replace('\\', "/").to_ascii_lowercase();
        let is_win_x64 = name.contains("win-x64") || name.contains("x64");
        if is_win_x64 && name.ends_with(&format!("/{wanted_lower}")) {
            let tmp = dest.with_extension("dll.tmp");
            let mut f = File::create(&tmp).map_err(|e| format!("create {}: {e}", dest.display()))?;
            let mut buf = Vec::with_capacity(entry.size() as usize);
            entry.read_to_end(&mut buf).map_err(|e| format!("read zip: {e}"))?;
            f.write_all(&buf).map_err(|e| format!("write dll: {e}"))?;
            drop(f);
            fs::rename(&tmp, dest).map_err(|e| format!("rename dll: {e}"))?;
            return Ok(());
        }
    }
    Err(format!("{target_filename} not found in package"))
}

/// Ensures UVR MDX-Net ONNX model + DirectML runtime DLLs are downloaded into `%APPDATA%/rooPlayer/`.
#[tauri::command]
pub async fn karaoke_ensure_assets(app: AppHandle) -> Result<KaraokeStatus, String> {
    if assets_ready() {
        return Ok(karaoke_status());
    }
    let dl_lock = DOWNLOADING.get_or_init(|| Mutex::new(false));
    {
        let mut busy = dl_lock.lock().unwrap_or_else(|e| e.into_inner());
        if *busy {
            return Err("downloading".into());
        }
        *busy = true;
    }

    let app_clone = app.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<(), String> {
        if !ort_dll_path().is_file() {
            emit_progress(&app_clone, "download", 0.02, "下載 ONNX Runtime DirectML 加速引擎…");
            let bytes = download_to_vec(ORT_DML_NUPKG_URL, &app_clone, "download", 0.02, 0.25, "ONNX Runtime DirectML")?;
            extract_dll_from_nupkg(&bytes, "onnxruntime.dll", &ort_dll_path())?;
        }
        if !dml_dll_path().is_file() {
            emit_progress(&app_clone, "download", 0.28, "下載 DirectML GPU 元件…");
            let bytes = download_to_vec(DIRECTML_NUPKG_URL, &app_clone, "download", 0.28, 0.14, "DirectML GPU")?;
            extract_dll_from_nupkg(&bytes, "DirectML.dll", &dml_dll_path())?;
        }
        if !model_path().is_file() {
            emit_progress(&app_clone, "download", 0.43, "下載 UVR MDX-Net 人聲消除模型 (57 MB)…");
            let bytes = download_to_vec(MODEL_URL, &app_clone, "download", 0.43, 0.55, "UVR-MDX-NET-Inst_HQ_3")?;
            let tmp = model_path().with_extension("onnx.tmp");
            fs::write(&tmp, &bytes).map_err(|e| format!("write model: {e}"))?;
            fs::rename(&tmp, model_path()).map_err(|e| format!("rename model: {e}"))?;
        }
        emit_progress(&app_clone, "download", 1.0, "模型與 GPU 加速元件準備完成");
        Ok(())
    })
    .await
    .map_err(|e| format!("join: {e}"))?;

    if let Ok(mut busy) = dl_lock.lock() {
        *busy = false;
    }
    res?;
    Ok(karaoke_status())
}

fn cache_key(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let len = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut h = Sha256::new();
    h.update(b"uvr-mdx-inst-hq3-v1|");
    h.update(path.to_string_lossy().as_bytes());
    h.update(format!("|{len}|{mtime}").as_bytes());
    Some(format!("{:x}", h.finalize()))
}

fn enforce_lru_cache_cap() {
    let Ok(entries) = fs::read_dir(cache_dir()) else { return };
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let m = e.metadata().ok()?;
            if !m.is_file() || p.extension().and_then(|x| x.to_str()) != Some("wav") {
                return None;
            }
            let ts = m.modified().unwrap_or(std::time::UNIX_EPOCH);
            Some((p, m.len(), ts))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= MAX_CACHE_BYTES {
        return;
    }
    // Oldest first
    files.sort_by_key(|f| f.2);
    for (p, sz, _) in files {
        if total <= MAX_CACHE_BYTES * 8 / 10 {
            break;
        }
        if fs::remove_file(&p).is_ok() {
            total = total.saturating_sub(sz);
        }
    }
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

/// Separates vocals from a local track using UVR MDX-Net (DirectML GPU / CPU fallback)
/// and returns the cached instrumental 24-bit WAV path.
#[tauri::command]
pub async fn karaoke_separate_track(app: AppHandle, file_path: String) -> Result<KaraokeResult, String> {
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

    // Automatically download model + DirectML runtime on first use
    if !assets_ready() {
        karaoke_ensure_assets(app.clone()).await?;
    }

    let key = cache_key(&path).ok_or_else(|| "file_not_found".to_string())?;
    let out_wav = cache_dir().join(format!("{key}.wav"));

    if out_wav.is_file() {
        return Ok(KaraokeResult {
            instrumental_path: out_wav.to_string_lossy().into_owned(),
            cached: true,
            provider: "cache".into(),
            elapsed_s: 0.0,
        });
    }

    // Deduplicate concurrent requests for the same track
    let set = IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()));
    loop {
        {
            let mut g = set.lock().unwrap_or_else(|e| e.into_inner());
            if !g.contains(&key) {
                g.insert(key.clone());
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        if out_wav.is_file() {
            return Ok(KaraokeResult {
                instrumental_path: out_wav.to_string_lossy().into_owned(),
                cached: true,
                provider: "cache".into(),
                elapsed_s: 0.0,
            });
        }
    }

    let key_guard = key.clone();
    let app_bg = app.clone();
    let out_clone = out_wav.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<KaraokeResult, String> {
        lower_thread_priority();
        emit_progress(&app_bg, "separate", 0.01, "正在以 UVR MDX-Net 消除人聲…");
        let mut last_pct = -1i32;
        let report = roo_karaoke::separate_to_wav(
            &ort_dll_path(),
            &model_path(),
            &path,
            &out_clone,
            |p| {
                let pct = (p * 100.0) as i32;
                if pct != last_pct {
                    last_pct = pct;
                    emit_progress(&app_bg, "separate", p, &format!("UVR MDX-Net 人聲消除中… {pct}%"));
                }
            },
        )
        .map_err(|e| format!("separate: {e}"))?;
        enforce_lru_cache_cap();
        emit_progress(&app_bg, "done", 1.0, &format!("伴奏分離完成 ({})", report.provider));
        Ok(KaraokeResult {
            instrumental_path: out_clone.to_string_lossy().into_owned(),
            cached: false,
            provider: report.provider,
            elapsed_s: report.elapsed_s,
        })
    })
    .await
    .map_err(|e| format!("join: {e}"))?;

    if let Ok(mut g) = set.lock() {
        g.remove(&key_guard);
    }
    res
}
