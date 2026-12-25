//! What a person changed about a TIDAL album in the library.
//!
//! TIDAL keeps sending its own data whenever an album is loaded, added or looked up again, so each
//! changed field is stored next to what TIDAL says. The person's value wins, fields that were not
//! changed follow TIDAL, and the original can be brought back. The edits stay when the album is
//! removed from the library and apply again once it is added.
//!
//! Uses rows of the existing `metadata_kv_cache` table: `tidal_edit` per track and
//! `tidal_edit_album` per album (credits and label that made room for the person's own).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::album_edit::{album_key_of, read_kv, save_manual_ids, write_kv, NS_CREDITS, NS_DETAILS, NS_LABEL, NS_TRACK, SOURCE_MANUAL};
use crate::credits::CreditRecord;
use crate::db::{LibraryDatabase, TrackRecord};
use crate::genre_class::NS_MANUAL_GENRE;

pub const NS_TIDAL_TRACK: &str = "tidal_edit";
pub const NS_TIDAL_ALBUM: &str = "tidal_edit_album";

const FIELDS: [&str; 9] = ["title", "artist", "album", "albumArtist", "year", "genre", "cover", "trackNumber", "diskNumber"];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Change {
    now: Value,
    tidal: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct TrackEdits {
    manual: bool,
    album_id: String,
    fields: BTreeMap<String, Change>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct AlbumEdits {
    manual: bool,
    /// The stored label row before the person chose one.
    label: Option<String>,
    credits: Vec<CreditRecord>,
}

fn get(t: &TrackRecord, field: &str) -> Value {
    match field {
        "title" => json!(t.title),
        "artist" => json!(t.artist),
        "album" => json!(t.album),
        "albumArtist" => json!(t.album_artist),
        "year" => json!(t.year),
        "genre" => json!(t.genre),
        "cover" => json!(t.cover_path.as_deref().filter(|c| !c.is_empty())),
        "trackNumber" => json!(t.track_number),
        _ => json!(t.disk_number),
    }
}

fn set(t: &mut TrackRecord, field: &str, value: &Value) {
    let text = || value.as_str().unwrap_or_default().to_string();
    let number = || value.as_u64().map(|n| n as u32);
    match field {
        "title" => t.title = text(),
        "artist" => t.artist = text(),
        "album" => t.album = text(),
        "albumArtist" => t.album_artist = text(),
        "year" => t.year = number(),
        "genre" => t.genre = text(),
        "cover" => t.cover_path = value.as_str().map(str::to_string),
        "trackNumber" => t.track_number = number(),
        "diskNumber" => t.disk_number = number(),
        _ => {}
    }
}

fn is_empty(v: &Value) -> bool {
    v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty())
}

fn bare_album_id(t: &TrackRecord) -> String {
    t.tidal_album_id.as_deref().unwrap_or("").trim().trim_start_matches("tidal_album_").trim_start_matches("tidal_").to_string()
}

fn read_track(conn: &Connection, id: &str) -> Result<TrackEdits> {
    Ok(read_kv(conn, NS_TIDAL_TRACK, id)?.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_default())
}

fn save_track(conn: &Connection, id: &str, edits: &TrackEdits) -> Result<()> {
    if edits.fields.is_empty() {
        return delete_kv(conn, NS_TIDAL_TRACK, id);
    }
    write_kv(conn, NS_TIDAL_TRACK, id, &serde_json::to_string(edits)?)
}

fn read_album(conn: &Connection, album_key: &str) -> Result<Option<AlbumEdits>> {
    Ok(read_kv(conn, NS_TIDAL_ALBUM, album_key)?.map(|v| serde_json::from_str(&v).unwrap_or_default()))
}

fn delete_kv(conn: &Connection, namespace: &str, key: &str) -> Result<()> {
    conn.prepare_cached("DELETE FROM metadata_kv_cache WHERE namespace = ?1 AND entry_key = ?2")?.execute(params![namespace, key])?;
    Ok(())
}

/// The track as the library shows it, when TIDAL sends `t`: the person's fields replace TIDAL's.
/// What TIDAL says about them now is remembered. `None` when nothing was changed by hand.
pub(crate) fn with_edits(conn: &Connection, t: &TrackRecord) -> Result<Option<TrackRecord>> {
    let mut edits = read_track(conn, &t.id)?;
    if edits.fields.is_empty() {
        return Ok(None);
    }
    let mut out = t.clone();
    let mut news = false;
    for (field, change) in edits.fields.iter_mut() {
        let sent = get(t, field);
        // The library's own copy comes through here as well, and that is not what TIDAL says
        let from_tidal = field != "cover" || sent.as_str().is_some_and(|c| c.contains("tidal.com/"));
        if from_tidal && field != "genre" && !is_empty(&sent) && sent != change.now && sent != change.tidal {
            change.tidal = sent;
            news = true;
        }
        set(&mut out, field, &change.now);
    }
    if news {
        save_track(conn, &t.id, &edits)?;
    }
    Ok(Some(out))
}

/// The fields of a TIDAL track that lookups must leave alone; `None` for other tracks.
pub(crate) fn changed_fields(conn: &Connection, id: &str) -> Result<Option<HashSet<String>>> {
    if !is_tidal(conn, id)? {
        return Ok(None);
    }
    Ok(Some(read_track(conn, id)?.fields.into_keys().collect()))
}

pub(crate) fn is_tidal(conn: &Connection, id: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached("SELECT 1 FROM tracks WHERE id = ?1 AND (COALESCE(is_tidal, 0) = 1 OR LOWER(COALESCE(path, '')) LIKE 'tidal://%')")?
        .exists(params![id])?)
}

/// Notes the difference an edit made to a track. A field typed back to what TIDAL says is no
/// longer an edit.
pub(crate) fn record(conn: &Connection, before: &TrackRecord, after: &TrackRecord) -> Result<()> {
    let mut edits = read_track(conn, &after.id)?;
    edits.manual = true;
    edits.album_id = bare_album_id(after);
    for field in FIELDS {
        let (old, now) = (get(before, field), get(after, field));
        if old == now {
            continue;
        }
        let tidal = edits.fields.get(field).map_or(old, |c| c.tidal.clone());
        if field == "genre" && is_empty(&now) {
            // Without a chosen genre the album is classified again, starting from TIDAL's
            conn.execute("UPDATE tracks SET genre = ?2 WHERE id = ?1", params![after.id, tidal.as_str().unwrap_or("")])?;
            edits.fields.remove(field);
        } else if now == tidal {
            edits.fields.remove(field);
        } else {
            edits.fields.insert(field.to_string(), Change { now, tidal });
        }
    }
    save_track(conn, &after.id, &edits)
}

/// Before an edit: keeps the credits that are about to be replaced. `track_id` is empty for the
/// album as a whole.
pub(crate) fn keep_credits(conn: &Connection, album_key: &str, track_id: &str, role: &str) -> Result<()> {
    let mut album = read_album(conn, album_key)?.unwrap_or_default();
    album.manual = true;
    let mut stmt = conn.prepare_cached(
        "SELECT person_name, person_norm, role_raw, source, updated_at FROM track_credits
         WHERE album_key = ?1 AND track_id = ?2 AND role = ?3 AND source NOT IN ('track_meta', 'manual')",
    )?;
    let mut rows = stmt.query(params![album_key, track_id, role])?;
    while let Some(r) = rows.next()? {
        let c = CreditRecord {
            track_id: track_id.to_string(),
            album_key: album_key.to_string(),
            person_name: r.get(0)?,
            person_norm: r.get(1)?,
            role: role.to_string(),
            role_raw: r.get(2)?,
            source: r.get(3)?,
            updated_at: r.get(4)?,
        };
        let same = |o: &CreditRecord| (&o.track_id, &o.person_norm, &o.role, &o.source) == (&c.track_id, &c.person_norm, &c.role, &c.source);
        if !album.credits.iter().any(same) {
            album.credits.push(c);
        }
    }
    write_kv(conn, NS_TIDAL_ALBUM, album_key, &serde_json::to_string(&album)?)
}

/// Before an edit: marks the album as edited and keeps the label it had.
pub(crate) fn keep_album(conn: &Connection, album_key: &str) -> Result<()> {
    let mut album = read_album(conn, album_key)?.unwrap_or_default();
    album.manual = true;
    if let Some(label) = read_kv(conn, NS_LABEL, album_key)?.filter(|v| !v.contains("\"manual\":true")) {
        album.label = Some(label);
    }
    write_kv(conn, NS_TIDAL_ALBUM, album_key, &serde_json::to_string(&album)?)
}

/// The name, year and cover next to the credits of an edited album follow the edit.
pub(crate) fn refresh_status(conn: &Connection, album_key: &str) -> Result<()> {
    let Some(album_id) = album_key.strip_prefix("tidal:") else { return Ok(()) };
    if read_kv(conn, NS_TIDAL_ALBUM, album_key)?.is_some() {
        name_status(conn, album_key, album_id)?;
    }
    Ok(())
}

fn name_status(conn: &Connection, album_key: &str, album_id: &str) -> Result<()> {
    let row: Option<(String, String, Option<u32>, Option<String>)> = conn
        .prepare_cached(
            "SELECT album, COALESCE(NULLIF(TRIM(album_artist), ''), artist), year, cover_path FROM tracks
             WHERE COALESCE(is_tidal, 0) = 1 AND tidal_album_id IN (?1, 'tidal_' || ?1, 'tidal_album_' || ?1)
             ORDER BY COALESCE(disk_number, 1), track_number LIMIT 1",
        )?
        .query_row(params![album_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .optional()?;
    if let Some((title, artist, year, cover)) = row {
        conn.prepare_cached("UPDATE album_credit_status SET album_title = ?2, album_artist = ?3, year = ?4, cover_path = ?5 WHERE album_key = ?1")?
            .execute(params![album_key, title, artist, year, cover])?;
    }
    Ok(())
}

impl LibraryDatabase {
    /// Gives the TIDAL albums these tracks belong to back everything TIDAL says about them.
    /// Returns the number of tracks.
    pub fn restore_tidal_original(&self, track_ids: &[String]) -> Result<usize> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut ids: BTreeSet<String> = BTreeSet::new();
        for id in track_ids {
            if is_tidal(&tx, id)? {
                ids.insert(id.clone());
            }
        }
        let keys: BTreeSet<String> = ids.iter().map(|id| album_key_of(&tx, id)).collect::<Result<_>>()?;
        for album_id in keys.iter().filter_map(|k| k.strip_prefix("tidal:")) {
            let mut stmt = tx.prepare(
                "SELECT id FROM tracks WHERE COALESCE(is_tidal, 0) = 1 AND tidal_album_id IN (?1, 'tidal_' || ?1, 'tidal_album_' || ?1)",
            )?;
            ids.extend(stmt.query_map(params![album_id], |r| r.get::<_, String>(0))?.flatten());
        }
        let mut all: HashSet<String> = ids.iter().cloned().collect();
        for id in &ids {
            let mut t = Self::track_by_id(&tx, id)?;
            for (field, change) in &read_track(&tx, id)?.fields {
                set(&mut t, field, &change.tidal);
            }
            tx.execute(
                "UPDATE tracks SET title = ?2, artist = ?3, album = ?4, album_artist = ?5, year = ?6, genre = ?7, cover_path = ?8,
                     track_number = ?9, disk_number = ?10 WHERE id = ?1",
                params![id, t.title, t.artist, t.album, t.album_artist, t.year, t.genre, t.cover_path, t.track_number, t.disk_number],
            )?;
        }
        for key in &keys {
            // Tracks of the album that are not in the library at the moment
            if let Some(album_id) = key.strip_prefix("tidal:") {
                let mut stmt = tx.prepare("SELECT entry_key FROM metadata_kv_cache WHERE namespace = ?1 AND json_extract(value_json, '$.albumId') = ?2")?;
                let rows = stmt.query_map(params![NS_TIDAL_TRACK, album_id], |r| r.get::<_, String>(0))?;
                all.extend(rows.flatten());
            }
        }
        for id in &all {
            for namespace in [NS_TIDAL_TRACK, NS_TRACK, NS_MANUAL_GENRE] {
                delete_kv(&tx, namespace, id)?;
            }
        }
        for key in &keys {
            let mut locks: Vec<String> = Vec::new();
            {
                let mut stmt = tx.prepare("SELECT entry_key FROM metadata_kv_cache WHERE namespace = ?1")?;
                for lock in stmt.query_map(params![NS_CREDITS], |r| r.get::<_, String>(0))?.flatten() {
                    let Some((owner, _)) = lock.rsplit_once('|') else { continue };
                    if all.contains(owner) || owner.strip_prefix("album:") == Some(key.as_str()) {
                        locks.push(lock);
                    }
                }
            }
            for lock in &locks {
                delete_kv(&tx, NS_CREDITS, lock)?;
            }
            tx.execute("DELETE FROM track_credits WHERE album_key = ?1 AND source = ?2", params![key, SOURCE_MANUAL])?;
            let kept = read_album(&tx, key)?.unwrap_or_default();
            for c in &kept.credits {
                Self::upsert_credit_with_conn(&tx, c)?;
            }
            // An online version may have been linked while editing
            for table in ["mb_album_matches", "mb_track_artists", "mb_track_works"] {
                tx.execute(&format!("DELETE FROM {table} WHERE album_key = ?1"), params![key])?;
            }
            delete_kv(&tx, NS_DETAILS, key)?;
            match &kept.label {
                Some(label) => write_kv(&tx, NS_LABEL, key, label)?,
                None if read_kv(&tx, NS_LABEL, key)?.is_some_and(|v| v.contains("\"manual\":true")) => delete_kv(&tx, NS_LABEL, key)?,
                None => {}
            }
            delete_kv(&tx, NS_TIDAL_ALBUM, key)?;
            // Credits that TIDAL sent while the person's own were in place were turned away
            let role_of = |lock: &str| lock.rsplit_once('|').map(|(_, role)| role.to_string()).unwrap_or_default();
            if locks.iter().any(|l| !kept.credits.iter().any(|c| c.role == role_of(l))) {
                tx.execute("DELETE FROM album_credit_status WHERE album_key = ?1", params![key])?;
            } else if let Some(album_id) = key.strip_prefix("tidal:") {
                name_status(&tx, key, album_id)?;
            }
        }
        for id in &ids {
            Self::refresh_track_meta_credits_conn(&tx, id)?;
        }
        let mut manual_ids = Self::load_manual_edited_track_ids_conn(&tx);
        manual_ids.retain(|id| !all.contains(id));
        save_manual_ids(&tx, manual_ids)?;
        tx.commit()?;
        Ok(ids.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::album_edit::AlbumMetadataUpdate;
    use crate::credits::normalize_person_name;
    use crate::db::{AlbumStatusInput, TrackPatch};

    const KEY: &str = "tidal:77";
    const COVER: &str = "https://resources.tidal.com/images/a/640x640.jpg";

    fn sent(n: u32) -> TrackRecord {
        TrackRecord::from_json_value(&json!({
            "id": format!("tidal_{n}"), "tidalId": n, "tidalAlbumId": "77", "isTidal": true, "title": format!("Song {n}"),
            "artist": if n == 1 { "Singer" } else { "Singer, Guest" }, "album": "TIDAL Name", "year": 2020, "genre": "Pop",
            "trackNumber": n, "discNumber": 1, "cover": COVER }))
    }

    fn credit(track_id: &str, name: &str, role: &str) -> CreditRecord {
        CreditRecord {
            track_id: track_id.into(),
            album_key: KEY.into(),
            person_name: name.into(),
            person_norm: normalize_person_name(name),
            role: role.into(),
            role_raw: String::new(),
            source: "tidal".into(),
            updated_at: 1,
        }
    }

    fn status() -> AlbumStatusInput {
        AlbumStatusInput {
            album_key: KEY.into(),
            source: "tidal".into(),
            credit_count: 4,
            album_title: "TIDAL Name".into(),
            album_artist: "Singer".into(),
            is_tidal: true,
            tidal_album_id: Some("77".into()),
            year: Some(2020),
            cover_path: Some(COVER.into()),
        }
    }

    fn tidal_credits() -> Vec<CreditRecord> {
        vec![
            credit("", "Singer", "artist"),
            credit("tidal_1", "Singer", "artist"),
            credit("tidal_1", "TIDAL Composer", "composer"),
            credit("tidal_2", "TIDAL Composer", "composer"),
            credit("tidal_1", "TIDAL Producer", "producer"),
        ]
    }

    fn library() -> LibraryDatabase {
        let db = LibraryDatabase::in_memory().unwrap();
        db.bulk_upsert_tracks(&[sent(1), sent(2)]).unwrap();
        db.upsert_credits(&tidal_credits(), &[status()]).unwrap();
        db.kv_cache_set(NS_LABEL, KEY, r#"{"label":"TIDAL Label"}"#, 1).unwrap();
        db
    }

    fn edit() -> AlbumMetadataUpdate {
        serde_json::from_value(json!({
            "trackIds": ["tidal_1", "tidal_2"], "album": "My Name", "albumArtist": "My Artist", "genre": "Jazz",
            "coverPath": "C:/covers/custom_1.jpg", "label": "My Label", "barcode": "123",
            "tracks": [{ "id": "tidal_1", "title": "My Song", "artist": "My Singer", "trackNumber": 9 }],
            "credits": [{ "role": "composer", "people": [{ "trackId": "tidal_1", "name": "My Composer" }] }] }))
        .unwrap()
    }

    fn track(db: &LibraryDatabase, id: &str) -> TrackRecord {
        db.get_all_tracks().unwrap().into_iter().find(|t| t.id == id).unwrap()
    }

    fn people(db: &LibraryDatabase, role: &str) -> Vec<(String, String)> {
        let mut out: Vec<_> = db
            .get_credits_for_album(KEY, &["tidal_1".into(), "tidal_2".into()])
            .unwrap()
            .into_iter()
            .filter(|c| c.role == role && c.source != "track_meta")
            .map(|c| (c.track_id, c.person_name))
            .collect();
        out.sort();
        out
    }

    /// Everything about the album that a person can see.
    fn snapshot(db: &LibraryDatabase) -> String {
        let mut tracks = db.get_all_tracks().unwrap();
        tracks.sort_by(|a, b| a.id.cmp(&b.id));
        tracks.iter_mut().for_each(|t| t.date_added = 0);
        let mut credits: Vec<_> = db
            .get_credits_for_album(KEY, &["tidal_1".into(), "tidal_2".into()])
            .unwrap()
            .into_iter()
            .map(|c| format!("{}|{}|{}|{}", c.track_id, c.role, c.person_name, c.source))
            .collect();
        credits.sort();
        let kv: Vec<_> = [NS_LABEL, NS_DETAILS, NS_TIDAL_TRACK, NS_TIDAL_ALBUM, NS_CREDITS, NS_TRACK, NS_MANUAL_GENRE]
            .iter()
            .map(|ns| db.kv_cache_get_all(ns).unwrap().into_iter().collect::<BTreeMap<_, _>>())
            .collect();
        format!("{}\n{credits:?}\n{kv:?}\n{:?}", serde_json::to_string(&tracks).unwrap(), db.get_manual_edited_track_ids().unwrap())
    }

    fn assert_edited(db: &LibraryDatabase) {
        let (one, two) = (track(db, "tidal_1"), track(db, "tidal_2"));
        assert_eq!((one.title.as_str(), one.artist.as_str(), one.track_number), ("My Song", "My Singer", Some(9)));
        assert_eq!((two.title.as_str(), two.artist.as_str(), two.track_number), ("Song 2", "Singer, Guest", Some(2)));
        for t in [&one, &two] {
            assert_eq!((t.album.as_str(), t.album_artist.as_str(), t.genre.as_str()), ("My Name", "My Artist", "Jazz"));
            assert_eq!((t.cover_path.as_deref(), t.tidal_album_id.as_deref()), (Some("C:/covers/custom_1.jpg"), Some("77")));
        }
        assert_eq!(people(db, "composer"), [("tidal_1".to_string(), "My Composer".to_string())]);
        assert!(people(db, "artist").is_empty());
        assert_eq!(people(db, "producer").len(), 1);
        assert!(db.kv_cache_get(NS_LABEL, KEY).unwrap().unwrap().contains("My Label"));
        assert_eq!(db.album_details(KEY).unwrap().barcode, "123");
    }

    #[test]
    fn test_tidal_never_overwrites_an_edit() {
        let db = library();
        assert_eq!(db.update_album_metadata(&edit()).unwrap(), 2);
        assert_edited(&db);

        db.bulk_upsert_tracks(&[sent(1), sent(2)]).unwrap();
        db.sync_library_tracks(&[sent(1), sent(2)]).unwrap();
        db.insert_or_update_track(&sent(1)).unwrap();
        db.upsert_credits(&tidal_credits(), &[status()]).unwrap();
        db.kv_cache_set(NS_LABEL, KEY, r#"{"label":"TIDAL Label"}"#, 2).unwrap();
        db.update_tracks_partial(&[TrackPatch {
            id: "tidal_1".into(),
            title: Some("Song 1".into()),
            genre: Some("Rock".into()),
            album: Some("TIDAL Name".into()),
            cover_path: Some(COVER.into()),
            year: Some(1999),
            ..Default::default()
        }])
        .unwrap();
        assert_edited(&db);
        assert_eq!(track(&db, "tidal_1").year, Some(1999), "fields that were not changed follow the lookups");

        let (title, artist): (String, String) = {
            let conn = db.conn.lock().unwrap();
            conn.query_row("SELECT album_title, album_artist FROM album_credit_status WHERE album_key = ?1", [KEY], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
        };
        assert_eq!((title.as_str(), artist.as_str()), ("My Name", "My Artist"));
    }

    #[test]
    fn test_unchanged_fields_follow_tidal() {
        let db = library();
        db.update_album_metadata(&edit()).unwrap();
        let mut newer = sent(1);
        (newer.title, newer.year, newer.disk_number) = ("Song 1 (Remastered)".into(), Some(2024), Some(2));
        db.bulk_upsert_tracks(&[newer]).unwrap();
        let t = track(&db, "tidal_1");
        assert_eq!((t.title.as_str(), t.year, t.disk_number), ("My Song", Some(2024), Some(2)));
        db.restore_tidal_original(&["tidal_1".into(), "tidal_2".into()]).unwrap();
        assert_eq!(track(&db, "tidal_1").title, "Song 1 (Remastered)", "the original is what TIDAL said last");
    }

    #[test]
    fn test_restoring_leaves_no_trace() {
        let db = library();
        let before = snapshot(&db);
        db.update_album_metadata(&edit()).unwrap();
        db.update_album_metadata(&AlbumMetadataUpdate { track_ids: vec!["tidal_2".into()], album: Some("Again".into()), clear_year: true, ..Default::default() }).unwrap();
        db.bulk_upsert_tracks(&[sent(1), sent(2)]).unwrap();
        assert_eq!(track(&db, "tidal_2").year, None);
        assert_eq!(db.restore_tidal_original(&["tidal_1".into(), "tidal_2".into()]).unwrap(), 2);
        assert_eq!(snapshot(&db), before);
    }

    #[test]
    fn test_edits_return_with_the_album() {
        let db = library();
        db.update_album_metadata(&edit()).unwrap();
        assert_eq!(db.remove_tidal_album("77").unwrap(), 2);
        assert!(db.get_all_tracks().unwrap().is_empty());
        db.bulk_upsert_tracks(&[sent(1), sent(2)]).unwrap();
        db.upsert_credits(&tidal_credits(), &[status()]).unwrap();
        assert_edited(&db);
        db.restore_tidal_original(&["tidal_1".into(), "tidal_2".into()]).unwrap();
        assert_eq!(track(&db, "tidal_1").title, "Song 1");
    }

    #[test]
    fn test_typing_the_original_back_ends_the_edit() {
        let db = library();
        let title = |t: &str| AlbumMetadataUpdate { track_ids: vec!["tidal_1".into()], album: Some(t.into()), ..Default::default() };
        db.update_album_metadata(&title("Mine")).unwrap();
        db.update_album_metadata(&title("TIDAL Name")).unwrap();
        assert_eq!(db.kv_cache_get(NS_TIDAL_TRACK, "tidal_1").unwrap(), None);
        let mut renamed = sent(1);
        renamed.album = "New TIDAL Name".into();
        db.bulk_upsert_tracks(&[renamed]).unwrap();
        assert_eq!(track(&db, "tidal_1").album, "New TIDAL Name");
    }

    #[test]
    fn test_credits_missed_during_the_edit_are_looked_up_again() {
        let db = LibraryDatabase::in_memory().unwrap();
        db.bulk_upsert_tracks(&[sent(1), sent(2)]).unwrap();
        db.update_album_metadata(&edit()).unwrap();
        db.upsert_credits(&tidal_credits(), &[status()]).unwrap();
        assert!(db.get_unchecked_tidal_albums(9).unwrap().is_empty());
        db.restore_tidal_original(&["tidal_1".into()]).unwrap();
        assert!(!db.get_unchecked_tidal_albums(9).unwrap().is_empty());
        assert_eq!(track(&db, "tidal_2").album, "TIDAL Name", "the whole album goes back");
        assert!(people(&db, "composer").iter().all(|(_, name)| name != "My Composer"));
    }

    #[test]
    fn test_local_albums_are_not_restored() {
        let db = LibraryDatabase::in_memory().unwrap();
        db.bulk_upsert_tracks(&[TrackRecord::from_json_value(&json!({ "id": "a", "filePath": "C:/m/a.flac", "title": "A", "album": "B", "artist": "C" }))]).unwrap();
        db.update_album_metadata(&AlbumMetadataUpdate { track_ids: vec!["a".into()], album: Some("Mine".into()), ..Default::default() }).unwrap();
        assert_eq!(db.restore_tidal_original(&["a".into()]).unwrap(), 0);
        assert_eq!(track(&db, "a").album, "Mine");
        assert!(db.kv_cache_get_all(NS_TIDAL_TRACK).unwrap().is_empty());
    }
}
