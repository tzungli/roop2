use roo_output::{
    list_render_devices, AudioCaptureController, AudioCaptureDspConfig, AudioCaptureStatus, CaptureAudioDevice,
    SystemOutputMuteGuard,
};
#[cfg(target_os = "windows")]
use roo_output::{
    borrow_default_render_rate, ensure_full_process_volume, ensure_render_device_rate, is_render_device_active,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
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

/// What the installed soloist.exe can do. An option it does not know would stop it from starting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SoloistInfo {
    version: String,
    /// Spotify lets a build run for 90 days
    expires_at_ms: Option<u64>,
    cache_size: bool,
    volume_normalization: bool,
    volume_passthrough: bool,
    setup_api_key: bool,
    audio_device: bool,
}

const SOLOIST_BUILD_LIFETIME_SECS: u64 = 90 * 24 * 3600;
/// Exit code of a build that is past its lifetime
const SOLOIST_EXIT_EXPIRED: i32 = 10;

fn parse_soloist_info(version_out: &str, help_out: &str) -> SoloistInfo {
    let words: Vec<&str> = version_out.split_whitespace().collect();
    let build_at = words.iter().position(|w| *w == "build");
    SoloistInfo {
        version: build_at
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| words.get(i))
            .map(|v| v.to_string())
            .unwrap_or_default(),
        expires_at_ms: build_at
            .and_then(|i| words.get(i + 1))
            .and_then(|b| b.parse::<u64>().ok())
            .filter(|secs| (1_600_000_000..10_000_000_000).contains(secs))
            .map(|secs| (secs + SOLOIST_BUILD_LIFETIME_SECS) * 1000),
        // Older than the version output, so no answer counts as yes
        cache_size: help_out.trim().is_empty() || help_out.contains("--cache-size"),
        volume_normalization: help_out.contains("--volume-normalization"),
        volume_passthrough: help_out.contains("--volume-passthrough"),
        setup_api_key: help_out.contains("setup-api-key"),
        audio_device: help_out.contains("--audio-device"),
    }
}

/// Runs a soloist.exe command that ends by itself, feeding it `input`. `None` when it fails to
/// start or takes longer than two seconds.
#[cfg(target_os = "windows")]
fn run_soloist_once(exe: &Path, args: &[&std::ffi::OsStr], input: &str) -> Option<std::process::Output> {
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    soloist_job::assign_child(&child);
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes());
    }
    for _ in 0..80 {
        match child.try_wait() {
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(25)),
            _ => return child.wait_with_output().ok(),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

#[cfg(target_os = "windows")]
fn query_soloist_info(exe: &Path) -> SoloistInfo {
    let text = |arg: &str| {
        run_soloist_once(exe, &[arg.as_ref()], "")
            .map(|out| String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned())
            .unwrap_or_default()
    };
    parse_soloist_info(&text("--version"), &text("--help"))
}

/// Stores the key the official way, which keeps it off the command line that other programs can see.
#[cfg(target_os = "windows")]
fn save_soloist_api_key(exe: &Path, data_dir: &Path, key: &str) -> bool {
    run_soloist_once(
        exe,
        &["setup-api-key".as_ref(), "-D".as_ref(), data_dir.as_os_str()],
        &format!("{key}\n"),
    )
    .is_some_and(|out| out.status.success())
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
    /// Endpoint that soloist.exe plays to and that is muted meanwhile; empty for the system default
    #[serde(default)]
    pub output_device_id: String,
    /// Shown while that endpoint is absent
    #[serde(default)]
    pub output_device_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotifyConnectStatus {
    pub running: bool,
    pub streaming: bool,
    pub pid: Option<u32>,
    pub device_name: String,
    pub capture_status: Option<AudioCaptureStatus>,
    pub last_error: Option<String>,
    /// `"expired"`, `"setup"` or `"exited"`; only the last one is worth another try
    pub error_kind: Option<&'static str>,
    pub soloist_version: String,
    pub soloist_expires_at_ms: Option<u64>,
    /// soloist.exe leaves the volume to rooPlayer
    pub volume_passthrough: bool,
    /// soloist.exe can play to a chosen output
    pub audio_device_option: bool,
    /// The chosen output is back; soloist.exe takes it at the next start
    pub output_returned: bool,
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
    /// `low`, `normal`, `high`, `very_high` or `lossless`; empty when soloist does not tell
    pub quality_tier: String,
    pub source_bit_depth: Option<u8>,
    #[serde(flatten)]
    pub controls: SpotifyControls,
}

/// Player settings that can also be changed on the phone; `None` when not reported.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SpotifyControls {
    pub shuffle: Option<bool>,
    /// `off`, `context` or `track`
    pub repeat: Option<String>,
    pub volume: Option<u8>,
}

/// The system default output while it is lent to soloist.exe. Dropping it gives back the format
/// first and the sound after that.
struct BorrowedDefaultOutput {
    #[cfg(target_os = "windows")]
    _format: Option<roo_output::RenderFormatGuard>,
    _mute: Option<SystemOutputMuteGuard>,
}

#[cfg(target_os = "windows")]
impl BorrowedDefaultOutput {
    /// `set_rate` only before the capture starts, which keeps the rate it began with.
    fn borrow(set_rate: bool) -> Self {
        let mute = mute_output(None);
        let format = set_rate.then(|| borrow_default_render_rate(SPOTIFY_RATE)).and_then(|res| {
            res.map_err(|e| tracing::warn!("[SpotifyConnect] Could not set the default output to {SPOTIFY_RATE} Hz: {e}"))
                .ok()
                .flatten()
        });
        Self { _format: format, _mute: mute }
    }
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
    /// Endpoint of its own that soloist.exe was started with; `None` for the system default
    output_id: Option<String>,
    /// The chosen output when it was absent at the start
    absent_output_id: Option<String>,
    /// Keeps that endpoint muted for as long as soloist.exe runs
    output_mute: Option<SystemOutputMuteGuard>,
    /// Present while soloist.exe plays to the system default
    default_output: Option<BorrowedDefaultOutput>,
    trace_stop: Arc<AtomicBool>,
    trace_child: Arc<Mutex<Option<Child>>>,
}

impl RunningSoloist {
    /// Stops the event watcher and gives the system output its sound back.
    fn release(&mut self) {
        self.trace_stop.store(true, Ordering::SeqCst);
        if let Some(mut tc) = self.trace_child.lock().ok().and_then(|mut g| g.take()) {
            let _ = tc.kill();
            let _ = tc.wait();
        }
        self.output_mute = None;
        self.default_output = None;
    }

    /// Whether soloist.exe plays to the system default, as it may also do once its own output is gone.
    #[cfg(target_os = "windows")]
    fn uses_default_output(&self) -> bool {
        !self.output_id.as_deref().is_some_and(is_render_device_active)
    }
}

#[cfg(target_os = "windows")]
fn mute_output(endpoint: Option<&str>) -> Option<SystemOutputMuteGuard> {
    SystemOutputMuteGuard::mute(endpoint)
        .map_err(|e| tracing::warn!("[SpotifyConnect] Failed to mute output {endpoint:?}: {e}"))
        .ok()
}

/// Spotify's rate; with any other one Windows would resample.
const SPOTIFY_RATE: u32 = 44_100;

#[cfg(target_os = "windows")]
fn set_output_rate(endpoint: &str) {
    if let Err(e) = ensure_render_device_rate(endpoint, SPOTIFY_RATE) {
        tracing::warn!("[SpotifyConnect] Could not set {endpoint} to {SPOTIFY_RATE} Hz: {e}");
    }
}

/// Keeps soloist.exe at 100% in the Windows volume mixer until `stop` is set, since its level
/// there is part of the captured sound. Its entry appears with the first playback and can be
/// made anew later, so one look is not enough.
#[cfg(target_os = "windows")]
fn keep_full_mixer_volume(pid: u32, stop: Arc<AtomicBool>) {
    let watch = move || {
        let mut warned = false;
        while !stop.load(Ordering::SeqCst) {
            if let Err(e) = ensure_full_process_volume(pid) {
                if !std::mem::replace(&mut warned, true) {
                    tracing::warn!("[SpotifyConnect] Could not set the mixer volume of soloist: {e}");
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    };
    let _ = std::thread::Builder::new().name("soloist-mixer-volume".to_string()).spawn(watch);
}

type SoloistError = (&'static str, String);

fn describe_soloist_exit(status: std::process::ExitStatus, stderr: &Mutex<Vec<String>>) -> SoloistError {
    if status.code() == Some(SOLOIST_EXIT_EXPIRED) {
        return (
            "expired",
            "這個版本的 soloist.exe 已過期，請到 Spotify 官方頁面下載新版後更換檔案".to_string(),
        );
    }
    let tail = stderr.lock().map(|lines| lines.join(" | ")).unwrap_or_default();
    let sep = if tail.is_empty() { "" } else { "：" };
    ("exited", format!("soloist.exe 已結束（{status}）{sep}{tail}"))
}

#[derive(Clone, Default)]
pub struct SpotifyConnectController {
    inner: Arc<Mutex<Option<RunningSoloist>>>,
    last_error: Arc<Mutex<Option<SoloistError>>>,
    /// Path and modification time that the info belongs to
    info: Arc<Mutex<Option<(PathBuf, Option<std::time::SystemTime>, SoloistInfo)>>>,
    oembed_cover_cache: Arc<Mutex<HashMap<String, String>>>,
}

impl SpotifyConnectController {
    pub fn new() -> Self {
        Self::default()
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

    #[cfg(target_os = "windows")]
    fn soloist_info(&self, exe: &Path) -> SoloistInfo {
        let modified = std::fs::metadata(exe).and_then(|m| m.modified()).ok();
        let mut cached = self.info.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((path, time, info)) = cached.as_ref() {
            if path == exe && *time == modified {
                return info.clone();
            }
        }
        let info = query_soloist_info(exe);
        *cached = Some((exe.to_path_buf(), modified, info.clone()));
        info
    }

    fn make_status(
        &self,
        running: Option<(u32, String)>,
        capture_status: Option<AudioCaptureStatus>,
        streaming: bool,
    ) -> SpotifyConnectStatus {
        let info = self
            .info
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|(_, _, info)| info.clone()))
            .unwrap_or_default();
        let (error_kind, last_error) = self.last_error.lock().ok().and_then(|g| g.clone()).unzip();
        let is_running = running.is_some();
        let (pid, device_name) = running.unzip();
        SpotifyConnectStatus {
            running: is_running,
            streaming,
            pid,
            device_name: device_name.unwrap_or_else(|| "rooPlayer".to_string()),
            capture_status,
            last_error,
            error_kind,
            soloist_version: info.version,
            soloist_expires_at_ms: info.expires_at_ms,
            volume_passthrough: info.volume_passthrough,
            audio_device_option: info.audio_device,
            output_returned: false,
        }
    }

    fn set_last_error(&self, err: Option<SoloistError>) {
        if let Ok(mut g) = self.last_error.lock() {
            *g = err;
        }
    }

    fn fail(&self, kind: &'static str, msg: String) -> String {
        self.set_last_error(Some((kind, msg.clone())));
        msg
    }

    pub fn stop(&self, capture_ctrl: Option<&AudioCaptureController>) -> SpotifyConnectStatus {
        let running = self.inner.lock().ok().and_then(|mut g| g.take());
        if let Some(mut r) = running {
            let expected_cap_id = r.capture_device_id.clone();
            let pid = r.pid;
            let _ = r.child.kill();
            let _ = r.child.wait();
            #[cfg(target_os = "windows")]
            soloist_job::kill_process_tree(pid);
            r.release();
            if let Some(cap) = capture_ctrl {
                let st = cap.status();
                if st.running && st.device_id == expected_cap_id {
                    let _ = cap.stop();
                }
            }
        }
        self.make_status(None, capture_ctrl.map(|c| c.status()), false)
    }

    pub fn stop_process_only(&self) {
        let running = self.inner.lock().ok().and_then(|mut g| g.take());
        if let Some(mut r) = running {
            let pid = r.pid;
            let _ = r.child.kill();
            let _ = r.child.wait();
            #[cfg(target_os = "windows")]
            soloist_job::kill_process_tree(pid);
            r.release();
        }
    }

    pub fn status(&self, capture_ctrl: &AudioCaptureController) -> SpotifyConnectStatus {
        let mut exited_err: Option<SoloistError> = None;
        let mut should_stop_cap_id: Option<String> = None;

        let mut output_returned = false;
        let snapshot = {
            if let Ok(mut guard) = self.inner.lock() {
                if let Some(r) = guard.as_mut() {
                    #[cfg(target_os = "windows")]
                    {
                        output_returned = r.absent_output_id.as_deref().is_some_and(is_render_device_active);
                    }
                    match r.child.try_wait() {
                        Ok(Some(exit_status)) => {
                            exited_err = Some(describe_soloist_exit(exit_status, &r.recent_stderr));
                            r.release();
                            should_stop_cap_id = Some(r.capture_device_id.clone());
                            *guard = None;
                            None
                        }
                        Ok(None) => {
                            // Without its own output soloist.exe may go on with the system default
                            #[cfg(target_os = "windows")]
                            if r.streaming && r.default_output.is_none() && r.uses_default_output() {
                                r.default_output = Some(BorrowedDefaultOutput::borrow(false));
                            }
                            Some((r.pid, r.device_name.clone(), r.streaming))
                        }
                        Err(e) => {
                            exited_err = Some(("exited", format!("檢查 soloist.exe 狀態失敗：{}", e)));
                            r.release();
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
            tracing::warn!("[SpotifyConnect] soloist has ended ({}): {}", err.0, err.1);
            self.set_last_error(Some(err));
        }
        if let Some(cap_id) = should_stop_cap_id {
            let st = capture_ctrl.status();
            if st.running && st.device_id == cap_id {
                let _ = capture_ctrl.stop();
            }
        }

        match snapshot {
            Some((pid, device_name, streaming)) => {
                let cap_status = streaming.then(|| capture_ctrl.status());
                SpotifyConnectStatus {
                    output_returned,
                    ..self.make_status(Some((pid, device_name)), cap_status, streaming)
                }
            }
            None => self.make_status(None, None, false),
        }
    }

    pub fn start(
        &self,
        capture_ctrl: &AudioCaptureController,
        media_cache: &MediaCache,
        soloist_path: String,
        api_key: String,
        device_name: Option<String>,
        initial_volume: u8,
        output_device_id: String,
        app_handle: Option<tauri::AppHandle>,
    ) -> Result<SpotifyConnectStatus, String> {
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (capture_ctrl, media_cache, soloist_path, api_key, device_name, initial_volume, output_device_id, app_handle);
            return Err("Spotify Connect (Soloist + Process Loopback) 目前僅支援 Windows".to_string());
        }

        #[cfg(target_os = "windows")]
        {
            let exe_str = soloist_path.trim().trim_matches('"');
            if exe_str.is_empty() {
                return Err(self.fail("setup", "請先設定 soloist.exe 的檔案位置".to_string()));
            }
            let exe_path = PathBuf::from(exe_str);
            if !exe_path.is_file() {
                return Err(self.fail("setup", format!("找不到 soloist.exe：{}", exe_path.display())));
            }

            let key = api_key.trim();
            if key.is_empty() {
                return Err(self.fail("setup", "請先輸入 Soloist API Key".to_string()));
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
                .map_err(|e| self.fail("setup", format!("建立 Soloist 資料目錄失敗：{}", e)))?;
            std::fs::create_dir_all(&cache_dir)
                .map_err(|e| self.fail("setup", format!("建立 Soloist 快取目錄失敗：{}", e)))?;

            let info = self.soloist_info(&exe_path);
            let mut key_on_command_line =
                !(info.setup_api_key && save_soloist_api_key(&exe_path, &data_dir, key));
            // With passthrough the phone starts at the volume that the output device already has
            let initial_volume = if info.volume_passthrough { initial_volume.min(100) } else { 100 };

            let wanted_output = Some(output_device_id).filter(|id| !id.is_empty() && info.audio_device);
            let (mut output_id, absent_output_id) = match wanted_output {
                Some(id) if is_render_device_active(&id) => (Some(id), None),
                absent => (None, absent),
            };

            if let Some(id) = &output_id {
                set_output_rate(id);
            }

            let (child, recent_stderr) = loop {
                let mut cmd = Command::new(&exe_path);
                cmd.arg("-n").arg(&dev_name);
                if key_on_command_line {
                    cmd.arg("-k").arg(key);
                }
                cmd.arg("-D")
                    .arg(&data_dir)
                    .arg("-C")
                    .arg(&cache_dir)
                    .arg("-w")
                    .arg("127.0.0.1:0")
                    .arg("-i")
                    .arg(initial_volume.to_string())
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .creation_flags(CREATE_NO_WINDOW);
                if cache_limit_mb > 0 && info.cache_size {
                    cmd.arg("-z").arg(cache_limit_mb.to_string());
                }
                if info.volume_normalization {
                    cmd.arg("--volume-normalization").arg("off");
                }
                if info.volume_passthrough {
                    cmd.arg("--volume-passthrough");
                }
                if let Some(id) = &output_id {
                    cmd.arg("--audio-device").arg(id);
                }
                if let Some(parent) = exe_path.parent().filter(|p| p.is_dir()) {
                    cmd.current_dir(parent);
                }

                let mut child = cmd
                    .spawn()
                    .map_err(|e| self.fail("setup", format!("啟動 soloist.exe 失敗：{}", e)))?;
                soloist_job::assign_child(&child);
                let recent_stderr = collect_soloist_output(&mut child, key);

                // Brief startup probe: ensure soloist.exe did not exit immediately (e.g. invalid API key)
                let mut exited = None;
                for _ in 0..8 {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    if let Ok(Some(exit_status)) = child.try_wait() {
                        exited = Some(exit_status);
                        break;
                    }
                }
                let Some(exit_status) = exited else {
                    break (child, recent_stderr);
                };
                let (kind, msg) = describe_soloist_exit(exit_status, &recent_stderr);
                tracing::warn!("[SpotifyConnect] soloist ended right after its start ({exit_status}, {kind}): {msg}");
                if kind == "exited" && !key_on_command_line {
                    key_on_command_line = true;
                    continue;
                }
                if kind == "exited" && output_id.take().is_some() {
                    tracing::warn!("[SpotifyConnect] soloist did not start with its own output: {msg}");
                    continue;
                }
                return Err(self.fail(kind, msg));
            };
            let pid = child.id();

            let cap_device_id = match &output_id {
                Some(id) => format!("process:{pid}@{id}"),
                None => format!("process:{pid}"),
            };
            let trace_stop = Arc::new(AtomicBool::new(false));
            keep_full_mixer_volume(pid, trace_stop.clone());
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
                    output_mute: output_id.as_deref().and_then(|id| mute_output(Some(id))),
                    output_id,
                    absent_output_id,
                    default_output: None,
                    trace_stop,
                    trace_child,
                });
            }

            tracing::info!(
                "[SpotifyConnect] started soloist PID {} as '{}' in standby listening mode",
                pid,
                dev_name
            );

            Ok(self.make_status(Some((pid, dev_name)), None, false))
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
            let (pid, dev_name, cap_device_id, needs_default) = {
                let mut guard = self.inner.lock().map_err(|_| "內部鎖定錯誤".to_string())?;
                let Some(r) = guard.as_mut() else {
                    return Err("Spotify Connect 尚未啟動監聽".to_string());
                };
                if let Ok(Some(exit_status)) = r.child.try_wait() {
                    let (kind, msg) = describe_soloist_exit(exit_status, &r.recent_stderr);
                    r.release();
                    *guard = None;
                    return Err(self.fail(kind, msg));
                }
                (
                    r.pid,
                    r.device_name.clone(),
                    r.capture_device_id.clone(),
                    r.default_output.is_none() && r.uses_default_output(),
                )
            };

            // Before the capture, which takes over the rate of the output
            let borrowed = needs_default.then(|| BorrowedDefaultOutput::borrow(true));

            let cap_status = capture_ctrl
                .start(cap_device_id.clone(), true, dsp_config)
                .map_err(|e| format!("啟動 Windows Process Loopback 擷取失敗：{}", e))?;

            let mut attached = false;
            if let Ok(mut guard) = self.inner.lock() {
                if let Some(r) = guard.as_mut() {
                    if r.pid == pid {
                        r.streaming = true;
                        if r.default_output.is_none() {
                            r.default_output = borrowed;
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

            Ok(self.make_status(Some((pid, dev_name)), Some(cap_status), true))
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
        let mut borrowed: Option<BorrowedDefaultOutput> = None;

        if let Ok(mut guard) = self.inner.lock() {
            if let Some(r) = guard.as_mut() {
                r.streaming = false;
                borrowed = r.default_output.take();
                expected_cap_id = Some(r.capture_device_id.clone());
                match r.child.try_wait() {
                    Ok(None) => snapshot = Some((r.pid, r.device_name.clone())),
                    exited => {
                        if let Ok(Some(status)) = exited {
                            self.set_last_error(Some(describe_soloist_exit(status, &r.recent_stderr)));
                        }
                        r.release();
                        *guard = None;
                    }
                }
            }
        }

        if let Some(cap_id) = expected_cap_id {
            let st = capture_ctrl.status();
            if st.running && st.device_id == cap_id {
                let _ = capture_ctrl.stop();
            }
        }
        drop(borrowed);

        if let Some((pid, device_name)) = snapshot {
            tracing::info!(
                "[SpotifyConnect] ended streaming; soloist PID {} remains in standby listening",
                pid
            );
            self.make_status(Some((pid, device_name)), None, false)
        } else {
            self.make_status(None, None, false)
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

/// The other lines may name the Spotify account, so they stay out of the log.
#[cfg(target_os = "windows")]
fn soloist_line_is_problem(line: &str) -> bool {
    let line = line.to_ascii_lowercase();
    ["error", "warn", "fail", "panic", "lost", "denied", "expired", "timed out", "timeout", "disconnect", "invalid"]
        .iter()
        .any(|word| line.contains(word))
}

/// Drains both pipes; returns the last error lines, without the key.
#[cfg(target_os = "windows")]
fn collect_soloist_output(child: &mut Child, key: &str) -> Arc<Mutex<Vec<String>>> {
    let recent_stderr: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    if let Some(stderr) = child.stderr.take() {
        let buf_ref = recent_stderr.clone();
        let key = key.to_string();
        std::thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().flatten() {
                let trimmed = line.trim().replace(&key, "***");
                if trimmed.is_empty() {
                    continue;
                }
                if soloist_line_is_problem(&trimmed) {
                    tracing::warn!("[soloist] {}", trimmed);
                }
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
        let key = key.to_string();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().flatten() {
                let trimmed = line.trim().replace(&key, "***");
                if !trimmed.is_empty() {
                    tracing::debug!("[soloist stdout] {}", trimmed);
                }
            }
        });
    }
    recent_stderr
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
        .inspect(|cfg| crate::app_log::hide(&cfg.api_key))
        .unwrap_or_default()
}

fn normalize_config(soloist_path: String, api_key: String, enabled: bool) -> SpotifyConnectConfig {
    crate::app_log::hide(&api_key);
    SpotifyConnectConfig {
        soloist_path: soloist_path.trim().trim_matches('"').to_string(),
        api_key: api_key.trim().to_string(),
        enabled,
        ..Default::default()
    }
}

impl SpotifyConnectConfig {
    /// The output is chosen apart from the other settings, which must not reset it.
    fn with_output_of(self, prev: SpotifyConnectConfig) -> Self {
        Self {
            output_device_id: prev.output_device_id,
            output_device_name: prev.output_device_name,
            ..self
        }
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
        let cfg = normalize_config(soloist_path, api_key, enabled.unwrap_or(prev.enabled))
            .with_output_of(prev);
        save_config_to_db(&db, &cfg)?;
        Ok(cfg)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Playback endpoints that soloist.exe can be sent to.
#[tauri::command]
pub async fn spotify_connect_list_outputs() -> Result<Vec<CaptureAudioDevice>, String> {
    tokio::task::spawn_blocking(list_render_devices).await.map_err(|e| e.to_string())
}

/// Takes effect at the next start of soloist.exe, apart from the rate of the endpoint.
#[tauri::command]
pub async fn spotify_connect_set_output(
    lib_state: State<'_, crate::commands::library::LibraryState>,
    device_id: String,
    device_name: String,
) -> Result<(), String> {
    let db = lib_state.db.clone();
    tokio::task::spawn_blocking(move || {
        #[cfg(target_os = "windows")]
        if !device_id.is_empty() {
            set_output_rate(&device_id);
        }
        let cfg = SpotifyConnectConfig {
            output_device_id: device_id,
            output_device_name: device_name,
            ..load_config_from_db(&db)
        };
        save_config_to_db(&db, &cfg)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn spotify_connect_pick_binary(
    app: tauri::AppHandle,
    current_path: Option<String>,
) -> Result<Option<String>, String> {
    let picked = super::file_dialog::file_dialog(&app, move |dialog| {
        let mut dialog = dialog.set_title(crate::ui_language::pick("選擇 soloist.exe", "Choose soloist.exe")).add_filter(crate::ui_language::pick("Soloist 執行檔", "Soloist program"), &["exe"]);
        if let Some(p) = current_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let path = Path::new(p);
            if let Some(dir) = if path.is_dir() { Some(path) } else { path.parent() } {
                if dir.is_dir() {
                    dialog = dialog.set_directory(dir);
                }
            }
        }
        dialog.pick_file()
    })
    .await?;
    Ok(picked.map(|f| f.to_string_lossy().to_string()))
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
    initial_volume: Option<u8>,
) -> Result<SpotifyConnectStatus, String> {
    let db = lib_state.db.clone();
    let cfg = tokio::task::spawn_blocking(move || {
        let cfg = normalize_config(soloist_path, api_key, true).with_output_of(load_config_from_db(&db));
        let _ = save_config_to_db(&db, &cfg);
        cfg
    })
    .await
    .map_err(|e| e.to_string())?;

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
            initial_volume.unwrap_or(100),
            cfg.output_device_id,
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

/// Goes on with the song that was paused while the output started, once a player reads the stream.
#[tauri::command]
pub async fn spotify_connect_resume_when_ready(
    ctrl: State<'_, SpotifyConnectController>,
    position_ms: u64,
    run_in_ms: Option<u64>,
) -> Result<(), String> {
    use std::time::Duration;
    let ctrl = ctrl.inner().clone();
    tokio::task::spawn_blocking(move || {
        let streaming = || {
            ctrl.inner.lock().ok().is_some_and(|g| g.as_ref().is_some_and(|r| r.streaming))
        };
        let started = std::time::Instant::now();
        while roo_streamer::capture_client_count() == 0 && started.elapsed() < Duration::from_secs(8) {
            if !streaming() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // The player gets silence meanwhile, in which its DAC locks on and unmutes
        let run_in = Duration::from_millis(run_in_ms.unwrap_or(1200).min(8000));
        while !roo_streamer::capture_player_settled(run_in) && started.elapsed() < Duration::from_secs(20) {
            if !streaming() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !streaming() {
            return Ok(());
        }
        tracing::info!(target: "live_audio", "Spotify resumes {} ms after the output was started", started.elapsed().as_millis());
        if let Err(e) = ctrl.run_ctl(&["seek", &position_ms.to_string()]) {
            tracing::warn!("[SpotifyConnect] seek before resuming failed: {e}");
        }
        roo_streamer::mark_capture_song_start(Duration::ZERO, true);
        ctrl.run_ctl(&["play"]).map(|_| ())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Volume of the running Spotify stream, for outputs without a volume control of their own.
#[tauri::command]
pub fn spotify_connect_set_gain(
    ctrl: State<'_, SpotifyConnectController>,
    capture_ctrl: State<'_, AudioCaptureController>,
    gain: f64,
) {
    let ours = ctrl
        .inner
        .lock()
        .ok()
        .and_then(|g| g.as_ref().filter(|r| r.streaming).map(|r| r.capture_device_id.clone()));
    if ours.is_some_and(|id| id == capture_ctrl.status().device_id) {
        capture_ctrl.set_gain(gain);
    }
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

fn parse_soloist_controls(val: &serde_json::Value) -> SpotifyControls {
    let options = val.get("options");
    SpotifyControls {
        shuffle: options.and_then(|o| o.get("shuffle")).and_then(|v| v.as_bool()),
        repeat: options
            .and_then(|o| o.get("repeat"))
            .and_then(|v| v.as_str())
            .filter(|r| matches!(*r, "off" | "context" | "track"))
            .map(str::to_string),
        volume: val
            .get("volume")
            .and_then(|v| v.as_f64())
            .map(|v| v.round().clamp(0.0, 100.0) as u8),
    }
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
    let quality = val.get("audio_quality");

    Some(SpotifyNowPlaying {
        title,
        artist,
        album,
        cover_url,
        uri,
        is_playing,
        position_ms,
        duration_ms,
        quality_tier: quality
            .and_then(|q| q.get("tier"))
            .and_then(|v| v.as_str())
            .filter(|t| *t != "unknown")
            .unwrap_or_default()
            .to_string(),
        source_bit_depth: quality
            .and_then(|q| q.get("source_bit_depth"))
            .and_then(|v| v.as_u64())
            .and_then(|b| u8::try_from(b).ok()),
        controls: parse_soloist_controls(val),
    })
}

/// True while Soloist plays but has not named the item, as can happen just after a skip.
fn is_between_songs(val: &serde_json::Value) -> bool {
    val.get("is_active").and_then(|v| v.as_bool()) != Some(false)
        && matches!(val.get("status").and_then(|v| v.as_str()), Some("playing" | "buffering"))
        && parse_soloist_now_playing(val).is_none()
}

/// Where Soloist says playback was at a moment of its clock.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PositionAnchor {
    position_ms: u64,
    timestamp_ms: Option<u64>,
    speed: f64,
}

impl PositionAnchor {
    fn parse(val: &serde_json::Value) -> Option<Self> {
        let p = val.get("position")?;
        Some(Self {
            position_ms: p.get("position_ms")?.as_u64()?,
            timestamp_ms: p.get("timestamp_ms").and_then(|v| v.as_u64()),
            speed: p.get("speed").and_then(|v| v.as_f64()).unwrap_or(1.0),
        })
    }

    fn at(&self, now_ms: u64) -> f64 {
        let elapsed = self.timestamp_ms.map_or(0, |t| now_ms.saturating_sub(t));
        self.position_ms as f64 + elapsed as f64 * self.speed
    }
}

/// Finds when the current song began in the captured audio. After a skip Soloist can still report
/// the position of the song before, so a reported position counts only when it is plausible.
#[derive(Default)]
struct SongClock {
    uri: String,
    last: Option<PositionAnchor>,
    previous_song: Option<PositionAnchor>,
    started_ms: u64,
    duration_ms: u64,
    /// False when the song before had reached its end
    chosen: bool,
}

impl SongClock {
    const MAX_CORRECTION_MS: u64 = 3000;
    const SETTLE_MS: u64 = 10_000;
    /// Kept before a start that is moved later, so that its first moment is never cut
    const MARGIN_MS: u64 = 250;
    /// This close to its end, a song is over rather than skipped
    const END_MS: f64 = 4000.0;

    fn belongs_to_previous_song(&self, a: &PositionAnchor, now_ms: u64) -> bool {
        self.previous_song.is_some_and(|old| {
            (old.timestamp_ms.is_some() && old == *a) || (a.at(now_ms) - old.at(now_ms)).abs() < 1500.0
        })
    }

    /// The start of the song, on the clock of `now_ms`, when this event changes it.
    fn update(&mut self, val: &serde_json::Value, now_ms: u64) -> Option<u64> {
        let kind = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if !matches!(kind, "track_changed" | "playback_state" | "position_sync") {
            return None;
        }
        let uri = val.get("item").and_then(|i| i.get("uri")).and_then(|v| v.as_str()).unwrap_or("");
        let new_song = !uri.is_empty() && uri != self.uri;
        if new_song {
            self.uri = uri.to_string();
            let ended = self.last.is_some_and(|a| a.at(now_ms) + Self::END_MS >= self.duration_ms as f64);
            self.chosen = !(ended && self.duration_ms > 0);
            self.duration_ms = 0;
            self.previous_song = self.last.take().or(self.previous_song);
            self.started_ms = now_ms;
        }
        if let Some(np) = parse_soloist_now_playing(val).filter(|np| np.uri == self.uri && np.duration_ms > 0) {
            self.duration_ms = np.duration_ms;
        }
        let anchor = PositionAnchor::parse(val).filter(|a| self.last != Some(*a));
        if let Some(a) = anchor.filter(|a| !self.belongs_to_previous_song(a, now_ms)) {
            self.last = Some(a);
            let began = now_ms.saturating_sub(a.position_ms);
            let settling = now_ms.saturating_sub(self.started_ms) <= Self::SETTLE_MS;
            if a.speed > 0.0 && settling {
                if began > self.started_ms + Self::MARGIN_MS {
                    self.started_ms = began - Self::MARGIN_MS;
                    return Some(self.started_ms);
                }
                if began < self.started_ms && self.started_ms - began <= Self::MAX_CORRECTION_MS {
                    self.started_ms = began;
                    return Some(began);
                }
            }
        }
        new_song.then_some(self.started_ms)
    }
}

#[derive(Debug, PartialEq)]
enum SoloistEvent {
    NowPlaying(Option<SpotifyNowPlaying>),
    Controls(SpotifyControls),
    Position(u64),
}

fn parse_soloist_trace_line(line: &str) -> Option<SoloistEvent> {
    let start = line.find('{')?;
    let val: serde_json::Value = serde_json::from_str(&line[start..]).ok()?;
    let ev_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ev_type {
        "playback_state" if is_between_songs(&val) => None,
        "playback_state" => Some(SoloistEvent::NowPlaying(parse_soloist_now_playing(&val))),
        "auth_state" => {
            if val.get("is_active").and_then(|v| v.as_bool()) == Some(false) {
                Some(SoloistEvent::NowPlaying(None))
            } else {
                None
            }
        }
        "volume_changed" | "options_changed" => Some(SoloistEvent::Controls(parse_soloist_controls(&val))),
        "position_sync" => val
            .get("position")
            .and_then(|p| p.get("position_ms"))
            .and_then(|v| v.as_u64())
            .map(SoloistEvent::Position),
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
    let mut clock = SongClock::default();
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
                // Before the event, which can make the player open its next stream
                if let Some(val) = line.find('{').and_then(|i| serde_json::from_str(&line[i..]).ok()) {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis() as u64);
                    if let Some(start) = clock.update(&val, now_ms) {
                        let ago = now_ms - start;
                        roo_streamer::mark_capture_song_start(std::time::Duration::from_millis(ago), clock.chosen);
                        tracing::info!(target: "live_audio", "Spotify song began {ago} ms ago, chosen: {}; reported {:?}", clock.chosen, PositionAnchor::parse(&val));
                    }
                }
                let _ = match parse_soloist_trace_line(&line) {
                    Some(SoloistEvent::NowPlaying(np)) => app.emit("spotify-connect:now-playing", np),
                    Some(SoloistEvent::Controls(c)) => app.emit("spotify-connect:controls", c),
                    Some(SoloistEvent::Position(ms)) => app.emit("spotify-connect:position", ms),
                    None => Ok(()),
                };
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
    let _online = crate::commands::net_activity::begin();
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
    // `None` ends the stream, so only an answer that says so may give it
    let val: serde_json::Value = serde_json::from_str(&res?).map_err(|e| e.to_string())?;
    if is_between_songs(&val) {
        return Err("Soloist 尚未提供歌曲資訊".to_string());
    }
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

fn check_soloist_ctl(command: &str, arg: Option<&str>) -> Result<(), String> {
    let valid = match (command, arg) {
        ("play" | "pause" | "next" | "prev" | "activate" | "deactivate" | "status", _) => true,
        ("seek", Some(ms)) => ms.parse::<u64>().is_ok(),
        ("volume", Some(v)) => v.parse::<u8>().is_ok_and(|v| v <= 100),
        ("shuffle", Some(v)) => matches!(v, "on" | "off"),
        ("repeat", Some(v)) => matches!(v, "off" | "context" | "track"),
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(format!("不支援的 Soloist 控制指令：{} {}", command, arg.unwrap_or_default()))
    }
}

#[tauri::command]
pub async fn spotify_connect_ctl(
    ctrl: State<'_, SpotifyConnectController>,
    command: String,
    arg: Option<String>,
) -> Result<String, String> {
    let cmd_clean = command.trim().to_ascii_lowercase();
    let arg_clean = arg.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    check_soloist_ctl(&cmd_clean, arg_clean.as_deref())?;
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
        assert_eq!(legacy.output_device_id, "");
    }

    #[test]
    fn test_other_settings_keep_the_chosen_output() {
        let prev: SpotifyConnectConfig = serde_json::from_str(
            r#"{"soloistPath":"a","apiKey":"k","enabled":true,"outputDeviceId":"{id}","outputDeviceName":"SPDIF"}"#,
        )
        .unwrap();
        let cfg = normalize_config("b".into(), "k2".into(), false).with_output_of(prev);
        assert_eq!((cfg.soloist_path.as_str(), cfg.api_key.as_str(), cfg.enabled), ("b", "k2", false));
        assert_eq!((cfg.output_device_id.as_str(), cfg.output_device_name.as_str()), ("{id}", "SPDIF"));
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
        assert_eq!(parse_soloist_trace_line(auth_inactive), Some(SoloistEvent::NowPlaying(None)));

        let playback = r#"1797256720451 {"type":"playback_state","status":"playing","is_active":true,"item":{"uri":"spotify:track:abc","decorations":{"identity":{"name":"Test Song"},"creators":[{"entity":{"decorations":{"identity":{"name":"Test Artist"}}}}],"parent":{"entity":{"decorations":{"identity":{"name":"Test Album"}}}},"visual_identity":{"cover":[{"url":"https://i.scdn.co/image/x","size":"xlarge"}]},"playback":{"duration_ms":200000}}},"position":{"position_ms":1200}}"#;
        let Some(SoloistEvent::NowPlaying(Some(parsed))) = parse_soloist_trace_line(playback) else {
            panic!("should emit playback_state with a track");
        };
        // soloist 2.0 does not report the quality
        assert_eq!((parsed.quality_tier.as_str(), parsed.source_bit_depth), ("", None));
        assert_eq!(parsed.title, "Test Song");
        assert_eq!(parsed.artist, "Test Artist");
        assert_eq!(parsed.album, "Test Album");
        assert_eq!(parsed.cover_url, "https://i.scdn.co/image/x");
        assert!(parsed.is_playing);
        assert_eq!(parsed.position_ms, 1200);
        assert_eq!(parsed.duration_ms, 200000);
    }

    #[test]
    fn test_parse_soloist_info_for_old_and_new_builds() {
        let old = parse_soloist_info(
            "soloist 2.0.0.24 build 1797012125 (20261211) (g9ed23c064a) (windows/x86_64)\r\n",
            "  -z, --cache-size <MB>  Max cache size\nAPI key commands:\n  setup-api-key  Read an API key",
        );
        assert_eq!(old.version, "2.0.0.24");
        assert_eq!(old.expires_at_ms, Some(1_804_788_125_000));
        assert!(old.cache_size && old.setup_api_key);
        assert!(!old.volume_normalization && !old.volume_passthrough && !old.audio_device);

        let new = parse_soloist_info(
            "soloist 2.1.0.1 build 1798000000",
            "--audio-device <device> --cache-size --volume-normalization <mode> --volume-passthrough setup-api-key",
        );
        assert!(new.audio_device);
        assert!(new.volume_normalization && new.volume_passthrough);

        // No answer: only the options that were always used
        let silent = parse_soloist_info("", "");
        assert_eq!(silent, SoloistInfo { cache_size: true, ..Default::default() });
    }

    #[test]
    fn test_parse_soloist_quality_controls_and_position() {
        let line = r#"1 {"type":"playback_state","status":"playing","is_active":true,"volume":42,"options":{"shuffle":true,"repeat":"context"},"audio_quality":{"tier":"lossless","source_bit_depth":16},"item":{"uri":"spotify:track:a","decorations":{"identity":{"name":"T"}}}}"#;
        let Some(SoloistEvent::NowPlaying(Some(np))) = parse_soloist_trace_line(line) else {
            panic!("should parse");
        };
        assert_eq!((np.quality_tier.as_str(), np.source_bit_depth), ("lossless", Some(16)));
        let controls = SpotifyControls {
            shuffle: Some(true),
            repeat: Some("context".to_string()),
            volume: Some(42),
        };
        assert_eq!(np.controls, controls);
        assert_eq!(serde_json::to_value(&np).unwrap()["shuffle"], true);

        assert_eq!(
            parse_soloist_trace_line(r#"2 {"type":"volume_changed","volume":7}"#),
            Some(SoloistEvent::Controls(SpotifyControls { volume: Some(7), ..Default::default() }))
        );
        assert_eq!(
            parse_soloist_trace_line(r#"3 {"type":"options_changed","options":{"shuffle":false,"repeat":"track"}}"#),
            Some(SoloistEvent::Controls(SpotifyControls {
                shuffle: Some(false),
                repeat: Some("track".to_string()),
                volume: None,
            }))
        );
        assert_eq!(
            parse_soloist_trace_line(r#"4 {"type":"position_sync","position":{"position_ms":900,"speed":1}}"#),
            Some(SoloistEvent::Position(900))
        );
    }

    #[test]
    fn test_song_clock_ignores_the_position_of_the_skipped_song() {
        let state = |uri: &str, pos: u64, ts: u64, speed: f64| {
            serde_json::json!({
                "type": "playback_state", "status": "playing", "is_active": true, "item": { "uri": uri },
                "position": { "position_ms": pos, "timestamp_ms": ts, "speed": speed }
            })
        };
        let sync = |pos: u64, ts: u64, speed: f64| {
            serde_json::json!({ "type": "position_sync", "position": { "position_ms": pos, "timestamp_ms": ts, "speed": speed } })
        };
        let playing_a = || {
            let mut c = SongClock::default();
            c.update(&state("a", 0, 1_000_000, 1.0), 1_000_000);
            assert_eq!(c.update(&sync(60_000, 1_060_000, 1.0), 1_060_000), None);
            c
        };

        // Skip at 90 s: the first event still has the old position, as an anchor or up to date
        for old in [state("b", 60_000, 1_060_000, 1.0), state("b", 90_000, 1_090_000, 1.0)] {
            let mut c = playing_a();
            assert_eq!(c.update(&old, 1_090_000), Some(1_090_000));
            assert_eq!(c.update(&sync(0, 1_090_100, 0.0), 1_090_100), None);
            // Sound begins after 900 ms of buffering
            assert_eq!(c.update(&sync(0, 1_090_900, 1.0), 1_090_900), Some(1_090_650));
            // The same position sent again says nothing new
            assert_eq!(c.update(&state("b", 0, 1_090_900, 1.0), 1_094_000), None);
        }

        // Natural end, reported 40 ms late
        let mut c = playing_a();
        assert_eq!(c.update(&state("b", 40, 1_200_040, 1.0), 1_200_040), Some(1_200_000));

        // An episode that goes on where it was left begins with the event
        let mut c = playing_a();
        assert_eq!(c.update(&state("e", 700_000, 1_090_000, 1.0), 1_090_000), Some(1_090_000));

        let mut c = playing_a();
        let changed = serde_json::json!({ "type": "track_changed", "item": { "uri": "b" } });
        assert_eq!(c.update(&changed, 1_090_000), Some(1_090_000));
        assert_eq!(c.update(&state("b", 60_000, 1_060_000, 1.0), 1_090_010), None);
    }

    #[test]
    fn test_song_clock_tells_a_chosen_song_from_the_next_one() {
        let song = |uri: &str, pos: u64, ts: u64| {
            serde_json::json!({
                "type": "playback_state", "status": "playing", "is_active": true,
                "item": { "uri": uri, "decorations": { "identity": { "name": uri }, "playback": { "duration_ms": 200_000 } } },
                "position": { "position_ms": pos, "timestamp_ms": ts, "speed": 1.0 }
            })
        };
        let mut c = SongClock::default();
        c.update(&song("a", 0, 1_000_000), 1_000_000);
        assert!(c.chosen, "the first song");
        c.update(&song("b", 0, 1_200_000), 1_200_000);
        assert!(!c.chosen, "after the end of the song before");
        c.update(&song("c", 0, 1_260_000), 1_260_000);
        assert!(c.chosen, "after a minute of 200 s");
        // A change that comes without details still knows the length from before
        let changed = serde_json::json!({ "type": "track_changed", "item": { "uri": "d" } });
        c.update(&changed, 1_459_000);
        assert!(!c.chosen);
        c.update(&song("e", 0, 1_470_000), 1_470_000);
        assert!(c.chosen, "nothing known about the song before");
    }

    #[test]
    fn test_missing_song_after_a_skip_does_not_end_the_stream() {
        let line = |status: &str, active: bool| {
            format!(r#"1 {{"type":"playback_state","status":"{status}","is_active":{active},"item":{{"uri":"","entity_type":"","decorations":{{}}}}}}"#)
        };
        assert_eq!(parse_soloist_trace_line(&line("buffering", true)), None);
        assert_eq!(parse_soloist_trace_line(&line("idle", true)), Some(SoloistEvent::NowPlaying(None)));
        assert_eq!(parse_soloist_trace_line(&line("buffering", false)), Some(SoloistEvent::NowPlaying(None)));
    }

    #[test]
    fn test_check_soloist_ctl_arguments() {
        for (cmd, arg) in [("volume", "100"), ("shuffle", "on"), ("repeat", "track"), ("seek", "1500")] {
            assert!(check_soloist_ctl(cmd, Some(arg)).is_ok(), "{cmd} {arg}");
            assert!(check_soloist_ctl(cmd, None).is_err(), "{cmd}");
        }
        assert!(check_soloist_ctl("play", None).is_ok());
        for (cmd, arg) in [("volume", "101"), ("volume", "-1"), ("shuffle", "1"), ("repeat", "one"), ("trace", "x")] {
            assert!(check_soloist_ctl(cmd, Some(arg)).is_err(), "{cmd} {arg}");
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_describe_soloist_exit_recognizes_expired_build() {
        use std::os::windows::process::ExitStatusExt;
        let stderr = Mutex::new(vec!["bad key".to_string()]);
        let status = std::process::ExitStatus::from_raw;
        assert_eq!(describe_soloist_exit(status(10), &stderr).0, "expired");
        let (kind, msg) = describe_soloist_exit(status(1), &stderr);
        assert_eq!(kind, "exited");
        assert!(msg.ends_with("：bad key"), "{msg}");
    }
}
