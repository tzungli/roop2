#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod app_log;
mod commands;
mod ui_language;

use std::path::PathBuf;
use std::sync::Arc;
use tauri::{Emitter, Manager};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tracing_subscriber::EnvFilter;

use commands::app_log::*;
use commands::audio::*;
use commands::dlna::*;
use commands::dsp::*;
use commands::exclusive::*;
use commands::http::*;
use commands::net_activity::*;
use commands::library::*;
use commands::tidal::*;
use commands::updater::*;
use commands::window::*;
use commands::metadata::*;
use commands::kkbox::*;
use commands::portrait_cache::*;
use commands::airplay_rx::*;
use commands::dlna_rx::*;
use commands::slimproto::*;
use commands::hqplayer::{hqp_start, hqp_stop};
use commands::capture_rx::*;
use commands::spotify_rx::*;
use commands::subsonic::*;
use commands::enrich::*;
use commands::explore::*;
use commands::album_edit::*;
use commands::album_merge::*;
use commands::cover_match::*;
use commands::sound_id::*;
use commands::identify::*;
use commands::relations::*;
use commands::perf_offload::*;
use commands::radio::*;
use commands::podcast::*;
use commands::room_correction::*;
use commands::room_measure::*;

use roo_dlna::{DlnaManager, DlnaReceiverController, DlnaReceiverEvent};
use roo_airplay::{AirPlayManager, AirPlayReceiverController, AirPlayReceiverEvent};
use roo_library::LibraryDatabase;
use roo_output::{AudioCaptureController, ExclusiveController};
use roo_streamer::StreamServer;

#[cfg(target_os = "windows")]
mod win_mem {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn SetProcessWorkingSetSize(
            h_process: *mut std::ffi::c_void,
            dw_minimum_working_set_size: usize,
            dw_maximum_working_set_size: usize,
        ) -> i32;
    }

    pub fn trim_working_set() {
        unsafe {
            let handle = GetCurrentProcess();
            SetProcessWorkingSetSize(handle, usize::MAX, usize::MAX);
        }
    }
}

/// The console gets everything; the log file is described in `app_log`.
fn init_logging(app_data_dir: &std::path::Path) {
    use tracing_subscriber::prelude::*;
    let console = tracing_subscriber::fmt::layer()
        .with_filter(EnvFilter::from_default_env().add_directive(tracing::Level::INFO.into()));
    let file = app_log::start(app_data_dir).with_filter(app_log::filter());
    tracing_subscriber::registry().with(console).with(file).init();
    for key in [option_env!("KKBOX_CLIENT_ID"), option_env!("KKBOX_CLIENT_SECRET"), option_env!("ACOUSTID_APP_KEY")].into_iter().flatten() {
        app_log::hide(key);
    }
    app_log::hide(roo_streamer::app_stream_key());
}

#[tokio::main]
async fn main() {
    #[cfg(target_os = "windows")]
    std::env::set_var(
        "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,WinHttpAutoProxySupport,NetworkPrediction --disable-background-networking --disable-component-update --disk-cache-size=33554432 --media-cache-size=33554432 --js-flags=\"--max-old-space-size=1024\" --renderer-process-limit=1"
    );

    // 1. Resolve application data directory
    let app_data_dir = dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rooPlayer");
    let _ = std::fs::create_dir_all(&app_data_dir);
    init_logging(&app_data_dir);

    let covers_dir = app_data_dir.join("covers");
    let _ = std::fs::create_dir_all(&covers_dir);

    let db_path = app_data_dir.join("library.db");
    let db = match LibraryDatabase::open(&db_path) {
        Ok(d) => Arc::new(d),
        Err(e) => {
            tracing::error!("Failed to open library.db at {:?}: {:#}, fallback to in-memory", db_path, e);
            let _ = commands::library::OPEN_ERROR.set(format!("{e:#}"));
            Arc::new(LibraryDatabase::in_memory().unwrap())
        }
    };
    commands::metadata::load_discogs_credentials_from_db(&db);
    commands::dsp::load_user_filters(&app_data_dir);

    let rg_scan = commands::library::ReplayGainScanControl::new(true);
    let library_state = LibraryState {
        db,
        covers_dir,
        rg_scan: rg_scan.clone(),
        credits_scan_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        folder_scan: commands::library::FolderScanControl::new(),
        catalog_cache: Arc::new(std::sync::RwLock::new(None)),
        tracks_cache: Arc::new(std::sync::RwLock::new(None)),
        boot_preload: Arc::new(tokio::sync::Mutex::new(None)),
    };
    library_state.start_boot_preload();

    let exclusive_controller = ExclusiveController::new();
    let dlna_manager = DlnaManager::new();
    let airplay_manager = AirPlayManager::new();
    let slim_manager = commands::slimproto::new_manager();
    let airplay_receiver = AirPlayReceiverController::new();
    roo_streamer::register_airplay_receiver_source(
        airplay_receiver.pcm_sender(),
        airplay_receiver.output_rate_atomic(),
        airplay_receiver.dsd_rate_atomic(),
        airplay_receiver.pcm_bits_atomic(),
    );
    let setup_airplay_rx = airplay_receiver.clone();
    let dlna_receiver = DlnaReceiverController::new();
    let http_dlna_rx = dlna_receiver.clone();
    roo_streamer::register_dlna_receiver_handler(Arc::new(move |path, soap_action, body| {
        http_dlna_rx.handle_http(path, soap_action, body)
    }));
    let setup_dlna_rx = dlna_receiver.clone();
    let audio_capture = AudioCaptureController::new();
    let spotify_connect = SpotifyConnectController::new();
    roo_streamer::register_audio_capture_source(
        audio_capture.pcm_sender(),
        audio_capture.output_rate_atomic(),
        audio_capture.dsd_rate_atomic(),
        audio_capture.pcm_bits_atomic(),
    );
    roo_streamer::register_subsonic_library(library_state.db.clone());
    roo_streamer::register_cover_dirs(vec![library_state.covers_dir.clone(), app_data_dir.join("portraits")]);
    roo_streamer::register_thumbs_dir(app_data_dir.join("thumbs"));
    let subsonic_state = SubsonicState::new(app_data_dir.clone());
    let window_state_path = app_data_dir.join("window_state.json");
    let portrait_cache_state = PortraitCacheState::new(app_data_dir.clone());
    let tidal_state = TidalState::new(app_data_dir);
    tidal_state.start_api_cache_load();
    let media_cache = tidal_state.media_cache.clone();
    commands::media_cache::spawn_tidal_migration(media_cache.clone(), None);

    #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
    struct WindowSizeState {
        width: f64,
        height: f64,
        #[serde(default)]
        maximized: bool,
    }

    let initial_win_state: Option<WindowSizeState> = std::fs::read_to_string(&window_state_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let saved_win_state = Arc::new(std::sync::Mutex::new(
        initial_win_state.clone().unwrap_or(WindowSizeState {
            width: 1280.0,
            height: 820.0,
            maximized: false,
        }),
    ));
    let window_restored = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let setup_restored_flag = window_restored.clone();
    let setup_initial_state = initial_win_state.clone();
    let event_win_state = saved_win_state.clone();
    let event_state_path = window_state_path.clone();
    let event_restored_flag = window_restored.clone();

    // The display language of the operating system, for i18n.js to choose the language of a first run
    let system_language = serde_json::json!(sys_locale::get_locale().unwrap_or_default());
    tauri::Builder::default()
        .append_invoke_initialization_script(format!("\n;window.__ROO_SYSTEM_LANGUAGE = {system_language};\n"))
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tracing::info!("Second instance detected — focusing existing main window");
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.unminimize();
                let _ = win.show();
                let _ = win.set_focus();
            }
        }))
        .setup(move |app| {
            app_log::begin_session();
            register_app(app.handle().clone());
            std::thread::spawn(roo_output::restore_leftover_system_outputs);

            // Wire AirPlay Receiver events to frontend
            let rx_handle = app.handle().clone();
            setup_airplay_rx.set_event_callback(move |ev| match ev {
                AirPlayReceiverEvent::State { status } => {
                    let _ = rx_handle.emit("airplay-rx:state", &status);
                }
                AirPlayReceiverEvent::Metadata { title, artist, album } => {
                    let _ = rx_handle.emit(
                        "airplay-rx:metadata",
                        serde_json::json!({ "title": title, "artist": artist, "album": album }),
                    );
                }
                AirPlayReceiverEvent::Artwork { data_url } => {
                    let _ = rx_handle.emit("airplay-rx:artwork", serde_json::json!({ "dataUrl": data_url }));
                }
                AirPlayReceiverEvent::Volume { linear, volume_db } => {
                    let _ = rx_handle.emit("airplay-rx:volume", serde_json::json!({ "linear": linear, "db": volume_db }));
                }
            });

            // Wire DLNA MediaRenderer Receiver events to frontend
            let dlna_rx_handle = app.handle().clone();
            setup_dlna_rx.set_event_callback(move |ev| match ev {
                DlnaReceiverEvent::State { status } => {
                    let _ = dlna_rx_handle.emit("dlna-rx:state", &status);
                }
                DlnaReceiverEvent::LoadTrack { session_id, uri, title, artist, album, cover_url, duration_sec } => {
                    let _ = dlna_rx_handle.emit(
                        "dlna-rx:load",
                        serde_json::json!({
                            "sessionId": session_id,
                            "uri": uri,
                            "title": title,
                            "artist": artist,
                            "album": album,
                            "coverUrl": cover_url,
                            "durationSec": duration_sec
                        }),
                    );
                }
                DlnaReceiverEvent::QueueNext { uri, title, artist, album, cover_url } => {
                    let _ = dlna_rx_handle.emit(
                        "dlna-rx:queue-next",
                        serde_json::json!({ "uri": uri, "title": title, "artist": artist, "album": album, "coverUrl": cover_url }),
                    );
                }
                DlnaReceiverEvent::Play { session_id } => {
                    let _ = dlna_rx_handle.emit("dlna-rx:play", serde_json::json!({ "sessionId": session_id }));
                }
                DlnaReceiverEvent::Pause => {
                    let _ = dlna_rx_handle.emit("dlna-rx:pause", serde_json::json!({}));
                }
                DlnaReceiverEvent::Stop => {
                    let _ = dlna_rx_handle.emit("dlna-rx:stop", serde_json::json!({}));
                }
                DlnaReceiverEvent::Seek { seconds } => {
                    let _ = dlna_rx_handle.emit("dlna-rx:seek", serde_json::json!({ "seconds": seconds }));
                }
                DlnaReceiverEvent::Volume { volume } => {
                    let _ = dlna_rx_handle.emit("dlna-rx:volume", serde_json::json!({ "volume": volume }));
                }
                DlnaReceiverEvent::Mute { muted } => {
                    let _ = dlna_rx_handle.emit("dlna-rx:mute", serde_json::json!({ "muted": muted }));
                }
            });

            // Start background progressive HTTP audio streamer (Port 39840) only in the primary instance
            tokio::spawn(async {
                let server = StreamServer::new(39840);
                if let Err(e) = server.run().await {
                    tracing::error!("StreamServer error: {}", e);
                }
            });

            if let Some(win) = app.get_webview_window("main") {
                if let Some(icon) = app.default_window_icon() {
                    let _ = win.set_icon(icon.clone());
                }
                let _ = win.set_min_size(Some(tauri::Size::Logical(tauri::LogicalSize {
                    width: 840.0,
                    height: 680.0,
                })));

                // Restore last saved window size before revealing window
                let _ = win.hide();
                if let Some(st) = setup_initial_state {
                    let mut target_w = st.width.max(840.0);
                    let mut target_h = st.height.max(680.0);
                    if let Ok(Some(monitor)) = win.current_monitor() {
                        let scale = monitor.scale_factor().max(0.5);
                        let max_w = (monitor.size().width as f64 / scale).max(840.0);
                        let max_h = (monitor.size().height as f64 / scale).max(680.0);
                        target_w = target_w.min(max_w);
                        target_h = target_h.min(max_h);
                    }
                    let _ = win.set_size(tauri::Size::Logical(tauri::LogicalSize {
                        width: target_w,
                        height: target_h,
                    }));
                    let _ = win.center();
                    if st.maximized {
                        commands::window::mark_pending_maximize();
                    }
                }
                setup_restored_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            }

            // Build Windows System Tray icon (used when "Close to System Tray" is enabled)
            let [show_text, quit_text] = ui_language::tray_texts();
            let show_item = MenuItem::with_id(app, "tray_show", show_text, true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "tray_quit", quit_text, true, None::<&str>)?;
            let tray_menu = Menu::with_items(app, &[&show_item, &quit_item])?;
            ui_language::keep_tray_items([show_item, quit_item]);
            let mut tray_builder = TrayIconBuilder::with_id("main-tray")
                .menu(&tray_menu)
                .tooltip("rooPlayer")
                .show_menu_on_left_click(false)
                .on_menu_event(|app_handle, event| {
                    match event.id.as_ref() {
                        "tray_show" => {
                            if let Some(win) = app_handle.get_webview_window("main") {
                                let _ = win.unminimize();
                                let _ = win.show();
                                let _ = win.set_focus();
                            }
                        }
                        "tray_quit" => {
                            commands::window::mark_force_exit_requested();
                            let h = app_handle.clone();
                            tauri::async_runtime::spawn(async move {
                                let dlna = h.state::<DlnaManager>();
                                let airplay = h.state::<AirPlayManager>();
                                airplay.stop_all();
                                let (slim, hqp) = (h.state::<roo_slimproto::SlimManager>(), h.state::<roo_hqp::HqpManager>());
                                tokio::join!(slim.shut_down(), hqp.shut_down());
                                let _ = tokio::time::timeout(
                                    std::time::Duration::from_millis(1200),
                                    dlna.stop_active(),
                                ).await;
                                roo_streamer::cancel_all_progressive_streams();
                                if let Some(sp) = h.try_state::<SpotifyConnectController>() {
                                    sp.stop_process_only();
                                }
                                if let Some(cap) = h.try_state::<AudioCaptureController>() {
                                    cap.stop();
                                }
                                if let Some(rx) = h.try_state::<AirPlayReceiverController>() {
                                    rx.stop();
                                }
                                if let Some(drx) = h.try_state::<DlnaReceiverController>() {
                                    drx.stop();
                                }
                                if let Some(pc) = h.try_state::<Arc<PortraitCacheState>>() {
                                    pc.flush_if_dirty();
                                }
                                if let Some(ts) = h.try_state::<TidalState>() {
                                    ts.flush_api_cache_if_dirty();
                                }
                                app_log::end_session();
                                std::process::exit(0);
                            });
                        }
                        _ => {}
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                    | TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    } = event
                    {
                        let app_handle = tray.app_handle();
                        if let Some(win) = app_handle.get_webview_window("main") {
                            let _ = win.unminimize();
                            let _ = win.show();
                            let _ = win.set_focus();
                        }
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }
            if let Ok(tray) = tray_builder.build(app) {
                let _ = tray.set_visible(commands::window::is_close_to_tray_enabled());
            }

            let handle = app.handle().clone();
            let dlna_warm_handle = app.handle().clone();
            commands::slimproto::forward_events(app.handle().clone());
            commands::slimproto::start_bridge(app.handle().clone());
            commands::hqplayer::forward_events(app.handle().clone());
            commands::dlna::start_ssdp_notify_background(app.handle().clone());
            tokio::spawn(async move {
                // Phase 1 (< 100ms): Fast parallel warm-probe of all remembered DLNA & AirPlay addresses
                let mgr = dlna_warm_handle.state::<DlnaManager>();
                let ap = dlna_warm_handle.state::<AirPlayManager>();
                let (warm_dlna, warm_ap) = commands::dlna::warm_probe_all_known(&dlna_warm_handle, &mgr, &ap).await;

                // Phase 2 (background): Concurrent SSDP + mDNS discovery for any new/DHCP-changed devices
                let (ssdp_res, ap_res) = tokio::join!(
                    roo_dlna::discover_dlna_devices(3),
                    tokio::task::spawn_blocking(|| roo_airplay::discover_airplay_devices(1200))
                );
                let mut dlna_map: std::collections::HashMap<String, roo_dlna::DlnaDevice> = std::collections::HashMap::new();
                for d in warm_dlna { dlna_map.insert(d.id.clone(), d); }
                for d in ssdp_res.unwrap_or_default() { dlna_map.insert(d.id.clone(), d); }
                let dlna_list: Vec<roo_dlna::DlnaDevice> = dlna_map.into_values().collect();

                let mut ap_map: std::collections::HashMap<String, roo_airplay::AirPlayDevice> = std::collections::HashMap::new();
                for d in warm_ap { ap_map.insert(d.id.clone(), d); }
                for d in ap_res.unwrap_or_default() { ap_map.insert(d.id.clone(), d); }
                let ap_list: Vec<roo_airplay::AirPlayDevice> = ap_map.into_values().collect();

                if !dlna_list.is_empty() {
                    commands::dlna::remember_dlna_devices(&dlna_list);
                    mgr.set_devices(dlna_list);
                }
                if !ap_list.is_empty() {
                    commands::dlna::remember_airplay_devices(&ap_list);
                    ap.set_devices(ap_list);
                }
                commands::dlna::persist_dlna_diag_log();
                commands::dlna::emit_merged_devices(&dlna_warm_handle, &mgr, &ap);
            });
            tokio::spawn(async move {
                // Emergency fallback: reveal main window after 2.5s only if frontend failed to reveal it
                tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
                if let Some(win) = handle.get_webview_window("main") {
                    if let Ok(visible) = win.is_visible() {
                        if !visible {
                            let _ = win.show();
                            let _ = win.set_focus();
                        }
                    }
                }
            });

            #[cfg(target_os = "windows")]
            tokio::spawn(async {
                // Periodic memory compaction & physical working set trimming (every 45s)
                let mut interval = tokio::time::interval(std::time::Duration::from_secs(45));
                loop {
                    interval.tick().await;
                    win_mem::trim_working_set();
                }
            });
            Ok(())
        })
        .on_window_event(move |window, event| {
            match event {
                tauri::WindowEvent::CloseRequested { api, .. } if window.label() == "main" => {
                    if let Ok(guard) = event_win_state.lock() {
                        if let Ok(json) = serde_json::to_string_pretty(&*guard) {
                            let _ = std::fs::write(&event_state_path, json);
                        }
                    }
                    if commands::window::is_close_to_tray_enabled()
                        && !commands::window::is_force_exit_requested()
                    {
                        api.prevent_close();
                        let _ = window.hide();
                        return;
                    }
                    api.prevent_close();
                    commands::window::initiate_app_shutdown(window.clone());
                }
                tauri::WindowEvent::Resized(phys_size) if window.label() == "main" => {
                    let is_min = window.is_minimized().unwrap_or(false)
                        || phys_size.width == 0
                        || phys_size.height == 0;
                    let is_max = window.is_maximized().unwrap_or(false);

                    if !is_min {
                        if let Ok(scale) = window.scale_factor() {
                            let log_w = phys_size.width as f64 / scale;
                            let log_h = phys_size.height as f64 / scale;
                            if !is_max && (log_w < 840.0 || log_h < 680.0) {
                                let clamped_w = log_w.max(840.0);
                                let clamped_h = log_h.max(680.0);
                                let _ = window.set_size(tauri::Size::Logical(tauri::LogicalSize {
                                    width: clamped_w,
                                    height: clamped_h,
                                }));
                            } else if event_restored_flag.load(std::sync::atomic::Ordering::SeqCst) {
                                if let Ok(mut guard) = event_win_state.lock() {
                                    let mut changed = false;
                                    if is_max {
                                        if !guard.maximized {
                                            guard.maximized = true;
                                            changed = true;
                                        }
                                    } else {
                                        let rw = log_w.round();
                                        let rh = log_h.round();
                                        if (guard.width - rw).abs() >= 1.0
                                            || (guard.height - rh).abs() >= 1.0
                                            || guard.maximized
                                        {
                                            guard.width = rw;
                                            guard.height = rh;
                                            guard.maximized = false;
                                            changed = true;
                                        }
                                    }
                                    if changed {
                                        if let Ok(json) = serde_json::to_string_pretty(&*guard) {
                                            let _ = std::fs::write(&event_state_path, json);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let _ = window.emit("window:maximizedChange", is_max);
                }
                _ => {}
            }
        })
        .manage(library_state)
        .manage(RelationCache::default())
        .manage(exclusive_controller)
        .manage(dlna_manager)
        .manage(airplay_manager)
        .manage(slim_manager)
        .manage(roo_hqp::HqpManager::default())
        .manage(RoomMeasure::default())
        .manage(airplay_receiver)
        .manage(dlna_receiver)
        .manage(audio_capture)
        .manage(spotify_connect)
        .manage(subsonic_state)
        .manage(tidal_state)
        .manage(media_cache)
        .manage(portrait_cache_state)
        .manage(EnrichControlState::new())
        .manage(IdentifyControl::new())
        .manage(RadioController::new())
        .invoke_handler(tauri::generate_handler![
            ui_language::ui_language_set,
            // Native HTTP request command
            native_http_request,
            net_activity_topics,
            // Log commands
            app_log_ui,
            app_log_read,
            app_log_export,
            app_log_open_folder,
            // Window commands
            window_show,
            window_minimize,
            window_maximize_toggle,
            window_is_maximized,
            window_is_on_screen,
            window_start_dragging,
            window_close,
            window_set_close_to_tray,
            window_get_close_to_tray,
            display_get_info,
            display_set_enabled,
            display_update_state,
            // Audio commands
            audio_get_dsd_stream_url,
            audio_get_sox_stream_url,
            audio_get_duration,
            audio_set_vu_meter_enabled,
            audio_get_vu_meter,
            audio_change_dsp,
            conv_get_ir_info,
            conv_pick_ir_file,
            room_correction_pick_files,
            room_correction_pick_cal,
            room_correction_analyze,
            room_correction_treble,
            room_correction_save,
            room_correction_export_roon,
            room_measure_mics,
            room_measure_level,
            room_measure_sweep,
            room_measure_cancel,
            room_measure_export,
            // DSP commands
            dsp_list_filter_plugins,
            filters_list_slots,
            filters_save_slot,
            filters_delete_slot,
            filters_preview,
            app_stream_key,
            // WASAPI Exclusive & ASIO commands
            exclusive_probe,
            exclusive_start,
            exclusive_pause,
            exclusive_resume,
            exclusive_seek,
            exclusive_stop,
            exclusive_queue_next,
            exclusive_clear_next,
            exclusive_state,
            asio_list_devices,
            asio_probe,
            asio_control_panel,
            // DLNA commands
            dlna_get_devices,
            dlna_scan,
            dlna_probe_ip,
            dlna_get_manual_targets,
            dlna_remove_manual_target,
            dlna_get_diagnostics,
            dlna_select_device,
            dlna_play_track,
            dlna_change_dsp,
            dlna_play_live_url,
            dlna_probe_dsd_wire,
            dlna_set_dsd_wire,
            dlna_test_dsd_wire,
            dlna_queue_next_track,
            dlna_pause,
            dlna_resume,
            dlna_stop,
            dlna_seek,
            dlna_set_volume,
            dlna_get_volume,
            dlna_fake_renderer_actions,
            slim_server_start,
            slim_server_stop,
            slim_play_podcast,
            slim_show_song,
            slim_set_controls,
            slim_set_buffer,
            hqp_start,
            hqp_stop,
            // Library & Samba commands
            dialog_select_folder,
            dialog_select_network_folder,
            commands::smb::samba_list_shares,
            samba_test_share,
            samba_connect_and_scan,
            samba_discover_servers,
            library_scan_folder,
            library_remove_missing,
            library_cancel_scan,
            library_load_saved,
            library_load_tracks_chunk,
            library_save_tracks,
            library_add_tracks,
            library_update_tracks_partial,
            library_get_catalog,
            library_query_albums,
            library_query_tracks,
            library_search_albums,
            library_search_tracks,
            library_recommend_similar_albums,
            library_get_under_explored_pools,
            library_generate_daily_mixes,
            library_generate_roop_mixes,
            library_generate_daily_recommendations,
            library_discover_artists,
            library_compute_listening_analytics,
            library_record_listening_deltas,
            library_get_listening_ledger,
            library_compute_analytics_from_db,
            library_record_play_count,
            library_get_play_stats,
            library_set_personal_album_rating,
            library_set_external_album_rating,
            library_get_album_ratings,
            library_purge_external_rating_misses,
            library_kv_cache_get,
            library_kv_cache_get_all,
            library_kv_cache_set,
            library_kv_cache_set_batch,
            library_migrate_legacy_frontend_state,
            library_load_app_caches,
            library_set_app_cache,
            library_set_app_caches_batch,
            library_load_cover_accents,
            library_save_cover_accent,
            library_compute_genre_buckets,
            library_compute_under_explored,
            library_build_version_index,
            library_get_album_versions,
            library_fast_query_tracks,
            library_fast_query_albums,
            library_remove_tidal_album,
            library_remove_folder,
            library_update_album_artist,
            library_genre_classes,
            library_pick_cover_image,
            library_update_album_metadata,
            library_earlier_covers,
            library_restore_tidal_original,
            library_read_track_lyrics,
            library_export,
            library_import,
            playlist_read_file,
            playlist_write_file,
            shell_open_external,
            util_translate_to_zh_tw,
            // Native Metadata & KKBOX commands
            metadata_fetch_lyrics,
            metadata_fetch_album_bio,
            metadata_fetch_artist_portrait,
            metadata_fetch_artist_bio,
            metadata_fetch_album_credits,
            metadata_fetch_wiki_album_credits,
            metadata_fetch_compilation_track_credits,
            metadata_fetch_album_rating,
            metadata_fetch_online_genre,
            metadata_find_artist_by_album,
            album_edit_search,
            album_edit_release,
            album_edit_link,
            album_merge_suggestions,
            album_merge_disc_marks,
            album_merge_dismiss,
            album_merge_apply,
            album_merge_split,
            cover_match_compare,
            sound_id_track,
            commands::score::score_transcribe_track,
            commands::karaoke::karaoke_status,
            commands::karaoke::karaoke_ensure_assets,
            commands::karaoke::karaoke_separate_track,
            commands::karaoke::karaoke_clear_cache,
            sound_id_albums,
            sound_id_cover,
            sound_id_connect,
            sound_id_connection,
            metadata_get_discogs_credentials,
            metadata_set_discogs_credentials,
            library_parse_m3u,
            library_resolve_m3u,
            library_match_songs,
            library_get_album_credits,
            library_get_batch_album_credit_flags,
            library_save_credits,
            library_compare_album_credits,
            library_query_person_credits,
            library_list_credit_people,
            library_get_credit_stats,
            library_get_unchecked_tidal_albums,
            library_credits_begin_scan,
            library_credits_cancel_scan,
            library_backfill_local_credits,
            library_enrich_album_credits,
            library_fetch_and_save_tidal_credits,
            library_start_credits_backfill,
            library_stop_credits_backfill,
            library_artist_names,
            library_explore_artist,
            library_explore_choices,
            library_explore_choose,
            library_explore_relations,
            library_explore_releases,
            library_identify_start,
            library_identify_stop,
            library_identify_status,
            library_identify_review,
            library_identify_album_state,
            library_identify_choose,
            library_identify_reject,
            library_song_versions,
            library_album_relations,
            library_artist_relations,
            library_start_genre_backfill,
            library_stop_genre_backfill,
            library_start_artist_resolve_backfill,
            library_start_ratings_backfill,
            library_stop_ratings_backfill,
            library_replaygain_set_scan_enabled,
            library_replaygain_set_playback_paused,
            library_replaygain_start_scan,
            library_replaygain_scan_status,
            kkbox_api,
            kkbox_get_stream_url,
            // TIDAL commands
            tidal_get_stored_auth,
            tidal_save_auth,
            tidal_logout,
            tidal_probe_auth,
            tidal_focus_login_window,
            tidal_login_with_window,
            tidal_silent_refresh,
            tidal_api,
            tidal_get_all_favorite_albums_normalized,
            tidal_get_all_favorite_tracks_normalized,
            tidal_get_album_normalized,
            tidal_search_normalized,
            tidal_get_stream_url,
            tidal_cache_track,
            tidal_cache_lookup,
            // Playback cache location & size limits
            commands::media_cache::media_cache_get,
            commands::media_cache::media_cache_pick_dir,
            commands::media_cache::media_cache_set_dir,
            commands::media_cache::media_cache_set_limit,
            // Auto-updater commands (GitHub Releases + SHA-256 verification)
            app_build_time,
            updater_check,
            updater_download_and_install,
            // Persistent Disk Artist Portrait Cache (20,000 LRU + local thumbnails)
            portrait_cache_load_all,
            portrait_cache_save,
            portrait_cache_mark_miss,
            portrait_cache_touch_many,
            portrait_cache_migrate_legacy,
            // AirPlay 1 (RAOP) Receiver commands
            airplay_receiver_start,
            airplay_receiver_stop,
            airplay_receiver_status,
            airplay_receiver_update_dsp,
            airplay_receiver_disconnect_client,
            airplay_receiver_set_volume_bypass,
            // DLNA MediaRenderer Receiver commands
            dlna_receiver_start,
            dlna_receiver_stop,
            dlna_receiver_status,
            dlna_receiver_disconnect_client,
            dlna_receiver_update_playback_state,
            dlna_receiver_cache_uri,
            // External Audio Input Capture commands
            audio_capture_list_devices,
            audio_capture_start,
            audio_capture_stop,
            audio_capture_status,
            audio_capture_update_dsp,
            audio_capture_route_airplay,
            audio_get_win_device_format,
            // Spotify Connect (Soloist + Process Loopback) commands
            spotify_connect_get_config,
            spotify_connect_set_config,
            spotify_connect_pick_binary,
            spotify_connect_list_outputs,
            spotify_connect_set_output,
            spotify_connect_start,
            spotify_connect_stop,
            spotify_connect_begin_stream,
            spotify_connect_set_gain,
            spotify_connect_end_stream,
            spotify_connect_status,
            spotify_connect_now_playing,
            spotify_connect_ctl,
            spotify_connect_resume_when_ready,
            // OpenSubsonic / Subsonic Media Server commands
            subsonic_get_status,
            subsonic_set_config,
            subsonic_regenerate_password,
            subsonic_update_dsp_profile,
            subsonic_tailscale_status,
            subsonic_tailscale_set_enabled,
            // Internet Radio commands
            radio_start,
            radio_stop,
            radio_status,
            radio_update_dsp,
            radio_route_airplay,
            radio_search_stations,
            radio_top_stations,
            // Podcast commands
            podcast_search,
            podcast_top_charts,
            podcast_fetch_feed,
            podcast_import_opml,
            podcast_export_opml,
            podcast_download_episode,
            podcast_delete_download,
            podcast_list_downloads,
        ])
        .build(tauri::generate_context!())
        .expect("error while building rooPlayer application")
        .run(|app, event| {
            // Clicking the Dock icon brings back the window that was closed to the menu bar
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { has_visible_windows, .. } = &event {
                if let Some(win) = app.get_webview_window("main") {
                    if !*has_visible_windows || !win.is_visible().unwrap_or(false) {
                        let _ = win.unminimize();
                        let _ = win.show();
                        let _ = win.set_focus();
                    }
                }
            }
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(sp) = app.try_state::<SpotifyConnectController>() {
                    sp.stop_process_only();
                }
                if let Some(cap) = app.try_state::<AudioCaptureController>() {
                    cap.stop();
                }
                if let Some(rad) = app.try_state::<RadioController>() {
                    rad.stop();
                }
                if let Some(rx) = app.try_state::<AirPlayReceiverController>() {
                    rx.stop();
                }
                if let Some(drx) = app.try_state::<DlnaReceiverController>() {
                    drx.stop();
                }
                if let Some(lib) = app.try_state::<LibraryState>() {
                    lib.folder_scan.cancel_current();
                    lib.rg_scan.cancel_current();
                    lib.credits_scan_generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                if let Some(en) = app.try_state::<std::sync::Arc<EnrichControlState>>() {
                    en.cancel_all();
                }
                if let Some(id) = app.try_state::<std::sync::Arc<IdentifyControl>>() {
                    id.cancel();
                }
                if let Some(pc) = app.try_state::<Arc<PortraitCacheState>>() {
                    pc.flush_if_dirty();
                }
                if let Some(ts) = app.try_state::<TidalState>() {
                    ts.flush_api_cache_if_dirty();
                }
                app_log::end_session();
                std::process::exit(0);
            }
        });
}
