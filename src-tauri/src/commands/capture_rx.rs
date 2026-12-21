use roo_airplay::AirPlayManager;
use roo_output::{
    get_default_render_device_format, list_capture_devices, set_default_render_device_format,
    AudioCaptureController, AudioCaptureDspConfig, AudioCaptureStatus, CaptureAudioDevice,
    WinDeviceFormatInfo,
};
use tauri::State;

#[tauri::command]
pub async fn audio_capture_list_devices() -> Result<Vec<CaptureAudioDevice>, String> {
    tokio::task::spawn_blocking(list_capture_devices)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn audio_capture_start(
    ctrl: State<'_, AudioCaptureController>,
    device_id: String,
    is_loopback: bool,
    dsp_config: Option<AudioCaptureDspConfig>,
) -> Result<AudioCaptureStatus, String> {
    let ctrl = ctrl.inner().clone();
    tokio::task::spawn_blocking(move || ctrl.start(device_id, is_loopback, dsp_config))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn audio_capture_stop(
    ctrl: State<'_, AudioCaptureController>,
) -> Result<AudioCaptureStatus, String> {
    let ctrl = ctrl.inner().clone();
    tokio::task::spawn_blocking(move || ctrl.stop())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn audio_capture_status(
    ctrl: State<'_, AudioCaptureController>,
) -> Result<AudioCaptureStatus, String> {
    Ok(ctrl.status())
}

#[tauri::command]
pub fn audio_capture_update_dsp(
    ctrl: State<'_, AudioCaptureController>,
    dsp_config: AudioCaptureDspConfig,
) -> Result<AudioCaptureStatus, String> {
    Ok(ctrl.update_dsp_config(dsp_config))
}

#[tauri::command]
pub fn audio_capture_route_airplay(
    ctrl: State<'_, AudioCaptureController>,
    airplay_mgr: State<'_, AirPlayManager>,
    device_id: String,
    title: Option<String>,
    artist: Option<String>,
) -> Result<(), String> {
    let rx = ctrl.airplay_sender().subscribe();
    let t = title.unwrap_or_else(|| "外部音訊輸入".to_string());
    let a = artist.unwrap_or_else(|| "rooPlayer".to_string());
    airplay_mgr
        .play_live_pcm(&device_id, rx, &t, &a, "Live Capture")
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn audio_get_win_device_format() -> Result<WinDeviceFormatInfo, String> {
    tokio::task::spawn_blocking(get_default_render_device_format)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn audio_set_win_device_format(sample_rate: u32) -> Result<WinDeviceFormatInfo, String> {
    tokio::task::spawn_blocking(move || set_default_render_device_format(sample_rate))
        .await
        .map_err(|e| e.to_string())?
}
