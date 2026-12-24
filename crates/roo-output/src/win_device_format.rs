//! Shared format of Windows playback devices
//!
//! Reads the format of the default device and sets the rate of a chosen one through
//! `IPolicyConfig::SetDeviceFormat`, which needs no administrator privileges.
//! On non-Windows platforms, exposes clean no-op stubs.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WinDeviceFormatInfo {
    pub supported: bool,
    pub device_name: String,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
}

#[cfg(not(target_os = "windows"))]
pub fn get_default_render_device_format() -> Result<WinDeviceFormatInfo, String> {
    Ok(WinDeviceFormatInfo {
        supported: false,
        device_name: String::new(),
        sample_rate: 0,
        bits_per_sample: 0,
    })
}

#[cfg(target_os = "windows")]
mod imp {
    use super::*;
    use crate::system_mute::{add_mark, format_marker_path, remove_mark};
    use std::ffi::c_void;
    use windows::core::{GUID, HRESULT, HSTRING, PCWSTR};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
        DEVICE_STATE_ACTIVE, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
        WAVEFORMATEXTENSIBLE_0,
    };
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::System::Com::{
        CoCreateInstance as WinCoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL,
        COINIT_MULTITHREADED, STGM_READ,
    };

    const CLSID_POLICY_CONFIG_CLIENT: GUID =
        GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    const IID_IPOLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);

    const KSDATAFORMAT_SUBTYPE_PCM: GUID =
        GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
    const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
        GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
    const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;

    #[link(name = "ole32")]
    extern "system" {
        fn CoCreateInstance(
            rclsid: *const GUID,
            punk_outer: *mut c_void,
            dw_cls_context: u32,
            riid: *const GUID,
            ppv: *mut *mut c_void,
        ) -> HRESULT;
    }

    #[repr(C)]
    struct IPolicyConfigVtbl {
        query_interface: unsafe extern "system" fn(
            *mut c_void,
            *const GUID,
            *mut *mut c_void,
        ) -> HRESULT,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        get_mix_format: unsafe extern "system" fn(
            *mut c_void,
            PCWSTR,
            *mut *mut WAVEFORMATEX,
        ) -> HRESULT,
        get_device_format: unsafe extern "system" fn(
            *mut c_void,
            PCWSTR,
            i32,
            *mut *mut WAVEFORMATEX,
        ) -> HRESULT,
        reset_device_format: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
        set_device_format: unsafe extern "system" fn(
            *mut c_void,
            PCWSTR,
            *const WAVEFORMATEX,
            *const WAVEFORMATEX,
        ) -> HRESULT,
    }

    struct PolicyConfigGuard(*mut c_void);

    impl PolicyConfigGuard {
        unsafe fn create() -> Result<Self, String> {
            let mut ptr: *mut c_void = std::ptr::null_mut();
            let hr = CoCreateInstance(
                &CLSID_POLICY_CONFIG_CLIENT,
                std::ptr::null_mut(),
                CLSCTX_ALL.0,
                &IID_IPOLICY_CONFIG,
                &mut ptr,
            );
            if hr.is_err() || ptr.is_null() {
                return Err(format!("無法建立 IPolicyConfig COM 介面: {:?}", hr));
            }
            Ok(Self(ptr))
        }

        unsafe fn vtbl(&self) -> &IPolicyConfigVtbl {
            &*(*(self.0 as *const *const IPolicyConfigVtbl))
        }

        /// Device format and mix format of an endpoint
        unsafe fn formats(&self, id: &str) -> Result<(Vec<u8>, Vec<u8>), String> {
            let id = HSTRING::from(id);
            let id = PCWSTR(id.as_ptr());
            let take = |hr: HRESULT, ptr: *mut WAVEFORMATEX| {
                if hr.is_err() || ptr.is_null() {
                    return Err(format!("讀取裝置格式失敗: {:?}", hr));
                }
                let len = 18 + (*ptr).cbSize as usize;
                let bytes = std::slice::from_raw_parts(ptr as *const u8, len).to_vec();
                CoTaskMemFree(Some(ptr as *const c_void));
                Ok(bytes)
            };
            let (mut ep, mut mix) = (std::ptr::null_mut(), std::ptr::null_mut());
            let ep = take((self.vtbl().get_device_format)(self.0, id, 0, &mut ep), ep)?;
            let mix = take((self.vtbl().get_mix_format)(self.0, id, &mut mix), mix)?;
            Ok((ep, mix))
        }

        unsafe fn set_device_format(
            &self,
            dev_id: PCWSTR,
            ep_fmt: *const WAVEFORMATEX,
            mix_fmt: *const WAVEFORMATEX,
        ) -> HRESULT {
            (self.vtbl().set_device_format)(self.0, dev_id, ep_fmt, mix_fmt)
        }
    }

    impl Drop for PolicyConfigGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    (self.vtbl().release)(self.0);
                }
            }
        }
    }

    fn make_extensible_pcm(sample_rate: u32, container_bits: u16, valid_bits: u16) -> WAVEFORMATEXTENSIBLE {
        let channels = 2u16;
        let block_align = channels * (container_bits / 8);
        WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE_TAG,
                nChannels: channels,
                nSamplesPerSec: sample_rate,
                nAvgBytesPerSec: sample_rate.saturating_mul(block_align as u32),
                nBlockAlign: block_align,
                wBitsPerSample: container_bits,
                cbSize: 22,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: valid_bits,
            },
            dwChannelMask: 0x3, // SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT
            SubFormat: KSDATAFORMAT_SUBTYPE_PCM,
        }
    }

    fn make_extensible_float32(sample_rate: u32) -> WAVEFORMATEXTENSIBLE {
        let channels = 2u16;
        let block_align = channels * 4;
        WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE_TAG,
                nChannels: channels,
                nSamplesPerSec: sample_rate,
                nAvgBytesPerSec: sample_rate.saturating_mul(block_align as u32),
                nBlockAlign: block_align,
                wBitsPerSample: 32,
                cbSize: 22,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: 32,
            },
            dwChannelMask: 0x3,
            SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
        }
    }

    unsafe fn get_default_render_device() -> Result<IMMDevice, String> {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            WinCoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| format!("無法建立音訊裝置列舉器: {}", e))?;
        enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("找不到預設播放裝置: {}", e))
    }

    unsafe fn read_friendly_name(dev: &IMMDevice) -> String {
        let Ok(store) = dev.OpenPropertyStore(STGM_READ) else {
            return "預設播放裝置".to_string();
        };
        let Ok(pv) = store.GetValue(&PKEY_Device_FriendlyName) else {
            return "預設播放裝置".to_string();
        };
        if let Ok(pw) = PropVariantToStringAlloc(&pv) {
            let s = pw.to_string().unwrap_or_default();
            CoTaskMemFree(Some(pw.0 as *const c_void));
            if !s.trim().is_empty() {
                return s;
            }
        }
        "預設播放裝置".to_string()
    }

    unsafe fn read_current_format(dev: &IMMDevice) -> (u32, u16) {
        let Ok(client) = dev.Activate::<IAudioClient>(CLSCTX_ALL, None) else {
            return (48_000, 24);
        };
        let Ok(ptr) = client.GetMixFormat() else {
            return (48_000, 24);
        };
        if ptr.is_null() {
            return (48_000, 24);
        }
        let sr = (*ptr).nSamplesPerSec;
        let bits = (*ptr).wBitsPerSample;
        CoTaskMemFree(Some(ptr as *const c_void));
        (sr, bits)
    }

    pub fn get_default_render_device_format() -> Result<WinDeviceFormatInfo, String> {
        unsafe {
            let dev = get_default_render_device()?;
            let device_name = read_friendly_name(&dev);
            let (sample_rate, bits_per_sample) = read_current_format(&dev);
            Ok(WinDeviceFormatInfo {
                supported: true,
                device_name,
                sample_rate,
                bits_per_sample,
            })
        }
    }

    /// Sets the shared rate of one playback device; a device that already has it is left alone.
    pub fn ensure_render_device_rate(device_id: &str, sample_rate: u32) -> Result<(), String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator =
                WinCoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|e| format!("無法建立音訊裝置列舉器: {}", e))?;
            let dev = enumerator
                .GetDevice(&HSTRING::from(device_id))
                .map_err(|e| format!("找不到播放裝置: {}", e))?;
            if read_current_format(&dev).0 == sample_rate {
                return Ok(());
            }
            set_device_rate(&dev, sample_rate)?;
            match read_current_format(&dev).0 {
                rate if rate == sample_rate => Ok(()),
                rate => Err(format!("裝置仍為 {} Hz", rate)),
            }
        }
    }

    /// Sets the default playback device to this rate until the guard is dropped. `None` when it
    /// already has it.
    pub fn borrow_default_render_rate(sample_rate: u32) -> Result<Option<RenderFormatGuard>, String> {
        unsafe {
            let dev = get_default_render_device()?;
            if read_current_format(&dev).0 == sample_rate {
                return Ok(None);
            }
            let id = device_id(&dev)?;
            let (ep, mix) = PolicyConfigGuard::create()?.formats(&id)?;
            let guard = RenderFormatGuard {
                mark: format!("{id}\t{}\t{}\t{sample_rate}", to_hex(&ep), to_hex(&mix)),
            };
            if let Some(path) = format_marker_path() {
                add_mark(&path, &guard.mark);
            }
            // On an error the guard puts back whatever was changed
            set_device_rate(&dev, sample_rate)?;
            match read_current_format(&dev).0 {
                rate if rate == sample_rate => Ok(Some(guard)),
                rate => Err(format!("裝置仍為 {} Hz", rate)),
            }
        }
    }

    pub struct RenderFormatGuard {
        /// `endpoint id<TAB>device format<TAB>mix format<TAB>rate that was set`
        mark: String,
    }

    impl Drop for RenderFormatGuard {
        fn drop(&mut self) {
            match restore_format(&self.mark) {
                Ok(()) => {
                    if let Some(path) = format_marker_path() {
                        remove_mark(&path, &self.mark);
                    }
                }
                Err(e) => tracing::warn!("[DeviceFormat] Could not restore the output format: {}", e),
            }
        }
    }

    pub(crate) fn restore_format(mark: &str) -> anyhow::Result<()> {
        let fields: Vec<&str> = mark.split('\t').collect();
        let parsed = match fields[..] {
            [id, ep, mix, rate] => from_hex(ep).zip(from_hex(mix)).zip(rate.parse::<u32>().ok()).map(|f| (id, f)),
            _ => None,
        };
        // Nothing can be done with a damaged line, so it is not kept
        let Some((id, ((ep, mix), set_rate))) = parsed else { return Ok(()) };
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator = WinCoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = enumerator.GetDevice(&HSTRING::from(id))?;
            if dev.GetState()? != DEVICE_STATE_ACTIVE {
                anyhow::bail!("裝置目前不可用");
            }
            // Another rate than ours was chosen by the user meanwhile
            if read_current_format(&dev).0 != set_rate {
                return Ok(());
            }
            PolicyConfigGuard::create()
                .map_err(anyhow::Error::msg)?
                .set_device_format(PCWSTR(HSTRING::from(id).as_ptr()), ep.as_ptr().cast(), mix.as_ptr().cast())
                .ok()?;
        }
        Ok(())
    }

    fn to_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Bytes of a complete `WAVEFORMATEX`
    fn from_hex(text: &str) -> Option<Vec<u8>> {
        let bytes: Vec<u8> = (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
            .collect::<Option<_>>()?;
        let extra = u16::from_le_bytes([*bytes.get(16)?, *bytes.get(17)?]);
        (bytes.len() == 18 + extra as usize).then_some(bytes)
    }

    /// The same `WAVEFORMATEX` at another sample rate
    fn at_rate(format: &[u8], sample_rate: u32) -> Vec<u8> {
        let mut out = format.to_vec();
        let block_align = u16::from_le_bytes([out[12], out[13]]) as u32;
        out[4..8].copy_from_slice(&sample_rate.to_le_bytes());
        out[8..12].copy_from_slice(&sample_rate.saturating_mul(block_align).to_le_bytes());
        out
    }

    unsafe fn device_id(dev: &IMMDevice) -> Result<String, String> {
        let pw = dev.GetId().map_err(|e| format!("無法取得播放裝置 ID: {}", e))?;
        let id = pw.to_string();
        CoTaskMemFree(Some(pw.0 as *const c_void));
        id.map_err(|e| e.to_string())
    }

    unsafe fn set_device_rate(dev: &IMMDevice, sample_rate: u32) -> Result<(), String> {
        if !(8_000..=384_000).contains(&sample_rate) {
            return Err("不支援的取樣率範圍".to_string());
        }
        let id = device_id(dev)?;
        let id_wide = HSTRING::from(id.as_str());
        let dev_id = PCWSTR(id_wide.as_ptr());

        let policy = PolicyConfigGuard::create()?;
        // Bit depth and channels stay as they are where the device allows it
        if let Ok((ep, mix)) = policy.formats(&id) {
            let (ep, mix) = (at_rate(&ep, sample_rate), at_rate(&mix, sample_rate));
            if policy.set_device_format(dev_id, ep.as_ptr().cast(), mix.as_ptr().cast()).is_ok() {
                std::thread::sleep(std::time::Duration::from_millis(120));
                if read_current_format(dev).0 == sample_rate {
                    return Ok(());
                }
            }
        }
        let mix_fmt = make_extensible_float32(sample_rate);
        let candidates = [
            make_extensible_pcm(sample_rate, 24, 24),
            make_extensible_pcm(sample_rate, 32, 24),
            make_extensible_pcm(sample_rate, 32, 32),
            make_extensible_float32(sample_rate),
            make_extensible_pcm(sample_rate, 16, 16),
        ];

        let mut applied = false;
        let mut last_hr = HRESULT(0);
        for ep_fmt in &candidates {
            let hr = policy.set_device_format(
                dev_id,
                &ep_fmt.Format as *const WAVEFORMATEX,
                &mix_fmt.Format as *const WAVEFORMATEX,
            );
            if hr.is_ok() {
                applied = true;
                break;
            }
            last_hr = hr;
        }

        if !applied {
            return Err(format!(
                "此裝置不支援 {} Hz 共享格式 ({:?})",
                sample_rate, last_hr
            ));
        }

        // Give Windows Audio Service a brief moment to settle the endpoint
        std::thread::sleep(std::time::Duration::from_millis(120));
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_format_survives_its_mark_and_a_change_of_rate() {
            let bytes = |f: &WAVEFORMATEXTENSIBLE| unsafe {
                std::slice::from_raw_parts(f as *const _ as *const u8, 40).to_vec()
            };
            let at_48k = bytes(&make_extensible_pcm(48_000, 24, 24));
            assert_eq!(from_hex(&to_hex(&at_48k)), Some(at_48k.clone()));
            assert_eq!(at_rate(&at_48k, 44_100), bytes(&make_extensible_pcm(44_100, 24, 24)));
            assert_eq!(from_hex(&to_hex(&at_48k[..30])), None);
            assert_eq!(from_hex("zz"), None);
            assert!(restore_format("damaged line").is_ok());
        }

        #[test]
        #[ignore = "reads the devices of this computer"]
        fn print_default_formats() {
            unsafe {
                let dev = get_default_render_device().unwrap();
                let (ep, mix) = PolicyConfigGuard::create().unwrap().formats(&device_id(&dev).unwrap()).unwrap();
                println!("device {ep:?}\nmix {mix:?}\nread {:?}", read_current_format(&dev));
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) use imp::restore_format;
#[cfg(target_os = "windows")]
pub use imp::{
    borrow_default_render_rate, ensure_render_device_rate, get_default_render_device_format, RenderFormatGuard,
};
