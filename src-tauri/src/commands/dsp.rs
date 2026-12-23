use roo_dsp::{FilterDescriptor, FilterPreviewResult, UserFilterSpec, REGISTRY};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

static USER_FILTERS_FILE: OnceLock<PathBuf> = OnceLock::new();
static USER_FILTERS_WRITE: Mutex<()> = Mutex::new(());

/// Restore the filters that the user made. Must run before anything plays.
pub fn load_user_filters(app_data_dir: &Path) {
    let path = app_data_dir.join("user_filters.json");
    for spec in read_user_filters(&path) {
        REGISTRY.save_user_slot(spec);
    }
    let _ = USER_FILTERS_FILE.set(path);
}

fn read_user_filters(path: &Path) -> Vec<UserFilterSpec> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    match serde_json::from_slice::<Vec<UserFilterSpec>>(&bytes) {
        Ok(slots) => slots.into_iter().filter(|s| s.id.starts_with("uf-")).collect(),
        Err(e) => {
            tracing::warn!("Cannot read {:?}: {}", path, e);
            // The next save would overwrite it
            let _ = std::fs::rename(path, path.with_extension("json.bad"));
            Vec::new()
        }
    }
}

fn write_user_filters(path: &Path, slots: &[UserFilterSpec]) -> Result<(), String> {
    let json = serde_json::to_string_pretty(slots).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)
        .and_then(|_| std::fs::rename(&tmp, path))
        .map_err(|e| format!("無法儲存自訂濾波器：{}", e))
}

/// Write the new set of filters first, so that a filter in use is always one that survives a restart.
fn change_user_filters(
    edit: impl FnOnce(&mut Vec<UserFilterSpec>),
    apply: impl FnOnce(),
) -> Result<FilterSlotsResponse, String> {
    let _guard = USER_FILTERS_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let mut slots = REGISTRY.list_user_slots();
    edit(&mut slots);
    if let Some(path) = USER_FILTERS_FILE.get() {
        write_user_filters(path, &slots)?;
    }
    apply();
    Ok(FilterSlotsResponse { ok: true, slots: REGISTRY.list_user_slots() })
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FilterSlotsResponse {
    pub ok: bool,
    pub slots: Vec<UserFilterSpec>,
}

#[tauri::command]
pub async fn dsp_list_filter_plugins() -> Result<Vec<FilterDescriptor>, String> {
    Ok(REGISTRY.list())
}

#[tauri::command]
pub async fn filters_list_slots() -> Result<FilterSlotsResponse, String> {
    Ok(FilterSlotsResponse {
        ok: true,
        slots: REGISTRY.list_user_slots(),
    })
}

#[tauri::command]
pub async fn filters_save_slot(spec: UserFilterSpec) -> Result<FilterSlotsResponse, String> {
    if !spec.id.starts_with("uf-") {
        return Err("invalid slot".to_string());
    }
    let added = spec.clone();
    change_user_filters(
        |slots| {
            slots.retain(|s| s.id != added.id);
            slots.push(added);
        },
        || REGISTRY.save_user_slot(spec),
    )
}

#[tauri::command]
pub async fn filters_delete_slot(slot_id: String) -> Result<FilterSlotsResponse, String> {
    change_user_filters(
        |slots| slots.retain(|s| s.id != slot_id),
        || REGISTRY.delete_user_slot(&slot_id),
    )
}

#[tauri::command]
pub async fn filters_preview(
    spec: UserFilterSpec,
    src_rate: f64,
    target_rate: f64,
) -> Result<Option<FilterPreviewResult>, String> {
    Ok(REGISTRY.preview_filter(&spec, src_rate, target_rate))
}

/// Key the window must add to `/sox-stream` addresses.
#[tauri::command]
pub fn app_stream_key() -> &'static str {
    roo_streamer::app_stream_key()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_filters_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("roo_user_filters_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("user_filters.json");
        // Older versions have no file
        assert!(read_user_filters(&path).is_empty());

        let slots: Vec<UserFilterSpec> = serde_json::from_str(
            r#"[{"id":"uf-1","name":"測試","sound":"","window":"kaiser","cutoffRel":0.93,"taps":200,"asDb":110,"sigmaRel":0.25,"phase":"minimum"}]"#,
        )
        .unwrap();
        write_user_filters(&path, &slots).unwrap();
        let back = read_user_filters(&path);
        assert_eq!(serde_json::to_value(&back).unwrap(), serde_json::to_value(&slots).unwrap());

        std::fs::write(&path, "{broken").unwrap();
        assert!(read_user_filters(&path).is_empty());
        assert!(dir.join("user_filters.json.bad").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
