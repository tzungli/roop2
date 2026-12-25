//! Other versions of the songs on an album, and the maps of related albums and artists.

use std::sync::{Arc, Mutex, Weak};

use tauri::State;

use roo_library::{ArtistIndex, ArtistMap, ArtistMapOptions, LibraryCatalog, LibraryDatabase, RelationGraph, RelationIndex, RelationOptions, SongVersions, TrackRecord};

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
    /// The library with the album from outside that was looked at last.
    visitor: Kept<(LibraryCatalog, RelationIndex)>,
}

impl RelationCache {
    fn get(&self, catalog: &Arc<LibraryCatalog>, db: &LibraryDatabase) -> Result<Arc<RelationIndex>, String> {
        keep(&self.albums, catalog, db.credits_stamp(), || Ok(RelationIndex::build(catalog, &db.relation_sources()?)))
    }

    fn visitor(&self, catalog: &Arc<LibraryCatalog>, db: &LibraryDatabase, tracks: Vec<TrackRecord>) -> Result<Arc<(LibraryCatalog, RelationIndex)>, String> {
        let ids: Vec<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
        let stamp = format!("{}|{}", db.credits_stamp(), ids.join(","));
        keep(&self.visitor, catalog, stamp, || {
            let with = catalog.with_visitor(tracks);
            let index = RelationIndex::build(&with, &db.relation_sources()?);
            Ok((with, index))
        })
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
    let Some(album) = catalog.find_same_album(&album_id, title.as_deref().unwrap_or(""), artist.as_deref().unwrap_or("")) else { return Ok(Vec::new()) };
    let (db, cache) = (state.db.clone(), cache.inner().clone());
    tokio::task::spawn_blocking(move || {
        let index = cache.get(&catalog, &db)?;
        let works = db.other_recordings_of_album_works(&catalog.album_credit_lookup(album).0).unwrap_or_default();
        Ok(index.song_versions(&catalog, album, works))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// `tracks` are those of an album that is not in the library; library albums are known already.
#[tauri::command]
pub async fn library_album_relations(
    album_id: String,
    title: Option<String>,
    artist: Option<String>,
    options: Option<RelationOptions>,
    tracks: Option<Vec<serde_json::Value>>,
    state: State<'_, LibraryState>,
    cache: State<'_, RelationCache>,
) -> Result<Option<RelationGraph>, String> {
    let catalog = state.get_or_build_catalog().await?;
    let (db, cache) = (state.db.clone(), cache.inner().clone());
    tokio::task::spawn_blocking(move || {
        let (title, artist, options) = (title.unwrap_or_default(), artist.unwrap_or_default(), options.unwrap_or_default());
        if let Some(album) = catalog.find_same_album(&album_id, &title, &artist) {
            return Ok(cache.get(&catalog, &db)?.graph(&catalog, album, &options));
        }
        let tracks: Vec<TrackRecord> = tracks.unwrap_or_default().iter().map(TrackRecord::from_json_value).collect();
        if tracks.is_empty() {
            return Ok(None);
        }
        let with = cache.visitor(&catalog, &db, tracks)?;
        let (catalog, index) = &*with;
        Ok(catalog.find_same_album(&album_id, &title, &artist).and_then(|album| index.graph(catalog, album, &options)))
    })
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
