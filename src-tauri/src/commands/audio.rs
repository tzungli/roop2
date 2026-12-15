use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use lofty::file::AudioFile;
use roo_decoder::read_wav_pcm_multichannel;
use roo_dsp::ir_response_peak;

static AUDIO_STREAM_TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);
static ACTIVE_LOCAL_STREAM_TOKENS: LazyLock<Mutex<(Option<String>, Option<String>)>> =
    LazyLock::new(|| Mutex::new((None, None)));

fn register_local_stream_token(token: &str, is_gapless_preload: bool) {
    let to_cancel: Vec<String> = {
        let mut guard = ACTIVE_LOCAL_STREAM_TOKENS.lock().unwrap_or_else(|e| e.into_inner());
        let mut old = Vec::new();
        if is_gapless_preload {
            if let Some(prev_next) = guard.1.replace(token.to_string()) {
                old.push(prev_next);
            }
        } else {
            if let Some(prev_cur) = guard.0.replace(token.to_string()) {
                old.push(prev_cur);
            }
            if let Some(prev_next) = guard.1.take() {
                old.push(prev_next);
            }
        }
        old
    };
    for tok in to_cancel {
        roo_streamer::cancel_progressive_stream(&tok);
    }
}

fn next_audio_stream_token(prefix: &str) -> String {
    let seq = AUDIO_STREAM_TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("{}_{}_{}", prefix, ts, seq)
}

fn has_dsp_edits(
    peq_json: Option<&str>,
    conv_json: Option<&str>,
    gain_db: Option<f64>,
    dsp_extra_json: Option<&str>,
) -> bool {
    let has_peq = peq_json
        .map(|s| {
            let t = s.trim();
            !t.is_empty() && t != "null" && t.contains("\"enabled\":true")
        })
        .unwrap_or(false);
    let has_conv = conv_json
        .map(|s| {
            let t = s.trim();
            !t.is_empty() && t != "null" && t.contains("\"enabled\":true")
        })
        .unwrap_or(false);
    let has_gain = gain_db.map(|g| g.is_finite() && g.abs() >= 1e-4).unwrap_or(false);
    let has_extra = dsp_extra_json
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && *s != "null")
        .and_then(|s| serde_json::from_str::<roo_streamer::DspExtraConfig>(s).ok())
        .map(|c| c.is_active())
        .unwrap_or(false);
    has_peq || has_conv || has_gain || has_extra
}

#[derive(Debug, Serialize, Deserialize)]
pub struct IrInfo {
    pub ok: bool,
    pub path: String,
    pub taps: usize,
    #[serde(rename = "sampleRate")]
    pub sample_rate: u32,
    pub channels: usize,
    #[serde(rename = "durationMs")]
    pub duration_ms: f64,
    #[serde(rename = "responsePeak")]
    pub response_peak: f64,
    #[serde(rename = "peakGainLin")]
    pub peak_gain_lin: f64,
    #[serde(rename = "peakGainDb")]
    pub peak_gain_db: f64,
}

#[tauri::command]
pub async fn audio_get_dsd_stream_url(
    file_path: String,
    start_sec: Option<f64>,
    peq_json: Option<String>,
    conv_json: Option<String>,
    gain_db: Option<f64>,
    dop: Option<bool>,
    gapless: Option<bool>,
    dsd_native: Option<bool>,
    dsp_extra_json: Option<String>,
) -> Result<String, String> {
    let start = start_sec.unwrap_or(0.0);
    let lower = file_path.to_lowercase();
    let is_raw_dsf = lower.ends_with(".dsf");
    let is_raw_dff = lower.ends_with(".dff");
    if dsd_native.unwrap_or(false)
        && (is_raw_dsf || is_raw_dff)
        && !has_dsp_edits(peq_json.as_deref(), conv_json.as_deref(), gain_db, dsp_extra_json.as_deref())
        && start <= 0.01
    {
        let token = next_audio_stream_token(if is_raw_dff { "dffraw" } else { "dsfraw" });
        register_local_stream_token(&token, gapless.unwrap_or(false));
        let fp = file_path.clone();
        let tok_c = token.clone();
        let mime = if is_raw_dff { "audio/x-dff" } else { "audio/x-dsf" };
        let ext = if is_raw_dff { "dff" } else { "dsf" };
        tokio::task::spawn_blocking(move || {
            roo_streamer::register_direct_file_stream(&tok_c, Path::new(&fp), mime)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        return Ok(format!("http://127.0.0.1:39840/stream/{}/native.{}", token, ext));
    }

    let peq = peq_json.unwrap_or_default();
    let conv = conv_json.unwrap_or_default();
    let mut url = format!(
        "http://127.0.0.1:39840/dsd-stream?file_path={}&start_sec={}&peq_json={}&conv_json={}",
        urlencoding::encode(&file_path),
        start,
        urlencoding::encode(&peq),
        urlencoding::encode(&conv)
    );
    if let Some(g) = gain_db.filter(|v| v.is_finite() && v.abs() >= 1e-4) {
        url.push_str(&format!("&gain_db={:.4}", g));
    }
    if dop.unwrap_or(false) {
        url.push_str("&dop=true");
    }
    if gapless.unwrap_or(false) {
        url.push_str("&gapless=true");
    }
    if let Some(extra) = dsp_extra_json.as_deref().map(str::trim).filter(|s| !s.is_empty() && *s != "null") {
        url.push_str(&format!("&dsp_extra_json={}", urlencoding::encode(extra)));
    }
    Ok(url)
}

#[tauri::command]
pub async fn audio_get_sox_stream_url(
    file_path: String,
    start_sec: Option<f64>,
    sample_rate: Option<u32>,
    dsd_mode: Option<String>,
    dsd_order: Option<u8>,
    filter_phase: Option<String>,
    peq_json: Option<String>,
    conv_json: Option<String>,
    ultrasonic_filter: Option<String>,
    dither: Option<String>,
    gain_db: Option<f64>,
    dop: Option<bool>,
    dsd_48k: Option<bool>,
    bits: Option<u16>,
    gapless: Option<bool>,
    progressive: Option<bool>,
    dsp_extra_json: Option<String>,
) -> Result<String, String> {
    let start = start_sec.unwrap_or(0.0);
    let rate = sample_rate.unwrap_or(192000);
    let dsd_m = dsd_mode.unwrap_or_default();
    let dsd_o = dsd_order.unwrap_or(5);
    let phase = filter_phase.unwrap_or_else(|| "linear".to_string());
    let peq = peq_json.unwrap_or_default();
    let conv = conv_json.unwrap_or_default();
    let ultra = ultrasonic_filter.unwrap_or_else(|| "30k".to_string());
    let dith = dither.unwrap_or_default();
    let extra_clean = dsp_extra_json
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "null")
        .map(str::to_string);

    let is_dsd_raw = !dsd_m.trim().is_empty() && !dop.unwrap_or(false);
    if progressive.unwrap_or(false) || is_dsd_raw || rate >= 352_800 {
        let token = next_audio_stream_token("exprog");
        register_local_stream_token(&token, gapless.unwrap_or(false));
        let opts = roo_streamer::DspStreamOptions {
            file_path: file_path.clone(),
            start_sec: start,
            target_rate: if is_dsd_raw { 0 } else { rate },
            dsd_mode: if dsd_m.trim().is_empty() { None } else { Some(dsd_m.clone()) },
            dsd_order: dsd_o,
            filter_phase: phase.clone(),
            peq_json: if peq.trim().is_empty() { None } else { Some(peq.clone()) },
            conv_json: if conv.trim().is_empty() { None } else { Some(conv.clone()) },
            ultrasonic_filter: if ultra.trim().is_empty() { None } else { Some(ultra.clone()) },
            dop,
            dsd_48k,
            dither: if dith.trim().is_empty() { None } else { Some(dith.clone()) },
            gain_db,
            pcm_bits: bits,
            gapless,
            dsp_extra_json: extra_clean,
        };
        let tok_c = token.clone();
        tokio::task::spawn_blocking(move || {
            roo_streamer::start_progressive_stream(&opts, &tok_c)
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
        let ext = if is_dsd_raw { "dsf" } else { "wav" };
        return Ok(format!("http://127.0.0.1:39840/stream/{}/audio.{}", token, ext));
    }

    let mut url = format!(
        "http://127.0.0.1:39840/sox-stream?file_path={}&start_sec={}&target_rate={}&dsd_mode={}&dsd_order={}&filter_phase={}&peq_json={}&conv_json={}&ultrasonic_filter={}&dither={}",
        urlencoding::encode(&file_path),
        start,
        rate,
        urlencoding::encode(&dsd_m),
        dsd_o,
        urlencoding::encode(&phase),
        urlencoding::encode(&peq),
        urlencoding::encode(&conv),
        urlencoding::encode(&ultra),
        urlencoding::encode(&dith)
    );
    if let Some(g) = gain_db.filter(|v| v.is_finite() && v.abs() >= 1e-4) {
        url.push_str(&format!("&gain_db={:.4}", g));
    }
    if dop.unwrap_or(false) {
        url.push_str("&dop=true");
    }
    if dsd_48k.unwrap_or(false) {
        url.push_str("&dsd_48k=true");
    }
    if let Some(b) = bits.filter(|&b| b == 32) {
        url.push_str(&format!("&bits={}", b));
    }
    if gapless.unwrap_or(false) {
        url.push_str("&gapless=true");
    }
    if let Some(extra) = extra_clean.as_deref() {
        url.push_str(&format!("&dsp_extra_json={}", urlencoding::encode(extra)));
    }
    Ok(url)
}

#[tauri::command]
pub async fn audio_get_duration(file_path: String) -> Result<f64, String> {
    let p = Path::new(&file_path);
    if let Ok(tagged) = lofty::probe::Probe::open(p).and_then(|pr| pr.read().map_err(Into::into)) {
        return Ok(tagged.properties().duration().as_secs_f64());
    }
    Ok(0.0)
}

#[tauri::command]
pub async fn conv_get_ir_info(ir_path: String) -> Result<IrInfo, String> {
    let (sr, chs) = read_wav_pcm_multichannel(&ir_path, 0.0, 30.0).map_err(|e| e.to_string())?;
    let taps = chs.first().map(|c| c.len()).unwrap_or(0);
    let duration_ms = if sr > 0 { (taps as f64 / sr as f64) * 1000.0 } else { 0.0 };
    let peak_lin = if chs.len() == 4 {
        let p_ll = ir_response_peak(&chs[0]);
        let p_lr = ir_response_peak(&chs[1]);
        let p_rl = ir_response_peak(&chs[2]);
        let p_rr = ir_response_peak(&chs[3]);
        (p_ll + p_rl).max(p_lr + p_rr)
    } else {
        chs.iter()
            .take(2)
            .map(|c| ir_response_peak(c))
            .fold(0.0f64, f64::max)
    };
    let peak_db = if peak_lin > 1e-7 { 20.0 * peak_lin.log10() } else { -120.0 };

    Ok(IrInfo {
        ok: true,
        path: ir_path,
        taps,
        sample_rate: sr,
        channels: chs.len(),
        duration_ms,
        response_peak: peak_lin,
        peak_gain_lin: peak_lin,
        peak_gain_db: peak_db,
    })
}

#[tauri::command]
pub async fn conv_pick_ir_file() -> Result<Option<String>, String> {
    let picked = tokio::task::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("選擇卷積濾波器脈衝響應 (IR) WAV 檔案")
            .add_filter("Impulse Response WAV", &["wav"])
            .pick_file()
    })
    .await
    .map_err(|e| format!("對話框執行失敗: {}", e))?;

    Ok(picked.map(|p| p.to_string_lossy().to_string()))
}
