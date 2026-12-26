use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
pub use roo_dsp::StreamingHermiteResampler;
use roo_dsp::{
    LiveChunk, LiveFormat,
    DitherType, RealtimeDspConfig, RealtimeDspPipeline, StereoPcmDitherer, StereoTruePeakLimiter,
};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

#[cfg(target_os = "windows")]
use std::collections::HashMap;
#[cfg(target_os = "windows")]
use std::sync::{Condvar, Mutex};

#[cfg(target_os = "windows")]
use windows::core::{implement, Interface, HRESULT, PROPVARIANT, PWSTR};
#[cfg(target_os = "windows")]
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE, HWND, LPARAM};
#[cfg(target_os = "windows")]
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, ActivateAudioInterfaceAsync, AudioCategory_Media,
    AudioClientProperties, AudioSessionStateActive, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IAudioClient2, IAudioSessionControl2, IAudioSessionManager2,
    IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_EXCLUSIVE, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMOPTIONS_RAW, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, DEVICE_STATE_ACTIVE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, IAgileObject, IAgileObject_Impl, BLOB,
    CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcessId, GetCurrentThread, OpenProcess, QueryFullProcessImageNameW,
    SetThreadPriority, WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_TIME_CRITICAL,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Variant::VT_BLOB;
#[cfg(target_os = "windows")]
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible,
};

#[cfg(target_os = "windows")]
use crate::drift::{latest_buffered_ms, DriftControl};
#[cfg(target_os = "windows")]
use crate::probe::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, KSDATAFORMAT_SUBTYPE_PCM};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureAudioDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub is_loopback: bool,
    #[serde(default)]
    pub is_process_loopback: bool,
    #[serde(default)]
    pub process_id: Option<u32>,
    #[serde(default)]
    pub is_active: bool,
    pub sample_rate: u32,
    pub channels: u16,
    pub bits: u16,
}

/// `process:<pid>`, or `process:<pid>@<endpoint id>` for a process that plays to another endpoint
/// than the default one.
fn parse_process_loopback_pid(device_id: &str) -> Option<u32> {
    let rest = device_id.strip_prefix("process:")?;
    rest.split_once('@')
        .map_or(rest, |(pid, _)| pid)
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|&pid| pid > 0)
}

#[cfg(target_os = "windows")]
fn parse_process_loopback_endpoint(device_id: &str) -> Option<&str> {
    let (_, endpoint) = device_id.strip_prefix("process:")?.split_once('@')?;
    Some(endpoint).filter(|id| !id.is_empty())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioCaptureDspConfig {
    pub enabled: bool,
    pub target_rate: u32,
    pub filter_name: String,
    pub headroom_db: f64,
    pub dsd_mode: String,
    pub dsd_order: u8,
    #[serde(default)]
    pub dsd_48k: bool,
    #[serde(default)]
    pub pcm_bits: u16,
    #[serde(default)]
    pub exclusive: bool,
    #[serde(default)]
    pub radio_enhance: String,
    #[serde(default)]
    pub analog_mode: String,
    #[serde(default = "default_capture_analog_amount")]
    pub analog_amount: f64,
    #[serde(default)]
    pub analog_texture: bool,
    #[serde(default)]
    pub analog_core: Option<f64>,
    #[serde(default)]
    pub analog_harmonics: Option<f64>,
    #[serde(default)]
    pub analog_noise: Option<f64>,
    #[serde(default)]
    pub analog_wow: Option<f64>,
    #[serde(default)]
    pub analog_warmth: Option<f64>,
    #[serde(default)]
    pub analog_air: Option<f64>,
    /// Impulse response file for room correction
    #[serde(default)]
    pub ir_path: Option<String>,
    #[serde(default)]
    pub peq: Option<roo_dsp::LivePeqConfig>,
    #[serde(default)]
    pub crossfeed: Option<roo_dsp::LiveCrossfeedConfig>,
    #[serde(default)]
    pub extra: roo_dsp::LiveExtraConfig,
}

fn default_capture_analog_amount() -> f64 {
    0.65
}

impl Default for AudioCaptureDspConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            target_rate: 48000,
            filter_name: "gauss".to_string(),
            headroom_db: 0.0,
            dsd_mode: String::new(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            exclusive: false,
            radio_enhance: String::new(),
            analog_mode: String::new(),
            analog_amount: 0.65,
            analog_texture: false,
            analog_core: None,
            analog_harmonics: None,
            analog_noise: None,
            analog_wow: None,
            analog_warmth: None,
            analog_air: None,
            ir_path: None,
            peq: None,
            crossfeed: None,
            extra: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioCaptureStatus {
    pub running: bool,
    pub streaming: bool,
    pub device_id: String,
    pub device_name: String,
    pub is_loopback: bool,
    pub input_rate: u32,
    pub output_rate: u32,
    pub dsd_mode: String,
    pub dsd_rate: u32,
    pub stream_id: u64,
    pub local_ip: String,
}

impl Default for AudioCaptureStatus {
    fn default() -> Self {
        Self {
            running: false,
            streaming: false,
            device_id: String::new(),
            device_name: String::new(),
            is_loopback: false,
            input_rate: 48000,
            output_rate: 48000,
            dsd_mode: String::new(),
            dsd_rate: 0,
            stream_id: 0,
            local_ip: String::new(),
        }
    }
}

fn detect_local_lan_ip() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("192.168.1.1:80").is_ok() || sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip = addr.ip().to_string();
                if !ip.starts_with("127.") {
                    return ip;
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

/// Resamples arbitrary input sample rate to 44.1 kHz interleaved `i16` stereo for AirPlay RAOP
/// with 8x True-Peak (-0.5 dBTP) headroom limiting and 9th-order Shibata noise-shaping dither.
pub struct AirPlay44kResampler {
    inner: StreamingHermiteResampler,
    buf_l: Vec<f64>,
    buf_r: Vec<f64>,
    dither: StereoPcmDitherer,
    tp_limiter: StereoTruePeakLimiter,
}

impl AirPlay44kResampler {
    pub fn new(input_rate: u32) -> Self {
        Self {
            inner: StreamingHermiteResampler::new(input_rate, 44100),
            buf_l: Vec::with_capacity(2048),
            buf_r: Vec::with_capacity(2048),
            dither: StereoPcmDitherer::with_sample_rate(44_100.0),
            tp_limiter: StereoTruePeakLimiter::new(0.94406, 44_100.0),
        }
    }

    pub fn input_rate(&self) -> u32 {
        self.inner.in_rate()
    }

    pub fn process(&mut self, in_l: &[f64], in_r: &[f64], gain: f64) -> Vec<i16> {
        let n = in_l.len().min(in_r.len());
        if n == 0 {
            return Vec::new();
        }
        self.buf_l.clear();
        self.buf_r.clear();
        self.inner.process(&in_l[..n], &in_r[..n], &mut self.buf_l, &mut self.buf_r);
        if (gain - 1.0).abs() > 1e-12 {
            for s in self.buf_l.iter_mut() {
                *s *= gain;
            }
            for s in self.buf_r.iter_mut() {
                *s *= gain;
            }
        }
        self.tp_limiter.process_block(&mut self.buf_l, &mut self.buf_r);
        roo_dsp::vu_meter::feed_stereo(&self.buf_l, &self.buf_r);
        self.dither
            .quantize_16bit_interleaved_vec(&self.buf_l, &self.buf_r, DitherType::Shibata)
    }
}

impl From<&AudioCaptureDspConfig> for RealtimeDspConfig {
    fn from(cfg: &AudioCaptureDspConfig) -> Self {
        Self {
            enabled: cfg.enabled,
            target_rate: cfg.target_rate,
            filter_name: cfg.filter_name.clone(),
            headroom_db: cfg.headroom_db,
            dsd_mode: cfg.dsd_mode.clone(),
            dsd_order: cfg.dsd_order,
            dsd_48k: cfg.dsd_48k,
            pcm_bits: cfg.pcm_bits,
            radio_enhance: cfg.radio_enhance.clone(),
            analog_mode: cfg.analog_mode.clone(),
            analog_amount: cfg.analog_amount,
            analog_texture: cfg.analog_texture,
            analog_core: cfg.analog_core,
            analog_harmonics: cfg.analog_harmonics,
            analog_noise: cfg.analog_noise,
            analog_wow: cfg.analog_wow,
            analog_warmth: cfg.analog_warmth,
            analog_air: cfg.analog_air,
            ir: cfg
                .ir_path
                .clone()
                .filter(|p| !p.trim().is_empty())
                .map(|p| (p, roo_decoder::read_impulse_response as roo_dsp::IrReader)),
            peq: cfg.peq.clone(),
            crossfeed: cfg.crossfeed.clone(),
            extra: cfg.extra.clone(),
        }
    }
}

/// Moves from gain `from` to `to` over the block, so that a volume change makes no click.
fn apply_gain_ramp(left: &mut [f64], right: &mut [f64], from: f64, to: f64) {
    let step = (to - from) / left.len().max(1) as f64;
    for (i, (l, r)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
        let g = from + step * (i + 1) as f64;
        *l *= g;
        *r *= g;
    }
}

/// Real-time polyphase FIR upsampler + optional Sigma-Delta DSD modulator for arbitrary capture rates.
pub struct RealtimeCaptureDsp(RealtimeDspPipeline);

impl RealtimeCaptureDsp {
    pub fn compute_rates(input_rate: u32, cfg: &AudioCaptureDspConfig) -> (u32, u32, usize, bool) {
        RealtimeDspPipeline::compute_rates(input_rate, &RealtimeDspConfig::from(cfg))
    }

    pub fn new(input_rate: u32, cfg: &AudioCaptureDspConfig) -> Self {
        Self(RealtimeDspPipeline::new(input_rate, &RealtimeDspConfig::from(cfg)))
    }

    /// See [`RealtimeDspPipeline::switch_to`].
    pub fn switch_to(&mut self, new: Self) -> bool {
        self.0.switch_to(new.0)
    }

    pub fn input_rate(&self) -> u32 {
        self.0.input_rate()
    }

    pub fn output_rate(&self) -> u32 {
        self.0.output_rate()
    }

    pub fn dsd_rate(&self) -> u32 {
        self.0.dsd_rate()
    }

    pub fn pcm_bits(&self) -> u16 {
        self.0.pcm_bits()
    }

    pub fn headroom_gain(&self) -> f64 {
        self.0.headroom_gain()
    }

    pub fn set_dc_blocker(&mut self, enabled: bool) {
        self.0.set_dc_blocker(enabled);
    }

    pub fn dsd_order(&self) -> Option<u8> {
        self.0.dsd_order()
    }

    pub fn set_dsd_order(&mut self, order: u8) {
        self.0.set_dsd_order(order);
    }

    pub fn set_input_scaled(&mut self, scaled: bool) {
        self.0.set_input_scaled(scaled);
    }

    pub fn set_clock_drift_ppm(&mut self, ppm: f64) {
        self.0.set_clock_drift_ppm(ppm);
    }

    pub fn process_to_output(&mut self, in_l: &[f64], in_r: &[f64], volume_gain: f64) -> Vec<u8> {
        self.0.process_to_output(in_l, in_r, volume_gain)
    }

    /// See [`RealtimeDspPipeline::process_effects`].
    pub fn process_effects(&mut self, in_l: &[f64], in_r: &[f64]) -> (&[f64], &[f64]) {
        self.0.process_effects(in_l, in_r)
    }

    /// Output for the audio of the last `process_effects`.
    pub fn output_effects(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        self.0.output_effects_into(1.0, &mut out);
        out
    }
}

#[cfg(target_os = "windows")]
unsafe fn read_device_friendly_name(dev: &IMMDevice, fallback_id: &str) -> String {
    let Ok(store): Result<IPropertyStore, _> = dev.OpenPropertyStore(STGM_READ) else {
        return fallback_id.to_string();
    };
    let Ok(mut prop) = store.GetValue(&PKEY_Device_FriendlyName) else {
        return fallback_id.to_string();
    };
    let name = prop.to_string();
    let _ = PropVariantClear(&mut prop);
    if name.trim().is_empty() {
        fallback_id.to_string()
    } else {
        name
    }
}

#[cfg(target_os = "windows")]
unsafe fn read_device_mix_format_info(dev: &IMMDevice) -> (u32, u16, u16) {
    let Ok(client): Result<IAudioClient, _> = dev.Activate(CLSCTX_ALL, None) else {
        return (48000, 2, 32);
    };
    let Ok(fmt_ptr) = client.GetMixFormat() else {
        return (48000, 2, 32);
    };
    let fmt = &*fmt_ptr;
    let sr = fmt.nSamplesPerSec;
    let ch = fmt.nChannels;
    let bits = fmt.wBitsPerSample;
    CoTaskMemFree(Some(fmt_ptr as *const _));
    (sr, ch, bits)
}

/// Active playback endpoints
#[cfg(target_os = "windows")]
unsafe fn list_render_endpoints(enumerator: &IMMDeviceEnumerator) -> Vec<CaptureAudioDevice> {
    let mut devices = Vec::new();
    let default_render_id = enumerator
        .GetDefaultAudioEndpoint(eRender, eConsole)
        .ok()
        .and_then(|d| d.GetId().ok())
        .and_then(|p| p.to_string().ok())
        .unwrap_or_default();
    if let Ok(col) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) {
        let count = col.GetCount().unwrap_or(0);
        for i in 0..count {
            if let Ok(dev) = col.Item(i) {
                let id = dev
                    .GetId()
                    .ok()
                    .and_then(|p| p.to_string().ok())
                    .unwrap_or_default();
                if id.is_empty() {
                    continue;
                }
                let name = read_device_friendly_name(&dev, &id);
                let (sample_rate, channels, bits) = read_device_mix_format_info(&dev);
                devices.push(CaptureAudioDevice {
                    is_default: id == default_render_id,
                    id,
                    name,
                    is_loopback: true,
                    is_process_loopback: false,
                    process_id: None,
                    is_active: false,
                    sample_rate,
                    channels,
                    bits,
                });
            }
        }
    }
    devices
}

#[cfg(target_os = "windows")]
pub fn list_render_devices() -> Vec<CaptureAudioDevice> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map(|enumerator| list_render_endpoints(&enumerator))
            .unwrap_or_default()
    }
}

#[cfg(not(target_os = "windows"))]
pub fn list_render_devices() -> Vec<CaptureAudioDevice> {
    Vec::new()
}

#[cfg(target_os = "windows")]
unsafe fn active_render_device(enumerator: &IMMDeviceEnumerator, id: &str) -> Option<IMMDevice> {
    let dev = enumerator.GetDevice(&windows::core::HSTRING::from(id)).ok()?;
    (dev.GetState().ok()? == DEVICE_STATE_ACTIVE).then_some(dev)
}

/// Whether this playback endpoint is present and enabled.
#[cfg(target_os = "windows")]
pub fn is_render_device_active(id: &str) -> bool {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .is_ok_and(|enumerator: IMMDeviceEnumerator| active_render_device(&enumerator, id).is_some())
    }
}

/// Rate at which the audio engine runs the process: that of the endpoint it plays to.
#[cfg(target_os = "windows")]
unsafe fn process_loopback_rate(enumerator: &IMMDeviceEnumerator, device_id: &str) -> u32 {
    parse_process_loopback_endpoint(device_id)
        .and_then(|id| active_render_device(enumerator, id))
        .or_else(|| enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok())
        .map(|dev| read_device_mix_format_info(&dev).0)
        .unwrap_or(48000)
        .max(8000)
}

#[cfg(target_os = "windows")]
pub fn list_capture_devices() -> Vec<CaptureAudioDevice> {
    let mut devices = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(enumerator): Result<IMMDeviceEnumerator, _> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return devices;
        };

        let default_capture_id = enumerator
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .ok()
            .and_then(|d| d.GetId().ok())
            .and_then(|p| p.to_string().ok())
            .unwrap_or_default();

        // 1. Enumerate standard capture endpoints (VB-Cable Output, Line-In, Mic, etc.)
        if let Ok(col) = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) {
            let count = col.GetCount().unwrap_or(0);
            for i in 0..count {
                if let Ok(dev) = col.Item(i) {
                    let id = dev
                        .GetId()
                        .ok()
                        .and_then(|p| p.to_string().ok())
                        .unwrap_or_default();
                    if id.is_empty() {
                        continue;
                    }
                    let name = read_device_friendly_name(&dev, &id);
                    let (sample_rate, channels, bits) = read_device_mix_format_info(&dev);
                    devices.push(CaptureAudioDevice {
                        is_default: id == default_capture_id,
                        id,
                        name,
                        is_loopback: false,
                        is_process_loopback: false,
                        process_id: None,
                        is_active: false,
                        sample_rate,
                        channels,
                        bits,
                    });
                }
            }
        }

        // 2. Enumerate render endpoints usable as WASAPI loopback sources
        devices.extend(list_render_endpoints(&enumerator));

        // 3. Enumerate capturable audio processes (Windows 10 21H2+ / 11 Process Loopback)
        let default_render_rate = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .ok()
            .map(|dev| read_device_mix_format_info(&dev).0)
            .unwrap_or(48000);
        devices.extend(list_capturable_processes(&enumerator, default_render_rate));
    }
    devices
}

#[cfg(target_os = "windows")]
pub(crate) unsafe fn query_process_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
    let _ = CloseHandle(handle);
    if !ok || len == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    let file_name = std::path::Path::new(&full)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.trim().to_string())?;
    if file_name.is_empty() {
        None
    } else {
        Some(file_name)
    }
}

#[cfg(target_os = "windows")]
fn is_ignored_window_process(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "explorer"
            | "textinputhost"
            | "applicationframehost"
            | "shellexperiencehost"
            | "startmenuexperiencehost"
            | "searchhost"
            | "systemsettings"
            | "taskmgr"
            | "lockapp"
            | "audiodg"
            | "rooplayer"
    )
}

#[cfg(target_os = "windows")]
unsafe fn list_capturable_processes(
    enumerator: &IMMDeviceEnumerator,
    default_render_rate: u32,
) -> Vec<CaptureAudioDevice> {
    let current_pid = GetCurrentProcessId();
    // key: lowercase exe stem -> (pid, display_name, is_active_audio, has_audio_session)
    let mut map: HashMap<String, (u32, String, bool, bool)> = HashMap::new();

    // Pass 1: Active / inactive audio sessions from all render endpoints
    if let Ok(col) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) {
        let count = col.GetCount().unwrap_or(0);
        for i in 0..count {
            let Ok(dev) = col.Item(i) else { continue };
            let Ok(mgr): Result<IAudioSessionManager2, _> = dev.Activate(CLSCTX_ALL, None) else {
                continue;
            };
            let Ok(session_enum) = mgr.GetSessionEnumerator() else {
                continue;
            };
            let scount = session_enum.GetCount().unwrap_or(0);
            for j in 0..scount {
                let Ok(ctrl) = session_enum.GetSession(j) else {
                    continue;
                };
                let Ok(ctrl2): Result<IAudioSessionControl2, _> = ctrl.cast() else {
                    continue;
                };
                let pid = ctrl2.GetProcessId().unwrap_or(0);
                if pid == 0 || pid == current_pid {
                    continue;
                }
                let active = ctrl
                    .GetState()
                    .map(|s| s == AudioSessionStateActive)
                    .unwrap_or(false);
                let Some(name) = query_process_name(pid) else {
                    continue;
                };
                let key = name.to_ascii_lowercase();
                if key == "audiodg" || key == "rooplayer" {
                    continue;
                }
                match map.get_mut(&key) {
                    Some(entry) => {
                        if active && !entry.2 {
                            entry.0 = pid;
                            entry.2 = true;
                        }
                        entry.3 = true;
                    }
                    None => {
                        map.insert(key, (pid, name, active, true));
                    }
                }
            }
        }
    }

    // Pass 2: Visible windowed applications (so users can select players before pressing Play)
    let mut win_pids: Vec<u32> = Vec::new();
    unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if IsWindowVisible(hwnd).as_bool() && GetWindowTextLengthW(hwnd) > 0 {
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid > 0 {
                let vec = &mut *(lparam.0 as *mut Vec<u32>);
                vec.push(pid);
            }
        }
        BOOL(1)
    }
    let _ = EnumWindows(
        Some(enum_windows_cb),
        LPARAM(&mut win_pids as *mut Vec<u32> as isize),
    );
    win_pids.sort_unstable();
    win_pids.dedup();
    for pid in win_pids {
        if pid == current_pid {
            continue;
        }
        let Some(name) = query_process_name(pid) else {
            continue;
        };
        let key = name.to_ascii_lowercase();
        if is_ignored_window_process(&key) {
            continue;
        }
        map.entry(key).or_insert((pid, name, false, false));
    }

    let mut items: Vec<(u32, String, bool, bool)> = map.into_values().collect();
    items.sort_by(|a, b| {
        (!a.2, !a.3, a.1.to_ascii_lowercase()).cmp(&(!b.2, !b.3, b.1.to_ascii_lowercase()))
    });

    items
        .into_iter()
        .map(|(pid, name, is_active, _has_session)| CaptureAudioDevice {
            id: format!("process:{}", pid),
            name,
            is_default: false,
            is_loopback: true,
            is_process_loopback: true,
            process_id: Some(pid),
            is_active,
            sample_rate: default_render_rate.max(8000),
            channels: 2,
            bits: 32,
        })
        .collect()
}

#[cfg(target_os = "windows")]
#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct ProcessLoopbackActivationHandler {
    signal: Arc<(Mutex<bool>, Condvar)>,
}

#[cfg(target_os = "windows")]
impl IAgileObject_Impl for ProcessLoopbackActivationHandler_Impl {}

#[cfg(target_os = "windows")]
impl IActivateAudioInterfaceCompletionHandler_Impl for ProcessLoopbackActivationHandler_Impl {
    fn ActivateCompleted(
        &self,
        _activateoperation: Option<&IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let (lock, cvar) = &*self.signal;
        if let Ok(mut done) = lock.lock() {
            *done = true;
            cvar.notify_all();
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
unsafe fn activate_process_loopback_client(pid: u32) -> Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    #[repr(C)]
    struct RawBlobPropVariant {
        vt: u16,
        w_reserved1: u16,
        w_reserved2: u16,
        w_reserved3: u16,
        blob: BLOB,
    }
    let raw_prop = RawBlobPropVariant {
        vt: VT_BLOB.0,
        w_reserved1: 0,
        w_reserved2: 0,
        w_reserved3: 0,
        blob: BLOB {
            cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: &mut params as *mut _ as *mut u8,
        },
    };

    let signal = Arc::new((Mutex::new(false), Condvar::new()));
    let handler: IActivateAudioInterfaceCompletionHandler = ProcessLoopbackActivationHandler {
        signal: signal.clone(),
    }
    .into();

    let op = ActivateAudioInterfaceAsync(
        VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
        &IAudioClient::IID,
        Some(&raw_prop as *const RawBlobPropVariant as *const PROPVARIANT),
        &handler,
    )
    .map_err(|e| {
        anyhow::anyhow!(
            "啟動應用程式音訊擷取失敗（需 Windows 10 21H2 / Windows 11 以上）: {}",
            e
        )
    })?;

    let (lock, cvar) = &*signal;
    let guard = lock.lock().unwrap();
    let (guard, timeout_res) = cvar
        .wait_timeout_while(guard, Duration::from_secs(5), |done| !*done)
        .unwrap();
    if !*guard || timeout_res.timed_out() {
        anyhow::bail!("等待應用程式音訊擷取初始化逾時 (PID {})", pid);
    }
    drop(guard);

    let mut activate_hr = HRESULT(0);
    let mut activated_iface = None;
    op.GetActivateResult(&mut activate_hr, &mut activated_iface)
        .map_err(|e| anyhow::anyhow!("取得應用程式音訊擷取結果失敗: {}", e))?;
    activate_hr
        .ok()
        .map_err(|e| anyhow::anyhow!("應用程式音訊擷取啟用失敗 (PID {}): {}", pid, e))?;
    let iface = activated_iface
        .ok_or_else(|| anyhow::anyhow!("應用程式音訊擷取未回傳 IAudioClient (PID {})", pid))?;
    let client: IAudioClient = iface
        .cast()
        .map_err(|e| anyhow::anyhow!("轉換 IAudioClient 失敗: {}", e))?;
    Ok(client)
}

#[cfg(not(target_os = "windows"))]
pub fn list_capture_devices() -> Vec<CaptureAudioDevice> {
    Vec::new()
}

#[derive(Clone)]
pub struct AudioCaptureController {
    pcm_tx: broadcast::Sender<LiveChunk>,
    airplay_tx: broadcast::Sender<Vec<i16>>,
    output_rate: Arc<AtomicU32>,
    dsd_rate: Arc<AtomicU32>,
    pcm_bits: Arc<AtomicU16>,
    stream_id: Arc<AtomicU64>,
    running: Arc<AtomicBool>,
    dsp_config: Arc<RwLock<AudioCaptureDspConfig>>,
    dsp_gen: Arc<AtomicU64>,
    /// Bits of the `f64` volume gain applied to the captured audio
    gain: Arc<AtomicU64>,
    status: Arc<RwLock<AudioCaptureStatus>>,
    worker: Arc<std::sync::Mutex<Option<thread::JoinHandle<()>>>>,
}

impl Default for AudioCaptureController {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioCaptureController {
    pub fn new() -> Self {
        let (pcm_tx, _) = broadcast::channel(512);
        let (airplay_tx, _) = broadcast::channel(512);
        Self {
            pcm_tx,
            airplay_tx,
            output_rate: Arc::new(AtomicU32::new(48000)),
            dsd_rate: Arc::new(AtomicU32::new(0)),
            pcm_bits: Arc::new(AtomicU16::new(24)),
            stream_id: Arc::new(AtomicU64::new(0)),
            running: Arc::new(AtomicBool::new(false)),
            dsp_config: Arc::new(RwLock::new(AudioCaptureDspConfig::default())),
            dsp_gen: Arc::new(AtomicU64::new(0)),
            gain: Arc::new(AtomicU64::new(1.0f64.to_bits())),
            status: Arc::new(RwLock::new(AudioCaptureStatus::default())),
            worker: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    pub fn pcm_sender(&self) -> broadcast::Sender<LiveChunk> {
        self.pcm_tx.clone()
    }

    pub fn airplay_sender(&self) -> broadcast::Sender<Vec<i16>> {
        self.airplay_tx.clone()
    }

    pub fn output_rate_atomic(&self) -> Arc<AtomicU32> {
        self.output_rate.clone()
    }

    pub fn dsd_rate_atomic(&self) -> Arc<AtomicU32> {
        self.dsd_rate.clone()
    }

    pub fn pcm_bits_atomic(&self) -> Arc<AtomicU16> {
        self.pcm_bits.clone()
    }

    /// Volume of the running capture; every start goes back to 1.0, which leaves samples untouched.
    pub fn set_gain(&self, gain: f64) {
        let gain = if gain.is_finite() { gain.clamp(0.0, 1.0) } else { 1.0 };
        self.gain.store(gain.to_bits(), Ordering::Release);
    }

    pub fn status(&self) -> AudioCaptureStatus {
        self.status.read().unwrap().clone()
    }

    pub fn update_dsp_config(&self, cfg: AudioCaptureDspConfig) -> AudioCaptureStatus {
        *self.dsp_config.write().unwrap() = cfg.clone();
        self.dsp_gen.fetch_add(1, Ordering::AcqRel);
        let in_rate = self.status.read().unwrap().input_rate.max(8000);
        let (out_rate, dsd_rate, _, _) = RealtimeCaptureDsp::compute_rates(in_rate, &cfg);
        let eff_bits = if cfg.pcm_bits == 32 && dsd_rate == 0 { 32 } else { 24 };
        self.output_rate.store(out_rate, Ordering::Release);
        self.dsd_rate.store(dsd_rate, Ordering::Release);
        self.pcm_bits.store(eff_bits, Ordering::Release);
        {
            let mut st = self.status.write().unwrap();
            st.output_rate = out_rate;
            st.dsd_rate = dsd_rate;
            st.dsd_mode = if dsd_rate > 0 { cfg.dsd_mode } else { String::new() };
        }
        self.status()
    }

    pub fn stop(&self) -> AudioCaptureStatus {
        self.running.store(false, Ordering::Release);
        if let Ok(mut guard) = self.worker.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
                // Ends the players' streams, which would otherwise stay open without data
                let _ = self.pcm_tx.send(LiveChunk::default());
            }
        }
        {
            let mut st = self.status.write().unwrap();
            st.running = false;
            st.streaming = false;
        }
        self.status()
    }

    #[cfg(target_os = "windows")]
    pub fn start(
        &self,
        device_id: String,
        is_loopback: bool,
        dsp_config: Option<AudioCaptureDspConfig>,
    ) -> Result<AudioCaptureStatus> {
        self.stop();

        if let Some(cfg) = dsp_config {
            *self.dsp_config.write().unwrap() = cfg;
        }

        // Probe format synchronously on caller thread so UI gets immediate rate & validation errors
        let (dev_id, dev_name, input_rate) = probe_capture_endpoint(&device_id, is_loopback)?;
        let cfg_snapshot = self.dsp_config.read().unwrap().clone();
        let (out_rate, dsd_rate, _, _) = RealtimeCaptureDsp::compute_rates(input_rate, &cfg_snapshot);
        let sid = self.stream_id.fetch_add(1, Ordering::AcqRel) + 1;
        let local_ip = detect_local_lan_ip();
        let eff_bits = if cfg_snapshot.pcm_bits == 32 && dsd_rate == 0 {
            32
        } else {
            24
        };

        self.output_rate.store(out_rate, Ordering::Release);
        self.dsd_rate.store(dsd_rate, Ordering::Release);
        self.pcm_bits.store(eff_bits, Ordering::Release);
        self.set_gain(1.0);
        self.running.store(true, Ordering::Release);
        self.dsp_gen.fetch_add(1, Ordering::AcqRel);

        {
            let mut st = self.status.write().unwrap();
            st.running = true;
            st.streaming = true;
            st.device_id = dev_id.clone();
            st.device_name = dev_name.clone();
            st.is_loopback = is_loopback;
            st.input_rate = input_rate;
            st.output_rate = out_rate;
            st.dsd_mode = if dsd_rate > 0 {
                cfg_snapshot.dsd_mode.clone()
            } else {
                String::new()
            };
            st.dsd_rate = dsd_rate;
            st.stream_id = sid;
            st.local_ip = local_ip;
        }
        tracing::info!("[Capture] {dev_name} ({dev_id}): {input_rate} Hz in, {} Hz out, {eff_bits} bit", if dsd_rate > 0 { dsd_rate } else { out_rate });

        let running_flag = self.running.clone();
        let pcm_tx = self.pcm_tx.clone();
        let airplay_tx = self.airplay_tx.clone();
        let dsp_cfg_arc = self.dsp_config.clone();
        let dsp_gen_arc = self.dsp_gen.clone();
        let gain_arc = self.gain.clone();
        let out_rate_arc = self.output_rate.clone();
        let dsd_rate_arc = self.dsd_rate.clone();
        let pcm_bits_arc = self.pcm_bits.clone();
        let status_arc = self.status.clone();

        let join_handle = thread::spawn(move || {
            if let Err(err) = run_wasapi_capture_loop(
                &dev_id,
                is_loopback,
                running_flag.clone(),
                pcm_tx,
                airplay_tx,
                dsp_cfg_arc,
                dsp_gen_arc,
                gain_arc,
                out_rate_arc,
                dsd_rate_arc,
                pcm_bits_arc,
            ) {
                tracing::warn!("Audio capture loop terminated with error: {}", err);
            }
            running_flag.store(false, Ordering::Release);
            if let Ok(mut st) = status_arc.write() {
                st.running = false;
                st.streaming = false;
            }
        });

        *self.worker.lock().unwrap() = Some(join_handle);
        Ok(self.status())
    }

    #[cfg(not(target_os = "windows"))]
    pub fn start(
        &self,
        _device_id: String,
        _is_loopback: bool,
        _dsp_config: Option<AudioCaptureDspConfig>,
    ) -> Result<AudioCaptureStatus> {
        anyhow::bail!("外部音訊輸入擷取目前僅支援 Windows WASAPI")
    }
}

#[cfg(target_os = "windows")]
fn resolve_imm_device(
    enumerator: &IMMDeviceEnumerator,
    device_id: &str,
    is_loopback: bool,
) -> Result<IMMDevice> {
    if !device_id.trim().is_empty() {
        let h_id: windows::core::HSTRING = device_id.into();
        if let Ok(dev) = unsafe { enumerator.GetDevice(&h_id) } {
            return Ok(dev);
        }
    }
    let flow = if is_loopback { eRender } else { eCapture };
    let dev = unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) }
        .map_err(|e| anyhow::anyhow!("找不到音訊擷取裝置: {}", e))?;
    Ok(dev)
}

#[cfg(target_os = "windows")]
fn probe_capture_endpoint(device_id: &str, is_loopback: bool) -> Result<(String, String, u32)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| anyhow::anyhow!("無法建立 WASAPI 裝置列舉器: {}", e))?;
        if let Some(pid) = parse_process_loopback_pid(device_id) {
            let proc_name = query_process_name(pid)
                .ok_or_else(|| anyhow::anyhow!("找不到目標應用程式 (PID {})，可能已關閉", pid))?;
            // Verify Windows supports process loopback activation for this PID right away
            let _test_client = activate_process_loopback_client(pid)?;
            let rate = process_loopback_rate(&enumerator, device_id);
            return Ok((
                device_id.to_string(),
                format!("{} (PID {})", proc_name, pid),
                rate,
            ));
        }
        let dev = resolve_imm_device(&enumerator, device_id, is_loopback)?;
        let resolved_id = dev
            .GetId()
            .ok()
            .and_then(|p| p.to_string().ok())
            .unwrap_or_else(|| device_id.to_string());
        let name = read_device_friendly_name(&dev, &resolved_id);
        let client: IAudioClient = dev
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| anyhow::anyhow!("無法啟用音訊裝置 {}: {}", name, e))?;
        let fmt_ptr = client
            .GetMixFormat()
            .map_err(|e| anyhow::anyhow!("讀取音訊裝置格式失敗: {}", e))?;
        let rate = (*fmt_ptr).nSamplesPerSec.max(8000);
        CoTaskMemFree(Some(fmt_ptr as *const _));
        Ok((resolved_id, name, rate))
    }
}

#[cfg(target_os = "windows")]
#[derive(Clone, Copy)]
pub(crate) enum WasapiSampleFormat {
    Float32,
    Pcm16,
    Pcm24In32,
    Pcm24Packed,
    Pcm32,
}

#[cfg(target_os = "windows")]
pub(crate) unsafe fn detect_wasapi_sample_format(fmt_ptr: *const WAVEFORMATEX) -> WasapiSampleFormat {
    let wf = &*fmt_ptr;
    if wf.wFormatTag == 3 {
        return WasapiSampleFormat::Float32;
    }
    if wf.wFormatTag == 0xFFFE && wf.cbSize >= 22 {
        let ext = &*(fmt_ptr as *const WAVEFORMATEXTENSIBLE);
        let sub_fmt = std::ptr::addr_of!(ext.SubFormat).read_unaligned();
        if sub_fmt == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
            return WasapiSampleFormat::Float32;
        }
        if sub_fmt == KSDATAFORMAT_SUBTYPE_PCM {
            if wf.wBitsPerSample == 32 {
                let valid = std::ptr::addr_of!(ext.Samples.wValidBitsPerSample).read_unaligned();
                if valid == 24 {
                    return WasapiSampleFormat::Pcm24In32;
                }
                return WasapiSampleFormat::Pcm32;
            } else if wf.wBitsPerSample == 24 {
                return WasapiSampleFormat::Pcm24Packed;
            }
        }
    }
    match wf.wBitsPerSample {
        16 => WasapiSampleFormat::Pcm16,
        24 => WasapiSampleFormat::Pcm24Packed,
        32 => WasapiSampleFormat::Pcm32,
        _ => WasapiSampleFormat::Pcm16,
    }
}

#[cfg(target_os = "windows")]
pub(crate) unsafe fn decode_wasapi_packet_to_stereo_f64(
    data_ptr: *const u8,
    num_frames: u32,
    channels: usize,
    block_align: usize,
    sample_fmt: WasapiSampleFormat,
    silent: bool,
    out_l: &mut Vec<f64>,
    out_r: &mut Vec<f64>,
) {
    let nf = num_frames as usize;
    if nf == 0 {
        return;
    }
    out_l.reserve(nf);
    out_r.reserve(nf);
    if silent || data_ptr.is_null() {
        let target_len = out_l.len() + nf;
        out_l.resize(target_len, 0.0);
        out_r.resize(target_len, 0.0);
        return;
    }
    let ch = channels.max(1);
    let raw = std::slice::from_raw_parts(data_ptr, nf * block_align);
    let bps = match sample_fmt {
        WasapiSampleFormat::Float32 | WasapiSampleFormat::Pcm32 | WasapiSampleFormat::Pcm24In32 => 4,
        WasapiSampleFormat::Pcm24Packed => 3,
        WasapiSampleFormat::Pcm16 => 2,
    };

    let has_stereo = ch >= 2 && (2 * bps) <= block_align;
    match sample_fmt {
        WasapiSampleFormat::Float32 => {
            if has_stereo {
                for f in 0..nf {
                    let b = f * block_align;
                    out_l.push(f32::from_le_bytes([raw[b], raw[b + 1], raw[b + 2], raw[b + 3]]) as f64);
                    out_r.push(f32::from_le_bytes([raw[b + 4], raw[b + 5], raw[b + 6], raw[b + 7]]) as f64);
                }
            } else {
                for f in 0..nf {
                    let b = f * block_align;
                    let s = f32::from_le_bytes([raw[b], raw[b + 1], raw[b + 2], raw[b + 3]]) as f64;
                    out_l.push(s);
                    out_r.push(s);
                }
            }
        }
        WasapiSampleFormat::Pcm16 => {
            const INV_16: f64 = 1.0 / 32768.0;
            for f in 0..nf {
                let b = f * block_align;
                let sl = i16::from_le_bytes([raw[b], raw[b + 1]]) as f64 * INV_16;
                let sr = if has_stereo {
                    i16::from_le_bytes([raw[b + 2], raw[b + 3]]) as f64 * INV_16
                } else {
                    sl
                };
                out_l.push(sl);
                out_r.push(sr);
            }
        }
        WasapiSampleFormat::Pcm24Packed => {
            const INV_24: f64 = 1.0 / 8_388_608.0;
            for f in 0..nf {
                let b = f * block_align;
                let sl = ((raw[b] as i32) | ((raw[b + 1] as i32) << 8) | ((raw[b + 2] as i8 as i32) << 16)) as f64 * INV_24;
                let sr = if has_stereo {
                    ((raw[b + 3] as i32) | ((raw[b + 4] as i32) << 8) | ((raw[b + 5] as i8 as i32) << 16)) as f64 * INV_24
                } else {
                    sl
                };
                out_l.push(sl);
                out_r.push(sr);
            }
        }
        WasapiSampleFormat::Pcm24In32 => {
            const INV_24: f64 = 1.0 / 8_388_608.0;
            for f in 0..nf {
                let b = f * block_align;
                let sl = (i32::from_le_bytes([raw[b], raw[b + 1], raw[b + 2], raw[b + 3]]) >> 8) as f64 * INV_24;
                let sr = if has_stereo {
                    (i32::from_le_bytes([raw[b + 4], raw[b + 5], raw[b + 6], raw[b + 7]]) >> 8) as f64 * INV_24
                } else {
                    sl
                };
                out_l.push(sl);
                out_r.push(sr);
            }
        }
        WasapiSampleFormat::Pcm32 => {
            const INV_32: f64 = 1.0 / 2_147_483_648.0;
            for f in 0..nf {
                let b = f * block_align;
                let sl = i32::from_le_bytes([raw[b], raw[b + 1], raw[b + 2], raw[b + 3]]) as f64 * INV_32;
                let sr = if has_stereo {
                    i32::from_le_bytes([raw[b + 4], raw[b + 5], raw[b + 6], raw[b + 7]]) as f64 * INV_32
                } else {
                    sl
                };
                out_l.push(sl);
                out_r.push(sr);
            }
        }
    }
}

#[cfg(target_os = "windows")]
unsafe fn try_enable_raw_capture(client: &IAudioClient) {
    if let Ok(client2) = client.cast::<IAudioClient2>() {
        let props = AudioClientProperties {
            cbSize: std::mem::size_of::<AudioClientProperties>() as u32,
            bIsOffload: BOOL(0),
            eCategory: AudioCategory_Media,
            Options: AUDCLNT_STREAMOPTIONS_RAW,
        };
        if let Err(e) = client2.SetClientProperties(&props) {
            eprintln!("[wasapi_capture] IAudioClient2 RAW mode unsupported: {:?}", e);
        }
    }
}

#[cfg(target_os = "windows")]
unsafe fn try_init_exclusive_capture(
    dev: &IMMDevice,
    in_rate: u32,
    mix_fmt: *const WAVEFORMATEX,
) -> Option<(IAudioClient, usize, usize, WasapiSampleFormat, HANDLE)> {
    let probe_client: IAudioClient = dev.Activate(CLSCTX_ALL, None).ok()?;
    let mut default_period: i64 = 0;
    let mut min_period: i64 = 0;
    let _ = probe_client.GetDevicePeriod(Some(&mut default_period), Some(&mut min_period));
    let hns = if default_period > 0 { default_period } else { 100_000 };

    // Candidate 1: 32-bit stereo PCM; Candidate 2: 24-in-32 stereo PCM; Candidate 3: mix format
    let build_wf = |vbits: u16| -> WAVEFORMATEXTENSIBLE {
        let mut wf = WAVEFORMATEXTENSIBLE::default();
        wf.Format.wFormatTag = 0xFFFE;
        wf.Format.nChannels = 2;
        wf.Format.nSamplesPerSec = in_rate;
        wf.Format.wBitsPerSample = 32;
        wf.Format.nBlockAlign = 8;
        wf.Format.nAvgBytesPerSec = in_rate.saturating_mul(8);
        wf.Format.cbSize = 22;
        wf.Samples.wValidBitsPerSample = vbits;
        wf.dwChannelMask = 0x3;
        wf.SubFormat = KSDATAFORMAT_SUBTYPE_PCM;
        wf
    };

    let wf32 = build_wf(32);
    let wf24 = build_wf(24);
    let candidates: [(*const WAVEFORMATEX, usize, usize, WasapiSampleFormat); 3] = [
        (&wf32 as *const _ as *const WAVEFORMATEX, 2, 8, WasapiSampleFormat::Pcm32),
        (&wf24 as *const _ as *const WAVEFORMATEX, 2, 8, WasapiSampleFormat::Pcm24In32),
        (
            mix_fmt,
            (*mix_fmt).nChannels as usize,
            (*mix_fmt).nBlockAlign as usize,
            detect_wasapi_sample_format(mix_fmt),
        ),
    ];

    for (fmt, ch, align, sfmt) in candidates {
        let Ok(mut client): Result<IAudioClient, _> = dev.Activate(CLSCTX_ALL, None) else {
            continue;
        };
        let mut res = client.Initialize(
            AUDCLNT_SHAREMODE_EXCLUSIVE,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            hns,
            hns,
            fmt,
            None,
        );
        if let Err(ref e) = res {
            // Handle AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED (0x88890019) per WASAPI spec
            if e.code() == windows::core::HRESULT(0x88890019u32 as i32) {
                if let Ok(frames) = client.GetBufferSize() {
                    let aligned_hns = ((frames as i64 * 10_000_000) + (in_rate as i64 / 2)) / in_rate as i64;
                    if let Ok(c2) = dev.Activate::<IAudioClient>(CLSCTX_ALL, None) {
                        client = c2;
                        res = client.Initialize(
                            AUDCLNT_SHAREMODE_EXCLUSIVE,
                            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                            aligned_hns,
                            aligned_hns,
                            fmt,
                            None,
                        );
                    }
                }
            }
        }
        if res.is_ok() {
            if let Ok(ev) = CreateEventW(None, false, false, None) {
                if client.SetEventHandle(ev).is_ok() {
                    return Some((client, ch, align, sfmt, ev));
                }
                let _ = CloseHandle(ev);
            }
        }
    }
    None
}

#[cfg(target_os = "windows")]
#[allow(clippy::too_many_arguments)]
fn run_wasapi_capture_loop(
    device_id: &str,
    is_loopback: bool,
    running: Arc<AtomicBool>,
    pcm_tx: broadcast::Sender<LiveChunk>,
    airplay_tx: broadcast::Sender<Vec<i16>>,
    dsp_cfg_arc: Arc<RwLock<AudioCaptureDspConfig>>,
    dsp_gen_arc: Arc<AtomicU64>,
    gain_arc: Arc<AtomicU64>,
    out_rate_arc: Arc<AtomicU32>,
    dsd_rate_arc: Arc<AtomicU32>,
    pcm_bits_arc: Arc<AtomicU16>,
) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _mmcss_guard = crate::mmcss::MmcssGuard::enter_pro_audio();
        crate::mmcss::pin_current_thread_off_core0(0);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        const CAPTURE_BUF_HNS: i64 = 2_000_000; // 200ms shared buffer
        let mut capture_event: Option<HANDLE> = None;

        let (client, in_rate, channels, block_align, sample_fmt, init_res) =
            if let Some(pid) = parse_process_loopback_pid(device_id) {
                let rate = process_loopback_rate(&enumerator, device_id);
                let mut wf = WAVEFORMATEX::default();
                wf.wFormatTag = 3; // WAVE_FORMAT_IEEE_FLOAT
                wf.nChannels = 2;
                wf.nSamplesPerSec = rate;
                wf.wBitsPerSample = 32;
                wf.nBlockAlign = 8;
                wf.nAvgBytesPerSec = rate.saturating_mul(8);
                wf.cbSize = 0;

                let proc_client = activate_process_loopback_client(pid)?;
                let ev_init = (|| -> Result<HANDLE> {
                    proc_client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                        CAPTURE_BUF_HNS,
                        0,
                        &wf as *const WAVEFORMATEX,
                        None,
                    )?;
                    let ev = CreateEventW(None, false, false, None)?;
                    if let Err(e) = proc_client.SetEventHandle(ev) {
                        let _ = CloseHandle(ev);
                        return Err(e.into());
                    }
                    Ok(ev)
                })();

                let (final_client, res) = match ev_init {
                    Ok(ev) => {
                        capture_event = Some(ev);
                        (proc_client, Ok(()))
                    }
                    Err(_) => {
                        let fallback_client = activate_process_loopback_client(pid)?;
                        let r = fallback_client
                            .Initialize(
                                AUDCLNT_SHAREMODE_SHARED,
                                AUDCLNT_STREAMFLAGS_LOOPBACK,
                                CAPTURE_BUF_HNS,
                                0,
                                &wf as *const WAVEFORMATEX,
                                None,
                            )
                            .map_err(Into::into);
                        (fallback_client, r)
                    }
                };
                (
                    final_client,
                    rate,
                    2usize,
                    8usize,
                    WasapiSampleFormat::Float32,
                    res,
                )
            } else {
                let dev = resolve_imm_device(&enumerator, device_id, is_loopback)?;
                let mut client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
                if !is_loopback {
                    try_enable_raw_capture(&client);
                }
                let fmt_ptr = client.GetMixFormat()?;
                let wf = &*fmt_ptr;
                let in_rate = wf.nSamplesPerSec.max(8000);
                let mut channels = wf.nChannels as usize;
                let mut block_align = wf.nBlockAlign as usize;
                let mut sample_fmt = detect_wasapi_sample_format(fmt_ptr);

                let want_exclusive =
                    !is_loopback && dsp_cfg_arc.read().map(|c| c.exclusive).unwrap_or(false);

                let init_res: Result<()> = if is_loopback {
                    // Windows forbids combining AUDCLNT_STREAMFLAGS_LOOPBACK with EVENTCALLBACK
                    client
                        .Initialize(
                            AUDCLNT_SHAREMODE_SHARED,
                            AUDCLNT_STREAMFLAGS_LOOPBACK,
                            CAPTURE_BUF_HNS,
                            0,
                            fmt_ptr,
                            None,
                        )
                        .map_err(Into::into)
                } else if let Some((ex_client, ex_ch, ex_align, ex_sfmt, ex_ev)) =
                    if want_exclusive {
                        try_init_exclusive_capture(&dev, in_rate, fmt_ptr)
                    } else {
                        None
                    }
                {
                    client = ex_client;
                    channels = ex_ch;
                    block_align = ex_align;
                    sample_fmt = ex_sfmt;
                    capture_event = Some(ex_ev);
                    Ok(())
                } else {
                    let ev_init = (|| -> Result<HANDLE> {
                        client.Initialize(
                            AUDCLNT_SHAREMODE_SHARED,
                            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                            CAPTURE_BUF_HNS,
                            0,
                            fmt_ptr,
                            None,
                        )?;
                        let ev = CreateEventW(None, false, false, None)?;
                        if let Err(e) = client.SetEventHandle(ev) {
                            let _ = CloseHandle(ev);
                            return Err(e.into());
                        }
                        Ok(ev)
                    })();

                    match ev_init {
                        Ok(ev) => {
                            capture_event = Some(ev);
                            Ok(())
                        }
                        Err(_) => {
                            // Fallback to polling shared capture when a driver rejects EVENTCALLBACK
                            client = dev.Activate(CLSCTX_ALL, None)?;
                            if !is_loopback {
                                try_enable_raw_capture(&client);
                            }
                            client
                                .Initialize(
                                    AUDCLNT_SHAREMODE_SHARED,
                                    0,
                                    CAPTURE_BUF_HNS,
                                    0,
                                    fmt_ptr,
                                    None,
                                )
                                .map_err(Into::into)
                        }
                    }
                };

                CoTaskMemFree(Some(fmt_ptr as *const _));
                (client, in_rate, channels, block_align, sample_fmt, init_res)
            };

        if let Err(e) = init_res {
            if let Some(ev) = capture_event {
                let _ = CloseHandle(ev);
            }
            return Err(e);
        }

        let capture_client: IAudioCaptureClient = match client.GetService() {
            Ok(cc) => cc,
            Err(e) => {
                if let Some(ev) = capture_event {
                    let _ = CloseHandle(ev);
                }
                return Err(e.into());
            }
        };
        if let Err(e) = client.Start() {
            if let Some(ev) = capture_event {
                let _ = CloseHandle(ev);
            }
            return Err(e.into());
        }

        let backlog = Arc::new(AtomicU64::new(0));
        let (block_tx, block_rx) = std::sync::mpsc::channel();
        let dsp_thread = {
            let worker = CaptureDspWorker {
                in_rate,
                is_loopback,
                running: running.clone(),
                pcm_tx: pcm_tx.clone(),
                airplay_tx: airplay_tx.clone(),
                dsp_cfg: dsp_cfg_arc,
                dsp_gen: dsp_gen_arc,
                gain: gain_arc,
                out_rate: out_rate_arc,
                dsd_rate: dsd_rate_arc,
                pcm_bits: pcm_bits_arc,
                backlog: backlog.clone(),
            };
            thread::Builder::new()
                .name("roo-capture-dsp".to_string())
                .spawn(move || worker.run(block_rx))
        };
        let dsp_thread = match dsp_thread {
            Ok(h) => h,
            Err(e) => {
                let _ = client.Stop();
                if let Some(ev) = capture_event {
                    let _ = CloseHandle(ev);
                }
                return Err(e.into());
            }
        };

        let mut first_packet = true;
        let mut lost = 0u32;
        let mut lost_logged_at: Option<Instant> = None;
        while running.load(Ordering::Relaxed) && !dsp_thread.is_finished() {
            let mut in_l = Vec::new();
            let mut in_r = Vec::new();
            let has_subscribers = pcm_tx.receiver_count() > 0 || airplay_tx.receiver_count() > 0;
            loop {
                let pkt_len = capture_client.GetNextPacketSize().unwrap_or(0);
                if pkt_len == 0 {
                    break;
                }
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames: u32 = 0;
                let mut buf_flags: u32 = 0;
                if capture_client
                    .GetBuffer(&mut data_ptr, &mut num_frames, &mut buf_flags, None, None)
                    .is_err()
                {
                    break;
                }
                // The first packet always counts as one
                if !std::mem::take(&mut first_packet)
                    && buf_flags & (AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32) != 0
                {
                    lost += 1;
                }

                if has_subscribers {
                    let is_silent = (buf_flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0;
                    decode_wasapi_packet_to_stereo_f64(
                        data_ptr,
                        num_frames,
                        channels,
                        block_align,
                        sample_fmt,
                        is_silent,
                        &mut in_l,
                        &mut in_r,
                    );
                }
                let _ = capture_client.ReleaseBuffer(num_frames);
            }

            if lost > 0 && lost_logged_at.map_or(true, |t| t.elapsed() >= Duration::from_secs(10)) {
                tracing::warn!("Windows reported {lost} gaps in the captured audio");
                lost = 0;
                lost_logged_at = Some(Instant::now());
            }

            if !in_l.is_empty() {
                backlog.fetch_add(in_l.len() as u64, Ordering::AcqRel);
                if block_tx.send((in_l, in_r)).is_err() {
                    break;
                }
            }

            if let Some(ev) = capture_event {
                let _ = WaitForSingleObject(ev, 20);
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }

        let _ = client.Stop();
        if let Some(ev) = capture_event {
            let _ = CloseHandle(ev);
        }
        drop(block_tx);
        if dsp_thread.join().is_err() {
            anyhow::bail!("capture DSP thread panicked");
        }
    }
    Ok(())
}

/// Audio waiting for the DSP at which a lighter DSD modulator takes over.
const LIGHTER_AT_MS: u64 = 300;
/// Audio waiting for the DSP at which the backlog is dropped.
const DROP_AT_MS: u64 = 1500;
const CAUGHT_UP_MS: u64 = 60;
const LIGHTER_HOLD: Duration = Duration::from_secs(60);
const LIGHTER_DSD_ORDER: u8 = 5;

#[derive(Debug, PartialEq)]
enum LoadAction {
    None,
    UseLighter,
    UseChosen,
    Drop,
}

/// Decides what to do when the computer cannot process live audio as fast as it arrives.
struct LoadGuard {
    lighter_since: Option<Instant>,
    hold: Duration,
}

impl LoadGuard {
    fn new() -> Self {
        Self { lighter_since: None, hold: LIGHTER_HOLD }
    }

    fn update(&mut self, backlog_ms: u64, can_go_lighter: bool, now: Instant) -> LoadAction {
        if backlog_ms >= DROP_AT_MS {
            return LoadAction::Drop;
        }
        match self.lighter_since {
            None if can_go_lighter && backlog_ms >= LIGHTER_AT_MS => {
                self.lighter_since = Some(now);
                LoadAction::UseLighter
            }
            Some(since) if backlog_ms <= CAUGHT_UP_MS && now.duration_since(since) >= self.hold => {
                self.lighter_since = None;
                // Falling behind again means that the load is no passing one
                self.hold = (self.hold * 2).min(LIGHTER_HOLD * 32);
                LoadAction::UseChosen
            }
            _ => LoadAction::None,
        }
    }
}

type CapturedBlock = (Vec<f64>, Vec<f64>);

/// Processes captured audio away from the capture thread, so that a slow moment only delays the
/// output. In the capture thread it would overflow the 200 ms device buffer and lose audio.
#[cfg(target_os = "windows")]
struct CaptureDspWorker {
    in_rate: u32,
    is_loopback: bool,
    running: Arc<AtomicBool>,
    pcm_tx: broadcast::Sender<LiveChunk>,
    airplay_tx: broadcast::Sender<Vec<i16>>,
    dsp_cfg: Arc<RwLock<AudioCaptureDspConfig>>,
    dsp_gen: Arc<AtomicU64>,
    gain: Arc<AtomicU64>,
    out_rate: Arc<AtomicU32>,
    dsd_rate: Arc<AtomicU32>,
    pcm_bits: Arc<AtomicU16>,
    /// Captured frames that have not been processed yet
    backlog: Arc<AtomicU64>,
}

#[cfg(target_os = "windows")]
fn live_format(dsp: &RealtimeCaptureDsp) -> LiveFormat {
    LiveFormat { rate: dsp.output_rate(), dsd_rate: dsp.dsd_rate(), bits: dsp.pcm_bits() }
}

#[cfg(target_os = "windows")]
impl CaptureDspWorker {
    fn build_dsp(&self) -> RealtimeCaptureDsp {
        let cfg = self.dsp_cfg.read().unwrap().clone();
        let mut dsp = RealtimeCaptureDsp::new(self.in_rate, &cfg);
        dsp.set_dc_blocker(!self.is_loopback);
        self.out_rate.store(dsp.output_rate(), Ordering::Release);
        self.dsd_rate.store(dsp.dsd_rate(), Ordering::Release);
        self.pcm_bits.store(dsp.pcm_bits(), Ordering::Release);
        dsp
    }

    fn run(self, blocks: std::sync::mpsc::Receiver<CapturedBlock>) {
        // Not pinned and not under MMCSS, which caps the CPU share of a thread: heavy DSD modes need
        // most of a core. Helper threads take over this priority.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        }
        let mut last_gen = self.dsp_gen.load(Ordering::Acquire);
        let mut dsp = self.build_dsp();
        let mut chosen_order = dsp.dsd_order();
        // Lazy-init AirPlay 44.1 kHz resampler only when an AirPlay subscriber is actually connected
        let mut airplay_resampler: Option<AirPlay44kResampler> = None;

        let keepalive_frames = (self.in_rate as usize / 50).max(64); // 20ms keepalive
        let silence = vec![0.0f64; keepalive_frames];
        let merge_frames = self.in_rate as usize / 25;
        let idle_threshold = if self.is_loopback {
            Duration::from_millis(150)
        } else {
            Duration::from_millis(250)
        };
        let mut last_audio_at = Instant::now();
        let mut last_keepalive_at = Instant::now();
        let mut idle_mode = false;
        let mut gain = f64::from_bits(self.gain.load(Ordering::Acquire));
        let mut drift = DriftControl::default();
        let mut last_drift_at = Instant::now();
        let mut load = LoadGuard::new();
        let mut fade_in = false;

        while self.running.load(Ordering::Relaxed) {
            let cur_gen = self.dsp_gen.load(Ordering::Acquire);
            if cur_gen != last_gen {
                last_gen = cur_gen;
                let continued = dsp.switch_to(self.build_dsp());
                chosen_order = dsp.dsd_order();
                load = LoadGuard::new();
                if !continued {
                    if let Some(ppm) = drift.trim_ppm(false) {
                        dsp.set_clock_drift_ppm(ppm);
                    }
                }
            }

            match blocks.recv_timeout(Duration::from_millis(10)) {
                Ok((mut in_l, mut in_r)) => {
                    while in_l.len() < merge_frames {
                        let Ok((l, r)) = blocks.try_recv() else { break };
                        in_l.extend_from_slice(&l);
                        in_r.extend_from_slice(&r);
                    }
                    let waiting = self
                        .backlog
                        .fetch_sub(in_l.len() as u64, Ordering::AcqRel)
                        .saturating_sub(in_l.len() as u64);

                    // One such sample would stay in the recursive filters forever
                    for s in in_l.iter_mut().chain(in_r.iter_mut()).filter(|s| !s.is_finite()) {
                        *s = 0.0;
                    }

                    last_audio_at = Instant::now();
                    idle_mode = false;
                    let since_drift = last_drift_at.elapsed();
                    if since_drift >= Duration::from_secs(1) {
                        last_drift_at = Instant::now();
                        drift.update(latest_buffered_ms(), since_drift.as_secs_f64().min(2.0));
                    }
                    let quiet = in_l.iter().chain(&in_r).all(|s| s.abs() < 1e-4);
                    if let Some(ppm) = drift.trim_ppm(quiet) {
                        dsp.set_clock_drift_ppm(ppm);
                    }

                    let mut fade_out = false;
                    let waiting_ms = waiting * 1000 / self.in_rate as u64;
                    let can_go_lighter = chosen_order.is_some_and(|o| o != LIGHTER_DSD_ORDER);
                    match load.update(waiting_ms, can_go_lighter, Instant::now()) {
                        LoadAction::None => {}
                        LoadAction::UseLighter => {
                            tracing::warn!("Live DSP is {waiting_ms} ms behind; using a lighter DSD modulator");
                            dsp.set_dsd_order(LIGHTER_DSD_ORDER);
                        }
                        LoadAction::UseChosen => {
                            if let Some(order) = chosen_order {
                                dsp.set_dsd_order(order);
                            }
                        }
                        LoadAction::Drop => {
                            tracing::warn!("Live DSP is {waiting_ms} ms behind; dropping the backlog");
                            while let Ok((l, _)) = blocks.try_recv() {
                                self.backlog.fetch_sub(l.len() as u64, Ordering::AcqRel);
                            }
                            fade_out = true;
                        }
                    }

                    let next_gain = f64::from_bits(self.gain.load(Ordering::Acquire));
                    let from = if std::mem::take(&mut fade_in) { 0.0 } else { gain };
                    let to = if fade_out { 0.0 } else { next_gain };
                    let scaled = from != 1.0 || to != 1.0;
                    dsp.set_input_scaled(scaled);
                    if scaled {
                        apply_gain_ramp(&mut in_l, &mut in_r, from, to);
                    }
                    gain = next_gain;
                    fade_in = fade_out;

                    let to_airplay = self.airplay_tx.receiver_count() > 0;
                    let to_player = self.pcm_tx.receiver_count() > 0;
                    if to_airplay || to_player {
                        let headroom = dsp.headroom_gain();
                        let (l, r) = dsp.process_effects(&in_l, &in_r);
                        if to_airplay {
                            let i16_samples = airplay_resampler
                                .get_or_insert_with(|| AirPlay44kResampler::new(self.in_rate))
                                .process(l, r, headroom);
                            if !i16_samples.is_empty() {
                                let _ = self.airplay_tx.send(i16_samples);
                            }
                        }
                    }
                    if to_player {
                        let out_bytes = dsp.output_effects();
                        if !out_bytes.is_empty() {
                            let _ = self.pcm_tx.send(LiveChunk { format: live_format(&dsp), data: out_bytes });
                        }
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if self.pcm_tx.receiver_count() == 0 && self.airplay_tx.receiver_count() == 0 {
                        continue;
                    }
                    if !idle_mode && last_audio_at.elapsed() >= idle_threshold {
                        idle_mode = true;
                        last_keepalive_at = last_audio_at;
                    }
                    if last_keepalive_at.elapsed() > Duration::from_secs(1) {
                        last_keepalive_at = Instant::now();
                    }
                    // As much silence as time has passed, or the player's buffer runs dry in a pause
                    while idle_mode && last_keepalive_at.elapsed() >= Duration::from_millis(20) {
                        last_keepalive_at += Duration::from_millis(20);
                        if self.pcm_tx.receiver_count() > 0 {
                            if dsp.dsd_rate() > 0 {
                                let out_bytes = dsp.process_to_output(&silence, &silence, 1.0);
                                if !out_bytes.is_empty() {
                                    let _ = self.pcm_tx.send(LiveChunk { format: live_format(&dsp), data: out_bytes });
                                }
                            } else {
                                let out_frames = (dsp.output_rate() as usize / 50).max(64);
                                let bpf = if dsp.pcm_bits() == 32 { 8 } else { 6 };
                                let _ = self.pcm_tx.send(LiveChunk { format: live_format(&dsp), data: vec![0u8; out_frames * bpf] });
                            }
                        }
                        if self.airplay_tx.receiver_count() > 0 {
                            // 20ms of stereo 44.1 kHz silence (882 frames * 2 channels = 1764 i16 zeros)
                            let _ = self.airplay_tx.send(vec![0i16; 1764]);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_load_guard_goes_lighter_then_back_and_drops_last() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let mut g = LoadGuard::new();
        assert_eq!(g.update(200, true, at(0)), LoadAction::None);
        assert_eq!(g.update(300, true, at(1)), LoadAction::UseLighter);
        assert_eq!(g.update(400, true, at(2)), LoadAction::None);
        assert_eq!(g.update(0, true, at(30)), LoadAction::None);
        assert_eq!(g.update(0, true, at(61)), LoadAction::UseChosen);
        assert_eq!(g.update(300, true, at(62)), LoadAction::UseLighter);
        assert_eq!(g.update(0, true, at(130)), LoadAction::None);
        assert_eq!(g.update(0, true, at(182)), LoadAction::UseChosen);
        assert_eq!(g.update(400, false, at(183)), LoadAction::None);
        assert_eq!(g.update(1500, false, at(184)), LoadAction::Drop);
    }

    /// A backlog below the limit gets processed completely, in whole DSF blocks.
    #[cfg(target_os = "windows")]
    #[test]
    fn test_capture_worker_catches_up_without_losing_audio() {
        let ctrl = AudioCaptureController::new();
        let cfg = AudioCaptureDspConfig {
            enabled: true,
            dsd_mode: "dsd64".to_string(),
            dsd_order: 75,
            ..Default::default()
        };
        *ctrl.dsp_config.write().unwrap() = cfg;
        ctrl.running.store(true, Ordering::Release);
        let backlog = Arc::new(AtomicU64::new(0));
        let mut out = ctrl.pcm_tx.subscribe();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = CaptureDspWorker {
            in_rate: 48_000,
            is_loopback: true,
            running: ctrl.running.clone(),
            pcm_tx: ctrl.pcm_tx.clone(),
            airplay_tx: ctrl.airplay_tx.clone(),
            dsp_cfg: ctrl.dsp_config.clone(),
            dsp_gen: ctrl.dsp_gen.clone(),
            gain: ctrl.gain.clone(),
            out_rate: ctrl.output_rate.clone(),
            dsd_rate: ctrl.dsd_rate.clone(),
            pcm_bits: ctrl.pcm_bits.clone(),
            backlog: backlog.clone(),
        };
        // All at once: 1 s of audio, as after a long stall
        for k in 0..100 {
            let l: Vec<f64> = (0..480).map(|i| 0.3 * ((k * 480 + i) as f64 * 0.05).sin()).collect();
            backlog.fetch_add(480, Ordering::AcqRel);
            tx.send((l.clone(), l)).unwrap();
        }
        drop(tx);
        worker.run(rx);
        assert_eq!(backlog.load(Ordering::Acquire), 0);
        assert_eq!(ctrl.dsd_rate.load(Ordering::Acquire), 2_822_400);
        let mut bytes = 0;
        while let Ok(chunk) = out.try_recv() {
            assert_eq!(chunk.format.dsd_rate, 2_822_400);
            assert!(chunk.data.len() % 8192 == 0 && !chunk.data.is_empty());
            bytes += chunk.data.len();
        }
        let secs = bytes as f64 * 4.0 / 2_822_400.0;
        assert!((0.95..=1.0).contains(&secs), "{secs} s of output");
    }

    #[test]
    fn test_gain_ramp_reaches_target_without_steps() {
        let (mut l, mut r) = (vec![1.0; 480], vec![-1.0; 480]);
        apply_gain_ramp(&mut l, &mut r, 1.0, 0.25);
        assert!(l.windows(2).all(|w| (w[1] - w[0]).abs() < 0.002));
        assert!((l[479] - 0.25).abs() < 1e-12 && (r[479] + 0.25).abs() < 1e-12);
    }

    #[test]
    fn test_scaled_input_is_dithered_and_unity_is_bit_exact() {
        let mut dsp = RealtimeCaptureDsp::new(48_000, &AudioCaptureDspConfig::default());
        let sample = 1000.0 / 8_388_608.0;
        let block = vec![sample; 4800];
        let exact = dsp.process_to_output(&block, &block, 1.0);
        assert_eq!(&exact[exact.len() - 6..], &[0xE8, 0x03, 0, 0xE8, 0x03, 0]);
        dsp.set_input_scaled(true);
        let scaled = dsp.process_to_output(&block, &block, 1.0);
        assert!(scaled[scaled.len() - 600..].chunks(6).any(|f| f[0] != 0xE8));
    }

    #[test]
    fn test_realtime_capture_dsp_48k_to_192k_pcm() {
        let cfg = AudioCaptureDspConfig {
            enabled: true,
            target_rate: 192_000,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: String::new(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            exclusive: false,
            ..Default::default()
        };
        let mut dsp = RealtimeCaptureDsp::new(48_000, &cfg);
        assert_eq!(dsp.input_rate(), 48_000);
        assert_eq!(dsp.output_rate(), 192_000);
        assert_eq!(dsp.dsd_rate(), 0);

        let in_l = vec![0.25f64; 480];
        let in_r = vec![-0.25f64; 480];
        let out = dsp.process_to_output(&in_l, &in_r, 1.0);
        // 480 input frames * 4x = 1920 frames * 6 bytes/frame (24-bit stereo)
        assert_eq!(out.len(), 1920 * 6);
    }

    #[test]
    fn test_realtime_capture_dsp_44k1_to_176k4_pcm() {
        let cfg = AudioCaptureDspConfig {
            enabled: true,
            target_rate: 176_400,
            filter_name: "precise".to_string(),
            headroom_db: -3.0,
            dsd_mode: String::new(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            exclusive: false,
            ..Default::default()
        };
        let mut dsp = RealtimeCaptureDsp::new(44_100, &cfg);
        assert_eq!(dsp.output_rate(), 176_400);
        let in_l = vec![0.1f64; 441];
        let in_r = vec![0.1f64; 441];
        let out = dsp.process_to_output(&in_l, &in_r, 1.0);
        assert_eq!(out.len(), 441 * 4 * 6);
    }

    #[test]
    fn test_realtime_capture_dsp_48k_to_dsd64() {
        let cfg = AudioCaptureDspConfig {
            enabled: true,
            target_rate: 352_800,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: "dsd64".to_string(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            exclusive: false,
            ..Default::default()
        };
        let mut dsp = RealtimeCaptureDsp::new(48_000, &cfg);
        assert_eq!(dsp.output_rate(), 352_800);
        assert_eq!(dsp.dsd_rate(), 2_822_400);

        let mut total_bytes = 0usize;
        for _ in 0..15 {
            let in_l = vec![0.2f64; 480];
            let in_r = vec![-0.2f64; 480];
            let out = dsp.process_to_output(&in_l, &in_r, 1.0);
            assert_eq!(out.len() % 8192, 0);
            total_bytes += out.len();
        }
        assert!(total_bytes >= 8192, "expected at least one packed DSF block");
    }

    #[test]
    fn test_capture_effects_reach_player_and_airplay() {
        let old = r#"{"enabled":false,"targetRate":44100,"filterName":"gauss-long","headroomDb":0,"dsdMode":"","dsdOrder":5,"dsd48k":false,"pcmBits":24,"exclusive":false}"#;
        let new = r#"{"enabled":false,"targetRate":44100,"filterName":"gauss-long","headroomDb":0,"dsdMode":"","dsdOrder":5,"dsd48k":false,"pcmBits":24,"exclusive":false,"extra":{"dither":"none","dacBits":0,"declip":false,"loudnessDb":0,"balanceDb":6}}"#;
        let run = |json: &str| {
            let mut dsp = RealtimeCaptureDsp::new(48_000, &serde_json::from_str(json).unwrap());
            let x: Vec<f64> = (0..48_000).map(|i| 0.25 * (i as f64 * 0.05).sin()).collect();
            let headroom = dsp.headroom_gain();
            let (l, r) = dsp.process_effects(&x, &x);
            let airplay = AirPlay44kResampler::new(48_000).process(l, r, headroom);
            let pcm = dsp.output_effects();
            let peak = |v: &mut dyn Iterator<Item = f64>| v.fold(0.0f64, |m, s| m.max(s.abs()));
            (
                peak(&mut airplay.iter().step_by(2).map(|&s| s as f64 / 32_768.0)),
                peak(&mut pcm.chunks_exact(6).map(|f| (i32::from_le_bytes([0, f[0], f[1], f[2]]) >> 8) as f64 / 8_388_608.0)),
            )
        };
        let (plain, balanced) = (run(old), run(new));
        assert!((plain.0 - 0.25).abs() < 0.002 && (plain.1 - 0.25).abs() < 1e-6, "{plain:?}");
        assert!((balanced.0 / plain.0 - 0.501).abs() < 0.01 && (balanced.1 / plain.1 - 0.501).abs() < 1e-3, "{balanced:?}");
    }

    #[test]
    fn test_airplay_44k_resampler_48k_ratio() {
        let mut rs = AirPlay44kResampler::new(48_000);
        let in_l = vec![0.1f64; 4800];
        let in_r = vec![-0.1f64; 4800];
        let out = rs.process(&in_l, &in_r, 1.0);
        let frames = out.len() / 2;
        assert!(
            frames >= 4390 && frames <= 4420,
            "expected ~4410 frames from 4800 @ 48kHz, got {}",
            frames
        );
    }

    #[test]
    fn test_airplay_44k_resampler_true_peak_and_shibata() {
        let mut rs = AirPlay44kResampler::new(48_000);
        // Feed >0 dBFS sine wave so True-Peak protection must scale down cleanly to -0.5 dBTP (~30935 i16)
        let n = 4800usize;
        let mut in_l = Vec::with_capacity(n);
        let mut in_r = Vec::with_capacity(n);
        for i in 0..n {
            let ph = 2.0 * std::f64::consts::PI * 997.0 * (i as f64) / 48_000.0;
            in_l.push(1.2 * ph.sin());
            in_r.push(-1.2 * ph.sin());
        }
        let out = rs.process(&in_l, &in_r, 1.0);
        assert!(out.len() > 8000);
        let peak_i16 = out.iter().map(|&s| (s as i32).abs()).max().unwrap_or(0);
        assert!(
            peak_i16 <= 31_500 && peak_i16 >= 29_000,
            "expected True-Peak clamped peak near 30935 (-0.5 dBTP), got {}",
            peak_i16
        );
    }

    #[test]
    fn test_parse_process_loopback_pid() {
        assert_eq!(parse_process_loopback_pid("process:1234"), Some(1234));
        assert_eq!(parse_process_loopback_pid("process: 42 "), Some(42));
        assert_eq!(parse_process_loopback_pid("process:0"), None);
        let elsewhere = "process:1234@{0.0.0.00000000}.{guid}";
        assert_eq!(parse_process_loopback_pid(elsewhere), Some(1234));
        #[cfg(target_os = "windows")]
        {
            assert_eq!(parse_process_loopback_endpoint(elsewhere), Some("{0.0.0.00000000}.{guid}"));
            assert_eq!(parse_process_loopback_endpoint("process:1234"), None);
        }
        assert_eq!(parse_process_loopback_pid("process:abc"), None);
        assert_eq!(parse_process_loopback_pid("{0.0.1.00000000}.{guid}"), None);
    }
}
