use anyhow::Result;

/// RAII guard that mutes the Windows default System Output render endpoint
/// (via `IAudioEndpointVolume`) while active and automatically restores its
/// previous mute state when restored or dropped.
///
/// Note: `IAudioEndpointVolume::SetMute` operates post-mix at the hardware
/// endpoint, so WASAPI Process Loopback (`AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`)
/// continues receiving full-scale unmuted audio from the target process.
pub struct SystemOutputMuteGuard {
    #[cfg(target_os = "windows")]
    endpoint_id: Option<String>,
    muted_by_us: bool,
}

impl SystemOutputMuteGuard {
    #[cfg(target_os = "windows")]
    pub fn mute_default() -> Result<Self> {
        use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
        use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
        };

        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let endpoint_id = dev.GetId().ok().and_then(|p| p.to_string().ok());
            let vol: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None)?;
            let was_muted = vol.GetMute()?.as_bool();
            if !was_muted {
                vol.SetMute(true, std::ptr::null())?;
                tracing::info!(
                    "[SystemMute] Muted default System Output endpoint ({:?})",
                    endpoint_id
                );
                Ok(Self {
                    endpoint_id,
                    muted_by_us: true,
                })
            } else {
                tracing::info!(
                    "[SystemMute] Default System Output was already muted; preserving state"
                );
                Ok(Self {
                    endpoint_id,
                    muted_by_us: false,
                })
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    pub fn mute_default() -> Result<Self> {
        Ok(Self { muted_by_us: false })
    }

    pub fn restore(&mut self) {
        if !self.muted_by_us {
            return;
        }
        self.muted_by_us = false;

        #[cfg(target_os = "windows")]
        {
            use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
            use windows::Win32::Media::Audio::{
                eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator,
            };
            use windows::Win32::System::Com::{
                CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
            };

            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let Ok(enumerator): windows::core::Result<IMMDeviceEnumerator> =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                else {
                    return;
                };
                let dev = self
                    .endpoint_id
                    .as_deref()
                    .and_then(|id| {
                        let h_id: windows::core::HSTRING = id.into();
                        enumerator.GetDevice(&h_id).ok()
                    })
                    .or_else(|| enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok());
                if let Some(dev) = dev {
                    if let Ok(vol) = dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
                        if let Err(e) = vol.SetMute(false, std::ptr::null()) {
                            tracing::warn!("[SystemMute] Failed to restore mute state: {}", e);
                        } else {
                            tracing::info!(
                                "[SystemMute] Restored System Output mute state ({:?})",
                                self.endpoint_id
                            );
                        }
                    }
                }
            }
        }
    }
}

impl Drop for SystemOutputMuteGuard {
    fn drop(&mut self) {
        self.restore();
    }
}
