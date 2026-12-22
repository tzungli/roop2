use roo_output::{
    AudioCaptureController, AudioCaptureDspConfig, AudioCaptureStatus, SystemOutputMuteGuard,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, State};

use crate::commands::media_cache::MediaCache;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Windows Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`:
/// guarantees the OS kernel terminates every spawned `soloist.exe` (daemon + trace + descendants)
/// the instant `rooplayer.exe` exits for ANY reason (normal close, tray exit, crash, or Task Manager).
#[cfg(target_os = "windows")]
mod soloist_job {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::OnceLock;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    struct JobHandle(usize);

    static SOLOIST_JOB: OnceLock<Option<JobHandle>> = OnceLock::new();

    fn get_job_handle() -> Option<*mut c_void> {
        SOLOIST_JOB
            .get_or_init(|| unsafe {
                let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
                if job.is_null() {
                    return None;
                }
                let mut info: JobObjectExtendedLimitInformation = std::mem::zeroed();
                info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    job,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    &info as *const _ as *const c_void,
                    std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
                );
                if ok == 0 {
                    CloseHandle(job);
                    return None;
                }
                Some(JobHandle(job as usize))
            })
            .as_ref()
            .map(|h| h.0 as *mut c_void)
    }

    pub fn assign_child(child: &Child) {
        if let Some(job) = get_job_handle() {
            unsafe {
                let _ = AssignProcessToJobObject(job, child.as_raw_handle() as *mut c_void);
            }
        }
    }

    /// Force-terminate a PID and any descendant processes as belt-and-suspenders cleanup.
    pub fn kill_process_tree(pid: u32) {
        if pid == 0 {
            return;
        }
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(super::CREATE_NO_WINDOW)
            .status();
    }
}

/// False only when `soloist.exe --help` answers without listing `--cache-size`: an unknown option
/// would stop it from starting at all.
#[cfg(target_os = "windows")]
fn soloist_supports_cache_size(exe: &Path) -> bool {
    let Ok(mut child) = Command::new(exe)
        .arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return true;
    };
    soloist_job::assign_child(&child);
    for _ in 0..40 {
        match child.try_wait() {
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
            _ => {
                let Ok(out) = child.wait_with_output() else { return true };
                let help = [out.stdout, out.stderr].concat();
                let help = String::from_utf8_lossy(&help);
                return help.trim().is_empty() || help.contains("cache-size");
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    true
}

const KV_NAMESPACE: &str = "app";
const KV_KEY: &str = "spotify_connect_config";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SpotifyConnectConfig {
    #[serde(default)]
    pub soloist_path: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotifyConnectStatus {
    pub running: bool,
    pub streaming: bool,
    pub pid: Option<u32>,
    pub device_name: String,
    pub capture_status: Option<AudioCaptureStatus>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SpotifyNowPlaying {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover_url: String,
    pub uri: String,
    pub is_playing: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
}

struct RunningSoloist {
    child: Child,
    pid: u32,
    soloist_path: PathBuf,
    data_dir: PathBuf,
    device_name: String,
    capture_device_id: String,
    recent_stderr: Arc<Mutex<Vec<String>>>,
    streaming: bool,
    mute_guard: Option<SystemOutputMuteGuard>,
    trace_stop: Arc<AtomicBool>,
    trace_child: Arc<Mutex<Option<Child>>>,
}

#[derive(Clone, Default)]
pub struct SpotifyConnectController {
    inner: Arc<Mutex<Option<RunningSoloist>>>,
    last_error: Arc<Mutex<Option<String>>>,
    oembed_cover_cache: Arc<Mutex<HashMap<String, String>>>,
}

impl SpotifyConnectController {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(None)),
            last_error: Arc::new(Mutex::new(None)),
            oembed_cover_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn soloist_data_dir() -> PathBuf {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("rooPlayer")
            .join("soloist_data")
    }

    /// True while a soloist.exe started by this controller is alive (and owns the cache folder).
    pub fn is_running(&self) -> bool {
        self.inner
            .lock()
            .map(|mut g| g.as_mut().map(|r| matches!(r.child.try_wait(), Ok(None))).unwrap_or(false))
            .unwrap_or(false)
    }

    fn set_last_error(&self, err: Option<String>) {
        if let Ok(mut g) = self.last_error.lock() {
            *g = err;
        }
    }

    fn get_last_error(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|g| g.clone())
    }

    pub fn stop(&self, capture_ctrl: Option<&AudioCaptureController>) -> SpotifyConnectStatus {
        let running = self.inner.lock().ok().and_then(|mut g| g.take());
        if let Some(mut r) = running {
            r.trace_stop.store(true, Ordering::SeqCst);
            if let Some(mut tc) = r.trace_child.lock().ok().and_then(|mut g| g.take()) {
                let _ = tc.kill();
                let _ = tc.wait();
            }
            let expected_cap_id = r.capture_device_id.clone();
            let pid = r.pid;
            let _ = r.child.kill();
            let _ = r.child.wait();
            #[cfg(target_os = "windows")]
            soloist_job::kill_process_tree(pid);
            if let Some(mut guard) = r.mute_guard.take() {
                guard.restore();
            }
            if let Some(cap) = capture_ctrl {
                let st = cap.status();
                if st.running && st.device_id == expected_cap_id {
                    let _ = cap.stop();
                }
            }
        }
        SpotifyConnectStatus {
            running: false,
            streaming: false,
            pid: None,
            device_name: "rooPlayer".to_string(),
            capture_status: capture_ctrl.map(|c| c.status()),
            last_error: self.get_last_error(),
        }
    }

    pub fn stop_process_only(&self) {
        let running = self.inner.lock().ok().and_then(|mut g| g.take());
        if let Some(mut r) = running {
            r.trace_stop.store(true, Ordering::SeqCst);
            if let Some(mut tc) = r.trace_child.lock().ok().and_then(|mut g| g.take()) {
                let tc_pid = tc.id();
                let _ = tc.kill();
                let _ = tc.wait();
                #[cfg(target_os = "windows")]
                soloist_job::kill_process_tree(tc_pid);
            }
            let pid = r.pid;
            let _ = r.child.kill();
            let _ = r.child.wait();
            #[cfg(target_os = "windows")]
            soloist_job::kill_process_tree(pid);
            if let Some(mut guard) = r.mute_guard.take() {
                guard.restore();
            }
        }
    }

    pub fn status(&self, capture_ctrl: &AudioCaptureController) -> SpotifyConnectStatus {
        let mut exited_err: Option<String> = None;
        let mut should_stop_cap_id: Option<String> = None;

        let snapshot = {
            if let Ok(mut guard) = self.inner.lock() {
                if let Some(r) = guard.as_mut() {
                    match r.child.try_wait() {
                        Ok(Some(exit_status)) => {
                            let tail = r
                                .recent_stderr
                                .lock()
                                .ok()
                                .map(|lines| lines.join(" | "))
                                .unwrap_or_default();
                            exited_err = Some(if tail.is_empty() {
                                format!("soloist.exe 已結束（{}）", exit_status)
                            } else {
                                format!("soloist.exe 已結束（{}）：{}", exit_status, tail)
                            });
                            r.trace_stop.store(true, Ordering::SeqCst);
                            if let Some(mut tc) = r.trace_child.lock().ok().and_then(|mut g| g.take()) {
                                let _ = tc.kill();
                                let _ = tc.wait();
                            }
                            if let Some(mut mg) = r.mute_guard.take() {
                                mg.restore();
                            }
                            should_stop_cap_id = Some(r.capture_device_id.clone());
                            *guard = None;
                            None
                        }
                        Ok(None) => Some((r.pid, r.device_name.clone(), r.streaming)),
                        Err(e) => {
                            exited_err = Some(format!("檢查 soloist.exe 狀態失敗：{}", e));
                            r.trace_stop.store(true, Ordering::SeqCst);
                            if let Some(mut tc) = r.trace_child.lock().ok().and_then(|mut g| g.take()) {
                                let _ = tc.kill();
                                let _ = tc.wait();
                            }
                            if let Some(mut mg) = r.mute_guard.take() {
                                mg.restore();
                            }
                            should_stop_cap_id = Some(r.capture_device_id.clone());
                            *guard = None;
                            None
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(err) = exited_err {
            self.set_last_error(Some(err));
        }
        if let Some(cap_id) = should_stop_cap_id {
            let st = capture_ctrl.status();
            if st.running && st.device_id == cap_id {
                let _ = capture_ctrl.stop();
            }
        }

        if let Some((pid, device_name, streaming)) = snapshot {
            let cap_status = if streaming {
                Some(capture_ctrl.status())
            } else {
                None
            };
            SpotifyConnectStatus {
                running: true,
                streaming,
                pid: Some(pid),
                device_name,
                capture_status: cap_status,
                last_error: self.get_last_error(),
            }
        } else {
            SpotifyConnectStatus {
                running: false,
                streaming: false,
                pid: None,
                device_name: "rooPlayer".to_string(),
                capture_status: None,
                last_error: self.get_last_error(),
            }
        }
    }

    pub fn start(
        &self,
        capture_ctrl: &AudioCaptureController,
        media_cache: &MediaCache,
        soloist_path: String,
        api_key: String,
        device_name: Option<String>,
        dsp_config: Option<AudioCaptureDspConfig>,
        app_handle: Option<tauri::AppHandle>,
    ) -> Result<SpotifyConnectStatus, String> {
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (capture_ctrl, media_cache, soloist_path, api_key, device_name, dsp_config, app_handle);
            return Err("Spotify Connect (Soloist + Process Loopback) 目前僅支援 Windows".to_string());
        }

        #[cfg(target_os = "windows")]
        {
            let exe_str = soloist_path.trim().trim_matches('"');
            if exe_str.is_empty() {
                return Err("請先設定 soloist.exe 的檔案位置".to_string());
            }
            let exe_path = PathBuf::from(exe_str);
            if !exe_path.is_file() {
                return Err(format!("找不到 soloist.exe：{}", exe_path.display()));
            }

            let key = api_key.trim();
            if key.is_empty() {
                return Err("請先輸入 Soloist API Key".to_string());
            }

            let dev_name = device_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("rooPlayer")
                .to_string();

            // Stop any existing soloist instance cleanly before starting a new one
            self.stop(Some(capture_ctrl));
            self.set_last_error(None);

            let data_dir = Self::soloist_data_dir();
            let (cache_dir, cache_limit_mb) = media_cache.prepare_spotify();
            std::fs::create_dir_all(&data_dir)
                .map_err(|e| format!("建立 Soloist 資料目錄失敗：{}", e))?;
            std::fs::create_dir_all(&cache_dir)
                .map_err(|e| format!("建立 Soloist 快取目錄失敗：{}", e))?;

            let mut cmd = Command::new(&exe_path);
            cmd.arg("-n")
                .arg(&dev_name)
                .arg("-k")
                .arg(key)
                .arg("-D")
                .arg(&data_dir)
                .arg("-C")
                .arg(&cache_dir)
                .arg("-w")
                .arg("127.0.0.1:0")
                .arg("-i")
                .arg("100")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW);

            if cache_limit_mb > 0 && soloist_supports_cache_size(&exe_path) {
                cmd.arg("-z").arg(cache_limit_mb.to_string());
            }

            if let Some(parent) = exe_path.parent() {
                if parent.is_dir() {
                    cmd.current_dir(parent);
                }
            }

            let mut child = cmd
                .spawn()
                .map_err(|e| format!("啟動 soloist.exe 失敗：{}", e))?;
            soloist_job::assign_child(&child);
            let pid = child.id();

            let recent_stderr: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            if let Some(stderr) = child.stderr.take() {
                let buf_ref = recent_stderr.clone();
                std::thread::spawn(move || {
                    let reader = BufReader::new(stderr);
                    for line in reader.lines().flatten() {
                        let trimmed = line.trim().to_string();
                        if trimmed.is_empty() {
                            continue;
                        }
                        tracing::debug!("[soloist stderr] {}", trimmed);
                        if let Ok(mut g) = buf_ref.lock() {
                            g.push(trimmed);
                            if g.len() > 8 {
                                let drop_n = g.len() - 8;
                                g.drain(0..drop_n);
                            }
                        }
                    }
                });
            }
            if let Some(stdout) = child.stdout.take() {
                std::thread::spawn(move || {
                    let reader = BufReader::new(stdout);
                    for line in reader.lines().flatten() {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            tracing::debug!("[soloist stdout] {}", trimmed);
                        }
                    }
                });
            }

            // Brief startup probe: ensure soloist.exe did not exit immediately (e.g. invalid API key)
            for _ in 0..8 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                if let Ok(Some(exit_status)) = child.try_wait() {
                    let tail = recent_stderr
                        .lock()
                        .ok()
                        .map(|v| v.join(" | "))
                        .unwrap_or_default();
                    let msg = if tail.is_empty() {
                        format!("soloist.exe 啟動後立即結束（{}）", exit_status)
                    } else {
                        format!("soloist.exe 啟動失敗（{}）：{}", exit_status, tail)
                    };
                    self.set_last_error(Some(msg.clone()));
                    return Err(msg);
                }
            }

            let _ = dsp_config;
            let cap_device_id = format!("process:{}", pid);
            let trace_stop = Arc::new(AtomicBool::new(false));
            let trace_child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));

            if let Some(app) = app_handle {
                let watcher_exe = exe_path.clone();
                let watcher_data_dir = data_dir.clone();
                let watcher_stop = trace_stop.clone();
                let watcher_child = trace_child.clone();
                std::thread::Builder::new()
                    .name("soloist-trace-watcher".to_string())
                    .spawn(move || {
                        run_soloist_trace_watcher(
                            watcher_exe,
                            watcher_data_dir,
                            watcher_stop,
                            watcher_child,
                            app,
                        );
                    })
                    .ok();
            }

            if let Ok(mut guard) = self.inner.lock() {
                *guard = Some(RunningSoloist {
                    child,
                    pid,
                    soloist_path: exe_path,
                    data_dir,
                    device_name: dev_name.clone(),
                    capture_device_id: cap_device_id,
                    recent_stderr,
                    streaming: false,
                    mute_guard: None,
                    trace_stop,
                    trace_child,
                });
            }

            tracing::info!(
                "[SpotifyConnect] started soloist PID {} as '{}' in standby listening mode",
                pid,
                dev_name
            );

            Ok(SpotifyConnectStatus {
                running: true,
                streaming: false,
                pid: Some(pid),
                device_name: dev_name,
                capture_status: None,
                last_error: None,
            })
        }
    }

    pub fn begin_stream(
        &self,
        capture_ctrl: &AudioCaptureController,
        dsp_config: Option<AudioCaptureDspConfig>,
    ) -> Result<SpotifyConnectStatus, String> {
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (capture_ctrl, dsp_config);
            return Err("Spotify Connect (Soloist + Process Loopback) 目前僅支援 Windows".to_string());
        }

        #[cfg(target_os = "windows")]
        {
            let (pid, dev_name, cap_device_id, already_muted) = {
                let mut guard = self.inner.lock().map_err(|_| "內部鎖定錯誤".to_string())?;
                let Some(r) = guard.as_mut() else {
                    return Err("Spotify Connect 尚未啟動監聽".to_string());
                };
                if let Ok(Some(exit_status)) = r.child.try_wait() {
                    if let Some(mut mg) = r.mute_guard.take() {
                        mg.restore();
                    }
                    *guard = None;
                    return Err(format!("soloist.exe 已結束（{}）", exit_status));
                }
                (
                    r.pid,
                    r.device_name.clone(),
                    r.capture_device_id.clone(),
                    r.mute_guard.is_some(),
                )
            };

            let cap_status = capture_ctrl
                .start(cap_device_id.clone(), true, dsp_config)
                .map_err(|e| format!("啟動 Windows Process Loopback 擷取失敗：{}", e))?;

            let new_mute_guard = if already_muted {
                None
            } else {
                match SystemOutputMuteGuard::mute_default() {
                    Ok(g) => Some(g),
                    Err(e) => {
                        tracing::warn!("[SpotifyConnect] Failed to mute System Output: {}", e);
                        None
                    }
                }
            };

            let mut attached = false;
            if let Ok(mut guard) = self.inner.lock() {
                if let Some(r) = guard.as_mut() {
                    if r.pid == pid {
                        r.streaming = true;
                        if r.mute_guard.is_none() {
                            r.mute_guard = new_mute_guard;
                        } else if let Some(mut extra) = new_mute_guard {
                            extra.restore();
                        }
                        attached = true;
                    }
                }
            }

            if !attached {
                let st = capture_ctrl.status();
                if st.running && st.device_id == cap_device_id {
                    let _ = capture_ctrl.stop();
                }
                return Err("soloist.exe 已重新啟動或關閉".to_string());
            }

            tracing::info!(
                "[SpotifyConnect] began Process Loopback streaming for soloist PID {}",
                pid
            );

            Ok(SpotifyConnectStatus {
                running: true,
                streaming: true,
                pid: Some(pid),
                device_name: dev_name,
                capture_status: Some(cap_status),
                last_error: None,
            })
        }
    }

    pub fn end_stream(
        &self,
        capture_ctrl: &AudioCaptureController,
        deactivate: bool,
    ) -> SpotifyConnectStatus {
        if deactivate {
            let _ = self.run_ctl(&["deactivate"]);
        }

        let mut expected_cap_id: Option<String> = None;
        let mut snapshot: Option<(u32, String)> = None;

        if let Ok(mut guard) = self.inner.lock() {
            if let Some(r) = guard.as_mut() {
                r.streaming = false;
                if let Some(mut mg) = r.mute_guard.take() {
                    mg.restore();
                }
                expected_cap_id = Some(r.capture_device_id.clone());
                if matches!(r.child.try_wait(), Ok(None)) {
                    snapshot = Some((r.pid, r.device_name.clone()));
                } else {
                    *guard = None;
                }
            }
        }

        if let Some(cap_id) = expected_cap_id {
            let st = capture_ctrl.status();
            if st.running && st.device_id == cap_id {
                let _ = capture_ctrl.stop();
            }
        }

        if let Some((pid, device_name)) = snapshot {
            tracing::info!(
                "[SpotifyConnect] ended streaming; soloist PID {} remains in standby listening",
                pid
            );
            SpotifyConnectStatus {
                running: true,
                streaming: false,
                pid: Some(pid),
                device_name,
                capture_status: None,
                last_error: self.get_last_error(),
            }
        } else {
            SpotifyConnectStatus {
                running: false,
                streaming: false,
                pid: None,
                device_name: "rooPlayer".to_string(),
                capture_status: None,
                last_error: self.get_last_error(),
            }
        }
    }

    pub fn run_ctl(&self, args: &[&str]) -> Result<String, String> {
        let (exe_path, data_dir) = {
            let guard = self.inner.lock().map_err(|_| "內部鎖定錯誤".to_string())?;
            let Some(r) = guard.as_ref() else {
                return Err("Spotify Connect 尚未啟動".to_string());
            };
            (r.soloist_path.clone(), r.data_dir.clone())
        };

        let mut cmd = Command::new(&exe_path);
        cmd.arg("ctl")
            .arg("-D")
            .arg(&data_dir)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(target_os = "windows")]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let output = cmd
            .output()
            .map_err(|e| format!("執行 soloist ctl 失敗：{}", e))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(if stderr.is_empty() {
                format!("soloist ctl 失敗（{}）", output.status)
            } else {
                stderr
            })
        }
    }
}

impl Drop for SpotifyConnectController {
    fn drop(&mut self) {
        // Only terminate soloist.exe when the LAST clone of SpotifyConnectController is dropped
        // (app shutdown). Per-command `ctrl.inner().clone()` handles dropped at the end of
        // `spawn_blocking` must NOT kill the running soloist daemon!
        if Arc::strong_count(&self.inner) == 1 {
            self.stop_process_only();
        }
    }
}

fn save_config_to_db(
    db: &roo_library::LibraryDatabase,
    cfg: &SpotifyConnectConfig,
) -> Result<(), String> {
    let raw = serde_json::to_string(cfg).map_err(|e| e.to_string())?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    db.kv_cache_set(KV_NAMESPACE, KV_KEY, &raw, now_ms)
        .map_err(|e| e.to_string())
}

fn load_config_from_db(db: &roo_library::LibraryDatabase) -> SpotifyConnectConfig {
    db.kv_cache_get(KV_NAMESPACE, KV_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<SpotifyConnectConfig>(&raw).ok())
        .unwrap_or_default()
}

fn normalize_config(soloist_path: String, api_key: String, enabled: bool) -> SpotifyConnectConfig {
    SpotifyConnectConfig {
        soloist_path: soloist_path.trim().trim_matches('"').to_string(),
        api_key: api_key.trim().to_string(),
        enabled,
    }
}

#[tauri::command]
pub async fn spotify_connect_get_config(
    lib_state: State<'_, crate::commands::library::LibraryState>,
) -> Result<SpotifyConnectConfig, String> {
    let db = lib_state.db.clone();
    tokio::task::spawn_blocking(move || load_config_from_db(&db))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn spotify_connect_set_config(
    lib_state: State<'_, crate::commands::library::LibraryState>,
    soloist_path: String,
    api_key: String,
    enabled: Option<bool>,
) -> Result<SpotifyConnectConfig, String> {
    let db = lib_state.db.clone();
    tokio::task::spawn_blocking(move || {
        let prev = load_config_from_db(&db);
        let cfg = normalize_config(soloist_path, api_key, enabled.unwrap_or(prev.enabled));
        save_config_to_db(&db, &cfg)?;
        Ok(cfg)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn spotify_connect_pick_binary(
    current_path: Option<String>,
) -> Result<Option<String>, String> {
    let mut dialog = rfd::AsyncFileDialog::new()
        .set_title("選擇 soloist.exe")
        .add_filter("Soloist 執行檔", &["exe"]);

    if let Some(p) = current_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let path = Path::new(p);
        if let Some(dir) = if path.is_dir() { Some(path) } else { path.parent() } {
            if dir.is_dir() {
                dialog = dialog.set_directory(dir);
            }
        }
    }

    let file = dialog.pick_file().await;
    Ok(file.map(|f| f.path().to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn spotify_connect_start(
    app: tauri::AppHandle,
    ctrl: State<'_, SpotifyConnectController>,
    capture_ctrl: State<'_, AudioCaptureController>,
    lib_state: State<'_, crate::commands::library::LibraryState>,
    media_cache: State<'_, Arc<MediaCache>>,
    soloist_path: String,
    api_key: String,
    device_name: Option<String>,
    dsp_config: Option<AudioCaptureDspConfig>,
) -> Result<SpotifyConnectStatus, String> {
    let cfg = normalize_config(soloist_path, api_key, true);
    let db = lib_state.db.clone();
    let cfg_save = cfg.clone();
    let _ = tokio::task::spawn_blocking(move || save_config_to_db(&db, &cfg_save)).await;

    let ctrl = ctrl.inner().clone();
    let cap = capture_ctrl.inner().clone();
    let media_cache = media_cache.inner().clone();
    let res = tokio::task::spawn_blocking(move || {
        ctrl.start(
            &cap,
            &media_cache,
            cfg.soloist_path,
            cfg.api_key,
            device_name,
            dsp_config,
            Some(app),
        )
    })
    .await
    .map_err(|e| e.to_string())?;
    res
}

#[tauri::command]
pub async fn spotify_connect_stop(
    ctrl: State<'_, SpotifyConnectController>,
    capture_ctrl: State<'_, AudioCaptureController>,
    lib_state: State<'_, crate::commands::library::LibraryState>,
    persist_disabled: Option<bool>,
) -> Result<SpotifyConnectStatus, String> {
    if persist_disabled.unwrap_or(true) {
        let db = lib_state.db.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let mut cfg = load_config_from_db(&db);
            if cfg.enabled {
                cfg.enabled = false;
                let _ = save_config_to_db(&db, &cfg);
            }
        })
        .await;
    }
    let ctrl = ctrl.inner().clone();
    let cap = capture_ctrl.inner().clone();
    tokio::task::spawn_blocking(move || ctrl.stop(Some(&cap)))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn spotify_connect_begin_stream(
    ctrl: State<'_, SpotifyConnectController>,
    capture_ctrl: State<'_, AudioCaptureController>,
    dsp_config: Option<AudioCaptureDspConfig>,
) -> Result<SpotifyConnectStatus, String> {
    let ctrl = ctrl.inner().clone();
    let cap = capture_ctrl.inner().clone();
    tokio::task::spawn_blocking(move || ctrl.begin_stream(&cap, dsp_config))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn spotify_connect_end_stream(
    ctrl: State<'_, SpotifyConnectController>,
    capture_ctrl: State<'_, AudioCaptureController>,
    deactivate: Option<bool>,
) -> Result<SpotifyConnectStatus, String> {
    let ctrl = ctrl.inner().clone();
    let cap = capture_ctrl.inner().clone();
    let do_deactivate = deactivate.unwrap_or(true);
    tokio::task::spawn_blocking(move || ctrl.end_stream(&cap, do_deactivate))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn spotify_connect_status(
    ctrl: State<'_, SpotifyConnectController>,
    capture_ctrl: State<'_, AudioCaptureController>,
) -> Result<SpotifyConnectStatus, String> {
    let ctrl = ctrl.inner().clone();
    let cap = capture_ctrl.inner().clone();
    tokio::task::spawn_blocking(move || ctrl.status(&cap))
        .await
        .map_err(|e| e.to_string())
}

fn normalize_spotify_image_url(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    if s.starts_with("http://") || s.starts_with("https://") {
        return s.to_string();
    }
    if let Some(id) = s.strip_prefix("spotify:image:") {
        let id = id.trim();
        if !id.is_empty() {
            return format!("https://i.scdn.co/image/{}", id);
        }
    }
    String::new()
}

fn first_non_empty_str<'a>(objs: &[&'a serde_json::Value], keys: &[&str]) -> String {
    for obj in objs {
        for key in keys {
            if let Some(v) = obj.get(*key).and_then(|v| v.as_str()) {
                let t = v.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
    }
    String::new()
}

fn extract_artists(objs: &[&serde_json::Value]) -> String {
    for obj in objs {
        for key in &["artist_name", "artistName", "artist", "album_artist_name"] {
            if let Some(s) = obj.get(*key).and_then(|v| v.as_str()) {
                let t = s.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
        if let Some(arr) = obj.get("artists").and_then(|v| v.as_array()) {
            let names: Vec<String> = arr
                .iter()
                .filter_map(|item| {
                    item.as_str()
                        .or_else(|| item.get("name").and_then(|n| n.as_str()))
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                })
                .collect();
            if !names.is_empty() {
                return names.join(", ");
            }
        }
    }
    String::new()
}

fn extract_album(objs: &[&serde_json::Value]) -> String {
    for obj in objs {
        for key in &["album_title", "albumTitle", "album_name", "albumName"] {
            if let Some(s) = obj.get(*key).and_then(|v| v.as_str()) {
                let t = s.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
        if let Some(al) = obj.get("album") {
            if let Some(s) = al.as_str() {
                let t = s.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            } else if let Some(s) = al
                .get("name")
                .or_else(|| al.get("title"))
                .and_then(|v| v.as_str())
            {
                let t = s.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
    }
    String::new()
}

fn extract_cover_url(objs: &[&serde_json::Value]) -> String {
    let direct_keys = [
        "cover_url",
        "coverUrl",
        "image_xlarge_url",
        "image_large_url",
        "image_url",
        "imageUrl",
        "artwork_url",
        "artworkUrl",
        "thumbnail_image_url",
        "thumbnail_url",
        "image_small_url",
        "cover",
        "artwork",
        "image",
    ];
    for obj in objs {
        for key in &direct_keys {
            if let Some(s) = obj.get(*key).and_then(|v| v.as_str()) {
                let norm = normalize_spotify_image_url(s);
                if !norm.is_empty() {
                    return norm;
                }
            }
        }
        // Check images array on obj or obj.album
        for container in [Some(*obj), obj.get("album")] {
            if let Some(arr) = container.and_then(|c| c.get("images")).and_then(|v| v.as_array()) {
                for img in arr {
                    let cand = img
                        .as_str()
                        .or_else(|| img.get("url").and_then(|u| u.as_str()));
                    if let Some(s) = cand {
                        let norm = normalize_spotify_image_url(s);
                        if !norm.is_empty() {
                            return norm;
                        }
                    }
                }
            }
        }
    }
    String::new()
}

fn extract_is_playing(objs: &[&serde_json::Value]) -> bool {
    for obj in objs {
        if let Some(b) = obj
            .get("is_playing")
            .or_else(|| obj.get("isPlaying"))
            .or_else(|| obj.get("playing"))
            .and_then(|v| v.as_bool())
        {
            return b;
        }
        if let Some(paused) = obj
            .get("is_paused")
            .or_else(|| obj.get("isPaused"))
            .or_else(|| obj.get("paused"))
            .and_then(|v| v.as_bool())
        {
            return !paused;
        }
        if let Some(st) = obj
            .get("status")
            .or_else(|| obj.get("state"))
            .and_then(|v| v.as_str())
        {
            let low = st.trim().to_ascii_lowercase();
            if low == "playing" {
                return true;
            }
            if low == "paused" || low == "stopped" || low == "idle" {
                return false;
            }
        }
    }
    true
}

fn extract_u64_ms(objs: &[&serde_json::Value], ms_keys: &[&str], sec_keys: &[&str]) -> u64 {
    for obj in objs {
        for key in ms_keys {
            if let Some(v) = obj.get(*key) {
                if let Some(n) = v.as_u64() {
                    return n;
                }
                if let Some(f) = v.as_f64() {
                    if f.is_finite() && f >= 0.0 {
                        return f.round() as u64;
                    }
                }
            }
        }
        for key in sec_keys {
            if let Some(v) = obj.get(*key) {
                if let Some(f) = v.as_f64() {
                    if f.is_finite() && f >= 0.0 {
                        // Heuristic: if value looks like seconds (< 10000), convert to ms; else already ms
                        return if f < 10_000.0 {
                            (f * 1000.0).round() as u64
                        } else {
                            f.round() as u64
                        };
                    }
                }
            }
        }
    }
    0
}

fn extract_soloist_v2_cover(dec: &serde_json::Value) -> String {
    let Some(covers) = dec
        .get("visual_identity")
        .and_then(|v| v.get("cover"))
        .and_then(|v| v.as_array())
    else {
        return String::new();
    };
    for preferred in &["xlarge", "large", "default", "small"] {
        for c in covers {
            let sz = c.get("size").and_then(|s| s.as_str()).unwrap_or("");
            if sz.eq_ignore_ascii_case(preferred) {
                if let Some(url) = c.get("url").and_then(|u| u.as_str()) {
                    let norm = normalize_spotify_image_url(url);
                    if !norm.is_empty() {
                        return norm;
                    }
                }
            }
        }
    }
    for c in covers {
        if let Some(url) = c.get("url").and_then(|u| u.as_str()) {
            let norm = normalize_spotify_image_url(url);
            if !norm.is_empty() {
                return norm;
            }
        }
    }
    String::new()
}

fn parse_soloist_now_playing(val: &serde_json::Value) -> Option<SpotifyNowPlaying> {
    if val.get("is_active").and_then(|v| v.as_bool()) == Some(false) {
        return None;
    }

    let mut objs: Vec<&serde_json::Value> = Vec::new();
    for key in &["track", "item", "current", "playback", "metadata", "state", "position"] {
        if let Some(sub) = val.get(*key).filter(|v| v.is_object()) {
            objs.push(sub);
            if let Some(nested) = sub.get("metadata").filter(|v| v.is_object()) {
                objs.push(nested);
            }
        }
    }
    objs.push(val);

    // Soloist 2.0 nested decorations schema (`item.decorations.*`)
    let dec = val
        .get("item")
        .and_then(|i| i.get("decorations"))
        .filter(|v| v.is_object());

    let mut title = dec
        .and_then(|d| d.get("identity"))
        .and_then(|id| id.get("name"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if title.is_empty() {
        title = first_non_empty_str(&objs, &["title", "name", "track_name", "trackName"]);
    }

    let mut artist = dec
        .and_then(|d| d.get("creators"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    c.get("entity")
                        .and_then(|e| e.get("decorations"))
                        .and_then(|ed| ed.get("identity"))
                        .and_then(|id| id.get("name"))
                        .and_then(|n| n.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    if artist.is_empty() {
        artist = extract_artists(&objs);
    }

    let mut album = dec
        .and_then(|d| d.get("parent"))
        .and_then(|p| p.get("entity"))
        .and_then(|e| e.get("decorations"))
        .and_then(|ed| ed.get("identity"))
        .and_then(|id| id.get("name"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if album.is_empty() {
        album = extract_album(&objs);
    }

    let mut cover_url = dec.map(extract_soloist_v2_cover).unwrap_or_default();
    if cover_url.is_empty() {
        cover_url = extract_cover_url(&objs);
    }

    let uri = first_non_empty_str(&objs, &["uri", "track_uri", "trackUri", "entity_uri"]);
    let is_playing = extract_is_playing(&objs);

    let mut duration_ms = dec
        .and_then(|d| d.get("playback"))
        .and_then(|p| p.get("duration_ms"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if duration_ms == 0 {
        duration_ms = extract_u64_ms(
            &objs,
            &["duration_ms", "durationMs", "length_ms", "lengthMs"],
            &["duration", "length"],
        );
    }

    let mut position_ms = val
        .get("position")
        .and_then(|p| p.get("position_ms"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if position_ms == 0 {
        position_ms = extract_u64_ms(
            &objs,
            &["position_ms", "positionMs", "progress_ms", "progressMs", "elapsed_ms"],
            &["position", "progress", "elapsed"],
        );
    }
    if duration_ms > 0 && position_ms > duration_ms {
        position_ms = duration_ms;
    }

    if title.is_empty() && artist.is_empty() && uri.is_empty() {
        return None;
    }

    Some(SpotifyNowPlaying {
        title,
        artist,
        album,
        cover_url,
        uri,
        is_playing,
        position_ms,
        duration_ms,
    })
}

fn parse_soloist_trace_line(line: &str) -> Option<Option<SpotifyNowPlaying>> {
    let start = line.find('{')?;
    let val: serde_json::Value = serde_json::from_str(&line[start..]).ok()?;
    let ev_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ev_type {
        "playback_state" => Some(parse_soloist_now_playing(&val)),
        "auth_state" => {
            if val.get("is_active").and_then(|v| v.as_bool()) == Some(false) {
                Some(None)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(target_os = "windows")]
fn run_soloist_trace_watcher(
    exe_path: PathBuf,
    data_dir: PathBuf,
    stop_flag: Arc<AtomicBool>,
    child_slot: Arc<Mutex<Option<Child>>>,
    app: tauri::AppHandle,
) {
    while !stop_flag.load(Ordering::SeqCst) {
        let mut cmd = Command::new(&exe_path);
        cmd.arg("ctl")
            .arg("-D")
            .arg(&data_dir)
            .arg("trace")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);

        let Ok(mut child) = cmd.spawn() else {
            for _ in 0..10 {
                if stop_flag.load(Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            continue;
        };
        soloist_job::assign_child(&child);

        let stdout = child.stdout.take();
        if let Ok(mut slot) = child_slot.lock() {
            *slot = Some(child);
        }
        if stop_flag.load(Ordering::SeqCst) {
            if let Some(mut c) = child_slot.lock().ok().and_then(|mut g| g.take()) {
                let _ = c.kill();
                let _ = c.wait();
            }
            return;
        }

        if let Some(out) = stdout {
            let reader = BufReader::new(out);
            for line in reader.lines().flatten() {
                if stop_flag.load(Ordering::SeqCst) {
                    break;
                }
                if let Some(payload) = parse_soloist_trace_line(&line) {
                    let _ = app.emit("spotify-connect:now-playing", payload);
                }
            }
        }

        if let Some(mut c) = child_slot.lock().ok().and_then(|mut g| g.take()) {
            let _ = c.kill();
            let _ = c.wait();
        }

        for _ in 0..8 {
            if stop_flag.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

fn spotify_uri_to_open_url(uri: &str) -> Option<String> {
    let u = uri.trim();
    if u.starts_with("https://open.spotify.com/") {
        return Some(u.to_string());
    }
    if let Some(rest) = u.strip_prefix("spotify:") {
        let mut parts = rest.split(':');
        let kind = parts.next()?;
        let id = parts.next()?;
        if !kind.is_empty() && !id.is_empty() && matches!(kind, "track" | "episode" | "album") {
            return Some(format!("https://open.spotify.com/{}/{}", kind, id));
        }
    }
    None
}

async fn resolve_oembed_cover(
    cache: &Arc<Mutex<HashMap<String, String>>>,
    uri: &str,
) -> Option<String> {
    let open_url = spotify_uri_to_open_url(uri)?;
    if let Ok(guard) = cache.lock() {
        if let Some(cached) = guard.get(&open_url) {
            return if cached.is_empty() {
                None
            } else {
                Some(cached.clone())
            };
        }
    }

    let endpoint = format!(
        "https://open.spotify.com/oembed?url={}",
        urlencoding::encode(&open_url)
    );
    let client = crate::commands::http::shared_http_client();
    let fetched = match client
        .get(&endpoint)
        .timeout(std::time::Duration::from_secs(4))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => resp
            .json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|v| {
                v.get("thumbnail_url")
                    .and_then(|u| u.as_str())
                    .map(normalize_spotify_image_url)
            })
            .filter(|s| !s.is_empty()),
        _ => None,
    };

    if let Ok(mut guard) = cache.lock() {
        if guard.len() > 256 {
            guard.clear();
        }
        guard.insert(open_url, fetched.clone().unwrap_or_default());
    }
    fetched
}

#[tauri::command]
pub async fn spotify_connect_now_playing(
    ctrl: State<'_, SpotifyConnectController>,
) -> Result<Option<SpotifyNowPlaying>, String> {
    let ctrl_owned = ctrl.inner().clone();
    let cache = ctrl_owned.oembed_cover_cache.clone();
    let res = tokio::task::spawn_blocking(move || ctrl_owned.run_ctl(&["now", "--json"]))
        .await
        .map_err(|e| e.to_string())?;
    let Ok(raw) = res else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Ok(None);
    };
    let Some(mut np) = parse_soloist_now_playing(&val) else {
        return Ok(None);
    };
    if np.cover_url.is_empty() && !np.uri.is_empty() {
        if let Some(thumb) = resolve_oembed_cover(&cache, &np.uri).await {
            np.cover_url = thumb;
        }
    }
    Ok(Some(np))
}

#[tauri::command]
pub async fn spotify_connect_ctl(
    ctrl: State<'_, SpotifyConnectController>,
    command: String,
    arg: Option<String>,
) -> Result<String, String> {
    let cmd_clean = command.trim().to_ascii_lowercase();
    let allowed = matches!(
        cmd_clean.as_str(),
        "play" | "pause" | "next" | "prev" | "seek" | "activate" | "deactivate" | "status"
    );
    if !allowed {
        return Err(format!("不支援的 Soloist 控制指令：{}", command));
    }
    let arg_clean = arg.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if cmd_clean == "seek" {
        let Some(ms_str) = arg_clean.as_deref() else {
            return Err("seek 指令缺少毫秒參數".to_string());
        };
        if ms_str.parse::<u64>().is_err() {
            return Err("seek 參數必須為非負整數毫秒".to_string());
        }
    }
    let ctrl = ctrl.inner().clone();
    tokio::task::spawn_blocking(move || {
        if let Some(a) = arg_clean.as_deref() {
            ctrl.run_ctl(&[cmd_clean.as_str(), a])
        } else {
            ctrl.run_ctl(&[cmd_clean.as_str()])
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_config_trims_quotes_and_whitespace() {
        let cfg = normalize_config(
            "  \"F:\\soloist\\soloist.exe\"  ".to_string(),
            "  sk_test_123  ".to_string(),
            true,
        );
        assert_eq!(cfg.soloist_path, "F:\\soloist\\soloist.exe");
        assert_eq!(cfg.api_key, "sk_test_123");
        assert!(cfg.enabled);

        // Backward compatibility: legacy JSON without `enabled` defaults to false
        let legacy: SpotifyConnectConfig =
            serde_json::from_str(r#"{"soloistPath":"C:\\a\\soloist.exe","apiKey":"k"}"#)
                .expect("legacy config json should deserialize");
        assert_eq!(legacy.soloist_path, "C:\\a\\soloist.exe");
        assert_eq!(legacy.api_key, "k");
        assert!(!legacy.enabled);
    }

    #[test]
    fn test_parse_soloist_now_playing_spotify_image_uri_and_album() {
        let json = serde_json::json!({
            "state": "playing",
            "position_ms": 45200,
            "duration_ms": 337000,
            "track": {
                "uri": "spotify:track:4cOdK2wGLETKBW3PvgPWqT",
                "title": "Blue in Green",
                "artist_name": "Miles Davis",
                "album_title": "Kind of Blue",
                "image_large_url": "spotify:image:ab67616d0000b273abcdef123456"
            }
        });
        let np = parse_soloist_now_playing(&json).expect("should parse");
        assert_eq!(np.title, "Blue in Green");
        assert_eq!(np.artist, "Miles Davis");
        assert_eq!(np.album, "Kind of Blue");
        assert_eq!(
            np.cover_url,
            "https://i.scdn.co/image/ab67616d0000b273abcdef123456"
        );
        assert_eq!(np.uri, "spotify:track:4cOdK2wGLETKBW3PvgPWqT");
        assert!(np.is_playing);
        assert_eq!(np.position_ms, 45200);
        assert_eq!(np.duration_ms, 337000);
    }

    #[test]
    fn test_parse_soloist_now_playing_nested_album_images() {
        let json = serde_json::json!({
            "is_playing": true,
            "item": {
                "name": "So What",
                "artists": [{"name": "Miles Davis"}, {"name": "John Coltrane"}],
                "album": {
                    "name": "Kind of Blue",
                    "images": [{"url": "https://i.scdn.co/image/testcover"}]
                }
            }
        });
        let np = parse_soloist_now_playing(&json).expect("should parse");
        assert_eq!(np.title, "So What");
        assert_eq!(np.artist, "Miles Davis, John Coltrane");
        assert_eq!(np.album, "Kind of Blue");
        assert_eq!(np.cover_url, "https://i.scdn.co/image/testcover");
        assert!(np.is_playing);
    }

    #[test]
    fn test_parse_soloist_v2_real_playback_state_json() {
        let json = serde_json::json!({
            "type": "playback_state",
            "status": "playing",
            "is_active": true,
            "item": {
                "uri": "spotify:track:1bkvGbgK4HU8B7Ue4k7O7I",
                "entity_type": "track",
                "decorations": {
                    "identity": {
                        "name": "光年之外 (電影 《Passengers》 中國區主題曲)"
                    },
                    "visual_identity": {
                        "cover": [
                            {"url": "https://i.scdn.co/image/small_id", "size": "small"},
                            {"url": "https://i.scdn.co/image/default_id", "size": "default"},
                            {"url": "https://i.scdn.co/image/large_id", "size": "large"},
                            {"url": "https://i.scdn.co/image/xlarge_id", "size": "xlarge"}
                        ]
                    },
                    "parent": {
                        "entity": {
                            "uri": "spotify:album:4eQDYF5DRwKtOCidoSe9HP",
                            "entity_type": "album",
                            "decorations": {
                                "identity": {
                                    "name": "光年之外 (電影 《Passengers》 中國區主題曲)"
                                }
                            }
                        }
                    },
                    "creators": [
                        {
                            "entity": {
                                "uri": "spotify:artist:7aRC4L63dBn3CiLDuWaLSI",
                                "entity_type": "artist",
                                "decorations": {
                                    "identity": {
                                        "name": "G.E.M."
                                    }
                                }
                            }
                        }
                    ],
                    "playback": {
                        "duration_ms": 235505,
                        "content_ratings": []
                    }
                }
            },
            "position": {
                "position_ms": 172751,
                "timestamp_ms": 1797254042065u64,
                "speed": 1
            }
        });
        let np = parse_soloist_now_playing(&json).expect("should parse soloist v2");
        assert_eq!(np.title, "光年之外 (電影 《Passengers》 中國區主題曲)");
        assert_eq!(np.artist, "G.E.M.");
        assert_eq!(np.album, "光年之外 (電影 《Passengers》 中國區主題曲)");
        assert_eq!(np.cover_url, "https://i.scdn.co/image/xlarge_id");
        assert_eq!(np.uri, "spotify:track:1bkvGbgK4HU8B7Ue4k7O7I");
        assert!(np.is_playing);
        assert_eq!(np.position_ms, 172751);
        assert_eq!(np.duration_ms, 235505);

        let inactive = serde_json::json!({
            "type": "playback_state",
            "status": "paused",
            "is_active": false,
            "item": json["item"].clone()
        });
        assert!(parse_soloist_now_playing(&inactive).is_none());
    }

    #[test]
    fn test_parse_soloist_trace_line() {
        let auth_active = r#"1797256720450 {"type":"auth_state","logged_in":true,"is_active":true,"device_name":"rooPlayer"}"#;
        assert!(parse_soloist_trace_line(auth_active).is_none());

        let auth_inactive = r#"1797256720999 {"type":"auth_state","logged_in":true,"is_active":false,"device_name":"rooPlayer"}"#;
        assert_eq!(parse_soloist_trace_line(auth_inactive), Some(None));

        let playback = r#"1797256720451 {"type":"playback_state","status":"playing","is_active":true,"item":{"uri":"spotify:track:abc","decorations":{"identity":{"name":"Test Song"},"creators":[{"entity":{"decorations":{"identity":{"name":"Test Artist"}}}}],"parent":{"entity":{"decorations":{"identity":{"name":"Test Album"}}}},"visual_identity":{"cover":[{"url":"https://i.scdn.co/image/x","size":"xlarge"}]},"playback":{"duration_ms":200000}}},"position":{"position_ms":1200}}"#;
        let parsed = parse_soloist_trace_line(playback)
            .expect("should emit playback_state")
            .expect("should have track");
        assert_eq!(parsed.title, "Test Song");
        assert_eq!(parsed.artist, "Test Artist");
        assert_eq!(parsed.album, "Test Album");
        assert_eq!(parsed.cover_url, "https://i.scdn.co/image/x");
        assert!(parsed.is_playing);
        assert_eq!(parsed.position_ms, 1200);
        assert_eq!(parsed.duration_ms, 200000);
    }
}
