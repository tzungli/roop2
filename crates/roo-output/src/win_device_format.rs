//! Windows Default Render Device Shared Format Query & Quick Switcher
//!
//! Uses `IMMDeviceEnumerator` + Windows `IPolicyConfig::SetDeviceFormat` to read and
//! switch the default render endpoint's shared sample rate (e.g. 44.1 / 48 / 96 / 192 kHz)
//! without DLL injection or administrator privileges.
//! On non-Windows platforms, exposes clean no-op stubs.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WinDeviceFormatInfo {
    pub supported: bool,
    pub device_name: String,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub supported_rates: Vec<u32>,
}

const QUICK_RATES: [u32; 4] = [44_100, 48_000, 96_000, 192_000];

#[cfg(not(target_os = "windows"))]
pub fn get_default_render_device_format() -> Result<WinDeviceFormatInfo, String> {
    Ok(WinDeviceFormatInfo {
        supported: false,
        device_name: String::new(),
        sample_rate: 0,
        bits_per_sample: 0,
        supported_rates: Vec::new(),
    })
}

#[cfg(not(target_os = "windows"))]
pub fn set_default_render_device_format(_sample_rate: u32) -> Result<WinDeviceFormatInfo, String> {
    Err("Windows 裝置格式切換僅支援 Windows 系統".to_string())
}

#[cfg(target_os = "windows")]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use windows::core::{GUID, HRESULT, HSTRING, PCWSTR};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
        AUDCLNT_SHAREMODE_EXCLUSIVE, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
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

    unsafe fn probe_supported_quick_rates(dev: &IMMDevice) -> Vec<u32> {
        let Ok(client) = dev.Activate::<IAudioClient>(CLSCTX_ALL, None) else {
            return QUICK_RATES.to_vec();
        };
        let mut supported = Vec::new();
        for &rate in &QUICK_RATES {
            let candidates = [
                make_extensible_pcm(rate, 24, 24),
                make_extensible_pcm(rate, 32, 24),
                make_extensible_pcm(rate, 32, 32),
                make_extensible_pcm(rate, 16, 16),
                make_extensible_float32(rate),
            ];
            let ok = candidates.iter().any(|c| {
                client
                    .IsFormatSupported(
                        AUDCLNT_SHAREMODE_EXCLUSIVE,
                        &c.Format as *const WAVEFORMATEX,
                        None,
                    )
                    .is_ok()
            });
            if ok {
                supported.push(rate);
            }
        }
        if supported.is_empty() {
            QUICK_RATES.to_vec()
        } else {
            supported
        }
    }

    pub fn get_default_render_device_format() -> Result<WinDeviceFormatInfo, String> {
        unsafe {
            let dev = get_default_render_device()?;
            let device_name = read_friendly_name(&dev);
            let (sample_rate, bits_per_sample) = read_current_format(&dev);
            let supported_rates = probe_supported_quick_rates(&dev);
            Ok(WinDeviceFormatInfo {
                supported: true,
                device_name,
                sample_rate,
                bits_per_sample,
                supported_rates,
            })
        }
    }

    pub fn set_default_render_device_format(sample_rate: u32) -> Result<WinDeviceFormatInfo, String> {
        unsafe { set_device_rate(&get_default_render_device()?, sample_rate)? };
        get_default_render_device_format()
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

    unsafe fn set_device_rate(dev: &IMMDevice, sample_rate: u32) -> Result<(), String> {
        if !(8_000..=384_000).contains(&sample_rate) {
            return Err("不支援的取樣率範圍".to_string());
        }
        let dev_id_pw = dev
            .GetId()
            .map_err(|e| format!("無法取得播放裝置 ID: {}", e))?;
        let dev_id = PCWSTR(dev_id_pw.0);

        let policy = PolicyConfigGuard::create()?;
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

        CoTaskMemFree(Some(dev_id_pw.0 as *const c_void));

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
}

#[cfg(target_os = "windows")]
pub use imp::{ensure_render_device_rate, get_default_render_device_format, set_default_render_device_format};
