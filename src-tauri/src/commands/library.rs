use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use super::file_dialog::file_dialog;
use tauri::{AppHandle, Emitter, Manager, State};
use roo_dsp::{AlbumLoudnessAccumulator, Bs1770Analyzer, ReplayGainAnalysis};
use roo_library::{
    canonical_album_key_for_track, compute_listening_analytics, extract_artist_credits_from_track,
    extract_credits_from_audio_file, parse_credit_inputs, scan_directory_incremental,
    test_samba_share, AlbumCreditFlags, AlbumCreditsLookupInput, AlbumStatusInput,
    AnalyticsLedgerInput, CatalogPayload, CreditRecord, LibraryCatalog, LibraryDatabase,
    ListeningAnalyticsOutput, RecommendedAlbumHit, TrackPatch, TrackRecord,
};
use crate::commands::tidal::{TidalBgApiError, TidalReplayGainMeta, TidalState};

struct ReplayGainWorkerLifecycle {
    running: bool,
    rescan_pending: bool,
}

pub struct ReplayGainScanControl {
    pub enabled: AtomicBool,
    pub scanning: AtomicBool,
    pub playback_paused: AtomicBool,
    pub paused_waiting: AtomicBool,
    pub generation: AtomicU64,
    pub processed: AtomicUsize,
    pub total: AtomicUsize,
    cancel_flag: std::sync::Mutex<Option<Arc<AtomicBool>>>,
    pause_lock: std::sync::Mutex<()>,
    pause_cvar: std::sync::Condvar,
    state_notify: tokio::sync::Notify,
    lifecycle: std::sync::Mutex<ReplayGainWorkerLifecycle>,
    worker_mutex: tokio::sync::Mutex<()>,
}

impl ReplayGainScanControl {
    pub fn new(initial_enabled: bool) -> Arc<Self> {
        Arc::new(Self {
            enabled: AtomicBool::new(initial_enabled),
            scanning: AtomicBool::new(false),
            playback_paused: AtomicBool::new(false),
            paused_waiting: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            processed: AtomicUsize::new(0),
            total: AtomicUsize::new(0),
            cancel_flag: std::sync::Mutex::new(None),
            pause_lock: std::sync::Mutex::new(()),
            pause_cvar: std::sync::Condvar::new(),
            state_notify: tokio::sync::Notify::new(),
            lifecycle: std::sync::Mutex::new(ReplayGainWorkerLifecycle {
                running: false,
                rescan_pending: false,
            }),
            worker_mutex: tokio::sync::Mutex::new(()),
        })
    }

    pub fn cancel_current(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut guard) = self.cancel_flag.lock() {
            if let Some(flag) = guard.take() {
                flag.store(true, Ordering::SeqCst);
            }
        }
        if let Ok(mut lc) = self.lifecycle.lock() {
            lc.rescan_pending = false;
        }
        self.scanning.store(false, Ordering::SeqCst);
        self.paused_waiting.store(false, Ordering::SeqCst);
        let _pguard = self.pause_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.pause_cvar.notify_all();
        self.state_notify.notify_waiters();
    }

    /// Update whether music playback is currently active; pauses or resumes analysis immediately.
    pub fn set_playback_paused(&self, paused: bool) -> bool {
        let _pguard = self.pause_lock.lock().unwrap_or_else(|e| e.into_inner());
        let prev = self.playback_paused.swap(paused, Ordering::SeqCst);
        if paused {
            self.scanning.store(false, Ordering::SeqCst);
        }
        self.pause_cvar.notify_all();
        self.state_notify.notify_waiters();
        prev
    }

    pub fn status_json(&self, current_track: Option<&str>) -> serde_json::Value {
        let enabled = self.enabled.load(Ordering::SeqCst);
        let playback_paused = self.playback_paused.load(Ordering::SeqCst);
        let processed = self.processed.load(Ordering::SeqCst);
        let total = self.total.load(Ordering::SeqCst);
        let running = self
            .lifecycle
            .lock()
            .map(|lc| lc.running)
            .unwrap_or(false);
        let paused_by_playback = enabled
            && playback_paused
            && (self.paused_waiting.load(Ordering::SeqCst) || (running && total > processed));
        let scanning = enabled && !playback_paused && self.scanning.load(Ordering::SeqCst);
        serde_json::json!({
            "enabled": enabled,
            "scanning": scanning,
            "pausedByPlayback": paused_by_playback,
            "processed": processed,
            "total": total,
            "currentTrack": if scanning { current_track } else { None },
        })
    }
}

#[derive(Default)]
pub struct FolderScanControl {
    cancel_flag: std::sync::Mutex<Option<Arc<AtomicBool>>>,
}

impl FolderScanControl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Starts a new scan token, canceling any previously active scan token first.
    pub fn begin_scan(&self) -> Arc<AtomicBool> {
        let token = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.cancel_flag.lock() {
            if let Some(prev) = guard.replace(token.clone()) {
                prev.store(true, Ordering::SeqCst);
            }
        }
        token
    }

    /// Clears the stored scan token only if it matches `token`.
    pub fn finish_scan(&self, token: &Arc<AtomicBool>) {
        if let Ok(mut guard) = self.cancel_flag.lock() {
            if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, token)) {
                *guard = None;
            }
        }
    }

    /// Signals cancellation for the currently running folder scan (if any).
    pub fn cancel_current(&self) -> bool {
        if let Ok(guard) = self.cancel_flag.lock() {
            if let Some(flag) = guard.as_ref() {
                flag.store(true, Ordering::SeqCst);
                return true;
            }
        }
        false
    }
}

pub struct BootPreloadedLibrary {
    pub tracks: Arc<Vec<TrackRecord>>,
    pub folders: Vec<String>,
    pub catalog: roo_library::CatalogPayload,
}

/// Why library.db could not be opened. The player then runs on an empty library that is not saved.
pub static OPEN_ERROR: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub struct LibraryState {
    pub db: Arc<LibraryDatabase>,
    pub covers_dir: PathBuf,
    pub rg_scan: Arc<ReplayGainScanControl>,
    pub credits_scan_generation: Arc<AtomicU64>,
    pub folder_scan: Arc<FolderScanControl>,
    pub catalog_cache: Arc<std::sync::RwLock<Option<Arc<LibraryCatalog>>>>,
    pub tracks_cache: Arc<std::sync::RwLock<Option<Arc<Vec<TrackRecord>>>>>,
    pub boot_preload: Arc<tokio::sync::Mutex<Option<tokio::task::JoinHandle<Result<BootPreloadedLibrary, String>>>>>,
}

fn build_saved_library_payload(
    db: Arc<LibraryDatabase>,
    cache: Arc<std::sync::RwLock<Option<Arc<LibraryCatalog>>>>,
    tracks_cache: Arc<std::sync::RwLock<Option<Arc<Vec<TrackRecord>>>>>,
) -> Result<BootPreloadedLibrary, String> {
    let mut tracks = db.get_all_tracks().map_err(|e| e.to_string())?;
    let orig_genres: Vec<String> = tracks.iter().map(|t| t.genre.clone()).collect();
    let built = Arc::new(LibraryCatalog::build_from_tracks(&mut tracks));
    // Persist canonicalized genres back to SQLite incrementally only for rows that changed
    let genre_patches: Vec<roo_library::TrackPatch> = tracks
        .iter()
        .zip(orig_genres.iter())
        .filter(|(t, orig)| !t.id.is_empty() && t.genre != **orig)
        .map(|(t, _)| roo_library::TrackPatch {
            id: t.id.clone(),
            genre: Some(t.genre.clone()),
            ..Default::default()
        })
        .collect();
    if !genre_patches.is_empty() {
        let _ = db.update_tracks_partial(&genre_patches);
    }
    let catalog_payload = built.payload.clone();
    let tracks_arc = Arc::new(tracks);
    if let Ok(mut guard) = cache.write() {
        *guard = Some(built);
    }
    if let Ok(mut guard) = tracks_cache.write() {
        *guard = Some(Arc::clone(&tracks_arc));
    }
    let folders = db.get_folders().map_err(|e| e.to_string())?;
    Ok(BootPreloadedLibrary {
        tracks: tracks_arc,
        folders,
        catalog: catalog_payload,
    })
}

impl LibraryState {
    pub fn invalidate_catalog(&self) {
        if let Ok(mut guard) = self.catalog_cache.write() {
            *guard = None;
        }
        if let Ok(mut guard) = self.tracks_cache.write() {
            *guard = None;
        }
        if let Ok(mut guard) = self.boot_preload.try_lock() {
            *guard = None;
        }
    }

    pub fn start_boot_preload(&self) {
        let db = self.db.clone();
        let cache = self.catalog_cache.clone();
        let tracks_cache = self.tracks_cache.clone();
        let handle = tokio::task::spawn_blocking(move || build_saved_library_payload(db, cache, tracks_cache));
        if let Ok(mut guard) = self.boot_preload.try_lock() {
            *guard = Some(handle);
        }
        // Tidy up once the library is on screen, so that starting the player is not delayed
        let db = self.db.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let _ = tokio::task::spawn_blocking(move || match db.remove_misread_credits() {
                Ok(0) => {}
                Ok(n) => tracing::info!("Removed {} credit rows that were not people", n),
                Err(e) => tracing::warn!("Could not remove misread credits: {}", e),
            })
            .await;
        });
    }

    pub async fn get_or_build_catalog(&self) -> Result<Arc<LibraryCatalog>, String> {
        if let Ok(guard) = self.catalog_cache.read() {
            if let Some(ref cached) = *guard {
                return Ok(cached.clone());
            }
        }
        let db = self.db.clone();
        let cache = self.catalog_cache.clone();
        let tracks_cache = self.tracks_cache.clone();
        tokio::task::spawn_blocking(move || -> Result<Arc<LibraryCatalog>, String> {
            let mut tracks = db.get_all_tracks().map_err(|e| e.to_string())?;
            let built = Arc::new(LibraryCatalog::build_from_tracks(&mut tracks));
            if let Ok(mut guard) = cache.write() {
                *guard = Some(built.clone());
            }
            if let Ok(mut guard) = tracks_cache.write() {
                *guard = Some(Arc::new(tracks));
            }
            Ok(built)
        })
        .await
        .map_err(|e| format!("catalog build join error: {}", e))?
    }
}

#[tauri::command]
pub async fn dialog_select_folder(app: AppHandle) -> Result<Option<String>, String> {
    let folder = file_dialog(&app, |dialog| dialog.pick_folder()).await?;
    Ok(folder.map(|f| f.to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn dialog_select_network_folder(app: AppHandle) -> Result<Option<String>, String> {
    dialog_select_folder(app).await
}

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Helper to spawn a hidden command on Windows without flashing a console window.
fn hidden_command(program: &str) -> std::process::Command {
    #[allow(unused_mut)]
    let mut cmd = std::process::Command::new(program);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Detect active local IPv4 address(es) for LAN scanning.
fn detect_local_ipv4s() -> Vec<std::net::Ipv4Addr> {
    let mut ips = Vec::new();
    // Primary outbound LAN interface via UDP route probe (no packet sent)
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(std::net::SocketAddr::V4(v4)) = sock.local_addr() {
                let ip = *v4.ip();
                if !ip.is_loopback() && !ip.is_link_local() && !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
        }
    }
    ips
}

/// RFC 1002 NetBIOS Node Status (NBSTAT) UDP port 137 query to resolve NAS / Windows hostname in ~5 ms.
async fn query_netbios_hostname(ip: std::net::Ipv4Addr) -> Option<String> {
    let sock = tokio::net::UdpSocket::bind("0.0.0.0:0").await.ok()?;
    let mut pkt = [0u8; 50];
    pkt[0] = 0x13; pkt[1] = 0x37; // Transaction ID
    pkt[5] = 0x01; // QDCOUNT = 1
    pkt[12] = 0x20; // Name length = 32
    pkt[13] = 0x43; pkt[14] = 0x4b; // '*'
    for i in (15..45).step_by(2) {
        pkt[i] = 0x41;
        pkt[i + 1] = 0x41;
    }
    pkt[45] = 0x00; // Terminator
    pkt[46] = 0x00; pkt[47] = 0x21; // QTYPE = NBSTAT
    pkt[48] = 0x00; pkt[49] = 0x01; // QCLASS = IN

    let target = std::net::SocketAddr::from((ip, 137));
    sock.send_to(&pkt, target).await.ok()?;

    let mut buf = [0u8; 1024];
    let (n, _) = tokio::time::timeout(
        std::time::Duration::from_millis(350),
        sock.recv_from(&mut buf),
    ).await.ok()?.ok()?;

    if n < 57 {
        return None;
    }
    let num_names = buf[56] as usize;
    let mut offset = 57usize;
    for _ in 0..num_names {
        if offset + 18 > n {
            break;
        }
        let suffix = buf[offset + 15];
        let flags = u16::from_be_bytes([buf[offset + 16], buf[offset + 17]]);
        let is_group = (flags & 0x8000) != 0;
        if suffix == 0x00 && !is_group {
            let raw = &buf[offset..offset + 15];
            let name = String::from_utf8_lossy(raw).trim().to_string();
            if !name.is_empty() {
                return Some(name);
            }
        }
        offset += 18;
    }
    None
}

/// Enumerate public Disk shares on a Windows/Samba server via `net view \\<ip>` (UTF-8 codepage, hidden).
#[cfg(target_os = "windows")]
fn enumerate_smb_shares(ip: &str) -> Vec<serde_json::Value> {
    let mut shares = Vec::new();
    let out = hidden_command("cmd")
        .args(["/C", &format!("chcp 65001 >nul && net view \\\\{}", ip)])
        .output();
    let Ok(output) = out else {
        return shares;
    };
    if !output.status.success() {
        return shares;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut in_table = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("-----") {
            in_table = true;
            continue;
        }
        if !in_table {
            continue;
        }
        if trimmed.is_empty()
            || trimmed.starts_with("The command completed")
            || trimmed.starts_with("命令已經成功")
            || trimmed.starts_with("命令成功")
        {
            break;
        }
        // Columns separated by whitespace: <ShareName>  Disk|磁碟|磁盘  [UsedAs]  [Comment...]
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if tokens.len() >= 2 {
            // Find the type token ("Disk", "磁碟", "磁盘")
            if let Some(type_pos) = tokens.iter().position(|&t| t.eq_ignore_ascii_case("Disk") || t == "磁碟" || t == "磁盘") {
                if type_pos >= 1 {
                    let name = tokens[..type_pos].join(" ");
                    if !name.is_empty() && !name.ends_with('$') {
                        let comment = if type_pos + 1 < tokens.len() {
                            tokens[type_pos + 1..].join(" ")
                        } else {
                            String::new()
                        };
                        shares.push(serde_json::json!({
                            "name": name,
                            "comment": comment,
                        }));
                    }
                }
            }
        }
    }
    shares
}

#[cfg(not(target_os = "windows"))]
fn enumerate_smb_shares(ip: &str) -> Vec<serde_json::Value> {
    let mut shares = Vec::new();
    #[cfg(target_os = "macos")]
    if let Ok(output) = hidden_command("smbutil").args(["view", "-N", &format!("//{}", ip)]).output() {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            for line in text.lines() {
                let trimmed = line.trim();
                let tokens: Vec<&str> = trimmed.split_whitespace().collect();
                if tokens.len() >= 2 {
                    if let Some(pos) = tokens.iter().position(|&t| t.eq_ignore_ascii_case("Disk")) {
                        if pos >= 1 {
                            let name = tokens[..pos].join(" ");
                            if !name.is_empty() && !name.ends_with('$') {
                                let comment = if pos + 1 < tokens.len() { tokens[pos + 1..].join(" ") } else { String::new() };
                                shares.push(serde_json::json!({ "name": name, "comment": comment }));
                            }
                        }
                    }
                }
            }
        }
    }
    let _ = ip;
    shares
}

#[tauri::command]
pub async fn samba_test_share(unc_path: String) -> Result<bool, String> {
    tokio::task::spawn_blocking(move || test_samba_share(&unc_path).map_err(|e| e.to_string()))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn samba_connect_and_scan(
    _app: AppHandle,
    _state: State<'_, LibraryState>,
    params: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let host = params
        .get("host")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .trim_start_matches(['\\', '/'])
        .to_string();
    let share = params
        .get("share")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .trim_matches(['\\', '/'])
        .to_string();
    let sub_path = params
        .get("subPath")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .trim_matches(['\\', '/'])
        .replace('/', "\\");
    let username = params
        .get("username")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let password = params
        .get("password")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let (unc_base, unc_full) = if !host.is_empty() && !share.is_empty() {
        let base = format!("\\\\{}\\{}", host, share);
        let full = if sub_path.is_empty() {
            base.clone()
        } else {
            format!("{}\\{}", base, sub_path)
        };
        (base, full)
    } else if let Some(raw_unc) = params.get("uncPath").and_then(|v| v.as_str()) {
        let u = raw_unc.trim().to_string();
        (u.clone(), u)
    } else {
        return Ok(serde_json::json!({
            "success": false,
            "error": "請輸入有效的伺服器 IP/主機名稱與共用名稱 (Share Name)"
        }));
    };

    tokio::task::spawn_blocking(move || {
        #[cfg(target_os = "windows")]
        {
            // Authenticate with `net use` when credentials are provided
            if !username.is_empty() {
                let user_arg = format!("/user:{}", username);
                let run_net_use = || {
                    let mut cmd = hidden_command("net");
                    cmd.arg("use").arg(&unc_base);
                    if !password.is_empty() {
                        cmd.arg(&password);
                    } else {
                        cmd.arg("");
                    }
                    cmd.arg(&user_arg).arg("/persistent:no");
                    cmd.output()
                };

                if let Ok(out) = run_net_use() {
                    if !out.status.success() {
                        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
                        // Error 1219: existing session conflict -> disconnect share & retry once
                        if stderr.contains("1219") {
                            let _ = hidden_command("net")
                                .args(["use", &unc_base, "/delete", "/y"])
                                .output();
                            if let Ok(retry_out) = run_net_use() {
                                if !retry_out.status.success() {
                                    let err_msg = String::from_utf8_lossy(&retry_out.stderr).trim().to_string();
                                    return serde_json::json!({
                                        "success": false,
                                        "error": if err_msg.is_empty() { "Windows SMB 認證失敗，請檢查帳號密碼或先中斷既有連線。".to_string() } else { err_msg }
                                    });
                                }
                            }
                        } else {
                            let err_msg = stderr.trim().to_string();
                            return serde_json::json!({
                                "success": false,
                                "error": if err_msg.is_empty() { "Windows SMB 認證失敗，請檢查 IP、共用名稱或帳密。".to_string() } else { err_msg }
                            });
                        }
                    }
                }
            }

            // Verify directory accessibility
            match std::fs::read_dir(&unc_full) {
                Ok(_) => serde_json::json!({
                    "success": true,
                    "uncPath": unc_full
                }),
                Err(e) => serde_json::json!({
                    "success": false,
                    "error": format!("無法存取 {}（{}）", unc_full, e)
                }),
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            // On macOS/Linux, check if the share is already mounted (e.g., `/Volumes/<share>`),
            // or mount via `mount_smbfs` into a user cache folder when host + share are given.
            let _ = (&unc_base, &username, &password);
            let direct_path = unc_full.replace('\\', "/");
            if std::fs::read_dir(&direct_path).is_ok() {
                return serde_json::json!({ "success": true, "uncPath": direct_path });
            }
            if !share.is_empty() {
                let vol_path = if sub_path.is_empty() {
                    format!("/Volumes/{}", share)
                } else {
                    format!("/Volumes/{}/{}", share, sub_path.replace('\\', "/"))
                };
                if std::fs::read_dir(&vol_path).is_ok() {
                    return serde_json::json!({ "success": true, "uncPath": vol_path });
                }
            }
            serde_json::json!({
                "success": false,
                "error": "請先在 Finder「前往 ➔ 連接伺服器 (Cmd+K)」掛載 smb:// 共用資料夾，然後在下方選擇本機 /Volumes 資料夾"
            })
        }
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn samba_discover_servers() -> Result<serde_json::Value, String> {
    let local_ips = detect_local_ipv4s();
    if local_ips.is_empty() {
        return Ok(serde_json::json!({
            "success": true,
            "servers": []
        }));
    }

    // Deduplicate /24 prefixes from active local LAN interface(s)
    let mut prefixes: Vec<[u8; 3]> = Vec::new();
    for ip in &local_ips {
        let o = ip.octets();
        let p = [o[0], o[1], o[2]];
        if !prefixes.contains(&p) {
            prefixes.push(p);
        }
    }

    // Concurrently probe TCP port 445 across the /24 subnet(s)
    let mut handles = Vec::new();
    for prefix in prefixes {
        for host_octet in 1u8..=254u8 {
            let ip = std::net::Ipv4Addr::new(prefix[0], prefix[1], prefix[2], host_octet);
            if local_ips.contains(&ip) {
                continue; // skip own PC
            }
            handles.push(tokio::spawn(async move {
                let addr = std::net::SocketAddr::from((ip, 445));
                match tokio::time::timeout(
                    std::time::Duration::from_millis(350),
                    tokio::net::TcpStream::connect(addr),
                )
                .await
                {
                    Ok(Ok(_stream)) => Some(ip),
                    _ => None,
                }
            }));
        }
    }

    let mut responsive_ips = Vec::new();
    for h in handles {
        if let Ok(Some(ip)) = h.await {
            responsive_ips.push(ip);
        }
    }
    responsive_ips.sort();

    // Resolve NetBIOS hostnames & enumerate public shares concurrently
    let mut detail_handles = Vec::new();
    for ip in responsive_ips {
        detail_handles.push(tokio::spawn(async move {
            let ip_str = ip.to_string();
            let host_name = query_netbios_hostname(ip)
                .await
                .unwrap_or_else(|| ip_str.clone());
            let ip_for_shares = ip_str.clone();
            let shares = tokio::time::timeout(
                std::time::Duration::from_secs(3),
                tokio::task::spawn_blocking(move || enumerate_smb_shares(&ip_for_shares)),
            )
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default();

            serde_json::json!({
                "ip": ip_str,
                "hostName": host_name,
                "serverDesc": "SAMBA / NAS 伺服器 (SMB 445)",
                "shares": shares
            })
        }));
    }

    let mut servers = Vec::new();
    for h in detail_handles {
        if let Ok(srv) = h.await {
            servers.push(srv);
        }
    }

    Ok(serde_json::json!({
        "success": true,
        "servers": servers
    }))
}

#[tauri::command]
pub async fn library_cancel_scan(
    state: State<'_, LibraryState>,
) -> Result<serde_json::Value, String> {
    let canceled = state.folder_scan.cancel_current();
    Ok(serde_json::json!({
        "ok": true,
        "canceled": canceled
    }))
}

#[tauri::command]
pub async fn library_scan_folder(
    app: AppHandle,
    state: State<'_, LibraryState>,
    folder_path: String,
) -> Result<serde_json::Value, String> {
    let covers = state.covers_dir.clone();
    let app_clone = app.clone();
    let scan_path = folder_path.clone();
    let cancel_token = state.folder_scan.begin_scan();
    let cancel_for_worker = cancel_token.clone();
    let folder_scan_ctrl = state.folder_scan.clone();
    let scan_db = state.db.clone();

    let scan_result = tokio::task::spawn_blocking(move || {
        let p = Path::new(&scan_path);
        // Without recorded file states (e.g. database upgrade postponed) every file is read
        let known = scan_db.get_scanned_file_states().unwrap_or_default();
        let mut outcome = scan_directory_incremental(p, &covers, &known, &cancel_for_worker, move |prog| {
            let _ = app_clone.emit("library:scanProgress", serde_json::json!({
                "current": prog.current,
                "total": prog.total,
                "file": prog.file,
                "currentFile": prog.file
            }));
        })?;
        let moved = if cancel_for_worker.load(Ordering::SeqCst) {
            Vec::new()
        } else {
            scan_db.adopt_moved_files(&mut outcome)?
        };
        anyhow::Ok((outcome, moved))
    })
    .await;

    folder_scan_ctrl.finish_scan(&cancel_token);

    let (outcome, moved) = scan_result
        .map_err(|e| format!("scan task join error: {}", e))?
        .map_err(|e| e.to_string())?;

    // Songs that were moved in the library have to be reported, even if the scan is stopped now
    if outcome.canceled || (moved.is_empty() && cancel_token.load(Ordering::SeqCst)) {
        return Ok(serde_json::json!({
            "ok": false,
            "canceled": true,
            "folderPath": folder_path,
            "scannedCount": outcome.tracks.len()
        }));
    }

    let scanned_tracks = outcome.tracks;
    let scanned_credits = outcome.credits;

    let mut stored = state.db.bulk_upsert_tracks(&scanned_tracks).is_ok();
    if !scanned_tracks.is_empty() {
        let mut status_map: std::collections::HashMap<String, AlbumStatusInput> = std::collections::HashMap::new();
        for t in &scanned_tracks {
            let a_key = canonical_album_key_for_track(t);
            status_map.entry(a_key.clone()).or_insert_with(|| AlbumStatusInput {
                album_key: a_key,
                source: "local_tag".to_string(),
                credit_count: 0,
                album_title: t.album.clone(),
                album_artist: if t.album_artist.trim().is_empty() { t.artist.clone() } else { t.album_artist.clone() },
                is_tidal: false,
                tidal_album_id: None,
                year: t.year,
                cover_path: t.cover_path.clone(),
            });
        }
        for c in &scanned_credits {
            if let Some(st) = status_map.get_mut(&c.album_key) {
                st.credit_count += 1;
            }
        }
        let statuses: Vec<AlbumStatusInput> = status_map.into_values().collect();
        stored &= state.db.upsert_credits(&scanned_credits, &statuses).is_ok();
    }
    // Only skip these files next time if everything read from them has been saved
    if stored {
        let _ = state.db.set_scanned_file_stamps(&outcome.stamps);
    }
    let _ = state.db.save_file_genres(&outcome.genres);
    let _ = state.db.add_folder(&folder_path);

    let found = outcome.found;
    let scanned_folder = folder_path.clone();
    let all_tracks = {
        let db = state.db.clone();
        let cache = state.catalog_cache.clone();
        let tracks_cache = state.tracks_cache.clone();
        tokio::task::spawn_blocking(move || -> Result<(Vec<TrackRecord>, CatalogPayload), String> {
            if let Err(e) = db.mark_missing_files(Path::new(&scanned_folder), &found) {
                tracing::warn!("Could not mark missing files: {}", e);
            }
            db.refresh_genres().map_err(|e| e.to_string())?;
            let mut all_tracks = db.get_all_tracks().map_err(|e| e.to_string())?;
            let built = Arc::new(LibraryCatalog::build_from_tracks(&mut all_tracks));
            let payload = built.payload.clone();
            if let Ok(mut guard) = cache.write() {
                *guard = Some(built);
            }
            if let Ok(mut guard) = tracks_cache.write() {
                *guard = Some(Arc::new(all_tracks.clone()));
            }
            Ok((all_tracks, payload))
        })
        .await
        .map_err(|e| format!("scan catalog join error: {}", e))??
    };
    let all_folders = state.db.get_folders().map_err(|e| e.to_string())?;

    Ok(serde_json::json!({
        "ok": true,
        "tracks": all_tracks.0,
        "folders": all_folders,
        "catalog": all_tracks.1,
        "newCount": scanned_tracks.len(),
        "moved": moved,
        "missing": state.db.missing_track_ids().unwrap_or_default(),
        "folderPath": folder_path
    }))
}

/// Takes the songs whose file is gone out of the library (see `remove_missing_tracks`).
#[tauri::command]
pub async fn library_remove_missing(state: State<'_, LibraryState>) -> Result<serde_json::Value, String> {
    let db = state.db.clone();
    let cache = state.catalog_cache.clone();
    let tracks_cache = state.tracks_cache.clone();
    tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let removed = db.remove_missing_tracks().map_err(|e| e.to_string())?;
        let mut tracks = db.get_all_tracks().map_err(|e| e.to_string())?;
        let built = Arc::new(LibraryCatalog::build_from_tracks(&mut tracks));
        let catalog = built.payload.clone();
        if let Ok(mut guard) = cache.write() {
            *guard = Some(built);
        }
        let result = serde_json::json!({
            "removed": removed,
            "tracks": tracks,
            "catalog": catalog,
            "missing": db.missing_track_ids().unwrap_or_default()
        });
        if let Ok(mut guard) = tracks_cache.write() {
            *guard = Some(Arc::new(tracks));
        }
        Ok(result)
    })
    .await
    .map_err(|e| format!("remove missing join error: {}", e))?
}

fn spawn_legacy_rg_source_backfill_once(app: AppHandle, db: Arc<LibraryDatabase>) {
    static BACKFILL_STARTED: AtomicBool = AtomicBool::new(false);
    if BACKFILL_STARTED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    tokio::spawn(async move {
        let _ = tokio::task::spawn_blocking(move || {
            let Ok(pending) = db.get_local_tracks_missing_rg_source() else {
                return;
            };
            if pending.is_empty() {
                return;
            }
            let mut db_updates: Vec<(String, String)> = Vec::with_capacity(100);
            let mut ui_updates: Vec<serde_json::Value> = Vec::with_capacity(100);
            for (id, path) in pending {
                if let Some(has_tag) = roo_library::file_has_replaygain_tag(Path::new(&path)) {
                    let src = if has_tag { "tag" } else { "scan" }.to_string();
                    db_updates.push((id.clone(), src.clone()));
                    ui_updates.push(serde_json::json!({
                        "id": id,
                        "rgSource": src,
                    }));
                    if db_updates.len() >= 100 {
                        if db.update_tracks_rg_source(&db_updates).is_ok() {
                            let _ = app.emit(
                                "library:replaygainUpdated",
                                serde_json::json!({ "updates": ui_updates }),
                            );
                        }
                        db_updates.clear();
                        ui_updates.clear();
                    }
                }
            }
            if !db_updates.is_empty() && db.update_tracks_rg_source(&db_updates).is_ok() {
                let _ = app.emit(
                    "library:replaygainUpdated",
                    serde_json::json!({ "updates": ui_updates }),
                );
            }
        })
        .await;
    });
}

const LIBRARY_TRACK_CHUNK_SIZE: usize = 4000;

/// Compact `col_v2` columnar track encoder: interns repeated strings (`artist`, `album_artist`,
/// `album`, `genre`, `format`, `cover_path`, `audio_quality`, `rg_source`) into a shared string
/// pool and trims trailing null/false/0 optional fields, cutting IPC JSON size by ~65-75%.
pub(crate) fn encode_tracks_columnar_v2(tracks: &[TrackRecord]) -> (Vec<String>, Vec<serde_json::Value>) {
    let mut pool: Vec<String> = vec![String::new()];
    let mut pool_idx: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut intern = |s: &str| -> u32 {
        if s.is_empty() {
            return 0;
        }
        if let Some(&id) = pool_idx.get(s) {
            return id;
        }
        let id = pool.len() as u32;
        pool.push(s.to_string());
        pool_idx.insert(s.to_string(), id);
        id
    };

    let mut rows = Vec::with_capacity(tracks.len());
    for t in tracks {
        let artist_i = intern(&t.artist);
        let aa_i = intern(&t.album_artist);
        let album_i = intern(&t.album);
        let genre_i = intern(&t.genre);
        let fmt_i = intern(&t.format);
        let cover_i = intern(t.cover_path.as_deref().unwrap_or(""));
        let aq_i = intern(t.audio_quality.as_deref().unwrap_or(""));
        let rgs_i = intern(t.rg_source.as_deref().unwrap_or(""));
        let merge_i = intern(t.merge_id.as_deref().unwrap_or(""));

        let mut arr: Vec<serde_json::Value> = vec![
            serde_json::json!(t.id),
            serde_json::json!(t.path),
            serde_json::json!(t.title),
            serde_json::json!(artist_i),
            serde_json::json!(aa_i),
            serde_json::json!(album_i),
            serde_json::json!(t.year),
            serde_json::json!(genre_i),
            serde_json::json!(t.track_number),
            serde_json::json!(t.disk_number),
            serde_json::json!(t.duration),
            serde_json::json!(t.sample_rate),
            serde_json::json!(t.bits_per_sample),
            serde_json::json!(fmt_i),
            serde_json::json!(cover_i),
            serde_json::json!(t.date_added),
            serde_json::json!(t.is_tidal),
            serde_json::json!(t.tidal_id),
            serde_json::json!(t.tidal_album_id),
            serde_json::json!(aq_i),
            serde_json::json!(t.rg_track_gain),
            serde_json::json!(t.rg_track_peak),
            serde_json::json!(t.rg_album_gain),
            serde_json::json!(t.rg_album_peak),
            serde_json::json!(rgs_i),
            serde_json::json!(merge_i),
        ];

        // Trim trailing empty optional columns (indices 16..26)
        while arr.len() > 16 {
            let idx = arr.len() - 1;
            let is_empty = match &arr[idx] {
                serde_json::Value::Null => true,
                serde_json::Value::Bool(false) if idx == 16 => true,
                serde_json::Value::Number(n) if (idx == 19 || idx >= 24) && n.as_u64() == Some(0) => true,
                _ => false,
            };
            if is_empty {
                arr.pop();
            } else {
                break;
            }
        }
        rows.push(serde_json::Value::Array(arr));
    }
    (pool, rows)
}

#[tauri::command]
pub async fn library_load_saved(
    app: AppHandle,
    state: State<'_, LibraryState>,
) -> Result<serde_json::Value, String> {
    if let Some(error) = OPEN_ERROR.get() {
        return Err(error.clone());
    }
    let preloaded_handle = state.boot_preload.lock().await.take();
    let payload = if let Some(handle) = preloaded_handle {
        match handle.await {
            Ok(Ok(pre)) => pre,
            _ => {
                let db = state.db.clone();
                let cache = state.catalog_cache.clone();
                let tracks_cache = state.tracks_cache.clone();
                tokio::task::spawn_blocking(move || build_saved_library_payload(db, cache, tracks_cache))
                    .await
                    .map_err(|e| format!("load saved join error: {}", e))??
            }
        }
    } else {
        let db = state.db.clone();
        let cache = state.catalog_cache.clone();
        let tracks_cache = state.tracks_cache.clone();
        tokio::task::spawn_blocking(move || build_saved_library_payload(db, cache, tracks_cache))
            .await
            .map_err(|e| format!("load saved join error: {}", e))??
    };
    spawn_legacy_rg_source_backfill_once(app, state.db.clone());
    let total_tracks = payload.tracks.len();
    let first_len = total_tracks.min(LIBRARY_TRACK_CHUNK_SIZE);
    let (str_pool, tracks_cols) = encode_tracks_columnar_v2(&payload.tracks[..first_len]);
    Ok(serde_json::json!({
        "tracksSchema": "col_v2",
        "tracksStrPool": str_pool,
        "tracksCols": tracks_cols,
        "totalTracks": total_tracks,
        "hasMoreTracks": total_tracks > first_len,
        "folders": payload.folders,
        "missing": state.db.missing_track_ids().unwrap_or_default(),
        "catalog": payload.catalog
    }))
}

#[tauri::command]
pub async fn library_load_tracks_chunk(
    offset: usize,
    limit: Option<usize>,
    state: State<'_, LibraryState>,
) -> Result<serde_json::Value, String> {
    let chunk_limit = limit.unwrap_or(LIBRARY_TRACK_CHUNK_SIZE).clamp(1, 10_000);
    let cached_tracks = state.tracks_cache.read().ok().and_then(|g| g.clone());
    let tracks_arc = match cached_tracks {
        Some(t) => t,
        None => {
            let db = state.db.clone();
            let tc = state.tracks_cache.clone();
            tokio::task::spawn_blocking(move || -> Result<Arc<Vec<TrackRecord>>, String> {
                let tracks = Arc::new(db.get_all_tracks().map_err(|e| e.to_string())?);
                if let Ok(mut g) = tc.write() {
                    *g = Some(Arc::clone(&tracks));
                }
                Ok(tracks)
            })
            .await
            .map_err(|e| format!("load chunk join error: {}", e))??
        }
    };
    let total_tracks = tracks_arc.len();
    let start = offset.min(total_tracks);
    let end = start.saturating_add(chunk_limit).min(total_tracks);
    let (str_pool, tracks_cols) = encode_tracks_columnar_v2(&tracks_arc[start..end]);
    Ok(serde_json::json!({
        "tracksSchema": "col_v2",
        "tracksStrPool": str_pool,
        "tracksCols": tracks_cols,
        "offset": start,
        "totalTracks": total_tracks,
        "hasMoreTracks": end < total_tracks
    }))
}

#[tauri::command]
pub async fn library_save_tracks(
    state: State<'_, LibraryState>,
    tracks: Vec<serde_json::Value>,
) -> Result<usize, String> {
    let db = state.db.clone();
    let count = tokio::task::spawn_blocking(move || {
        let parsed: Vec<TrackRecord> = tracks
            .iter()
            .map(TrackRecord::from_json_value)
            .collect();
        let count = parsed.len();
        db.sync_library_tracks(&parsed).map_err(|e| e.to_string())?;
        Ok::<usize, String>(count)
    })
    .await
    .map_err(|e| format!("save tracks join error: {}", e))??;
    state.invalidate_catalog();
    Ok(count)
}

#[tauri::command]
pub async fn library_add_tracks(
    state: State<'_, LibraryState>,
    tracks: Vec<serde_json::Value>,
) -> Result<usize, String> {
    let db = state.db.clone();
    let inserted = tokio::task::spawn_blocking(move || {
        let parsed: Vec<TrackRecord> = tracks
            .iter()
            .map(TrackRecord::from_json_value)
            .collect();
        db.bulk_upsert_tracks(&parsed).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("add tracks join error: {}", e))??;
    state.invalidate_catalog();
    Ok(inserted)
}

#[tauri::command]
pub async fn library_remove_tidal_album(
    state: State<'_, LibraryState>,
    tidal_album_id: String,
) -> Result<usize, String> {
    let db = state.db.clone();
    let removed = tokio::task::spawn_blocking(move || {
        db.remove_tidal_album(&tidal_album_id).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("remove tidal album join error: {}", e))??;
    state.invalidate_catalog();
    Ok(removed)
}

#[tauri::command]
pub async fn library_remove_folder(
    state: State<'_, LibraryState>,
    folder_path: String,
) -> Result<serde_json::Value, String> {
    let db = state.db.clone();
    let cache = state.catalog_cache.clone();
    let tracks_cache = state.tracks_cache.clone();
    let (all_tracks, all_folders, catalog) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        db.remove_folder(&folder_path).map_err(|e| e.to_string())?;
        let mut all_tracks = db.get_all_tracks().map_err(|e| e.to_string())?;
        let built = Arc::new(LibraryCatalog::build_from_tracks(&mut all_tracks));
        let catalog_payload = built.payload.clone();
        if let Ok(mut guard) = cache.write() {
            *guard = Some(built);
        }
        if let Ok(mut guard) = tracks_cache.write() {
            *guard = Some(Arc::new(all_tracks.clone()));
        }
        let all_folders = db.get_folders().map_err(|e| e.to_string())?;
        Ok((all_tracks, all_folders, catalog_payload))
    })
    .await
    .map_err(|e| format!("remove folder join error: {}", e))??;
    Ok(serde_json::json!({
        "ok": true,
        "tracks": all_tracks,
        "folders": all_folders,
        "catalog": catalog
    }))
}

#[tauri::command]
pub async fn library_update_tracks_partial(
    state: State<'_, LibraryState>,
    patches: Vec<TrackPatch>,
) -> Result<usize, String> {
    if patches.is_empty() {
        return Ok(0);
    }
    let db = state.db.clone();
    let updated = tokio::task::spawn_blocking(move || {
        db.update_tracks_partial(&patches).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("update tracks partial join error: {}", e))??;
    state.invalidate_catalog();
    Ok(updated)
}

/// Genre and sub-genre of every album, after bringing the library up to date with what is known.
#[tauri::command]
pub async fn library_genre_classes(state: State<'_, LibraryState>) -> Result<roo_library::GenreClasses, String> {
    let db = state.db.clone();
    let classes = tokio::task::spawn_blocking(move || db.refresh_genres().map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("genre classes join error: {}", e))??;
    if classes.changed > 0 {
        state.invalidate_catalog();
    }
    Ok(classes)
}

#[tauri::command]
pub async fn library_update_album_artist(
    state: State<'_, LibraryState>,
    album_title: String,
    artist_name: String,
) -> Result<usize, String> {
    let db = state.db.clone();
    let updated = tokio::task::spawn_blocking(move || {
        db.update_album_artist(&album_title, &artist_name)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("update album artist join error: {}", e))??;
    state.invalidate_catalog();
    Ok(updated)
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAlbumMetadataPayload {
    #[serde(flatten)]
    pub changes: roo_library::AlbumMetadataUpdate,
    #[serde(default)]
    pub cover_file_path: Option<String>,
    #[serde(default)]
    pub cover_data_url: Option<String>,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub clear_cover: bool,
}

fn detect_album_cover_ext(bytes: &[u8]) -> Option<&'static str> {
    const MIN_BYTES: usize = 128;
    const MAX_BYTES: usize = 12 * 1024 * 1024;
    if bytes.len() < MIN_BYTES || bytes.len() > MAX_BYTES {
        return None;
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("jpg");
    }
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("png");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

fn decode_cover_base64_bytes(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

fn encode_base64_bytes(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(((bytes.len() + 2) / 3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn sanitize_custom_cover_filename(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.contains('/') || s.contains('\\') || s.contains("..") {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if !lower.starts_with("custom_") {
        return None;
    }
    let ext_ok = [".jpg", ".jpeg", ".png", ".webp"]
        .iter()
        .any(|ext| lower.ends_with(ext));
    if !ext_ok {
        return None;
    }
    let valid_chars = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.');
    if !valid_chars {
        return None;
    }
    Some(s.to_string())
}

fn extract_custom_cover_filename(raw_path: &str) -> Option<String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let last = trimmed.rsplit(['/', '\\']).next()?;
    sanitize_custom_cover_filename(last)
}

/// The picture a person chose: a file, pasted data or an address.
pub(crate) async fn read_cover_bytes(
    cover_file_path: Option<&str>,
    cover_data_url: Option<&str>,
    cover_url: Option<&str>,
) -> Result<Option<Vec<u8>>, String> {
    let bytes: Vec<u8> = if let Some(fp) = cover_file_path.map(str::trim).filter(|s| !s.is_empty()) {
        let p = PathBuf::from(fp);
        tokio::task::spawn_blocking(move || std::fs::read(&p))
            .await
            .map_err(|e| format!("讀取封面檔案執行緒錯誤: {}", e))?
            .map_err(|e| format!("讀取本機封面檔案失敗: {}", e))?
    } else if let Some(data_url) = cover_data_url.map(str::trim).filter(|s| !s.is_empty()) {
        let b64_part = data_url
            .split_once(";base64,")
            .map(|(_, rest)| rest)
            .ok_or_else(|| "無效的圖片資料格式 (僅支援 base64 Data URL)".to_string())?;
        decode_cover_base64_bytes(b64_part)
            .ok_or_else(|| "圖片 base64 資料解析失敗".to_string())?
    } else if let Some(url) = cover_url.map(str::trim).filter(|s| !s.is_empty()) {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err("封面網址必須以 http:// 或 https:// 開頭".to_string());
        }
        let resp = crate::commands::http::shared_http_client()
            .get(url)
            .timeout(std::time::Duration::from_secs(12))
            .header(
                "User-Agent",
                concat!("rooPlayer/", env!("CARGO_PKG_VERSION")),
            )
            .send()
            .await
            .map_err(|e| format!("下載封面圖片失敗: {}", e))?;
        if !resp.status().is_success() {
            return Err(format!("下載封面圖片失敗 (HTTP {})", resp.status().as_u16()));
        }
        if let Some(len) = resp.content_length() {
            if len > 12 * 1024 * 1024 {
                return Err("封面圖片超過 12 MB 上限".to_string());
            }
        }
        resp.bytes()
            .await
            .map_err(|e| format!("讀取封面圖片串流失敗: {}", e))?
            .to_vec()
    } else {
        return Ok(None);
    };
    Ok(Some(bytes))
}

async fn resolve_and_save_custom_cover(
    covers_dir: &Path,
    cover_file_path: Option<&str>,
    cover_data_url: Option<&str>,
    cover_url: Option<&str>,
) -> Result<Option<String>, String> {
    use sha2::{Digest, Sha256};

    let Some(bytes) = read_cover_bytes(cover_file_path, cover_data_url, cover_url).await? else { return Ok(None) };

    let ext = detect_album_cover_ext(&bytes)
        .ok_or_else(|| "不支援的圖片格式或圖片過大 (僅支援 JPEG / PNG / WebP 且須 <= 12 MB)".to_string())?;

    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let digest = hasher.finalize();
    let mut hash_hex = String::with_capacity(16);
    for b in digest.iter().take(8) {
        hash_hex.push_str(&format!("{:02x}", b));
    }

    let dest_dir = covers_dir.to_path_buf();
    let filename = format!("custom_{}.{}", hash_hex, ext);
    let dest_path = dest_dir.join(&filename);
    let dest_clone = dest_path.clone();

    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let _ = std::fs::create_dir_all(&dest_dir);
        if !dest_clone.exists() {
            std::fs::write(&dest_clone, &bytes)
                .map_err(|e| format!("寫入封面快取失敗: {}", e))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("寫入封面執行緒錯誤: {}", e))??;

    Ok(Some(dest_path.to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn library_pick_cover_image(app: AppHandle) -> Result<Option<String>, String> {
    let picked = file_dialog(&app, |dialog| {
        dialog
            .add_filter("圖片檔案 (*.jpg, *.jpeg, *.png, *.webp)", &["jpg", "jpeg", "png", "webp"])
            .pick_file()
    })
    .await?;
    Ok(picked.map(|f| f.to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn library_update_album_metadata(
    state: State<'_, LibraryState>,
    payload: UpdateAlbumMetadataPayload,
) -> Result<serde_json::Value, String> {
    if payload.changes.track_ids.is_empty() {
        return Err("未指定任何本機曲目".to_string());
    }

    let final_cover_path: Option<String> = if payload.clear_cover {
        Some(String::new())
    } else {
        resolve_and_save_custom_cover(
            &state.covers_dir,
            payload.cover_file_path.as_deref(),
            payload.cover_data_url.as_deref(),
            payload.cover_url.as_deref(),
        )
        .await?
    };

    let db = state.db.clone();
    let upd = roo_library::AlbumMetadataUpdate { cover_path: final_cover_path.clone(), ..payload.changes };

    let updated = tokio::task::spawn_blocking(move || {
        let updated = db.update_album_metadata(&upd).map_err(|e| e.to_string())?;
        // An emptied genre goes back to the automatic answer
        if upd.genre.as_deref().is_some_and(|g| g.trim().is_empty()) {
            db.refresh_genres().map_err(|e| e.to_string())?;
        }
        Ok::<usize, String>(updated)
    })
    .await
    .map_err(|e| format!("update album metadata join error: {}", e))??;

    state.invalidate_catalog();
    Ok(serde_json::json!({
        "updated": updated,
        "coverPath": final_cover_path
    }))
}

#[tauri::command]
pub async fn library_get_catalog(
    state: State<'_, LibraryState>,
) -> Result<serde_json::Value, String> {
    let cached_pair = (
        state.tracks_cache.read().ok().and_then(|g| g.clone()),
        state.catalog_cache.read().ok().and_then(|g| g.clone()),
    );
    let (tracks_arc, catalog) = match cached_pair {
        (Some(t), Some(c)) => (t, c.payload.clone()),
        _ => {
            let db = state.db.clone();
            let cache = state.catalog_cache.clone();
            let tracks_cache = state.tracks_cache.clone();
            tokio::task::spawn_blocking(move || -> Result<_, String> {
                let mut tracks = db.get_all_tracks().map_err(|e| e.to_string())?;
                let built = Arc::new(LibraryCatalog::build_from_tracks(&mut tracks));
                let catalog_payload = built.payload.clone();
                let tracks_arc = Arc::new(tracks);
                if let Ok(mut guard) = cache.write() {
                    *guard = Some(built);
                }
                if let Ok(mut guard) = tracks_cache.write() {
                    *guard = Some(Arc::clone(&tracks_arc));
                }
                Ok((tracks_arc, catalog_payload))
            })
            .await
            .map_err(|e| format!("get catalog join error: {}", e))??
        }
    };
    let total_tracks = tracks_arc.len();
    let first_len = total_tracks.min(LIBRARY_TRACK_CHUNK_SIZE);
    let (str_pool, tracks_cols) = encode_tracks_columnar_v2(&tracks_arc[..first_len]);
    Ok(serde_json::json!({
        "tracksSchema": "col_v2",
        "tracksStrPool": str_pool,
        "tracksCols": tracks_cols,
        "totalTracks": total_tracks,
        "hasMoreTracks": total_tracks > first_len,
        "catalog": catalog
    }))
}

#[tauri::command]
pub async fn library_query_albums(
    genre_filter: Option<String>,
    active_filter: Option<String>,
    sort_by: Option<String>,
    state: State<'_, LibraryState>,
) -> Result<Vec<u32>, String> {
    let catalog = state.get_or_build_catalog().await?;
    let sort_str = sort_by.as_deref().unwrap_or("added");
    if sort_str == "playCount" {
        let indices = catalog.query_albums(genre_filter.as_deref(), active_filter.as_deref(), "title");
        let stats = state.db.get_play_stats_maps().unwrap_or_default();
        let mut scored: Vec<(u32, u64)> = indices
            .into_iter()
            .map(|idx| {
                let score = if let Some(alb) = catalog.payload.albums.get(idx as usize) {
                    let alt_key = format!("{}___{}", alb.title, alb.artist);
                    let direct = stats
                        .albums
                        .get(&alb.id)
                        .copied()
                        .unwrap_or(0)
                        .max(stats.albums.get(&alt_key).copied().unwrap_or(0));
                    let mut tr_sum = 0u64;
                    for &ti in &alb.track_indices {
                        if let Some(tr) = catalog.track_records.get(ti as usize) {
                            let tr_count = if !tr.id.is_empty() {
                                stats.tracks.get(tr.id.as_str()).copied().unwrap_or(0)
                            } else {
                                let fallback_key = format!("{}___{}", tr.title, tr.artist);
                                stats.tracks.get(&fallback_key).copied().unwrap_or(0)
                            };
                            tr_sum += tr_count;
                        }
                    }
                    direct.max(tr_sum)
                } else {
                    0
                };
                (idx, score)
            })
            .collect();
        scored.sort_by(|a, b| b.1.cmp(&a.1));
        return Ok(scored.into_iter().map(|(idx, _)| idx).collect());
    }
    if sort_str == "rating" {
        let indices = catalog.query_albums(genre_filter.as_deref(), active_filter.as_deref(), "title");
        let ratings = state.db.get_all_album_ratings().unwrap_or_default();
        let mut scored: Vec<(u32, f64)> = indices
            .into_iter()
            .map(|idx| {
                let eff = (|| -> f64 {
                    let Some(alb) = catalog.payload.albums.get(idx as usize) else {
                        return 0.0;
                    };
                    let key = if alb.is_tidal {
                        let tid = alb
                            .tidal_id
                            .as_deref()
                            .unwrap_or(alb.id.as_str())
                            .trim_start_matches("tidal_album_")
                            .trim_start_matches("tidal_");
                        format!("tidal:{}", tid)
                    } else {
                        format!(
                            "local:{}||{}",
                            alb.title.trim().to_lowercase(),
                            alb.artist.trim().to_lowercase()
                        )
                    };
                    if let Some(&p) = ratings.personal.get(&key) {
                        if p > 0.0 {
                            return p;
                        }
                    }
                    if let Some(ext) = ratings.external.get(&key) {
                        if ext.found && ext.rating > 0.0 {
                            return ext.rating;
                        }
                    }
                    0.0
                })();
                (idx, eff)
            })
            .collect();
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        return Ok(scored.into_iter().map(|(idx, _)| idx).collect());
    }
    Ok(catalog.query_albums(
        genre_filter.as_deref(),
        active_filter.as_deref(),
        sort_str,
    ))
}

#[tauri::command]
pub async fn library_query_tracks(
    sort_by: Option<String>,
    state: State<'_, LibraryState>,
) -> Result<Vec<u32>, String> {
    let catalog = state.get_or_build_catalog().await?;
    Ok(catalog.query_tracks(sort_by.as_deref().unwrap_or("default")))
}

#[tauri::command]
pub async fn library_search_albums(
    query: String,
    state: State<'_, LibraryState>,
) -> Result<Vec<u32>, String> {
    let catalog = state.get_or_build_catalog().await?;
    Ok(catalog.search_albums(&query))
}

#[tauri::command]
pub async fn library_search_tracks(
    query: String,
    limit: Option<usize>,
    state: State<'_, LibraryState>,
) -> Result<roo_library::TrackSearchResult, String> {
    let catalog = state.get_or_build_catalog().await?;
    let (by_track, by_album) = state
        .db
        .find_composer_matches(&query)
        .map_err(|e| e.to_string())?;
    Ok(catalog.search_tracks(&query, &by_track, &by_album, limit.unwrap_or(200)))
}

const RELATED_ALBUMS_SHOWN: usize = 24;

#[tauri::command]
pub async fn library_recommend_similar_albums(
    album_id: String,
    title: Option<String>,
    artist: Option<String>,
    limit: Option<usize>,
    label: Option<String>,
    same_label_indices: Option<Vec<usize>>,
    day: Option<u32>,
    state: State<'_, LibraryState>,
) -> Result<Vec<RecommendedAlbumHit>, String> {
    let catalog = state.get_or_build_catalog().await?;
    let Some(idx) = catalog.find_album_index(&album_id, title.as_deref(), artist.as_deref()) else {
        return Ok(Vec::new());
    };
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let (album_key, track_ids) = catalog.album_credit_lookup(idx);
        let matches = db
            .compare_album_credits(&album_key, &track_ids, &[], None, usize::MAX)
            .unwrap_or_default();
        let album = &catalog.payload.albums[idx];
        let source = roo_library::LinkSource {
            title: album.title.clone(),
            artist: album.artist.clone(),
            own_names: db.artist_names(&album.artist),
        };
        let shared_people = catalog.shared_people_signals(&matches);
        let related = catalog.related_albums(&source, matches, RELATED_ALBUMS_SHOWN);
        let context = roo_library::RecommendContext {
            shared_people,
            same_label: same_label_indices.unwrap_or_default().into_iter().collect(),
            label_name: label.unwrap_or_default(),
            own_names: source.own_names,
            shown_elsewhere: catalog.album_indices_of(&related),
            day: day.unwrap_or(0),
        };
        catalog.recommend_similar_albums_with(idx, limit.unwrap_or(8), &context)
    })
    .await
    .map_err(|e| format!("recommend join error: {}", e))
}

#[tauri::command]
pub async fn library_get_under_explored_pools(
    signals: roo_library::DiscoveryUserSignals,
    state: State<'_, LibraryState>,
) -> Result<roo_library::UnderExploredPoolsOutput, String> {
    let catalog = state.get_or_build_catalog().await?;
    Ok(roo_library::compute_under_explored_pools(&catalog, &signals))
}

#[tauri::command]
pub async fn library_generate_daily_mixes(
    signals: roo_library::DiscoveryUserSignals,
    state: State<'_, LibraryState>,
) -> Result<Vec<roo_library::GeneratedMixOutput>, String> {
    let catalog = state.get_or_build_catalog().await?;
    Ok(roo_library::generate_daily_artist_mixes(&catalog, &signals))
}

#[tauri::command]
pub async fn library_generate_roop_mixes(
    signals: roo_library::DiscoveryUserSignals,
    state: State<'_, LibraryState>,
) -> Result<Vec<roo_library::GeneratedMixOutput>, String> {
    let catalog = state.get_or_build_catalog().await?;
    Ok(roo_library::generate_monthly_roop_mixes(&catalog, &signals))
}

#[tauri::command]
pub async fn library_generate_daily_recommendations(
    signals: roo_library::DiscoveryUserSignals,
    limit: Option<usize>,
    state: State<'_, LibraryState>,
) -> Result<Vec<u32>, String> {
    let catalog = state.get_or_build_catalog().await?;
    Ok(roo_library::generate_daily_recommended_albums(&catalog, &signals, limit.unwrap_or(5)))
}

#[tauri::command]
pub async fn library_discover_artists(
    signals: roo_library::DiscoveryUserSignals,
    limit: Option<usize>,
    state: State<'_, LibraryState>,
) -> Result<roo_library::DiscoverArtistsOutput, String> {
    let catalog = state.get_or_build_catalog().await?;
    Ok(roo_library::compute_discover_artists(&catalog, &signals, limit.unwrap_or(10)))
}

#[tauri::command]
pub async fn library_compute_listening_analytics(
    ledger: AnalyticsLedgerInput,
    state: State<'_, LibraryState>,
) -> Result<ListeningAnalyticsOutput, String> {
    let needs_tracks = ledger.genres.is_empty()
        && ledger.artists.is_empty()
        && ledger.albums.is_empty()
        && !ledger.stats_tracks.is_empty();
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || -> Result<ListeningAnalyticsOutput, String> {
        if needs_tracks {
            let tracks = db.get_all_tracks().map_err(|e| e.to_string())?;
            Ok(compute_listening_analytics(&ledger, &tracks))
        } else {
            Ok(compute_listening_analytics(&ledger, &[]))
        }
    })
    .await
    .map_err(|e| format!("analytics compute join error: {}", e))?
}

#[tauri::command]
pub async fn library_record_listening_deltas(
    deltas: Vec<roo_library::ListeningDeltaInput>,
    state: State<'_, LibraryState>,
) -> Result<(), String> {
    if deltas.is_empty() {
        return Ok(());
    }
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        for d in deltas {
            db.record_listening_delta(&d).map_err(|e| e.to_string())?;
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("record listening deltas join error: {}", e))?
}

#[tauri::command]
pub async fn library_get_listening_ledger(
    state: State<'_, LibraryState>,
) -> Result<serde_json::Value, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || db.get_listening_ledger().map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("get listening ledger join error: {}", e))?
}

#[tauri::command]
pub async fn library_compute_analytics_from_db(
    today_ymd: Option<String>,
    state: State<'_, LibraryState>,
) -> Result<ListeningAnalyticsOutput, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        db.compute_listening_analytics_from_db(today_ymd.as_deref())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("compute analytics db join error: {}", e))?
}

#[tauri::command]
pub async fn library_record_play_count(
    track_key: String,
    album_key: String,
    ts_secs: Option<i64>,
    state: State<'_, LibraryState>,
) -> Result<(u64, u64), String> {
    let db = state.db.clone();
    let ts = ts_secs.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64
    });
    tokio::task::spawn_blocking(move || {
        db.record_play_count(&track_key, &album_key, ts)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("record play count join error: {}", e))?
}

#[tauri::command]
pub async fn library_get_play_stats(
    state: State<'_, LibraryState>,
) -> Result<roo_library::PlayStatsPayload, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || db.get_play_stats_maps().map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("get play stats join error: {}", e))?
}

#[tauri::command]
pub async fn library_set_personal_album_rating(
    album_key: String,
    rating: f64,
    ts_ms: Option<i64>,
    state: State<'_, LibraryState>,
) -> Result<(), String> {
    let db = state.db.clone();
    let ts = ts_ms.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64
    });
    tokio::task::spawn_blocking(move || {
        db.set_personal_album_rating(&album_key, rating, ts)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("set personal album rating join error: {}", e))?
}

#[tauri::command]
pub async fn library_set_external_album_rating(
    album_key: String,
    found: bool,
    rating: f64,
    votes: Option<u64>,
    source: Option<String>,
    ts_ms: Option<i64>,
    state: State<'_, LibraryState>,
) -> Result<(), String> {
    let db = state.db.clone();
    let ts = ts_ms.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64
    });
    tokio::task::spawn_blocking(move || {
        db.set_external_album_rating(
            &album_key,
            found,
            rating,
            votes.unwrap_or(0),
            &source.unwrap_or_default(),
            ts,
        )
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("set external album rating join error: {}", e))?
}

#[tauri::command]
pub async fn library_get_album_ratings(
    state: State<'_, LibraryState>,
) -> Result<roo_library::AlbumRatingsSnapshot, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || db.get_all_album_ratings().map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("get album ratings join error: {}", e))?
}

#[tauri::command]
pub async fn library_purge_external_rating_misses(
    state: State<'_, LibraryState>,
) -> Result<usize, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || db.purge_external_rating_misses().map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("purge rating misses join error: {}", e))?
}

#[tauri::command]
pub async fn library_kv_cache_get(
    namespace: String,
    entry_key: String,
    state: State<'_, LibraryState>,
) -> Result<Option<String>, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || db.kv_cache_get(&namespace, &entry_key).map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("kv cache get join error: {}", e))?
}

#[tauri::command]
pub async fn library_kv_cache_get_all(
    namespace: String,
    state: State<'_, LibraryState>,
) -> Result<std::collections::HashMap<String, String>, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || db.kv_cache_get_all(&namespace).map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("kv cache get all join error: {}", e))?
}

#[tauri::command]
pub async fn library_kv_cache_set(
    namespace: String,
    entry_key: String,
    value_json: String,
    updated_at: Option<i64>,
    state: State<'_, LibraryState>,
) -> Result<(), String> {
    let db = state.db.clone();
    let ts = updated_at.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64
    });
    tokio::task::spawn_blocking(move || {
        db.kv_cache_set(&namespace, &entry_key, &value_json, ts)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("kv cache set join error: {}", e))?
}

#[tauri::command]
pub async fn library_kv_cache_set_batch(
    namespace: String,
    entries: Vec<(String, String, i64)>,
    state: State<'_, LibraryState>,
) -> Result<usize, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || db.kv_cache_set_batch(&namespace, &entries).map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("kv cache set batch join error: {}", e))?
}

#[tauri::command]
pub async fn library_migrate_legacy_frontend_state(
    payload: serde_json::Value,
    state: State<'_, LibraryState>,
) -> Result<serde_json::Value, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let already = db
            .kv_cache_get("app", "legacy_v6_migrated")
            .ok()
            .flatten()
            .is_some();
        if !already {
            if let Some(ledger) = payload.get("listeningLedger").filter(|v| v.is_object()) {
                let _ = db.merge_legacy_listening_ledger(ledger);
            }
            if let Some(ps) = payload.get("playStats").filter(|v| v.is_object()) {
                let mut tracks_map = std::collections::HashMap::new();
                if let Some(obj) = ps.get("tracks").and_then(|v| v.as_object()) {
                    for (k, v) in obj {
                        if let Some(cnt) = v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0).round() as u64)) {
                            tracks_map.insert(k.clone(), cnt);
                        }
                    }
                }
                let mut albums_map = std::collections::HashMap::new();
                if let Some(obj) = ps.get("albums").and_then(|v| v.as_object()) {
                    for (k, v) in obj {
                        if let Some(cnt) = v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0).round() as u64)) {
                            albums_map.insert(k.clone(), cnt);
                        }
                    }
                }
                let _ = db.merge_legacy_play_stats(&tracks_map, &albums_map);
            }
            if let Some(pr) = payload.get("personalRatings").and_then(|v| v.as_object()) {
                let mut rmap = std::collections::HashMap::new();
                for (k, v) in pr {
                    if let Some(r) = v.as_f64() {
                        if r > 0.0 {
                            rmap.insert(k.clone(), r);
                        }
                    }
                }
                let _ = db.merge_legacy_personal_ratings(&rmap);
            }
            if let Some(er) = payload.get("externalRatings") {
                if !er.is_null() {
                    let _ = db.merge_legacy_external_ratings(er);
                }
            }
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            for (field, ns) in [
                ("onlineGenres", "online_genre"),
                ("resolvedArtists", "resolved_artist"),
                ("creditMisses", "credit_miss"),
            ] {
                if let Some(obj) = payload.get(field).and_then(|v| v.as_object()) {
                    let mut batch = Vec::with_capacity(obj.len());
                    for (k, v) in obj {
                        if let Ok(s) = serde_json::to_string(v) {
                            let ts = v.get("ts").and_then(|t| t.as_i64()).unwrap_or(now_ms);
                            batch.push((k.clone(), s, ts));
                        }
                    }
                    if !batch.is_empty() {
                        let _ = db.kv_cache_set_batch(ns, &batch);
                    }
                }
            }
            let _ = db.kv_cache_set("app", "legacy_v6_migrated", "true", now_ms);
        }

        let ledger = db.get_listening_ledger().map_err(|e| e.to_string())?;
        let play_stats = db.get_play_stats_maps().map_err(|e| e.to_string())?;
        let ratings = db.get_all_album_ratings().map_err(|e| e.to_string())?;
        Ok(serde_json::json!({
            "migrated": !already,
            "ledger": ledger,
            "playStats": play_stats,
            "ratings": ratings,
        }))
    })
    .await
    .map_err(|e| format!("migrate legacy frontend state join error: {}", e))?
}

#[tauri::command]
pub async fn library_load_app_caches(
    keys: Option<Vec<String>>,
    state: State<'_, LibraryState>,
) -> Result<std::collections::HashMap<String, String>, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        db.get_app_caches(keys.as_deref()).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("load app caches join error: {}", e))?
}

#[tauri::command]
pub async fn library_set_app_cache(
    key: String,
    payload: String,
    state: State<'_, LibraryState>,
) -> Result<(), String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        db.set_app_cache(&key, &payload).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("set app cache join error: {}", e))?
}

#[tauri::command]
pub async fn library_set_app_caches_batch(
    entries: Vec<(String, String)>,
    state: State<'_, LibraryState>,
) -> Result<usize, String> {
    if entries.is_empty() {
        return Ok(0);
    }
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        db.set_app_caches_batch(&entries).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("set app caches batch join error: {}", e))?
}

#[tauri::command]
pub async fn library_export(
    app: AppHandle,
    state: State<'_, LibraryState>,
    default_filename: Option<String>,
    extra_data: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let default_name = default_filename.unwrap_or_else(|| {
        format!("rooplayer_backup_{}.json", now_secs)
    });

    let picked = file_dialog(&app, move |dialog| {
        dialog
            .add_filter("rooPlayer 資料庫備份 (*.json)", &["json"])
            .set_file_name(&default_name)
            .save_file()
    })
    .await?;
    let Some(file_path) = picked else {
        return Ok(serde_json::json!({ "canceled": true }));
    };

    let file_path_str = file_path.to_string_lossy().to_string();
    let db = state.db.clone();
    let covers_dir = state.covers_dir.clone();
    let extra = extra_data.unwrap_or_else(|| serde_json::json!({}));

    let summary = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let tracks = db.get_all_tracks().map_err(|e| e.to_string())?;
        let folders = db.get_folders().map_err(|e| e.to_string())?;
        let credits = db.get_all_credits().unwrap_or_default();
        let album_credit_statuses = db.get_all_album_credit_statuses().unwrap_or_default();
        let manual_edited_track_ids = db.get_manual_edited_track_ids().unwrap_or_default();
        let db_ledger = db.get_listening_ledger().unwrap_or_else(|_| serde_json::json!({}));
        let db_play_stats = db.get_play_stats_maps().unwrap_or_default();
        let db_ratings = db.get_all_album_ratings().unwrap_or_default();
        let kv_genres = db.kv_cache_get_all("online_genre").unwrap_or_default();
        let kv_artists = db.kv_cache_get_all("resolved_artist").unwrap_or_default();
        let kv_misses = db.kv_cache_get_all("credit_miss").unwrap_or_default();
        let kv_cover_accents = db.kv_cache_get_all("cover_accent_v1").unwrap_or_default();
        let kv = |namespace: &str| db.kv_cache_get_all(namespace).unwrap_or_default();

        let merge_covers = db.merge_covers().unwrap_or_default();
        let mut custom_covers: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
        for cp in tracks
            .iter()
            .filter_map(|t| t.cover_path.as_deref())
            .chain(album_credit_statuses.iter().filter_map(|s| s.cover_path.as_deref()))
            .chain(merge_covers.iter().map(String::as_str))
        {
            let Some(fname) = extract_custom_cover_filename(cp) else {
                continue;
            };
            if custom_covers.contains_key(&fname) {
                continue;
            }
            let direct_path = PathBuf::from(cp);
            let fallback_path = covers_dir.join(&fname);
            let bytes = std::fs::read(&direct_path)
                .or_else(|_| std::fs::read(&fallback_path))
                .ok();
            if let Some(b) = bytes {
                if detect_album_cover_ext(&b).is_some() {
                    custom_covers.insert(fname, encode_base64_bytes(&b));
                }
            }
        }

        let fav_albums = extra
            .get("favorites")
            .and_then(|f| f.get("albums"))
            .and_then(|a| a.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        let fav_tracks = extra
            .get("favorites")
            .and_then(|f| f.get("tracks"))
            .and_then(|a| a.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        let fav_artists = extra
            .get("favorites")
            .and_then(|f| f.get("artists"))
            .and_then(|a| a.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        let playlist_count = extra
            .get("playlists")
            .and_then(|p| p.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        let net_folder_count = extra
            .get("networkFolders")
            .and_then(|n| n.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        let history_count = extra
            .get("playbackHistory")
            .and_then(|h| h.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        let rating_count = extra
            .get("albumRatings")
            .and_then(|r| r.as_object())
            .map(|m| m.len())
            .unwrap_or(0)
            .max(db_ratings.personal.len());
        let listen_later_count = extra
            .get("listenLater")
            .and_then(|l| l.as_array())
            .map(|a| a.len())
            .unwrap_or(0);

        let folder_count = folders.len();
        let track_count = tracks.len();
        let export_payload = serde_json::json!({
            "app": "rooPlayer",
            "version": env!("CARGO_PKG_VERSION"),
            "schemaVersion": roo_library::CURRENT_SCHEMA_VERSION,
            "exportedAt": now_secs,
            "folders": folders,
            "tracks": tracks,
            "credits": credits,
            "albumCreditStatus": album_credit_statuses,
            "manualEditedTrackIds": manual_edited_track_ids,
            "customCovers": custom_covers,
            "listeningLedger": db_ledger,
            "playStats": db_play_stats,
            "albumRatings": db_ratings,
            "metadataKv": {
                "online_genre": kv_genres,
                "resolved_artist": kv_artists,
                "credit_miss": kv_misses,
                "cover_accent_v1": kv_cover_accents,
                "album_label": kv(roo_library::NS_LABEL),
                "album_details": kv(roo_library::NS_DETAILS),
                "manual_track": kv(roo_library::NS_TRACK),
                "manual_credits": kv(roo_library::NS_CREDITS),
                "manual_genre": kv(roo_library::NS_MANUAL_GENRE),
                "album_merge": kv(roo_library::NS_MERGE),
                "album_merge_track": kv(roo_library::NS_MERGE_TRACK),
                "album_merge_dismissed": kv(roo_library::NS_MERGE_DISMISSED),
            },
            "extra": extra
        });

        let json_str = serde_json::to_string_pretty(&export_payload).map_err(|e| e.to_string())?;
        std::fs::write(&file_path, json_str).map_err(|e| e.to_string())?;

        Ok(serde_json::json!({
            "success": true,
            "filePath": file_path_str,
            "folderCount": folder_count,
            "trackCount": track_count,
            "favoriteCounts": {
                "albums": fav_albums,
                "tracks": fav_tracks,
                "artists": fav_artists
            },
            "playlistCount": playlist_count,
            "networkFolderCount": net_folder_count,
            "historyCount": history_count,
            "ratingCount": rating_count,
            "listenLaterCount": listen_later_count
        }))
    })
    .await
    .map_err(|e| format!("export join error: {}", e))??;

    Ok(summary)
}

/// What a person changed by hand in the library a backup was made from.
struct BackupEdits {
    ids: std::collections::HashSet<String>,
    /// People entered by hand, per track.
    people: std::collections::HashMap<String, Vec<CreditRecord>>,
    /// Credit roles a person decided on, per track.
    roles: std::collections::HashMap<String, Vec<String>>,
    tracks: serde_json::Value,
    /// `None`: made by a version that did not keep chosen genres separately.
    genres: Option<serde_json::Value>,
}

impl BackupEdits {
    fn read(json: &serde_json::Value) -> Self {
        let list = |name: &str| {
            json.get(name).or_else(|| json.get("data").and_then(|d| d.get(name))).and_then(|v| v.as_array())
        };
        let mut people: std::collections::HashMap<String, Vec<CreditRecord>> = std::collections::HashMap::new();
        for c in list("credits").map(|c| parse_credit_inputs(c, "local_tag")).unwrap_or_default() {
            if c.source == roo_library::SOURCE_MANUAL && !c.track_id.is_empty() {
                people.entry(c.track_id.clone()).or_default().push(c);
            }
        }
        let mut roles: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
        if let Some(locks) = json.pointer("/metadataKv/manual_credits").and_then(|v| v.as_object()) {
            for key in locks.keys() {
                if let (Some(id), Some((_, role))) = (roo_library::locked_track_id(key), key.rsplit_once('|')) {
                    roles.entry(id.to_string()).or_default().push(role.to_string());
                }
            }
        }
        BackupEdits {
            ids: list("manualEditedTrackIds")
                .map(|ids| ids.iter().filter_map(|v| v.as_str()).map(str::to_string).collect())
                .unwrap_or_default(),
            people,
            roles,
            tracks: json.pointer("/metadataKv/manual_track").cloned().unwrap_or_default(),
            genres: json.pointer("/metadataKv/manual_genre").cloned(),
        }
    }

    /// The edits of `t` for the same file in this library, where it is called `local_id`.
    /// `locks_here` are the roles decided on in this library; those of whole albums stay as they are.
    fn for_track(
        &self,
        t: &TrackRecord,
        local_id: &str,
        locks_here: &std::collections::HashSet<String>,
    ) -> roo_library::AlbumMetadataUpdate {
        let entry = |v: &serde_json::Value| match v.get(&t.id) {
            Some(serde_json::Value::String(s)) => serde_json::from_str(s).unwrap_or_default(),
            Some(v) => v.clone(),
            None => serde_json::Value::Null,
        };
        let kept = entry(&self.tracks);
        let number = |name: &str| kept[name].as_u64().map(|n| n as u32);
        let genre = match &self.genres {
            Some(all) => {
                let g = entry(all);
                ["sub", "genre"].iter().find_map(|k| g[*k].as_str().filter(|s| !s.is_empty())).map(str::to_string)
            }
            None => Some(t.genre.trim().to_string()).filter(|g| !g.is_empty() && !g.eq_ignore_ascii_case("unknown")),
        };
        let people = self.people.get(&t.id).map(Vec::as_slice).unwrap_or_default();
        let album_key = canonical_album_key_for_track(t);
        let credits = self
            .roles
            .get(&t.id)
            .into_iter()
            .flatten()
            .filter(|role| !locks_here.contains(&format!("album:{album_key}|{role}")))
            .map(|role| roo_library::RoleEdit {
                role: role.clone(),
                people: people
                    .iter()
                    .filter(|c| c.role == *role)
                    .map(|c| roo_library::PersonEdit {
                        track_id: local_id.to_string(),
                        name: c.person_name.clone(),
                        role_raw: c.role_raw.clone(),
                    })
                    .collect(),
            })
            // Changing the artist of the track already covers this
            .filter(|e| e.role != "artist" || !e.people.is_empty())
            .collect();
        roo_library::AlbumMetadataUpdate {
            track_ids: vec![local_id.to_string()],
            album: Some(t.album.clone()),
            album_artist: Some(t.album_artist.clone()),
            artist: Some(t.artist.clone()),
            year: t.year,
            clear_year: t.year.is_none(),
            genre,
            cover_path: t
                .cover_path
                .clone()
                .filter(|c| extract_custom_cover_filename(c).is_some() && Path::new(c).exists()),
            tracks: vec![roo_library::TrackEdit {
                id: local_id.to_string(),
                title: kept["title"].as_str().map(str::to_string),
                artist: None,
                track_number: number("trackNumber"),
                disk_number: number("diskNumber"),
            }],
            credits,
            ..Default::default()
        }
    }
}

#[tauri::command]
pub async fn library_import(
    app: AppHandle,
    state: State<'_, LibraryState>,
) -> Result<serde_json::Value, String> {
    let picked = file_dialog(&app, |dialog| {
        dialog.add_filter("rooPlayer 資料庫備份 (*.json)", &["json"]).pick_file()
    })
    .await?;
    let Some(import_path) = picked else {
        return Ok(serde_json::json!({ "canceled": true }));
    };

    let file_path_str = import_path.to_string_lossy().to_string();
    let json: serde_json::Value = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let content = std::fs::read_to_string(&import_path)
            .map_err(|e| format!("讀取檔案失敗: {}", e))?;
        serde_json::from_str(&content)
            .map_err(|e| format!("JSON 解析失敗: {}", e))
    })
    .await
    .map_err(|e| format!("import read join error: {}", e))??;

    let mut existing_folders: std::collections::HashSet<String> = state
        .db
        .get_folders()
        .unwrap_or_default()
        .into_iter()
        .collect();

    let mut existing_tracks: std::collections::HashMap<String, String> = state
        .db
        .get_all_tracks()
        .unwrap_or_default()
        .into_iter()
        .map(|t| (t.path, t.id))
        .collect();
    let backup_edits = BackupEdits::read(&json);
    let edited_here = state.db.manual_edited_track_ids();
    let locks_here: std::collections::HashSet<String> =
        state.db.kv_cache_get_all(roo_library::NS_CREDITS).unwrap_or_default().into_keys().collect();
    let mut edits_to_restore = Vec::new();
    // Tracks that take over what the backup says: their id there -> here
    let mut from_backup: std::collections::HashMap<String, String> = std::collections::HashMap::new();

    let mut folders_added = Vec::new();
    let mut folders_skipped = Vec::new();

    let folders_array = json
        .get("folders")
        .or_else(|| json.get("data").and_then(|d| d.get("folders")))
        .and_then(|v| v.as_array());

    if let Some(folders) = folders_array {
        for f in folders {
            if let Some(folder_str) = f.as_str() {
                if folder_str.trim().is_empty() {
                    continue;
                }
                if existing_folders.contains(folder_str) {
                    folders_skipped.push(serde_json::json!({
                        "path": folder_str,
                        "reason": "已存在於曲庫中"
                    }));
                } else {
                    if state.db.add_folder(folder_str).is_ok() {
                        existing_folders.insert(folder_str.to_string());
                        folders_added.push(folder_str.to_string());
                    }
                }
            }
        }
    }

    let extra = json
        .get("extra")
        .cloned()
        .unwrap_or_else(|| json.clone());

    // Also persist imported networkFolders into SQLite folders table so they survive restart
    if let Some(net_folders) = extra.get("networkFolders").and_then(|v| v.as_array()) {
        for nf in net_folders {
            if let Some(folder_str) = nf.as_str() {
                if !folder_str.trim().is_empty() && !existing_folders.contains(folder_str) {
                    if state.db.add_folder(folder_str).is_ok() {
                        existing_folders.insert(folder_str.to_string());
                        folders_added.push(folder_str.to_string());
                    }
                }
            }
        }
    }

    let mut tracks_to_insert: Vec<TrackRecord> = Vec::new();
    let mut tracks_skipped = Vec::new();

    let mut restored_covers: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    if let Some(cc_obj) = json.get("customCovers").and_then(|v| v.as_object()) {
        let _ = std::fs::create_dir_all(&state.covers_dir);
        for (raw_key, val) in cc_obj {
            let Some(fname) = sanitize_custom_cover_filename(raw_key) else {
                continue;
            };
            let Some(b64_str) = val.as_str() else {
                continue;
            };
            let Some(bytes) = decode_cover_base64_bytes(b64_str) else {
                continue;
            };
            if detect_album_cover_ext(&bytes).is_none() {
                continue;
            }
            let dest_path = state.covers_dir.join(&fname);
            if !dest_path.exists() {
                if std::fs::write(&dest_path, &bytes).is_err() {
                    continue;
                }
            }
            restored_covers.insert(fname, dest_path.to_string_lossy().to_string());
        }
    }

    let tracks_array = json
        .get("tracks")
        .or_else(|| json.get("data").and_then(|d| d.get("tracks")))
        .and_then(|v| v.as_array());

    if let Some(tracks) = tracks_array {
        tracks_to_insert.reserve(tracks.len());
        for t_val in tracks {
            let mut track = TrackRecord::from_json_value(t_val);
            if let Some(ref cp) = track.cover_path {
                if let Some(fname) = extract_custom_cover_filename(cp) {
                    if let Some(restored) = restored_covers.get(&fname) {
                        track.cover_path = Some(restored.clone());
                    } else if !Path::new(cp).exists() {
                        let candidate = state.covers_dir.join(&fname);
                        if candidate.exists() {
                            track.cover_path = Some(candidate.to_string_lossy().to_string());
                        }
                    }
                }
            }
            if track.path.trim().is_empty() {
                tracks_skipped.push(serde_json::json!({
                    "title": track.title,
                    "artist": track.artist,
                    "path": "",
                    "reason": "曲目缺少有效路徑，已略過"
                }));
                continue;
            }
            if track.album_artist.is_empty() {
                track.album_artist = track.artist.clone();
            }
            if let Some(local_id) = existing_tracks.get(&track.path) {
                // What was edited by hand in this library wins over the backup
                let restore = backup_edits.ids.contains(&track.id) && !edited_here.contains(local_id);
                if restore {
                    from_backup.insert(track.id.clone(), local_id.clone());
                    edits_to_restore.push(backup_edits.for_track(&track, local_id, &locks_here));
                }
                tracks_skipped.push(serde_json::json!({
                    "title": track.title,
                    "artist": track.artist,
                    "path": track.path,
                    "reason": if restore { "曲目路徑已存在，已還原手動修改" } else { "曲目路徑已存在，已自動略過重複" }
                }));
            } else {
                existing_tracks.insert(track.path.clone(), track.id.clone());
                from_backup.insert(track.id.clone(), track.id.clone());
                tracks_to_insert.push(track);
            }
        }
    }

    // What a person edited in the backup belongs to the tracks that come from it; a track that
    // is already here keeps what this library says
    let added_ids: std::collections::HashSet<String> = tracks_to_insert.iter().map(|t| t.id.clone()).collect();

    let tracks_added_count = state
        .db
        .bulk_upsert_tracks(&tracks_to_insert)
        .map_err(|e| format!("寫入曲庫資料失敗: {}", e))?;

    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        for edit in &edits_to_restore {
            db.update_album_metadata(edit).map_err(|e| format!("還原手動修改失敗: {}", e))?;
        }
        Ok::<_, String>(())
    })
    .await
    .map_err(|e| format!("import edits join error: {}", e))??;

    if let Some(credits_arr) = json
        .get("credits")
        .or_else(|| json.get("data").and_then(|d| d.get("credits")))
        .and_then(|v| v.as_array())
    {
        let mut parsed_credits = parse_credit_inputs(credits_arr, "local_tag");
        parsed_credits.retain(|c| {
            c.source != roo_library::SOURCE_MANUAL || c.track_id.is_empty() || added_ids.contains(&c.track_id)
        });
        if !parsed_credits.is_empty() {
            let _ = state.db.upsert_credits(&parsed_credits, &[]);
        }
    }

    if let Some(st_arr) = json
        .get("albumCreditStatus")
        .or_else(|| json.get("data").and_then(|d| d.get("albumCreditStatus")))
        .and_then(|v| v.as_array())
    {
        let mut statuses: Vec<roo_library::AlbumStatusInput> = Vec::with_capacity(st_arr.len());
        for item in st_arr {
            if let Ok(mut st) = serde_json::from_value::<roo_library::AlbumStatusInput>(item.clone()) {
                if st.album_key.trim().is_empty() {
                    continue;
                }
                if let Some(ref cp) = st.cover_path {
                    if let Some(fname) = extract_custom_cover_filename(cp) {
                        if let Some(restored) = restored_covers.get(&fname) {
                            st.cover_path = Some(restored.clone());
                        } else if !Path::new(cp).exists() {
                            let candidate = state.covers_dir.join(&fname);
                            if candidate.exists() {
                                st.cover_path = Some(candidate.to_string_lossy().to_string());
                            }
                        }
                    }
                }
                statuses.push(st);
            }
        }
        if !statuses.is_empty() {
            let _ = state.db.upsert_credits(&[], &statuses);
        }
    }

    // Tracks that were already here were marked together with their edits above
    let ids: Vec<String> = backup_edits.ids.intersection(&added_ids).cloned().collect();
    if !ids.is_empty() {
        let _ = state.db.merge_manual_edited_track_ids(&ids);
        if backup_edits.genres.is_none() {
            let _ = state.db.keep_genres_as_manual(&ids);
        }
    }

    if let Some(ledger) = json.get("listeningLedger").filter(|v| v.is_object()) {
        let _ = state.db.merge_legacy_listening_ledger(ledger);
    }
    if let Some(ps) = json.get("playStats").or_else(|| extra.get("playStats")).filter(|v| v.is_object()) {
        let mut t_map = std::collections::HashMap::new();
        let mut a_map = std::collections::HashMap::new();
        if let Some(obj) = ps.get("tracks").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(cnt) = v.as_u64() {
                    t_map.insert(k.clone(), cnt);
                }
            }
        }
        if let Some(obj) = ps.get("albums").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(cnt) = v.as_u64() {
                    a_map.insert(k.clone(), cnt);
                }
            }
        }
        let _ = state.db.merge_legacy_play_stats(&t_map, &a_map);
    }
    if let Some(ar) = json.get("albumRatings").filter(|v| v.is_object()) {
        if let Some(personal) = ar.get("personal").and_then(|v| v.as_object()) {
            let mut p_map = std::collections::HashMap::new();
            for (k, v) in personal {
                if let Some(r) = v.as_f64() {
                    if r > 0.0 {
                        p_map.insert(k.clone(), r);
                    }
                }
            }
            let _ = state.db.merge_legacy_personal_ratings(&p_map);
        }
        if let Some(ext) = ar.get("external") {
            let _ = state.db.merge_legacy_external_ratings(ext);
        }
    } else if let Some(extra_ratings) = extra.get("albumRatings").and_then(|v| v.as_object()) {
        let mut p_map = std::collections::HashMap::new();
        for (k, v) in extra_ratings {
            if let Some(r) = v.as_f64() {
                if r > 0.0 {
                    p_map.insert(k.clone(), r);
                }
            }
        }
        let _ = state.db.merge_legacy_personal_ratings(&p_map);
    }
    if let Some(kv_obj) = json.get("metadataKv").and_then(|v| v.as_object()) {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        if let (Some(groups), Some(members)) = (kv_obj.get(roo_library::NS_MERGE), kv_obj.get(roo_library::NS_MERGE_TRACK)) {
            let cover = |path: &str| {
                extract_custom_cover_filename(path).and_then(|f| restored_covers.get(&f).cloned()).unwrap_or_else(|| path.to_string())
            };
            state.db.import_merges(groups, members, &from_backup, &cover).map_err(|e| format!("還原合併專輯失敗: {}", e))?;
        }
        for (ns, val) in kv_obj.iter().filter(|(ns, _)| ![roo_library::NS_MERGE, roo_library::NS_MERGE_TRACK].contains(&ns.as_str())) {
            if let Some(entries_obj) = val.as_object() {
                let mut batch = Vec::with_capacity(entries_obj.len());
                for (ek, ev) in entries_obj {
                    let track = match ns.as_str() {
                        roo_library::NS_TRACK | roo_library::NS_MANUAL_GENRE => Some(ek.as_str()),
                        roo_library::NS_CREDITS => roo_library::locked_track_id(ek),
                        _ => None,
                    };
                    if track.is_some_and(|id| !added_ids.contains(id)) {
                        continue;
                    }
                    if let Some(s) = ev.as_str() {
                        batch.push((ek.clone(), s.to_string(), now_ms));
                    } else if let Ok(s) = serde_json::to_string(ev) {
                        batch.push((ek.clone(), s, now_ms));
                    }
                }
                if !batch.is_empty() {
                    let _ = state.db.kv_cache_set_batch(ns, &batch);
                }
            }
        }
    }

    let imported_favorites = extra.get("favorites").cloned();
    let imported_favorite_snapshots = extra.get("favoriteSnapshots").cloned();
    let imported_playlists = extra.get("playlists").cloned();
    let imported_network_shares = extra.get("networkShares").cloned();
    let imported_network_folders = extra.get("networkFolders").cloned();
    let imported_play_stats = extra.get("playStats").cloned();
    let imported_playback_history = extra.get("playbackHistory").cloned();
    let imported_recently_played_albums = extra.get("recentlyPlayedAlbums").cloned();
    let imported_album_ratings = extra.get("albumRatings").cloned();
    let imported_listen_later = extra.get("listenLater").cloned();

    let (all_tracks, all_folders, catalog) = {
        let db = state.db.clone();
        let cache = state.catalog_cache.clone();
        let tracks_cache = state.tracks_cache.clone();
        tokio::task::spawn_blocking(move || -> Result<_, String> {
            let mut all_tracks = db.get_all_tracks().map_err(|e| e.to_string())?;
            let built = Arc::new(LibraryCatalog::build_from_tracks(&mut all_tracks));
            let catalog_payload = built.payload.clone();
            if let Ok(mut guard) = cache.write() {
                *guard = Some(built);
            }
            if let Ok(mut guard) = tracks_cache.write() {
                *guard = Some(Arc::new(all_tracks.clone()));
            }
            let all_folders = db.get_folders().map_err(|e| e.to_string())?;
            Ok((all_tracks, all_folders, catalog_payload))
        })
        .await
        .map_err(|e| format!("import catalog join error: {}", e))??
    };

    Ok(serde_json::json!({
        "success": true,
        "filePath": file_path_str,
        "data": {
            "tracks": all_tracks,
            "folders": all_folders,
            "catalog": catalog
        },
        "importedFavorites": imported_favorites,
        "importedFavoriteSnapshots": imported_favorite_snapshots,
        "importedPlaylists": imported_playlists,
        "importedNetworkShares": imported_network_shares,
        "importedNetworkFolders": imported_network_folders,
        "importedPlayStats": imported_play_stats,
        "importedPlaybackHistory": imported_playback_history,
        "importedRecentlyPlayedAlbums": imported_recently_played_albums,
        "importedAlbumRatings": imported_album_ratings,
        "importedListenLater": imported_listen_later,
        "report": {
            "folders": {
                "added": folders_added,
                "skipped": folders_skipped
            },
            "tracks": {
                "addedCount": tracks_added_count,
                "skippedCount": tracks_skipped.len(),
                "skipped": tracks_skipped
            }
        }
    }))
}

#[tauri::command]
pub async fn playlist_read_file(
    app: AppHandle,
    state: State<'_, LibraryState>,
) -> Result<serde_json::Value, String> {
    let picked = file_dialog(&app, |dialog| {
        dialog.add_filter("播放清單 (*.m3u, *.m3u8, *.json)", &["m3u", "m3u8", "json"]).pick_file()
    })
    .await?;
    let Some(path) = picked else {
        return Ok(serde_json::json!({ "canceled": true }));
    };
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("playlist")
        .to_string();
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|e| format!("讀取播放清單失敗: {}", e))?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }

    let is_json = file_name.to_ascii_lowercase().ends_with(".json")
        || text.trim_start().starts_with('{')
        || text.trim_start().starts_with('[');
    let resolved_items = if !is_json {
        if let Ok(catalog) = state.get_or_build_catalog().await {
            Some(catalog.resolve_m3u_entries(&text))
        } else {
            None
        }
    } else {
        None
    };

    Ok(serde_json::json!({
        "canceled": false,
        "success": true,
        "fileName": file_name,
        "text": text,
        "resolvedItems": resolved_items,
    }))
}

#[tauri::command]
pub async fn playlist_write_file(
    app: AppHandle,
    suggested_name: Option<String>,
    text: String,
    ext: Option<String>,
) -> Result<serde_json::Value, String> {
    let extension = ext.unwrap_or_else(|| "m3u8".to_string());
    let picked = file_dialog(&app, move |dialog| {
        let mut dialog = dialog.add_filter("Playlist", &[&extension]);
        if let Some(name) = suggested_name {
            dialog = dialog.set_file_name(&name);
        }
        dialog.save_file()
    })
    .await?;
    let Some(path) = picked else {
        return Ok(serde_json::json!({ "canceled": true }));
    };
    let path_str = path.to_string_lossy().to_string();
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(serde_json::json!({
        "canceled": false,
        "success": true,
        "path": path_str,
    }))
}

#[tauri::command]
pub async fn shell_open_external(url: String) -> Result<(), String> {
    open::that(&url).map_err(|e| e.to_string())
}

fn split_translate_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    for sentence in text.split_inclusive(|c| c == '。' || c == '.' || c == '!' || c == '?' || c == '\n') {
        let s_len = sentence.chars().count();
        if current_len + s_len > max_chars && !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
            current_len = 0;
        }
        if s_len > max_chars {
            // Hard-split overly long sentence by char boundary
            for ch in sentence.chars() {
                current.push(ch);
                current_len += 1;
                if current_len >= max_chars {
                    chunks.push(std::mem::take(&mut current));
                    current_len = 0;
                }
            }
        } else {
            current.push_str(sentence);
            current_len += s_len;
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

static GOOGLE_TRANSLATE_429_UNTIL_SECS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn detect_mymemory_source_lang(text: &str) -> &'static str {
    let mut has_kana = false;
    let mut has_hangul = false;
    for ch in text.chars() {
        let cp = ch as u32;
        if (0x3040..=0x30FF).contains(&cp) {
            has_kana = true;
            break;
        }
        if (0xAC00..=0xD7AF).contains(&cp) || (0x1100..=0x11FF).contains(&cp) {
            has_hangul = true;
        }
    }
    if has_kana {
        "ja"
    } else if has_hangul {
        "ko"
    } else {
        "autodetect"
    }
}

async fn translate_chunk_mymemory_single(
    client: &reqwest::Client,
    chunk: &str,
    source_lang: &str,
) -> Result<String, String> {
    let trimmed = chunk.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let langpair = format!("{}|zh-TW", source_lang);
    let resp = client
        .get("https://api.mymemory.translated.net/get")
        .query(&[("q", trimmed), ("langpair", langpair.as_str())])
        .send()
        .await
        .map_err(|e| format!("mymemory request failed: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("mymemory HTTP {}", resp.status()));
    }

    let data: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("mymemory JSON parse failed: {}", e))?;

    if data.get("quotaFinished").and_then(|v| v.as_bool()).unwrap_or(false) {
        return Err("mymemory quota finished".to_string());
    }
    if let Some(status) = data.get("responseStatus").and_then(|v| v.as_i64()) {
        if status != 200 {
            return Err(format!("mymemory status {}", status));
        }
    }
    if let Some(translated) = data
        .get("responseData")
        .and_then(|v| v.get("translatedText"))
        .and_then(|v| v.as_str())
    {
        let res = translated.trim().to_string();
        if !res.is_empty() && !res.to_uppercase().starts_with("MYMEMORY WARNING") {
            return Ok(res);
        }
    }
    Err("mymemory empty translation".to_string())
}

async fn translate_chunk_mymemory_zh_tw(
    client: &reqwest::Client,
    chunk: &str,
) -> Result<String, String> {
    let source_lang = detect_mymemory_source_lang(chunk);
    // MyMemory GET query limit is ~500 bytes; split along newline boundaries into <= 320-char batches
    if chunk.len() <= 380 {
        return translate_chunk_mymemory_single(client, chunk, source_lang).await;
    }

    let lines: Vec<&str> = chunk.split('\n').collect();
    let mut out_lines: Vec<String> = Vec::with_capacity(lines.len());
    let mut batch: Vec<&str> = Vec::new();
    let mut batch_bytes: usize = 0;

    for line in lines {
        let line_bytes = line.len() + 1;
        if !batch.is_empty() && batch_bytes + line_bytes > 380 {
            let joined = batch.join("\n");
            let translated = translate_chunk_mymemory_single(client, &joined, source_lang).await?;
            out_lines.push(translated);
            batch.clear();
            batch_bytes = 0;
        }
        batch.push(line);
        batch_bytes += line_bytes;
    }
    if !batch.is_empty() {
        let joined = batch.join("\n");
        let translated = translate_chunk_mymemory_single(client, &joined, source_lang).await?;
        out_lines.push(translated);
    }

    Ok(out_lines.join("\n"))
}

async fn translate_chunk_zh_tw(client: &reqwest::Client, chunk: &str) -> Result<String, String> {
    let trimmed = chunk.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let google_cooldown_until =
        GOOGLE_TRANSLATE_429_UNTIL_SECS.load(std::sync::atomic::Ordering::Relaxed);

    if now_secs >= google_cooldown_until {
        let google_res = client
            .post("https://translate.googleapis.com/translate_a/single")
            .query(&[
                ("client", "gtx"),
                ("sl", "auto"),
                ("tl", "zh-TW"),
                ("dt", "t"),
            ])
            .form(&[("q", trimmed)])
            .send()
            .await;

        match google_res {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(data) = resp.json::<serde_json::Value>().await {
                    if let Some(sentences) = data.get(0).and_then(|v| v.as_array()) {
                        let mut out = String::new();
                        for seg in sentences {
                            if let Some(s) = seg.get(0).and_then(|v| v.as_str()) {
                                out.push_str(s);
                            }
                        }
                        let res = out.trim().to_string();
                        if !res.is_empty() {
                            return Ok(res);
                        }
                    }
                }
            }
            Ok(resp) if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS => {
                // Back off Google Translate for 10 minutes and immediately fall back to MyMemory
                GOOGLE_TRANSLATE_429_UNTIL_SECS.store(
                    now_secs + 600,
                    std::sync::atomic::Ordering::Relaxed,
                );
                tracing::warn!("Google Translate returned HTTP 429; falling back to MyMemory");
            }
            Ok(resp) => {
                tracing::warn!(
                    "Google Translate returned HTTP {}; falling back to MyMemory",
                    resp.status()
                );
            }
            Err(e) => {
                tracing::warn!("Google Translate request failed ({}); falling back to MyMemory", e);
            }
        }
    }

    translate_chunk_mymemory_zh_tw(client, trimmed).await
}

#[tauri::command]
pub async fn util_translate_to_zh_tw(text: String) -> Result<String, String> {
    if text.trim().is_empty() {
        return Ok(String::new());
    }

    let client = crate::commands::http::shared_http_client();

    let paragraphs: Vec<&str> = text.split("\n\n").collect();
    let mut translated_paragraphs = Vec::with_capacity(paragraphs.len());

    for para in paragraphs {
        let trimmed = para.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() <= 1600 {
            let t = translate_chunk_zh_tw(&client, trimmed)
                .await
                .unwrap_or_else(|_| trimmed.to_string());
            translated_paragraphs.push(t);
        } else {
            let chunks = split_translate_chunks(trimmed, 1500);
            let mut merged = String::new();
            for chunk in chunks {
                let t = translate_chunk_zh_tw(&client, &chunk)
                    .await
                    .unwrap_or_else(|_| chunk);
                if !merged.is_empty() && !t.is_empty() {
                    merged.push(' ');
                }
                merged.push_str(&t);
            }
            translated_paragraphs.push(merged);
        }
    }

    if translated_paragraphs.is_empty() {
        Ok(text)
    } else {
        Ok(translated_paragraphs.join("\n\n"))
    }
}

fn decode_text_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) && bytes.len() >= 4 {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) && bytes.len() >= 4 {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn has_lrc_timestamps(text: &str) -> bool {
    let bytes = text.as_bytes();
    for i in 0..bytes.len().saturating_sub(6) {
        if bytes[i] == b'[' && bytes[i + 1].is_ascii_digit() {
            // Check [m:ss or [mm:ss
            if (bytes[i + 2] == b':' && bytes[i + 3].is_ascii_digit() && bytes[i + 4].is_ascii_digit())
                || (bytes[i + 2].is_ascii_digit()
                    && bytes[i + 3] == b':'
                    && bytes[i + 4].is_ascii_digit()
                    && bytes[i + 5].is_ascii_digit())
            {
                return true;
            }
        }
    }
    false
}

#[tauri::command]
pub async fn library_parse_m3u(text: String) -> Result<Vec<roo_library::ParsedM3uEntry>, String> {
    Ok(roo_library::parse_m3u_text(&text))
}

#[tauri::command]
pub async fn library_resolve_m3u(
    text: String,
    state: State<'_, LibraryState>,
) -> Result<Vec<roo_library::ResolvedM3uEntry>, String> {
    let catalog = state.get_or_build_catalog().await?;
    Ok(catalog.resolve_m3u_entries(&text))
}

#[tauri::command]
pub async fn library_match_songs(
    queries: Vec<roo_library::SongMatchQuery>,
    state: State<'_, LibraryState>,
) -> Result<Vec<roo_library::SongMatchHit>, String> {
    let catalog = state.get_or_build_catalog().await?;
    Ok(catalog.match_songs(&queries))
}

#[tauri::command]
pub async fn library_get_album_credits(
    album_key: String,
    track_ids: Vec<String>,
    state: State<'_, LibraryState>,
) -> Result<serde_json::Value, String> {
    let checked = state.db.has_checked_album_credits(&album_key).unwrap_or(false);
    let credits = state
        .db
        .get_credits_for_album(&album_key, &track_ids)
        .map_err(|e| e.to_string())?;
    Ok(serde_json::json!({
        "checked": checked,
        "credits": credits,
    }))
}

#[tauri::command]
pub async fn library_get_batch_album_credit_flags(
    queries: Vec<AlbumCreditsLookupInput>,
    state: State<'_, LibraryState>,
) -> Result<Vec<AlbumCreditFlags>, String> {
    if queries.is_empty() {
        return Ok(Vec::new());
    }
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        db.get_batch_album_credit_flags(&queries)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("batch album credit flags join error: {}", e))?
}

#[tauri::command]
pub async fn library_save_credits(
    credits: Vec<serde_json::Value>,
    statuses: Option<Vec<serde_json::Value>>,
    state: State<'_, LibraryState>,
) -> Result<usize, String> {
    let parsed_credits = parse_credit_inputs(&credits, "tidal");
    let parsed_statuses: Vec<AlbumStatusInput> = statuses
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| {
            let album_key = v
                .get("albumKey")
                .or_else(|| v.get("album_key"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if album_key.is_empty() {
                return None;
            }
            Some(AlbumStatusInput {
                album_key,
                source: v
                    .get("source")
                    .and_then(|x| x.as_str())
                    .unwrap_or("tidal")
                    .to_string(),
                credit_count: v
                    .get("creditCount")
                    .or_else(|| v.get("credit_count"))
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0) as usize,
                album_title: v
                    .get("albumTitle")
                    .or_else(|| v.get("album_title"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                album_artist: v
                    .get("albumArtist")
                    .or_else(|| v.get("album_artist"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
                is_tidal: v
                    .get("isTidal")
                    .or_else(|| v.get("is_tidal"))
                    .and_then(|x| x.as_bool())
                    .unwrap_or(false),
                tidal_album_id: v
                    .get("tidalAlbumId")
                    .or_else(|| v.get("tidal_album_id"))
                    .and_then(|x| {
                        x.as_str()
                            .map(|s| s.to_string())
                            .or_else(|| x.as_i64().map(|n| n.to_string()))
                    }),
                year: v.get("year").and_then(|x| x.as_u64()).map(|n| n as u32),
                cover_path: v
                    .get("coverPath")
                    .or_else(|| v.get("cover"))
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string()),
            })
        })
        .collect();

    state
        .db
        .upsert_credits(&parsed_credits, &parsed_statuses)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn library_compare_album_credits(
    album_key: String,
    track_ids: Vec<String>,
    inline_credits: Option<Vec<serde_json::Value>>,
    role_filter: Option<String>,
    limit: Option<usize>,
    title: Option<String>,
    artist: Option<String>,
    state: State<'_, LibraryState>,
) -> Result<Vec<roo_library::AlbumComparisonMatch>, String> {
    let inline_parsed = inline_credits
        .as_deref()
        .map(|items| parse_credit_inputs(items, "tidal"))
        .unwrap_or_default();
    let catalog = state.get_or_build_catalog().await?;
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let matches = db
            .compare_album_credits(&album_key, &track_ids, &inline_parsed, role_filter.as_deref(), usize::MAX)
            .map_err(|e| e.to_string())?;
        let artist = artist.unwrap_or_default();
        let source = roo_library::LinkSource {
            title: title.unwrap_or_default(),
            own_names: db.artist_names(&artist),
            artist,
        };
        Ok(catalog.related_albums(&source, matches, limit.unwrap_or(RELATED_ALBUMS_SHOWN)))
    })
    .await
    .map_err(|e| format!("related albums join error: {}", e))?
}

#[tauri::command]
pub async fn library_query_person_credits(
    person_name: String,
    role_filter: Option<String>,
    state: State<'_, LibraryState>,
) -> Result<roo_library::PersonCreditsBundle, String> {
    state
        .db
        .query_person_credits(&person_name, role_filter.as_deref())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn library_list_credit_people(
    role_filter: Option<String>,
    query: Option<String>,
    limit: Option<usize>,
    state: State<'_, LibraryState>,
) -> Result<Vec<roo_library::CreditDirectoryEntry>, String> {
    state
        .db
        .list_credit_people(role_filter.as_deref(), query.as_deref(), limit.unwrap_or(200))
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn library_get_credit_stats(
    state: State<'_, LibraryState>,
) -> Result<roo_library::CreditStatsSummary, String> {
    state.db.get_credit_stats().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn library_get_unchecked_tidal_albums(
    limit: Option<usize>,
    state: State<'_, LibraryState>,
) -> Result<Vec<serde_json::Value>, String> {
    let list = state
        .db
        .get_unchecked_tidal_albums(limit.unwrap_or(20))
        .map_err(|e| e.to_string())?;
    Ok(list
        .into_iter()
        .map(|(album_key, tidal_album_id, title, artist)| {
            serde_json::json!({
                "albumKey": album_key,
                "tidalAlbumId": tidal_album_id,
                "title": title,
                "artist": artist,
            })
        })
        .collect())
}

#[tauri::command]
pub async fn library_credits_begin_scan(state: State<'_, LibraryState>) -> Result<u64, String> {
    Ok(state.credits_scan_generation.fetch_add(1, Ordering::SeqCst) + 1)
}

#[tauri::command]
pub async fn library_credits_cancel_scan(state: State<'_, LibraryState>) -> Result<(), String> {
    state.credits_scan_generation.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

pub(crate) fn run_local_credits_backfill_batch(
    db: &LibraryDatabase,
    targets: Vec<TrackRecord>,
    allow_unc: bool,
    gen_counter: Option<&AtomicU64>,
    scan_gen: Option<u64>,
) -> Result<(serde_json::Value, usize), String> {
    if targets.is_empty() {
        return Ok((
            serde_json::json!({
                "processedTracks": 0,
                "processedAlbums": 0,
                "savedCredits": 0,
                "remainingUnchecked": 0,
                "canceled": false,
            }),
            0,
        ));
    }

    let is_canceled = || -> bool {
        match (gen_counter, scan_gen) {
            (Some(counter), Some(expected)) => counter.load(Ordering::Relaxed) != expected,
            _ => false,
        }
    };

    // Group tracks by album so a mid-batch cancellation only commits complete albums
    // and never falsely marks an interrupted album as checked in `album_credit_status`.
    let mut album_order: Vec<String> = Vec::new();
    let mut album_groups: std::collections::HashMap<String, Vec<TrackRecord>> =
        std::collections::HashMap::new();
    for t in targets {
        let a_key = canonical_album_key_for_track(&t);
        if !album_groups.contains_key(&a_key) {
            album_order.push(a_key.clone());
        }
        album_groups.entry(a_key).or_default().push(t);
    }

    let mut collected: Vec<CreditRecord> = Vec::new();
    let mut statuses: Vec<AlbumStatusInput> = Vec::new();
    let mut processed_tracks = 0usize;
    let mut was_canceled = false;

    for a_key in album_order {
        if is_canceled() {
            was_canceled = true;
            break;
        }
        let Some(album_tracks) = album_groups.remove(&a_key) else {
            continue;
        };
        let Some(first) = album_tracks.first() else {
            continue;
        };

        let mut album_creds: Vec<CreditRecord> = Vec::new();
        let mut status_entry = AlbumStatusInput {
            album_key: a_key.clone(),
            source: "local_tag".to_string(),
            credit_count: 0,
            album_title: first.album.clone(),
            album_artist: if first.album_artist.trim().is_empty() {
                first.artist.clone()
            } else {
                first.album_artist.clone()
            },
            is_tidal: false,
            tidal_album_id: None,
            year: first.year,
            cover_path: first.cover_path.clone(),
        };

        let mut album_interrupted = false;
        for t in &album_tracks {
            if is_canceled() {
                was_canceled = true;
                album_interrupted = true;
                break;
            }
            let p = Path::new(&t.path);
            if p.is_file() {
                if let Some(mut extracted) = extract_credits_from_audio_file(p, &t.id, &a_key) {
                    album_creds.append(&mut extracted);
                }
            }
            for ac in extract_artist_credits_from_track(t) {
                album_creds.push(ac);
            }
        }

        if album_interrupted {
            break;
        }

        status_entry.credit_count = album_creds.len();
        processed_tracks += album_tracks.len();
        collected.append(&mut album_creds);
        statuses.push(status_entry);
    }

    let processed_albums = statuses.len();
    let saved_credits = if processed_albums > 0 {
        db.upsert_credits(&collected, &statuses)
            .map_err(|e| e.to_string())?
    } else {
        0
    };
    let remaining_unchecked = if was_canceled {
        db.get_unchecked_local_tracks(1, allow_unc)
            .map(|v| v.len())
            .unwrap_or(1)
    } else {
        db.get_unchecked_local_tracks(1, allow_unc)
            .map(|v| v.len())
            .unwrap_or(0)
    };

    Ok((
        serde_json::json!({
            "processedTracks": processed_tracks,
            "processedAlbums": processed_albums,
            "savedCredits": saved_credits,
            "remainingUnchecked": remaining_unchecked,
            "canceled": was_canceled,
        }),
        processed_albums,
    ))
}

#[tauri::command]
pub async fn library_backfill_local_credits(
    app: AppHandle,
    state: State<'_, LibraryState>,
    max_tracks: Option<usize>,
    include_unc: Option<bool>,
    specific_track_ids: Option<Vec<String>>,
    scan_gen: Option<u64>,
) -> Result<serde_json::Value, String> {
    let db = state.db.clone();
    let gen_counter = state.credits_scan_generation.clone();
    let app_clone = app.clone();
    let max_n = max_tracks.unwrap_or(400);
    let allow_unc = include_unc.unwrap_or(false);

    tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
        let targets: Vec<TrackRecord> = if let Some(ids) = specific_track_ids {
            if ids.is_empty() {
                db.get_unchecked_local_tracks(max_n, allow_unc)
                    .map_err(|e| e.to_string())?
            } else {
                let id_set: std::collections::HashSet<String> = ids.into_iter().collect();
                db.get_all_tracks()
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .filter(|t| !t.is_tidal && id_set.contains(&t.id))
                    .collect()
            }
        } else {
            db.get_unchecked_local_tracks(max_n, allow_unc)
                .map_err(|e| e.to_string())?
        };

        let (payload, processed_albums) =
            run_local_credits_backfill_batch(&db, targets, allow_unc, Some(&gen_counter), scan_gen)?;

        if processed_albums > 0 {
            let _ = app_clone.emit("library:creditsUpdated", payload.clone());
        }

        Ok(payload)
    })
    .await
    .map_err(|e| format!("backfill local credits join error: {}", e))?
}

#[tauri::command]
pub async fn library_read_track_lyrics(file_path: String) -> Result<Option<serde_json::Value>, String> {
    let trimmed = file_path.trim().to_string();
    if trimmed.is_empty() {
        return Ok(None);
    }
    tokio::task::spawn_blocking(move || {
        use lofty::file::TaggedFileExt;
        let audio_path = std::path::PathBuf::from(&trimmed);

        // 1. Sidecar .lrc file next to the audio file
        let lrc_path = audio_path.with_extension("lrc");
        if lrc_path.is_file() {
            if let Ok(bytes) = std::fs::read(&lrc_path) {
                let raw = decode_text_bytes(&bytes).trim().to_string();
                if !raw.is_empty() {
                    let is_synced = has_lrc_timestamps(&raw);
                    return Some(serde_json::json!({
                        "source": "本機 LRC 歌詞檔",
                        "synced": if is_synced { Some(raw.clone()) } else { None },
                        "plain": raw,
                    }));
                }
            }
        }

        // 2. Embedded lyrics tag inside the audio file (USLT / LYRICS / ©lyr / APE Lyrics)
        if audio_path.is_file() {
            if let Ok(tagged) = roo_library::read_tagged_file(&audio_path) {
                let mut found: Option<String> = None;
                if let Some(primary) = tagged.primary_tag() {
                    if let Some(s) = primary.get_string(&lofty::tag::ItemKey::Lyrics) {
                        let t = s.trim();
                        if !t.is_empty() {
                            found = Some(t.to_string());
                        }
                    }
                }
                if found.is_none() {
                    for tag in tagged.tags() {
                        if let Some(s) = tag.get_string(&lofty::tag::ItemKey::Lyrics) {
                            let t = s.trim();
                            if !t.is_empty() {
                                found = Some(t.to_string());
                                break;
                            }
                        }
                    }
                }
                if let Some(raw) = found {
                    let is_synced = has_lrc_timestamps(&raw);
                    return Some(serde_json::json!({
                        "source": "音訊檔案內嵌歌詞",
                        "synced": if is_synced { Some(raw.clone()) } else { None },
                        "plain": raw,
                    }));
                }
            }
        }

        None
    })
    .await
    .map_err(|e| format!("read track lyrics join error: {}", e))
}

struct AnalyzedTrackAudio {
    analysis: ReplayGainAnalysis,
    block_powers: Vec<f64>,
}

enum TrackAnalyzeOutcome {
    Done(AnalyzedTrackAudio),
    FailedOrSkipped,
    PausedByPlayback,
    Canceled,
}

fn analyze_local_file_replaygain(
    path: &str,
    cancel: &AtomicBool,
    ctrl: &ReplayGainScanControl,
) -> TrackAnalyzeOutcome {
    let p = Path::new(path);
    if !p.is_file() {
        return TrackAnalyzeOutcome::FailedOrSkipped;
    }
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "dff" {
        return TrackAnalyzeOutcome::FailedOrSkipped;
    }

    let mut analyzer: Option<Bs1770Analyzer> = None;
    let mut canceled_abort = false;
    let mut paused_abort = false;

    let res = roo_decoder::stream_pcm_chunks(path, |sample_rate, left, right| {
        if cancel.load(Ordering::Relaxed) || !ctrl.enabled.load(Ordering::Relaxed) {
            canceled_abort = true;
            return false;
        }
        if ctrl.playback_paused.load(Ordering::Relaxed) {
            paused_abort = true;
            return false;
        }
        let eng = analyzer.get_or_insert_with(|| Bs1770Analyzer::new(sample_rate));
        eng.process_chunk(left, right);
        if cancel.load(Ordering::Relaxed) || !ctrl.enabled.load(Ordering::Relaxed) {
            canceled_abort = true;
            return false;
        }
        if ctrl.playback_paused.load(Ordering::Relaxed) {
            paused_abort = true;
            return false;
        }
        true
    });

    if canceled_abort || cancel.load(Ordering::Relaxed) || !ctrl.enabled.load(Ordering::Relaxed) {
        return TrackAnalyzeOutcome::Canceled;
    }
    if paused_abort {
        return TrackAnalyzeOutcome::PausedByPlayback;
    }
    if res.is_err() {
        return TrackAnalyzeOutcome::FailedOrSkipped;
    }

    let Some(eng) = analyzer else {
        return TrackAnalyzeOutcome::FailedOrSkipped;
    };
    match eng.finish() {
        Some(analysis) => TrackAnalyzeOutcome::Done(AnalyzedTrackAudio {
            analysis,
            block_powers: eng.block_powers().to_vec(),
        }),
        None => TrackAnalyzeOutcome::FailedOrSkipped,
    }
}

fn emit_rg_scan_state(
    app: &AppHandle,
    ctrl: &ReplayGainScanControl,
    current_track: Option<&str>,
) {
    let _ = app.emit("library:replaygainScanState", ctrl.status_json(current_track));
}

struct ReplayGainWorkerGuard {
    ctrl: Arc<ReplayGainScanControl>,
    disarmed: bool,
}

impl Drop for ReplayGainWorkerGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            if let Ok(mut lc) = self.ctrl.lifecycle.lock() {
                lc.running = false;
                lc.rescan_pending = false;
            }
            self.ctrl.scanning.store(false, Ordering::SeqCst);
            self.ctrl.paused_waiting.store(false, Ordering::SeqCst);
        }
    }
}

fn wait_while_playback_paused<F>(
    ctrl: &ReplayGainScanControl,
    is_canceled: &F,
    on_pause: impl Fn(),
    on_resume: impl Fn(),
) -> bool
where
    F: Fn() -> bool,
{
    if is_canceled() {
        return false;
    }
    let mut guard = ctrl.pause_lock.lock().unwrap_or_else(|e| e.into_inner());
    if is_canceled() {
        return false;
    }
    if !ctrl.playback_paused.load(Ordering::SeqCst) {
        return true;
    }
    ctrl.scanning.store(false, Ordering::SeqCst);
    ctrl.paused_waiting.store(true, Ordering::SeqCst);
    drop(guard);
    on_pause();

    guard = ctrl.pause_lock.lock().unwrap_or_else(|e| e.into_inner());
    while !is_canceled() && ctrl.playback_paused.load(Ordering::SeqCst) {
        guard = ctrl.pause_cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
    }
    drop(guard);

    ctrl.paused_waiting.store(false, Ordering::SeqCst);
    if is_canceled() {
        return false;
    }
    ctrl.scanning.store(true, Ordering::SeqCst);
    on_resume();
    true
}

fn extract_tidal_track_id(t: &TrackRecord) -> Option<String> {
    let candidate = t
        .tidal_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| t.id.strip_prefix("tidal_"))
        .or_else(|| t.path.strip_prefix("tidal://track/"));
    let clean: String = candidate?
        .trim()
        .trim_start_matches("tidal_")
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

fn extract_tidal_album_id(t: &TrackRecord) -> Option<String> {
    let raw = t.tidal_album_id.as_deref()?.trim();
    let clean: String = raw
        .trim_start_matches("tidal_album_")
        .trim_start_matches("tidal_")
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

fn tidal_album_group_key(t: &TrackRecord) -> String {
    extract_tidal_album_id(t)
        .map(|aid| format!("tidal_alb:{}", aid))
        .unwrap_or_else(|| canonical_album_key_for_track(t))
}

fn build_tidal_rg_plan(
    raw_tidal: Vec<TrackRecord>,
    tidal: Option<&TidalState>,
) -> (Vec<(String, Option<String>, Vec<TrackRecord>)>, usize) {
    let Some(tidal_st) = tidal else {
        return (Vec::new(), 0);
    };
    if tidal_st.has_auth_token().is_none() || raw_tidal.is_empty() {
        return (Vec::new(), 0);
    }

    let mut order: Vec<String> = Vec::new();
    let mut groups: std::collections::HashMap<String, (Option<String>, Vec<TrackRecord>)> =
        std::collections::HashMap::new();
    for t in raw_tidal {
        let key = tidal_album_group_key(&t);
        let aid = extract_tidal_album_id(&t);
        if !groups.contains_key(&key) {
            order.push(key.clone());
            groups.insert(key.clone(), (aid.clone(), Vec::new()));
        }
        if let Some(entry) = groups.get_mut(&key) {
            if entry.0.is_none() && aid.is_some() {
                entry.0 = aid;
            }
            entry.1.push(t);
        }
    }

    let mut planned = Vec::new();
    let mut total_tracks = 0usize;
    for key in order {
        let Some((aid, trks)) = groups.remove(&key) else {
            continue;
        };
        let needs_track = trks.iter().any(|t| {
            t.rg_track_gain.is_none()
                && extract_tidal_track_id(t)
                    .map(|tid| !tidal_st.is_rg_checked_cached(&format!("track:{}", tid)))
                    .unwrap_or(false)
        });
        let needs_album_rg = !tidal_st.is_rg_checked_cached(&format!("album_rg:{}", key))
            && trks.iter().any(|t| t.rg_album_gain.is_none())
            && trks.iter().any(|t| extract_tidal_track_id(t).is_some());
        if needs_track || needs_album_rg {
            total_tracks += trks.len();
            planned.push((key, aid, trks));
        }
    }
    (planned, total_tracks)
}

async fn wait_if_paused_async(
    app: &AppHandle,
    ctrl: &Arc<ReplayGainScanControl>,
    my_gen: u64,
    cancel: &Arc<AtomicBool>,
) -> bool {
    let app_c = app.clone();
    let ctrl_c = ctrl.clone();
    let cancel_c = cancel.clone();
    tokio::task::spawn_blocking(move || {
        let is_canceled = || {
            cancel_c.load(Ordering::Relaxed)
                || !ctrl_c.enabled.load(Ordering::SeqCst)
                || ctrl_c.generation.load(Ordering::SeqCst) != my_gen
        };
        wait_while_playback_paused(
            &ctrl_c,
            &is_canceled,
            || emit_rg_scan_state(&app_c, &ctrl_c, None),
            || emit_rg_scan_state(&app_c, &ctrl_c, None),
        )
    })
    .await
    .unwrap_or(false)
}

async fn pace_sleep_async(
    ctrl: &ReplayGainScanControl,
    dur: std::time::Duration,
    my_gen: u64,
    cancel: &AtomicBool,
) {
    let deadline = tokio::time::Instant::now() + dur;
    loop {
        let notified = ctrl.state_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if cancel.load(Ordering::Relaxed)
            || !ctrl.enabled.load(Ordering::SeqCst)
            || ctrl.generation.load(Ordering::SeqCst) != my_gen
            || ctrl.playback_paused.load(Ordering::SeqCst)
        {
            break;
        }
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break,
            _ = notified => {},
        }
    }
}

async fn run_tidal_tier1_replaygain(
    app: &AppHandle,
    db: &Arc<LibraryDatabase>,
    ctrl: &Arc<ReplayGainScanControl>,
    tidal: &TidalState,
    tidal_groups: Vec<(String, Option<String>, Vec<TrackRecord>)>,
    my_gen: u64,
    cancel: &Arc<AtomicBool>,
    processed_count: &mut usize,
) {
    let is_canceled = || {
        cancel.load(Ordering::Relaxed)
            || !ctrl.enabled.load(Ordering::SeqCst)
            || ctrl.generation.load(Ordering::SeqCst) != my_gen
    };

    let mut tidal_aborted = false;
    let mut rate_limit_hits = 0u32;

    for (grp_key, aid_opt, alb_tracks) in tidal_groups {
        if is_canceled() || tidal_aborted {
            break;
        }
        if !wait_if_paused_async(app, ctrl, my_gen, cancel).await {
            break;
        }

        let mut resolved: std::collections::HashMap<String, TidalReplayGainMeta> =
            std::collections::HashMap::new();
        let mut album_gain: Option<f64> = alb_tracks.iter().find_map(|t| t.rg_album_gain);
        let mut album_peak: Option<f64> = alb_tracks.iter().find_map(|t| t.rg_album_peak);
        let any_missing_track_rg = alb_tracks.iter().any(|t| t.rg_track_gain.is_none());

        // Step A: Inspect album items metadata first (cached or 1 call per album)
        if any_missing_track_rg {
            if let Some(ref aid) = aid_opt {
                if is_canceled() || !wait_if_paused_async(app, ctrl, my_gen, cancel).await {
                    break;
                }
                match tidal.bg_fetch_album_items_rg(aid).await {
                    Ok(item_map) => {
                        rate_limit_hits = 0;
                        for trk in &alb_tracks {
                            if let Some(tid) = extract_tidal_track_id(trk) {
                                if let Some(meta) = item_map.get(&tid) {
                                    album_gain = album_gain.or(meta.album_gain);
                                    album_peak = album_peak.or(meta.album_peak);
                                    if meta.track_gain.is_some() || meta.album_gain.is_some() {
                                        resolved.insert(trk.id.clone(), *meta);
                                    }
                                }
                            }
                        }
                    }
                    Err(TidalBgApiError::AuthExpired) => {
                        tidal_aborted = true;
                    }
                    Err(TidalBgApiError::RateLimited(wait_dur)) => {
                        rate_limit_hits += 1;
                        if rate_limit_hits >= 2 || wait_dur > std::time::Duration::from_secs(60) {
                            tidal_aborted = true;
                        } else {
                            pace_sleep_async(ctrl, wait_dur, my_gen, cancel).await;
                        }
                    }
                    Err(TidalBgApiError::NotFound | TidalBgApiError::Transient) => {}
                }
                if !is_canceled() && !tidal_aborted {
                    pace_sleep_async(ctrl, std::time::Duration::from_millis(80), my_gen, cancel).await;
                }
            }
        }

        if is_canceled() || tidal_aborted {
            break;
        }

        // Step B: Query playbackinfopostpaywall JSON (no audio downloaded) for any remaining
        // tracks missing `rg_track_gain`, or 1 representative track if `albumReplayGain` is missing.
        let mut query_indices: Vec<usize> = Vec::new();
        for (i, trk) in alb_tracks.iter().enumerate() {
            let has_tg = trk.rg_track_gain.is_some()
                || resolved.get(&trk.id).and_then(|m| m.track_gain).is_some();
            if !has_tg {
                if let Some(tid) = extract_tidal_track_id(trk) {
                    if !tidal.is_rg_checked_cached(&format!("track:{}", tid)) {
                        query_indices.push(i);
                    }
                }
            }
        }
        if query_indices.is_empty()
            && album_gain.is_none()
            && !tidal.is_rg_checked_cached(&format!("album_rg:{}", grp_key))
        {
            if let Some((i, _)) = alb_tracks
                .iter()
                .enumerate()
                .find(|(_, t)| extract_tidal_track_id(t).is_some())
            {
                query_indices.push(i);
            }
        }

        let query_set: std::collections::HashSet<usize> = query_indices.iter().copied().collect();
        let pre_done = alb_tracks.len().saturating_sub(query_set.len());
        if pre_done > 0 {
            *processed_count += pre_done;
            ctrl.processed.store(*processed_count, Ordering::SeqCst);
            emit_rg_scan_state(app, ctrl, None);
        }

        let mut album_had_transient_err = false;
        let mut queried_any_ok = false;

        for idx in query_indices {
            if is_canceled() || tidal_aborted {
                break;
            }
            if !wait_if_paused_async(app, ctrl, my_gen, cancel).await {
                break;
            }
            let trk = &alb_tracks[idx];
            let Some(tid) = extract_tidal_track_id(trk) else {
                *processed_count += 1;
                ctrl.processed.store(*processed_count, Ordering::SeqCst);
                continue;
            };
            emit_rg_scan_state(app, ctrl, Some(&trk.title));

            match tidal.bg_fetch_track_playbackinfo_rg(&tid).await {
                Ok(meta) => {
                    rate_limit_hits = 0;
                    queried_any_ok = true;
                    album_gain = album_gain.or(meta.album_gain);
                    album_peak = album_peak.or(meta.album_peak);
                    if meta.track_gain.is_some() || meta.album_gain.is_some() {
                        resolved.insert(trk.id.clone(), meta);
                    }
                    if trk.rg_track_gain.is_none() && meta.track_gain.is_none() {
                        tidal.mark_rg_checked(&format!("track:{}", tid));
                    }
                }
                Err(TidalBgApiError::NotFound) => {
                    tidal.mark_rg_checked(&format!("track:{}", tid));
                }
                Err(TidalBgApiError::AuthExpired) => {
                    tidal_aborted = true;
                    break;
                }
                Err(TidalBgApiError::RateLimited(wait_dur)) => {
                    album_had_transient_err = true;
                    rate_limit_hits += 1;
                    if rate_limit_hits >= 2 || wait_dur > std::time::Duration::from_secs(60) {
                        tidal_aborted = true;
                        break;
                    }
                    pace_sleep_async(ctrl, wait_dur, my_gen, cancel).await;
                }
                Err(TidalBgApiError::Transient) => {
                    album_had_transient_err = true;
                }
            }

            *processed_count += 1;
            ctrl.processed.store(*processed_count, Ordering::SeqCst);
            emit_rg_scan_state(app, ctrl, None);

            if !is_canceled() && !tidal_aborted {
                pace_sleep_async(ctrl, std::time::Duration::from_millis(120), my_gen, cancel).await;
            }
        }

        if queried_any_ok && !album_had_transient_err && !tidal_aborted && album_gain.is_none() {
            tidal.mark_rg_checked(&format!("album_rg:{}", grp_key));
        }

        // Persist any newly resolved ReplayGain fields safely (COALESCE preserves existing non-NULL DB values)
        let mut db_updates: Vec<(String, Option<f64>, Option<f64>, Option<f64>, Option<f64>, Option<String>)> =
            Vec::new();
        let mut ui_updates: Vec<serde_json::Value> = Vec::new();
        for trk in &alb_tracks {
            let meta = resolved.get(&trk.id).copied().unwrap_or_default();
            let new_tg = if trk.rg_track_gain.is_none() {
                meta.track_gain
            } else {
                None
            };
            let new_tp = if trk.rg_track_peak.is_none() {
                meta.track_peak
            } else {
                None
            };
            let new_ag = if trk.rg_album_gain.is_none() {
                meta.album_gain.or(album_gain)
            } else {
                None
            };
            let new_ap = if trk.rg_album_peak.is_none() {
                meta.album_peak.or(album_peak)
            } else {
                None
            };
            if new_tg.is_some() || new_tp.is_some() || new_ag.is_some() || new_ap.is_some() {
                let eff_tg = trk.rg_track_gain.or(new_tg);
                let eff_tp = trk.rg_track_peak.or(new_tp);
                let eff_ag = trk.rg_album_gain.or(new_ag);
                let eff_ap = trk.rg_album_peak.or(new_ap);
                let new_src = if eff_tg.is_some() || eff_ag.is_some() {
                    Some("tag".to_string())
                } else {
                    None
                };
                let eff_src = trk.rg_source.clone().or_else(|| new_src.clone());
                db_updates.push((trk.id.clone(), new_tg, new_tp, new_ag, new_ap, new_src));
                ui_updates.push(serde_json::json!({
                    "id": trk.id,
                    "rgTrackGain": eff_tg,
                    "rgTrackPeak": eff_tp,
                    "rgAlbumGain": eff_ag,
                    "rgAlbumPeak": eff_ap,
                    "rgSource": eff_src,
                }));
            }
        }

        if !db_updates.is_empty() {
            let db_save = db.clone();
            if let Ok(Ok(_)) = tokio::task::spawn_blocking(move || db_save.update_tracks_replaygain(&db_updates)).await {
                let _ = app.emit(
                    "library:replaygainUpdated",
                    serde_json::json!({ "updates": ui_updates }),
                );
            }
        }
    }
}

fn spawn_replaygain_worker(
    app: AppHandle,
    db: Arc<LibraryDatabase>,
    ctrl: Arc<ReplayGainScanControl>,
) {
    if !ctrl.enabled.load(Ordering::SeqCst) {
        return;
    }
    {
        let mut lc = ctrl.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        if lc.running {
            lc.rescan_pending = true;
            return;
        }
        lc.running = true;
        lc.rescan_pending = false;
    }

    tokio::spawn(async move {
        let mut lifecycle_guard = ReplayGainWorkerGuard {
            ctrl: ctrl.clone(),
            disarmed: false,
        };
        let _guard = ctrl.worker_mutex.lock().await;
        let tidal_opt = app.try_state::<TidalState>().map(|s| s.inner().clone());

        loop {
            if !ctrl.enabled.load(Ordering::SeqCst) {
                let mut lc = ctrl.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
                lc.running = false;
                lc.rescan_pending = false;
                ctrl.scanning.store(false, Ordering::SeqCst);
                ctrl.paused_waiting.store(false, Ordering::SeqCst);
                emit_rg_scan_state(&app, &ctrl, None);
                lifecycle_guard.disarmed = true;
                break;
            }

            let db_check = db.clone();
            let tidal_check = tidal_opt.clone();
            let (targets, tidal_groups, tidal_track_total) = match tokio::task::spawn_blocking(move || {
                let local = db_check.get_local_tracks_missing_replaygain(false)?;
                let raw_tidal = if tidal_check
                    .as_ref()
                    .and_then(|t| t.has_auth_token())
                    .is_some()
                {
                    db_check.get_tidal_tracks_missing_replaygain().unwrap_or_default()
                } else {
                    Vec::new()
                };
                let (groups, t_count) = build_tidal_rg_plan(raw_tidal, tidal_check.as_ref());
                Ok::<_, anyhow::Error>((local, groups, t_count))
            })
            .await
            {
                Ok(Ok(v)) => v,
                _ => {
                    let mut lc = ctrl.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
                    lc.running = false;
                    lc.rescan_pending = false;
                    ctrl.scanning.store(false, Ordering::SeqCst);
                    ctrl.paused_waiting.store(false, Ordering::SeqCst);
                    emit_rg_scan_state(&app, &ctrl, None);
                    lifecycle_guard.disarmed = true;
                    break;
                }
            };

            let combined_total = targets.len() + tidal_track_total;
            if combined_total == 0 {
                ctrl.processed.store(0, Ordering::SeqCst);
                ctrl.total.store(0, Ordering::SeqCst);
                ctrl.scanning.store(false, Ordering::SeqCst);
                ctrl.paused_waiting.store(false, Ordering::SeqCst);
                let mut lc = ctrl.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
                if ctrl.enabled.load(Ordering::SeqCst) && lc.rescan_pending {
                    lc.rescan_pending = false;
                    continue;
                }
                lc.running = false;
                lc.rescan_pending = false;
                emit_rg_scan_state(&app, &ctrl, None);
                lifecycle_guard.disarmed = true;
                break;
            }

            let my_gen = ctrl.generation.fetch_add(1, Ordering::SeqCst) + 1;
            let cancel = Arc::new(AtomicBool::new(false));
            if let Ok(mut cguard) = ctrl.cancel_flag.lock() {
                *cguard = Some(cancel.clone());
            }

            ctrl.processed.store(0, Ordering::SeqCst);
            ctrl.total.store(combined_total, Ordering::SeqCst);
            if ctrl.playback_paused.load(Ordering::SeqCst) {
                ctrl.scanning.store(false, Ordering::SeqCst);
                ctrl.paused_waiting.store(true, Ordering::SeqCst);
            } else {
                ctrl.paused_waiting.store(false, Ordering::SeqCst);
                ctrl.scanning.store(true, Ordering::SeqCst);
            }
            emit_rg_scan_state(&app, &ctrl, None);

            let mut processed_count = 0usize;

            // Phase A: Local audio files (parallel multi-worker album BS.1770 PCM scan + fast embedded tag short-circuit)
            if !targets.is_empty() {
                let app_bg = app.clone();
                let db_bg = db.clone();
                let ctrl_bg = ctrl.clone();
                let cancel_bg = cancel.clone();

                processed_count = tokio::task::spawn_blocking(move || {
                    let mut album_order: Vec<String> = Vec::new();
                    let mut album_map: std::collections::HashMap<String, Vec<TrackRecord>> =
                        std::collections::HashMap::new();
                    for t in targets {
                        let key = canonical_album_key_for_track(&t);
                        if !album_map.contains_key(&key) {
                            album_order.push(key.clone());
                        }
                        album_map.entry(key).or_default().push(t);
                    }

                    let mut queue_vec = std::collections::VecDeque::with_capacity(album_order.len());
                    for key in album_order {
                        if let Some(tracks) = album_map.remove(&key) {
                            queue_vec.push_back(tracks);
                        }
                    }

                    let album_count = queue_vec.len();
                    let worker_count = std::thread::available_parallelism()
                        .map(|n| (n.get() / 2).clamp(2, 6))
                        .unwrap_or(2)
                        .min(album_count.max(1));

                    let album_queue = std::sync::Mutex::new(queue_vec);
                    let local_done = AtomicUsize::new(0);
                    let last_emit = std::sync::Mutex::new(
                        std::time::Instant::now()
                            .checked_sub(std::time::Duration::from_secs(1))
                            .unwrap_or_else(std::time::Instant::now),
                    );

                    let emit_throttled = |track_title: Option<&str>| {
                        if let Ok(mut guard) = last_emit.try_lock() {
                            let now = std::time::Instant::now();
                            if now.duration_since(*guard) >= std::time::Duration::from_millis(250) {
                                *guard = now;
                                emit_rg_scan_state(&app_bg, &ctrl_bg, track_title);
                            }
                        }
                    };

                    let is_canceled = || -> bool {
                        cancel_bg.load(Ordering::Relaxed)
                            || !ctrl_bg.enabled.load(Ordering::SeqCst)
                            || ctrl_bg.generation.load(Ordering::SeqCst) != my_gen
                    };

                    enum TrackRgResult {
                        AlreadyDone,
                        Scanned(ReplayGainAnalysis),
                        FromTag(roo_library::ReplayGainTags),
                        PermanentSkip,
                        None,
                    }

                    std::thread::scope(|scope| {
                        for _ in 0..worker_count {
                            let album_queue = &album_queue;
                            let local_done = &local_done;
                            let emit_throttled = &emit_throttled;
                            let is_canceled = &is_canceled;
                            let app_bg = &app_bg;
                            let db_bg = &db_bg;
                            let ctrl_bg = &ctrl_bg;
                            let cancel_bg = &cancel_bg;

                            scope.spawn(move || {
                                loop {
                                    if is_canceled() {
                                        break;
                                    }
                                    let tracks = {
                                        let Ok(mut q) = album_queue.lock() else {
                                            break;
                                        };
                                        q.pop_front()
                                    };
                                    let Some(tracks) = tracks else {
                                        break;
                                    };

                                    let is_single_track_album = tracks.len() == 1;
                                    let existing_album_gain = tracks.iter().find_map(|t| t.rg_album_gain);
                                    let existing_album_peak = tracks.iter().find_map(|t| t.rg_album_peak);
                                    let mut album_acc = AlbumLoudnessAccumulator::default();
                                    let mut analyzed_list: Vec<(TrackRecord, TrackRgResult)> =
                                        Vec::with_capacity(tracks.len());

                                    let mut idx = 0usize;
                                    while idx < tracks.len() {
                                        if !wait_while_playback_paused(
                                            ctrl_bg,
                                            is_canceled,
                                            || emit_rg_scan_state(app_bg, ctrl_bg, None),
                                            || emit_rg_scan_state(app_bg, ctrl_bg, None),
                                        ) {
                                            break;
                                        }

                                        let trk = &tracks[idx];

                                        // Skip re-decoding tracks that are already completely analyzed or marked skipped
                                        if trk.rg_track_gain.is_some()
                                            && (trk.rg_album_gain.is_some() || is_single_track_album)
                                        {
                                            let res = if trk.rg_album_gain.is_some() {
                                                TrackRgResult::AlreadyDone
                                            } else {
                                                TrackRgResult::None
                                            };
                                            analyzed_list.push((trk.clone(), res));
                                            idx += 1;
                                            let done = local_done.fetch_add(1, Ordering::SeqCst) + 1;
                                            ctrl_bg.processed.store(done, Ordering::SeqCst);
                                            emit_throttled(None);
                                            continue;
                                        }
                                        if trk.rg_track_gain.is_none()
                                            && (trk.rg_source.as_deref() == Some("skip")
                                                || trk.path.to_ascii_lowercase().ends_with(".dff"))
                                        {
                                            analyzed_list.push((trk.clone(), TrackRgResult::AlreadyDone));
                                            idx += 1;
                                            let done = local_done.fetch_add(1, Ordering::SeqCst) + 1;
                                            ctrl_bg.processed.store(done, Ordering::SeqCst);
                                            emit_throttled(None);
                                            continue;
                                        }

                                        emit_throttled(Some(&trk.title));

                                        // Fast header-only embedded ReplayGain tag short-circuit:
                                        // skip full PCM decoding when complete track+album tags already exist.
                                        if trk.rg_track_gain.is_none() || trk.rg_album_gain.is_none() {
                                            if let Some(tag_rg) = roo_library::read_file_replaygain_tags(Path::new(&trk.path)) {
                                                if tag_rg.track_gain.is_some()
                                                    && (tag_rg.album_gain.is_some() || is_single_track_album)
                                                {
                                                    analyzed_list.push((trk.clone(), TrackRgResult::FromTag(tag_rg)));
                                                    idx += 1;
                                                    let done = local_done.fetch_add(1, Ordering::SeqCst) + 1;
                                                    ctrl_bg.processed.store(done, Ordering::SeqCst);
                                                    emit_throttled(None);
                                                    continue;
                                                }
                                            }
                                        }

                                        match analyze_local_file_replaygain(&trk.path, cancel_bg, ctrl_bg) {
                                            TrackAnalyzeOutcome::Canceled => {
                                                break;
                                            }
                                            TrackAnalyzeOutcome::PausedByPlayback => {
                                                if !wait_while_playback_paused(
                                                    ctrl_bg,
                                                    is_canceled,
                                                    || emit_rg_scan_state(app_bg, ctrl_bg, None),
                                                    || emit_rg_scan_state(app_bg, ctrl_bg, None),
                                                ) {
                                                    break;
                                                }
                                                continue;
                                            }
                                            TrackAnalyzeOutcome::Done(a) => {
                                                album_acc.push_track(&a.block_powers, a.analysis.peak);
                                                analyzed_list.push((trk.clone(), TrackRgResult::Scanned(a.analysis)));
                                                idx += 1;
                                                let done = local_done.fetch_add(1, Ordering::SeqCst) + 1;
                                                ctrl_bg.processed.store(done, Ordering::SeqCst);
                                                emit_throttled(None);
                                            }
                                            TrackAnalyzeOutcome::FailedOrSkipped => {
                                                // Mark unsupported/corrupt files that exist on disk as 'skip' so they don't re-queue forever;
                                                // leave offline/missing NAS paths unmarked so they retry once mounted.
                                                let res = if Path::new(&trk.path).is_file() {
                                                    TrackRgResult::PermanentSkip
                                                } else {
                                                    TrackRgResult::None
                                                };
                                                analyzed_list.push((trk.clone(), res));
                                                idx += 1;
                                                let done = local_done.fetch_add(1, Ordering::SeqCst) + 1;
                                                ctrl_bg.processed.store(done, Ordering::SeqCst);
                                                emit_throttled(None);
                                            }
                                        }
                                    }

                                    if is_canceled() {
                                        break;
                                    }

                                    let album_res = album_acc.finish();
                                    let mut db_updates: Vec<(String, Option<f64>, Option<f64>, Option<f64>, Option<f64>, Option<String>)> =
                                        Vec::with_capacity(analyzed_list.len());
                                    let mut skip_updates: Vec<(String, String)> = Vec::new();
                                    let mut ui_updates: Vec<serde_json::Value> =
                                        Vec::with_capacity(analyzed_list.len());

                                    for (trk, res_kind) in analyzed_list {
                                        let (tg, tp, ag, ap, new_src) = match res_kind {
                                            TrackRgResult::AlreadyDone => continue,
                                            TrackRgResult::PermanentSkip => {
                                                skip_updates.push((trk.id.clone(), "skip".to_string()));
                                                continue;
                                            }
                                            TrackRgResult::FromTag(tag_rg) => {
                                                let tg = trk.rg_track_gain.or(tag_rg.track_gain);
                                                let tp = trk.rg_track_peak.or(tag_rg.track_peak);
                                                let ag = trk
                                                    .rg_album_gain
                                                    .or(tag_rg.album_gain)
                                                    .or_else(|| album_res.map(|a| a.gain_db))
                                                    .or(existing_album_gain)
                                                    .or(tg);
                                                let ap = trk
                                                    .rg_album_peak
                                                    .or(tag_rg.album_peak)
                                                    .or_else(|| album_res.map(|a| a.peak))
                                                    .or(existing_album_peak)
                                                    .or(tp);
                                                let src = trk.rg_source.clone().or_else(|| Some("tag".to_string()));
                                                (tg, tp, ag, ap, src)
                                            }
                                            TrackRgResult::Scanned(r) => {
                                                let tg = trk.rg_track_gain.or(Some(r.gain_db));
                                                let tp = trk.rg_track_peak.or(Some(r.peak));
                                                let ag = trk
                                                    .rg_album_gain
                                                    .or(existing_album_gain)
                                                    .or_else(|| album_res.map(|a| a.gain_db))
                                                    .or(tg);
                                                let ap = trk
                                                    .rg_album_peak
                                                    .or(existing_album_peak)
                                                    .or_else(|| album_res.map(|a| a.peak))
                                                    .or(tp);
                                                let src = if trk.rg_track_gain.is_none() {
                                                    Some("scan".to_string())
                                                } else {
                                                    trk.rg_source.clone()
                                                };
                                                (tg, tp, ag, ap, src)
                                            }
                                            TrackRgResult::None => {
                                                let tg = trk.rg_track_gain;
                                                let tp = trk.rg_track_peak;
                                                let ag = trk
                                                    .rg_album_gain
                                                    .or(existing_album_gain)
                                                    .or_else(|| album_res.map(|a| a.gain_db))
                                                    .or(tg);
                                                let ap = trk
                                                    .rg_album_peak
                                                    .or(existing_album_peak)
                                                    .or_else(|| album_res.map(|a| a.peak))
                                                    .or(tp);
                                                (tg, tp, ag, ap, trk.rg_source.clone())
                                            }
                                        };
                                        let eff_src = trk.rg_source.clone().or_else(|| new_src.clone());

                                        if tg.is_some() || ag.is_some() {
                                            db_updates.push((trk.id.clone(), tg, tp, ag, ap, new_src));
                                            ui_updates.push(serde_json::json!({
                                                "id": trk.id,
                                                "rgTrackGain": tg,
                                                "rgTrackPeak": tp,
                                                "rgAlbumGain": ag,
                                                "rgAlbumPeak": ap,
                                                "rgSource": eff_src,
                                            }));
                                        }
                                    }

                                    if !skip_updates.is_empty() {
                                        let _ = db_bg.update_tracks_rg_source(&skip_updates);
                                    }
                                    if !db_updates.is_empty() {
                                        if db_bg.update_tracks_replaygain(&db_updates).is_ok() {
                                            let _ = app_bg.emit(
                                                "library:replaygainUpdated",
                                                serde_json::json!({ "updates": ui_updates }),
                                            );
                                        }
                                    }
                                }
                            });
                        }
                    });

                    emit_rg_scan_state(&app_bg, &ctrl_bg, None);
                    local_done.load(Ordering::SeqCst)
                })
                .await
                .unwrap_or(0);
            }

            // Phase B (Tier 1): Saved TIDAL albums official ReplayGain metadata lookup (JSON only, no audio download)
            if !tidal_groups.is_empty()
                && !cancel.load(Ordering::Relaxed)
                && ctrl.enabled.load(Ordering::SeqCst)
                && ctrl.generation.load(Ordering::SeqCst) == my_gen
            {
                if let Some(ref tidal_st) = tidal_opt {
                    run_tidal_tier1_replaygain(
                        &app,
                        &db,
                        &ctrl,
                        tidal_st,
                        tidal_groups,
                        my_gen,
                        &cancel,
                        &mut processed_count,
                    )
                    .await;
                }
            }

            let mut lc = ctrl.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
            if ctrl.enabled.load(Ordering::SeqCst) && lc.rescan_pending {
                lc.rescan_pending = false;
                continue;
            }
            lc.running = false;
            lc.rescan_pending = false;
            ctrl.paused_waiting.store(false, Ordering::SeqCst);
            if ctrl.generation.load(Ordering::SeqCst) == my_gen {
                ctrl.scanning.store(false, Ordering::SeqCst);
                emit_rg_scan_state(&app, &ctrl, None);
            }
            lifecycle_guard.disarmed = true;
            break;
        }
    });
}

#[tauri::command]
pub async fn library_replaygain_set_scan_enabled(
    app: AppHandle,
    state: State<'_, LibraryState>,
    enabled: bool,
    start_if_enabled: Option<bool>,
) -> Result<serde_json::Value, String> {
    state.rg_scan.enabled.store(enabled, Ordering::SeqCst);
    if !enabled {
        state.rg_scan.cancel_current();
        emit_rg_scan_state(&app, &state.rg_scan, None);
    } else if start_if_enabled.unwrap_or(true) {
        spawn_replaygain_worker(app.clone(), state.db.clone(), state.rg_scan.clone());
    } else {
        emit_rg_scan_state(&app, &state.rg_scan, None);
    }
    Ok(state.rg_scan.status_json(None))
}

#[tauri::command]
pub async fn library_replaygain_set_playback_paused(
    app: AppHandle,
    state: State<'_, LibraryState>,
    paused: bool,
) -> Result<serde_json::Value, String> {
    let prev = state.rg_scan.set_playback_paused(paused);
    if prev != paused {
        let running = state
            .rg_scan
            .lifecycle
            .lock()
            .map(|lc| lc.running)
            .unwrap_or(false);
        if running {
            emit_rg_scan_state(&app, &state.rg_scan, None);
        }
    }
    Ok(state.rg_scan.status_json(None))
}

#[tauri::command]
pub async fn library_replaygain_start_scan(
    app: AppHandle,
    state: State<'_, LibraryState>,
) -> Result<serde_json::Value, String> {
    if state.rg_scan.enabled.load(Ordering::SeqCst) {
        spawn_replaygain_worker(app, state.db.clone(), state.rg_scan.clone());
    }
    Ok(state.rg_scan.status_json(None))
}

#[tauri::command]
pub async fn library_replaygain_scan_status(
    state: State<'_, LibraryState>,
) -> Result<serde_json::Value, String> {
    Ok(state.rg_scan.status_json(None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_brings_back_edits_of_tracks_that_are_already_here() {
        let db = LibraryDatabase::in_memory().unwrap();
        let track = |id: &str, artist: &str, album: &str| {
            TrackRecord::from_json_value(&serde_json::json!({
                "id": id, "filePath": "D:/Music/1.flac", "title": "Track 1", "artist": artist,
                "albumArtist": artist, "album": album, "genre": "Pop", "year": 1999, "trackNumber": 1
            }))
        };
        db.bulk_upsert_tracks(&[track("here", "File Artist", "File Album")]).unwrap();
        let file_composer: Vec<serde_json::Value> = vec![serde_json::json!({
            "trackId": "here", "albumKey": canonical_album_key_for_track(&track("here", "File Artist", "File Album")),
            "personName": "File Composer", "role": "composer", "source": "local_tag"
        })];
        assert_eq!(parse_credit_inputs(&file_composer, "local_tag").len(), 1);
        db.upsert_credits(&parse_credit_inputs(&file_composer, "local_tag"), &[]).unwrap();

        let old = track("old", "Right Artist", "Right Album");
        let backup = serde_json::json!({
            "manualEditedTrackIds": ["old"],
            "credits": [{ "trackId": "old", "albumKey": canonical_album_key_for_track(&old),
                          "personName": "Right Composer", "role": "composer", "source": "manual" }],
            "metadataKv": {
                "manual_track": { "old": { "title": "Right Title", "trackNumber": 7, "manual": true } },
                "manual_genre": { "old": "{\"genre\":\"Jazz\",\"sub\":\"\",\"manual\":true}" },
                "manual_credits": { "old|composer": {} }
            }
        });
        let edit = BackupEdits::read(&backup).for_track(&old, "here", &Default::default());
        assert_eq!(db.update_album_metadata(&edit).unwrap(), 1);

        let t = db.get_all_tracks().unwrap().remove(0);
        assert_eq!((t.id.as_str(), t.artist.as_str(), t.album.as_str()), ("here", "Right Artist", "Right Album"));
        assert_eq!((t.title.as_str(), t.track_number, t.genre.as_str()), ("Right Title", Some(7), "Jazz"));
        assert!(db.manual_edited_track_ids().contains("here"));
        let composers = db.find_composer_matches("composer").unwrap().0;
        assert_eq!(composers.get("here").map(String::as_str), Some("Right Composer"));

        // A rescan of the file does not undo it
        db.bulk_upsert_tracks(&[track("here", "File Artist", "File Album")]).unwrap();
        assert_eq!(db.get_all_tracks().unwrap()[0].artist, "Right Artist");
    }

    fn write_test_wav(path: &Path, num_frames: usize) {
        let data_bytes = (num_frames * 4) as u32;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&(44100u32 * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..num_frames {
            let s = ((i as f64 * 0.05).sin() * 14000.0) as i16;
            wav.extend_from_slice(&s.to_le_bytes());
            wav.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(path, wav).unwrap();
    }

    #[test]
    fn test_replaygain_control_pause_status_and_wait() {
        let ctrl = ReplayGainScanControl::new(true);
        ctrl.total.store(10, Ordering::SeqCst);
        ctrl.processed.store(3, Ordering::SeqCst);
        ctrl.scanning.store(true, Ordering::SeqCst);
        ctrl.paused_waiting.store(true, Ordering::SeqCst);

        ctrl.set_playback_paused(true);
        let paused_json = ctrl.status_json(Some("Track 4"));
        assert_eq!(paused_json["scanning"], false);
        assert_eq!(paused_json["pausedByPlayback"], true);
        assert!(paused_json["currentTrack"].is_null());

        let ctrl_thread = ctrl.clone();
        let entered = Arc::new(AtomicBool::new(false));
        let entered_c = entered.clone();
        let handle = std::thread::spawn(move || {
            wait_while_playback_paused(
                &ctrl_thread,
                &|| false,
                || {
                    entered_c.store(true, Ordering::SeqCst);
                },
                || {},
            )
        });

        while !entered.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        ctrl.set_playback_paused(false);
        let resumed = handle.join().unwrap();
        assert!(resumed);
        assert!(!ctrl.paused_waiting.load(Ordering::SeqCst));
        assert!(ctrl.scanning.load(Ordering::SeqCst));
    }

    #[test]
    fn test_replaygain_wait_unblocks_on_cancel() {
        let ctrl = ReplayGainScanControl::new(true);
        ctrl.set_playback_paused(true);
        let cancel = Arc::new(AtomicBool::new(false));

        let ctrl_t = ctrl.clone();
        let cancel_t = cancel.clone();
        let handle = std::thread::spawn(move || {
            wait_while_playback_paused(
                &ctrl_t,
                &|| cancel_t.load(Ordering::SeqCst) || !ctrl_t.enabled.load(Ordering::SeqCst),
                || {},
                || {},
            )
        });

        std::thread::sleep(std::time::Duration::from_millis(25));
        cancel.store(true, Ordering::SeqCst);
        ctrl.cancel_current();
        let ok = handle.join().unwrap();
        assert!(!ok);
    }

    #[test]
    fn test_analyze_local_file_aborts_when_playback_paused() {
        let tmp = std::env::temp_dir().join(format!("roo_rg_pause_test_{}.wav", std::process::id()));
        write_test_wav(&tmp, 22050);
        let path_str = tmp.to_string_lossy().to_string();

        let ctrl = ReplayGainScanControl::new(true);
        let cancel = AtomicBool::new(false);

        ctrl.set_playback_paused(true);
        let paused_res = analyze_local_file_replaygain(&path_str, &cancel, &ctrl);
        assert!(matches!(paused_res, TrackAnalyzeOutcome::PausedByPlayback));

        ctrl.set_playback_paused(false);
        let done_res = analyze_local_file_replaygain(&path_str, &cancel, &ctrl);
        assert!(matches!(done_res, TrackAnalyzeOutcome::Done(_)));

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn test_local_credits_backfill_respects_cancel_generation() {
        let db = LibraryDatabase::in_memory().unwrap();
        let trk = TrackRecord::from_json_value(&serde_json::json!({
            "id": "t_cancel_1",
            "filePath": "C:\\nonexistent\\a.flac",
            "title": "Song A",
            "artist": "Artist One",
            "albumArtist": "Artist One",
            "album": "Album Cancel Test"
        }));
        db.bulk_upsert_tracks(&[trk.clone()]).unwrap();

        let gen_counter = AtomicU64::new(2);
        let (canceled_payload, canceled_albums) =
            run_local_credits_backfill_batch(&db, vec![trk.clone()], true, Some(&gen_counter), Some(1))
                .unwrap();
        assert_eq!(canceled_payload["canceled"], true);
        assert_eq!(canceled_albums, 0);
        assert_eq!(db.get_unchecked_local_tracks(10, true).unwrap().len(), 1);

        let (ok_payload, ok_albums) =
            run_local_credits_backfill_batch(&db, vec![trk], true, Some(&gen_counter), Some(2))
                .unwrap();
        assert_eq!(ok_payload["canceled"], false);
        assert_eq!(ok_albums, 1);
        assert_eq!(db.get_unchecked_local_tracks(10, true).unwrap().len(), 0);
    }

    #[test]
    fn test_tidal_rg_plan_filtering_and_id_extraction() {
        let t_legacy = TrackRecord::from_json_value(&serde_json::json!({
            "id": "tidal_445566",
            "filePath": "tidal://track/445566",
            "isTidal": true,
            "tidalAlbumId": "tidal_album_8899",
            "title": "Legacy Tidal",
            "artist": "Artist",
            "album": "Tidal Alb"
        }));
        assert_eq!(extract_tidal_track_id(&t_legacy).as_deref(), Some("445566"));
        assert_eq!(extract_tidal_album_id(&t_legacy).as_deref(), Some("8899"));

        let tmp = std::env::temp_dir().join(format!("roo_rg_plan_test_{}", std::process::id()));
        let tidal = TidalState::new(tmp.clone());
        // Logged out -> empty plan
        let (plan_no_auth, count_no_auth) = build_tidal_rg_plan(vec![t_legacy.clone()], Some(&tidal));
        assert!(plan_no_auth.is_empty());
        assert_eq!(count_no_auth, 0);

        // Logged in -> includes un-checked track
        *tidal.auth_data.write().unwrap() = Some(serde_json::json!({
            "accessToken": "tok_test",
            "countryCode": "TW"
        }));
        let (plan_auth, count_auth) = build_tidal_rg_plan(vec![t_legacy.clone()], Some(&tidal));
        assert_eq!(plan_auth.len(), 1);
        assert_eq!(count_auth, 1);

        // Mark track + album checked -> skipped on subsequent planning passes
        tidal.mark_rg_checked("track:445566");
        tidal.mark_rg_checked("album_rg:tidal_alb:8899");
        let (plan_cached, count_cached) = build_tidal_rg_plan(vec![t_legacy], Some(&tidal));
        assert!(plan_cached.is_empty());
        assert_eq!(count_cached, 0);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_folder_scan_control_lifecycle() {
        let ctrl = FolderScanControl::new();
        assert!(!ctrl.cancel_current());

        let tok1 = ctrl.begin_scan();
        assert!(!tok1.load(Ordering::SeqCst));
        assert!(ctrl.cancel_current());
        assert!(tok1.load(Ordering::SeqCst));

        // Starting a new scan keeps tok1 canceled and issues a fresh uncanceled token
        let tok2 = ctrl.begin_scan();
        assert!(tok1.load(Ordering::SeqCst));
        assert!(!tok2.load(Ordering::SeqCst));

        // Finishing stale tok1 must NOT clear active tok2
        ctrl.finish_scan(&tok1);
        assert!(ctrl.cancel_current());
        assert!(tok2.load(Ordering::SeqCst));

        ctrl.finish_scan(&tok2);
        assert!(!ctrl.cancel_current());
    }

    #[test]
    fn test_encode_tracks_columnar_v2_interning_and_sparse_trimming() {
        let local_sparse = TrackRecord {
            id: "tr_local".into(),
            path: "D:\\Music\\A.flac".into(),
            title: "Track A".into(),
            artist: "Shared Artist".into(),
            album_artist: "Shared Artist".into(),
            album: "Shared Album".into(),
            year: Some(2024),
            genre: "Jazz".into(),
            track_number: Some(1),
            disk_number: Some(1),
            duration: 180.0,
            sample_rate: 44100,
            bits_per_sample: 16,
            format: "FLAC".into(),
            cover_path: Some("C:\\covers\\shared.jpg".into()),
            date_added: 1700000001,
            is_tidal: false,
            tidal_id: None,
            tidal_album_id: None,
            audio_quality: None,
            rg_track_gain: None,
            rg_track_peak: None,
            rg_album_gain: None,
            rg_album_peak: None,
            rg_source: None,
            merge_id: None,
        };
        let mut full_tidal = local_sparse.clone();
        full_tidal.id = "tr_tidal".into();
        full_tidal.title = "Track B".into();
        full_tidal.is_tidal = true;
        full_tidal.tidal_id = Some("777".into());
        full_tidal.audio_quality = Some("HI_RES_LOSSLESS".into());
        full_tidal.rg_track_gain = Some(-5.5);
        full_tidal.rg_source = Some("tag".into());

        let merged = TrackRecord { merge_id: Some("m1".into()), ..local_sparse.clone() };
        let (pool, rows) = encode_tracks_columnar_v2(&[local_sparse, full_tidal, merged]);
        assert_eq!(rows.len(), 3);
        assert_eq!(pool[0], "");

        // Local sparse track trims all 9 trailing empty optional fields -> 16 columns
        let r0 = rows[0].as_array().unwrap();
        assert_eq!(r0.len(), 16);
        assert_eq!(pool[r0[3].as_u64().unwrap() as usize], "Shared Artist");
        // Artist and album_artist share the exact same interned string ID
        assert_eq!(r0[3], r0[4]);
        assert_eq!(pool[r0[5].as_u64().unwrap() as usize], "Shared Album");
        assert_eq!(pool[r0[14].as_u64().unwrap() as usize], "C:\\covers\\shared.jpg");

        // Second track reuses the same interned artist/album/genre/format/cover indices and preserves all 25 fields
        let r1 = rows[1].as_array().unwrap();
        assert_eq!(r1.len(), 25);
        assert_eq!(r0[3], r1[3]);
        assert_eq!(r0[5], r1[5]);
        assert_eq!(r0[14], r1[14]);
        assert_eq!(r1[16], true);
        assert_eq!(r1[17], "777");
        assert_eq!(pool[r1[19].as_u64().unwrap() as usize], "HI_RES_LOSSLESS");
        assert!((r1[20].as_f64().unwrap() - (-5.5)).abs() < 1e-6);
        assert_eq!(pool[r1[24].as_u64().unwrap() as usize], "tag");

        let r2 = rows[2].as_array().unwrap();
        assert_eq!(r2.len(), 26);
        assert_eq!(pool[r2[25].as_u64().unwrap() as usize], "m1");
    }

    #[test]
    fn test_custom_cover_base64_roundtrip_and_filename_safety() {
        assert_eq!(
            sanitize_custom_cover_filename("custom_0123abcd.jpg").as_deref(),
            Some("custom_0123abcd.jpg")
        );
        assert_eq!(
            sanitize_custom_cover_filename("custom_abcd-99.webp").as_deref(),
            Some("custom_abcd-99.webp")
        );
        assert_eq!(sanitize_custom_cover_filename("../custom_1234.jpg"), None);
        assert_eq!(sanitize_custom_cover_filename("sub/custom_1234.jpg"), None);
        assert_eq!(sanitize_custom_cover_filename("sub\\custom_1234.jpg"), None);
        assert_eq!(sanitize_custom_cover_filename("cover.jpg"), None);
        assert_eq!(sanitize_custom_cover_filename("custom_1234.exe"), None);
        assert_eq!(
            extract_custom_cover_filename("C:\\Users\\demo\\covers\\custom_deadbeef.png").as_deref(),
            Some("custom_deadbeef.png")
        );

        let mut payload = vec![0xFFu8, 0xD8, 0xFF, 0xE0];
        payload.extend(0u8..140u8);
        assert_eq!(detect_album_cover_ext(&payload), Some("jpg"));
        let b64 = encode_base64_bytes(&payload);
        let decoded = decode_cover_base64_bytes(&b64).expect("base64 roundtrip");
        assert_eq!(decoded, payload);
        assert_eq!(detect_album_cover_ext(&decoded), Some("jpg"));
    }
}
