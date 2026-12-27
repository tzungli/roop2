use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{Emitter, Manager, State, Window};
use roo_airplay::{AirPlayManager, AirPlayReceiverController};
use roo_dlna::{DlnaManager, DlnaReceiverController};
use roo_output::AudioCaptureController;

use crate::commands::library::LibraryState;
use crate::commands::portrait_cache::PortraitCacheState;
use crate::commands::spotify_rx::SpotifyConnectController;
use crate::commands::tidal::TidalState;

static PENDING_MAXIMIZE: AtomicBool = AtomicBool::new(false);
static CLOSE_TO_TRAY: AtomicBool = AtomicBool::new(false);
static FORCE_EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);

pub fn mark_pending_maximize() {
    PENDING_MAXIMIZE.store(true, Ordering::SeqCst);
}

pub fn is_close_to_tray_enabled() -> bool {
    CLOSE_TO_TRAY.load(Ordering::SeqCst)
}

pub fn set_close_to_tray_enabled(enabled: bool) {
    CLOSE_TO_TRAY.store(enabled, Ordering::SeqCst);
}

pub fn is_force_exit_requested() -> bool {
    FORCE_EXIT_REQUESTED.load(Ordering::SeqCst)
}

pub fn mark_force_exit_requested() {
    FORCE_EXIT_REQUESTED.store(true, Ordering::SeqCst);
}

#[tauri::command]
pub fn window_set_close_to_tray(app: tauri::AppHandle, enabled: bool) -> Result<bool, String> {
    tracing::info!("Set close-to-tray enabled = {}", enabled);
    set_close_to_tray_enabled(enabled);
    if let Some(tray) = app.tray_by_id("main-tray") {
        let _ = tray.set_visible(enabled);
    }
    Ok(enabled)
}

#[tauri::command]
pub fn window_get_close_to_tray() -> Result<bool, String> {
    Ok(is_close_to_tray_enabled())
}

#[tauri::command]
pub fn display_get_info() -> Result<serde_json::Value, String> {
    let lan_ip = crate::commands::dlna::resolve_local_ip_for_target("8.8.8.8");
    let port: u16 = 39840;
    let url = format!("http://{}:{}/display/", lan_ip, port);
    let local_url = format!("http://127.0.0.1:{}/display/", port);
    Ok(serde_json::json!({
        "enabled": roo_streamer::is_web_display_enabled(),
        "lanIp": lan_ip,
        "port": port,
        "url": url,
        "localUrl": local_url,
    }))
}

#[tauri::command]
pub fn display_set_enabled(enabled: bool) -> Result<bool, String> {
    tracing::info!("Set Web Display enabled = {}", enabled);
    Ok(roo_streamer::set_web_display_enabled(enabled))
}

#[tauri::command]
pub fn display_update_state(payload: roo_streamer::WebDisplayUpdate) -> Result<(), String> {
    roo_streamer::update_web_display_state(payload);
    Ok(())
}

#[tauri::command]
pub async fn window_minimize(window: Window) -> Result<(), String> {
    tracing::info!("Minimizing window");
    window.minimize().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn window_maximize_toggle(window: Window) -> Result<bool, String> {
    let is_max = window.is_maximized().map_err(|e| e.to_string())?;
    let new_state = !is_max;
    tracing::info!("Toggle maximize window: currently is_max={}, toggling to {}", is_max, new_state);
    if is_max {
        window.unmaximize().map_err(|e| e.to_string())?;
    } else {
        window.maximize().map_err(|e| e.to_string())?;
    }
    let _ = window.emit("window:maximizedChange", new_state);
    Ok(new_state)
}

#[tauri::command]
pub async fn window_is_maximized(window: Window) -> Result<bool, String> {
    window.is_maximized().map_err(|e| e.to_string())
}

/// Whether any part of the window can be seen. WebView2 keeps reporting the page as visible when the
/// window is minimized or fully covered, so the page asks here before it spends time on animations.
#[tauri::command]
pub async fn window_is_on_screen(window: Window) -> Result<bool, String> {
    if window.is_minimized().unwrap_or(false) || !window.is_visible().unwrap_or(true) {
        return Ok(false);
    }
    #[cfg(target_os = "windows")]
    {
        let hwnd = window.hwnd().map_err(|e| e.to_string())?;
        Ok(is_uncovered(windows::Win32::Foundation::HWND(hwnd.0)))
    }
    #[cfg(not(target_os = "windows"))]
    Ok(true)
}

/// Looks at a grid of points: the window is covered when another window is on top at all of them.
#[cfg(target_os = "windows")]
fn is_uncovered(hwnd: windows::Win32::Foundation::HWND) -> bool {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetWindowRect, WindowFromPoint, GA_ROOT};
    const STEPS: i32 = 8;
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return true;
    }
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    (0..STEPS * STEPS).any(|i| {
        let point = POINT {
            x: rect.left + w * (2 * (i % STEPS) + 1) / (2 * STEPS),
            y: rect.top + h * (2 * (i / STEPS) + 1) / (2 * STEPS),
        };
        unsafe { GetAncestor(WindowFromPoint(point), GA_ROOT) == hwnd }
    })
}

#[tauri::command]
pub async fn window_start_dragging(window: Window) -> Result<(), String> {
    window.start_dragging().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn window_show(window: Window) -> Result<(), String> {
    tracing::info!("Showing main window");
    let _ = window.show();
    if PENDING_MAXIMIZE.swap(false, Ordering::SeqCst) {
        let _ = window.maximize();
        let _ = window.emit("window:maximizedChange", true);
    }
    let _ = window.set_focus();
    Ok(())
}

pub fn initiate_app_shutdown(window: Window) {
    static SHUTDOWN_STOPPED: AtomicBool = AtomicBool::new(false);
    if !SHUTDOWN_STOPPED.swap(true, Ordering::SeqCst) {
        let _ = window.hide();
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            crate::app_log::end_session();
            std::process::exit(0);
        });
        let win = window.clone();
        tauri::async_runtime::spawn(async move {
            let dlna = win.state::<DlnaManager>();
            let airplay = win.state::<AirPlayManager>();
            // Stop DLNA & AirPlay renderers BEFORE tearing down HTTP streams
            airplay.stop_all();
            let (slim, hqp) = (win.state::<roo_slimproto::SlimManager>(), win.state::<roo_hqp::HqpManager>());
            tokio::join!(slim.shut_down(), hqp.shut_down());
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(800),
                dlna.stop_active(),
            )
            .await;
            roo_streamer::cancel_all_progressive_streams();
            if let Some(sp) = win.try_state::<SpotifyConnectController>() {
                sp.stop_process_only();
            }
            if let Some(cap) = win.try_state::<AudioCaptureController>() {
                cap.stop();
            }
            if let Some(rx) = win.try_state::<AirPlayReceiverController>() {
                rx.stop();
            }
            if let Some(drx) = win.try_state::<DlnaReceiverController>() {
                drx.stop();
            }
            if let Some(lib) = win.try_state::<LibraryState>() {
                lib.folder_scan.cancel_current();
                lib.rg_scan.cancel_current();
                lib.credits_scan_generation.fetch_add(1, Ordering::SeqCst);
            }
            if let Some(pc) = win.try_state::<Arc<PortraitCacheState>>() {
                pc.flush_if_dirty();
            }
            if let Some(ts) = win.try_state::<TidalState>() {
                ts.flush_api_cache_if_dirty();
            }
            crate::app_log::end_session();
            std::process::exit(0);
        });
    } else {
        crate::app_log::end_session();
        std::process::exit(0);
    }
}

#[tauri::command]
pub async fn window_close(window: Window, _dlna: State<'_, DlnaManager>) -> Result<(), String> {
    if is_close_to_tray_enabled() && !is_force_exit_requested() {
        tracing::info!("Close-to-tray enabled: hiding main window to system tray");
        window.hide().map_err(|e| e.to_string())?;
        return Ok(());
    }
    tracing::info!("Closing window via window_close — initiating deterministic shutdown");
    initiate_app_shutdown(window);
    Ok(())
}
