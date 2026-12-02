use roo_airplay::{AirPlayReceiverController, AirPlayReceiverDspConfig, AirPlayReceiverStatus};
use tauri::State;

#[tauri::command]
pub async fn airplay_receiver_start(
    ctrl: State<'_, AirPlayReceiverController>,
    friendly_name: Option<String>,
    dsp_config: Option<AirPlayReceiverDspConfig>,
) -> Result<AirPlayReceiverStatus, String> {
    ctrl.start(friendly_name, dsp_config)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn airplay_receiver_stop(
    ctrl: State<'_, AirPlayReceiverController>,
) -> Result<AirPlayReceiverStatus, String> {
    Ok(ctrl.stop())
}

#[tauri::command]
pub fn airplay_receiver_status(
    ctrl: State<'_, AirPlayReceiverController>,
) -> Result<AirPlayReceiverStatus, String> {
    Ok(ctrl.status())
}

#[tauri::command]
pub fn airplay_receiver_update_dsp(
    ctrl: State<'_, AirPlayReceiverController>,
    dsp_config: AirPlayReceiverDspConfig,
) -> Result<AirPlayReceiverStatus, String> {
    Ok(ctrl.update_dsp_config(dsp_config))
}

#[tauri::command]
pub fn airplay_receiver_disconnect_client(
    ctrl: State<'_, AirPlayReceiverController>,
) -> Result<AirPlayReceiverStatus, String> {
    Ok(ctrl.disconnect_client())
}

#[tauri::command]
pub fn airplay_receiver_set_volume_bypass(
    ctrl: State<'_, AirPlayReceiverController>,
    bypass: bool,
) -> Result<(), String> {
    ctrl.set_volume_bypass(bypass);
    Ok(())
}
