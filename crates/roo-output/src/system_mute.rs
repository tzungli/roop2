use anyhow::Result;
use std::path::{Path, PathBuf};

/// Changes that rooPlayer made to Windows outputs, one `pid<TAB>change` per line, so that the next
/// start can undo what a killed process left behind.
fn marker_file(name: &str) -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| Path::new(&d).join("rooPlayer").join(name))
}

/// Muted endpoint ids
fn marker_path() -> Option<PathBuf> {
    marker_file("system_mute.txt")
}

/// Formats to go back to, see `win_device_format`
pub(crate) fn format_marker_path() -> Option<PathBuf> {
    marker_file("output_format.txt")
}

fn read_marks(path: &Path) -> Vec<(u32, String)> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let (pid, id) = line.split_once('\t')?;
            Some((pid.parse().ok()?, id.to_string()))
        })
        .collect()
}

fn write_marks(path: &Path, marks: &[(u32, String)]) {
    let res = if marks.is_empty() {
        if path.exists() { std::fs::remove_file(path) } else { Ok(()) }
    } else {
        let text: String = marks.iter().map(|(pid, id)| format!("{pid}\t{id}\n")).collect();
        path.parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|_| std::fs::write(path, text))
    };
    if let Err(e) = res {
        tracing::warn!("[SystemMute] Could not update {}: {}", path.display(), e);
    }
}

pub(crate) fn add_mark(path: &Path, id: &str) {
    let mut marks = read_marks(path);
    marks.retain(|(_, m)| m != id);
    marks.push((std::process::id(), id.to_string()));
    write_marks(path, &marks);
}

pub(crate) fn remove_mark(path: &Path, id: &str) {
    let mut marks = read_marks(path);
    let before = marks.len();
    marks.retain(|(_, m)| m != id);
    if marks.len() != before {
        write_marks(path, &marks);
    }
}

#[cfg(target_os = "windows")]
fn endpoint_volume(
    endpoint_id: Option<&str>,
) -> Result<(
    Option<String>,
    windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume,
)> {
    use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = match endpoint_id {
            Some(id) => enumerator.GetDevice(&windows::core::HSTRING::from(id))?,
            None => enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?,
        };
        let id = dev.GetId().ok().and_then(|p| p.to_string().ok());
        Ok((id, dev.Activate(CLSCTX_ALL, None)?))
    }
}

/// Gives back the format and the sound of endpoints that an earlier rooPlayer process changed and
/// could not restore. An endpoint that is absent now stays on the list for a later start.
pub fn restore_leftover_system_outputs() {
    #[cfg(target_os = "windows")]
    {
        let own_name = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_stem().map(|n| n.to_string_lossy().to_lowercase()));
        let still_running = |pid| {
            pid != std::process::id()
                && unsafe { crate::wasapi_capture::query_process_name(pid) }.map(|n| n.to_lowercase())
                    == own_name
        };
        if let Some(path) = format_marker_path() {
            restore_leftover_in(&path, still_running, crate::win_device_format::restore_format);
        }
        if let Some(path) = marker_path() {
            restore_leftover_in(&path, still_running, unmute);
        }
    }
}

#[cfg(target_os = "windows")]
fn unmute(id: &str) -> Result<()> {
    let (_, vol) = endpoint_volume(Some(id))?;
    Ok(unsafe { vol.SetMute(false, std::ptr::null())? })
}

#[cfg(target_os = "windows")]
fn restore_leftover_in(path: &Path, still_running: impl Fn(u32) -> bool, restore: impl Fn(&str) -> Result<()>) {
    let mut marks = read_marks(path);
    if marks.is_empty() {
        return;
    }
    marks.retain(|(pid, id)| {
        if still_running(*pid) {
            return true;
        }
        let restored = restore(id);
        match restored {
            Ok(()) => tracing::info!("[SystemMute] Undid a leftover change: {}", id),
            Err(ref e) => tracing::warn!("[SystemMute] Could not undo a leftover change: {}: {}", id, e),
        }
        restored.is_err()
    });
    write_marks(path, &marks);
}

/// RAII guard that mutes a Windows render endpoint, the default System Output unless told otherwise
/// (via `IAudioEndpointVolume`) while active and automatically restores its
/// previous mute state when restored or dropped.
///
/// Note: `IAudioEndpointVolume::SetMute` operates post-mix at the hardware
/// endpoint, so WASAPI Process Loopback (`AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`)
/// continues receiving full-scale unmuted audio from the target process. Muting only the audio
/// session of that process would silence the loopback as well.
pub struct SystemOutputMuteGuard {
    #[cfg(target_os = "windows")]
    endpoint_id: Option<String>,
    muted_by_us: bool,
}

impl SystemOutputMuteGuard {
    #[cfg(target_os = "windows")]
    pub fn mute(endpoint: Option<&str>) -> Result<Self> {
        let (endpoint_id, vol) = endpoint_volume(endpoint)?;
        if unsafe { vol.GetMute()? }.as_bool() {
            tracing::info!("[SystemMute] {:?} was already muted; preserving state", endpoint_id);
            return Ok(Self { endpoint_id, muted_by_us: false });
        }
        let mark = marker_path().zip(endpoint_id.as_deref());
        if let Some((path, id)) = &mark {
            add_mark(path, id);
        }
        if let Err(e) = unsafe { vol.SetMute(true, std::ptr::null()) } {
            if let Some((path, id)) = &mark {
                remove_mark(path, id);
            }
            return Err(e.into());
        }
        tracing::info!("[SystemMute] Muted output endpoint ({:?})", endpoint_id);
        Ok(Self { endpoint_id, muted_by_us: true })
    }

    #[cfg(not(target_os = "windows"))]
    pub fn mute(_endpoint: Option<&str>) -> Result<Self> {
        Ok(Self { muted_by_us: false })
    }

    pub fn restore(&mut self) {
        if !self.muted_by_us {
            return;
        }
        self.muted_by_us = false;

        // Only the endpoint that was muted: another one may be muted by the user's own choice.
        #[cfg(target_os = "windows")]
        match endpoint_volume(self.endpoint_id.as_deref())
            .and_then(|(_, vol)| unsafe { Ok(vol.SetMute(false, std::ptr::null())?) })
        {
            Ok(()) => {
                if let Some((path, id)) = marker_path().zip(self.endpoint_id.as_deref()) {
                    remove_mark(&path, id);
                }
                tracing::info!(
                    "[SystemMute] Restored System Output mute state ({:?})",
                    self.endpoint_id
                );
            }
            Err(e) => tracing::warn!("[SystemMute] Failed to restore mute state: {}", e),
        }
    }
}

impl Drop for SystemOutputMuteGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mute_marks_survive_until_removed() {
        let path = std::env::temp_dir().join(format!("roo_mute_marks_{}.txt", std::process::id()));
        add_mark(&path, "{0.0.0.00000000}.{a}");
        add_mark(&path, "{0.0.0.00000000}.{b}");
        add_mark(&path, "{0.0.0.00000000}.{a}");
        let me = std::process::id();
        assert_eq!(
            read_marks(&path),
            vec![(me, "{0.0.0.00000000}.{b}".to_string()), (me, "{0.0.0.00000000}.{a}".to_string())]
        );
        remove_mark(&path, "{0.0.0.00000000}.{b}");
        remove_mark(&path, "{0.0.0.00000000}.{a}");
        assert!(!path.exists());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_leftover_mark_is_kept_for_running_owner_and_absent_endpoint() {
        let path = std::env::temp_dir().join(format!("roo_mute_leftover_{}.txt", std::process::id()));
        write_marks(&path, &[(1, "no-such-endpoint".to_string())]);
        restore_leftover_in(&path, |_| true, unmute);
        assert_eq!(read_marks(&path).len(), 1);
        restore_leftover_in(&path, |_| false, unmute);
        assert_eq!(read_marks(&path).len(), 1);
        let _ = std::fs::remove_file(&path);
    }
}
