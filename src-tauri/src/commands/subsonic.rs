use std::path::PathBuf;
use std::sync::Mutex;

use serde::Serialize;
use tauri::State;

use crate::commands::dlna::resolve_local_ip_for_target;

const STREAM_SERVER_PORT: u16 = 39840;
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TailscaleStatusPayload {
    pub installed: bool,
    pub logged_in: bool,
    pub https_enabled: bool,
    pub serving: bool,
    pub https_url: String,
    pub dns_name: String,
    pub error: Option<String>,
}

pub struct SubsonicState {
    config_path: PathBuf,
    lock: Mutex<()>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubsonicStatusPayload {
    pub enabled: bool,
    pub use_dsp: bool,
    pub url: String,
    pub local_ip: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub track_count: usize,
    pub album_count: usize,
    pub artist_count: usize,
}

impl SubsonicState {
    pub fn new(app_data_dir: PathBuf) -> Self {
        let config_path = app_data_dir.join("subsonic_config.json");
        let loaded = std::fs::read_to_string(&config_path)
            .ok()
            .and_then(|s| serde_json::from_str::<roo_streamer::SubsonicConfig>(&s).ok());

        let mut cfg = loaded.unwrap_or_default();
        let mut changed = false;
        if cfg.username.trim().is_empty() {
            cfg.username = "rooplayer".to_string();
            changed = true;
        }
        if cfg.password.trim().is_empty() {
            cfg.password = roo_streamer::generate_random_password(12);
            changed = true;
        }
        if changed || !config_path.exists() {
            if let Ok(json_str) = serde_json::to_string_pretty(&cfg) {
                let _ = std::fs::write(&config_path, json_str);
            }
        }
        crate::app_log::hide(&cfg.password);
        roo_streamer::set_subsonic_config(cfg);

        Self {
            config_path,
            lock: Mutex::new(()),
        }
    }

    fn save_config(&self, cfg: &roo_streamer::SubsonicConfig) -> Result<(), String> {
        crate::app_log::hide(&cfg.password);
        let json_str = serde_json::to_string_pretty(cfg)
            .map_err(|e| format!("序列化 OpenSubsonic 設定失敗: {}", e))?;
        std::fs::write(&self.config_path, json_str)
            .map_err(|e| format!("寫入 OpenSubsonic 設定檔失敗: {}", e))?;
        roo_streamer::set_subsonic_config(cfg.clone());
        Ok(())
    }

    async fn build_status_async(&self) -> SubsonicStatusPayload {
        let cfg = roo_streamer::get_subsonic_config();
        let stats = tokio::task::spawn_blocking(roo_streamer::get_subsonic_stats)
            .await
            .unwrap_or_default();
        self.build_status_with_stats(&cfg, stats)
    }

    fn build_status_with_stats(
        &self,
        cfg: &roo_streamer::SubsonicConfig,
        stats: roo_streamer::SubsonicCatalogStats,
    ) -> SubsonicStatusPayload {
        let mut local_ip = resolve_local_ip_for_target("8.8.8.8");
        if local_ip.trim().is_empty() {
            local_ip = "127.0.0.1".to_string();
        }
        let url = format!("http://{}:{}", local_ip, STREAM_SERVER_PORT);
        SubsonicStatusPayload {
            enabled: cfg.enabled,
            use_dsp: cfg.use_dsp,
            url,
            local_ip,
            port: STREAM_SERVER_PORT,
            username: cfg.username.clone(),
            password: cfg.password.clone(),
            track_count: stats.track_count,
            album_count: stats.album_count,
            artist_count: stats.artist_count,
        }
    }
}

#[tauri::command]
pub async fn subsonic_get_status(state: State<'_, SubsonicState>) -> Result<SubsonicStatusPayload, String> {
    Ok(state.build_status_async().await)
}

#[tauri::command]
pub async fn subsonic_set_config(
    state: State<'_, SubsonicState>,
    enabled: bool,
    username: Option<String>,
    password: Option<String>,
    use_dsp: Option<bool>,
) -> Result<SubsonicStatusPayload, String> {
    {
        let _g = state.lock.lock().unwrap();
        let mut cfg = roo_streamer::get_subsonic_config();
        cfg.enabled = enabled;
        if let Some(d) = use_dsp {
            cfg.use_dsp = d;
        }
        if let Some(u) = username {
            let trimmed = u.trim().to_string();
            if trimmed.is_empty() {
                return Err("帳號不可為空白".to_string());
            }
            cfg.username = trimmed;
        }
        if let Some(p) = password {
            let trimmed = p.trim().to_string();
            if trimmed.is_empty() {
                return Err("密碼不可為空白".to_string());
            }
            cfg.password = trimmed;
        }
        state.save_config(&cfg)?;
        if enabled {
            roo_streamer::invalidate_subsonic_catalog();
        }
        if !enabled {
            tokio::spawn(async {
                if find_tailscale_bin().is_some() {
                    let _ = run_tailscale_cmd(&["serve", "--https=443", "--set-path=/rest", "off"], 4000).await;
                }
            });
        }
    }
    Ok(state.build_status_async().await)
}

#[tauri::command]
pub async fn subsonic_regenerate_password(
    state: State<'_, SubsonicState>,
) -> Result<SubsonicStatusPayload, String> {
    {
        let _g = state.lock.lock().unwrap();
        let mut cfg = roo_streamer::get_subsonic_config();
        cfg.password = roo_streamer::generate_random_password(12);
        state.save_config(&cfg)?;
    }
    Ok(state.build_status_async().await)
}

#[tauri::command]
pub fn subsonic_update_dsp_profile(profile: roo_streamer::SubsonicDspProfile) {
    roo_streamer::set_subsonic_dsp_profile(profile);
}

fn find_tailscale_bin() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        let mut candidates: Vec<PathBuf> = vec![
            PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe"),
            PathBuf::from(r"C:\Program Files (x86)\Tailscale\tailscale.exe"),
        ];
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            candidates.push(PathBuf::from(local_app).join("Tailscale").join("tailscale.exe"));
        }
        for p in candidates {
            if p.is_file() {
                return Some(p);
            }
        }
        if let Ok(path_env) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_env) {
                let p = dir.join("tailscale.exe");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let candidates = [
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
            "/opt/homebrew/bin/tailscale",
            "/usr/local/bin/tailscale",
        ];
        for p in candidates {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
        if let Ok(path_env) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_env) {
                let p = dir.join("tailscale");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        None
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        if let Ok(path_env) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_env) {
                let p = dir.join("tailscale");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        None
    }
}

fn extract_tailscale_login_url(text: &str) -> Option<String> {
    for tok in text.split_whitespace() {
        let clean = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | ',' | '.'));
        if clean.starts_with("https://login.tailscale.com/") {
            return Some(clean.to_string());
        }
    }
    None
}

async fn run_tailscale_cmd(args: &[&str], timeout_ms: u64) -> Result<(bool, String, String), String> {
    let bin = find_tailscale_bin().ok_or_else(|| "找不到 Tailscale 執行檔".to_string())?;
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("無法執行 Tailscale: {}", e))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut p) = stdout_pipe {
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut p, &mut buf).await;
        }
        buf
    });
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut p) = stderr_pipe {
            let _ = tokio::io::AsyncReadExt::read_to_end(&mut p, &mut buf).await;
        }
        buf
    });

    match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), child.wait()).await {
        Ok(Ok(status)) => {
            let out_bytes = stdout_task.await.unwrap_or_default();
            let err_bytes = stderr_task.await.unwrap_or_default();
            let stdout = String::from_utf8_lossy(&out_bytes).into_owned();
            let stderr = String::from_utf8_lossy(&err_bytes).into_owned();
            Ok((status.success(), stdout, stderr))
        }
        Ok(Err(e)) => {
            let _ = child.kill().await;
            Err(format!("等待 Tailscale 執行失敗: {}", e))
        }
        Err(_) => {
            let _ = child.kill().await;
            let out_bytes = tokio::time::timeout(std::time::Duration::from_millis(200), stdout_task)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default();
            let err_bytes = tokio::time::timeout(std::time::Duration::from_millis(200), stderr_task)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default();
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out_bytes),
                String::from_utf8_lossy(&err_bytes)
            );
            if let Some(url) = extract_tailscale_login_url(&combined) {
                Err(format!("請先至 Tailscale 頁面授權啟用 Serve：{}", url))
            } else {
                Err("Tailscale 指令逾時（請確認已在 Tailscale 後台開啟 HTTPS Certificates 與 Serve 功能）".to_string())
            }
        }
    }
}

pub fn parse_tailscale_status_json(raw: &str) -> (bool, String, bool) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return (false, String::new(), false);
    };
    let backend = val
        .get("BackendState")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let running = backend.eq_ignore_ascii_case("Running");
    let dns_name = val
        .get("Self")
        .and_then(|s| s.get("DNSName"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .trim_end_matches('.')
        .to_string();
    let https_enabled = val
        .get("CertDomains")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .any(|item| item.as_str().map(|s| !s.trim().is_empty()).unwrap_or(false))
        })
        .unwrap_or(false);
    (running, dns_name, https_enabled)
}

pub fn parse_tailscale_serve_active(raw: &str, port: u16) -> bool {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return false;
    };
    let target_ip = format!("127.0.0.1:{}", port);
    let target_lh = format!("localhost:{}", port);
    let Some(web) = val.get("Web").and_then(|v| v.as_object()) else {
        return false;
    };
    for (_host_port, site) in web {
        if let Some(handlers) = site.get("Handlers").and_then(|v| v.as_object()) {
            for (route, handler) in handlers {
                if route.starts_with("/rest") {
                    if let Some(proxy) = handler.get("Proxy").and_then(|v| v.as_str()) {
                        if proxy.contains(&target_ip) || proxy.contains(&target_lh) {
                            return true;
                        }
                    }
                }
            }
        }
    }
    false
}

async fn detect_tailscale_status() -> TailscaleStatusPayload {
    if find_tailscale_bin().is_none() {
        return TailscaleStatusPayload {
            installed: false,
            logged_in: false,
            https_enabled: false,
            serving: false,
            https_url: String::new(),
            dns_name: String::new(),
            error: None,
        };
    }

    let (ok, stdout, stderr) = match run_tailscale_cmd(&["status", "--json"], 4000).await {
        Ok(res) => res,
        Err(e) => {
            return TailscaleStatusPayload {
                installed: true,
                logged_in: false,
                https_enabled: false,
                serving: false,
                https_url: String::new(),
                dns_name: String::new(),
                error: Some(e),
            };
        }
    };

    if !ok {
        let msg = stderr.trim();
        return TailscaleStatusPayload {
            installed: true,
            logged_in: false,
            https_enabled: false,
            serving: false,
            https_url: String::new(),
            dns_name: String::new(),
            error: if msg.is_empty() { None } else { Some(msg.to_string()) },
        };
    }

    let (logged_in, dns_name, https_enabled) = parse_tailscale_status_json(&stdout);
    if !logged_in {
        return TailscaleStatusPayload {
            installed: true,
            logged_in: false,
            https_enabled,
            serving: false,
            https_url: String::new(),
            dns_name,
            error: None,
        };
    }

    let serving = match run_tailscale_cmd(&["serve", "status", "--json"], 4000).await {
        Ok((true, serve_out, _)) => parse_tailscale_serve_active(&serve_out, STREAM_SERVER_PORT),
        _ => false,
    };

    let https_url = if !dns_name.is_empty() {
        format!("https://{}", dns_name)
    } else {
        String::new()
    };

    TailscaleStatusPayload {
        installed: true,
        logged_in: true,
        https_enabled,
        serving,
        https_url,
        dns_name,
        error: None,
    }
}

#[tauri::command]
pub async fn subsonic_tailscale_status() -> TailscaleStatusPayload {
    detect_tailscale_status().await
}

#[tauri::command]
pub async fn subsonic_tailscale_set_enabled(enabled: bool) -> Result<TailscaleStatusPayload, String> {
    if enabled {
        let st = detect_tailscale_status().await;
        if !st.installed {
            return Err("未偵測到 Tailscale，請先安裝並登入 Tailscale".to_string());
        }
        if !st.logged_in {
            return Err("Tailscale 尚未連線登入，請先登入 Tailscale 帳號".to_string());
        }
        if st.dns_name.is_empty() || !st.https_enabled {
            return Err("請先至 Tailscale 後台開啟 MagicDNS 與 HTTPS Certificates（https://login.tailscale.com/admin/dns），完成後再重新開啟此開關".to_string());
        }
        let target = format!("http://127.0.0.1:{}/rest", STREAM_SERVER_PORT);
        let (ok, _out, err) = run_tailscale_cmd(
            &["serve", "--bg", "--https=443", "--set-path=/rest", &target],
            20000,
        )
        .await?;
        if !ok {
            let detail = err.trim();
            if detail.to_ascii_lowercase().contains("https") || detail.to_ascii_lowercase().contains("cert") {
                return Err(format!(
                    "請確認已在 Tailscale 後台開啟 MagicDNS 與 HTTPS Certificates（{}）",
                    detail
                ));
            }
            return Err(if detail.is_empty() {
                "啟用 Tailscale Serve 失敗".to_string()
            } else {
                detail.to_string()
            });
        }
    } else {
        let _ = run_tailscale_cmd(&["serve", "--https=443", "--set-path=/rest", "off"], 5000).await;
    }

    Ok(detect_tailscale_status().await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_tailscale_status_json() {
        let sample = r#"{
            "BackendState": "Running",
            "Self": {
                "DNSName": "my-pc.tail1234.ts.net."
            },
            "CertDomains": ["my-pc.tail1234.ts.net"]
        }"#;
        let (running, dns, https_ok) = parse_tailscale_status_json(sample);
        assert!(running);
        assert_eq!(dns, "my-pc.tail1234.ts.net");
        assert!(https_ok);

        let no_https = r#"{
            "BackendState": "Running",
            "Self": { "DNSName": "my-pc.tail1234.ts.net." },
            "CertDomains": null
        }"#;
        let (running_nh, dns_nh, https_nh) = parse_tailscale_status_json(no_https);
        assert!(running_nh);
        assert_eq!(dns_nh, "my-pc.tail1234.ts.net");
        assert!(!https_nh);

        let stopped = r#"{"BackendState": "NeedsLogin", "Self": {"DNSName": ""}, "CertDomains": null}"#;
        let (running2, dns2, https2) = parse_tailscale_status_json(stopped);
        assert!(!running2);
        assert!(dns2.is_empty());
        assert!(!https2);
    }

    #[test]
    fn test_parse_tailscale_serve_active() {
        let serve_json = r#"{
            "TCP": { "443": { "HTTPS": true } },
            "Web": {
                "my-pc.tail1234.ts.net:443": {
                    "Handlers": {
                        "/rest": { "Proxy": "http://127.0.0.1:39840/rest" }
                    }
                }
            }
        }"#;
        assert!(parse_tailscale_serve_active(serve_json, 39840));
        assert!(!parse_tailscale_serve_active(serve_json, 39999));
        assert!(!parse_tailscale_serve_active("{}", 39840));
    }
}
