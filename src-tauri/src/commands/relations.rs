//! Other versions of the songs on an album, and the maps of related albums and artists.

use std::sync::{Arc, Mutex, Weak};

use tauri::State;

use roo_library::{ArtistIndex, ArtistMap, ArtistMapOptions, LibraryCatalog, LibraryDatabase, RelationGraph, RelationIndex, RelationOptions, SongVersions};

use crate::commands::library::LibraryState;

/// An index of the library, kept until the albums or the credits change.
type Kept<T> = Arc<Mutex<Option<(Weak<LibraryCatalog>, String, Arc<T>)>>>;

fn keep<T>(kept: &Kept<T>, catalog: &Arc<LibraryCatalog>, stamp: String, build: impl FnOnce() -> anyhow::Result<T>) -> Result<Arc<T>, String> {
    let mut kept = kept.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((of, at, index)) = kept.as_ref() {
        if of.as_ptr() == Arc::as_ptr(catalog) && *at == stamp {
            return Ok(index.clone());
        }
    }
    let index = Arc::new(build().map_err(|e| e.to_string())?);
    *kept = Some((Arc::downgrade(catalog), stamp, index.clone()));
    Ok(index)
}

#[derive(Clone, Default)]
pub struct RelationCache {
    albums: Kept<RelationIndex>,
    artists: Kept<ArtistIndex>,
}

impl RelationCache {
    fn get(&self, catalog: &Arc<LibraryCatalog>, db: &LibraryDatabase) -> Result<Arc<RelationIndex>, String> {
        keep(&self.albums, catalog, db.credits_stamp(), || Ok(RelationIndex::build(catalog, &db.relation_sources()?)))
    }

    fn artists(&self, catalog: &Arc<LibraryCatalog>, db: &LibraryDatabase) -> Result<Arc<ArtistIndex>, String> {
        keep(&self.artists, catalog, db.artist_ties_stamp(), || {
            let (sources, ties) = db.artist_relation_sources()?;
            let albums = self.get(catalog, db).map_err(anyhow::Error::msg)?;
            Ok(ArtistIndex::build(catalog, &sources, &ties, &albums))
        })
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

/// The people an artist worked with. `None` when the library knows of nobody.
#[tauri::command]
pub async fn library_artist_relations(
    name: String,
    options: Option<ArtistMapOptions>,
    state: State<'_, LibraryState>,
    cache: State<'_, RelationCache>,
) -> Result<Option<ArtistMap>, String> {
    let catalog = state.get_or_build_catalog().await?;
    let (db, cache) = (state.db.clone(), cache.inner().clone());
    tokio::task::spawn_blocking(move || Ok(cache.artists(&catalog, &db)?.graph(&catalog, &name, &options.unwrap_or_default())))
        .await
        .map_err(|e| e.to_string())?
}
