use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};
use roo_dlna::{
    discover_dlna_devices, get_dlna_diag_logs, get_passive_listener_status,
    list_local_ipv4_interfaces, probe_device_ip, probe_known_devices, push_dlna_diag,
    spawn_ssdp_notify_listener, DlnaDevice, DlnaManager, PlayTicket, SsdpNotifyEvent,
};
use roo_airplay::{discover_airplay_devices, AirPlayDevice, AirPlayManager};
use roo_hqp::HqpManager;
use roo_slimproto::SlimManager;
use roo_streamer::StreamChange;
use super::{hqplayer, slimproto};

fn dlna_device_to_unified_json(dev: &DlnaDevice) -> Option<serde_json::Value> {
    let mut val = serde_json::to_value(dev).ok()?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("protocol".to_string(), serde_json::json!("dlna"));
    }
    Some(val)
}

pub fn dlna_diag_log_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rooPlayer")
        .join("dlna_discovery.log")
}

pub fn persist_dlna_diag_log() {
    let path = dlna_diag_log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let interfaces = list_local_ipv4_interfaces()
        .into_iter()
        .map(|ip| ip.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let header = format!(
        "=== rooPlayer DLNA/UPnP Diagnostics ===\nInterfaces: {}\nPassive SSDP: {}\n---\n",
        if interfaces.is_empty() { "none".to_string() } else { interfaces },
        get_passive_listener_status()
    );
    let body = get_dlna_diag_logs().join("\n");
    let _ = std::fs::write(&path, format!("{}{}\n", header, body));
}

pub fn start_ssdp_notify_background(app: AppHandle) {
    let app_handle = app.clone();
    spawn_ssdp_notify_listener(move |event| {
        let mgr = app_handle.state::<DlnaManager>();
        let ap = app_handle.state::<AirPlayManager>();
        let mut changed = false;
        match event {
            SsdpNotifyEvent::Alive(dev) => {
                remember_dlna_device(&dev);
                let mut list = mgr.get_devices();
                if let Some(existing) = list.iter_mut().find(|d| d.id == dev.id) {
                    if existing.location != dev.location
                        || existing.av_transport_url != dev.av_transport_url
                        || existing.name != dev.name
                    {
                        *existing = dev;
                        changed = true;
                    }
                } else {
                    list.push(dev);
                    changed = true;
                }
                if changed {
                    mgr.set_devices(list);
                }
            }
            SsdpNotifyEvent::ByeBye { usn } => {
                let mut list = mgr.get_devices();
                let before = list.len();
                list.retain(|d| {
                    if d.id.is_empty() {
                        true
                    } else {
                        !(usn == d.id || usn.starts_with(&format!("{}::", d.id)))
                    }
                });
                if list.len() != before {
                    mgr.set_devices(list);
                    changed = true;
                }
            }
        }
        persist_dlna_diag_log();
        if changed {
            emit_merged_devices(&app_handle, &mgr, &ap);
        }
    });
}

fn resolve_airplay_display_name(
    ap: &AirPlayDevice,
    dlna_name_by_ip: &std::collections::HashMap<String, String>,
) -> String {
    let ap_name = ap.name.trim();
    if let Some(dlna_name) = dlna_name_by_ip.get(&ap.ip) {
        let dn = dlna_name.trim();
        if !dn.is_empty() && dn.len() > ap_name.len() {
            let dn_lower = dn.to_lowercase();
            let ap_lower = ap_name.to_lowercase();
            if ap_lower.is_empty() || dn_lower.contains(&ap_lower) {
                return dn.to_string();
            }
        }
    }
    ap_name.to_string()
}

fn airplay_to_unified_json(
    dev: &AirPlayDevice,
    dlna_name_by_ip: &std::collections::HashMap<String, String>,
) -> serde_json::Value {
    let display_name = resolve_airplay_display_name(dev, dlna_name_by_ip);
    serde_json::json!({
        "id": dev.id,
        "name": display_name,
        "model": dev.model,
        "ip": dev.ip,
        "port": dev.port,
        "protocol": "airplay",
        "deviceCategory": "airplay",
        "isLocal": false,
        "supportsUnencrypted": dev.supports_unencrypted,
        "requiresPassword": dev.requires_password,
    })
}

const ROONAA_DLNA_ID: &str = "uuid:726f6f4e-4100-5000-8000-";

/// A rooNAA also answers as a DLNA device. Its DLNA id ends in the MAC address that its Roo Bridge
/// entry is named after.
fn is_same_roona(dlna_id: &str, slim_id: &str) -> bool {
    let mac: String = slim_id.trim_start_matches(roo_slimproto::DEVICE_PREFIX).split(':').collect();
    dlna_id.strip_prefix(ROONAA_DLNA_ID).is_some_and(|id| id.eq_ignore_ascii_case(&mac))
}

pub fn merged_devices_json(
    dlna: &DlnaManager,
    airplay: &AirPlayManager,
    slim: &SlimManager,
    hqp: &HqpManager,
) -> Vec<serde_json::Value> {
    let dlna_devs = dlna.get_devices();
    let mut dlna_name_by_ip: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for kd in load_known_dlna_devices() {
        if !kd.ip.is_empty() && !kd.name.trim().is_empty() {
            dlna_name_by_ip.insert(kd.ip, kd.name);
        }
    }
    for d in &dlna_devs {
        if !d.ip.is_empty() && !d.name.trim().is_empty() {
            dlna_name_by_ip.insert(d.ip.clone(), d.name.clone());
        }
    }

    // Roo Bridge is the better way to a rooNAA, so it is asked for that at its DLNA address
    for d in dlna_devs.iter().filter(|d| d.id.starts_with(ROONAA_DLNA_ID)) {
        if let Ok(ip) = d.ip.parse() {
            roo_bridge::notice(ip);
        }
    }

    let local_ip_addrs = list_local_ipv4_interfaces();
    let mut out: Vec<serde_json::Value> = dlna_devs
        .into_iter()
        .filter(|d| !roo_dlna::is_self_rooplayer_dlna_renderer(&d.id, &d.location, &local_ip_addrs))
        .filter(|d| !slim.devices().iter().any(|s| s.bridge && is_same_roona(&d.id, &s.id)))
        .filter_map(|d| dlna_device_to_unified_json(&d))
        .collect();

    let local_ips: std::collections::HashSet<String> = local_ip_addrs
        .into_iter()
        .map(|ip| ip.to_string())
        .chain(std::iter::once("127.0.0.1".to_string()))
        .collect();

    for ap in airplay.get_devices() {
        if local_ips.contains(&ap.ip) && ap.model.eq_ignore_ascii_case("rooPlayer1,1") {
            continue;
        }
        out.push(airplay_to_unified_json(&ap, &dlna_name_by_ip));
    }
    out.extend(slim.devices().iter().map(slimproto::unified_json));
    out.extend(hqplayer::unified_json(hqp));
    out
}

pub fn emit_merged_devices(app: &AppHandle, dlna: &DlnaManager, airplay: &AirPlayManager) {
    let merged = merged_devices_json(dlna, airplay, &app.state::<SlimManager>(), &app.state::<HqpManager>());
    let _ = app.emit("dlna:devicesChanged", &merged);
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct KnownDlnaDevice {
    pub id: String,
    pub name: String,
    pub ip: String,
    pub location: String,
    pub last_used: u64,
    #[serde(default)]
    pub manual: bool,
    #[serde(default)]
    pub probe_target: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct KnownAirPlayDevice {
    pub id: String,
    pub name: String,
    pub model: String,
    pub ip: String,
    pub port: u16,
    #[serde(default = "default_true")]
    pub supports_unencrypted: bool,
    #[serde(default)]
    pub requires_password: bool,
    pub last_seen: u64,
}

fn default_true() -> bool {
    true
}

fn known_devices_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rooPlayer")
        .join("dlna_known_devices.json")
}

fn known_airplay_path() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("rooPlayer")
        .join("airplay_known_devices.json")
}

pub fn load_known_dlna_devices() -> Vec<KnownDlnaDevice> {
    let path = known_devices_path();
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn load_known_airplay_devices() -> Vec<KnownAirPlayDevice> {
    let path = known_airplay_path();
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_known_dlna_devices(list: &[KnownDlnaDevice]) {
    let path = known_devices_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(list) {
        let _ = std::fs::write(&path, json);
    }
}

pub fn load_manual_dlna_targets() -> Vec<KnownDlnaDevice> {
    load_known_dlna_devices()
        .into_iter()
        .filter(|k| k.manual)
        .collect()
}

fn remember_dlna_devices_inner(devs: &[DlnaDevice], manual_probe_target: Option<&str>) {
    if devs.is_empty() {
        return;
    }
    let mut list = load_known_dlna_devices();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    for dev in devs {
        if dev.location.is_empty() && dev.ip.is_empty() {
            continue;
        }
        let mut is_manual = manual_probe_target.is_some();
        let mut saved_target = manual_probe_target.unwrap_or("").trim().to_string();

        // Preserve existing manual flag & target when refreshed via SSDP/warm-probe
        for prev in &list {
            let same = prev.id == dev.id
                || (!dev.ip.is_empty() && prev.ip == dev.ip && prev.name == dev.name);
            if same && prev.manual {
                is_manual = true;
                if saved_target.is_empty() && !prev.probe_target.is_empty() {
                    saved_target = prev.probe_target.clone();
                }
            }
        }
        if is_manual && saved_target.is_empty() {
            saved_target = if !dev.ip.is_empty() {
                dev.ip.clone()
            } else {
                dev.location.clone()
            };
        }

        list.retain(|k| k.id != dev.id && !(k.ip == dev.ip && !dev.ip.is_empty() && k.name == dev.name));
        list.insert(
            0,
            KnownDlnaDevice {
                id: dev.id.clone(),
                name: dev.name.clone(),
                ip: dev.ip.clone(),
                location: dev.location.clone(),
                last_used: now,
                manual: is_manual,
                probe_target: saved_target,
            },
        );
    }
    list.truncate(24);
    save_known_dlna_devices(&list);
}

pub fn remember_dlna_devices(devs: &[DlnaDevice]) {
    remember_dlna_devices_inner(devs, None);
}

pub fn remember_dlna_device(dev: &DlnaDevice) {
    remember_dlna_devices_inner(std::slice::from_ref(dev), None);
}

pub fn remember_manual_dlna_device(dev: &DlnaDevice, probe_target: &str) {
    remember_dlna_devices_inner(std::slice::from_ref(dev), Some(probe_target));
}

pub fn remember_airplay_devices(devs: &[AirPlayDevice]) {
    if devs.is_empty() {
        return;
    }
    let path = known_airplay_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut list = load_known_airplay_devices();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    for dev in devs {
        if dev.ip.is_empty() || dev.port == 0 {
            continue;
        }
        list.retain(|k| k.id != dev.id && !(k.ip == dev.ip && k.port == dev.port));
        list.insert(
            0,
            KnownAirPlayDevice {
                id: dev.id.clone(),
                name: dev.name.clone(),
                model: dev.model.clone(),
                ip: dev.ip.clone(),
                port: dev.port,
                supports_unencrypted: dev.supports_unencrypted,
                requires_password: dev.requires_password,
                last_seen: now,
            },
        );
    }
    list.truncate(24);

    if let Ok(json) = serde_json::to_string_pretty(&list) {
        let _ = std::fs::write(&path, json);
    }
}

/// Fast warm-probe of remembered DLNA devices (< 100ms for online devices).
pub async fn warm_probe_known_dlna(manager: &DlnaManager) -> Vec<DlnaDevice> {
    let known = load_known_dlna_devices();
    if known.is_empty() {
        return Vec::new();
    }
    let pairs: Vec<(String, String)> = known
        .into_iter()
        .map(|k| {
            let fallback_target = if !k.probe_target.is_empty() {
                k.probe_target
            } else {
                k.ip
            };
            (k.location, fallback_target)
        })
        .collect();
    let found = probe_known_devices(&pairs).await;
    if !found.is_empty() {
        let mut merged = manager.get_devices();
        for dev in &found {
            if let Some(existing) = merged.iter_mut().find(|d| d.id == dev.id) {
                *existing = dev.clone();
            } else {
                merged.push(dev.clone());
            }
        }
        manager.set_devices(merged);
    }
    found
}

/// Fast parallel TCP reachability warm-probe of remembered AirPlay devices (< 50ms on LAN).
pub async fn warm_probe_known_airplay(airplay: &AirPlayManager) -> Vec<AirPlayDevice> {
    let known = load_known_airplay_devices();
    if known.is_empty() {
        return Vec::new();
    }
    let mut handles = Vec::with_capacity(known.len());
    for k in known {
        handles.push(tokio::spawn(async move {
            let addr = format!("{}:{}", k.ip, k.port);
            let ok = tokio::time::timeout(
                std::time::Duration::from_millis(300),
                tokio::net::TcpStream::connect(&addr),
            )
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
            if ok {
                Some(AirPlayDevice {
                    id: k.id,
                    name: k.name,
                    model: k.model,
                    ip: k.ip,
                    port: k.port,
                    protocol: "airplay".to_string(),
                    supports_unencrypted: k.supports_unencrypted,
                    requires_password: k.requires_password,
                })
            } else {
                None
            }
        }));
    }

    let mut found = Vec::new();
    for h in handles {
        if let Ok(Some(dev)) = h.await {
            found.push(dev);
        }
    }
    if !found.is_empty() {
        let mut merged = airplay.get_devices();
        for dev in &found {
            if let Some(existing) = merged.iter_mut().find(|d| d.id == dev.id) {
                *existing = dev.clone();
            } else {
                merged.push(dev.clone());
            }
        }
        airplay.set_devices(merged);
    }
    found
}

/// Concurrent Phase-1 warm-probe of all remembered DLNA & AirPlay devices, emitting immediately.
pub async fn warm_probe_all_known(
    app: &AppHandle,
    manager: &DlnaManager,
    airplay: &AirPlayManager,
) -> (Vec<DlnaDevice>, Vec<AirPlayDevice>) {
    let (dlna_found, ap_found) = tokio::join!(
        warm_probe_known_dlna(manager),
        warm_probe_known_airplay(airplay)
    );
    if !dlna_found.is_empty() || !ap_found.is_empty() {
        emit_merged_devices(app, manager, airplay);
    }
    (dlna_found, ap_found)
}

pub fn resolve_local_ip_for_target(target_host_or_ip: &str) -> String {
    let host = if let Ok(url) = reqwest::Url::parse(target_host_or_ip) {
        url.host_str().unwrap_or(target_host_or_ip).to_string()
    } else if let Some((h, _)) = target_host_or_ip.split_once(':') {
        h.to_string()
    } else {
        target_host_or_ip.to_string()
    };

    if !host.is_empty() && host != "127.0.0.1" && host != "localhost" {
        if let Ok(socket) = std::net::UdpSocket::bind("0.0.0.0:0") {
            let target_sock = format!("{}:1900", host);
            if socket.connect(&target_sock).is_ok() {
                if let Ok(addr) = socket.local_addr() {
                    let ip = addr.ip();
                    if !ip.is_loopback() && !ip.is_unspecified() {
                        return ip.to_string();
                    }
                }
            }
        }
    }

    // Secondary fallback: probe towards a common reachable address
    if let Ok(socket) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if socket.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = socket.local_addr() {
                let ip = addr.ip();
                if !ip.is_loopback() && !ip.is_unspecified() {
                    return ip.to_string();
                }
            }
        }
    }

    "127.0.0.1".to_string()
}

#[tauri::command]
pub async fn dlna_get_devices(
    manager: State<'_, DlnaManager>,
    airplay: State<'_, AirPlayManager>,
    slim: State<'_, SlimManager>,
    hqp: State<'_, HqpManager>,
) -> Result<Vec<serde_json::Value>, String> {
    Ok(merged_devices_json(&manager, &airplay, &slim, &hqp))
}

#[tauri::command]
pub async fn dlna_scan(
    app: AppHandle,
    manager: State<'_, DlnaManager>,
    airplay: State<'_, AirPlayManager>,
    slim: State<'_, SlimManager>,
    hqp: State<'_, HqpManager>,
) -> Result<Vec<serde_json::Value>, String> {
    // Phase 1 (< 100ms): Instantly warm-probe all remembered DLNA & AirPlay addresses in parallel
    let (fast_dlna, fast_ap) = warm_probe_all_known(&app, &manager, &airplay).await;

    // Phase 2: Concurrent SSDP (DLNA) + mDNS (AirPlay) multicast discovery for new/DHCP-changed devices
    let (ssdp_res, ap_res) = tokio::join!(
        discover_dlna_devices(3),
        tokio::task::spawn_blocking(|| discover_airplay_devices(1200))
    );
    let ssdp_found = ssdp_res.unwrap_or_default();
    let ap_found = ap_res.unwrap_or_default();

    let mut merged_dlna: std::collections::HashMap<String, DlnaDevice> = std::collections::HashMap::new();
    for dev in fast_dlna {
        merged_dlna.insert(dev.id.clone(), dev);
    }
    for dev in ssdp_found {
        merged_dlna.insert(dev.id.clone(), dev);
    }

    let mut merged_ap: std::collections::HashMap<String, AirPlayDevice> = std::collections::HashMap::new();
    for dev in fast_ap {
        merged_ap.insert(dev.id.clone(), dev);
    }
    for dev in ap_found {
        merged_ap.insert(dev.id.clone(), dev);
    }

    let dlna_devices: Vec<DlnaDevice> = merged_dlna.into_values().collect();
    let ap_devices: Vec<AirPlayDevice> = merged_ap.into_values().collect();

    // Persist ALL discovered DLNA & AirPlay addresses so future startups & scans resolve in < 100ms
    remember_dlna_devices(&dlna_devices);
    remember_airplay_devices(&ap_devices);

    manager.set_devices(dlna_devices);
    airplay.set_devices(ap_devices);
    persist_dlna_diag_log();

    let all_devices = merged_devices_json(&manager, &airplay, &slim, &hqp);
    let _ = app.emit("dlna:devicesChanged", &all_devices);
    Ok(all_devices)
}

#[tauri::command]
pub async fn dlna_probe_ip(
    app: AppHandle,
    manager: State<'_, DlnaManager>,
    airplay: State<'_, AirPlayManager>,
    slim: State<'_, SlimManager>,
    hqp: State<'_, HqpManager>,
    ip: String,
) -> Result<serde_json::Value, String> {
    let trimmed = ip.trim().to_string();
    push_dlna_diag("INFO", format!("Manual IP probe requested for '{}'", trimmed));
    match probe_device_ip(&trimmed).await {
        Ok(dev) => {
            remember_manual_dlna_device(&dev, &trimmed);
            let mut list = manager.get_devices();
            if let Some(existing) = list.iter_mut().find(|d| d.id == dev.id) {
                *existing = dev.clone();
            } else {
                list.push(dev.clone());
            }
            manager.set_devices(list);
            persist_dlna_diag_log();

            let all_devices = merged_devices_json(&manager, &airplay, &slim, &hqp);
            let _ = app.emit("dlna:devicesChanged", &all_devices);
            let unified_dev = dlna_device_to_unified_json(&dev)
                .unwrap_or_else(|| serde_json::json!(dev));

            Ok(serde_json::json!({
                "success": true,
                "device": unified_dev,
                "devices": all_devices,
                "manualTargets": load_manual_dlna_targets(),
                "diagnostics": get_dlna_diag_logs(),
            }))
        }
        Err(e) => {
            push_dlna_diag("WARN", format!("Manual IP probe failed for '{}': {}", trimmed, e));
            persist_dlna_diag_log();
            Ok(serde_json::json!({
                "success": false,
                "error": e.to_string(),
                "manualTargets": load_manual_dlna_targets(),
                "diagnostics": get_dlna_diag_logs(),
            }))
        }
    }
}

#[tauri::command]
pub async fn dlna_get_manual_targets() -> Result<Vec<KnownDlnaDevice>, String> {
    Ok(load_manual_dlna_targets())
}

#[tauri::command]
pub async fn dlna_remove_manual_target(target: String) -> Result<Vec<KnownDlnaDevice>, String> {
    let t = target.trim();
    let mut list = load_known_dlna_devices();
    for k in &mut list {
        if k.id == t || k.probe_target == t || k.ip == t || k.location == t {
            k.manual = false;
        }
    }
    save_known_dlna_devices(&list);
    Ok(load_manual_dlna_targets())
}

#[tauri::command]
pub async fn dlna_get_diagnostics() -> Result<serde_json::Value, String> {
    persist_dlna_diag_log();
    let interfaces: Vec<String> = list_local_ipv4_interfaces()
        .into_iter()
        .map(|ip| ip.to_string())
        .collect();
    let known = load_known_dlna_devices();
    Ok(serde_json::json!({
        "interfaces": interfaces,
        "passiveListener": get_passive_listener_status(),
        "knownDevices": known,
        "logs": get_dlna_diag_logs(),
        "logPath": dlna_diag_log_path().to_string_lossy().to_string(),
    }))
}

#[tauri::command]
pub async fn dlna_select_device(
    manager: State<'_, DlnaManager>,
    airplay: State<'_, AirPlayManager>,
    slim: State<'_, SlimManager>,
    hqp: State<'_, HqpManager>,
    device_id: String,
) -> Result<bool, String> {
    if device_id.starts_with("airplay:") {
        let _ = manager.select_device("local");
        return Ok(airplay.get_device(&device_id).is_some());
    }
    if HqpManager::is_hqp_id(&device_id) {
        let _ = manager.select_device("local");
        return Ok(hqp.product().is_some());
    }
    if SlimManager::is_slim_id(&device_id) {
        let _ = manager.select_device("local");
        return Ok(slim.device(&device_id).is_some());
    }
    let ok = manager.select_device(&device_id);
    if ok {
        if let Some(dev) = manager.get_devices().into_iter().find(|d| d.id == device_id) {
            remember_dlna_device(&dev);
        }
    }
    Ok(ok)
}

static TOKEN_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(super) struct DlnaDspPlan {
    dsd_hz: Option<u32>,
    pub(super) pcm_hz: Option<u32>,
    pcm_bits: Option<u16>,
    pub(super) is_dsd: bool,
    pub(super) track_sample_rate: u32,
    stream_filename: &'static str,
    pub(super) is_direct_dsd: bool,
    direct_mime: &'static str,
    pub(super) opts: roo_streamer::DspStreamOptions,
}

impl DlnaDspPlan {
    fn is_dsd_48k(&self) -> bool {
        self.is_dsd && !self.is_direct_dsd && self.opts.dsd_48k == Some(true)
    }
}

pub(super) fn resolve_dlna_dsp_plan(
    file_path: &str,
    track: &serde_json::Value,
    dsp_options: &Option<serde_json::Value>,
    start_sec: f64,
) -> DlnaDspPlan {
    let (target_rate, dsd_mode, dsd_order, filter_phase, peq_json, conv_json, dither, dop, dsd_48k) =
        if let Some(opts) = dsp_options {
            let rate = opts.get("sampleRate").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let dsd_m = opts.get("dsdMode").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let dsd_o = opts.get("dsdOrder").and_then(|v| v.as_u64()).unwrap_or(5) as u8;
            let phase = opts.get("filterPhase").and_then(|v| v.as_str()).unwrap_or("linear").to_string();
            let peq = opts
                .get("peq")
                .filter(|v| !v.is_null())
                .map(|v| if let Some(s) = v.as_str() { s.trim().to_string() } else { v.to_string() })
                .filter(|s| !s.is_empty() && s != "null" && s.contains("\"enabled\":true"))
                .unwrap_or_default();
            let conv = opts
                .get("conv")
                .filter(|v| !v.is_null())
                .map(|v| if let Some(s) = v.as_str() { s.trim().to_string() } else { v.to_string() })
                .filter(|s| !s.is_empty() && s != "null" && s.contains("\"enabled\":true"))
                .unwrap_or_default();
            let dith = opts.get("dither").and_then(|v| v.as_str()).map(|s| s.to_string());
            let dop_flag = opts.get("dop").and_then(|v| v.as_bool()).unwrap_or(false);
            let dsd48_flag = opts.get("dsd48k").and_then(|v| v.as_bool()).unwrap_or(false);
            (rate, dsd_m, dsd_o, phase, peq, conv, dith, dop_flag, dsd48_flag)
        } else {
            (0, String::new(), 5, "linear".to_string(), String::new(), String::new(), None, false, false)
        };
    let gain_db: Option<f64> = dsp_options
        .as_ref()
        .and_then(|o| o.get("gainDb"))
        .and_then(|v| v.as_f64())
        .filter(|g| g.is_finite() && g.abs() >= 1e-4);
    let dsp_extra_json: Option<String> = dsp_options
        .as_ref()
        .and_then(|o| o.get("dspExtra").or_else(|| o.get("dspExtraJson")))
        .and_then(|v| if v.is_string() { v.as_str().map(|s| s.to_string()) } else if v.is_object() { Some(v.to_string()) } else { None })
        .filter(|s| !s.trim().is_empty() && s.trim() != "null");
    let has_extra_active = dsp_extra_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<roo_streamer::DspExtraConfig>(s).ok())
        .map(|c| c.has_effects())
        .unwrap_or(false);
    let pcm_bits: Option<u16> = dsp_options
        .as_ref()
        .and_then(|o| o.get("pcmBits").or_else(|| o.get("bits")))
        .and_then(|v| v.as_u64())
        .map(|b| if b == 32 { 32 } else if b == 16 { 16 } else { 24 })
        .or_else(|| {
            track
                .get("bitDepth")
                .or_else(|| track.get("bitsPerSample"))
                .and_then(|v| v.as_u64())
                .map(|b| if b == 32 { 32 } else if b == 16 { 16 } else { 24 })
        });

    let lower_fp = file_path.to_lowercase();
    let is_native_dsf = lower_fp.ends_with(".dsf");
    let is_native_dff = lower_fp.ends_with(".dff");
    let is_native_dsd = is_native_dsf || is_native_dff;
    let is_dsd_upsample = !dsd_mode.is_empty();
    let use_dop = dop && (is_dsd_upsample || is_native_dsd);
    let is_direct_dsd = is_native_dsd
        && !is_dsd_upsample
        && !use_dop
        && peq_json.is_empty()
        && conv_json.is_empty()
        && gain_db.is_none()
        && !has_extra_active;
    // A DSD file that is processed without DSD upsampling or DoP leaves the engine as PCM
    let is_dsd = is_dsd_upsample || is_direct_dsd || use_dop;
    let track_sample_rate = track.get("sampleRate").and_then(|v| v.as_u64()).unwrap_or(44100) as u32;
    let use_dsd_48k = dsd_48k && !use_dop && (track_sample_rate % 48_000 == 0);

    // The player passes the DSD bit rate when no PCM rate was chosen; PCM keeps the decimated rate then
    let (target_rate, pcm_source_rate) = if is_native_dsd {
        let rate = if target_rate >= 2_822_400 { 0 } else { target_rate };
        (rate, roo_decoder::DsdToPcmDecimator::new(track_sample_rate).out_rate)
    } else {
        (target_rate, track_sample_rate)
    };

    let dsd_hz: Option<u32> = if use_dop {
        None
    } else if is_dsd_upsample {
        Some(roo_dsp::get_dsd_rate_for_family(&dsd_mode, use_dsd_48k))
    } else if is_direct_dsd {
        Some(if track_sample_rate > 0 { track_sample_rate } else { 2822400 })
    } else {
        None
    };
    let pcm_hz: Option<u32> = if use_dop {
        Some(176400)
    } else if !is_dsd {
        let hz = if target_rate > 0 { target_rate } else { pcm_source_rate };
        if hz > 0 { Some(hz) } else { None }
    } else {
        None
    };
    let wants_dff = dsp_extra_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .and_then(|v| v.get("dsdWire").and_then(|w| w.as_str()).map(|s| s.eq_ignore_ascii_case("dff")))
        .unwrap_or(false);
    let stream_filename = if is_dsd && !use_dop {
        if (is_native_dff && !is_dsd_upsample) || (is_dsd_upsample && wants_dff) {
            "audio.dff"
        } else {
            "audio.dsf"
        }
    } else {
        "audio.wav"
    };
    let direct_mime = if is_native_dff { "audio/x-dff" } else { "audio/x-dsf" };

    let opts = roo_streamer::DspStreamOptions {
        file_path: file_path.to_string(),
        start_sec,
        target_rate,
        dsd_mode: if use_dop {
            Some("dsd64".to_string())
        } else if dsd_mode.is_empty() {
            None
        } else {
            Some(dsd_mode)
        },
        dsd_order,
        filter_phase,
        peq_json: if peq_json.is_empty() { None } else { Some(peq_json) },
        conv_json: if conv_json.is_empty() { None } else { Some(conv_json) },
        dop: Some(use_dop),
        dsd_48k: Some(use_dsd_48k),
        dither,
        gain_db,
        pcm_bits,
        gapless: None,
        dsp_extra_json,
    };

    DlnaDspPlan {
        dsd_hz,
        pcm_hz,
        pcm_bits,
        is_dsd,
        track_sample_rate,
        stream_filename,
        is_direct_dsd,
        direct_mime,
        opts,
    }
}

/// The player's DSP options for a file that goes to an AirPlay device, whose format is fixed.
fn airplay_dsp_options(file_path: &str, start_sec: f64, options: Option<&serde_json::Value>) -> roo_streamer::DspStreamOptions {
    let json = |key: &str| options.and_then(|o| o.get(key)).filter(|v| !v.is_null()).map(|v| v.to_string());
    roo_streamer::DspStreamOptions {
        file_path: file_path.to_string(),
        start_sec,
        target_rate: 0,
        dsd_mode: None,
        dsd_order: 5,
        filter_phase: String::new(),
        peq_json: json("peq"),
        conv_json: json("conv"),
        dop: None,
        dsd_48k: None,
        dither: None,
        gain_db: options.and_then(|o| o.get("gainDb")).and_then(|v| v.as_f64()),
        pcm_bits: None,
        gapless: None,
        dsp_extra_json: json("dspExtra"),
    }
}

/// Where the stream of a device lies in its track. A processed stream begins at the position that was
/// asked for, so the device counts from there.
#[derive(Default)]
struct StreamClock {
    begins_at: f64,
    /// Up to here the stream still has the DSP settings of before the last change.
    outdated_until: f64,
    /// A position that the stream does not have, chosen while paused. It is built when playback goes on.
    resume_at: Option<f64>,
}

struct DlnaStream {
    token: String,
    clock: Arc<Mutex<StreamClock>>,
    track: serde_json::Value,
    dsp_options: Option<serde_json::Value>,
    /// The device refused the format that was asked for and plays another one
    fallback: bool,
    /// Token, track and options of the stream that follows without a gap
    next: Option<(String, serde_json::Value, Option<serde_json::Value>)>,
}

impl DlnaStream {
    /// The device plays `token`. Goes over to the next track if that is the one.
    fn follow(&mut self, token: &str) {
        if self.token != token {
            if let Some((token, track, dsp_options)) = self.next.take_if(|(next, ..)| next == token) {
                *self = DlnaStream { token, clock: self.clock.clone(), track, dsp_options, fallback: false, next: None };
            }
        }
    }
}

/// Devices that took DSD of the 44.1 kHz family after they had refused that of the 48 kHz family
static REFUSES_DSD_48K: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

fn with_dsd_44k(mut options: Option<serde_json::Value>) -> Option<serde_json::Value> {
    if let Some(o) = options.as_mut().and_then(|o| o.as_object_mut()) {
        o.insert("dsd48k".to_string(), serde_json::json!(false));
    }
    options
}

static PROBED_DSD_WIRE: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);
static DEVICE_DSD_WIRE_PREF: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

fn infer_dsd_wire_from_sink(sink: &str) -> (bool, bool, Option<&'static str>) {
    let lower = sink.to_ascii_lowercase();
    let has_dsf = lower.contains("audio/x-dsf") || lower.contains("audio/dsf");
    let has_dff = lower.contains("audio/x-dff") || lower.contains("audio/dff");
    let rec = match (has_dsf, has_dff) {
        (false, true) => Some("dff"),
        (true, false) => Some("dsf"),
        _ => None,
    };
    (has_dsf, has_dff, rec)
}

fn heuristic_prefers_dff(manager: &DlnaManager, device_id: &str) -> bool {
    manager.get_devices().into_iter().any(|d| {
        if d.id != device_id {
            return false;
        }
        let mfr = d.manufacturer.to_ascii_lowercase();
        let name = d.name.to_ascii_lowercase();
        let model = d.model.to_ascii_lowercase();
        mfr.contains("aurender")
            || name.contains("aurender")
            || model.contains("upmpd")
            || name.contains("mpd")
    })
}

/// Resolve whether a DLNA device should receive DSDIFF (`.dff`) or Sony DSF (`.dsf`):
/// 1) Explicit per-device user override (`"dff"` / `"dsf"`) wins;
/// 2) Cached `ConnectionManager:GetProtocolInfo` single-format probe result;
/// 3) Known-renderer heuristic (Aurender / MPD → DFF, others → DSF).
fn device_prefers_dff(manager: &DlnaManager, device_id: &str) -> bool {
    if let Some(pref) = DEVICE_DSD_WIRE_PREF.lock().unwrap().get(device_id) {
        if pref.eq_ignore_ascii_case("dff") {
            return true;
        }
        if pref.eq_ignore_ascii_case("dsf") {
            return false;
        }
    }
    if let Some(probed) = PROBED_DSD_WIRE.lock().unwrap().get(device_id) {
        if probed.eq_ignore_ascii_case("dff") {
            return true;
        }
        if probed.eq_ignore_ascii_case("dsf") {
            return false;
        }
    }
    heuristic_prefers_dff(manager, device_id)
}

fn with_dsd_wire(options: Option<serde_json::Value>, wire: &str) -> Option<serde_json::Value> {
    let mut opts = options?;
    if let Some(o) = opts.as_object_mut() {
        let mut extra = match o.get("dspExtra") {
            Some(serde_json::Value::Object(m)) => m.clone(),
            Some(serde_json::Value::String(s)) => serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(s).unwrap_or_default(),
            _ => serde_json::Map::new(),
        };
        // Respect explicit user choice already present in dspExtra ("dsf" / "dff")
        let explicit = extra
            .get("dsdWire")
            .and_then(|v| v.as_str())
            .map(|s| s.to_ascii_lowercase());
        if explicit.as_deref() != Some("dsf") && explicit.as_deref() != Some("dff") {
            extra.insert("dsdWire".to_string(), serde_json::json!(wire));
        }
        o.insert("dspExtra".to_string(), serde_json::Value::Object(extra));
    }
    Some(opts)
}

/// The options without what this device has refused, plus renderer-specific wire quirks.
fn options_for_device(
    manager: &DlnaManager,
    device_id: &str,
    options: &Option<serde_json::Value>,
) -> Option<serde_json::Value> {
    let mut refuses = REFUSES_DSD_48K.lock().unwrap();
    if options.as_ref().and_then(|o| o.get("dsd48k")).and_then(|v| v.as_bool()) == Some(false) {
        refuses.remove(device_id);
    }
    let out = match refuses.contains(device_id) {
        true => with_dsd_44k(options.clone()),
        false => options.clone(),
    };
    let wire = if device_prefers_dff(manager, device_id) { "dff" } else { "dsf" };
    with_dsd_wire(out, wire)
}

/// Probe a DLNA device's `ConnectionManager:GetProtocolInfo` `<Sink>` to detect DSD wire support.
#[tauri::command]
pub async fn dlna_probe_dsd_wire(
    manager: State<'_, DlnaManager>,
    device_id: String,
) -> Result<serde_json::Value, String> {
    let heur = if heuristic_prefers_dff(&manager, &device_id) { "dff" } else { "dsf" };
    match manager.get_protocol_info(&device_id).await {
        Ok(sink) => {
            let (has_dsf, has_dff, inferred) = infer_dsd_wire_from_sink(&sink);
            if let Some(rec) = inferred {
                PROBED_DSD_WIRE.lock().unwrap().insert(device_id.clone(), rec.to_string());
                Ok(serde_json::json!({
                    "ok": true,
                    "recommended": rec,
                    "source": "protocol_info",
                    "sinkHasDsf": has_dsf,
                    "sinkHasDff": has_dff,
                }))
            } else {
                PROBED_DSD_WIRE.lock().unwrap().remove(&device_id);
                Ok(serde_json::json!({
                    "ok": true,
                    "recommended": heur,
                    "source": "heuristic",
                    "sinkHasDsf": has_dsf,
                    "sinkHasDff": has_dff,
                }))
            }
        }
        Err(e) => Ok(serde_json::json!({
            "ok": false,
            "recommended": heur,
            "source": "heuristic",
            "sinkHasDsf": false,
            "sinkHasDff": false,
            "error": e.to_string(),
        })),
    }
}

/// Persist the user's per-device DSD wire preference (`"auto"` | `"dsf"` | `"dff"`) in backend state
/// so both file playback and live streams (Spotify / AirPlay / Radio) honor it immediately.
#[tauri::command]
pub fn dlna_set_dsd_wire(device_id: String, mode: String) -> Result<serde_json::Value, String> {
    let normalized = match mode.trim().to_ascii_lowercase().as_str() {
        "dff" => "dff",
        "dsf" => "dsf",
        _ => "auto",
    };
    let mut map = DEVICE_DSD_WIRE_PREF.lock().unwrap();
    if normalized == "auto" {
        map.remove(&device_id);
    } else {
        map.insert(device_id, normalized.to_string());
    }
    Ok(serde_json::json!({ "ok": true, "mode": normalized }))
}

/// Play a gentle 2-second -20 dBFS 440 Hz DSD test tone in either `.dsf` or `.dff` to let the user
/// verify by ear which wire format the DLNA renderer plays cleanly without noise.
#[tauri::command]
pub async fn dlna_test_dsd_wire(
    manager: State<'_, DlnaManager>,
    device_id: String,
    wire: String,
    dsd_mode: Option<String>,
) -> Result<serde_json::Value, String> {
    let as_dff = wire.trim().eq_ignore_ascii_case("dff");
    let mode_str = dsd_mode.as_deref().unwrap_or("dsd64");
    let dsd_rate = roo_dsp::get_dsd_rate_for_family(mode_str, false);
    let ticket = manager.new_ticket(&device_id);
    let _turn = ticket.turn().await;
    if !ticket.is_latest() {
        return Ok(serde_json::json!({ "ok": false, "cancelled": true }));
    }

    let token = format!(
        "dsd-test-{}-{}",
        if as_dff { "dff" } else { "dsf" },
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    );
    let token_bg = token.clone();
    let mime: &'static str = if as_dff { "audio/x-dff" } else { "audio/x-dsf" };
    let ext = if as_dff { "dff" } else { "dsf" };
    tokio::task::spawn_blocking(move || {
        let data = roo_dsp::generate_dsd_test_tone_stream(dsd_rate, as_dff, 2.0);
        roo_streamer::register_memory_stream(&token_bg, mime, ext, &data)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;

    if let Some(old_tok) = manager.replace_device_token(&device_id, token.clone()) {
        roo_streamer::cancel_progressive_stream(&old_tok);
    }
    let target = manager
        .get_devices()
        .into_iter()
        .find(|d| d.id == device_id)
        .map(|d| if d.ip.is_empty() { d.location } else { d.ip })
        .unwrap_or_default();
    let local_ip = resolve_local_ip_for_target(&target);
    let stream_url = format!("http://{}:39840/stream/{}/test.{}", local_ip, token, ext);
    let label = if as_dff { "DFF" } else { "DSF" };
    let title = format!("rooPlayer DSD {} Test Tone (440 Hz, -20 dBFS)", label);
    manager
        .play(
            Some(&ticket),
            &device_id,
            &stream_url,
            &title,
            "rooPlayer",
            "DSD Format Check",
            None,
            Some(dsd_rate),
            None,
            None,
            Some(2.4),
            0.0,
            |_, _, _| {},
            || {},
            || {},
        )
        .await
        .map_err(|e| e.to_string())?;

    Ok(serde_json::json!({
        "ok": true,
        "wire": if as_dff { "dff" } else { "dsf" },
        "dsdHz": dsd_rate,
    }))
}

static DLNA_STREAMS: LazyLock<Mutex<HashMap<String, DlnaStream>>> = LazyLock::new(Default::default);

type EmitEvent = Arc<dyn Fn(&str, serde_json::Value) + Send + Sync>;

fn event_emitter(app: AppHandle) -> EmitEvent {
    Arc::new(move |name, payload| {
        let _ = app.emit(name, payload);
    })
}

struct Playing {
    token: String,
    clock: Arc<Mutex<StreamClock>>,
    track: serde_json::Value,
    dsp_options: Option<serde_json::Value>,
}

/// The stream of a track that the device plays now, unless it is a live one.
fn playing_stream(manager: &DlnaManager, device_id: &str) -> Option<Playing> {
    let token = manager.device_token(device_id)?;
    let mut streams = DLNA_STREAMS.lock().unwrap();
    let stream = streams.get_mut(device_id)?;
    stream.follow(&token);
    (stream.token == token).then(|| Playing {
        token,
        clock: stream.clock.clone(),
        track: stream.track.clone(),
        dsp_options: stream.dsp_options.clone(),
    })
}

fn play_result(res: serde_json::Value) -> Result<bool, String> {
    if res["ok"] == true || res["cancelled"] == true {
        Ok(true)
    } else {
        Err(res["error"].as_str().unwrap_or("DLNA play failed").to_string())
    }
}

async fn seek_file(manager: &DlnaManager, emit: EmitEvent, device_id: &str, seconds: f64) -> Result<bool, String> {
    let turn = manager.current_ticket(device_id).turn().await;
    let mut target = seconds;
    if let Some(Playing { token, clock, track, dsp_options }) = playing_stream(manager, device_id) {
        let (begins_at, outdated_until) = {
            let c = clock.lock().unwrap();
            (c.begins_at, c.outdated_until)
        };
        if seconds < begins_at.max(outdated_until) || !roo_streamer::stream_reaches(&token, seconds - begins_at) {
            if manager.is_paused(device_id).await {
                clock.lock().unwrap().resume_at = Some(seconds);
                return Ok(true);
            }
            let ticket = manager.new_ticket(device_id);
            drop(turn);
            return play_result(play_file(manager, emit, ticket, device_id, track, seconds, dsp_options).await?);
        }
        clock.lock().unwrap().resume_at = None;
        target -= begins_at;
    }
    manager.seek(device_id, target).await.map(|_| true).map_err(|e| e.to_string())
}

async fn resume_file(manager: &DlnaManager, emit: EmitEvent, device_id: &str) -> Result<bool, String> {
    let turn = manager.current_ticket(device_id).turn().await;
    if let Some(Playing { clock, track, dsp_options, .. }) = playing_stream(manager, device_id) {
        let resume_at = clock.lock().unwrap().resume_at;
        if let Some(sec) = resume_at {
            let ticket = manager.new_ticket(device_id);
            drop(turn);
            return play_result(play_file(manager, emit, ticket, device_id, track, sec, dsp_options).await?);
        }
    }
    manager.resume(device_id).await.map(|_| true).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn dlna_play_track(
    app: AppHandle,
    manager: State<'_, DlnaManager>,
    airplay: State<'_, AirPlayManager>,
    slim: State<'_, SlimManager>,
    hqp: State<'_, HqpManager>,
    device_id: String,
    track: serde_json::Value,
    start_sec: Option<f64>,
    dsp_options: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    // Taken before anything else, so that the order of the calls decides which one is the latest
    let ticket = manager.new_ticket(&device_id);
    if HqpManager::is_hqp_id(&device_id) {
        return hqplayer::play_track(&hqp, &track, start_sec.unwrap_or(0.0)).await;
    }
    if SlimManager::is_slim_id(&device_id) {
        return slimproto::play_track(&slim, &device_id, &track, start_sec.unwrap_or(0.0), &dsp_options).await;
    }

    let title = track.get("title").and_then(|v| v.as_str()).unwrap_or("Track");
    let artist = track.get("artist").and_then(|v| v.as_str()).unwrap_or("Artist");
    let album = track.get("album").and_then(|v| v.as_str()).unwrap_or("Album");

    // Route AirPlay devices directly to native RAOP engine (44.1kHz / 16-bit ALAC lossless)
    if device_id.starts_with("airplay:") {
        let file_path = track
            .get("filePath")
            .or_else(|| track.get("path"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if file_path.is_empty() {
            let msg = "曲目缺少檔案路徑 (Track has no filePath)".to_string();
            push_dlna_diag("ERROR", format!("[AirPlay] play rejected on {}: {}", device_id, msg));
            persist_dlna_diag_log();
            return Err(msg);
        }
        if !std::path::Path::new(&file_path).exists() {
            let msg = format!("找不到音訊檔案（若為網路磁碟請先掛載）：{}", file_path);
            push_dlna_diag("ERROR", format!("[AirPlay] play rejected on {}: {}", device_id, msg));
            persist_dlna_diag_log();
            return Err(msg);
        }
        let start = start_sec.unwrap_or(0.0);
        let ap_dsp = airplay_dsp_options(&file_path, start, dsp_options.as_ref());

        let app_prog = app.clone();
        let app_end = app.clone();
        let dev_prog = device_id.clone();
        let dev_end = device_id.clone();
        let on_progress: Arc<dyn Fn(f64, f64, &str) + Send + Sync> = Arc::new(move |pos, dur, state| {
            let _ = app_prog.emit("dlna:progress", serde_json::json!({
                "deviceId": dev_prog,
                "currentSec": pos,
                "positionSec": pos,
                "durationSec": dur,
                "maxSec": pos,
                "relTime": format!("{:.1}", pos),
                "trackDuration": format!("{:.1}", dur),
                "state": state
            }));
        });
        let on_ended: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = app_end.emit("dlna:trackEnded", serde_json::json!({
                "deviceId": dev_end
            }));
        });

        let raw_cover = track
            .get("cover")
            .or_else(|| track.get("coverPath"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let artwork = roo_streamer::resolve_cover_bytes(
            raw_cover,
            Some(file_path.clone()),
            Some(500),
        )
        .await;

        let ap_clone = airplay.inner().clone();
        let dev_id_clone = device_id.clone();
        let title_owned = title.to_string();
        let artist_owned = artist.to_string();
        let album_owned = album.to_string();
        let res = tokio::task::spawn_blocking(move || {
            ap_clone.play(
                &dev_id_clone,
                &ap_dsp,
                &title_owned,
                &artist_owned,
                &album_owned,
                artwork,
                on_progress,
                on_ended,
            )
        })
        .await
        .map_err(|e| e.to_string())?;
        return match res {
            Ok(_) => Ok(serde_json::json!({ "success": true, "ok": true, "protocol": "airplay" })),
            Err(e) => {
                tracing::error!("AirPlay play failed on {}: {}", device_id, e);
                Ok(serde_json::json!({
                    "success": false,
                    "ok": false,
                    "error": e.to_string(),
                    "msg": e.to_string()
                }))
            }
        };
    }
    play_file(&manager, event_emitter(app), ticket, &device_id, track, start_sec.unwrap_or(0.0).max(0.0), dsp_options).await
}

/// Plays DSD of the 44.1 kHz family where the device refuses that of the 48 kHz family.
async fn play_file(
    manager: &DlnaManager,
    emit: EmitEvent,
    ticket: PlayTicket,
    device_id: &str,
    track: serde_json::Value,
    start: f64,
    dsp_options: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let _turn = ticket.turn().await;
    let file_path = track.get("filePath").or_else(|| track.get("path")).and_then(|v| v.as_str()).unwrap_or("");
    let wants_48k = resolve_dlna_dsp_plan(file_path, &track, &dsp_options, start).is_dsd_48k();
    let options = options_for_device(manager, device_id, &dsp_options);
    let mut res = play_stream(manager, emit.clone(), &ticket, device_id, track.clone(), start, options.clone()).await?;
    if res["refusedDsd48k"] == true {
        res = play_stream(manager, emit, &ticket, device_id, track, start, with_dsd_44k(options)).await?;
        if res["dsdHz"].is_u64() {
            REFUSES_DSD_48K.lock().unwrap().insert(device_id.to_string());
        }
    }
    if wants_48k && res["ok"] == true {
        // Later changes are compared with what the user chose
        if let Some(stream) = DLNA_STREAMS.lock().unwrap().get_mut(device_id) {
            stream.dsp_options = dsp_options;
        }
    }
    if wants_48k && res["dsdHz"].as_u64().is_some_and(|hz| hz % 48_000 != 0) {
        res["dsd48kRefused"] = serde_json::json!(true);
    }
    Ok(res)
}

async fn play_stream(
    manager: &DlnaManager,
    emit: EmitEvent,
    ticket: &PlayTicket,
    device_id: &str,
    track: serde_json::Value,
    start: f64,
    dsp_options: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let cancelled = || Ok(serde_json::json!({ "success": false, "ok": false, "cancelled": true }));
    if !ticket.is_latest() {
        return cancelled();
    }
    let title = track.get("title").and_then(|v| v.as_str()).unwrap_or("Track");
    let artist = track.get("artist").and_then(|v| v.as_str()).unwrap_or("Artist");
    let album = track.get("album").and_then(|v| v.as_str()).unwrap_or("Album");
    let file_path = track.get("filePath").or_else(|| track.get("path")).and_then(|v| v.as_str()).unwrap_or("");
    if file_path.is_empty() {
        let msg = "曲目缺少檔案路徑 (Track has no filePath)".to_string();
        push_dlna_diag("ERROR", format!("[DLNA] play rejected on {}: {}", device_id, msg));
        persist_dlna_diag_log();
        return Err(msg);
    }
    if !std::path::Path::new(file_path).exists() {
        let msg = format!("找不到音訊檔案（若為網路磁碟請先掛載）：{}", file_path);
        push_dlna_diag("ERROR", format!("[DLNA] play rejected on {}: {}", device_id, msg));
        persist_dlna_diag_log();
        return Err(msg);
    }
    let raw_cover = track.get("cover").or_else(|| track.get("coverPath")).and_then(|v| v.as_str()).unwrap_or("");
    let duration_sec = track.get("duration").and_then(|v| v.as_f64());

    let dev = manager.get_devices().into_iter().find(|d| d.id == device_id);
    if let Some(ref d) = dev {
        remember_dlna_device(d);
    }
    let target_ip_or_host = dev.as_ref()
        .map(|d| if !d.ip.is_empty() { d.ip.clone() } else { d.location.clone() })
        .unwrap_or_default();

    let local_ip = resolve_local_ip_for_target(&target_ip_or_host);

    let stream_token = format!(
        "{:x}{:04x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        TOKEN_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );

    // Register cover for token and form clean cover URL for DLNA renderer
    let cover_url = format!("http://{}:39840/cover/{}/cover.jpg", local_ip, stream_token);
    roo_streamer::register_cover_for_token(
        &stream_token,
        if raw_cover.is_empty() { None } else { Some(raw_cover.to_string()) },
        if file_path.is_empty() { None } else { Some(file_path.to_string()) },
    );

    let plan = resolve_dlna_dsp_plan(file_path, &track, &dsp_options, start);
    let dsd_hz = plan.dsd_hz;
    let pcm_hz = plan.pcm_hz;
    let stream_url = format!("http://{}:39840/stream/{}/{}", local_ip, stream_token, plan.stream_filename);

    // What the device reports from here on is about a stream that ends early
    manager.stop_watching(device_id);
    // Cancel ONLY this device's prior progressive stream & stale gapless stream (other zones keep streaming!)
    if let Some(old_tok) = manager.replace_device_token(device_id, stream_token.clone()) {
        roo_streamer::cancel_progressive_stream(&old_tok);
    }
    if let Some(old_next) = manager.take_device_next_token(device_id) {
        roo_streamer::cancel_progressive_stream(&old_next);
    }

    if plan.is_direct_dsd {
        if let Err(e) = roo_streamer::register_direct_file_stream(
            &stream_token,
            std::path::Path::new(file_path),
            plan.direct_mime,
        ) {
            tracing::error!("Failed to register direct DSD stream: {}", e);
            return Err(e.to_string());
        }
    } else {
        let token_clone = stream_token.clone();
        let opts_clone = plan.opts.clone();
        let start_res = tokio::task::spawn_blocking(move || {
            roo_streamer::start_progressive_stream(&opts_clone, &token_clone)
        }).await.map_err(|e| e.to_string())?;

        if let Err(e) = start_res {
            tracing::error!("Failed to start progressive stream: {}", e);
            return Err(e.to_string());
        }
    }

    if !ticket.is_latest() {
        return cancelled();
    }

    // Untouched DSD files are offered whole and the device jumps. Processed streams begin at `start`.
    let whole_file = plan.is_direct_dsd;
    let make_callbacks = |begins_at: f64| {
        let clock = Arc::new(Mutex::new(StreamClock { begins_at, ..StreamClock::default() }));
        let (emit1, emit2, emit3) = (emit.clone(), emit.clone(), emit.clone());
        let (id1, id2, id3) = (device_id.to_string(), device_id.to_string(), device_id.to_string());
        let (clock1, clock3) = (clock.clone(), clock.clone());
        let on_prog = move |pos: f64, dur: f64, state: &str| {
            let (pos, dur) = {
                let c = clock1.lock().unwrap();
                (c.resume_at.unwrap_or(pos + c.begins_at), if dur > 0.0 { dur + c.begins_at } else { dur })
            };
            emit1("dlna:progress", serde_json::json!({
                "deviceId": id1,
                "currentSec": pos,
                "positionSec": pos,
                "durationSec": dur,
                "maxSec": pos,
                "relTime": format!("{:.1}", pos),
                "trackDuration": format!("{:.1}", dur),
                "state": state
            }));
        };
        let on_end = move || emit2("dlna:trackEnded", serde_json::json!({ "deviceId": id2 }));
        let on_gap = move || {
            // The next track is played from its start
            *clock3.lock().unwrap() = StreamClock::default();
            emit3("dlna:gaplessAdvanced", serde_json::json!({ "deviceId": id3 }));
        };
        (clock, on_prog, on_end, on_gap)
    };
    let remember = |token: &str, clock: Arc<Mutex<StreamClock>>, fallback: bool| {
        DLNA_STREAMS.lock().unwrap().insert(
            device_id.to_string(),
            DlnaStream { token: token.to_string(), clock, track: track.clone(), dsp_options: dsp_options.clone(), fallback, next: None },
        );
    };

    tracing::info!(
        "[DLNA] {} ({target_ip_or_host}): '{file_path}' from {start:.1} s as {}, {stream_url}",
        dev.as_ref().map_or(device_id, |d| d.name.as_str()),
        match (dsd_hz, pcm_hz) {
            (Some(hz), _) => format!("DSD {hz} Hz{}", if whole_file { ", the file itself" } else { "" }),
            (None, hz) => format!("PCM {} Hz, {} bit", hz.unwrap_or(0), plan.pcm_bits.unwrap_or(0)),
        }
    );
    let begins_at = if whole_file { 0.0 } else { start };
    let (clock, on_prog, on_end, on_gap) = make_callbacks(begins_at);
    let res = manager.play(
        Some(ticket),
        device_id,
        &stream_url,
        title,
        artist,
        album,
        Some(&cover_url),
        dsd_hz,
        pcm_hz,
        plan.pcm_bits,
        duration_sec.map(|d| d - begins_at),
        if whole_file { start } else { 0.0 },
        on_prog,
        on_end,
        on_gap,
    ).await;

    match res {
        Ok(_) => {
            remember(&stream_token, clock, false);
            Ok(serde_json::json!({
                "success": true,
                "ok": true,
                "token": stream_token,
                "dsdHz": dsd_hz.filter(|_| !whole_file)
            }))
        }
        Err(_) if !ticket.is_latest() => cancelled(),
        Err(e) if plan.is_dsd_48k() => {
            tracing::warn!("DLNA play failed ({e}) on {device_id}; trying DSD of the 44.1 kHz family");
            Ok(serde_json::json!({ "refusedDsd48k": true }))
        }
        Err(orig_err) => {
            // Auto-fallback: if renderer rejected DSD or >48kHz PCM, downgrade cleanly to standard 24-bit WAV
            let mut fallback_rates: Vec<u32> = Vec::new();
            if plan.is_dsd || pcm_hz.unwrap_or(0) > 96000 {
                let safe_hi = if !plan.is_dsd && plan.track_sample_rate % 48000 == 0 { 96000 } else { 88200 };
                fallback_rates.push(safe_hi);
                fallback_rates.push(48000);
            } else if pcm_hz.unwrap_or(0) > 48000 {
                fallback_rates.push(48000);
            }

            if !fallback_rates.is_empty() && !file_path.is_empty() {
                let err_reason = orig_err.to_string();
                tracing::warn!(
                    "DLNA play failed ({}) on {}; attempting automatic PCM downgrade: {:?}",
                    err_reason, device_id, fallback_rates
                );
                for fb_rate in fallback_rates {
                    if !ticket.is_latest() {
                        return cancelled();
                    }
                    let fb_token = format!(
                        "{:x}{:04x}",
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_millis(),
                        TOKEN_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    );
                    let fb_cover_url = format!("http://{}:39840/cover/{}/cover.jpg", local_ip, fb_token);
                    roo_streamer::register_cover_for_token(
                        &fb_token,
                        if raw_cover.is_empty() { None } else { Some(raw_cover.to_string()) },
                        Some(file_path.to_string()),
                    );
                    if let Some(old_tok) = manager.replace_device_token(device_id, fb_token.clone()) {
                        roo_streamer::cancel_progressive_stream(&old_tok);
                    }

                    let fb_opts = roo_streamer::DspStreamOptions {
                        target_rate: fb_rate,
                        dsd_mode: None,
                        dop: Some(false),
                        dsd_48k: None,
                        pcm_bits: Some(24),
                        ..plan.opts.clone()
                    };
                    let fb_tok_clone = fb_token.clone();
                    let fb_start = tokio::task::spawn_blocking(move || {
                        roo_streamer::start_progressive_stream(&fb_opts, &fb_tok_clone)
                    }).await.map_err(|e| e.to_string())?;

                    if fb_start.is_err() {
                        continue;
                    }

                    let fb_url = format!("http://{}:39840/stream/{}/audio.wav", local_ip, fb_token);
                    let (fb_clock, fb_prog, fb_end, fb_gap) = make_callbacks(start);
                    if manager.play(
                        Some(ticket),
                        device_id,
                        &fb_url,
                        title,
                        artist,
                        album,
                        Some(&fb_cover_url),
                        None,
                        Some(fb_rate),
                        Some(24),
                        duration_sec.map(|d| d - start),
                        0.0,
                        fb_prog,
                        fb_end,
                        fb_gap,
                    ).await.is_ok() {
                        remember(&fb_token, fb_clock, true);
                        tracing::warn!("[DLNA] {device_id} plays PCM {fb_rate} Hz instead");
                        return Ok(serde_json::json!({
                            "success": true,
                            "ok": true,
                            "token": fb_token,
                            "fallback": true,
                            "fallbackRate": fb_rate,
                            "fallbackReason": err_reason
                        }));
                    }
                }
            }

            tracing::error!("DLNA play failed: {}", orig_err);
            Ok(serde_json::json!({
                "success": false,
                "ok": false,
                "error": orig_err.to_string(),
                "msg": orig_err.to_string()
            }))
        }
    }
}

/// Goes over to other DSP settings without interrupting the track that the device plays, if the format
/// of the stream stays the same.
async fn change_file_effects(
    manager: &DlnaManager,
    device_id: &str,
    track: &serde_json::Value,
    dsp_options: Option<serde_json::Value>,
) -> StreamChange {
    let file_path = track.get("filePath").or_else(|| track.get("path")).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let Some(token) = manager.device_token(device_id) else { return StreamChange::Impossible };
    let plan = resolve_dlna_dsp_plan(&file_path, track, &options_for_device(manager, device_id, &dsp_options), 0.0);
    if file_path.is_empty() || plan.is_direct_dsd {
        return StreamChange::Impossible;
    }
    let refused = {
        let streams = DLNA_STREAMS.lock().unwrap();
        streams.get(device_id).filter(|s| s.token == token && s.fallback).map(|s| s.dsp_options.clone())
    };
    let same_as_refused = refused.is_some_and(|options| {
        resolve_dlna_dsp_plan(&file_path, track, &options, 0.0).opts.asks_for_format_of(&plan.opts)
    });
    let stream = token.clone();
    let change = tokio::task::spawn_blocking(move || {
        let format = (!same_as_refused).then_some(&plan.opts);
        roo_streamer::change_stream_effects(&stream, &file_path, &(&plan.opts).into(), format)
    })
    .await
    .unwrap_or(StreamChange::Impossible);
    let outdated_until = match change {
        StreamChange::Changed { at_sec } => at_sec + 0.5,
        StreamChange::TooLate => f64::INFINITY,
        _ => return change,
    };
    if manager.device_token(device_id).as_deref() != Some(&token) {
        return StreamChange::Impossible;
    }
    // For a seek that has to build the stream again
    if let Some(s) = DLNA_STREAMS.lock().unwrap().get_mut(device_id) {
        s.follow(&token);
        if s.token == token {
            s.dsp_options = dsp_options;
            s.clock.lock().unwrap().outdated_until = outdated_until;
        }
    }
    change
}

pub fn change_result(change: StreamChange) -> serde_json::Value {
    match change {
        StreamChange::Changed { at_sec } => serde_json::json!({ "ok": true, "atSec": at_sec }),
        StreamChange::TooLate => serde_json::json!({ "ok": true, "tooLate": true }),
        StreamChange::Superseded => serde_json::json!({ "ok": true, "superseded": true }),
        StreamChange::Impossible => serde_json::json!({ "ok": false }),
    }
}

#[tauri::command]
pub async fn dlna_change_dsp(
    manager: State<'_, DlnaManager>,
    slim: State<'_, SlimManager>,
    device_id: String,
    track: serde_json::Value,
    dsp_options: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let change = if device_id.starts_with("airplay:") {
        StreamChange::Impossible
    } else if HqpManager::is_hqp_id(&device_id) {
        // Nothing is processed here, so nothing changes
        StreamChange::Superseded
    } else if SlimManager::is_slim_id(&device_id) {
        slimproto::change_effects(&slim, &device_id, &track, &dsp_options).await?
    } else {
        change_file_effects(&manager, &device_id, &track, dsp_options).await
    };
    Ok(change_result(change))
}

#[tauri::command]
pub async fn dlna_queue_next_track(
    manager: State<'_, DlnaManager>,
    slim: State<'_, SlimManager>,
    hqp: State<'_, HqpManager>,
    device_id: String,
    track: serde_json::Value,
    dsp_options: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    if device_id.starts_with("airplay:") {
        return Ok(serde_json::json!({ "ok": false, "unsupported": true }));
    }
    if HqpManager::is_hqp_id(&device_id) {
        return Ok(hqplayer::queue_next(&hqp, &track).await);
    }
    if SlimManager::is_slim_id(&device_id) {
        return slimproto::queue_next(&slim, &device_id, &track, &dsp_options).await;
    }
    queue_file(&manager, device_id, track, dsp_options).await
}

async fn queue_file(
    manager: &DlnaManager,
    device_id: String,
    track: serde_json::Value,
    dsp_options: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let file_path = track.get("filePath").and_then(|v| v.as_str()).unwrap_or("");
    if file_path.is_empty() {
        return Ok(serde_json::json!({ "ok": false, "reason": "no filePath" }));
    }

    let ticket = manager.current_ticket(&device_id);
    let title = track.get("title").and_then(|v| v.as_str()).unwrap_or("Unknown Track");
    let artist = track.get("artist").and_then(|v| v.as_str()).unwrap_or("Unknown Artist");
    let album = track.get("album").and_then(|v| v.as_str()).unwrap_or("");
    let raw_cover = track.get("cover").and_then(|v| v.as_str()).unwrap_or("");
    let duration_sec = track.get("duration").and_then(|v| v.as_f64()).filter(|&d| d > 0.0);

    let dev = manager.get_devices().into_iter().find(|d| d.id == device_id);
    let target_ip_or_host = dev.as_ref()
        .map(|d| if !d.ip.is_empty() { d.ip.clone() } else { d.location.clone() })
        .unwrap_or_default();
    let local_ip = resolve_local_ip_for_target(&target_ip_or_host);

    let stream_token = format!(
        "nxt{:x}{:04x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        TOKEN_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );

    let cover_url = format!("http://{}:39840/cover/{}/cover.jpg", local_ip, stream_token);
    roo_streamer::register_cover_for_token(
        &stream_token,
        if raw_cover.is_empty() { None } else { Some(raw_cover.to_string()) },
        Some(file_path.to_string()),
    );

    let plan = resolve_dlna_dsp_plan(file_path, &track, &options_for_device(&manager, &device_id, &dsp_options), 0.0);
    let dsd_hz = plan.dsd_hz;
    let pcm_hz = plan.pcm_hz;
    let stream_url = format!("http://{}:39840/stream/{}/{}", local_ip, stream_token, plan.stream_filename);

    let next_token = stream_token.clone();
    if let Some(old_next) = manager.replace_device_next_token(&device_id, stream_token.clone()) {
        roo_streamer::cancel_progressive_stream(&old_next);
    }

    if plan.is_direct_dsd {
        roo_streamer::register_direct_file_stream(
            &stream_token,
            std::path::Path::new(file_path),
            plan.direct_mime,
        ).map_err(|e| e.to_string())?;
    } else {
        let token_clone = stream_token.clone();
        let opts = plan.opts;
        let playing = manager.device_token(&device_id);
        tokio::task::spawn_blocking(move || {
            roo_streamer::start_progressive_stream_after(&opts, &token_clone, playing.as_deref())
        }).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
    }

    let _turn = ticket.turn().await;
    if !ticket.is_latest() {
        roo_streamer::cancel_progressive_stream(&next_token);
        return Ok(serde_json::json!({ "ok": false }));
    }
    match manager.queue_next(
        &device_id,
        &stream_url,
        title,
        artist,
        album,
        Some(&cover_url),
        dsd_hz,
        pcm_hz,
        plan.pcm_bits,
        duration_sec,
    ).await {
        Ok(_) => {
            let playing = manager.device_token(&device_id);
            if let Some(s) = DLNA_STREAMS.lock().unwrap().get_mut(&device_id) {
                playing.iter().for_each(|token| s.follow(token));
                s.next = Some((next_token, track, dsp_options));
            }
            Ok(serde_json::json!({ "ok": true, "streamUrl": stream_url }))
        }
        Err(e) => {
            if let Some(tok) = manager.take_device_next_token(&device_id) {
                roo_streamer::cancel_progressive_stream(&tok);
            }
            tracing::debug!("[DLNA Gapless] SetNextAVTransportURI unsupported on {}: {}", device_id, e);
            Ok(serde_json::json!({ "ok": false, "unsupported": true }))
        }
    }
}

#[tauri::command]
pub async fn dlna_pause(
    manager: State<'_, DlnaManager>,
    airplay: State<'_, AirPlayManager>,
    slim: State<'_, SlimManager>,
    hqp: State<'_, HqpManager>,
    device_id: String,
) -> Result<bool, String> {
    if device_id.starts_with("airplay:") {
        return airplay.pause(&device_id).map(|_| true).map_err(|e| e.to_string());
    }
    if HqpManager::is_hqp_id(&device_id) {
        return hqp.pause().await.map(|_| true).map_err(|e| e.to_string());
    }
    if SlimManager::is_slim_id(&device_id) {
        return slim.pause(&device_id).map(|_| true).map_err(|e| e.to_string());
    }
    let _turn = manager.current_ticket(&device_id).turn().await;
    manager.pause(&device_id).await.map(|_| true).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn dlna_resume(
    app: AppHandle,
    manager: State<'_, DlnaManager>,
    airplay: State<'_, AirPlayManager>,
    slim: State<'_, SlimManager>,
    hqp: State<'_, HqpManager>,
    device_id: String,
) -> Result<bool, String> {
    if device_id.starts_with("airplay:") {
        return airplay.resume(&device_id).map(|_| true).map_err(|e| e.to_string());
    }
    if HqpManager::is_hqp_id(&device_id) {
        return hqp.resume().await.map(|_| true).map_err(|e| e.to_string());
    }
    if SlimManager::is_slim_id(&device_id) {
        return slim.resume(&device_id).await.map(|_| true).map_err(|e| e.to_string());
    }
    resume_file(&manager, event_emitter(app), &device_id).await
}

#[tauri::command]
pub async fn dlna_stop(
    manager: State<'_, DlnaManager>,
    airplay: State<'_, AirPlayManager>,
    slim: State<'_, SlimManager>,
    hqp: State<'_, HqpManager>,
    device_id: String,
) -> Result<bool, String> {
    if device_id.starts_with("airplay:") {
        airplay.stop(&device_id);
        return Ok(true);
    }
    if HqpManager::is_hqp_id(&device_id) {
        return hqp.stop().await.map(|_| true).map_err(|e| e.to_string());
    }
    if SlimManager::is_slim_id(&device_id) {
        return slim.stop(&device_id).map(|_| true).map_err(|e| e.to_string());
    }
    let ticket = manager.new_ticket(&device_id);
    let _turn = ticket.turn().await;
    if let Some(old_tok) = manager.take_device_token(&device_id) {
        roo_streamer::cancel_progressive_stream(&old_tok);
    }
    if let Some(old_next) = manager.take_device_next_token(&device_id) {
        roo_streamer::cancel_progressive_stream(&old_next);
    }
    manager.stop(&device_id).await.map(|_| true).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn dlna_seek(
    app: AppHandle,
    manager: State<'_, DlnaManager>,
    airplay: State<'_, AirPlayManager>,
    slim: State<'_, SlimManager>,
    hqp: State<'_, HqpManager>,
    device_id: String,
    seconds: f64,
) -> Result<bool, String> {
    if device_id.starts_with("airplay:") {
        return airplay.seek(&device_id, seconds).map(|_| true).map_err(|e| e.to_string());
    }
    if HqpManager::is_hqp_id(&device_id) {
        return hqp.seek(seconds).await.map(|_| true).map_err(|e| e.to_string());
    }
    if SlimManager::is_slim_id(&device_id) {
        return slim.seek(&device_id, seconds).await.map(|_| true).map_err(|e| e.to_string());
    }
    seek_file(&manager, event_emitter(app), &device_id, seconds).await
}

#[tauri::command]
pub async fn dlna_set_volume(
    manager: State<'_, DlnaManager>,
    airplay: State<'_, AirPlayManager>,
    slim: State<'_, SlimManager>,
    device_id: String,
    volume: u32,
) -> Result<bool, String> {
    if device_id.starts_with("airplay:") {
        return airplay.set_volume(&device_id, volume).map(|_| true).map_err(|e| e.to_string());
    }
    if HqpManager::is_hqp_id(&device_id) {
        return Err("音量請在 HQPlayer 調整".to_string());
    }
    if SlimManager::is_slim_id(&device_id) {
        return slim.set_volume(&device_id, volume).map(|_| true).map_err(|e| e.to_string());
    }
    manager.set_volume(&device_id, volume).await.map(|_| true).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn dlna_get_volume(
    manager: State<'_, DlnaManager>,
    airplay: State<'_, AirPlayManager>,
    slim: State<'_, SlimManager>,
    device_id: String,
) -> Result<serde_json::Value, String> {
    if device_id.starts_with("airplay:") {
        let (verified_opt, vol_opt) = airplay.get_volume_status(&device_id);
        return Ok(serde_json::json!({
            "protocol": "airplay",
            "supported": verified_opt.unwrap_or(true),
            "verified": verified_opt.is_some(),
            "syncable": false,
            "volume": vol_opt
        }));
    }
    if HqpManager::is_hqp_id(&device_id) {
        return Ok(hqplayer::volume_json());
    }
    if SlimManager::is_slim_id(&device_id) {
        return Ok(slimproto::volume_json(&slim, &device_id));
    }
    match manager.get_volume(&device_id).await {
        Ok(vol) => Ok(serde_json::json!({
            "protocol": "dlna",
            "supported": true,
            "verified": true,
            "syncable": true,
            "volume": vol
        })),
        Err(e) => Ok(serde_json::json!({
            "protocol": "dlna",
            "supported": false,
            "verified": true,
            "syncable": false,
            "volume": serde_json::Value::Null,
            "reason": e.to_string()
        })),
    }
}

#[tauri::command]
pub async fn dlna_play_live_url(
    app: AppHandle,
    manager: State<'_, DlnaManager>,
    slim: State<'_, SlimManager>,
    device_id: String,
    stream_url: String,
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    sample_rate: Option<u32>,
    dsd_hz: Option<u32>,
    cover_url: Option<String>,
    track_progress: Option<bool>,
) -> Result<serde_json::Value, String> {
    if device_id.starts_with("airplay:") {
        return Err("AirPlay 輸出目標不支援即時 HTTP WAV/DSF 串流轉送".to_string());
    }
    if HqpManager::is_hqp_id(&device_id) {
        return Err("HQPlayer 指令控制只能播放音樂檔".to_string());
    }
    if SlimManager::is_slim_id(&device_id) {
        let song = slimproto::LiveSong {
            title: title.unwrap_or_default(),
            artist: artist.unwrap_or_default(),
            album: album.unwrap_or_default(),
            cover: cover_url,
            ..Default::default()
        };
        return slimproto::play_live(&slim, &device_id, &stream_url, sample_rate, song);
    }
    let ticket = manager.new_ticket(&device_id);
    let _turn = ticket.turn().await;
    if !ticket.is_latest() {
        return Ok(serde_json::json!({ "success": false, "ok": false, "cancelled": true }));
    }
    let ts_nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let live_token = format!("airplay-live-{}", ts_nanos);
    if let Some(old_tok) = manager.replace_device_token(&device_id, live_token.clone()) {
        roo_streamer::cancel_progressive_stream(&old_tok);
    }
    if let Some(old_next) = manager.take_device_next_token(&device_id) {
        roo_streamer::cancel_progressive_stream(&old_next);
    }

    let t = title.unwrap_or_else(|| "AirPlay".to_string());
    let a = artist.unwrap_or_else(|| "AirPlay".to_string());
    let al = album.unwrap_or_default();
    let dsd_rate_opt = dsd_hz.filter(|&r| r >= 2_822_400);
    let pcm_rate_opt = if dsd_rate_opt.is_some() {
        None
    } else {
        Some(sample_rate.unwrap_or(44100).max(44100))
    };

    // Not the host of `stream_url`: a podcast comes straight from its own website
    let target = manager
        .get_devices()
        .into_iter()
        .find(|d| d.id == device_id)
        .map(|d| if d.ip.is_empty() { d.location } else { d.ip })
        .unwrap_or_default();
    let origin = format!("{}:39840", resolve_local_ip_for_target(&target));
    let app_icon_url = format!("http://{}/app-icon.jpg", origin);
    let final_cover = match cover_url.filter(|s| s.starts_with("http://") || s.starts_with("https://")) {
        Some(remote_url) => {
            // Proxy remote HTTPS/HTTP cover art (e.g. Spotify i.scdn.co) through local HTTP /cover/<token>/cover.jpg
            // so hardware DLNA renderers that cannot handle external HTTPS TLS still display artwork reliably.
            roo_streamer::register_cover_for_token(&live_token, Some(remote_url), None);
            format!("http://{}/cover/{}/cover.jpg", origin, live_token)
        }
        None => app_icon_url,
    };

    // Aurender / MPD renderers match the native `dsdiff` decoder plugin by URL suffix `.dff`
    // (ignoring query-string stripping on some builds) and DIDL-Lite `audio/x-dff`.
    // Rewriting `/live.dsf?<qs>` -> `/q/<qs>/live.dff` gives a clean `.dff` suffix with zero
    // trailing query string so MPD uses native DSD512 instead of falling back to FFmpeg 384k PCM.
    let stream_url = if device_prefers_dff(&manager, &device_id) && stream_url.contains("/live.dsf") {
        if let Some((base, qs)) = stream_url.split_once("/live.dsf?") {
            format!("{}/q/{}/live.dff", base, qs)
        } else {
            stream_url.replace("/live.dsf", "/live.dff")
        }
    } else {
        stream_url
    };

    // Podcast episodes have a position and an end; live streams do not ask for these events.
    // Separate event names keep them away from the music queue's dlna:progress / dlna:trackEnded handlers.
    let report = track_progress.unwrap_or(false);
    let (app_prog, app_end) = (app.clone(), app);
    let (dev_prog, dev_end) = (device_id.clone(), device_id.clone());
    let (url_prog, url_end) = (stream_url.clone(), stream_url.clone());

    let played = manager
        .play(
            Some(&ticket),
            &device_id,
            &stream_url,
            &t,
            &a,
            &al,
            Some(final_cover.as_str()),
            dsd_rate_opt,
            pcm_rate_opt,
            Some(24),
            None,
            0.0,
            move |pos, dur, state| {
                if report {
                    let _ = app_prog.emit("dlna:liveProgress", serde_json::json!({
                        "deviceId": dev_prog,
                        "streamUrl": url_prog,
                        "currentSec": pos,
                        "durationSec": dur,
                        "state": state
                    }));
                }
            },
            move || {
                if report {
                    let _ = app_end.emit("dlna:liveEnded", serde_json::json!({
                        "deviceId": dev_end,
                        "streamUrl": url_end
                    }));
                }
            },
            || {},
        )
        .await;
    if played.is_err() && !ticket.is_latest() {
        return Ok(serde_json::json!({ "success": false, "ok": false, "cancelled": true }));
    }
    played.map_err(|e| e.to_string())?;

    Ok(serde_json::json!({
        "success": true,
        "ok": true,
        "token": live_token
    }))
}

#[tauri::command]
pub async fn dlna_fake_renderer_actions() -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({ "ok": true }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn roona_is_not_listed_a_second_time() {
        let id = "uuid:726f6f4e-4100-5000-8000-dca632010203";
        assert!(is_same_roona(id, "slim:dc:a6:32:01:02:03"));
        assert!(!is_same_roona(id, "slim:dc:a6:32:01:02:04"));
        assert!(!is_same_roona("uuid:00000000-0000-0000-0000-dca632010203", "slim:dc:a6:32:01:02:03"));
    }

    fn plan(path: &str, rate: u32, options: serde_json::Value) -> DlnaDspPlan {
        let track = json!({ "sampleRate": rate, "bitsPerSample": 1 });
        resolve_dlna_dsp_plan(path, &track, &Some(options), 0.0)
    }

    #[test]
    fn processed_dsd_file_is_announced_as_the_pcm_it_becomes() {
        for (path, rate, pcm) in [("a.dsf", 2_822_400, 88_200), ("a.dff", 5_644_800, 88_200), ("a.dsf", 3_072_000, 96_000)] {
            let p = plan(path, rate, json!({ "sampleRate": rate, "dsdMode": "", "gainDb": -3.0 }));
            assert_eq!((p.stream_filename, p.dsd_hz, p.pcm_hz), ("audio.wav", None, Some(pcm)));
            assert!(!p.is_direct_dsd && !p.is_dsd);
            assert_eq!(p.opts.target_rate, 0, "PCM must not be resampled to the DSD bit rate");
        }
        let chosen = plan("a.dsf", 2_822_400, json!({ "sampleRate": 384_000, "dsdMode": "", "gainDb": -3.0 }));
        assert_eq!((chosen.stream_filename, chosen.pcm_hz, chosen.opts.target_rate), ("audio.wav", Some(384_000), 384_000));
    }

    #[test]
    fn direct_dsd_dop_and_dsd_upsampling_keep_their_format() {
        let direct = resolve_dlna_dsp_plan("a.dff", &json!({ "sampleRate": 5_644_800 }), &None, 0.0);
        assert!(direct.is_direct_dsd);
        assert_eq!((direct.stream_filename, direct.dsd_hz, direct.pcm_hz), ("audio.dff", Some(5_644_800), None));

        for (extra, is_direct) in [(json!({ "dacBits": 16 }), true), (json!({ "dacBits": 16, "invertL": true }), false)] {
            let p = plan("a.dsf", 2_822_400, json!({ "sampleRate": 2_822_400, "dsdMode": "", "dspExtra": extra }));
            assert_eq!(p.is_direct_dsd, is_direct);
            assert!(p.opts.dsp_extra_json.unwrap().contains("16"), "kept for a device that takes PCM only");
        }

        let dop = plan("a.dsf", 2_822_400, json!({ "sampleRate": 2_822_400, "dsdMode": "", "dop": true, "gainDb": -3.0 }));
        assert_eq!((dop.stream_filename, dop.dsd_hz, dop.pcm_hz), ("audio.wav", None, Some(176_400)));

        let upsampled = plan("a.dsf", 2_822_400, json!({ "sampleRate": 11_289_600, "dsdMode": "dsd256", "gainDb": -3.0 }));
        assert_eq!((upsampled.stream_filename, upsampled.dsd_hz, upsampled.pcm_hz), ("audio.dsf", Some(11_289_600), None));
    }

    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Only a few streams are kept at a time, for all devices together
    static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[derive(Default)]
    struct FakeDevice {
        uri: Mutex<String>,
        next_uri: Mutex<String>,
        transport: Mutex<String>,
        position: Mutex<f64>,
        /// Commands in the order they arrived, without the questions about state and position
        log: Mutex<Vec<String>>,
        ignores_seek: AtomicBool,
        /// DSD rates that it does not take
        refuses: Mutex<Vec<u32>>,
        /// The streams it was offered, each with whether it took it
        offers: Mutex<Vec<(String, bool)>>,
    }

    impl FakeDevice {
        fn answer(&self, request: &str) -> String {
            let action = request
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("soapaction"))
                .and_then(|l| l.split('#').nth(1))
                .unwrap_or("")
                .trim_matches(|c: char| !c.is_alphanumeric())
                .to_string();
            let tag = |name: &str| request.split(&format!("<{name}>")).nth(1).and_then(|r| r.split('<').next()).unwrap_or("").to_string();
            let hms = |sec: f64| format!("0:{:02}:{:02}", sec as u64 / 60, sec as u64 % 60);
            match action.as_str() {
                "SetAVTransportURI" => {
                    *self.uri.lock().unwrap() = tag("CurrentURI");
                    *self.position.lock().unwrap() = 0.0;
                }
                "SetNextAVTransportURI" => *self.next_uri.lock().unwrap() = tag("NextURI"),
                "Play" => *self.transport.lock().unwrap() = "PLAYING".into(),
                "Pause" => *self.transport.lock().unwrap() = "PAUSED_PLAYBACK".into(),
                "Stop" => *self.transport.lock().unwrap() = "STOPPED".into(),
                "Seek" => {
                    let target = roo_dlna::parse_duration_hhmmss(&tag("Target"));
                    self.log.lock().unwrap().push(format!("Seek {target}"));
                    if !self.ignores_seek.load(Ordering::Relaxed) {
                        *self.position.lock().unwrap() = target;
                    }
                    return String::new();
                }
                "GetTransportInfo" => return format!("<CurrentTransportState>{}</CurrentTransportState>", self.transport.lock().unwrap()),
                "GetPositionInfo" => {
                    return format!(
                        "<TrackDuration>0:00:30</TrackDuration><TrackURI>{}</TrackURI><RelTime>{}</RelTime>",
                        self.uri.lock().unwrap(),
                        hms(*self.position.lock().unwrap())
                    )
                }
                _ => {}
            }
            self.log.lock().unwrap().push(action);
            String::new()
        }

        /// The first offer names the rate. The stream is offered again with less metadata if it is refused.
        fn takes(&self, request: &str) -> bool {
            let Some(uri) = request.split("<CurrentURI>").nth(1).and_then(|r| r.split('<').next()) else { return true };
            let mut offers = self.offers.lock().unwrap();
            if let Some((_, taken)) = offers.iter().find(|(u, _)| u == uri) {
                return *taken;
            }
            let taken = !self.refuses.lock().unwrap().iter().any(|r| request.contains(&format!("sampleFrequency=&quot;{r}&quot;")));
            offers.push((uri.to_string(), taken));
            taken
        }

        fn take_log(&self) -> Vec<String> {
            std::mem::take(&mut self.log.lock().unwrap())
        }

        /// Seconds of audio in the stream that the device was given
        fn offered_secs(&self) -> f64 {
            let uri = self.uri.lock().unwrap().clone();
            let token = uri.split('/').nth(4).unwrap().to_string();
            let bytes = roo_streamer::get_progressive_session(&token).expect("stream").total_bytes;
            bytes as f64 / (44_100.0 * 6.0)
        }
    }

    async fn fake_device(id: &str) -> (Arc<FakeDevice>, DlnaManager) {
        let device = Arc::new(FakeDevice::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/control", listener.local_addr().unwrap());
        let served = device.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let served = served.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buf = [0u8; 8192];
                    while !String::from_utf8_lossy(&request).contains("Envelope>") {
                        match socket.read(&mut buf).await {
                            Ok(n) if n > 0 => request.extend_from_slice(&buf[..n]),
                            _ => return,
                        }
                    }
                    let request = String::from_utf8_lossy(&request);
                    let status = if served.takes(&request) { "200 OK" } else { "500 Internal Server Error" };
                    let body = served.answer(&request);
                    let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = socket.write_all((head + &body).as_bytes()).await;
                });
            }
        });
        let manager = DlnaManager::new();
        manager.set_devices(vec![serde_json::from_value(serde_json::json!({
            "id": id, "name": "Fake", "model": "", "manufacturer": "", "ip": "127.0.0.1",
            "location": url, "av_transport_url": url, "rendering_control_url": url,
        }))
        .unwrap()]);
        (device, manager)
    }

    fn wav_of_30_secs(name: &str) -> String {
        wav_at_rate(name, 44_100)
    }

    fn wav_at_rate(name: &str, rate: u32) -> String {
        let path = std::env::temp_dir().join(format!("roo-{name}-{}.wav", std::process::id()));
        let frames = rate * 30;
        let mut data = Vec::new();
        data.extend_from_slice(b"RIFF");
        data.extend_from_slice(&(36 + frames * 4).to_le_bytes());
        data.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
        data.extend_from_slice(&rate.to_le_bytes());
        data.extend_from_slice(&(rate * 4).to_le_bytes());
        data.extend_from_slice(b"\x04\0\x10\0data");
        data.extend_from_slice(&(frames * 4).to_le_bytes());
        for i in 0..frames {
            let v = ((i as f64 * 0.05).sin() * 3000.0) as i16;
            data.extend_from_slice(&v.to_le_bytes());
            data.extend_from_slice(&v.to_le_bytes());
        }
        std::fs::write(&path, data).unwrap();
        path.to_string_lossy().into_owned()
    }

    type Events = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

    fn recorder() -> (Events, EmitEvent) {
        let events = Events::default();
        let kept = events.clone();
        (events, Arc::new(move |name: &str, value| kept.lock().unwrap().push((name.to_string(), value))))
    }

    async fn play(m: &DlnaManager, emit: &EmitEvent, id: &str, path: &str, start: f64) -> serde_json::Value {
        let track = serde_json::json!({ "title": "t", "sampleRate": 44_100, "duration": 30.0, "filePath": path });
        let options = Some(serde_json::json!({ "sampleRate": 44_100, "gainDb": -3.0 }));
        play_file(m, emit.clone(), m.new_ticket(id), id, track, start, options).await.unwrap()
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.05
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_rebuilt_stream_goes_on_at_the_same_position() {
        let _alone = ALONE.lock().await;
        for ignores_seek in [false, true] {
            let id = format!("resume-{ignores_seek}");
            let path = wav_of_30_secs(&id);
            let (device, manager) = fake_device(&id).await;
            device.ignores_seek.store(ignores_seek, Ordering::Relaxed);
            let (events, emit) = recorder();
            assert_eq!(play(&manager, &emit, &id, &path, 12.0).await["ok"], true);
            *device.position.lock().unwrap() = 1.0;
            tokio::time::sleep(std::time::Duration::from_millis(900)).await;

            assert!(near(device.offered_secs(), 18.0), "{}", device.offered_secs());
            assert!(!device.take_log().iter().any(|c| c.starts_with("Seek")), "the stream begins at the position already");
            let progress = events.lock().unwrap().last().unwrap().1.clone();
            assert_eq!((progress["currentSec"].as_f64(), progress["durationSec"].as_f64()), (Some(13.0), Some(42.0)));

            // A little ahead: the device jumps inside its stream. Far ahead, where nothing has been
            // rendered, and back: the stream has to be built again.
            seek_file(&manager, emit.clone(), &id, 14.0).await.unwrap();
            assert_eq!(device.take_log(), ["Seek 2"]);
            seek_file(&manager, emit.clone(), &id, 25.0).await.unwrap();
            assert!(near(device.offered_secs(), 5.0), "{}", device.offered_secs());
            seek_file(&manager, emit.clone(), &id, 5.0).await.unwrap();
            assert!(near(device.offered_secs(), 25.0), "{}", device.offered_secs());
            assert!(!device.take_log().iter().any(|c| c.starts_with("Seek")));

            // While paused nothing may start to sound, and the chosen position is shown
            manager.pause(&id).await.unwrap();
            device.take_log();
            seek_file(&manager, emit.clone(), &id, 2.0).await.unwrap();
            assert!(device.take_log().is_empty());
            tokio::time::sleep(std::time::Duration::from_millis(1300)).await;
            assert_eq!(events.lock().unwrap().last().unwrap().1["currentSec"].as_f64(), Some(2.0));
            resume_file(&manager, emit.clone(), &id).await.unwrap();
            assert!(near(device.offered_secs(), 28.0), "{}", device.offered_secs());
            assert_eq!(*device.transport.lock().unwrap(), "PLAYING");
            manager.stop(&id).await.unwrap();
            let _ = std::fs::remove_file(path);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_track_that_followed_without_a_gap_can_be_built_again() {
        let _alone = ALONE.lock().await;
        let id = "followed";
        let (first, second) = (wav_of_30_secs("followed-1"), wav_of_30_secs("followed-2"));
        let (device, manager) = fake_device(id).await;
        let (events, emit) = recorder();
        assert_eq!(play(&manager, &emit, id, &first, 20.0).await["ok"], true);
        let track = serde_json::json!({ "sampleRate": 44_100, "duration": 30.0, "filePath": second });
        let options = Some(serde_json::json!({ "sampleRate": 44_100, "gainDb": -6.0 }));
        assert_eq!(queue_file(&manager, id.to_string(), track, options.clone()).await.unwrap()["ok"], true);

        let next = device.next_uri.lock().unwrap().clone();
        *device.uri.lock().unwrap() = next;
        *device.position.lock().unwrap() = 1.0;
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        assert!(events.lock().unwrap().iter().any(|(name, _)| name == "dlna:gaplessAdvanced"));
        device.take_log();

        seek_file(&manager, emit.clone(), id, 25.0).await.unwrap();
        assert!(near(device.offered_secs(), 5.0), "{}", device.offered_secs());
        assert!(!device.take_log().iter().any(|c| c.starts_with("Seek")));
        let streams = DLNA_STREAMS.lock().unwrap();
        assert_eq!((streams[id].track["filePath"].as_str(), &streams[id].dsp_options), (Some(second.as_str()), &options));
        drop(streams);
        manager.stop(id).await.unwrap();
        let _ = (std::fs::remove_file(first), std::fs::remove_file(second));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn other_effects_do_not_disturb_the_device() {
        let _alone = ALONE.lock().await;
        let id = "effects";
        let path = wav_of_30_secs(id);
        let (device, manager) = fake_device(id).await;
        let (_, emit) = recorder();
        assert_eq!(play(&manager, &emit, id, &path, 5.0).await["ok"], true);
        device.take_log();
        let track = serde_json::json!({ "sampleRate": 44_100, "duration": 30.0, "filePath": path });
        let change = |options: serde_json::Value| change_file_effects(&manager, id, &track, Some(options));

        let to = change(serde_json::json!({ "sampleRate": 44_100, "gainDb": -9.0 })).await;
        let StreamChange::Changed { at_sec } = to else { panic!("{to:?}") };
        assert!(at_sec > 5.0 && at_sec < 15.0, "{at_sec}");
        assert_eq!(change(serde_json::json!({ "sampleRate": 88_200, "gainDb": -9.0 })).await, StreamChange::Impossible);
        assert!(device.take_log().is_empty());

        // What was sent before the change is not played again after a jump back
        let ahead = at_sec.ceil() + 1.0;
        while !roo_streamer::stream_reaches(&manager.device_token(id).unwrap(), ahead - 5.0) {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        seek_file(&manager, emit.clone(), id, ahead).await.unwrap();
        assert_eq!(device.take_log(), [format!("Seek {}", ahead - 5.0)]);
        seek_file(&manager, emit.clone(), id, 5.0).await.unwrap();
        assert!(device.take_log().contains(&"SetAVTransportURI".to_string()));
        let options = DLNA_STREAMS.lock().unwrap()[id].dsp_options.clone();
        assert_eq!(options.unwrap()["gainDb"], -9.0);
        manager.stop(id).await.unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn dsd_of_the_other_family_comes_before_pcm() {
        let _alone = ALONE.lock().await;
        let id = "family";
        let path = wav_at_rate(id, 48_000);
        let (device, manager) = fake_device(id).await;
        let track = serde_json::json!({ "sampleRate": 48_000, "duration": 30.0, "filePath": path });
        let play = |family_48k: bool| {
            let (_, emit) = recorder();
            let options = serde_json::json!({ "sampleRate": 2_822_400, "dsdMode": "dsd64", "dsd48k": family_48k });
            play_file(&manager, emit, manager.new_ticket(id), id, track.clone(), 0.0, Some(options))
        };
        let attempts = || std::mem::take(&mut *device.offers.lock().unwrap()).len();

        let res = play(true).await.unwrap();
        assert_eq!((&res["dsdHz"], &res["dsd48kRefused"], attempts()), (&3_072_000.into(), &serde_json::Value::Null, 1));

        *device.refuses.lock().unwrap() = vec![3_072_000];
        let res = play(true).await.unwrap();
        assert_eq!((&res["dsdHz"], &res["dsd48kRefused"], attempts()), (&2_822_400.into(), &true.into(), 2));
        // The next one goes the right way at once, until the option is switched off
        let res = play(true).await.unwrap();
        assert_eq!((&res["dsdHz"], &res["dsd48kRefused"], attempts()), (&2_822_400.into(), &true.into(), 1));
        play(false).await.unwrap();
        device.refuses.lock().unwrap().clear();
        assert_eq!(play(true).await.unwrap()["dsdHz"], 3_072_000);

        *device.refuses.lock().unwrap() = vec![3_072_000, 2_822_400];
        let res = play(true).await.unwrap();
        assert_eq!((&res["fallback"], &res["fallbackRate"]), (&true.into(), &88_200.into()));
        assert!(!REFUSES_DSD_48K.lock().unwrap().contains(id));
        manager.stop(id).await.unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn quick_changes_end_with_the_last_one() {
        let _alone = ALONE.lock().await;
        let id = "quick";
        let path = wav_of_30_secs(id);
        let (device, manager) = fake_device(id).await;
        let (_, emit) = recorder();
        let options = Some(serde_json::json!({ "sampleRate": 44_100, "gainDb": -3.0 }));
        let track = serde_json::json!({ "sampleRate": 44_100, "duration": 30.0, "filePath": path });
        let tickets = [3.0, 6.0, 9.0].map(|start| (manager.new_ticket(id), start));
        let [a, b, c] = tickets.map(|(ticket, start)| play_file(&manager, emit.clone(), ticket, id, track.clone(), start, options.clone()));
        let (c, b, a) = tokio::join!(c, b, a);
        let (a, b, c) = (a.unwrap(), b.unwrap(), c.unwrap());
        assert_eq!((&a["cancelled"], &b["cancelled"], &c["ok"]), (&true.into(), &true.into(), &true.into()));
        assert!(near(device.offered_secs(), 21.0), "{}", device.offered_secs());

        // One that arrives while another is on its way to the device replaces it
        device.take_log();
        let first = play(&manager, &emit, id, &path, 3.0);
        let second = async {
            while !device.log.lock().unwrap().contains(&"SetAVTransportURI".to_string()) {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            play(&manager, &emit, id, &path, 9.0).await
        };
        let (a, c) = tokio::join!(first, second);
        assert_eq!((&a["cancelled"], &c["ok"]), (&true.into(), &true.into()));
        assert!(near(device.offered_secs(), 21.0), "{}", device.offered_secs());
        assert_eq!(device.take_log().iter().filter(|c| *c == "Play").count(), 1);
        manager.stop(id).await.unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_untouched_dsd_file_is_offered_whole_and_the_device_jumps() {
        let _alone = ALONE.lock().await;
        let id = "dsd";
        let path = std::env::temp_dir().join(format!("roo-dsd-{}.dsf", std::process::id()));
        std::fs::write(&path, vec![0u8; 4096]).unwrap();
        let (device, manager) = fake_device(id).await;
        let (events, emit) = recorder();
        let track = serde_json::json!({ "sampleRate": 2_822_400, "duration": 30.0, "filePath": path.to_string_lossy() });
        let res = play_file(&manager, emit.clone(), manager.new_ticket(id), id, track, 12.0, None).await.unwrap();
        assert_eq!(res["ok"], true);
        tokio::time::sleep(std::time::Duration::from_millis(900)).await;
        assert!(device.take_log().contains(&"Seek 12".to_string()));
        assert_eq!(events.lock().unwrap().last().unwrap().1["currentSec"].as_f64(), Some(12.0));
        seek_file(&manager, emit, id, 4.0).await.unwrap();
        assert_eq!(device.take_log(), ["Seek 4"]);
        manager.stop(id).await.unwrap();
        let _ = std::fs::remove_file(path);
    }
}
