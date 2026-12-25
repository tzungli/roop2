//! Everything a person changes about an album in the library by hand. The audio files are never touched, and
//! neither rescans nor online lookups overwrite what is stored here.
//!
//! Uses rows of the existing `metadata_kv_cache` table, so no database upgrade is needed:
//! `manual_track` (title and numbers per track), `manual_genre`, `manual_credits` (which credit roles of a track or
//! album are the person's own), `album_label`, `album_details` and `previous_cover` (covers a track had before).
//! For TIDAL albums `tidal_edit` keeps what TIDAL says next to it.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::credits::{canonical_album_key, normalize_person_name, now_unix_secs, CreditRecord};
use crate::db::LibraryDatabase;

pub const NS_TRACK: &str = "manual_track";
pub const NS_CREDITS: &str = "manual_credits";
pub const NS_DETAILS: &str = "album_details";
pub const NS_LABEL: &str = "album_label";
pub const NS_PREVIOUS_COVER: &str = "previous_cover";
pub const SOURCE_MANUAL: &str = "manual";
const COVERS_KEPT: usize = 5;

/// Condition for `ON CONFLICT DO UPDATE` on `metadata_kv_cache`: rows a person wrote stay.
pub(crate) const KEEP_MANUAL_ROWS: &str = "WHERE NOT (metadata_kv_cache.namespace IN ('album_label', 'album_details', 'manual_track', 'manual_genre', 'tidal_edit', 'tidal_edit_album')
    AND metadata_kv_cache.value_json LIKE '%\"manual\":true%')";

pub(crate) const ROLES: [&str; 7] = ["artist", "producer", "composer", "lyricist", "arranger", "musician", "engineer"];

/// Only the fields that are present change.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AlbumMetadataUpdate {
    pub track_ids: Vec<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub artist: Option<String>,
    pub year: Option<u32>,
    pub clear_year: bool,
    /// An empty text clears the genre.
    pub genre: Option<String>,
    pub cover_path: Option<String>,
    /// The online cover that was on screen for an album without one of its own.
    pub shown_cover: Option<String>,
    pub tracks: Vec<TrackEdit>,
    /// An empty text clears the field; the same goes for the next two.
    pub label: Option<String>,
    pub catalog_number: Option<String>,
    pub barcode: Option<String>,
    pub credits: Vec<RoleEdit>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TrackEdit {
    pub id: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    /// 0 clears the number.
    pub track_number: Option<u32>,
    pub disk_number: Option<u32>,
}

/// The complete list of people in one role on this album. Replaces what was there.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RoleEdit {
    pub role: String,
    pub people: Vec<PersonEdit>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PersonEdit {
    /// Empty: the album as a whole.
    pub track_id: String,
    pub name: String,
    pub role_raw: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AlbumDetails {
    pub catalog_number: String,
    pub barcode: String,
    pub manual: bool,
}

/// What a person set for one track, kept so that a rescan of the file can restore it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ManualTrack {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_number: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_number: Option<u32>,
    pub manual: bool,
}

pub(crate) fn lock_key(track_id: &str, album_key: &str, role: &str) -> String {
    if track_id.is_empty() {
        format!("album:{album_key}|{role}")
    } else {
        format!("{track_id}|{role}")
    }
}

/// The track a `manual_credits` entry belongs to; `None` for a whole album.
pub fn locked_track_id(entry_key: &str) -> Option<&str> {
    if entry_key.starts_with("album:") {
        return None;
    }
    entry_key.rsplit_once('|').map(|(id, _)| id)
}

/// Whether the person decided on this role, so that rows from files or the internet stay out.
/// Rows that merely repeat the artist fields of the track always stay.
pub(crate) fn role_is_locked(conn: &Connection, c: &CreditRecord) -> Result<bool> {
    if c.source == SOURCE_MANUAL || c.source == "track_meta" {
        return Ok(false);
    }
    let mut stmt = conn.prepare_cached("SELECT 1 FROM metadata_kv_cache WHERE namespace = 'manual_credits' AND entry_key = ?1")?;
    Ok(stmt.exists(params![lock_key(&c.track_id, &c.album_key, &c.role)])?)
}

pub(crate) fn read_kv(conn: &Connection, namespace: &str, key: &str) -> Result<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT value_json FROM metadata_kv_cache WHERE namespace = ?1 AND entry_key = ?2")?
        .query_row(params![namespace, key], |r| r.get(0))
        .optional()?)
}

pub(crate) fn write_kv(conn: &Connection, namespace: &str, key: &str, value: &str) -> Result<()> {
    conn.prepare_cached("INSERT OR REPLACE INTO metadata_kv_cache (namespace, entry_key, value_json, updated_at) VALUES (?1, ?2, ?3, ?4)")?
        .execute(params![namespace, key, value, now_unix_secs() as i64])?;
    Ok(())
}

pub(crate) fn manual_track(conn: &Connection, track_id: &str) -> Option<ManualTrack> {
    read_kv(conn, NS_TRACK, track_id).ok().flatten().and_then(|v| serde_json::from_str(&v).ok())
}

pub(crate) fn local_track_ids(conn: &Connection, wanted: &[String]) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    let mut stmt = conn.prepare_cached(
        "SELECT 1 FROM tracks WHERE id = ?1 AND COALESCE(is_tidal, 0) = 0 AND LOWER(COALESCE(path, '')) NOT LIKE 'tidal://%'",
    )?;
    let mut out = Vec::new();
    for id in wanted.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if seen.insert(id) && stmt.exists(params![id])? {
            out.push(id.to_string());
        }
    }
    Ok(out)
}

/// The tracks among `wanted` that are in the library, TIDAL ones included.
fn library_track_ids(conn: &Connection, wanted: &[String]) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    let mut stmt = conn.prepare_cached("SELECT 1 FROM tracks WHERE id = ?1")?;
    let mut out = Vec::new();
    for id in wanted.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if seen.insert(id) && stmt.exists(params![id])? {
            out.push(id.to_string());
        }
    }
    Ok(out)
}

pub(crate) fn album_key_of(conn: &Connection, track_id: &str) -> Result<String> {
    Ok(conn
        .prepare_cached("SELECT album, album_artist, artist, COALESCE(is_tidal, 0), tidal_album_id FROM tracks WHERE id = ?1")?
        .query_row(params![track_id], |r| {
            let (album, album_artist, artist): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
            let album_id: Option<String> = r.get(4)?;
            let artist = if album_artist.trim().is_empty() { &artist } else { &album_artist };
            Ok(canonical_album_key(r.get(3)?, album_id.as_deref(), &album, artist))
        })?)
}

/// The albums that local tracks belong to.
pub(crate) fn album_keys_in_use(conn: &Connection) -> Result<HashSet<String>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT album, COALESCE(NULLIF(TRIM(album_artist), ''), artist) FROM tracks
         WHERE COALESCE(is_tidal, 0) = 0 AND LOWER(COALESCE(path, '')) NOT LIKE 'tidal://%'",
    )?;
    let mut rows = stmt.query([])?;
    let mut keys = HashSet::new();
    while let Some(r) = rows.next()? {
        let (album, artist): (String, String) = (r.get(0)?, r.get(1)?);
        keys.insert(canonical_album_key(false, None, &album, &artist));
    }
    Ok(keys)
}

/// Per track rows that name the album; `old` becomes `new`.
pub(crate) fn move_track_rows(conn: &Connection, id: &str, old: &str, new: &str) -> Result<()> {
    for table in ["track_credits", "mb_track_artists", "mb_track_works"] {
        conn.execute(
            &format!("UPDATE OR IGNORE {table} SET album_key = ?3 WHERE track_id = ?1 AND album_key = ?2"),
            params![id, old, new],
        )?;
        conn.execute(&format!("DELETE FROM {table} WHERE track_id = ?1 AND album_key = ?2"), params![id, old])?;
    }
    Ok(())
}

/// After the album names of these tracks changed: takes along what is stored under the old names.
/// Returns the album each track belongs to now.
pub(crate) fn follow_new_names(conn: &Connection, ids: &[String], old_keys: &[String]) -> Result<Vec<String>> {
    let new_keys: Vec<String> = ids.iter().map(|id| album_key_of(conn, id)).collect::<Result<_>>()?;
    if new_keys == old_keys {
        return Ok(new_keys);
    }
    let in_use = album_keys_in_use(conn)?;
    let mut moved: HashSet<&str> = HashSet::new();
    for (i, id) in ids.iter().enumerate() {
        let (old, new) = (old_keys[i].as_str(), new_keys[i].as_str());
        if old == new {
            continue;
        }
        move_track_rows(conn, id, old, new)?;
        if moved.insert(old) && !in_use.contains(old) {
            let (title, artist): (String, String) = conn.query_row(
                "SELECT album, COALESCE(NULLIF(TRIM(album_artist), ''), artist) FROM tracks WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            move_album(conn, old, new, &title, &artist)?;
        }
    }
    Ok(new_keys)
}

pub(crate) fn save_manual_ids(conn: &Connection, ids: HashSet<String>) -> Result<()> {
    let sorted: std::collections::BTreeSet<String> = ids.into_iter().collect();
    conn.execute(
        "INSERT INTO app_cache (cache_key, payload, updated_at) VALUES ('roo_manual_edited_track_ids_v1', ?1, ?2)
         ON CONFLICT(cache_key) DO UPDATE SET payload = excluded.payload, updated_at = excluded.updated_at",
        params![serde_json::to_string(&sorted)?, now_unix_secs()],
    )?;
    Ok(())
}

/// Lets everything stored for an album follow it to its new name.
fn move_album(conn: &Connection, old: &str, new: &str, title: &str, artist: &str) -> Result<()> {
    for table in ["track_credits", "mb_track_artists", "mb_track_works", "mb_album_matches", "album_credit_status"] {
        conn.execute(&format!("UPDATE OR IGNORE {table} SET album_key = ?2 WHERE album_key = ?1"), params![old, new])?;
        conn.execute(&format!("DELETE FROM {table} WHERE album_key = ?1"), params![old])?;
    }
    conn.execute(
        "UPDATE album_credit_status SET album_title = ?2, album_artist = ?3 WHERE album_key = ?1",
        params![new, title, artist],
    )?;
    // With its new name MusicBrainz may know the album after all
    conn.execute("DELETE FROM mb_album_matches WHERE album_key = ?1 AND locked = 0 AND status <> 'matched'", params![new])?;
    let mut keys = vec![(NS_LABEL, old.to_string(), new.to_string()), (NS_DETAILS, old.to_string(), new.to_string())];
    keys.extend(ROLES.iter().map(|r| (NS_CREDITS, lock_key("", old, r), lock_key("", new, r))));
    for (namespace, from, to) in keys {
        conn.execute(
            "UPDATE OR IGNORE metadata_kv_cache SET entry_key = ?3 WHERE namespace = ?1 AND entry_key = ?2",
            params![namespace, from, to],
        )?;
        conn.execute("DELETE FROM metadata_kv_cache WHERE namespace = ?1 AND entry_key = ?2", params![namespace, from])?;
    }
    Ok(())
}

/// What the tags of a file say about the release it came from.
#[derive(Debug, Clone, Default)]
pub struct ReleaseTags {
    pub release_id: String,
    pub barcode: String,
    pub catalog_number: String,
}

pub fn read_release_tags(path: &std::path::Path) -> ReleaseTags {
    use lofty::file::TaggedFileExt;
    use lofty::tag::ItemKey;
    let Ok(file) = crate::tagged::read_tagged_file(path) else { return ReleaseTags::default() };
    let read = |key: ItemKey| {
        file.tags().iter().find_map(|t| t.get_string(&key)).map(|s| s.trim().to_string()).unwrap_or_default()
    };
    ReleaseTags {
        release_id: read(ItemKey::MusicBrainzReleaseId),
        barcode: read(ItemKey::Barcode),
        catalog_number: read(ItemKey::CatalogNumber),
    }
}

fn trimmed(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

impl LibraryDatabase {
    /// Stores what a person changed about an album, all of it or nothing.
    pub fn update_album_metadata(&self, upd: &AlbumMetadataUpdate) -> Result<usize> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let ids = library_track_ids(&tx, &upd.track_ids)?;
        if ids.is_empty() {
            return Ok(0);
        }
        let old_keys: Vec<String> = ids.iter().map(|id| album_key_of(&tx, id)).collect::<Result<_>>()?;

        let tidal: HashSet<&str> =
            ids.iter().filter_map(|id| crate::tidal_edit::is_tidal(&tx, id).map(|t| t.then_some(id.as_str())).transpose()).collect::<Result<_>>()?;
        for key in ids.iter().zip(&old_keys).filter(|(id, _)| tidal.contains(id.as_str())).map(|(_, key)| key).collect::<HashSet<_>>() {
            crate::tidal_edit::keep_album(&tx, key)?;
        }

        let edits: HashMap<&str, &TrackEdit> = upd.tracks.iter().map(|t| (t.id.trim(), t)).collect();
        let mut new_artists: Vec<&String> = Vec::new();
        let mut new_album_artist = false;
        {
            let mut stmt = tx.prepare(
                "UPDATE tracks
                 SET album = COALESCE(?2, album),
                     album_artist = COALESCE(?3, album_artist),
                     artist = COALESCE(?4, artist),
                     year = CASE WHEN ?5 != 0 THEN NULL WHEN ?6 IS NOT NULL THEN ?6 ELSE year END,
                     genre = COALESCE(?7, genre),
                     cover_path = CASE WHEN ?8 IS NOT NULL THEN NULLIF(?8, '') ELSE cover_path END,
                     title = COALESCE(?9, title),
                     track_number = CASE WHEN ?10 IS NOT NULL THEN NULLIF(?10, 0) ELSE track_number END,
                     disk_number = CASE WHEN ?11 IS NOT NULL THEN NULLIF(?11, 0) ELSE disk_number END
                 WHERE id = ?1",
            )?;
            for id in &ids {
                let edit = edits.get(id.as_str()).copied();
                let artist = edit.and_then(|e| trimmed(&e.artist)).or(trimmed(&upd.artist));
                let before: String = tx.query_row("SELECT artist FROM tracks WHERE id = ?1", params![id], |r| r.get(0))?;
                if artist.is_some_and(|a| a != before) {
                    new_artists.push(id);
                }
                remember_cover(&tx, id, upd)?;
                let sent = tidal.contains(id.as_str()).then(|| Self::track_by_id(&tx, id)).transpose()?;
                let title = edit.and_then(|e| trimmed(&e.title));
                let chosen_genre = upd.genre.as_deref().map(|g| crate::genre_class::parse_genre_choice(g).0);
                if let Some(g) = &upd.genre {
                    crate::genre_class::save_manual_genre(&tx, id, g)?;
                }
                stmt.execute(params![
                    id,
                    trimmed(&upd.album),
                    trimmed(&upd.album_artist),
                    artist,
                    upd.clear_year,
                    upd.year.filter(|&y| y > 0),
                    chosen_genre,
                    upd.cover_path,
                    title,
                    edit.and_then(|e| e.track_number),
                    edit.and_then(|e| e.disk_number),
                ])?;
                if let Some(sent) = &sent {
                    let now = Self::track_by_id(&tx, id)?;
                    new_album_artist |= now.album_artist != sent.album_artist;
                    crate::tidal_edit::record(&tx, sent, &now)?;
                }
                if let Some(e) = edit.filter(|e| title.is_some() || e.track_number.is_some() || e.disk_number.is_some()) {
                    let mut kept = manual_track(&tx, id).unwrap_or_default();
                    kept.manual = true;
                    kept.title = title.map(str::to_string).or(kept.title);
                    kept.track_number = e.track_number.or(kept.track_number);
                    kept.disk_number = e.disk_number.or(kept.disk_number);
                    write_kv(&tx, NS_TRACK, id, &serde_json::to_string(&kept)?)?;
                }
            }
        }

        let new_keys = follow_new_names(&tx, &ids, &old_keys)?;
        for id in &ids {
            Self::refresh_track_meta_credits_conn(&tx, id)?;
        }
        let album_keys: Vec<&str> = {
            let mut seen = HashSet::new();
            new_keys.iter().map(String::as_str).filter(|k| seen.insert(*k)).collect()
        };

        // Another source may still name the performer the person just replaced
        for id in new_artists {
            if tidal.contains(id.as_str()) {
                crate::tidal_edit::keep_credits(&tx, &album_key_of(&tx, id)?, id, "artist")?;
            }
            tx.execute(
                "DELETE FROM track_credits WHERE track_id = ?1 AND role = 'artist' AND source NOT IN ('track_meta', 'manual')",
                params![id],
            )?;
            write_kv(&tx, NS_CREDITS, &lock_key(id, "", "artist"), "{}")?;
        }
        if new_album_artist {
            for key in album_keys.iter().filter(|k| k.starts_with("tidal:")) {
                // TIDAL also lists the artist of the album as a whole
                crate::tidal_edit::keep_credits(&tx, key, "", "artist")?;
                tx.execute(
                    "DELETE FROM track_credits WHERE track_id = '' AND album_key = ?1 AND role = 'artist' AND source NOT IN ('track_meta', 'manual')",
                    params![key],
                )?;
                write_kv(&tx, NS_CREDITS, &lock_key("", key, "artist"), "{}")?;
            }
        }
        for edit in &upd.credits {
            save_role(&tx, edit, &ids, &new_keys, &album_keys)?;
        }

        for key in &album_keys {
            if let Some(label) = upd.label.as_deref().map(str::trim) {
                // An empty entry also counts as an answer: the person does not want a label here
                write_kv(&tx, NS_LABEL, key, &serde_json::json!({ "label": label, "manual": true }).to_string())?;
            }
            if upd.catalog_number.is_some() || upd.barcode.is_some() {
                let mut details = read_details(&tx, key)?;
                details.manual = true;
                if let Some(v) = &upd.catalog_number {
                    details.catalog_number = v.trim().to_string();
                }
                if let Some(v) = &upd.barcode {
                    details.barcode = v.trim().to_string();
                }
                write_kv(&tx, NS_DETAILS, key, &serde_json::to_string(&details)?)?;
            }
        }

        for key in &album_keys {
            crate::tidal_edit::refresh_status(&tx, key)?;
        }
        let mut manual_ids = Self::load_manual_edited_track_ids_conn(&tx);
        manual_ids.extend(ids.iter().cloned());
        save_manual_ids(&tx, manual_ids)?;
        crate::album_merge::follow_edit(&tx, &ids)?;
        tx.commit()?;
        Ok(ids.len())
    }

    /// Covers these tracks had before, and the one found online for their album.
    pub fn previous_covers(&self, track_ids: &[String]) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let ids = library_track_ids(&conn, track_ids)?;
        let mut covers: Vec<String> = Vec::new();
        for id in &ids {
            covers.extend(previous_covers_of(&conn, id)?);
        }
        if let Some(id) = ids.first() {
            let online: Option<Option<String>> = conn
                .prepare_cached("SELECT cover_path FROM album_credit_status WHERE album_key = ?1")?
                .query_row(params![album_key_of(&conn, id)?], |r| r.get(0))
                .optional()?;
            covers.extend(online.flatten().filter(|c| !c.is_empty()));
        }
        let mut seen = HashSet::new();
        covers.retain(|c| seen.insert(c.clone()));
        Ok(covers)
    }

    pub fn album_details(&self, album_key: &str) -> Result<AlbumDetails> {
        read_details(&self.conn.lock().unwrap(), album_key)
    }
}

/// Keeps the cover that an edit is about to replace, the latest first.
fn remember_cover(conn: &Connection, id: &str, upd: &AlbumMetadataUpdate) -> Result<()> {
    let stored: Option<String> = conn.query_row("SELECT cover_path FROM tracks WHERE id = ?1", params![id], |r| r.get(0))?;
    let stored = stored.filter(|c| !c.is_empty());
    let leaving = match (&stored, &upd.cover_path) {
        (Some(old), Some(new)) if old != new => old.as_str(),
        (None, _) => match trimmed(&upd.shown_cover).filter(|c| c.starts_with("http")) {
            Some(shown) => shown,
            None => return Ok(()),
        },
        _ => return Ok(()),
    };
    let mut kept = previous_covers_of(conn, id)?;
    kept.retain(|c| c != leaving);
    kept.insert(0, leaving.to_string());
    kept.truncate(COVERS_KEPT);
    write_kv(conn, NS_PREVIOUS_COVER, id, &serde_json::to_string(&kept)?)
}

fn previous_covers_of(conn: &Connection, id: &str) -> Result<Vec<String>> {
    Ok(read_kv(conn, NS_PREVIOUS_COVER, id)?.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default())
}

fn read_details(conn: &Connection, album_key: &str) -> Result<AlbumDetails> {
    Ok(read_kv(conn, NS_DETAILS, album_key)?.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default())
}

fn save_role(conn: &Connection, edit: &RoleEdit, ids: &[String], keys: &[String], album_keys: &[&str]) -> Result<()> {
    let Some(role) = ROLES.iter().find(|r| **r == edit.role) else { return Ok(()) };
    let mut targets: Vec<(&str, &str)> = ids.iter().zip(keys).map(|(id, key)| (id.as_str(), key.as_str())).collect();
    targets.extend(album_keys.iter().map(|key| ("", *key)));
    let now = now_unix_secs();
    for (track_id, album_key) in targets {
        if album_key.starts_with("tidal:") {
            crate::tidal_edit::keep_credits(conn, album_key, track_id, role)?;
        }
        // The artist fields of the track are edited there, not here
        if track_id.is_empty() {
            conn.execute("DELETE FROM track_credits WHERE track_id = '' AND album_key = ?1 AND role = ?2", params![album_key, role])?;
        } else {
            conn.execute(
                "DELETE FROM track_credits WHERE track_id = ?1 AND role = ?2 AND source <> 'track_meta'",
                params![track_id, role],
            )?;
        }
        write_kv(conn, NS_CREDITS, &lock_key(track_id, album_key, role), "{}")?;

        // One row per person and role, so somebody named twice gets both descriptions
        let mut people: Vec<(String, String, Vec<&str>)> = Vec::new();
        for p in edit.people.iter().filter(|p| p.track_id == track_id) {
            let (name, raw) = (p.name.trim(), p.role_raw.trim());
            let norm = normalize_person_name(name);
            if norm.is_empty() {
                continue;
            }
            match people.iter_mut().find(|(_, n, _)| *n == norm) {
                Some((_, _, raws)) => {
                    if !raw.is_empty() && !raws.contains(&raw) {
                        raws.push(raw);
                    }
                }
                None => people.push((name.to_string(), norm, if raw.is_empty() { Vec::new() } else { vec![raw] })),
            }
        }
        for (person_name, person_norm, raws) in people {
            LibraryDatabase::upsert_credit_with_conn(
                conn,
                &CreditRecord {
                    track_id: track_id.to_string(),
                    album_key: album_key.to_string(),
                    person_name,
                    person_norm,
                    role: role.to_string(),
                    role_raw: raws.join(", "),
                    source: SOURCE_MANUAL.to_string(),
                    updated_at: now,
                },
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{TrackPatch, TrackRecord};
    use crate::identity::ReleaseFacts;
    use serde_json::json;

    fn track(n: u32) -> TrackRecord {
        TrackRecord::from_json_value(&json!({
            "id": format!("t{n}"), "filePath": format!("C:/m/{n}.flac"), "title": format!("0{n} Old {n}"),
            "artist": "Old Artist", "albumArtist": "Old Artist", "album": "Old Album", "trackNumber": n, "year": 2001,
            "genre": "Pop" }))
    }

    fn credit(track_id: &str, key: &str, name: &str, role: &str, source: &str) -> CreditRecord {
        CreditRecord {
            track_id: track_id.into(),
            album_key: key.into(),
            person_name: name.into(),
            person_norm: normalize_person_name(name),
            role: role.into(),
            role_raw: String::new(),
            source: source.into(),
            updated_at: 1,
        }
    }

    const OLD: &str = "local:old album||old artist";
    const NEW: &str = "local:new album||new artist";

    fn library() -> LibraryDatabase {
        let db = LibraryDatabase::in_memory().unwrap();
        db.bulk_upsert_tracks(&[track(1), track(2)]).unwrap();
        db.upsert_credits(
            &[
                credit("t1", OLD, "Tag Composer", "composer", "local_tag"),
                credit("t2", OLD, "Tag Producer", "producer", "local_tag"),
                credit("t1", OLD, "Old Artist", "artist", "tidal"),
                credit("", OLD, "Album Composer", "composer", "wikipedia"),
            ],
            &[],
        )
        .unwrap();
        db.kv_cache_set(NS_LABEL, OLD, r#"{"label":"Online Label"}"#, 1).unwrap();
        db.save_album_match(OLD, &ReleaseFacts { release_id: "r1".into(), ..Default::default() }, &[], true, 1).unwrap();
        db
    }

    fn people(db: &LibraryDatabase, key: &str, role: &str) -> Vec<(String, String, String)> {
        let mut out: Vec<_> = db
            .get_credits_for_album(key, &["t1".into(), "t2".into()])
            .unwrap()
            .into_iter()
            .filter(|c| c.role == role)
            .map(|c| (c.track_id, c.person_name, c.source))
            .collect();
        out.sort();
        out
    }

    fn full_edit() -> AlbumMetadataUpdate {
        serde_json::from_value(json!({
            "trackIds": ["t1", "t2"], "album": "New Album", "albumArtist": "New Artist",
            "tracks": [{ "id": "t1", "title": "New 1", "artist": "New Artist", "trackNumber": 7, "diskNumber": 2 }],
            "label": "My Label", "catalogNumber": "ABC 1", "barcode": "123",
            "credits": [{ "role": "composer", "people": [
                { "trackId": "t1", "name": "Right Composer", "roleRaw": "" },
                { "trackId": "t2", "name": "Right Composer", "roleRaw": "" }] }] }))
        .unwrap()
    }

    #[test]
    fn test_edits_survive_rescans_and_online_lookups() {
        let db = library();
        assert_eq!(db.update_album_metadata(&full_edit()).unwrap(), 2);

        // The file still says what it always said, and so do the services
        db.bulk_upsert_tracks(&[track(1), track(2)]).unwrap();
        db.upsert_credits(
            &[
                credit("t1", NEW, "Tag Composer", "composer", "local_tag"),
                credit("", NEW, "Album Composer", "composer", "wikipedia"),
                credit("t1", NEW, "Old Artist", "artist", "tidal"),
                credit("t1", NEW, "Lyricist", "lyricist", "tidal"),
                credit("t1", OLD, "Tag Arranger", "arranger", "local_tag"),
            ],
            &[],
        )
        .unwrap();
        db.kv_cache_set(NS_LABEL, NEW, r#"{"label":"Online Label"}"#, 2).unwrap();
        db.kv_cache_set_batch(NS_LABEL, &[(NEW.into(), r#"{"label":"Online Label"}"#.into(), 2)]).unwrap();
        db.update_tracks_partial(&[TrackPatch { id: "t1".into(), genre: Some("Rock".into()), year: Some(1999), ..Default::default() }])
            .unwrap();

        let t = db.get_all_tracks().unwrap().into_iter().find(|t| t.id == "t1").unwrap();
        assert_eq!((t.title.as_str(), t.artist.as_str(), t.album.as_str()), ("New 1", "New Artist", "New Album"));
        assert_eq!((t.track_number, t.disk_number, t.year, t.genre.as_str()), (Some(7), Some(2), Some(2001), "Pop"));
        let composer = |id: &str| (id.to_string(), "Right Composer".to_string(), SOURCE_MANUAL.to_string());
        assert_eq!(people(&db, NEW, "composer"), [composer("t1"), composer("t2")]);
        assert!(people(&db, NEW, "artist").iter().all(|(id, name, _)| id != "t1" || name == "New Artist"));
        assert_eq!(people(&db, NEW, "lyricist").len(), 1, "roles the person did not touch are still filled in");
        assert_eq!(people(&db, NEW, "producer").len(), 1);
        assert!(db.get_credits_for_album(OLD, &[]).unwrap().is_empty(), "a rescan does not bring the old name back");
        assert!(db.kv_cache_get(NS_LABEL, NEW).unwrap().unwrap().contains("My Label"));
        let details = db.album_details(NEW).unwrap();
        assert_eq!((details.catalog_number.as_str(), details.barcode.as_str()), ("ABC 1", "123"));
    }

    #[test]
    fn test_renaming_takes_everything_along() {
        let db = library();
        db.update_album_metadata(&AlbumMetadataUpdate {
            track_ids: vec!["t1".into(), "t2".into()],
            album: Some("New Album".into()),
            album_artist: Some("New Artist".into()),
            ..Default::default()
        })
        .unwrap();
        assert!(db.get_credits_for_album(OLD, &[]).unwrap().is_empty());
        assert_eq!(people(&db, NEW, "composer").len(), 2);
        assert_eq!(db.album_match(NEW).unwrap().unwrap().release_id, "r1");
        assert!(db.album_match(OLD).unwrap().is_none());
        assert!(db.kv_cache_get(NS_LABEL, NEW).unwrap().unwrap().contains("Online Label"));
        assert!(db.kv_cache_get(NS_LABEL, OLD).unwrap().is_none());
    }

    #[test]
    fn test_album_that_keeps_other_tracks_keeps_its_data() {
        let db = library();
        db.update_album_metadata(&AlbumMetadataUpdate {
            track_ids: vec!["t1".into()],
            album: Some("New Album".into()),
            album_artist: Some("New Artist".into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(db.album_match(OLD).unwrap().unwrap().release_id, "r1");
        assert!(db.kv_cache_get(NS_LABEL, OLD).unwrap().is_some());
        let key_of = |id: &str| db.get_credits_for_album("", &[id.to_string()]).unwrap()[0].album_key.clone();
        assert_eq!((key_of("t1").as_str(), key_of("t2").as_str()), (NEW, OLD));
    }

    #[test]
    fn test_replaced_covers_can_be_found_again() {
        let db = library();
        let ids: Vec<String> = vec!["t1".into(), "t2".into()];
        let edit = |cover: Option<&str>, shown: Option<&str>, album: Option<&str>| {
            db.update_album_metadata(&AlbumMetadataUpdate {
                track_ids: ids.clone(),
                cover_path: cover.map(Into::into),
                shown_cover: shown.map(Into::into),
                album: album.map(Into::into),
                ..Default::default()
            })
            .unwrap();
        };
        assert!(db.previous_covers(&ids).unwrap().is_empty());
        // Renaming an album whose cover only came from the internet
        edit(None, Some("https://a/1.jpg"), Some("New Album"));
        assert_eq!(db.previous_covers(&ids).unwrap(), ["https://a/1.jpg"]);
        edit(Some("C:/c/custom_a.jpg"), None, None);
        edit(Some("C:/c/custom_b.jpg"), None, None);
        assert_eq!(db.previous_covers(&ids).unwrap(), ["C:/c/custom_a.jpg", "https://a/1.jpg"]);
        // Clearing keeps it too, while saving the same cover or none changes nothing
        edit(Some(""), None, None);
        edit(None, None, Some("Newer Album"));
        assert_eq!(db.previous_covers(&ids).unwrap(), ["C:/c/custom_b.jpg", "C:/c/custom_a.jpg", "https://a/1.jpg"]);
        for n in 0..9 {
            edit(Some(&format!("C:/c/custom_{n}.jpg")), None, None);
        }
        assert_eq!(db.previous_covers(&ids).unwrap().len(), COVERS_KEPT);
    }

    #[test]
    fn test_only_named_fields_change() {
        let db = library();
        db.update_album_metadata(&serde_json::from_value(json!({ "trackIds": ["t1", "t2"], "genre": "" })).unwrap()).unwrap();
        let t = db.get_all_tracks().unwrap().into_iter().find(|t| t.id == "t1").unwrap();
        assert_eq!((t.genre.as_str(), t.year, t.title.as_str()), ("", Some(2001), "01 Old 1"));
        assert_eq!(people(&db, OLD, "composer").len(), 2);

        // A file whose tags were corrected elsewhere still updates what the person never set
        let mut fixed = track(1);
        fixed.title = "Fixed in the file".into();
        db.bulk_upsert_tracks(&[fixed]).unwrap();
        let t = db.get_all_tracks().unwrap().into_iter().find(|t| t.id == "t1").unwrap();
        assert_eq!(t.title, "Fixed in the file");
    }

    #[test]
    fn test_person_named_twice_in_one_role() {
        let db = library();
        db.update_album_metadata(
            &serde_json::from_value(json!({ "trackIds": ["t1", "t2"], "credits": [{ "role": "musician", "people": [
                { "name": "Leonard", "roleRaw": "Conductor" }, { "name": "Leonard", "roleRaw": "Piano" }] }] }))
            .unwrap(),
        )
        .unwrap();
        let rows = db.get_credits_for_album(OLD, &[]).unwrap();
        let raws: Vec<&str> = rows.iter().filter(|c| c.role == "musician").map(|c| c.role_raw.as_str()).collect();
        assert_eq!(raws, ["Conductor, Piano"]);
        assert_eq!(locked_track_id(&lock_key("t1", OLD, "composer")), Some("t1"));
        assert_eq!(locked_track_id(&lock_key("", OLD, "composer")), None);
    }
}
