//! Showing several local albums as one and taking them apart again (see `roo_library::album_merge`).

use std::collections::HashSet;
use std::sync::Arc;

use roo_library::{LibraryDatabase, MergeRequest, TrackRecord};
use serde_json::{json, Value};
use tauri::State;

use super::library::LibraryState;

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> anyhow::Result<T> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(work).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
}

fn tracks_with(db: &LibraryDatabase, wanted: impl Fn(&TrackRecord) -> bool) -> anyhow::Result<Vec<TrackRecord>> {
    Ok(db.get_all_tracks()?.into_iter().filter(|t| wanted(t)).collect())
}

/// Albums that look like discs of one set. Every disc is named by its first track.
#[tauri::command]
pub async fn album_merge_suggestions(state: State<'_, LibraryState>) -> Result<Vec<Value>, String> {
    let catalog = state.get_or_build_catalog().await?;
    let db: Arc<LibraryDatabase> = state.db.clone();
    blocking(move || {
        let found = roo_library::suggest_merges(&catalog, &db.dismissed_merges()?);
        let first_track = |album: usize| {
            let at = catalog.payload.albums[album].track_indices.first().copied().unwrap_or(0);
            catalog.track_records.get(at as usize).map(|t| t.id.clone())
        };
        Ok(found
            .iter()
            .map(|s| {
                let discs: Vec<Value> = s.discs.iter().map(|d| json!({ "trackId": first_track(d.album), "number": d.number })).collect();
                json!({ "key": s.key, "complete": s.complete, "title": s.title, "discs": discs })
            })
            .collect())
    })
    .await
}

/// The titles without their disc markings, and the disc numbers in them.
#[tauri::command]
pub fn album_merge_disc_marks(titles: Vec<String>) -> Vec<Value> {
    titles
        .iter()
        .map(|t| {
            let (title, number) = roo_library::disc_of(t);
            json!({ "title": title, "number": number })
        })
        .collect()
}

#[tauri::command]
pub async fn album_merge_dismiss(state: State<'_, LibraryState>, key: String) -> Result<(), String> {
    let db = state.db.clone();
    blocking(move || {
        db.kv_cache_set(roo_library::NS_MERGE_DISMISSED, &key, "true", roo_library::now_unix_secs() as i64)?;
        Ok(())
    })
    .await
}

/// Returns the tracks of the merged albums as they are now.
#[tauri::command]
pub async fn album_merge_apply(state: State<'_, LibraryState>, requests: Vec<MergeRequest>) -> Result<Value, String> {
    let db = state.db.clone();
    let result = blocking(move || {
        let ids = db.merge_albums(&requests)?;
        let wanted: HashSet<&String> = ids.iter().collect();
        let tracks = tracks_with(&db, |t| t.merge_id.as_ref().is_some_and(|id| wanted.contains(id)))?;
        Ok(json!({ "ids": ids, "tracks": tracks }))
    })
    .await?;
    state.invalidate_catalog();
    Ok(result)
}

/// Returns the tracks as they are now, and the ratings and favourites the single albums had.
#[tauri::command]
pub async fn album_merge_split(state: State<'_, LibraryState>, id: String) -> Result<Value, String> {
    let db = state.db.clone();
    let result = blocking(move || {
        let ids: HashSet<String> = tracks_with(&db, |t| t.merge_id.as_ref() == Some(&id))?.into_iter().map(|t| t.id).collect();
        let marks = db.split_album(&id)?;
        let tracks = tracks_with(&db, |t| ids.contains(&t.id))?;
        Ok(json!({ "marks": marks, "tracks": tracks }))
    })
    .await?;
    state.invalidate_catalog();
    Ok(result)
}
