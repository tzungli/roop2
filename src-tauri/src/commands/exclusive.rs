use tauri::{AppHandle, Emitter, State};
use roo_output::{
    list_asio_devices, open_asio_control_panel, probe_asio_device, probe_exclusive_device,
    AsioDeviceInfo, ExclusiveController, ExclusiveGaplessNext, ExclusiveStartOptions, ExclusiveState,
    ProbeResult,
};

#[tauri::command]
pub async fn exclusive_probe(
    force: Option<bool>,
    device_id: Option<String>,
) -> Result<ProbeResult, String> {
    let _ = force;
    if let Some(id) = device_id.filter(|s| s.starts_with("asio:")) {
        return tokio::task::spawn_blocking(move || probe_asio_device(&id))
            .await
            .map_err(|e| e.to_string());
    }
    Ok(probe_exclusive_device(None))
}

#[tauri::command]
pub async fn asio_list_devices() -> Result<Vec<AsioDeviceInfo>, String> {
    tokio::task::spawn_blocking(list_asio_devices)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn asio_probe(device_id: String) -> Result<ProbeResult, String> {
    tokio::task::spawn_blocking(move || probe_asio_device(&device_id))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn asio_control_panel(device_id: String) -> Result<serde_json::Value, String> {
    let res = tokio::task::spawn_blocking(move || open_asio_control_panel(&device_id))
        .await
        .map_err(|e| e.to_string())?;
    match res {
        Ok(()) => Ok(serde_json::json!({ "ok": true })),
        Err(e) => Ok(serde_json::json!({ "ok": false, "msg": e })),
    }
}

#[tauri::command]
pub async fn exclusive_start(
    app: AppHandle,
    controller: State<'_, ExclusiveController>,
    options: ExclusiveStartOptions,
) -> Result<serde_json::Value, String> {
    let app_clone = app.clone();
    let res = controller.start(options.clone(), move |event_val| {
        let _ = app_clone.emit("exclusive:status", event_val);
    });

    match res {
        Ok(_) => Ok(serde_json::json!({
            "ok": true,
            "rate": options.rate
        })),
        Err(e) => Ok(serde_json::json!({
            "ok": false,
            "code": "RP-WASAPI-START",
            "msg": e
        })),
    }
}

#[tauri::command]
pub async fn exclusive_pause(controller: State<'_, ExclusiveController>) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({ "ok": controller.pause() }))
}

#[tauri::command]
pub async fn exclusive_resume(controller: State<'_, ExclusiveController>) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({ "ok": controller.resume() }))
}

#[tauri::command]
pub async fn exclusive_seek(
    controller: State<'_, ExclusiveController>,
    stream_seconds: Option<f64>,
    url: Option<String>,
) -> Result<serde_json::Value, String> {
    let sec = stream_seconds.unwrap_or(0.0);
    if url.is_some_and(|url| !roo_streamer::stream_url_reaches(&url, sec)) {
        return Ok(serde_json::json!({ "ok": false, "notReady": true }));
    }
    Ok(serde_json::json!({ "ok": controller.seek(sec) }))
}

#[tauri::command]
pub async fn exclusive_stop(controller: State<'_, ExclusiveController>) -> Result<serde_json::Value, String> {
    controller.stop();
    Ok(serde_json::json!({ "ok": true }))
}

#[tauri::command]
pub async fn exclusive_queue_next(
    controller: State<'_, ExclusiveController>,
    next: ExclusiveGaplessNext,
) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({ "ok": controller.queue_next(next) }))
}

#[tauri::command]
pub async fn exclusive_clear_next(
    controller: State<'_, ExclusiveController>,
    url: Option<String>,
) -> Result<serde_json::Value, String> {
    let removed = controller.clear_next(url.as_deref());
    if let Some(url) = url.or(removed) {
        roo_streamer::drop_queued_local_stream(&url);
    }
    Ok(serde_json::json!({ "ok": true }))
}

#[tauri::command]
pub async fn exclusive_state(controller: State<'_, ExclusiveController>) -> Result<ExclusiveState, String> {
    Ok(controller.state())
}
