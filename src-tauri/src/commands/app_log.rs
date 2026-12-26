//! The log page in the settings.

use super::file_dialog::file_dialog;
use crate::app_log;
use std::time::Duration;
use tauri::AppHandle;

#[derive(serde::Deserialize)]
pub struct UiLine {
    level: String,
    text: String,
}

/// Messages of the window: errors in its scripts, playback commands, and what the user was told.
#[tauri::command]
pub async fn app_log_ui(lines: Vec<UiLine>) {
    for UiLine { level, text } in lines {
        match level.as_str() {
            "error" => tracing::error!(target: "ui", "{text}"),
            "warn" => tracing::warn!(target: "ui", "{text}"),
            _ => tracing::info!(target: "ui", "{text}"),
        }
    }
}

async fn all_lines() -> Result<Vec<String>, String> {
    let dir = app_log::dir().ok_or("沒有記錄檔")?;
    tokio::task::spawn_blocking(move || {
        app_log::flush(Duration::from_secs(1));
        app_log::read_lines(dir)
    })
    .await
    .map_err(|e| e.to_string())
}

/// The last `limit` lines, oldest first.
#[tauri::command]
pub async fn app_log_read(problems_only: bool, limit: usize) -> Result<Vec<String>, String> {
    let mut lines = all_lines().await?;
    if problems_only {
        lines.retain(|l| app_log::is_problem(l));
    }
    Ok(lines.split_off(lines.len().saturating_sub(limit)))
}

/// Saves the whole log and `state`, the current settings of the window, in one file.
/// `None` if the user closed the dialog.
#[tauri::command]
pub async fn app_log_export(app: AppHandle, file_name: String, state: Vec<String>) -> Result<Option<String>, String> {
    let picked = file_dialog(&app, move |dialog| {
        dialog.set_file_name(file_name).add_filter("Text", &["txt"]).save_file()
    })
    .await?;
    let Some(path) = picked else { return Ok(None) };
    let mut text = format!("{}\n\n", app_log::about_this_program());
    for line in state.iter().map(|l| app_log::clean(l)).chain([String::new()]).chain(all_lines().await?) {
        text.push_str(&line);
        text.push('\n');
    }
    tokio::fs::write(&path, text).await.map_err(|e| e.to_string())?;
    Ok(Some(path.to_string_lossy().into_owned()))
}

#[tauri::command]
pub async fn app_log_open_folder() -> Result<(), String> {
    open::that(app_log::dir().ok_or("沒有記錄檔")?).map_err(|e| e.to_string())
}
