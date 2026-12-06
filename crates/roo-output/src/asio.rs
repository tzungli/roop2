use std::collections::VecDeque;
use std::ffi::c_void;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use serde::{Deserialize, Serialize};

use crate::probe::{ProbeResult, SupportedFormat};
use crate::wasapi_exclusive::ExclusiveStartOptions;

#[cfg(target_os = "windows")]
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use roo_dsp::live_bridge::{try_open_local_url, LiveByteReader};

#[cfg(target_os = "windows")]
use windows::core::{GUID, HRESULT, PCWSTR, PWSTR};
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::ERROR_SUCCESS;
#[cfg(target_os = "windows")]
use windows::Win32::System::Com::{
    CLSIDFromString, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
    KEY_READ, KEY_WOW64_64KEY, REG_NONE, REG_SZ,
};
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};

pub const ASIO_ST_INT16_LSB: i32 = 16;
pub const ASIO_ST_INT24_LSB: i32 = 17;
pub const ASIO_ST_INT32_LSB: i32 = 18;
pub const ASIO_ST_FLOAT32_LSB: i32 = 19;
pub const ASIO_ST_FLOAT64_LSB: i32 = 20;
pub const ASIO_ST_INT32_LSB24: i32 = 23;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsioDeviceInfo {
    pub id: String,
    pub name: String,
    pub clsid: String,
}

#[repr(C)]
pub struct AsioBufferInfo {
    pub is_input: i32,
    pub channel_num: i32,
    pub buffers: [*mut c_void; 2],
}

#[repr(C)]
pub struct AsioChannelInfo {
    pub channel: i32,
    pub is_input: i32,
    pub is_active: i32,
    pub channel_group: i32,
    pub sample_type: i32,
    pub name: [u8; 32],
}

#[repr(C)]
pub struct AsioCallbacks {
    pub buffer_switch: unsafe extern "C" fn(double_buffer_index: i32, direct_process: i32),
    pub sample_rate_did_change: unsafe extern "C" fn(s_rate: f64),
    pub asio_message:
        unsafe extern "C" fn(selector: i32, value: i32, message: *mut c_void, opt: *mut f64) -> i32,
    pub buffer_switch_time_info: unsafe extern "C" fn(
        params: *mut c_void,
        double_buffer_index: i32,
        direct_process: i32,
    ) -> *mut c_void,
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct IAsioVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    init: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    get_driver_name: unsafe extern "system" fn(*mut c_void, *mut u8),
    get_driver_version: unsafe extern "system" fn(*mut c_void) -> i32,
    get_error_message: unsafe extern "system" fn(*mut c_void, *mut u8),
    start: unsafe extern "system" fn(*mut c_void) -> i32,
    stop: unsafe extern "system" fn(*mut c_void) -> i32,
    get_channels: unsafe extern "system" fn(*mut c_void, *mut i32, *mut i32) -> i32,
    get_latencies: unsafe extern "system" fn(*mut c_void, *mut i32, *mut i32) -> i32,
    get_buffer_size:
        unsafe extern "system" fn(*mut c_void, *mut i32, *mut i32, *mut i32, *mut i32) -> i32,
    can_sample_rate: unsafe extern "system" fn(*mut c_void, f64) -> i32,
    get_sample_rate: unsafe extern "system" fn(*mut c_void, *mut f64) -> i32,
    set_sample_rate: unsafe extern "system" fn(*mut c_void, f64) -> i32,
    get_clock_sources: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i32) -> i32,
    set_clock_source: unsafe extern "system" fn(*mut c_void, i32) -> i32,
    get_sample_position: unsafe extern "system" fn(*mut c_void, *mut i64, *mut i64) -> i32,
    get_channel_info: unsafe extern "system" fn(*mut c_void, *mut AsioChannelInfo) -> i32,
    create_buffers:
        unsafe extern "system" fn(*mut c_void, *mut AsioBufferInfo, i32, i32, *mut AsioCallbacks) -> i32,
    dispose_buffers: unsafe extern "system" fn(*mut c_void) -> i32,
    control_panel: unsafe extern "system" fn(*mut c_void) -> i32,
    future: unsafe extern "system" fn(*mut c_void, i32, *mut c_void) -> i32,
    output_ready: unsafe extern "system" fn(*mut c_void) -> i32,
}

#[cfg(target_os = "windows")]
static ASIO_DRIVER_LOCK: Mutex<()> = Mutex::new(());

#[cfg(target_os = "windows")]
#[link(name = "ole32")]
extern "system" {
    fn CoCreateInstance(
        rclsid: *const GUID,
        p_unk_outer: *mut c_void,
        dw_cls_context: u32,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HRESULT;
}

#[inline(always)]
pub(crate) fn bytes_per_sample_for_type(sample_type: i32) -> usize {
    match sample_type {
        ASIO_ST_INT16_LSB => 2,
        ASIO_ST_INT24_LSB => 3,
        ASIO_ST_FLOAT64_LSB => 8,
        _ => 4,
    }
}

#[inline(always)]
pub(crate) fn bits_for_sample_type(sample_type: i32) -> u16 {
    match sample_type {
        ASIO_ST_INT16_LSB => 16,
        ASIO_ST_INT24_LSB | ASIO_ST_INT32_LSB | ASIO_ST_INT32_LSB24 => 24,
        ASIO_ST_FLOAT32_LSB | ASIO_ST_FLOAT64_LSB => 32,
        _ => 24,
    }
}

/// Convert interleaved 24-bit LE stereo PCM frames (`6 bytes/frame`) into a single non-interleaved
/// ASIO channel buffer according to the driver's negotiated `ASIOSampleType`.
///
/// `channel_offset` is `0` for Left (`bytes 0..3`) or `3` for Right (`bytes 3..6`).
///
/// # Safety
/// `dst` must be valid and writable for `frames * bytes_per_sample_for_type(sample_type)` bytes.
pub(crate) unsafe fn pack_pcm24_to_asio_channel(
    src_stereo_24: &[u8],
    frames: usize,
    channel_offset: usize,
    sample_type: i32,
    dst: *mut u8,
) {
    let available = src_stereo_24.len() / 6;
    let count = frames.min(available);
    match sample_type {
        ASIO_ST_INT16_LSB => {
            for i in 0..count {
                let s = i * 6 + channel_offset;
                let d = i * 2;
                *dst.add(d) = src_stereo_24[s + 1];
                *dst.add(d + 1) = src_stereo_24[s + 2];
            }
            if count < frames {
                std::ptr::write_bytes(dst.add(count * 2), 0, (frames - count) * 2);
            }
        }
        ASIO_ST_INT24_LSB => {
            for i in 0..count {
                let s = i * 6 + channel_offset;
                let d = i * 3;
                *dst.add(d) = src_stereo_24[s];
                *dst.add(d + 1) = src_stereo_24[s + 1];
                *dst.add(d + 2) = src_stereo_24[s + 2];
            }
            if count < frames {
                std::ptr::write_bytes(dst.add(count * 3), 0, (frames - count) * 3);
            }
        }
        ASIO_ST_INT32_LSB => {
            for i in 0..count {
                let s = i * 6 + channel_offset;
                let d = i * 4;
                *dst.add(d) = 0;
                *dst.add(d + 1) = src_stereo_24[s];
                *dst.add(d + 2) = src_stereo_24[s + 1];
                *dst.add(d + 3) = src_stereo_24[s + 2];
            }
            if count < frames {
                std::ptr::write_bytes(dst.add(count * 4), 0, (frames - count) * 4);
            }
        }
        ASIO_ST_INT32_LSB24 => {
            for i in 0..count {
                let s = i * 6 + channel_offset;
                let d = i * 4;
                let b0 = src_stereo_24[s];
                let b1 = src_stereo_24[s + 1];
                let b2 = src_stereo_24[s + 2];
                let sign = if (b2 & 0x80) != 0 { 0xFF } else { 0x00 };
                *dst.add(d) = b0;
                *dst.add(d + 1) = b1;
                *dst.add(d + 2) = b2;
                *dst.add(d + 3) = sign;
            }
            if count < frames {
                std::ptr::write_bytes(dst.add(count * 4), 0, (frames - count) * 4);
            }
        }
        ASIO_ST_FLOAT32_LSB => {
            const INV_24: f32 = 1.0 / 8_388_608.0;
            for i in 0..count {
                let s = i * 6 + channel_offset;
                let raw = (src_stereo_24[s] as i32)
                    | ((src_stereo_24[s + 1] as i32) << 8)
                    | ((src_stereo_24[s + 2] as i32) << 16);
                let s24 = (raw << 8) >> 8;
                let bytes = ((s24 as f32) * INV_24).to_le_bytes();
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.add(i * 4), 4);
            }
            if count < frames {
                std::ptr::write_bytes(dst.add(count * 4), 0, (frames - count) * 4);
            }
        }
        ASIO_ST_FLOAT64_LSB => {
            const INV_24: f64 = 1.0 / 8_388_608.0;
            for i in 0..count {
                let s = i * 6 + channel_offset;
                let raw = (src_stereo_24[s] as i32)
                    | ((src_stereo_24[s + 1] as i32) << 8)
                    | ((src_stereo_24[s + 2] as i32) << 16);
                let s24 = (raw << 8) >> 8;
                let bytes = ((s24 as f64) * INV_24).to_le_bytes();
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.add(i * 8), 8);
            }
            if count < frames {
                std::ptr::write_bytes(dst.add(count * 8), 0, (frames - count) * 8);
            }
        }
        _ => {
            let bps = bytes_per_sample_for_type(sample_type);
            std::ptr::write_bytes(dst, 0, frames * bps);
        }
    }
}

#[cfg(target_os = "windows")]
pub fn list_asio_devices() -> Vec<AsioDeviceInfo> {
    let mut devices = Vec::new();
    unsafe {
        let mut h_asio = HKEY::default();
        let subkey: Vec<u16> = "SOFTWARE\\ASIO\0".encode_utf16().collect();
        let status = RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_READ | KEY_WOW64_64KEY,
            &mut h_asio,
        );
        if status != ERROR_SUCCESS {
            return devices;
        }

        let mut idx = 0u32;
        loop {
            let mut name_buf = [0u16; 256];
            let mut name_len = name_buf.len() as u32;
            let enum_res = RegEnumKeyExW(
                h_asio,
                idx,
                PWSTR(name_buf.as_mut_ptr()),
                &mut name_len,
                None,
                PWSTR::null(),
                None,
                None,
            );
            if enum_res != ERROR_SUCCESS {
                break;
            }
            idx += 1;

            let driver_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            if driver_name.trim().is_empty() {
                continue;
            }

            let mut drv_wide: Vec<u16> = driver_name.encode_utf16().collect();
            drv_wide.push(0);
            let mut h_drv = HKEY::default();
            if RegOpenKeyExW(
                h_asio,
                PCWSTR(drv_wide.as_ptr()),
                0,
                KEY_READ | KEY_WOW64_64KEY,
                &mut h_drv,
            ) == ERROR_SUCCESS
            {
                let clsid_val: Vec<u16> = "CLSID\0".encode_utf16().collect();
                let mut reg_type = REG_NONE;
                let mut data_buf = [0u16; 128];
                let mut data_bytes = (data_buf.len() * 2) as u32;
                let q_res = RegQueryValueExW(
                    h_drv,
                    PCWSTR(clsid_val.as_ptr()),
                    None,
                    Some(&mut reg_type),
                    Some(data_buf.as_mut_ptr() as *mut u8),
                    Some(&mut data_bytes),
                );
                let _ = RegCloseKey(h_drv);

                if q_res == ERROR_SUCCESS && reg_type == REG_SZ && data_bytes >= 2 {
                    let u16_len = (data_bytes as usize / 2).min(data_buf.len());
                    let clsid = String::from_utf16_lossy(&data_buf[..u16_len])
                        .trim_end_matches('\0')
                        .trim()
                        .to_string();
                    if !clsid.is_empty() {
                        devices.push(AsioDeviceInfo {
                            id: format!("asio:{}", driver_name),
                            name: driver_name,
                            clsid,
                        });
                    }
                }
            }
        }
        let _ = RegCloseKey(h_asio);
    }

    devices.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    devices
}

#[cfg(not(target_os = "windows"))]
pub fn list_asio_devices() -> Vec<AsioDeviceInfo> {
    Vec::new()
}

fn resolve_asio_driver(device_id_or_name: &str) -> Result<AsioDeviceInfo, String> {
    let trimmed = device_id_or_name.trim();
    let needle = trimmed.strip_prefix("asio:").unwrap_or(trimmed);
    if needle.is_empty() {
        return Err("Empty ASIO device identifier".to_string());
    }
    let list = list_asio_devices();
    list.iter()
        .find(|d| d.id == trimmed || d.name == needle)
        .or_else(|| list.iter().find(|d| d.name.eq_ignore_ascii_case(needle)))
        .cloned()
        .ok_or_else(|| format!("ASIO driver '{}' not found in registry", needle))
}

#[cfg(target_os = "windows")]
struct AsioDriverHandle {
    raw: *mut c_void,
    started: bool,
    buffers_created: bool,
}

#[cfg(target_os = "windows")]
impl AsioDriverHandle {
    #[inline(always)]
    unsafe fn vtbl(&self) -> &IAsioVtbl {
        &*(*(self.raw as *const *const IAsioVtbl))
    }

    unsafe fn open_and_init(clsid_str: &str) -> Result<Self, String> {
        let mut wide: Vec<u16> = clsid_str.encode_utf16().collect();
        wide.push(0);
        let clsid = CLSIDFromString(PCWSTR(wide.as_ptr()))
            .map_err(|e| format!("Invalid ASIO CLSID '{}': {}", clsid_str, e))?;

        let mut raw: *mut c_void = std::ptr::null_mut();
        let hr = CoCreateInstance(
            &clsid,
            std::ptr::null_mut(),
            CLSCTX_INPROC_SERVER.0,
            &clsid,
            &mut raw,
        );
        if hr.is_err() || raw.is_null() {
            return Err(format!("CoCreateInstance ASIO failed (HRESULT 0x{:08X})", hr.0 as u32));
        }

        let handle = Self {
            raw,
            started: false,
            buffers_created: false,
        };
        let ok = (handle.vtbl().init)(handle.raw, std::ptr::null_mut());
        if ok == 0 {
            let mut err_buf = [0u8; 128];
            (handle.vtbl().get_error_message)(handle.raw, err_buf.as_mut_ptr());
            let end = err_buf.iter().position(|&b| b == 0).unwrap_or(err_buf.len());
            let msg = String::from_utf8_lossy(&err_buf[..end]).trim().to_string();
            return Err(if msg.is_empty() {
                "ASIO driver init() returned false (hardware disconnected or busy)".to_string()
            } else {
                format!("ASIO init failed: {}", msg)
            });
        }
        Ok(handle)
    }

    unsafe fn driver_error(&self, prefix: &str, code: i32) -> String {
        let mut err_buf = [0u8; 128];
        (self.vtbl().get_error_message)(self.raw, err_buf.as_mut_ptr());
        let end = err_buf.iter().position(|&b| b == 0).unwrap_or(err_buf.len());
        let msg = String::from_utf8_lossy(&err_buf[..end]).trim().to_string();
        if msg.is_empty() {
            format!("{} (ASIOError {})", prefix, code)
        } else {
            format!("{}: {} (ASIOError {})", prefix, msg, code)
        }
    }

    unsafe fn dispose_and_stop(&mut self) {
        if self.started {
            let _ = (self.vtbl().stop)(self.raw);
            self.started = false;
        }
        if self.buffers_created {
            let _ = (self.vtbl().dispose_buffers)(self.raw);
            self.buffers_created = false;
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for AsioDriverHandle {
    fn drop(&mut self) {
        unsafe {
            self.dispose_and_stop();
            if !self.raw.is_null() {
                let _ = (self.vtbl().release)(self.raw);
                self.raw = std::ptr::null_mut();
            }
        }
    }
}

fn err_asio_probe(device_id: &str, msg: &str) -> ProbeResult {
    ProbeResult {
        ev: "probe".to_string(),
        ok: false,
        device_id: device_id.to_string(),
        mix_rate: 0,
        mix_channels: 0,
        mix_bits: 0,
        supported: Vec::new(),
        msg: Some(msg.to_string()),
    }
}

#[cfg(target_os = "windows")]
pub fn probe_asio_device(device_id_or_name: &str) -> ProbeResult {
    let info = match resolve_asio_driver(device_id_or_name) {
        Ok(i) => i,
        Err(e) => return err_asio_probe(device_id_or_name, &e),
    };

    let info_clone = info.clone();
    let joined = thread::spawn(move || -> ProbeResult {
        let _guard = ASIO_DRIVER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let hr_co = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let res = (|| {
                let driver = match AsioDriverHandle::open_and_init(&info_clone.clsid) {
                    Ok(d) => d,
                    Err(e) => return err_asio_probe(&info_clone.id, &e),
                };

                let mut in_ch = 0i32;
                let mut out_ch = 0i32;
                if (driver.vtbl().get_channels)(driver.raw, &mut in_ch, &mut out_ch) != 0
                    || out_ch < 2
                {
                    return err_asio_probe(
                        &info_clone.id,
                        &format!("ASIO driver reports {} output channels (< 2)", out_ch),
                    );
                }

                let mut ch_info = AsioChannelInfo {
                    channel: 0,
                    is_input: 0,
                    is_active: 0,
                    channel_group: 0,
                    sample_type: ASIO_ST_INT32_LSB,
                    name: [0u8; 32],
                };
                let _ = (driver.vtbl().get_channel_info)(driver.raw, &mut ch_info);
                let sample_bits = bits_for_sample_type(ch_info.sample_type);
                let sub = if ch_info.sample_type == ASIO_ST_FLOAT32_LSB
                    || ch_info.sample_type == ASIO_ST_FLOAT64_LSB
                {
                    "asio-float"
                } else {
                    "asio"
                };

                let mut cur_rate = 44100.0f64;
                let _ = (driver.vtbl().get_sample_rate)(driver.raw, &mut cur_rate);
                let mix_rate = if cur_rate.is_finite() && cur_rate > 0.0 {
                    cur_rate.round() as u32
                } else {
                    44100
                };

                let candidate_rates = [
                    768_000u32,
                    705_600,
                    384_000,
                    352_800,
                    192_000,
                    176_400,
                    96_000,
                    88_200,
                    48_000,
                    44_100,
                ];
                let mut supported = Vec::new();
                for &rate in &candidate_rates {
                    if (driver.vtbl().can_sample_rate)(driver.raw, rate as f64) == 0 {
                        supported.push(SupportedFormat {
                            rate,
                            channels: 2,
                            bits: sample_bits,
                            ext: true,
                            sub: sub.to_string(),
                        });
                    }
                }

                if supported.is_empty() && mix_rate > 0 {
                    supported.push(SupportedFormat {
                        rate: mix_rate,
                        channels: 2,
                        bits: sample_bits,
                        ext: true,
                        sub: sub.to_string(),
                    });
                }

                ProbeResult {
                    ev: "probe".to_string(),
                    ok: !supported.is_empty(),
                    device_id: info_clone.id.clone(),
                    mix_rate,
                    mix_channels: 2,
                    mix_bits: sample_bits,
                    supported,
                    msg: None,
                }
            })();

            if hr_co.is_ok() {
                CoUninitialize();
            }
            res
        }
    })
    .join();

    match joined {
        Ok(r) => r,
        Err(_) => err_asio_probe(&info.id, "ASIO probe thread panicked"),
    }
}

#[cfg(not(target_os = "windows"))]
pub fn probe_asio_device(device_id_or_name: &str) -> ProbeResult {
    err_asio_probe(device_id_or_name, "ASIO is only supported on Windows")
}

#[cfg(target_os = "windows")]
pub fn open_asio_control_panel(device_id_or_name: &str) -> Result<(), String> {
    let info = resolve_asio_driver(device_id_or_name)?;
    let joined = thread::spawn(move || -> Result<(), String> {
        let _guard = ASIO_DRIVER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let hr_co = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let res = (|| {
                let driver = AsioDriverHandle::open_and_init(&info.clsid)?;
                let code = (driver.vtbl().control_panel)(driver.raw);
                if code != 0 {
                    return Err(driver.driver_error("ASIO controlPanel failed", code));
                }
                Ok(())
            })();
            if hr_co.is_ok() {
                CoUninitialize();
            }
            res
        }
    })
    .join();

    match joined {
        Ok(r) => r,
        Err(_) => Err("ASIO control panel thread panicked".to_string()),
    }
}

#[cfg(not(target_os = "windows"))]
pub fn open_asio_control_panel(_device_id_or_name: &str) -> Result<(), String> {
    Err("ASIO is only supported on Windows".to_string())
}

#[cfg(target_os = "windows")]
struct AsioFifo {
    buf: VecDeque<u8>,
    eof: bool,
    pending_seek: Option<u64>,
    stop: bool,
}

#[cfg(target_os = "windows")]
fn drain_asio_fifo_aligned(
    fifo: &mut VecDeque<u8>,
    bytes_per_frame: usize,
    dst: &mut [u8],
) -> usize {
    let available = fifo.len().min(dst.len());
    let aligned = (available / bytes_per_frame) * bytes_per_frame;
    if aligned == 0 {
        return 0;
    }
    let (s1, s2) = fifo.as_slices();
    let first = aligned.min(s1.len());
    dst[..first].copy_from_slice(&s1[..first]);
    if aligned > first {
        let second = aligned - first;
        dst[first..aligned].copy_from_slice(&s2[..second]);
    }
    fifo.drain(..aligned);
    aligned
}

#[cfg(target_os = "windows")]
enum AsioFeedSource {
    Direct(Box<dyn LiveByteReader>),
    Http(reqwest::blocking::Response),
}

#[cfg(target_os = "windows")]
impl AsioFeedSource {
    fn read_at(&mut self, offset: u64, dst: &mut [u8], stop: &AtomicBool) -> std::io::Result<usize> {
        match self {
            Self::Direct(reader) => reader.read_at(offset, dst, stop),
            Self::Http(resp) => resp.read(dst),
        }
    }

    fn report_consumer_buffer_ms(&self, ms: u32) {
        if let Self::Direct(reader) = self {
            reader.report_consumer_buffer_ms(ms);
        }
    }
}

#[cfg(target_os = "windows")]
fn run_asio_reader_thread(
    url: String,
    initial_start_byte: u64,
    initial_source: AsioFeedSource,
    rate: u32,
    bytes_per_frame: usize,
    max_buf_bytes: usize,
    shared: Arc<(Mutex<AsioFifo>, Condvar)>,
) {
    let (lock, cvar) = &*shared;
    let http_client = reqwest::blocking::Client::new();
    let mut source = initial_source;
    let mut current_offset = initial_start_byte;
    let mut need_header_check = current_offset == 0;
    let mut chunk = vec![0u8; 65_536];
    let reader_stop = AtomicBool::new(false);
    let mut last_report_at = Instant::now();

    loop {
        let mut fifo_len_snapshot;
        {
            let mut fifo = lock.lock().unwrap_or_else(|e| e.into_inner());
            if fifo.stop {
                reader_stop.store(true, Ordering::Relaxed);
                cvar.notify_all();
                return;
            }
            if let Some(seek_pos) = fifo.pending_seek.take() {
                fifo.buf.clear();
                fifo.eof = false;
                fifo_len_snapshot = 0;
                drop(fifo);
                match &mut source {
                    AsioFeedSource::Direct(_) => {
                        current_offset = seek_pos;
                        need_header_check = current_offset == 0;
                    }
                    AsioFeedSource::Http(_) => {
                        match http_client
                            .get(&url)
                            .header("Range", format!("bytes={}-", seek_pos))
                            .send()
                        {
                            Ok(new_resp) => {
                                source = AsioFeedSource::Http(new_resp);
                                current_offset = seek_pos;
                                need_header_check = current_offset == 0;
                            }
                            Err(e) => {
                                tracing::warn!("ASIO seek HTTP failed: {}", e);
                                let mut fifo = lock.lock().unwrap_or_else(|e| e.into_inner());
                                fifo.eof = true;
                                cvar.notify_all();
                                return;
                            }
                        }
                    }
                }
            } else {
                while fifo.buf.len() >= max_buf_bytes && !fifo.stop && fifo.pending_seek.is_none() {
                    let ms = (((fifo.buf.len() as u64).saturating_mul(1000))
                        / (rate as u64).saturating_mul(bytes_per_frame as u64).max(1))
                        as u32;
                    source.report_consumer_buffer_ms(ms);
                    let (next_fifo, _) = cvar
                        .wait_timeout(fifo, Duration::from_millis(50))
                        .unwrap_or_else(|e| e.into_inner());
                    fifo = next_fifo;
                }
                if fifo.stop {
                    reader_stop.store(true, Ordering::Relaxed);
                    cvar.notify_all();
                    return;
                }
                if fifo.pending_seek.is_some() {
                    continue;
                }
                fifo_len_snapshot = fifo.buf.len();
            }
        }

        if need_header_check {
            let mut hdr = [0u8; 44];
            let mut got = 0usize;
            while got < 44 {
                {
                    let fifo = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if fifo.stop || fifo.pending_seek.is_some() {
                        reader_stop.store(true, Ordering::Relaxed);
                        return;
                    }
                }
                match source.read_at(current_offset + got as u64, &mut hdr[got..], &reader_stop) {
                    Ok(0) => break,
                    Ok(n) => got += n,
                    Err(ref e)
                        if e.kind() == std::io::ErrorKind::Interrupted
                            || e.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        source.report_consumer_buffer_ms(0);
                    }
                    Err(_) => {
                        let mut fifo = lock.lock().unwrap_or_else(|e| e.into_inner());
                        fifo.eof = true;
                        cvar.notify_all();
                        return;
                    }
                }
            }
            need_header_check = false;
            if got == 0 {
                let mut fifo = lock.lock().unwrap_or_else(|e| e.into_inner());
                fifo.eof = true;
                cvar.notify_all();
                return;
            }
            current_offset += got as u64;
            if !(got == 44 && &hdr[0..4] == b"RIFF" && &hdr[8..12] == b"WAVE") {
                let mut fifo = lock.lock().unwrap_or_else(|e| e.into_inner());
                fifo.buf.extend(&hdr[..got]);
                cvar.notify_all();
            }
            continue;
        }

        match source.read_at(current_offset, &mut chunk, &reader_stop) {
            Ok(0) => {
                let mut fifo = lock.lock().unwrap_or_else(|e| e.into_inner());
                if fifo.pending_seek.is_some() {
                    continue;
                }
                fifo.eof = true;
                cvar.notify_all();
                while !fifo.stop && fifo.pending_seek.is_none() {
                    let (next_fifo, _) = cvar
                        .wait_timeout(fifo, Duration::from_millis(50))
                        .unwrap_or_else(|e| e.into_inner());
                    fifo = next_fifo;
                }
                if fifo.stop {
                    reader_stop.store(true, Ordering::Relaxed);
                    return;
                }
            }
            Ok(n) => {
                current_offset += n as u64;
                let mut fifo = lock.lock().unwrap_or_else(|e| e.into_inner());
                if fifo.pending_seek.is_none() {
                    fifo.buf.extend(&chunk[..n]);
                    fifo_len_snapshot = fifo.buf.len();
                    cvar.notify_all();
                }
            }
            Err(ref e)
                if e.kind() == std::io::ErrorKind::Interrupted
                    || e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                let ms = (((fifo_len_snapshot as u64).saturating_mul(1000))
                    / (rate as u64).saturating_mul(bytes_per_frame as u64).max(1))
                    as u32;
                source.report_consumer_buffer_ms(ms);
                thread::sleep(Duration::from_millis(2));
                continue;
            }
            Err(e) => {
                tracing::warn!("ASIO stream reader error: {}", e);
                let mut fifo = lock.lock().unwrap_or_else(|e| e.into_inner());
                fifo.eof = true;
                cvar.notify_all();
                return;
            }
        }

        if last_report_at.elapsed() >= Duration::from_millis(40) {
            let ms = (((fifo_len_snapshot as u64).saturating_mul(1000))
                / (rate as u64).saturating_mul(bytes_per_frame as u64).max(1)) as u32;
            source.report_consumer_buffer_ms(ms);
            last_report_at = Instant::now();
        }
    }
}

#[cfg(target_os = "windows")]
struct AsioCallbackCtx {
    shared: Arc<(Mutex<AsioFifo>, Condvar)>,
    paused: Arc<AtomicBool>,
    stop_signal: Arc<AtomicBool>,
    buf_frames: usize,
    reprime_bytes: usize,
    sample_type_l: i32,
    sample_type_r: i32,
    ch_buf_l: [*mut u8; 2],
    ch_buf_r: [*mut u8; 2],
    scratch_raw: *mut Vec<u8>,
    repriming: AtomicBool,
    frames_played: AtomicU64,
    bytes_played: AtomicU64,
    underruns: AtomicU64,
    eof_reached: AtomicBool,
    driver_raw: usize,
    use_output_ready: bool,
}

#[cfg(target_os = "windows")]
unsafe impl Sync for AsioCallbackCtx {}
#[cfg(target_os = "windows")]
unsafe impl Send for AsioCallbackCtx {}

#[cfg(target_os = "windows")]
static ACTIVE_ASIO_CTX: AtomicPtr<AsioCallbackCtx> = AtomicPtr::new(std::ptr::null_mut());

#[cfg(target_os = "windows")]
impl AsioCallbackCtx {
    unsafe fn on_buffer_switch(&self, double_buf_idx: i32) {
        let idx = if double_buf_idx == 1 { 1 } else { 0 };
        let dst_l = self.ch_buf_l[idx];
        let dst_r = self.ch_buf_r[idx];
        let bps_l = bytes_per_sample_for_type(self.sample_type_l);
        let bps_r = bytes_per_sample_for_type(self.sample_type_r);

        let zero_outputs = || {
            if !dst_l.is_null() {
                std::ptr::write_bytes(dst_l, 0, self.buf_frames * bps_l);
            }
            if !dst_r.is_null() {
                std::ptr::write_bytes(dst_r, 0, self.buf_frames * bps_r);
            }
        };

        if self.paused.load(Ordering::Acquire) || self.stop_signal.load(Ordering::Acquire) {
            zero_outputs();
            if self.use_output_ready && self.driver_raw != 0 {
                let raw = self.driver_raw as *mut c_void;
                let vtbl = &*(*(raw as *const *const IAsioVtbl));
                let _ = (vtbl.output_ready)(raw);
            }
            return;
        }

        let (lock, cvar) = &*self.shared;
        let bytes_needed = self.buf_frames * 6;
        let mut valid_bytes = 0usize;
        let mut is_eof = false;

        if let Ok(mut fifo) = lock.try_lock() {
            let mut reprime = self.repriming.load(Ordering::Relaxed);
            if reprime && (fifo.buf.len() >= self.reprime_bytes || fifo.eof) {
                reprime = false;
                self.repriming.store(false, Ordering::Relaxed);
            }
            if !reprime {
                let raw_buf = &mut *self.scratch_raw;
                if raw_buf.len() < bytes_needed {
                    raw_buf.resize(bytes_needed, 0);
                }
                valid_bytes = drain_asio_fifo_aligned(&mut fifo.buf, 6, &mut raw_buf[..bytes_needed]);
                if valid_bytes == 0 && !fifo.eof && fifo.buf.len() < 6 {
                    self.repriming.store(true, Ordering::Relaxed);
                }
            }
            is_eof = fifo.eof && fifo.buf.len() < 6;
            if valid_bytes > 0 {
                cvar.notify_all();
            }
        } else {
            self.underruns.fetch_add(1, Ordering::Relaxed);
        }

        if valid_bytes == 0 {
            zero_outputs();
            if is_eof {
                self.eof_reached.store(true, Ordering::Release);
            } else {
                self.underruns.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            let frames_read = valid_bytes / 6;
            let raw_buf = &(&*self.scratch_raw)[..valid_bytes];
            if !dst_l.is_null() {
                pack_pcm24_to_asio_channel(raw_buf, self.buf_frames, 0, self.sample_type_l, dst_l);
            }
            if !dst_r.is_null() {
                pack_pcm24_to_asio_channel(raw_buf, self.buf_frames, 3, self.sample_type_r, dst_r);
            }
            if frames_read < self.buf_frames {
                if is_eof {
                    self.eof_reached.store(true, Ordering::Release);
                } else {
                    self.underruns.fetch_add(1, Ordering::Relaxed);
                }
            }
            self.frames_played
                .fetch_add(frames_read as u64, Ordering::Relaxed);
            self.bytes_played
                .fetch_add(valid_bytes as u64, Ordering::Relaxed);
        }

        if self.use_output_ready && self.driver_raw != 0 {
            let raw = self.driver_raw as *mut c_void;
            let vtbl = &*(*(raw as *const *const IAsioVtbl));
            let _ = (vtbl.output_ready)(raw);
        }
    }
}

#[cfg(target_os = "windows")]
unsafe extern "C" fn asio_buffer_switch(double_buffer_index: i32, _direct_process: i32) {
    let ptr = ACTIVE_ASIO_CTX.load(Ordering::Acquire);
    if !ptr.is_null() {
        (*ptr).on_buffer_switch(double_buffer_index);
    }
}

#[cfg(target_os = "windows")]
unsafe extern "C" fn asio_sample_rate_did_change(_s_rate: f64) {}

#[cfg(target_os = "windows")]
unsafe extern "C" fn asio_message(
    selector: i32,
    value: i32,
    _message: *mut c_void,
    _opt: *mut f64,
) -> i32 {
    match selector {
        1 => match value {
            1..=3 | 6 | 7 => 1,
            _ => 0,
        },
        2 => 2, // ASIO 2.0 engine
        _ => 0,
    }
}

#[cfg(target_os = "windows")]
unsafe extern "C" fn asio_buffer_switch_time_info(
    params: *mut c_void,
    double_buffer_index: i32,
    direct_process: i32,
) -> *mut c_void {
    asio_buffer_switch(double_buffer_index, direct_process);
    params
}

#[cfg(target_os = "windows")]
pub(crate) fn run_asio_playback_loop<F>(
    opts: &ExclusiveStartOptions,
    _running: &Arc<AtomicBool>,
    paused: &Arc<AtomicBool>,
    seek_byte: &Arc<AtomicU64>,
    stop_signal: &Arc<AtomicBool>,
    emit_event: &F,
) -> Result<(), String>
where
    F: Fn(serde_json::Value),
{
    let info = resolve_asio_driver(&opts.device_id)?;
    let _driver_guard = ASIO_DRIVER_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    unsafe {
        let hr_co = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);

        let result = (|| -> Result<(), String> {
            let mut driver = AsioDriverHandle::open_and_init(&info.clsid)?;
            let rate = opts.rate.max(44_100);

            if (driver.vtbl().can_sample_rate)(driver.raw, rate as f64) != 0 {
                return Err(format!(
                    "ASIO driver '{}' does not support {} Hz",
                    info.name, rate
                ));
            }
            let sr_res = (driver.vtbl().set_sample_rate)(driver.raw, rate as f64);
            if sr_res != 0 {
                return Err(driver.driver_error("ASIO setSampleRate failed", sr_res));
            }

            let mut min_sz = 0i32;
            let mut max_sz = 0i32;
            let mut pref_sz = 0i32;
            let mut gran = 0i32;
            let bs_res = (driver.vtbl().get_buffer_size)(
                driver.raw,
                &mut min_sz,
                &mut max_sz,
                &mut pref_sz,
                &mut gran,
            );
            if bs_res != 0 {
                return Err(driver.driver_error("ASIO getBufferSize failed", bs_res));
            }
            let buf_frames = if pref_sz > 0 {
                pref_sz.clamp(64, 8192) as usize
            } else if max_sz > 0 {
                max_sz.clamp(64, 2048) as usize
            } else {
                512usize
            };

            let mut ch_l = AsioChannelInfo {
                channel: 0,
                is_input: 0,
                is_active: 0,
                channel_group: 0,
                sample_type: ASIO_ST_INT32_LSB,
                name: [0u8; 32],
            };
            let mut ch_r = AsioChannelInfo {
                channel: 1,
                is_input: 0,
                is_active: 0,
                channel_group: 0,
                sample_type: ASIO_ST_INT32_LSB,
                name: [0u8; 32],
            };
            let _ = (driver.vtbl().get_channel_info)(driver.raw, &mut ch_l);
            let _ = (driver.vtbl().get_channel_info)(driver.raw, &mut ch_r);

            let bytes_per_frame = 6usize;
            let initial_start = if opts.start_byte == 0 {
                0
            } else {
                44 + ((opts.start_byte.saturating_sub(44)) / bytes_per_frame as u64)
                    * bytes_per_frame as u64
            };

            let initial_source = if let Some(direct_reader) = try_open_local_url(&opts.url) {
                AsioFeedSource::Direct(direct_reader)
            } else {
                let http_client = reqwest::blocking::Client::new();
                let resp = http_client
                    .get(&opts.url)
                    .header("Range", format!("bytes={}-", initial_start))
                    .send()
                    .map_err(|e| format!("Failed to connect to audio stream: {}", e))?;
                AsioFeedSource::Http(resp)
            };

            let max_buf_bytes = (rate as usize)
                .saturating_mul(bytes_per_frame)
                .saturating_mul(3)
                .max(256 * 1024);
            let prebuf_bytes =
                ((rate as usize).saturating_mul(350) / 1000).max(buf_frames * 2) * bytes_per_frame;
            let reprime_bytes =
                (((rate as usize).saturating_mul(40) / 1000).max(buf_frames)) * bytes_per_frame;

            let shared = Arc::new((
                Mutex::new(AsioFifo {
                    buf: VecDeque::with_capacity(max_buf_bytes.min(2 * 1024 * 1024)),
                    eof: false,
                    pending_seek: None,
                    stop: false,
                }),
                Condvar::new(),
            ));

            let reader_shared = shared.clone();
            let reader_url = opts.url.clone();
            let reader_handle = thread::Builder::new()
                .name("asio-stream-reader".to_string())
                .spawn(move || {
                    run_asio_reader_thread(
                        reader_url,
                        initial_start,
                        initial_source,
                        rate,
                        bytes_per_frame,
                        max_buf_bytes,
                        reader_shared,
                    );
                })
                .map_err(|e| format!("Failed to spawn ASIO reader thread: {}", e))?;

            {
                let (lock, cvar) = &*shared;
                let deadline = Instant::now() + Duration::from_millis(2000);
                let mut fifo = lock.lock().unwrap_or_else(|e| e.into_inner());
                while fifo.buf.len() < prebuf_bytes
                    && !fifo.eof
                    && !stop_signal.load(Ordering::SeqCst)
                {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let wait_dur = (deadline - now).min(Duration::from_millis(50));
                    let (next_fifo, _) = cvar
                        .wait_timeout(fifo, wait_dur)
                        .unwrap_or_else(|e| e.into_inner());
                    fifo = next_fifo;
                }
            }

            let mut buf_infos = [
                AsioBufferInfo {
                    is_input: 0,
                    channel_num: 0,
                    buffers: [std::ptr::null_mut(); 2],
                },
                AsioBufferInfo {
                    is_input: 0,
                    channel_num: 1,
                    buffers: [std::ptr::null_mut(); 2],
                },
            ];
            let mut callbacks = AsioCallbacks {
                buffer_switch: asio_buffer_switch,
                sample_rate_did_change: asio_sample_rate_did_change,
                asio_message,
                buffer_switch_time_info: asio_buffer_switch_time_info,
            };
            let cb_res = (driver.vtbl().create_buffers)(
                driver.raw,
                buf_infos.as_mut_ptr(),
                2,
                buf_frames as i32,
                &mut callbacks,
            );
            if cb_res != 0 {
                let (lock, cvar) = &*shared;
                lock.lock().unwrap_or_else(|e| e.into_inner()).stop = true;
                cvar.notify_all();
                let _ = reader_handle.join();
                return Err(driver.driver_error("ASIO createBuffers failed", cb_res));
            }
            driver.buffers_created = true;

            let use_output_ready = (driver.vtbl().output_ready)(driver.raw) == 0;
            let mut scratch_vec = vec![0u8; buf_frames * bytes_per_frame];
            let initial_stream_pos = if opts.start_byte == 0 { 44 } else { initial_start };

            let ctx = Box::new(AsioCallbackCtx {
                shared: shared.clone(),
                paused: paused.clone(),
                stop_signal: stop_signal.clone(),
                buf_frames,
                reprime_bytes: reprime_bytes.min(prebuf_bytes),
                sample_type_l: ch_l.sample_type,
                sample_type_r: ch_r.sample_type,
                ch_buf_l: [buf_infos[0].buffers[0] as *mut u8, buf_infos[0].buffers[1] as *mut u8],
                ch_buf_r: [buf_infos[1].buffers[0] as *mut u8, buf_infos[1].buffers[1] as *mut u8],
                scratch_raw: &mut scratch_vec as *mut Vec<u8>,
                repriming: AtomicBool::new(false),
                frames_played: AtomicU64::new(0),
                bytes_played: AtomicU64::new(initial_stream_pos),
                underruns: AtomicU64::new(0),
                eof_reached: AtomicBool::new(false),
                driver_raw: driver.raw as usize,
                use_output_ready,
            });
            let ctx_ptr = Box::into_raw(ctx);
            ACTIVE_ASIO_CTX.store(ctx_ptr, Ordering::SeqCst);

            let start_res = (driver.vtbl().start)(driver.raw);
            if start_res != 0 {
                ACTIVE_ASIO_CTX.store(std::ptr::null_mut(), Ordering::SeqCst);
                let _ = Box::from_raw(ctx_ptr);
                let (lock, cvar) = &*shared;
                lock.lock().unwrap_or_else(|e| e.into_inner()).stop = true;
                cvar.notify_all();
                let _ = reader_handle.join();
                return Err(driver.driver_error("ASIO start failed", start_res));
            }
            driver.started = true;

            emit_event(serde_json::json!({
                "ev": "ready",
                "rate": rate,
                "driver": info.name,
                "bufferFrames": buf_frames,
                "sampleType": ch_l.sample_type
            }));

            let mut last_report = Instant::now();
            while !stop_signal.load(Ordering::SeqCst) {
                let req_seek = seek_byte.swap(0, Ordering::SeqCst);
                if req_seek > 0 {
                    let aligned_seek = 44
                        + ((req_seek.saturating_sub(44)) / bytes_per_frame as u64)
                            * bytes_per_frame as u64;
                    let (lock, cvar) = &*shared;
                    let mut fifo = lock.lock().unwrap_or_else(|e| e.into_inner());
                    fifo.pending_seek = Some(aligned_seek);
                    fifo.buf.clear();
                    fifo.eof = false;
                    cvar.notify_all();
                    (*ctx_ptr).repriming.store(false, Ordering::Relaxed);
                    (*ctx_ptr).eof_reached.store(false, Ordering::Release);
                    (*ctx_ptr).frames_played.store(
                        aligned_seek.saturating_sub(44) / bytes_per_frame as u64,
                        Ordering::Relaxed,
                    );
                    (*ctx_ptr).bytes_played.store(aligned_seek, Ordering::Relaxed);
                }

                if (*ctx_ptr).eof_reached.load(Ordering::Acquire) {
                    emit_event(serde_json::json!({ "ev": "eof" }));
                    break;
                }

                if last_report.elapsed() >= Duration::from_millis(200) {
                    let frames = (*ctx_ptr).frames_played.load(Ordering::Relaxed);
                    let bytes = (*ctx_ptr).bytes_played.load(Ordering::Relaxed);
                    let sec = frames as f64 / rate as f64;
                    let underruns = (*ctx_ptr).underruns.load(Ordering::Relaxed);
                    emit_event(serde_json::json!({
                        "ev": "pos",
                        "audible": frames,
                        "sec": sec,
                        "bytes": bytes,
                        "underruns": underruns
                    }));
                    last_report = Instant::now();
                }

                thread::sleep(Duration::from_millis(25));
            }

            driver.dispose_and_stop();
            ACTIVE_ASIO_CTX.store(std::ptr::null_mut(), Ordering::SeqCst);
            thread::sleep(Duration::from_millis(10));
            drop(Box::from_raw(ctx_ptr));

            {
                let (lock, cvar) = &*shared;
                lock.lock().unwrap_or_else(|e| e.into_inner()).stop = true;
                cvar.notify_all();
            }
            let _ = reader_handle.join();
            Ok(())
        })();

        if hr_co.is_ok() {
            CoUninitialize();
        }
        result
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn run_asio_playback_loop<F>(
    _opts: &ExclusiveStartOptions,
    _running: &Arc<AtomicBool>,
    _paused: &Arc<AtomicBool>,
    _seek_byte: &Arc<AtomicU64>,
    _stop_signal: &Arc<AtomicBool>,
    _emit_event: &F,
) -> Result<(), String>
where
    F: Fn(serde_json::Value),
{
    Err("ASIO is only supported on Windows".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_asio_struct_layouts() {
        assert_eq!(std::mem::size_of::<AsioChannelInfo>(), 52);
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<AsioBufferInfo>(), 24);
            assert_eq!(std::mem::size_of::<AsioCallbacks>(), 32);
        }
    }

    #[test]
    fn test_pack_pcm24_to_asio_channel_all_sample_types() {
        // Two stereo 24-bit frames:
        // Frame 0: L = +0x123456, R = -0x123456 (0xEDCBAa -> [0xAA, 0xCB, 0xED])
        // Frame 1: L = +0x7FFFFF, R = -0x800000 ([0x00, 0x00, 0x80])
        let src: [u8; 12] = [
            0x56, 0x34, 0x12, 0xAA, 0xCB, 0xED,
            0xFF, 0xFF, 0x7F, 0x00, 0x00, 0x80,
        ];

        unsafe {
            // 1. Int24LSB (3 bytes)
            let mut out24 = [0u8; 6];
            pack_pcm24_to_asio_channel(&src, 2, 0, ASIO_ST_INT24_LSB, out24.as_mut_ptr());
            assert_eq!(out24, [0x56, 0x34, 0x12, 0xFF, 0xFF, 0x7F]);

            // 2. Int32LSB (4 bytes left-aligned [0, b0, b1, b2])
            let mut out32 = [0u8; 8];
            pack_pcm24_to_asio_channel(&src, 2, 3, ASIO_ST_INT32_LSB, out32.as_mut_ptr());
            assert_eq!(out32, [0x00, 0xAA, 0xCB, 0xED, 0x00, 0x00, 0x00, 0x80]);

            // 3. Int32LSB24 (4 bytes sign-extended in low 24 bits)
            let mut out32_24 = [0u8; 8];
            pack_pcm24_to_asio_channel(&src, 2, 3, ASIO_ST_INT32_LSB24, out32_24.as_mut_ptr());
            assert_eq!(out32_24, [0xAA, 0xCB, 0xED, 0xFF, 0x00, 0x00, 0x80, 0xFF]);

            // 4. Int16LSB (top 16 bits)
            let mut out16 = [0u8; 4];
            pack_pcm24_to_asio_channel(&src, 2, 0, ASIO_ST_INT16_LSB, out16.as_mut_ptr());
            assert_eq!(out16, [0x34, 0x12, 0xFF, 0x7F]);

            // 5. Float32LSB
            let mut out_f32 = [0u8; 8];
            pack_pcm24_to_asio_channel(&src, 2, 3, ASIO_ST_FLOAT32_LSB, out_f32.as_mut_ptr());
            let r1 = f32::from_le_bytes(out_f32[4..8].try_into().unwrap());
            assert!((r1 - (-1.0f32)).abs() < 1e-6);

            // 6. Float64LSB
            let mut out_f64 = [0u8; 16];
            pack_pcm24_to_asio_channel(&src, 2, 3, ASIO_ST_FLOAT64_LSB, out_f64.as_mut_ptr());
            let r1_64 = f64::from_le_bytes(out_f64[8..16].try_into().unwrap());
            assert!((r1_64 - (-1.0f64)).abs() < 1e-12);
        }
    }

    #[test]
    fn test_list_asio_devices_smoke() {
        let devs = list_asio_devices();
        for d in &devs {
            assert!(d.id.starts_with("asio:"));
            assert!(!d.name.is_empty());
            assert!(!d.clsid.is_empty());
        }
    }
}
