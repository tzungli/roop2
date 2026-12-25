//! Other versions of the songs on an album, and the map of related albums.

use std::sync::{Arc, Mutex, Weak};

use tauri::State;

use roo_library::{LibraryCatalog, LibraryDatabase, RelationGraph, RelationIndex, RelationOptions, SongVersions};

use crate::commands::library::LibraryState;

/// The index of the library, kept until the albums or the credits change.
#[derive(Clone, Default)]
pub struct RelationCache(Arc<Mutex<Option<(Weak<LibraryCatalog>, String, Arc<RelationIndex>)>>>);

impl RelationCache {
    fn get(&self, catalog: &Arc<LibraryCatalog>, db: &LibraryDatabase) -> Result<Arc<RelationIndex>, String> {
        let mut kept = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = db.credits_stamp();
        if let Some((of, at, index)) = kept.as_ref() {
            if of.as_ptr() == Arc::as_ptr(catalog) && *at == stamp {
                return Ok(index.clone());
            }
        }
        let sources = db.relation_sources().map_err(|e| e.to_string())?;
        let index = Arc::new(RelationIndex::build(catalog, &sources));
        *kept = Some((Arc::downgrade(catalog), stamp, index.clone()));
        Ok(index)
    }
}

#[tauri::command]
pub async fn library_song_versions(
    album_id: String,
    title: Option<String>,
    artist: Option<String>,
    state: State<'_, LibraryState>,
    cache: State<'_, RelationCache>,
) -> Result<Vec<SongVersions>, String> {
    let catalog = state.get_or_build_catalog().await?;
    let Some(album) = catalog.find_album_index(&album_id, title.as_deref(), artist.as_deref()) else { return Ok(Vec::new()) };
    let (db, cache) = (state.db.clone(), cache.inner().clone());
    tokio::task::spawn_blocking(move || {
        let index = cache.get(&catalog, &db)?;
        let works = db.other_recordings_of_album_works(&catalog.album_credit_lookup(album).0).unwrap_or_default();
        Ok(index.song_versions(&catalog, album, works))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn library_album_relations(
    album_id: String,
    title: Option<String>,
    artist: Option<String>,
    options: Option<RelationOptions>,
    state: State<'_, LibraryState>,
    cache: State<'_, RelationCache>,
) -> Result<Option<RelationGraph>, String> {
    let catalog = state.get_or_build_catalog().await?;
    let Some(album) = catalog.find_album_index(&album_id, title.as_deref(), artist.as_deref()) else { return Ok(None) };
    let (db, cache) = (state.db.clone(), cache.inner().clone());
    tokio::task::spawn_blocking(move || Ok(cache.get(&catalog, &db)?.graph(&catalog, album, &options.unwrap_or_default())))
        .await
        .map_err(|e| e.to_string())?
}
