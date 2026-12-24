//! Volume of single programs in the Windows volume mixer

/// Sets every audio session of one process to 100% and unmutes it, on whichever output it plays.
/// Returns how many sessions had to be changed. Other programs and the devices stay as they are.
#[cfg(target_os = "windows")]
pub fn ensure_full_process_volume(pid: u32) -> windows::core::Result<usize> {
    use windows::core::Interface;
    use windows::Win32::Media::Audio::{
        eRender, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume,
        MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

    let mut changed = 0;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let outputs = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..outputs.GetCount()? {
            // An output can disappear at any time; the others still count
            let Ok(sessions) = outputs
                .Item(i)
                .and_then(|dev| dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None))
                .and_then(|manager| manager.GetSessionEnumerator())
            else {
                continue;
            };
            for j in 0..sessions.GetCount().unwrap_or(0) {
                let Ok(session) = sessions.GetSession(j).and_then(|s| s.cast::<IAudioSessionControl2>()) else {
                    continue;
                };
                if session.GetProcessId().ok() != Some(pid) {
                    continue;
                }
                let volume: ISimpleAudioVolume = session.cast()?;
                let (level, muted) = (volume.GetMasterVolume()?, volume.GetMute()?.as_bool());
                if level < 1.0 {
                    volume.SetMasterVolume(1.0, std::ptr::null())?;
                }
                if muted {
                    volume.SetMute(false, std::ptr::null())?;
                }
                if level < 1.0 || muted {
                    tracing::info!("[SessionVolume] PID {pid}: {level} (muted: {muted}) set to 100%");
                    changed += 1;
                }
            }
        }
    }
    Ok(changed)
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;
    use windows::Win32::Media::Audio::{
        eConsole, eRender, Endpoints::IAudioEndpointVolume, IAudioClient, IMMDeviceEnumerator, ISimpleAudioVolume,
        MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED};

    /// Plays nothing: the stream of this test process is opened but never started.
    #[test]
    #[ignore = "opens the default output of this computer"]
    fn only_the_sessions_of_the_process_are_raised() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap();
            let dev = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).unwrap();
            let endpoint: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None).unwrap();
            let device_state = || (endpoint.GetMasterVolumeLevelScalar().unwrap(), endpoint.GetMute().unwrap().as_bool());
            let before = device_state();

            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None).unwrap();
            let format = client.GetMixFormat().unwrap();
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1_000_000, 0, format, None).unwrap();
            CoTaskMemFree(Some(format as *const _));
            let own: ISimpleAudioVolume = client.GetService().unwrap();
            own.SetMasterVolume(0.3, std::ptr::null()).unwrap();
            own.SetMute(true, std::ptr::null()).unwrap();

            // Another process id leaves this session alone
            assert_eq!(ensure_full_process_volume(u32::MAX).unwrap(), 0);
            let untouched = (own.GetMasterVolume().unwrap(), own.GetMute().unwrap().as_bool());
            let raised = ensure_full_process_volume(std::process::id()).unwrap();
            let after = (own.GetMasterVolume().unwrap(), own.GetMute().unwrap().as_bool());
            let again = ensure_full_process_volume(std::process::id()).unwrap();
            // Windows remembers the level of a program, so nothing low may be left behind
            own.SetMasterVolume(1.0, std::ptr::null()).unwrap();
            own.SetMute(false, std::ptr::null()).unwrap();

            assert_eq!(untouched, (0.3, true));
            assert_eq!((raised, after, again), (1, (1.0, false), 0));
            assert_eq!(device_state(), before);
            let started = std::time::Instant::now();
            for _ in 0..20 {
                ensure_full_process_volume(std::process::id()).unwrap();
            }
            println!("one check takes {:?}", started.elapsed() / 20);
        }
    }
}
