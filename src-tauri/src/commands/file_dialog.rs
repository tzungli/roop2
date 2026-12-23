use rfd::FileDialog;
use tauri::{AppHandle, Manager};

/// Shows a file dialog on a thread of its own, in front of the main window.
///
/// Do not use `spawn_blocking` for this. Windows opens the dialog only on a single-threaded COM
/// thread, and the threads of that pool stay multithreaded once an audio call has run on them.
/// On such a thread `rfd` shows nothing and reports a cancelled dialog.
pub async fn file_dialog<T: Send + 'static>(
    app: &AppHandle,
    show: impl FnOnce(FileDialog) -> T + Send + 'static,
) -> Result<T, String> {
    let app = app.clone();
    on_own_thread(move || {
        let dialog = FileDialog::new();
        #[cfg(windows)]
        let dialog = match app.get_webview_window("main") {
            Some(window) => dialog.set_parent(&window),
            None => dialog,
        };
        #[cfg(not(windows))]
        let _ = app;
        show(dialog)
    })
    .await
}

async fn on_own_thread<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("file-dialog".to_string())
        .spawn(move || {
            let _ = tx.send(run());
        })
        .map_err(|e| e.to_string())?;
    rx.await.map_err(|_| "檔案視窗無法開啟".to_string())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
    };

    /// Whether this thread can show a dialog; `rfd` makes the same call first.
    fn can_show() -> bool {
        unsafe {
            let ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            if ok {
                CoUninitialize();
            }
            ok
        }
    }

    #[test]
    fn a_dialog_can_open_after_audio_calls_used_the_pool() {
        let runtime = tokio::runtime::Builder::new_multi_thread().max_blocking_threads(1).build().unwrap();
        runtime.block_on(async {
            // As the device list does
            tokio::task::spawn_blocking(|| unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            })
            .await
            .unwrap();
            assert!(!tokio::task::spawn_blocking(can_show).await.unwrap());
            assert!(on_own_thread(can_show).await.unwrap());
        });
    }
}
