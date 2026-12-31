use std::collections::VecDeque;
use std::ffi::c_void;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde::{Deserialize, Serialize};

use crate::mmcss::{
    ensure_current_thread_pro_audio, pin_current_thread_off_core0, LockFreeByteRing, MmcssGuard,
};
use crate::probe::{ProbeResult, SupportedFormat};
use crate::wasapi_exclusive::{ExclusiveGaplessNext, ExclusiveStartOptions};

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
pub const ASIO_ST_DSD_INT8_LSB1: i32 = 32;
pub const ASIO_ST_DSD_INT8_MSB1: i32 = 33;
pub const ASIO_ST_DSD_INT8_NER8: i32 = 40;

pub const ASE_SUCCESS: i32 = 0x3f48_47a0;

pub const K_ASIO_SET_IO_FORMAT: i32 = 0x2311_1961;
pub const K_ASIO_GET_IO_FORMAT: i32 = 0x2311_1983;
pub const K_ASIO_CAN_DO_IO_FORMAT: i32 = 0x2311_2004;
pub const K_ASIO_PCM_FORMAT: i32 = 0;
pub const K_ASIO_DSD_FORMAT: i32 = 1;

/// Per Steinberg ASIO 2.2 spec, `IASIO::future()` returns `ASE_SUCCESS` (`0x3f4847a0`) on success,
/// while some third-party drivers return `ASE_OK` (`0`). Accept both.
#[inline]
fn asio_future_ok(code: i32) -> bool {
    code == 0 || code == ASE_SUCCESS
}

#[repr(C)]
pub struct AsioIoFormat {
    pub format_type: i32,
    pub future: [u8; 508],
}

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
        ASIO_ST_DSD_INT8_LSB1 | ASIO_ST_DSD_INT8_MSB1 | ASIO_ST_DSD_INT8_NER8 => 1,
        _ => 4,
    }
}

#[inline(always)]
pub(crate) fn bits_for_sample_type(sample_type: i32) -> u16 {
    match sample_type {
        ASIO_ST_INT16_LSB => 16,
        ASIO_ST_INT24_LSB | ASIO_ST_INT32_LSB24 => 24,
        ASIO_ST_INT32_LSB | ASIO_ST_FLOAT32_LSB | ASIO_ST_FLOAT64_LSB => 32,
        ASIO_ST_DSD_INT8_LSB1 | ASIO_ST_DSD_INT8_MSB1 | ASIO_ST_DSD_INT8_NER8 => 1,
        _ => 24,
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn pack_pcm32_int32lsb_avx2(
    src_stereo_32: &[u8],
    count: usize,
    channel_offset: usize,
    dst: *mut u8,
) {
    use std::arch::x86_64::*;
    let mut i = 0usize;
    let src_ptr = src_stereo_32.as_ptr();
    while i + 8 <= count {
        let p = src_ptr.add(i * 8);
        let v0 = _mm256_castsi256_ps(_mm256_loadu_si256(p as *const __m256i));
        let v1 = _mm256_castsi256_ps(_mm256_loadu_si256(p.add(32) as *const __m256i));
        let shuf = if channel_offset == 0 {
            _mm256_shuffle_ps(v0, v1, 0x88)
        } else {
            _mm256_shuffle_ps(v0, v1, 0xDD)
        };
        let packed = _mm256_permute4x64_epi64(_mm256_castps_si256(shuf), 0xD8);
        _mm256_storeu_si256(dst.add(i * 4) as *mut __m256i, packed);
        i += 8;
    }
    for k in i..count {
        let s = k * 8 + channel_offset;
        let d = k * 4;
        std::ptr::copy_nonoverlapping(src_ptr.add(s), dst.add(d), 4);
    }
}

/// Convert interleaved 32-bit LE stereo PCM frames (`8 bytes/frame`) into a single non-interleaved
/// ASIO channel buffer according to the driver's negotiated `ASIOSampleType`.
/// `channel_offset` is `0` for Left (`bytes 0..4`) or `4` for Right (`bytes 4..8`).
///
/// # Safety
/// `dst` must be valid and writable for `frames * bytes_per_sample_for_type(sample_type)` bytes.
pub(crate) unsafe fn pack_pcm32_to_asio_channel(
    src_stereo_32: &[u8],
    frames: usize,
    channel_offset: usize,
    sample_type: i32,
    dst: *mut u8,
) {
    let available = src_stereo_32.len() / 8;
    let count = frames.min(available);
    match sample_type {
        ASIO_ST_INT32_LSB => {
            #[cfg(target_arch = "x86_64")]
            {
                if count >= 8 && std::is_x86_feature_detected!("avx2") {
                    pack_pcm32_int32lsb_avx2(src_stereo_32, count, channel_offset, dst);
                    if count < frames {
                        std::ptr::write_bytes(dst.add(count * 4), 0, (frames - count) * 4);
                    }
                    return;
                }
            }
            for i in 0..count {
                let s = i * 8 + channel_offset;
                let d = i * 4;
                std::ptr::copy_nonoverlapping(src_stereo_32.as_ptr().add(s), dst.add(d), 4);
            }
            if count < frames {
                std::ptr::write_bytes(dst.add(count * 4), 0, (frames - count) * 4);
            }
        }
        ASIO_ST_INT24_LSB => {
            for i in 0..count {
                let s = i * 8 + channel_offset;
                let d = i * 3;
                *dst.add(d) = src_stereo_32[s + 1];
                *dst.add(d + 1) = src_stereo_32[s + 2];
                *dst.add(d + 2) = src_stereo_32[s + 3];
            }
            if count < frames {
                std::ptr::write_bytes(dst.add(count * 3), 0, (frames - count) * 3);
            }
        }
        ASIO_ST_INT32_LSB24 => {
            for i in 0..count {
                let s = i * 8 + channel_offset;
                let d = i * 4;
                let b0 = src_stereo_32[s + 1];
                let b1 = src_stereo_32[s + 2];
                let b2 = src_stereo_32[s + 3];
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
        ASIO_ST_INT16_LSB => {
            for i in 0..count {
                let s = i * 8 + channel_offset;
                let d = i * 2;
                *dst.add(d) = src_stereo_32[s + 2];
                *dst.add(d + 1) = src_stereo_32[s + 3];
            }
            if count < frames {
                std::ptr::write_bytes(dst.add(count * 2), 0, (frames - count) * 2);
            }
        }
        ASIO_ST_FLOAT32_LSB => {
            const INV_32: f32 = 1.0 / 2_147_483_648.0;
            for i in 0..count {
                let s = i * 8 + channel_offset;
                let s32 = i32::from_le_bytes([
                    src_stereo_32[s],
                    src_stereo_32[s + 1],
                    src_stereo_32[s + 2],
                    src_stereo_32[s + 3],
                ]);
                let bytes = ((s32 as f32) * INV_32).to_le_bytes();
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.add(i * 4), 4);
            }
            if count < frames {
                std::ptr::write_bytes(dst.add(count * 4), 0, (frames - count) * 4);
            }
        }
        ASIO_ST_FLOAT64_LSB => {
            const INV_32: f64 = 1.0 / 2_147_483_648.0;
            for i in 0..count {
                let s = i * 8 + channel_offset;
                let s32 = i32::from_le_bytes([
                    src_stereo_32[s],
                    src_stereo_32[s + 1],
                    src_stereo_32[s + 2],
                    src_stereo_32[s + 3],
                ]);
                let bytes = ((s32 as f64) * INV_32).to_le_bytes();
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

/// Zero-copy single-pass de-interleave from wrap-around ring slices `(s1, s2)` directly into
/// non-interleaved ASIO channel buffers (`dst_l`, `dst_r`), handling any frame straddling the
/// ring wrap boundary on the stack and filling trailing shortfall with format-correct silence.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pack_split_slices_to_asio(
    s1: &[u8],
    s2: &[u8],
    buf_frames: usize,
    frame_bytes: usize,
    pcm_bits: u16,
    dsd_native: bool,
    dsd_src_msb: bool,
    sample_type_l: i32,
    sample_type_r: i32,
    dst_l: *mut u8,
    dst_r: *mut u8,
) {
    if buf_frames == 0 || frame_bytes == 0 {
        return;
    }
    let bps_l = bytes_per_sample_for_type(sample_type_l);
    let bps_r = bytes_per_sample_for_type(sample_type_r);

    let pack_one = |src: &[u8], f_req: usize, out_frame_off: usize| {
        if dsd_native {
            if !dst_l.is_null() && !dst_r.is_null() && sample_type_l == sample_type_r
                && (sample_type_l == ASIO_ST_DSD_INT8_MSB1 || sample_type_l == ASIO_ST_DSD_INT8_LSB1)
            {
                let dl = dst_l.add(out_frame_off);
                let dr = dst_r.add(out_frame_off);
                let avail = src.len() / 2;
                let count = f_req.min(avail);
                let dst_msb = sample_type_l == ASIO_ST_DSD_INT8_MSB1;
                let flip = dsd_src_msb != dst_msb;
                if flip {
                    for i in 0..count {
                        let s = i * 2;
                        *dl.add(i) = src[s].reverse_bits();
                        *dr.add(i) = src[s + 1].reverse_bits();
                    }
                } else {
                    for i in 0..count {
                        let s = i * 2;
                        *dl.add(i) = src[s];
                        *dr.add(i) = src[s + 1];
                    }
                }
                if count < f_req {
                    let rem = f_req - count;
                    std::ptr::write_bytes(dl.add(count), 0x69, rem);
                    std::ptr::write_bytes(dr.add(count), 0x69, rem);
                }
                return;
            }
            if !dst_l.is_null() {
                pack_dsd_to_asio_channel(
                    src,
                    f_req,
                    0,
                    sample_type_l,
                    dsd_src_msb,
                    dst_l.add(out_frame_off * bps_l),
                );
            }
            if !dst_r.is_null() {
                pack_dsd_to_asio_channel(
                    src,
                    f_req,
                    1,
                    sample_type_r,
                    dsd_src_msb,
                    dst_r.add(out_frame_off * bps_r),
                );
            }
        } else if pcm_bits == 32 {
            if !dst_l.is_null() && !dst_r.is_null() && sample_type_l == ASIO_ST_INT32_LSB && sample_type_r == ASIO_ST_INT32_LSB {
                let dl = dst_l.add(out_frame_off * 4);
                let dr = dst_r.add(out_frame_off * 4);
                let avail = src.len() / 8;
                let count = f_req.min(avail);
                let sp = src.as_ptr();
                for i in 0..count {
                    std::ptr::copy_nonoverlapping(sp.add(i * 8), dl.add(i * 4), 4);
                    std::ptr::copy_nonoverlapping(sp.add(i * 8 + 4), dr.add(i * 4), 4);
                }
                if count < f_req {
                    let rem = (f_req - count) * 4;
                    std::ptr::write_bytes(dl.add(count * 4), 0, rem);
                    std::ptr::write_bytes(dr.add(count * 4), 0, rem);
                }
                return;
            }
            if !dst_l.is_null() {
                pack_pcm32_to_asio_channel(src, f_req, 0, sample_type_l, dst_l.add(out_frame_off * bps_l));
            }
            if !dst_r.is_null() {
                pack_pcm32_to_asio_channel(src, f_req, 4, sample_type_r, dst_r.add(out_frame_off * bps_r));
            }
        } else {
            if !dst_l.is_null() && !dst_r.is_null() && sample_type_l == ASIO_ST_INT32_LSB && sample_type_r == ASIO_ST_INT32_LSB {
                let dl = dst_l.add(out_frame_off * 4);
                let dr = dst_r.add(out_frame_off * 4);
                let avail = src.len() / 6;
                let count = f_req.min(avail);
                for i in 0..count {
                    let s = i * 6;
                    let d = i * 4;
                    *dl.add(d) = 0;
                    *dl.add(d + 1) = src[s];
                    *dl.add(d + 2) = src[s + 1];
                    *dl.add(d + 3) = src[s + 2];
                    *dr.add(d) = 0;
                    *dr.add(d + 1) = src[s + 3];
                    *dr.add(d + 2) = src[s + 4];
                    *dr.add(d + 3) = src[s + 5];
                }
                if count < f_req {
                    let rem = (f_req - count) * 4;
                    std::ptr::write_bytes(dl.add(count * 4), 0, rem);
                    std::ptr::write_bytes(dr.add(count * 4), 0, rem);
                }
                return;
            }
            if !dst_l.is_null() {
                pack_pcm24_to_asio_channel(src, f_req, 0, sample_type_l, dst_l.add(out_frame_off * bps_l));
            }
            if !dst_r.is_null() {
                pack_pcm24_to_asio_channel(src, f_req, 3, sample_type_r, dst_r.add(out_frame_off * bps_r));
            }
        }
    };

    let f1 = (s1.len() / frame_bytes).min(buf_frames);
    if f1 > 0 {
        pack_one(s1, f1, 0);
    }

    let rem1 = s1.len() % frame_bytes;
    let (s2_rest, frames_done) = if rem1 > 0 && f1 < buf_frames && s2.len() >= frame_bytes - rem1 {
        let rem2 = frame_bytes - rem1;
        let mut split_frame = [0u8; 8];
        split_frame[..rem1].copy_from_slice(&s1[f1 * frame_bytes..]);
        split_frame[rem1..frame_bytes].copy_from_slice(&s2[..rem2]);
        pack_one(&split_frame[..frame_bytes], 1, f1);
        (&s2[rem2..], f1 + 1)
    } else {
        (s2, f1)
    };

    if frames_done < buf_frames {
        pack_one(s2_rest, buf_frames - frames_done, frames_done);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn pack_dsd_deinterleave_avx2(
    src_stereo_dsd: &[u8],
    count: usize,
    channel_offset: usize,
    flip: bool,
    dst: *mut u8,
) {
    use std::arch::x86_64::*;
    let lo_mask = _mm256_set1_epi16(0x00FF);
    let perm_idx = _mm256_setr_epi32(0, 1, 4, 5, 2, 3, 6, 7);
    let nib_mask = _mm256_set1_epi8(0x0F);
    let lut_lo = _mm256_setr_epi8(
        0x00u8 as i8, 0x80u8 as i8, 0x40u8 as i8, 0xC0u8 as i8,
        0x20u8 as i8, 0xA0u8 as i8, 0x60u8 as i8, 0xE0u8 as i8,
        0x10u8 as i8, 0x90u8 as i8, 0x50u8 as i8, 0xD0u8 as i8,
        0x30u8 as i8, 0xB0u8 as i8, 0x70u8 as i8, 0xF0u8 as i8,
        0x00u8 as i8, 0x80u8 as i8, 0x40u8 as i8, 0xC0u8 as i8,
        0x20u8 as i8, 0xA0u8 as i8, 0x60u8 as i8, 0xE0u8 as i8,
        0x10u8 as i8, 0x90u8 as i8, 0x50u8 as i8, 0xD0u8 as i8,
        0x30u8 as i8, 0xB0u8 as i8, 0x70u8 as i8, 0xF0u8 as i8,
    );
    let lut_hi = _mm256_setr_epi8(
        0x00, 0x08, 0x04, 0x0C, 0x02, 0x0A, 0x06, 0x0E,
        0x01, 0x09, 0x05, 0x0D, 0x03, 0x0B, 0x07, 0x0F,
        0x00, 0x08, 0x04, 0x0C, 0x02, 0x0A, 0x06, 0x0E,
        0x01, 0x09, 0x05, 0x0D, 0x03, 0x0B, 0x07, 0x0F,
    );
    let mut i = 0usize;
    let src_ptr = src_stereo_dsd.as_ptr();
    while i + 32 <= count {
        let v0 = _mm256_loadu_si256(src_ptr.add(i * 2) as *const __m256i);
        let v1 = _mm256_loadu_si256(src_ptr.add(i * 2 + 32) as *const __m256i);
        let (u0, u1) = if channel_offset == 0 {
            (_mm256_and_si256(v0, lo_mask), _mm256_and_si256(v1, lo_mask))
        } else {
            (_mm256_srli_epi16(v0, 8), _mm256_srli_epi16(v1, 8))
        };
        let pk = _mm256_packus_epi16(u0, u1);
        let mut res = _mm256_permutevar8x32_epi32(pk, perm_idx);
        if flip {
            let lo_n = _mm256_and_si256(res, nib_mask);
            let hi_n = _mm256_and_si256(_mm256_srli_epi16(res, 4), nib_mask);
            res = _mm256_or_si256(
                _mm256_shuffle_epi8(lut_lo, lo_n),
                _mm256_shuffle_epi8(lut_hi, hi_n),
            );
        }
        _mm256_storeu_si256(dst.add(i) as *mut __m256i, res);
        i += 32;
    }
    if flip {
        for k in i..count {
            *dst.add(k) = src_stereo_dsd[k * 2 + channel_offset].reverse_bits();
        }
    } else {
        for k in i..count {
            *dst.add(k) = src_stereo_dsd[k * 2 + channel_offset];
        }
    }
}

/// Pack interleaved stereo DSD octet pairs (`2 bytes/octet: [L, R]`) into a non-interleaved
/// ASIO DSD channel buffer (`ASIOSTDSDInt8LSB1`, `MSB1`, or `NER8`).
///
/// # Safety
/// `dst` must be valid and writable for `octets` bytes.
pub(crate) unsafe fn pack_dsd_to_asio_channel(
    src_stereo_dsd: &[u8],
    octets: usize,
    channel_offset: usize,
    sample_type: i32,
    src_msb_first: bool,
    dst: *mut u8,
) {
    let available = src_stereo_dsd.len() / 2;
    let count = octets.min(available);
    let dst_msb_first = sample_type == ASIO_ST_DSD_INT8_MSB1;
    let flip = src_msb_first != dst_msb_first;

    #[cfg(target_arch = "x86_64")]
    {
        if count >= 32 && std::is_x86_feature_detected!("avx2") {
            pack_dsd_deinterleave_avx2(src_stereo_dsd, count, channel_offset, flip, dst);
            if count < octets {
                std::ptr::write_bytes(dst.add(count), 0x69, octets - count);
            }
            return;
        }
    }

    if flip {
        for i in 0..count {
            *dst.add(i) = src_stereo_dsd[i * 2 + channel_offset].reverse_bits();
        }
    } else {
        for i in 0..count {
            *dst.add(i) = src_stereo_dsd[i * 2 + channel_offset];
        }
    }
    if count < octets {
        // 0x69 (01101001) is 50% duty cycle DSD silence (avoids -1.0 DC pop of 0x00)
        std::ptr::write_bytes(dst.add(count), 0x69, octets - count);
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

                // Probe Steinberg ASIO 2.2+ Native DSD mode.
                // Some USB DAC ASIO drivers do not implement kAsioCanDoIoFormat and return
                // ASE_NotPresent even though kAsioSetIoFormat(kAsioDSDFormat) succeeds directly.
                let mut dsd_fmt = AsioIoFormat {
                    format_type: K_ASIO_DSD_FORMAT,
                    future: [0u8; 508],
                };
                let _ = (driver.vtbl().future)(
                    driver.raw,
                    K_ASIO_CAN_DO_IO_FORMAT,
                    &mut dsd_fmt as *mut _ as *mut c_void,
                );
                if asio_future_ok((driver.vtbl().future)(
                    driver.raw,
                    K_ASIO_SET_IO_FORMAT,
                    &mut dsd_fmt as *mut _ as *mut c_void,
                )) {
                    let dsd_rates = [
                        24_576_000u32,
                        22_579_200,
                        12_288_000,
                        11_289_600,
                        6_144_000,
                        5_644_800,
                        3_072_000,
                        2_822_400,
                    ];
                    for &dr in &dsd_rates {
                        if (driver.vtbl().can_sample_rate)(driver.raw, dr as f64) == 0 {
                            supported.push(SupportedFormat {
                                rate: dr,
                                channels: 2,
                                bits: 1,
                                ext: true,
                                sub: "asio-dsd".to_string(),
                            });
                        }
                    }
                    let mut pcm_fmt = AsioIoFormat {
                        format_type: K_ASIO_PCM_FORMAT,
                        future: [0u8; 508],
                    };
                    let _ = (driver.vtbl().future)(
                        driver.raw,
                        K_ASIO_SET_IO_FORMAT,
                        &mut pcm_fmt as *mut _ as *mut c_void,
                    );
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

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(crate) struct ParsedDsdMeta {
    pub(crate) dsd_rate: u32,
    pub(crate) msb_first: bool,
    pub(crate) is_dff: bool,
    pub(crate) block_size: usize,
    pub(crate) data_offset: u64,
    pub(crate) total_octets: u64,
}

#[allow(dead_code)]
pub(crate) fn parse_dsd_header_from_reader<F>(mut read_at: F) -> Result<ParsedDsdMeta, String>
where
    F: FnMut(u64, &mut [u8]) -> std::io::Result<usize>,
{
    let mut magic16 = [0u8; 16];
    let n0 = read_at(0, &mut magic16).map_err(|e| format!("Failed to read DSD header: {}", e))?;
    if n0 < 16 {
        return Err("DSD header too short".to_string());
    }

    if &magic16[0..4] == b"DSD " {
        let mut dsd_tail = [0u8; 12];
        let n_tail = read_at(16, &mut dsd_tail)
            .map_err(|e| format!("Failed to read DSF header tail: {}", e))?;
        if n_tail < 12 {
            return Err("Truncated DSF header".to_string());
        }
        let mut fmt_chunk = [0u8; 52];
        let n2 = read_at(28, &mut fmt_chunk)
            .map_err(|e| format!("Failed to read DSF fmt chunk: {}", e))?;
        if n2 < 52 || &fmt_chunk[0..4] != b"fmt " {
            return Err("Missing 'fmt ' chunk in DSF".to_string());
        }
        let fmt_size = u64::from_le_bytes(fmt_chunk[4..12].try_into().unwrap()).max(52);
        let channels = u32::from_le_bytes(fmt_chunk[24..28].try_into().unwrap());
        let dsd_rate = u32::from_le_bytes(fmt_chunk[28..32].try_into().unwrap());
        let bits_per_sample = u32::from_le_bytes(fmt_chunk[32..36].try_into().unwrap());
        let sample_count = u64::from_le_bytes(fmt_chunk[36..44].try_into().unwrap());
        let block_size = u32::from_le_bytes(fmt_chunk[44..48].try_into().unwrap()) as usize;
        if channels != 2 || block_size == 0 || dsd_rate == 0 {
            return Err(format!(
                "Unsupported DSF params: ch={}, rate={}, block_size={}",
                channels, dsd_rate, block_size
            ));
        }

        let pos = 28 + fmt_size;
        let mut data_hdr = [0u8; 12];
        let n3 = read_at(pos, &mut data_hdr)
            .map_err(|e| format!("Failed to read DSF data header: {}", e))?;
        if n3 < 12 || &data_hdr[0..4] != b"data" {
            return Err("Missing 'data' chunk in DSF".to_string());
        }
        return Ok(ParsedDsdMeta {
            dsd_rate,
            msb_first: bits_per_sample == 8,
            is_dff: false,
            block_size,
            data_offset: pos + 12,
            total_octets: (sample_count + 7) / 8,
        });
    }

    if &magic16[0..4] == b"FRM8" && &magic16[12..16] == b"DSD " {
        let form_end = 12u64.saturating_add(u64::from_be_bytes(magic16[4..12].try_into().unwrap()));
        let mut dsd_rate = 2_822_400u32;
        let mut channels = 2u16;
        let mut pos = 16u64;
        let mut hdr = [0u8; 12];

        while pos + 12 <= form_end {
            let n = read_at(pos, &mut hdr).unwrap_or(0);
            if n < 12 {
                break;
            }
            let chunk_id = &hdr[0..4];
            let chunk_size = u64::from_be_bytes(hdr[4..12].try_into().unwrap());
            let cur_pos = pos + 12;

            if chunk_id == b"PROP" {
                let mut prop_type = [0u8; 4];
                if read_at(cur_pos, &mut prop_type).unwrap_or(0) == 4 && &prop_type == b"SND " {
                    let prop_end = cur_pos.saturating_add(chunk_size);
                    let mut sub_pos = cur_pos + 4;
                    let mut sub_hdr = [0u8; 12];
                    while sub_pos + 12 <= prop_end {
                        if read_at(sub_pos, &mut sub_hdr).unwrap_or(0) < 12 {
                            break;
                        }
                        let sub_id = &sub_hdr[0..4];
                        let sub_size = u64::from_be_bytes(sub_hdr[4..12].try_into().unwrap());
                        let sub_data = sub_pos + 12;
                        if sub_id == b"FS  " && sub_size >= 4 {
                            let mut fs_b = [0u8; 4];
                            if read_at(sub_data, &mut fs_b).unwrap_or(0) == 4 {
                                dsd_rate = u32::from_be_bytes(fs_b);
                            }
                        } else if sub_id == b"CHNL" && sub_size >= 2 {
                            let mut ch_b = [0u8; 2];
                            if read_at(sub_data, &mut ch_b).unwrap_or(0) == 2 {
                                channels = u16::from_be_bytes(ch_b);
                            }
                        } else if sub_id == b"CMPR" && sub_size >= 4 {
                            let mut cmpr = [0u8; 4];
                            if read_at(sub_data, &mut cmpr).unwrap_or(0) == 4 && &cmpr == b"DST " {
                                return Err(
                                    "DST-compressed DFF is not supported for ASIO Native DSD passthrough"
                                        .to_string(),
                                );
                            }
                        }
                        sub_pos = sub_data.saturating_add(sub_size + (sub_size & 1));
                    }
                }
            } else if chunk_id == b"DSD " {
                if channels != 2 || dsd_rate == 0 {
                    return Err(format!(
                        "Unsupported DFF params: ch={}, rate={}",
                        channels, dsd_rate
                    ));
                }
                return Ok(ParsedDsdMeta {
                    dsd_rate,
                    msb_first: true, // DSDIFF audio payload is interleaved [L, R] MSB-first
                    is_dff: true,
                    block_size: 4096,
                    data_offset: cur_pos,
                    total_octets: chunk_size / 2,
                });
            }

            pos = cur_pos.saturating_add(chunk_size + (chunk_size & 1));
        }

        return Err("Missing 'DSD ' audio chunk in DFF".to_string());
    }

    Err("Stream is not a valid DSF or DFF header".to_string())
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
fn read_exact_asio_source(
    source: &mut AsioFeedSource,
    start_offset: u64,
    dst: &mut [u8],
    stop: &AtomicBool,
) -> std::io::Result<usize> {
    let mut got = 0usize;
    while got < dst.len() {
        if stop.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "stopped"));
        }
        match source.read_at(start_offset + got as u64, &mut dst[got..], stop) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(ref e)
                if e.kind() == std::io::ErrorKind::Interrupted
                    || e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                source.report_consumer_buffer_ms(0);
                thread::sleep(Duration::from_millis(2));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(got)
}

#[cfg(target_os = "windows")]
fn parse_dsd_header_from_source(
    source: &mut AsioFeedSource,
    stop: &AtomicBool,
) -> Result<ParsedDsdMeta, String> {
    match source {
        AsioFeedSource::Direct(_) => {
            parse_dsd_header_from_reader(|off, dst| read_exact_asio_source(source, off, dst, stop))
        }
        AsioFeedSource::Http(_) => {
            // Buffer first 4 KiB header window cleanly for sequential HTTP stream parsing
            let mut prefix = vec![0u8; 4096];
            let got = read_exact_asio_source(source, 0, &mut prefix, stop)
                .map_err(|e| format!("Failed reading DSD HTTP header: {}", e))?;
            prefix.truncate(got);
            parse_dsd_header_from_reader(|off, dst| {
                let off_u = off as usize;
                if off_u >= prefix.len() {
                    return Ok(0);
                }
                let n = dst.len().min(prefix.len() - off_u);
                dst[..n].copy_from_slice(&prefix[off_u..off_u + n]);
                Ok(n)
            })
        }
    }
}

#[cfg(target_os = "windows")]
#[allow(clippy::too_many_arguments)]
fn run_asio_reader_thread(
    mut url: String,
    initial_start_byte: u64,
    initial_dsd_octet_resume: u64,
    initial_dsf: Option<ParsedDsdMeta>,
    initial_source: AsioFeedSource,
    rate: u32,
    bytes_per_frame: usize,
    ring: Arc<LockFreeByteRing>,
    pending_seek_req: Arc<AtomicU64>,
    reader_stop: Arc<AtomicBool>,
    next_track: Arc<Mutex<Option<ExclusiveGaplessNext>>>,
    gapless_boundaries: Arc<Mutex<VecDeque<(u64, String)>>>,
) {
    let _ = pin_current_thread_off_core0(1);
    let http_client = reqwest::blocking::Client::new();
    let mut source = initial_source;
    let mut current_offset = initial_start_byte;
    let mut dsf_meta = initial_dsf;
    let mut dsf_octets_emitted: u64 = initial_dsd_octet_resume;
    let mut chunk = vec![0u8; 65_536];
    let mut dff_carry: Option<u8> = None;
    let mut dsf_block_pair = dsf_meta
        .filter(|m| !m.is_dff)
        .map(|m| vec![0u8; m.block_size * 2])
        .unwrap_or_default();
    let mut dsf_interleaved = dsf_meta
        .filter(|m| !m.is_dff)
        .map(|m| vec![0u8; m.block_size * 2])
        .unwrap_or_default();
    let mut last_report_at = Instant::now();
    let mut frames_fed_total: u64 = if dsf_meta.is_some() {
        initial_dsd_octet_resume * 8
    } else {
        initial_start_byte.saturating_sub(44) / bytes_per_frame as u64
    };
    let expected_pcm_bits: u16 = if bytes_per_frame == 8 { 32 } else { 24 };

    let push_all = |bytes: &[u8], ring: &LockFreeByteRing, stop: &AtomicBool, seek_req: &AtomicU64| -> bool {
        let mut pushed = 0usize;
        while pushed < bytes.len() {
            if stop.load(Ordering::Relaxed) || seek_req.load(Ordering::Relaxed) > 0 {
                return false;
            }
            let n = ring.push_slice(&bytes[pushed..]);
            if n == 0 {
                thread::sleep(Duration::from_millis(2));
            } else {
                pushed += n;
            }
        }
        true
    };

    while !reader_stop.load(Ordering::Relaxed) {
        let req_seek = pending_seek_req.swap(0, Ordering::SeqCst);
        if req_seek > 0 {
            ring.request_flush();
            let deadline = Instant::now() + Duration::from_millis(60);
            while ring.is_flush_pending()
                && !reader_stop.load(Ordering::Relaxed)
                && Instant::now() < deadline
            {
                thread::sleep(Duration::from_millis(1));
            }
            dff_carry = None;
            if let Some(meta) = dsf_meta {
                // req_seek encodes DSD sample offset (>=1) when dsd_native is active
                let octet_target = (req_seek.saturating_sub(1) / 8).min(meta.total_octets);
                let byte_off = if meta.is_dff {
                    dsf_octets_emitted = octet_target;
                    meta.data_offset + octet_target * 2
                } else {
                    let blk_idx = (octet_target as usize) / meta.block_size;
                    dsf_octets_emitted = (blk_idx * meta.block_size) as u64;
                    meta.data_offset + (blk_idx as u64) * ((meta.block_size * 2) as u64)
                };
                frames_fed_total = dsf_octets_emitted * 8;
                match &mut source {
                    AsioFeedSource::Direct(_) => current_offset = byte_off,
                    AsioFeedSource::Http(_) => {
                        if let Ok(resp) = http_client.get(&url).header("Range", format!("bytes={}-", byte_off)).send() {
                            source = AsioFeedSource::Http(resp);
                            current_offset = byte_off;
                        }
                    }
                }
            } else {
                let aligned_seek = 44
                    + ((req_seek.saturating_sub(44)) / bytes_per_frame as u64) * bytes_per_frame as u64;
                frames_fed_total = aligned_seek.saturating_sub(44) / bytes_per_frame as u64;
                match &mut source {
                    AsioFeedSource::Direct(_) => current_offset = aligned_seek,
                    AsioFeedSource::Http(_) => {
                        if let Ok(resp) = http_client.get(&url).header("Range", format!("bytes={}-", aligned_seek)).send() {
                            source = AsioFeedSource::Http(resp);
                            current_offset = aligned_seek;
                        } else {
                            ring.set_eof(true);
                            return;
                        }
                    }
                }
            }
            continue;
        }

        if let Some(meta) = dsf_meta {
            if dsf_octets_emitted >= meta.total_octets {
                // Attempt True Gapless handoff on DSF/DFF EOF
                if let Some(next) = next_track.lock().unwrap().take() {
                    if next.rate == rate && next.dsd_native {
                        let next_src = if let Some(direct) = try_open_local_url(&next.url) {
                            Some(AsioFeedSource::Direct(direct))
                        } else {
                            http_client.get(&next.url).send().ok().map(AsioFeedSource::Http)
                        };
                        if let Some(mut s) = next_src {
                            if let Ok(next_meta) = parse_dsd_header_from_source(&mut s, &reader_stop) {
                                if next_meta.dsd_rate == meta.dsd_rate && next_meta.msb_first == meta.msb_first {
                                    gapless_boundaries
                                        .lock()
                                        .unwrap()
                                        .push_back((frames_fed_total, next.url.clone()));
                                    url = next.url;
                                    source = s;
                                    dsf_meta = Some(next_meta);
                                    current_offset = next_meta.data_offset;
                                    dsf_octets_emitted = 0;
                                    dff_carry = None;
                                    if !next_meta.is_dff && dsf_block_pair.len() != next_meta.block_size * 2 {
                                        dsf_block_pair.resize(next_meta.block_size * 2, 0);
                                        dsf_interleaved.resize(next_meta.block_size * 2, 0);
                                    }
                                    ring.set_eof(false);
                                    continue;
                                }
                            }
                        }
                    }
                }
                ring.set_eof(true);
                while !reader_stop.load(Ordering::Relaxed) && pending_seek_req.load(Ordering::Relaxed) == 0 {
                    thread::sleep(Duration::from_millis(25));
                }
                continue;
            }

            if meta.is_dff {
                // DFF audio chunk is already interleaved [L0, R0, L1, R1, ...] MSB-first pairs
                let rem_bytes = ((meta.total_octets - dsf_octets_emitted) * 2)
                    .min(chunk.len() as u64) as usize;
                let read_cap = rem_bytes.max(1);
                match source.read_at(current_offset, &mut chunk[..read_cap], &reader_stop) {
                    Ok(0) => {
                        dsf_octets_emitted = meta.total_octets;
                    }
                    Ok(n) => {
                        current_offset += n as u64;
                        let mut start_off = 0usize;
                        if let Some(prev_b) = dff_carry.take() {
                            let pair = [prev_b, chunk[0]];
                            if !push_all(&pair, &ring, &reader_stop, &pending_seek_req) {
                                continue;
                            }
                            dsf_octets_emitted += 1;
                            frames_fed_total += 8;
                            start_off = 1;
                        }
                        let rem = n - start_off;
                        let even_len = rem & !1;
                        if even_len > 0 {
                            if push_all(&chunk[start_off..start_off + even_len], &ring, &reader_stop, &pending_seek_req) {
                                let octs = (even_len / 2) as u64;
                                dsf_octets_emitted += octs;
                                frames_fed_total += octs * 8;
                            }
                        }
                        if (rem & 1) == 1 {
                            dff_carry = Some(chunk[start_off + even_len]);
                        }
                    }
                    Err(ref e)
                        if e.kind() == std::io::ErrorKind::Interrupted
                            || e.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => {
                        dsf_octets_emitted = meta.total_octets;
                    }
                }
            } else {
                let pair_len = meta.block_size * 2;
                match read_exact_asio_source(&mut source, current_offset, &mut dsf_block_pair[..pair_len], &reader_stop) {
                    Ok(n) if n == pair_len => {
                        current_offset += pair_len as u64;
                        let valid_octets = (meta.total_octets - dsf_octets_emitted)
                            .min(meta.block_size as u64) as usize;
                        for i in 0..valid_octets {
                            dsf_interleaved[i * 2] = dsf_block_pair[i];
                            dsf_interleaved[i * 2 + 1] = dsf_block_pair[meta.block_size + i];
                        }
                        dsf_octets_emitted += valid_octets as u64;
                        if push_all(&dsf_interleaved[..valid_octets * 2], &ring, &reader_stop, &pending_seek_req) {
                            frames_fed_total += (valid_octets * 8) as u64;
                        }
                    }
                    _ => {
                        dsf_octets_emitted = meta.total_octets;
                    }
                }
            }
        } else {
            if ring.available_write() < chunk.len() {
                if last_report_at.elapsed() >= Duration::from_millis(40) {
                    let ms = (((ring.available_read() as u64).saturating_mul(1000))
                        / (rate as u64).saturating_mul(bytes_per_frame as u64).max(1)) as u32;
                    source.report_consumer_buffer_ms(ms);
                    last_report_at = Instant::now();
                }
                thread::sleep(Duration::from_millis(3));
                continue;
            }

            match source.read_at(current_offset, &mut chunk, &reader_stop) {
                Ok(0) => {
                    // Attempt True Gapless handoff on PCM WAV EOF
                    if let Some(next) = next_track.lock().unwrap().take() {
                        if next.rate == rate && !next.dsd_native {
                            let next_src = if let Some(direct) = try_open_local_url(&next.url) {
                                Some(AsioFeedSource::Direct(direct))
                            } else {
                                http_client.get(&next.url).send().ok().map(AsioFeedSource::Http)
                            };
                            if let Some(mut s) = next_src {
                                let mut nh = [0u8; 44];
                                if let Ok(44) = read_exact_asio_source(&mut s, 0, &mut nh, &reader_stop) {
                                    if &nh[0..4] == b"RIFF" && &nh[8..12] == b"WAVE" {
                                        let hr = u32::from_le_bytes([nh[24], nh[25], nh[26], nh[27]]);
                                        let hb = u16::from_le_bytes([nh[34], nh[35]]);
                                        let nb = if hb == 32 { 32 } else { 24 };
                                        if hr == rate && nb == expected_pcm_bits {
                                            gapless_boundaries
                                                .lock()
                                                .unwrap()
                                                .push_back((frames_fed_total, next.url.clone()));
                                            url = next.url;
                                            source = s;
                                            current_offset = 44;
                                            ring.set_eof(false);
                                            continue;
                                        }
                                    }
                                }
                            }
                        }
                    }

                    ring.set_eof(true);
                    while !reader_stop.load(Ordering::Relaxed) && pending_seek_req.load(Ordering::Relaxed) == 0 {
                        thread::sleep(Duration::from_millis(25));
                    }
                }
                Ok(n) => {
                    current_offset += n as u64;
                    if push_all(&chunk[..n], &ring, &reader_stop, &pending_seek_req) {
                        frames_fed_total += (n / bytes_per_frame) as u64;
                    }
                }
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::Interrupted
                        || e.kind() == std::io::ErrorKind::WouldBlock =>
                {
                    let ms = (((ring.available_read() as u64).saturating_mul(1000))
                        / (rate as u64).saturating_mul(bytes_per_frame as u64).max(1)) as u32;
                    source.report_consumer_buffer_ms(ms);
                    last_report_at = Instant::now();
                    thread::sleep(Duration::from_millis(2));
                }
                Err(e) => {
                    tracing::warn!("ASIO stream reader error: {}", e);
                    ring.set_eof(true);
                    return;
                }
            }
        }

        if last_report_at.elapsed() >= Duration::from_millis(40) {
            let ms = if let Some(meta) = dsf_meta {
                let octets_in_ring = (ring.available_read() / 2) as u64;
                ((octets_in_ring.saturating_mul(8) * 1000) / (meta.dsd_rate as u64).max(1)) as u32
            } else {
                (((ring.available_read() as u64).saturating_mul(1000))
                    / (rate as u64).saturating_mul(bytes_per_frame as u64).max(1)) as u32
            };
            source.report_consumer_buffer_ms(ms);
            last_report_at = Instant::now();
        }
    }
}

#[cfg(target_os = "windows")]
static LAST_ASIO_SIG: Mutex<Option<(String, u32, bool)>> = Mutex::new(None);

#[cfg(target_os = "windows")]
struct AsioCallbackCtx {
    ring: Arc<LockFreeByteRing>,
    paused: Arc<AtomicBool>,
    stop_signal: Arc<AtomicBool>,
    buf_frames: usize,
    frame_bytes: usize,
    pcm_bits: u16,
    dsd_native: bool,
    dsd_src_msb: bool,
    prebuf_bytes: usize,
    reprime_bytes: usize,
    sample_type_l: i32,
    sample_type_r: i32,
    ch_buf_l: [*mut u8; 2],
    ch_buf_r: [*mut u8; 2],
    mmcss_promoted: AtomicBool,
    preroll_units_remaining: AtomicU64,
    audio_started: AtomicBool,
    startup_wait_units_remaining: AtomicU64,
    reset_requested: AtomicBool,
    driver_muting: AtomicBool,
    repriming: AtomicBool,
    /// Times the driver has asked for audio
    switches: AtomicU64,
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
        self.switches.fetch_add(1, Ordering::Relaxed);
        if !self.mmcss_promoted.swap(true, Ordering::Relaxed) {
            ensure_current_thread_pro_audio();
            let _ = pin_current_thread_off_core0(0);
        }
        let idx = if double_buf_idx == 1 { 1 } else { 0 };
        let dst_l = self.ch_buf_l[idx];
        let dst_r = self.ch_buf_r[idx];
        let bps_l = bytes_per_sample_for_type(self.sample_type_l);
        let bps_r = bytes_per_sample_for_type(self.sample_type_r);
        let silence_byte: u8 = if self.dsd_native { 0x69 } else { 0x00 };

        let zero_outputs = || {
            if !dst_l.is_null() {
                std::ptr::write_bytes(dst_l, silence_byte, self.buf_frames * bps_l);
            }
            if !dst_r.is_null() {
                std::ptr::write_bytes(dst_r, silence_byte, self.buf_frames * bps_r);
            }
        };

        if self.paused.load(Ordering::Acquire)
            || self.stop_signal.load(Ordering::Acquire)
            || self.driver_muting.load(Ordering::Acquire)
        {
            self.ring.ack_flush_if_pending();
            zero_outputs();
            if self.use_output_ready && self.driver_raw != 0 {
                let raw = self.driver_raw as *mut c_void;
                let vtbl = &*(*(raw as *const *const IAsioVtbl));
                let _ = (vtbl.output_ready)(raw);
            }
            return;
        }

        // DAC PLL / relay clock-lock silence pre-roll before consuming audio
        let pre = self.preroll_units_remaining.load(Ordering::Relaxed);
        if pre > 0 {
            let dec = pre.min(self.buf_frames as u64);
            self.preroll_units_remaining.fetch_sub(dec, Ordering::Relaxed);
            self.ring.ack_flush_if_pending();
            zero_outputs();
            if self.use_output_ready && self.driver_raw != 0 {
                let raw = self.driver_raw as *mut c_void;
                let vtbl = &*(*(raw as *const *const IAsioVtbl));
                let _ = (vtbl.output_ready)(raw);
            }
            return;
        }

        if !self.audio_started.load(Ordering::Relaxed) {
            let wait_rem = self.startup_wait_units_remaining.load(Ordering::Relaxed);
            if wait_rem > 0 && !self.ring.is_eof() && self.ring.available_read() < self.prebuf_bytes {
                let dec = wait_rem.min(self.buf_frames as u64);
                self.startup_wait_units_remaining.fetch_sub(dec, Ordering::Relaxed);
                self.ring.ack_flush_if_pending();
                zero_outputs();
                if self.use_output_ready && self.driver_raw != 0 {
                    let raw = self.driver_raw as *mut c_void;
                    let vtbl = &*(*(raw as *const *const IAsioVtbl));
                    let _ = (vtbl.output_ready)(raw);
                }
                return;
            }
            self.audio_started.store(true, Ordering::Relaxed);
        }

        let mut reprime = self.repriming.load(Ordering::Relaxed);
        if reprime && (self.ring.available_read() >= self.reprime_bytes || self.ring.is_eof()) {
            reprime = false;
            self.repriming.store(false, Ordering::Relaxed);
        }

        let bytes_needed = self.buf_frames * self.frame_bytes;
        let (valid_bytes, eof_drained) = if reprime {
            self.ring.ack_flush_if_pending();
            (0usize, false)
        } else {
            let res = self.ring.pop_slices_aligned(self.frame_bytes, bytes_needed, |s1, s2| {
                if !s1.is_empty() || !s2.is_empty() {
                    pack_split_slices_to_asio(
                        s1,
                        s2,
                        self.buf_frames,
                        self.frame_bytes,
                        self.pcm_bits,
                        self.dsd_native,
                        self.dsd_src_msb,
                        self.sample_type_l,
                        self.sample_type_r,
                        dst_l,
                        dst_r,
                    );
                }
            });
            if res.0 == 0 && !res.1 && self.ring.available_read() < self.frame_bytes {
                self.repriming.store(true, Ordering::Relaxed);
            }
            res
        };

        if valid_bytes == 0 {
            zero_outputs();
            if eof_drained {
                self.eof_reached.store(true, Ordering::Release);
            } else if !reprime {
                self.underruns.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            let frames_read = valid_bytes / self.frame_bytes;
            if self.dsd_native {
                self.frames_played
                    .fetch_add((frames_read * 8) as u64, Ordering::Relaxed);
            } else {
                self.frames_played
                    .fetch_add(frames_read as u64, Ordering::Relaxed);
            }

            if frames_read < self.buf_frames {
                if eof_drained {
                    self.eof_reached.store(true, Ordering::Release);
                } else {
                    self.underruns.fetch_add(1, Ordering::Relaxed);
                    self.repriming.store(true, Ordering::Relaxed);
                }
            }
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
        3 => {
            // kAsioResetRequest
            let ptr = ACTIVE_ASIO_CTX.load(Ordering::Acquire);
            if !ptr.is_null() {
                (*ptr).reset_requested.store(true, Ordering::Release);
            }
            1
        }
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
    active_frame_bytes: &Arc<Mutex<u16>>,
    next_track: &Arc<Mutex<Option<ExclusiveGaplessNext>>>,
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
        let _mmcss_guard = MmcssGuard::enter_pro_audio();
        let _ = pin_current_thread_off_core0(0);

        let result = (|| -> Result<(), String> {
            let is_dsd_native = opts.dsd_native || opts.rate >= 2_822_400;
            let mut hint_bits: u16 = if opts.pcm_bits == Some(32) || opts.url.contains("bits=32") {
                32
            } else {
                24
            };
            let mut resume_byte_pos = opts.start_byte;
            let mut resume_dsd_octets = 0u64;
            let mut resume_frames_played = 0u64;
            let mut recovery_attempts = 0u8;
            const MAX_RESET_RECOVERIES: u8 = 2;

            loop {
                let hint_bpf: usize = if is_dsd_native {
                    2
                } else if hint_bits == 32 {
                    8
                } else {
                    6
                };
                let init_req_offset = if resume_byte_pos == 0 || is_dsd_native {
                    0
                } else {
                    44 + ((resume_byte_pos.saturating_sub(44)) / hint_bpf as u64) * hint_bpf as u64
                };

                let mut initial_source = if let Some(direct_reader) = try_open_local_url(&opts.url) {
                    AsioFeedSource::Direct(direct_reader)
                } else {
                    let http_client = reqwest::blocking::Client::new();
                    let resp = http_client
                        .get(&opts.url)
                        .header("Range", format!("bytes={}-", init_req_offset))
                        .send()
                        .map_err(|e| format!("Failed to connect to audio stream: {}", e))?;
                    AsioFeedSource::Http(resp)
                };

                let hdr_stop = Arc::new(AtomicBool::new(false));
                let mut dsf_meta: Option<ParsedDsdMeta> = None;
                let mut detected_pcm_bits = hint_bits;
                let mut initial_start = init_req_offset;
                let mut dsd_oct_start = 0u64;
                let mut hdr_leftover: Vec<u8> = Vec::new();

                if is_dsd_native {
                    let parsed = parse_dsd_header_from_source(&mut initial_source, &hdr_stop)?;
                    if resume_dsd_octets > 0 {
                        if parsed.is_dff {
                            dsd_oct_start = resume_dsd_octets.min(parsed.total_octets);
                            initial_start = parsed.data_offset + dsd_oct_start * 2;
                        } else {
                            let blk_idx = (resume_dsd_octets as usize) / parsed.block_size;
                            dsd_oct_start = (blk_idx * parsed.block_size) as u64;
                            initial_start =
                                parsed.data_offset + (blk_idx as u64) * ((parsed.block_size * 2) as u64);
                        }
                        if matches!(initial_source, AsioFeedSource::Http(_)) {
                            let http_client = reqwest::blocking::Client::new();
                            let resp = http_client
                                .get(&opts.url)
                                .header("Range", format!("bytes={}-", initial_start))
                                .send()
                                .map_err(|e| format!("Failed to resume ASIO DSD HTTP stream: {}", e))?;
                            initial_source = AsioFeedSource::Http(resp);
                        }
                    } else {
                        initial_start = parsed.data_offset;
                    }
                    dsf_meta = Some(parsed);
                } else if init_req_offset == 0 {
                    let mut hdr = [0u8; 44];
                    let got = read_exact_asio_source(&mut initial_source, 0, &mut hdr, &hdr_stop)
                        .map_err(|e| format!("Failed reading WAV header: {}", e))?;
                    if got == 44 && &hdr[0..4] == b"RIFF" && &hdr[8..12] == b"WAVE" {
                        let b = u16::from_le_bytes([hdr[34], hdr[35]]);
                        detected_pcm_bits = if b == 32 { 32 } else { 24 };
                        hint_bits = detected_pcm_bits;
                        initial_start = 44;
                    } else {
                        initial_start = got as u64;
                        hdr_leftover.extend_from_slice(&hdr[..got]);
                    }
                }

                let mut driver = AsioDriverHandle::open_and_init(&info.clsid)?;
                let rate = if let Some(meta) = dsf_meta {
                    meta.dsd_rate
                } else {
                    opts.rate.max(44_100)
                };

                if dsf_meta.is_some() {
                    let mut dsd_fmt = AsioIoFormat {
                        format_type: K_ASIO_DSD_FORMAT,
                        future: [0u8; 508],
                    };
                    let set_io = (driver.vtbl().future)(
                        driver.raw,
                        K_ASIO_SET_IO_FORMAT,
                        &mut dsd_fmt as *mut _ as *mut c_void,
                    );
                    if !asio_future_ok(set_io) {
                        return Err(driver.driver_error(
                            "ASIO driver rejected Native DSD IO format (kAsioSetIoFormat)",
                            set_io,
                        ));
                    }
                }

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
                let is_dsd = dsf_meta.is_some();
                // Per Steinberg ASIO 2.2 DSD specification, getBufferSize() and createBuffers()
                // express DSD buffer size in 1-bit DSD samples (8 bits = 1 byte per channel).
                let asio_buf_samples = if is_dsd {
                    let lo = min_sz.max(512);
                    let hi = if max_sz >= lo { max_sz.min(524_288) } else { 524_288 };
                    let raw = if pref_sz > 0 {
                        pref_sz.clamp(lo, hi)
                    } else if max_sz > 0 {
                        max_sz.clamp(lo, hi)
                    } else {
                        16_384
                    };
                    ((raw as usize) & !7).max(512)
                } else if pref_sz > 0 {
                    let lo = min_sz.max(64);
                    let hi = if max_sz >= lo { max_sz.min(16_384) } else { 16_384 };
                    pref_sz.clamp(lo, hi) as usize
                } else if max_sz > 0 {
                    max_sz.clamp(64, 4096) as usize
                } else {
                    512usize
                };
                // Processing units per callback: PCM frames (PCM mode) or DSD octets/bytes (DSD mode).
                let buf_frames = if is_dsd {
                    asio_buf_samples / 8
                } else {
                    asio_buf_samples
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

                let bytes_per_frame = if dsf_meta.is_some() {
                    2usize // stereo interleaved DSD octet-frames
                } else if detected_pcm_bits == 32 {
                    8usize
                } else {
                    6usize
                };
                *active_frame_bytes.lock().unwrap() = bytes_per_frame as u16;

                let ring_target_bytes = if dsf_meta.is_some() {
                    ((rate as usize / 8).saturating_mul(2).saturating_mul(3)).max(512 * 1024)
                } else {
                    (rate as usize)
                        .saturating_mul(bytes_per_frame)
                        .saturating_mul(3)
                        .max(256 * 1024)
                };
                let ring = Arc::new(LockFreeByteRing::new(ring_target_bytes.min(24 * 1024 * 1024)));
                if !hdr_leftover.is_empty() {
                    let _ = ring.push_slice(&hdr_leftover);
                }

                let prebuf_bytes = if dsf_meta.is_some() {
                    (((rate as usize / 8).saturating_mul(600) / 1000).max(buf_frames * 4)) * 2
                } else {
                    ((rate as usize).saturating_mul(600) / 1000).max(buf_frames * 4) * bytes_per_frame
                }
                .min(ring.capacity() / 2);
                let reprime_bytes = if dsf_meta.is_some() {
                    (((rate as usize / 8).saturating_mul(250) / 1000).max(buf_frames * 4)) * 2
                } else {
                    (((rate as usize).saturating_mul(250) / 1000).max(buf_frames * 4)) * bytes_per_frame
                }
                .min(prebuf_bytes);

                let pending_seek_req = Arc::new(AtomicU64::new(0));
                let reader_stop = Arc::new(AtomicBool::new(false));
                let gapless_boundaries: Arc<Mutex<VecDeque<(u64, String)>>> =
                    Arc::new(Mutex::new(VecDeque::new()));

                let reader_ring = ring.clone();
                let reader_url = opts.url.clone();
                let reader_seek = pending_seek_req.clone();
                let reader_stop_c = reader_stop.clone();
                let reader_next = next_track.clone();
                let reader_bounds = gapless_boundaries.clone();
                let reader_handle = thread::Builder::new()
                    .name("asio-stream-reader".to_string())
                    .spawn(move || {
                        run_asio_reader_thread(
                            reader_url,
                            initial_start,
                            dsd_oct_start,
                            dsf_meta,
                            initial_source,
                            rate,
                            bytes_per_frame,
                            reader_ring,
                            reader_seek,
                            reader_stop_c,
                            reader_next,
                            reader_bounds,
                        );
                    })
                    .map_err(|e| format!("Failed to spawn ASIO reader thread: {}", e))?;

                let deadline = Instant::now() + Duration::from_millis(4000);
                while ring.available_read() < prebuf_bytes
                    && !ring.is_eof()
                    && !stop_signal.load(Ordering::SeqCst)
                    && Instant::now() < deadline
                {
                    thread::sleep(Duration::from_millis(8));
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
                    asio_buf_samples as i32,
                    &mut callbacks,
                );
                if cb_res != 0 {
                    reader_stop.store(true, Ordering::SeqCst);
                    let _ = reader_handle.join();
                    return Err(driver.driver_error("ASIO createBuffers failed", cb_res));
                }
                driver.buffers_created = true;

                let use_output_ready = (driver.vtbl().output_ready)(driver.raw) == 0;
                let initial_stream_pos = initial_start;
                let sig = (info.name.clone(), rate, is_dsd);
                let rate_or_mode_changed = {
                    let mut guard = LAST_ASIO_SIG.lock().unwrap();
                    let changed = guard.as_ref().map(|prev| *prev != sig).unwrap_or(true);
                    *guard = Some(sig);
                    changed
                };
                let preroll_ms = crate::compute_dac_preroll_ms(
                    rate_or_mode_changed,
                    is_dsd,
                    crate::is_live_input_url(&opts.url),
                    opts.start_byte > 0,
                );
                let preroll_units = if preroll_ms == 0 {
                    0
                } else if is_dsd {
                    ((rate as u64 / 8).saturating_mul(preroll_ms) / 1000).max(buf_frames as u64)
                } else {
                    ((rate as u64).saturating_mul(preroll_ms) / 1000).max(buf_frames as u64)
                };
                let startup_wait_units = if is_dsd {
                    (rate as u64 / 8).saturating_mul(3)
                } else {
                    (rate as u64).saturating_mul(3)
                };

                // Pre-fill both ASIO double-buffers with format-correct silence before starting driver
                let bps_l = bytes_per_sample_for_type(ch_l.sample_type);
                let bps_r = bytes_per_sample_for_type(ch_r.sample_type);
                let init_silence_byte: u8 = if is_dsd { 0x69 } else { 0x00 };
                for buf_idx in 0..2 {
                    let p_l = buf_infos[0].buffers[buf_idx] as *mut u8;
                    let p_r = buf_infos[1].buffers[buf_idx] as *mut u8;
                    if !p_l.is_null() {
                        std::ptr::write_bytes(p_l, init_silence_byte, buf_frames * bps_l);
                    }
                    if !p_r.is_null() {
                        std::ptr::write_bytes(p_r, init_silence_byte, buf_frames * bps_r);
                    }
                }

                let ctx = Box::new(AsioCallbackCtx {
                    ring: ring.clone(),
                    paused: paused.clone(),
                    stop_signal: stop_signal.clone(),
                    buf_frames,
                    frame_bytes: bytes_per_frame,
                    pcm_bits: detected_pcm_bits,
                    dsd_native: is_dsd,
                    dsd_src_msb: dsf_meta.map(|m| m.msb_first).unwrap_or(false),
                    prebuf_bytes,
                    reprime_bytes,
                    sample_type_l: ch_l.sample_type,
                    sample_type_r: ch_r.sample_type,
                    ch_buf_l: [buf_infos[0].buffers[0] as *mut u8, buf_infos[0].buffers[1] as *mut u8],
                    ch_buf_r: [buf_infos[1].buffers[0] as *mut u8, buf_infos[1].buffers[1] as *mut u8],
                    mmcss_promoted: AtomicBool::new(false),
                    preroll_units_remaining: AtomicU64::new(preroll_units),
                    audio_started: AtomicBool::new(opts.start_byte > 0),
                    startup_wait_units_remaining: AtomicU64::new(startup_wait_units),
                    reset_requested: AtomicBool::new(false),
                    driver_muting: AtomicBool::new(false),
                    repriming: AtomicBool::new(false),
                    switches: AtomicU64::new(0),
                    frames_played: AtomicU64::new(resume_frames_played),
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
                    reader_stop.store(true, Ordering::SeqCst);
                    let _ = reader_handle.join();
                    return Err(driver.driver_error("ASIO start failed", start_res));
                }
                driver.started = true;

                emit_event(serde_json::json!({
                    "ev": "ready",
                    "rate": rate,
                    "bits": if dsf_meta.is_some() { 1 } else { detected_pcm_bits },
                    "dsdNative": dsf_meta.is_some(),
                    "driver": info.name,
                    "bufferFrames": asio_buf_samples,
                    "sampleType": ch_l.sample_type
                }));

                let mut track_base_frame: u64 = 0;
                let mut last_report = Instant::now();
                let capture_session = (!is_dsd && opts.url.contains("/capture-rx/"))
                    .then(crate::drift::new_output_session);
                let mut reset_triggered = false;
                let mut last_switches = 0;
                let mut idle_turns = 0u32;
                let mut device_lost = false;
                while !stop_signal.load(Ordering::SeqCst) {
                    let req_seek = seek_byte.swap(0, Ordering::SeqCst);
                    if req_seek > 0 {
                        gapless_boundaries.lock().unwrap().clear();
                        pending_seek_req.store(req_seek, Ordering::SeqCst);
                        (*ctx_ptr).preroll_units_remaining.store(0, Ordering::Release);
                        (*ctx_ptr).audio_started.store(true, Ordering::Release);
                        (*ctx_ptr).repriming.store(false, Ordering::Relaxed);
                        (*ctx_ptr).eof_reached.store(false, Ordering::Release);
                        let seek_frames = if dsf_meta.is_some() {
                            req_seek.saturating_sub(1)
                        } else {
                            req_seek.saturating_sub(44) / bytes_per_frame as u64
                        };
                        (*ctx_ptr).frames_played.store(seek_frames, Ordering::Relaxed);
                        (*ctx_ptr).bytes_played.store(req_seek, Ordering::Relaxed);
                        track_base_frame = 0;
                    }

                    let cur_frames_played = (*ctx_ptr).frames_played.load(Ordering::Relaxed);
                    if let Ok(mut bounds) = gapless_boundaries.lock() {
                        while let Some((bf, _)) = bounds.front() {
                            if cur_frames_played >= *bf {
                                let (boundary_frame, next_url) = bounds.pop_front().unwrap();
                                track_base_frame = boundary_frame;
                                emit_event(serde_json::json!({
                                    "ev": "gapless_advance",
                                    "url": next_url
                                }));
                            } else {
                                break;
                            }
                        }
                    }

                    if (*ctx_ptr).reset_requested.load(Ordering::Acquire) {
                        reset_triggered = true;
                        break;
                    }

                    // A driver whose device has gone away asks for no more audio. Counted in turns of
                    // this loop, so that the computer may sleep in between.
                    let switches = (*ctx_ptr).switches.load(Ordering::Relaxed);
                    idle_turns = if switches == last_switches { idle_turns + 1 } else { 0 };
                    last_switches = switches;
                    if idle_turns >= 250 {
                        device_lost = true;
                        break;
                    }

                    if (*ctx_ptr).eof_reached.load(Ordering::Acquire) {
                        emit_event(serde_json::json!({ "ev": "eof" }));
                        break;
                    }

                    if let Some(session) = capture_session {
                        if (*ctx_ptr).audio_started.load(Ordering::Relaxed)
                            && !(*ctx_ptr).repriming.load(Ordering::Relaxed)
                            && !paused.load(Ordering::Relaxed)
                        {
                            let frames = ring.available_read() / bytes_per_frame;
                            crate::drift::publish_buffered_ms(
                                session,
                                frames as f64 * 1000.0 / rate as f64,
                            );
                        }
                    }

                    if last_report.elapsed() >= Duration::from_millis(200) {
                        let audible_frames = cur_frames_played.saturating_sub(track_base_frame);
                        let bytes = (*ctx_ptr).bytes_played.load(Ordering::Relaxed);
                        let sec = audible_frames as f64 / rate as f64;
                        let underruns = (*ctx_ptr).underruns.load(Ordering::Relaxed);
                        emit_event(serde_json::json!({
                            "ev": "pos",
                            "audible": audible_frames,
                            "sec": sec,
                            "bytes": bytes,
                            "underruns": underruns
                        }));
                        last_report = Instant::now();
                    }

                    thread::sleep(Duration::from_millis(20));
                }

                // Graceful mute: let ASIO double-buffers flush with digital silence before stopping driver
                (*ctx_ptr).driver_muting.store(true, Ordering::Release);
                let mute_ms = if dsf_meta.is_some() {
                    ((buf_frames as u64 * 1000) / (rate / 8).max(1) as u64).clamp(10, 35)
                } else {
                    ((buf_frames as u64 * 1000) / rate.max(1) as u64).clamp(10, 35)
                };
                thread::sleep(Duration::from_millis(mute_ms));
                driver.dispose_and_stop();
                if dsf_meta.is_some() {
                    let mut pcm_fmt = AsioIoFormat {
                        format_type: K_ASIO_PCM_FORMAT,
                        future: [0u8; 508],
                    };
                    let _ = (driver.vtbl().future)(
                        driver.raw,
                        K_ASIO_SET_IO_FORMAT,
                        &mut pcm_fmt as *mut _ as *mut c_void,
                    );
                }
                ACTIVE_ASIO_CTX.store(std::ptr::null_mut(), Ordering::SeqCst);
                thread::sleep(Duration::from_millis(10));
                let last_frames = (*ctx_ptr).frames_played.load(Ordering::Relaxed);
                let last_bytes = (*ctx_ptr).bytes_played.load(Ordering::Relaxed);
                drop(Box::from_raw(ctx_ptr));

                reader_stop.store(true, Ordering::SeqCst);
                let _ = reader_handle.join();

                if reset_triggered && !stop_signal.load(Ordering::SeqCst) {
                    if recovery_attempts < MAX_RESET_RECOVERIES {
                        recovery_attempts += 1;
                        resume_frames_played = last_frames;
                        if dsf_meta.is_some() {
                            resume_dsd_octets = last_frames / 8;
                        } else {
                            resume_byte_pos = last_bytes.max(44);
                        }
                        emit_event(serde_json::json!({
                            "ev": "asio_reset",
                            "recovering": true,
                            "attempt": recovery_attempts
                        }));
                        thread::sleep(Duration::from_millis(150));
                        continue;
                    } else {
                        emit_event(serde_json::json!({
                            "ev": "asio_reset",
                            "recovering": false
                        }));
                        device_lost = true;
                    }
                }
                if device_lost && !stop_signal.load(Ordering::SeqCst) {
                    return Err(crate::wasapi_exclusive::DEVICE_LOST.to_string());
                }
                break;
            }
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
    _active_frame_bytes: &Arc<Mutex<u16>>,
    _next_track: &Arc<Mutex<Option<ExclusiveGaplessNext>>>,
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
        assert_eq!(std::mem::size_of::<AsioIoFormat>(), 512);
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<AsioBufferInfo>(), 24);
            assert_eq!(std::mem::size_of::<AsioCallbacks>(), 32);
        }
    }

    #[test]
    fn test_pack_pcm32_and_dsd_to_asio_channel() {
        // Two stereo 32-bit frames (16 bytes)
        let f0_l = 0x1234_5678i32.to_le_bytes();
        let f0_r = (-0x1234_5678i32).to_le_bytes();
        let f1_l = i32::MAX.to_le_bytes();
        let f1_r = i32::MIN.to_le_bytes();
        let mut src32 = [0u8; 16];
        src32[0..4].copy_from_slice(&f0_l);
        src32[4..8].copy_from_slice(&f0_r);
        src32[8..12].copy_from_slice(&f1_l);
        src32[12..16].copy_from_slice(&f1_r);

        unsafe {
            let mut out_l = [0u8; 8];
            pack_pcm32_to_asio_channel(&src32, 2, 0, ASIO_ST_INT32_LSB, out_l.as_mut_ptr());
            assert_eq!(&out_l[0..4], &f0_l);
            assert_eq!(&out_l[4..8], &f1_l);

            let mut out_f32 = [0u8; 8];
            pack_pcm32_to_asio_channel(&src32, 2, 4, ASIO_ST_FLOAT32_LSB, out_f32.as_mut_ptr());
            let r1 = f32::from_le_bytes(out_f32[4..8].try_into().unwrap());
            assert!((r1 - (-1.0f32)).abs() < 1e-6);

            // DSD stereo octets [L0, R0, L1, R1]
            let src_dsd = [0b1011_0001u8, 0x69, 0x0F, 0xF0];
            let mut out_dsd_lsb = [0u8; 3];
            pack_dsd_to_asio_channel(&src_dsd, 3, 0, ASIO_ST_DSD_INT8_LSB1, false, out_dsd_lsb.as_mut_ptr());
            assert_eq!(out_dsd_lsb, [0b1011_0001u8, 0x0F, 0x69]);

            let mut out_dsd_msb = [0u8; 2];
            pack_dsd_to_asio_channel(&src_dsd, 2, 0, ASIO_ST_DSD_INT8_MSB1, false, out_dsd_msb.as_mut_ptr());
            assert_eq!(out_dsd_msb, [0b1011_0001u8.reverse_bits(), 0x0Fu8.reverse_bits()]);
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

    #[test]
    fn test_pack_split_slices_wraparound_pcm24_pcm32_and_dsd() {
        unsafe {
            // 1. PCM24: 3 frames (18 bytes), split mid-frame at byte 9 (1 full frame + 3 bytes of frame 1)
            let src24: [u8; 18] = [
                0x11, 0x22, 0x33, 0x44, 0x55, 0x66,
                0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC,
                0xDD, 0xEE, 0xFF, 0x01, 0x02, 0x03,
            ];
            let mut l24 = [0u8; 12]; // 4 frames * 3 bytes
            let mut r24 = [0u8; 12];
            pack_split_slices_to_asio(
                &src24[..9],
                &src24[9..],
                4,
                6,
                24,
                false,
                false,
                ASIO_ST_INT24_LSB,
                ASIO_ST_INT24_LSB,
                l24.as_mut_ptr(),
                r24.as_mut_ptr(),
            );
            assert_eq!(l24, [0x11, 0x22, 0x33, 0x77, 0x88, 0x99, 0xDD, 0xEE, 0xFF, 0x00, 0x00, 0x00]);
            assert_eq!(r24, [0x44, 0x55, 0x66, 0xAA, 0xBB, 0xCC, 0x01, 0x02, 0x03, 0x00, 0x00, 0x00]);

            // 2. PCM32: 2 frames (16 bytes), split mid-frame at byte 11
            let src32: [u8; 16] = [
                0x01, 0x02, 0x03, 0x04, 0x11, 0x12, 0x13, 0x14,
                0x21, 0x22, 0x23, 0x24, 0x31, 0x32, 0x33, 0x34,
            ];
            let mut l32 = [0u8; 12]; // 3 frames * 4 bytes
            let mut r32 = [0u8; 12];
            pack_split_slices_to_asio(
                &src32[..11],
                &src32[11..],
                3,
                8,
                32,
                false,
                false,
                ASIO_ST_INT32_LSB,
                ASIO_ST_INT32_LSB,
                l32.as_mut_ptr(),
                r32.as_mut_ptr(),
            );
            assert_eq!(l32, [0x01, 0x02, 0x03, 0x04, 0x21, 0x22, 0x23, 0x24, 0x00, 0x00, 0x00, 0x00]);
            assert_eq!(r32, [0x11, 0x12, 0x13, 0x14, 0x31, 0x32, 0x33, 0x34, 0x00, 0x00, 0x00, 0x00]);

            // 3. Native DSD: 2 octets (4 bytes), split mid-octet at byte 3, buf_frames=4 -> 0x69 silence pad
            let src_dsd: [u8; 4] = [0xAA, 0xBB, 0xCC, 0xDD];
            let mut ld = [0u8; 4];
            let mut rd = [0u8; 4];
            pack_split_slices_to_asio(
                &src_dsd[..3],
                &src_dsd[3..],
                4,
                2,
                1,
                true,
                false,
                ASIO_ST_DSD_INT8_LSB1,
                ASIO_ST_DSD_INT8_LSB1,
                ld.as_mut_ptr(),
                rd.as_mut_ptr(),
            );
            assert_eq!(ld, [0xAA, 0xCC, 0x69, 0x69]);
            assert_eq!(rd, [0xBB, 0xDD, 0x69, 0x69]);
        }
    }

    #[test]
    fn test_avx2_and_scalar_asio_packing_bit_exact() {
        unsafe {
            // 19 stereo 32-bit frames (non-multiple of 8 so AVX2 body + scalar tail both execute)
            let frames = 19usize;
            let mut src32 = Vec::with_capacity(frames * 8);
            for i in 0..frames {
                let l = ((i as i32) * 123_456 + 7).to_le_bytes();
                let r = (-((i as i32) * 65_432 + 13)).to_le_bytes();
                src32.extend_from_slice(&l);
                src32.extend_from_slice(&r);
            }
            let mut dst_l = vec![0u8; frames * 4];
            let mut dst_r = vec![0u8; frames * 4];
            pack_pcm32_to_asio_channel(&src32, frames, 0, ASIO_ST_INT32_LSB, dst_l.as_mut_ptr());
            pack_pcm32_to_asio_channel(&src32, frames, 4, ASIO_ST_INT32_LSB, dst_r.as_mut_ptr());
            for i in 0..frames {
                assert_eq!(&dst_l[i * 4..i * 4 + 4], &src32[i * 8..i * 8 + 4]);
                assert_eq!(&dst_r[i * 4..i * 4 + 4], &src32[i * 8 + 4..i * 8 + 8]);
            }

            // 73 DSD octet pairs (tests 2x32 AVX2 iterations + 9 scalar tail) with both flip=false and flip=true
            let octets = 73usize;
            let mut src_dsd = Vec::with_capacity(octets * 2);
            for i in 0..octets {
                src_dsd.push(((i * 37 + 0x15) & 0xFF) as u8);
                src_dsd.push(((i * 53 + 0x9A) & 0xFF) as u8);
            }
            let mut dl_no_flip = vec![0u8; octets + 4];
            let mut dr_flip = vec![0u8; octets + 4];
            pack_dsd_to_asio_channel(
                &src_dsd,
                octets + 4,
                0,
                ASIO_ST_DSD_INT8_LSB1,
                false,
                dl_no_flip.as_mut_ptr(),
            );
            pack_dsd_to_asio_channel(
                &src_dsd,
                octets + 4,
                1,
                ASIO_ST_DSD_INT8_MSB1,
                false,
                dr_flip.as_mut_ptr(),
            );
            for i in 0..octets {
                assert_eq!(dl_no_flip[i], src_dsd[i * 2]);
                assert_eq!(dr_flip[i], src_dsd[i * 2 + 1].reverse_bits());
            }
            assert_eq!(&dl_no_flip[octets..], &[0x69u8; 4]);
            assert_eq!(&dr_flip[octets..], &[0x69u8; 4]);
        }
    }

    #[test]
    fn test_asio_dff_header_parse_and_pack() {
        // Construct minimal valid DSDIFF (FRM8/DSD) buffer with PROP->SND (FS + CHNL) and DSD payload
        let mut dff = Vec::new();
        dff.extend_from_slice(b"FRM8");
        dff.extend_from_slice(&0u64.to_be_bytes()); // patched below
        dff.extend_from_slice(b"DSD ");

        // PROP chunk
        let mut prop_body = Vec::new();
        prop_body.extend_from_slice(b"SND ");
        // FS subchunk (4 bytes: 5_644_800 Hz = DSD128)
        prop_body.extend_from_slice(b"FS  ");
        prop_body.extend_from_slice(&4u64.to_be_bytes());
        prop_body.extend_from_slice(&5_644_800u32.to_be_bytes());
        // CHNL subchunk (2 channels)
        prop_body.extend_from_slice(b"CHNL");
        prop_body.extend_from_slice(&2u64.to_be_bytes());
        prop_body.extend_from_slice(&2u16.to_be_bytes());

        dff.extend_from_slice(b"PROP");
        dff.extend_from_slice(&(prop_body.len() as u64).to_be_bytes());
        dff.extend_from_slice(&prop_body);

        // DSD chunk (4 stereo octet pairs = 8 bytes)
        let dsd_payload = [0xA1u8, 0xB2, 0xC3, 0xD4, 0x69, 0x96, 0x0F, 0xF0];
        dff.extend_from_slice(b"DSD ");
        dff.extend_from_slice(&(dsd_payload.len() as u64).to_be_bytes());
        let expected_data_offset = dff.len() as u64;
        dff.extend_from_slice(&dsd_payload);

        let form_size = (dff.len() - 12) as u64;
        dff[4..12].copy_from_slice(&form_size.to_be_bytes());

        let meta = parse_dsd_header_from_reader(|off, dst| {
            let s = off as usize;
            if s >= dff.len() {
                return Ok(0);
            }
            let n = dst.len().min(dff.len() - s);
            dst[..n].copy_from_slice(&dff[s..s + n]);
            Ok(n)
        })
        .expect("valid DFF header");

        assert!(meta.is_dff);
        assert!(meta.msb_first);
        assert_eq!(meta.dsd_rate, 5_644_800);
        assert_eq!(meta.data_offset, expected_data_offset);
        assert_eq!(meta.total_octets, 4);

        unsafe {
            let mut out_l = [0u8; 4];
            pack_dsd_to_asio_channel(
                &dff[meta.data_offset as usize..],
                4,
                0,
                ASIO_ST_DSD_INT8_LSB1,
                meta.msb_first,
                out_l.as_mut_ptr(),
            );
            assert_eq!(
                out_l,
                [
                    0xA1u8.reverse_bits(),
                    0xC3u8.reverse_bits(),
                    0x69u8.reverse_bits(),
                    0x0Fu8.reverse_bits()
                ]
            );
        }
    }
}
