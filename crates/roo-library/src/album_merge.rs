//! Several local albums shown as one, usually the discs of a set that were tagged as separate albums.
//! The audio files are never touched, and a merge can be undone at any time.
//!
//! The tracks themselves get the name, year, cover and disc numbers of the merged album, marked as edited by
//! hand so that rescans leave them alone. What they said before is kept in two namespaces of the existing
//! `metadata_kv_cache` table, so no database upgrade is needed: `album_merge` has one entry per merged album,
//! `album_merge_track` one per track. A version that does not know them groups by folder as it always did.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{bail, Result};
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::album_edit::{
    album_key_of, album_keys_in_use, follow_new_names, local_track_ids, lock_key, manual_track, move_track_rows, read_kv,
    save_manual_ids, write_kv, ManualTrack, NS_CREDITS, NS_DETAILS, NS_LABEL, NS_TRACK, ROLES,
};
use crate::catalog::{local_track_album_dir, LibraryCatalog};
use crate::credits::canonical_album_key;
use crate::db::{LibraryDatabase, TrackRecord};
use crate::genre_class::NS_MANUAL_GENRE;

pub const NS_MERGE: &str = "album_merge";
pub const NS_MERGE_TRACK: &str = "album_merge_track";
/// Groups of albums the person said do not belong together.
pub const NS_MERGE_DISMISSED: &str = "album_merge_dismissed";

const ALBUM_TABLES: [&str; 3] = ["track_credits", "album_credit_status", "mb_album_matches"];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MergeRequest {
    pub title: String,
    pub artist: String,
    pub year: Option<u32>,
    /// Which of `discs` the cover comes from.
    pub cover_disc: usize,
    pub discs: Vec<MergeDisc>,
    /// Ratings and favourites of the single albums, handed back when the album is split.
    pub marks: Vec<Value>,
}

/// One of the albums. If its tracks already have several disc numbers it takes as many, from `number` on.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MergeDisc {
    pub track_ids: Vec<String>,
    pub number: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Group {
    title: String,
    artist: String,
    year: Option<u32>,
    cover: Option<String>,
    marks: Vec<Value>,
    /// Rows stored for the single albums as a whole: their matches, labels and credits.
    rows: Vec<StoredRow>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredRow {
    table: String,
    album: String,
    row: serde_json::Map<String, Value>,
}

/// A track as it was before the merge.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Original {
    album: String,
    album_artist: String,
    artist: String,
    year: Option<u32>,
    cover: Option<String>,
    track_number: Option<u32>,
    disk_number: Option<u32>,
    manual_track_number: Option<u32>,
    manual_disk_number: Option<u32>,
    /// Whether the person had edited the track already.
    manual: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Member {
    group: String,
    original: Original,
}

struct Row {
    path: String,
    now: Original,
}

fn read_row(conn: &Connection, id: &str, manual_ids: &HashSet<String>) -> Result<Option<Row>> {
    let row = conn
        .prepare_cached("SELECT path, album, album_artist, artist, year, cover_path, track_number, disk_number FROM tracks WHERE id = ?1")?
        .query_row(params![id], |r| {
            Ok(Row {
                path: r.get(0)?,
                now: Original {
                    album: r.get(1)?,
                    album_artist: r.get(2)?,
                    artist: r.get(3)?,
                    year: r.get(4)?,
                    cover: r.get(5)?,
                    track_number: r.get(6)?,
                    disk_number: r.get(7)?,
                    ..Default::default()
                },
            })
        })
        .optional()?;
    Ok(row.map(|mut r| {
        let edited = manual_track(conn, id).unwrap_or_default();
        r.now.manual_track_number = edited.track_number;
        r.now.manual_disk_number = edited.disk_number;
        r.now.manual = manual_ids.contains(id);
        r
    }))
}

fn read_group(conn: &Connection, id: &str) -> Result<Option<Group>> {
    Ok(read_kv(conn, NS_MERGE, id)?.and_then(|v| serde_json::from_str(&v).ok()))
}

fn read_member(conn: &Connection, track_id: &str) -> Result<Option<Member>> {
    Ok(read_kv(conn, NS_MERGE_TRACK, track_id)?.and_then(|v| serde_json::from_str(&v).ok()))
}

fn write_json<T: Serialize>(conn: &Connection, namespace: &str, key: &str, value: &T) -> Result<()> {
    write_kv(conn, namespace, key, &serde_json::to_string(value)?)
}

fn delete_kv(conn: &Connection, namespace: &str, key: &str) -> Result<()> {
    conn.prepare_cached("DELETE FROM metadata_kv_cache WHERE namespace = ?1 AND entry_key = ?2")?.execute(params![namespace, key])?;
    Ok(())
}

fn all_members(conn: &Connection) -> Result<HashMap<String, Member>> {
    // A library whose upgrade was put off because it could not be backed up has no such table yet
    if !conn.prepare_cached("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'metadata_kv_cache'")?.exists([])? {
        return Ok(Default::default());
    }
    let mut stmt = conn.prepare_cached("SELECT entry_key, value_json FROM metadata_kv_cache WHERE namespace = ?1")?;
    let rows = stmt.query_map(params![NS_MERGE_TRACK], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = HashMap::new();
    for row in rows {
        let (id, value) = row?;
        if let Ok(member) = serde_json::from_str::<Member>(&value) {
            out.insert(id, member);
        }
    }
    Ok(out)
}

pub(crate) fn mark_merged(conn: &Connection, tracks: &mut [TrackRecord]) -> Result<()> {
    let members = all_members(conn)?;
    if !members.is_empty() {
        for t in tracks.iter_mut().filter(|t| !t.is_tidal) {
            t.merge_id = members.get(&t.id).map(|m| m.group.clone());
        }
    }
    Ok(())
}

fn album_kv_keys(album: &str) -> Vec<(&'static str, String)> {
    let mut keys = vec![(NS_LABEL, album.to_string()), (NS_DETAILS, album.to_string())];
    keys.extend(ROLES.iter().map(|r| (NS_CREDITS, lock_key("", album, r))));
    keys
}

fn whole_album(table: &str) -> &'static str {
    if table == "track_credits" {
        "album_key = ?1 AND track_id = ''"
    } else {
        "album_key = ?1"
    }
}

fn read_album_rows(conn: &Connection, album: &str) -> Result<Vec<StoredRow>> {
    let mut out = Vec::new();
    for table in ALBUM_TABLES {
        let mut stmt = conn.prepare(&format!("SELECT * FROM {table} WHERE {}", whole_album(table)))?;
        let columns: Vec<String> = stmt.column_names().into_iter().map(str::to_string).collect();
        let mut rows = stmt.query(params![album])?;
        while let Some(r) = rows.next()? {
            let mut row = serde_json::Map::new();
            for (i, name) in columns.iter().enumerate().filter(|(_, n)| *n != "id") {
                let value = match r.get_ref(i)? {
                    ValueRef::Integer(v) => v.into(),
                    ValueRef::Real(v) => v.into(),
                    ValueRef::Text(v) => String::from_utf8_lossy(v).into_owned().into(),
                    _ => Value::Null,
                };
                row.insert(name.clone(), value);
            }
            out.push(StoredRow { table: table.into(), album: album.into(), row });
        }
    }
    for (namespace, key) in album_kv_keys(album) {
        if let Some(value) = read_kv(conn, namespace, &key)? {
            let row = serde_json::Map::from_iter([("key".to_string(), key.into()), ("value".to_string(), value.into())]);
            out.push(StoredRow { table: namespace.into(), album: album.into(), row });
        }
    }
    Ok(out)
}

fn delete_album_rows(conn: &Connection, album: &str) -> Result<()> {
    for table in ALBUM_TABLES {
        conn.execute(&format!("DELETE FROM {table} WHERE {}", whole_album(table)), params![album])?;
    }
    for (namespace, key) in album_kv_keys(album) {
        delete_kv(conn, namespace, &key)?;
    }
    Ok(())
}

/// Puts a row back unless there is one already. The rows may come from a backup file, so names are checked.
fn restore_row(conn: &Connection, stored: &StoredRow) -> Result<()> {
    if [NS_LABEL, NS_DETAILS, NS_CREDITS].contains(&stored.table.as_str()) {
        if let (Some(key), Some(value)) = (stored.row.get("key").and_then(Value::as_str), stored.row.get("value").and_then(Value::as_str)) {
            if read_kv(conn, &stored.table, key)?.is_none() {
                write_kv(conn, &stored.table, key, value)?;
            }
        }
        return Ok(());
    }
    if !ALBUM_TABLES.contains(&stored.table.as_str()) {
        return Ok(());
    }
    let known: HashSet<String> = conn
        .prepare(&format!("SELECT * FROM {} LIMIT 0", stored.table))?
        .column_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    let (names, values): (Vec<&str>, Vec<SqlValue>) = stored
        .row
        .iter()
        .filter(|(name, _)| known.contains(name.as_str()) && *name != "id")
        .map(|(name, v)| {
            let value = match v {
                Value::String(s) => SqlValue::Text(s.clone()),
                Value::Number(n) => n.as_i64().map(SqlValue::Integer).unwrap_or_else(|| SqlValue::Real(n.as_f64().unwrap_or(0.0))),
                _ => SqlValue::Null,
            };
            (name.as_str(), value)
        })
        .unzip();
    if !names.is_empty() {
        conn.execute(
            &format!("INSERT OR IGNORE INTO {} ({}) VALUES ({})", stored.table, names.join(", "), vec!["?"; names.len()].join(", ")),
            params_from_iter(values),
        )?;
    }
    Ok(())
}

fn set_numbers(conn: &Connection, id: &str, track_number: Option<u32>, disk_number: Option<u32>) -> Result<()> {
    let kept = ManualTrack { track_number, disk_number, manual: true, ..manual_track(conn, id).unwrap_or_default() };
    write_json(conn, NS_TRACK, id, &kept)
}

/// Gives a track the name of the merged album. An album without a year or cover leaves the cover as it is.
fn name_track(conn: &Connection, id: &str, group: &Group) -> Result<()> {
    conn.prepare_cached("UPDATE tracks SET album = ?2, album_artist = ?3, year = ?4, cover_path = COALESCE(?5, cover_path) WHERE id = ?1")?
        .execute(params![id, group.title, group.artist, group.year, group.cover])?;
    Ok(())
}

/// Called after tracks were read from files. New files next to a merged disc join it, and tracks that
/// had been removed from the library get the name of the merged album again.
pub(crate) fn join_new_files(conn: &Connection, ids: &[String]) -> Result<()> {
    let mut members = all_members(conn)?;
    if members.is_empty() {
        return Ok(());
    }
    let mut manual_ids = LibraryDatabase::load_manual_edited_track_ids_conn(conn);
    // Album folder and former title of every merged disc -> merged album, former disc number -> disc number
    type Discs = BTreeMap<u32, u32>;
    let mut places: HashMap<(String, String), (String, Discs)> = HashMap::new();
    let mut last_disc: HashMap<String, u32> = HashMap::new();
    let place_of = |path: &str, album: &str| (local_track_album_dir(path), album.trim().to_lowercase());
    for (id, m) in &members {
        let row = conn
            .prepare_cached("SELECT path, disk_number FROM tracks WHERE id = ?1")?
            .query_row(params![id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<u32>>(1)?)))
            .optional()?;
        if let Some((path, disc)) = row {
            let disc = disc.unwrap_or(1);
            let place = places.entry(place_of(&path, &m.original.album)).or_insert_with(|| (m.group.clone(), Discs::new()));
            place.1.insert(m.original.disk_number.unwrap_or(1), disc);
            let last = last_disc.entry(m.group.clone()).or_default();
            *last = disc.max(*last);
        }
    }
    let mut joined = false;
    for id in ids {
        let Some(row) = read_row(conn, id, &manual_ids)? else { continue };
        let group_id = match members.get(id) {
            Some(m) => {
                let m = m.clone();
                let Some(group) = read_group(conn, &m.group)? else { continue };
                if row.now.album != m.original.album || row.now.album == group.title {
                    continue;
                }
                m.group
            }
            None if row.now.manual => continue,
            None => {
                let place = place_of(&row.path, &row.now.album);
                if place.0.is_empty() || place.1.is_empty() {
                    continue;
                }
                let Some((group, discs)) = places.get_mut(&place) else { continue };
                let last = last_disc.entry(group.clone()).or_default();
                let disc = *discs.entry(row.now.disk_number.unwrap_or(1)).or_insert_with(|| {
                    *last += 1;
                    *last
                });
                let group = group.clone();
                conn.execute("UPDATE tracks SET disk_number = ?2 WHERE id = ?1", params![id, disc])?;
                set_numbers(conn, id, row.now.track_number, Some(disc))?;
                let member = Member { group: group.clone(), original: row.now };
                write_json(conn, NS_MERGE_TRACK, id, &member)?;
                members.insert(id.clone(), member);
                manual_ids.insert(id.clone());
                joined = true;
                group
            }
        };
        let Some(group) = read_group(conn, &group_id)? else { continue };
        let old = album_key_of(conn, id)?;
        name_track(conn, id, &group)?;
        move_track_rows(conn, id, &old, &album_key_of(conn, id)?)?;
        LibraryDatabase::refresh_track_meta_credits_conn(conn, id)?;
    }
    if joined {
        save_manual_ids(conn, manual_ids)?;
    }
    Ok(())
}

/// The person edited a merged album: files added later get the new name too.
pub(crate) fn follow_edit(conn: &Connection, ids: &[String]) -> Result<()> {
    let mut seen = HashSet::new();
    for id in ids {
        let Some(member) = read_member(conn, id)?.filter(|m| seen.insert(m.group.clone())) else { continue };
        let (Some(mut group), Some(row)) = (read_group(conn, &member.group)?, read_row(conn, id, &HashSet::new())?) else { continue };
        group.title = row.now.album;
        group.artist = row.now.album_artist;
        group.year = row.now.year;
        group.cover = row.now.cover;
        write_json(conn, NS_MERGE, &member.group, &group)?;
    }
    Ok(())
}

fn merge(conn: &Connection, req: &MergeRequest, group_id: &str) -> Result<()> {
    let (title, artist) = (req.title.trim(), req.artist.trim());
    if title.is_empty() || artist.is_empty() {
        bail!("INVALID");
    }
    let mut manual_ids = LibraryDatabase::load_manual_edited_track_ids_conn(conn);
    let mut taken = HashSet::new();
    let mut discs: Vec<(u32, Vec<(String, Row)>)> = Vec::new();
    for disc in &req.discs {
        let mut tracks = Vec::new();
        for id in local_track_ids(conn, &disc.track_ids)? {
            if taken.insert(id.clone()) {
                if let Some(row) = read_row(conn, &id, &manual_ids)? {
                    tracks.push((id, row));
                }
            }
        }
        discs.push((disc.number, tracks));
    }
    if discs.iter().filter(|(_, t)| !t.is_empty()).count() < 2 {
        bail!("NOT_FOUND");
    }
    let cover_of = |tracks: &[(String, Row)]| tracks.iter().find_map(|(_, r)| r.now.cover.clone().filter(|c| !c.trim().is_empty()));
    let cover = discs.get(req.cover_disc).and_then(|(_, t)| cover_of(t)).or_else(|| discs.iter().find_map(|(_, t)| cover_of(t)));
    let mut group =
        Group { title: title.into(), artist: artist.into(), year: req.year.filter(|&y| y > 0), cover, ..Default::default() };

    let ids: Vec<String> = discs.iter().flat_map(|(_, t)| t.iter().map(|(id, _)| id.clone())).collect();
    let old_keys: Vec<String> = ids.iter().map(|id| album_key_of(conn, id)).collect::<Result<_>>()?;
    let mut old_groups = BTreeSet::new();
    let mut kept_albums = HashSet::new();
    for (id, key) in ids.iter().zip(&old_keys) {
        if let Some(m) = read_member(conn, id)? {
            old_groups.insert(m.group);
        } else if kept_albums.insert(key.as_str()) {
            group.rows.extend(read_album_rows(conn, key)?);
        }
    }
    // An album that was merged before joins with all its discs, and splits into them again
    for id in &old_groups {
        if let Some(old) = read_group(conn, id)? {
            group.rows.extend(old.rows);
            group.marks.extend(old.marks);
        }
    }
    group.marks.extend(req.marks.iter().cloned());

    let mut next = 1;
    for (number, tracks) in &mut discs {
        let own: BTreeSet<u32> = tracks.iter().map(|(_, r)| r.now.disk_number.unwrap_or(1)).collect();
        let first = next.max(*number);
        next = first + own.len() as u32;
        for (i, old_disc) in own.iter().enumerate() {
            let disc = first + i as u32;
            let mut on_disc: Vec<&(String, Row)> =
                tracks.iter().filter(|(_, r)| r.now.disk_number.unwrap_or(1) == *old_disc).collect();
            on_disc.sort_by(|(_, a), (_, b)| (a.now.track_number, &a.path).cmp(&(b.now.track_number, &b.path)));
            let mut seen = HashSet::new();
            let numbered = on_disc.iter().all(|(_, r)| r.now.track_number.is_some_and(|n| n > 0 && seen.insert(n)));
            for (i, (id, row)) in on_disc.into_iter().enumerate() {
                let track_number = if numbered { row.now.track_number } else { Some(i as u32 + 1) };
                let original = read_member(conn, id)?.map_or_else(|| row.now.clone(), |m| m.original);
                write_json(conn, NS_MERGE_TRACK, id, &Member { group: group_id.into(), original })?;
                name_track(conn, id, &group)?;
                conn.execute("UPDATE tracks SET track_number = ?2, disk_number = ?3 WHERE id = ?1", params![id, track_number, disc])?;
                set_numbers(conn, id, track_number, Some(disc))?;
            }
        }
    }
    // A match says which release one of the discs is, not what the whole set is
    let new_key = canonical_album_key(false, None, title, artist);
    let in_use = album_keys_in_use(conn)?;
    for key in old_keys.iter().map(String::as_str).collect::<HashSet<_>>() {
        if key == new_key || !in_use.contains(key) {
            conn.execute("DELETE FROM mb_album_matches WHERE album_key = ?1", params![key])?;
        }
    }
    follow_new_names(conn, &ids, &old_keys)?;
    for id in &ids {
        LibraryDatabase::refresh_track_meta_credits_conn(conn, id)?;
    }
    for id in old_groups {
        delete_kv(conn, NS_MERGE, &id)?;
        // Tracks that are not in the library at the moment
        for (track_id, mut m) in all_members(conn)?.into_iter().filter(|(_, m)| m.group == id) {
            m.group = group_id.into();
            write_json(conn, NS_MERGE_TRACK, &track_id, &m)?;
        }
    }
    write_json(conn, NS_MERGE, group_id, &group)?;
    manual_ids.extend(ids);
    save_manual_ids(conn, manual_ids)
}

fn split(conn: &Connection, group_id: &str) -> Result<Vec<Value>> {
    let Some(group) = read_group(conn, group_id)? else { bail!("NOT_FOUND") };
    let mut manual_ids = LibraryDatabase::load_manual_edited_track_ids_conn(conn);
    let mut tracks: Vec<(String, String)> = Vec::new();
    for (id, member) in all_members(conn)?.into_iter().filter(|(_, m)| m.group == group_id) {
        delete_kv(conn, NS_MERGE_TRACK, &id)?;
        let was = member.original;
        // No row: the file is not in the library at the moment
        let row = read_row(conn, &id, &manual_ids)?;
        if row.is_some() {
            tracks.push((id.clone(), album_key_of(conn, &id)?));
            conn.execute(
                "UPDATE tracks SET album = ?2, album_artist = ?3, year = ?4, cover_path = ?5, track_number = ?6, disk_number = ?7 WHERE id = ?1",
                params![id, was.album, was.album_artist, was.year, was.cover, was.track_number, was.disk_number],
            )?;
        }
        let edited = ManualTrack {
            track_number: was.manual_track_number,
            disk_number: was.manual_disk_number,
            manual: true,
            ..manual_track(conn, &id).unwrap_or_default()
        };
        let numbers_only = edited.title.is_none();
        if numbers_only && edited.track_number.is_none() && edited.disk_number.is_none() {
            delete_kv(conn, NS_TRACK, &id)?;
        } else {
            write_json(conn, NS_TRACK, &id, &edited)?;
        }
        // Files the person never edited follow their tags again
        let untouched = !was.manual
            && numbers_only
            && row.is_none_or(|r| r.now.artist == was.artist)
            && read_kv(conn, NS_MANUAL_GENRE, &id)?.is_none()
            && !conn
                .prepare_cached("SELECT 1 FROM metadata_kv_cache WHERE namespace = ?1 AND substr(entry_key, 1, length(?2) + 1) = ?2 || '|'")?
                .exists(params![NS_CREDITS, id])?;
        if untouched {
            manual_ids.remove(&id);
        }
    }

    let in_use = album_keys_in_use(conn)?;
    let own: HashSet<&str> = group.rows.iter().map(|r| r.album.as_str()).collect();
    for key in tracks.iter().map(|(_, key)| key.as_str()).collect::<HashSet<_>>() {
        if own.contains(key) || !in_use.contains(key) {
            delete_album_rows(conn, key)?;
        }
    }
    for (id, old) in &tracks {
        let new = album_key_of(conn, id)?;
        if *old != new {
            move_track_rows(conn, id, old, &new)?;
        }
        LibraryDatabase::refresh_track_meta_credits_conn(conn, id)?;
    }
    for row in &group.rows {
        restore_row(conn, row)?;
    }
    delete_kv(conn, NS_MERGE, group_id)?;
    save_manual_ids(conn, manual_ids)?;
    Ok(group.marks)
}

impl LibraryDatabase {
    /// Merges albums, all of the requests or none. Returns the id of each merged album.
    pub fn merge_albums(&self, requests: &[MergeRequest]) -> Result<Vec<String>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_micros();
        let mut ids = Vec::new();
        for (i, req) in requests.iter().enumerate() {
            let id = format!("{:x}-{i}", now);
            merge(&tx, req, &id)?;
            ids.push(id);
        }
        tx.commit()?;
        Ok(ids)
    }

    /// Takes a merged album apart. Returns the ratings and favourites the single albums had.
    pub fn split_album(&self, group_id: &str) -> Result<Vec<Value>> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let marks = split(&tx, group_id)?;
        tx.commit()?;
        Ok(marks)
    }

    /// Covers that only the merge records mention.
    pub fn merge_covers(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        Ok(all_members(&conn)?.into_values().filter_map(|m| m.original.cover).collect::<BTreeSet<_>>().into_iter().collect())
    }

    /// Takes over merges from a backup for tracks that came from it. `ids`: track id in the backup -> here.
    pub fn import_merges(&self, groups: &Value, members: &Value, ids: &HashMap<String, String>, cover: &dyn Fn(&str) -> String) -> Result<usize> {
        fn parse<T: serde::de::DeserializeOwned>(v: &Value) -> Option<T> {
            match v {
                Value::String(s) => serde_json::from_str(s).ok(),
                v => serde_json::from_value(v.clone()).ok(),
            }
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut count = 0;
        for (id, value) in members.as_object().into_iter().flatten() {
            let (Some(local_id), Some(mut member)) = (ids.get(id), parse::<Member>(value)) else { continue };
            if read_member(&tx, local_id)?.is_some() {
                continue;
            }
            if read_group(&tx, &member.group)?.is_none() {
                let Some(mut group) = groups.get(&member.group).and_then(parse::<Group>) else { continue };
                group.cover = group.cover.as_deref().map(cover);
                write_json(&tx, NS_MERGE, &member.group, &group)?;
            }
            member.original.cover = member.original.cover.as_deref().map(cover);
            write_json(&tx, NS_MERGE_TRACK, local_id, &member)?;
            count += 1;
        }
        tx.commit()?;
        Ok(count)
    }

    pub fn dismissed_merges(&self) -> Result<HashSet<String>> {
        Ok(self.kv_cache_get_all(NS_MERGE_DISMISSED)?.into_keys().collect())
    }
}

// ---------- Finding albums that were taken apart ----------

/// Title without its disc marking, and the number in it: "Hits (CD2)" -> ("Hits", 2).
pub fn disc_of(title: &str) -> (String, Option<u32>) {
    let original: Vec<char> = title.trim().chars().collect();
    // Full-width forms read the same as the plain ones
    let s: Vec<char> = original
        .iter()
        .map(|&c| match c {
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            '\u{3000}' => ' ',
            c => c,
        })
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let mut found: Option<(usize, usize, u32)> = None;
    let mut i = 0;
    while i < s.len() {
        match mark_at(&s, i) {
            Some((end, n)) => {
                found = Some((i, end, n));
                i = end;
            }
            None => i += 1,
        }
    }
    let Some((start, end, number)) = found else { return (original.iter().collect(), None) };
    let space = |c: char| c.is_whitespace() || matches!(c, '-' | '_' | ',' | ':' | ';' | '.' | '~' | '–' | '—' | '|' | '/');
    let (mut from, mut to) = (start, end);
    while from > 0 && space(s[from - 1]) {
        from -= 1;
    }
    while to < s.len() && space(s[to]) {
        to += 1;
    }
    // Brackets around nothing but the marking go with it
    let pair = |a: char, b: char| matches!((a, b), ('(', ')') | ('[', ']') | ('{', '}') | ('【', '】') | ('《', '》') | ('「', '」') | ('〈', '〉'));
    if from > 0 && to < s.len() && pair(s[from - 1], s[to]) {
        from -= 1;
        to += 1;
        while from > 0 && space(s[from - 1]) {
            from -= 1;
        }
        while to < s.len() && space(s[to]) {
            to += 1;
        }
    }
    let (before, after): (String, String) = (original[..from].iter().collect(), original[to..].iter().collect());
    let glued = before.is_empty() || after.is_empty() || matches!(before.chars().last(), Some('(' | '[' | '【')) || matches!(after.chars().next(), Some(')' | ']' | '】'));
    (if glued { format!("{before}{after}") } else { format!("{before} {after}") }, Some(number))
}

fn number_at(s: &[char], at: usize) -> Option<(usize, u32)> {
    let digits = s[at..].iter().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 {
        let n: u32 = s[at..at + digits].iter().collect::<String>().parse().ok()?;
        return (digits <= 2 && n > 0).then_some((at + digits, n));
    }
    let letters = s[at..].iter().take_while(|c| c.is_ascii_alphabetic()).count();
    let word: String = s[at..at + letters].iter().collect();
    let words = [
        ("i", 1), ("ii", 2), ("iii", 3), ("iv", 4), ("v", 5), ("vi", 6), ("vii", 7), ("viii", 8), ("ix", 9), ("x", 10),
        ("one", 1), ("two", 2), ("three", 3), ("four", 4), ("five", 5), ("a", 1), ("b", 2),
    ];
    if let Some((_, n)) = words.iter().find(|(w, _)| *w == word) {
        return Some((at + letters, *n));
    }
    cjk_number_at(s, at)
}

fn cjk_number_at(s: &[char], at: usize) -> Option<(usize, u32)> {
    let digit = |c: &char| "一二三四五六七八九".chars().position(|d| d == *c).map(|i| i as u32 + 1);
    let (mut end, mut n) = (at, 0);
    if let Some(d) = s.get(end).and_then(digit) {
        (end, n) = (end + 1, d);
    }
    if s.get(end) == Some(&'十') {
        (end, n) = (end + 1, n.max(1) * 10);
        if let Some(d) = s.get(end).and_then(digit) {
            (end, n) = (end + 1, n + d);
        }
    }
    (n > 0).then_some((end, n))
}

/// A disc marking that starts here: where it ends and its number.
fn mark_at(s: &[char], at: usize) -> Option<(usize, u32)> {
    let starts = |i: usize, word: &str| word.chars().enumerate().all(|(k, c)| s.get(i + k) == Some(&c));
    let skip = |mut i: usize| {
        while s.get(i).is_some_and(|c| c.is_whitespace() || matches!(c, '.' | '_' | '-' | '#')) {
            i += 1;
        }
        i
    };
    if at == 0 || !s[at - 1].is_ascii_alphabetic() {
        for word in ["disque", "disc", "disk", "sacd", "cd", "lp"] {
            if !starts(at, word) {
                continue;
            }
            let number_from = skip(at + word.len());
            let Some((mut end, n)) = number_at(s, number_from) else { continue };
            // "CD a la carte": a letter alone counts only right after the word or at the end
            if s[number_from].is_ascii_alphabetic() && s.get(end).is_some_and(|c| c.is_ascii_alphanumeric()) {
                continue;
            }
            if matches!(s[number_from], 'a' | 'b') && s[skip(end)..].iter().any(|c| c.is_alphanumeric()) {
                continue;
            }
            // "2 of 3", "2/3"
            let of = skip(end);
            for sep in ["of", "/"] {
                if starts(of, sep) {
                    if let Some((e, _)) = number_at(s, skip(of + sep.len())) {
                        end = e;
                    }
                }
            }
            return Some((end, n));
        }
    }
    let ordinal = s[at] == '第';
    let from = if ordinal { skip(at + 1) } else { at };
    if ordinal || at == 0 || !s[at - 1].is_ascii_digit() && !"第一二三四五六七八九十".contains(s[at - 1]) {
        if let Some((end, n)) = s.get(from).filter(|c| !c.is_ascii_alphabetic()).and_then(|_| number_at(s, from)) {
            let unit = skip(end);
            if s.get(unit).is_some_and(|c| *c == '碟' || ordinal && matches!(c, '張' | '张' | '片')) {
                return Some((unit + 1, n));
            }
        }
    }
    if s[at] == '碟' {
        return number_at(s, skip(at + 1));
    }
    if matches!(s[at], '上' | '下') {
        let end = at + 1 + usize::from(s.get(at + 1).is_some_and(|c| matches!(c, '集' | '碟' | '冊')));
        if s[end..].iter().all(|c| c.is_whitespace() || matches!(c, ')' | ']' | '】' | '》' | '」' | '〉')) {
            return Some((end, if s[at] == '上' { 1 } else { 2 }));
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeSuggestion {
    pub key: String,
    /// Numbered 1, 2, 3... without gaps. The others need a look before they are merged.
    pub complete: bool,
    pub title: String,
    pub discs: Vec<SuggestedDisc>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestedDisc {
    /// Position in the catalog.
    pub album: usize,
    pub number: u32,
}

struct Candidate {
    album: usize,
    title: String,
    /// Disc numbers known from the title, the folder or an earlier merge.
    numbers: Vec<u32>,
    marked: bool,
    merged: bool,
    parent: String,
    artist: String,
}

fn letters(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn folder_of(path: &str) -> (String, String) {
    let path = path.replace('\\', "/");
    let mut parts = path.trim().rsplitn(3, '/');
    parts.next();
    let leaf = parts.next().unwrap_or_default().to_string();
    (parts.next().unwrap_or_default().to_lowercase(), leaf)
}

/// Numbers from 1 on, each once.
fn is_complete(group: &[&Candidate]) -> bool {
    let mut numbers: Vec<u32> = group.iter().flat_map(|c| c.numbers.iter().copied()).collect();
    numbers.sort_unstable();
    group.iter().all(|c| !c.numbers.is_empty()) && numbers.iter().enumerate().all(|(i, n)| *n == i as u32 + 1)
}

pub fn suggest_merges(catalog: &LibraryCatalog, dismissed: &HashSet<String>) -> Vec<MergeSuggestion> {
    let albums = &catalog.payload.albums;
    let tracks_of = |i: usize| albums[i].track_indices.iter().filter_map(|&t| catalog.track_records.get(t as usize));
    let mut by_title: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
    for (i, a) in albums.iter().enumerate().filter(|(_, a)| !a.is_tidal) {
        let (title, number) = disc_of(&a.title);
        let base = letters(&title);
        let Some(first) = tracks_of(i).next().filter(|_| !base.is_empty() && base != "unknownalbum" && base != "unknown") else { continue };
        let (parent, folder) = folder_of(&first.path);
        let merged = first.merge_id.is_some();
        let own: BTreeSet<u32> = tracks_of(i).map(|t| t.disk_number.unwrap_or(1)).collect();
        let numbers = if merged {
            own.into_iter().collect()
        } else {
            number.or_else(|| disc_of(&folder).1).map(|n| (n..n + own.len() as u32).collect()).unwrap_or_default()
        };
        by_title.entry(base).or_default().push(Candidate {
            album: i,
            title,
            numbers,
            marked: number.is_some(),
            merged,
            parent,
            artist: letters(&a.artist),
        });
    }

    // The same songs again are another edition, not another disc
    let same_songs = |a: usize, b: usize| {
        let songs = |i| tracks_of(i).map(|t| (letters(&t.title), t.duration)).collect::<Vec<_>>();
        let (a, b) = (songs(a), songs(b));
        let shared = a.iter().filter(|(t, d)| b.iter().any(|(u, e)| t == u && (d - e).abs() < 4.0)).count();
        shared * 2 >= a.len().min(b.len()).max(1)
    };

    let mut out = Vec::new();
    for candidates in by_title.values().filter(|c| c.len() > 1) {
        // Belonging together: next to each other in one folder, or by the same artist
        let mut parts: Vec<Vec<&Candidate>> = Vec::new();
        let any_marked = candidates.iter().any(|c| c.marked);
        for c in candidates {
            let together = |o: &&Candidate| {
                let (place, artist) = (c.parent == o.parent, c.artist == o.artist);
                if any_marked { place || artist } else { place && artist }
            };
            let (hit, rest): (Vec<_>, Vec<_>) = parts.into_iter().partition(|p| p.iter().any(together));
            parts = rest;
            parts.push(std::iter::once(c).chain(hit.into_iter().flatten()).collect());
        }
        for part in parts {
            // The library may hold a set twice, each in its own folder
            let mut by_folder: BTreeMap<&str, Vec<&Candidate>> = BTreeMap::new();
            for c in &part {
                by_folder.entry(&c.parent).or_default().push(c);
            }
            let whole: Vec<_> = by_folder.into_values().filter(|g| g.len() > 1 && is_complete(g)).collect();
            let groups = if !is_complete(&part) && !whole.is_empty() { whole } else { vec![part] };
            for mut group in groups {
                if group.len() < 2 || any_marked && !group.iter().any(|c| c.marked) && !group.iter().any(|c| c.merged) {
                    continue;
                }
                let complete = is_complete(&group);
                group.sort_by(|a, b| {
                    let first = |c: &Candidate| c.numbers.first().copied().unwrap_or(if any_marked { 0 } else { u32::MAX });
                    (first(a), &albums[a.album].title, &a.parent).cmp(&(first(b), &albums[b.album].title, &b.parent))
                });
                if group.iter().enumerate().any(|(i, a)| group[..i].iter().any(|b| same_songs(a.album, b.album))) {
                    continue;
                }
                let mut ids: Vec<&str> = group.iter().map(|c| albums[c.album].id.as_str()).collect();
                ids.sort_unstable();
                let key = ids.join("\n");
                if dismissed.contains(&key) {
                    continue;
                }
                let mut next = 1;
                let discs = group
                    .iter()
                    .map(|c| {
                        let number = c.numbers.first().copied().unwrap_or(0).max(next);
                        next = number + c.numbers.len().max(1) as u32;
                        SuggestedDisc { album: c.album, number }
                    })
                    .collect();
                out.push(MergeSuggestion { key, complete, title: group[0].title.clone(), discs });
            }
        }
    }
    out.sort_by_key(|s| (!s.complete, s.title.to_lowercase()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::album_edit::AlbumMetadataUpdate;
    use crate::credits::{normalize_person_name, CreditRecord};
    use crate::identity::ReleaseFacts;
    use serde_json::json;

    fn track(disc: u32, n: u32) -> TrackRecord {
        TrackRecord::from_json_value(&json!({
            "id": format!("d{disc}t{n}"), "filePath": format!("C:/m/Hits CD{disc} Box/{n}.flac"), "title": format!("Song {disc}-{n}"),
            "artist": "Singer", "albumArtist": "Singer", "album": format!("Hits (CD{disc})"), "trackNumber": n,
            "year": 2000 + disc, "genre": "Pop", "duration": 200.0, "cover": format!("C:/covers/{disc}.jpg") }))
    }

    const KEY: [&str; 2] = ["local:hits (cd1)||singer", "local:hits (cd2)||singer"];

    fn library() -> LibraryDatabase {
        let db = LibraryDatabase::in_memory().unwrap();
        db.bulk_upsert_tracks(&[track(1, 1), track(1, 2), track(2, 1), track(2, 2)]).unwrap();
        let credit = |track_id: &str, key: &str, name: &str, source: &str| CreditRecord {
            track_id: track_id.into(),
            album_key: key.into(),
            person_name: name.into(),
            person_norm: normalize_person_name(name),
            role: "composer".into(),
            role_raw: String::new(),
            source: source.into(),
            updated_at: 1,
        };
        db.upsert_credits(
            &[credit("d1t1", KEY[0], "Writer", "local_tag"), credit("", KEY[0], "Disc One Writer", "manual"), credit("", KEY[1], "Disc Two Writer", "wikipedia")],
            &[],
        )
        .unwrap();
        db.kv_cache_set(NS_LABEL, KEY[0], r#"{"label":"One","manual":true}"#, 1).unwrap();
        db.kv_cache_set(NS_LABEL, KEY[1], r#"{"label":"Two","manual":true}"#, 1).unwrap();
        db.save_album_match(KEY[1], &ReleaseFacts { release_id: "r2".into(), ..Default::default() }, &[], true, 1).unwrap();
        db
    }

    fn request() -> MergeRequest {
        serde_json::from_value(json!({ "title": "Hits", "artist": "Singer", "year": 2001, "coverDisc": 0, "marks": [{ "stars": 4 }],
            "discs": [{ "trackIds": ["d1t1", "d1t2"], "number": 1 }, { "trackIds": ["d2t1", "d2t2"], "number": 2 }] }))
        .unwrap()
    }

    fn albums(db: &LibraryDatabase) -> Vec<(String, usize)> {
        let mut tracks = db.get_all_tracks().unwrap();
        let mut out: Vec<_> =
            LibraryCatalog::build_from_tracks(&mut tracks).payload.albums.iter().map(|a| (a.title.clone(), a.track_indices.len())).collect();
        out.sort();
        out
    }

    /// Everything about the library that a merge and a split together must leave alone.
    fn snapshot(db: &LibraryDatabase) -> String {
        let mut tracks = db.get_all_tracks().unwrap();
        tracks.sort_by(|a, b| a.id.cmp(&b.id));
        let mut credits: Vec<_> = db
            .get_all_credits()
            .unwrap()
            .into_iter()
            .map(|c| (c.track_id, c.album_key, c.person_name, c.role, c.source))
            .collect();
        credits.sort();
        let kv: Vec<_> = [NS_TRACK, NS_LABEL, NS_DETAILS, NS_CREDITS, NS_MERGE, NS_MERGE_TRACK]
            .iter()
            .map(|ns| db.kv_cache_get_all(ns).unwrap().into_iter().collect::<BTreeMap<_, _>>())
            .collect();
        let matches: Vec<_> = KEY.iter().map(|k| db.album_match(k).unwrap().map(|m| m.release_id)).collect();
        format!("{}\n{credits:?}\n{kv:?}\n{matches:?}\n{:?}", serde_json::to_string(&tracks).unwrap(), db.get_manual_edited_track_ids().unwrap())
    }

    #[test]
    fn test_split_restores_everything() {
        let db = library();
        let before = snapshot(&db);
        let id = db.merge_albums(&[request()]).unwrap().remove(0);
        assert_eq!(albums(&db), [("Hits".to_string(), 4)]);
        let tracks = db.get_all_tracks().unwrap();
        let t = tracks.iter().find(|t| t.id == "d2t1").unwrap();
        assert_eq!((t.disk_number, t.track_number, t.year), (Some(2), Some(1), Some(2001)));
        assert_eq!((t.album_artist.as_str(), t.cover_path.as_deref(), t.merge_id.as_ref()), ("Singer", Some("C:/covers/1.jpg"), Some(&id)));
        let people: BTreeSet<String> = db.get_credits_for_album("local:hits||singer", &[]).unwrap().into_iter().map(|c| c.person_name).collect();
        assert!(["Writer", "Disc One Writer", "Disc Two Writer"].iter().all(|p| people.contains(*p)), "{people:?}");
        assert!(db.album_match("local:hits||singer").unwrap().is_none(), "one disc's release is not that of the set");

        assert_eq!(db.split_album(&id).unwrap(), [json!({ "stars": 4 })]);
        assert_eq!(snapshot(&db), before);
        assert_eq!(albums(&db), [("Hits (CD1)".to_string(), 2), ("Hits (CD2)".to_string(), 2)]);
        assert!(db.split_album(&id).is_err());
    }

    #[test]
    fn test_rescan_saving_and_new_files() {
        let db = library();
        let before = snapshot(&db);
        let id = db.merge_albums(&[request()]).unwrap().remove(0);
        // The files still say what they always said; the window saves what it shows
        db.bulk_upsert_tracks(&[track(1, 1), track(2, 1)]).unwrap();
        db.sync_library_tracks(&db.get_all_tracks().unwrap()).unwrap();
        assert_eq!(albums(&db), [("Hits".to_string(), 4)]);

        // A song added to the second disc's folder belongs to the merged album, one elsewhere does not
        let mut other = track(2, 9);
        (other.id, other.path) = ("x".into(), "D:/other/9.flac".into());
        db.bulk_upsert_tracks(&[track(2, 3), other]).unwrap();
        assert_eq!(albums(&db), [("Hits".to_string(), 5), ("Hits (CD2)".to_string(), 1)]);
        let new = db.get_all_tracks().unwrap().into_iter().find(|t| t.id == "d2t3").unwrap();
        assert_eq!((new.disk_number, new.track_number, new.year), (Some(2), Some(3), Some(2001)));

        // Taken out of the library and read again
        db.remove_folder("C:/m/Hits CD2 Box").unwrap();
        assert_eq!(albums(&db)[0], ("Hits".to_string(), 2));
        db.bulk_upsert_tracks(&[track(2, 1), track(2, 2)]).unwrap();
        assert_eq!(albums(&db), [("Hits".to_string(), 4), ("Hits (CD2)".to_string(), 1)]);
        assert!(db.get_all_tracks().unwrap().iter().filter(|t| t.id.starts_with('d')).all(|t| t.album == "Hits"));

        db.split_album(&id).unwrap();
        db.remove_folder("D:/other").unwrap();
        let after = db.get_all_tracks().unwrap();
        assert_eq!(after.iter().find(|t| t.id == "d2t1").unwrap().album, "Hits (CD2)");
        assert!(db.get_manual_edited_track_ids().unwrap().is_empty());
        assert_eq!(before.lines().next(), snapshot(&db).lines().next());
    }

    #[test]
    fn test_edits_made_while_merged_stay() {
        let db = library();
        let id = db.merge_albums(&[request()]).unwrap().remove(0);
        db.update_album_metadata(
            &serde_json::from_value::<AlbumMetadataUpdate>(json!({ "trackIds": ["d1t1", "d1t2", "d2t1", "d2t2"], "album": "Best Hits",
                "tracks": [{ "id": "d1t1", "title": "Right Title" }] }))
            .unwrap(),
        )
        .unwrap();
        db.bulk_upsert_tracks(&[track(1, 1), track(1, 3)]).unwrap();
        assert_eq!(albums(&db), [("Best Hits".to_string(), 5)]);
        db.split_album(&id).unwrap();
        let t = db.get_all_tracks().unwrap().into_iter().find(|t| t.id == "d1t1").unwrap();
        assert_eq!((t.title.as_str(), t.album.as_str(), t.disk_number), ("Right Title", "Hits (CD1)", None));
        assert_eq!(db.get_manual_edited_track_ids().unwrap(), ["d1t1"]);
        assert!(db.kv_cache_get(NS_LABEL, KEY[1]).unwrap().unwrap().contains("Two"));
    }

    #[test]
    fn test_merging_a_merged_album() {
        let db = library();
        db.bulk_upsert_tracks(&[track(3, 1)]).unwrap();
        let before = snapshot(&db);
        db.merge_albums(&[request()]).unwrap();
        let mut more = request();
        more.marks = vec![json!({ "stars": 5 })];
        more.discs = vec![
            MergeDisc { track_ids: ["d1t1", "d1t2", "d2t1", "d2t2"].map(String::from).to_vec(), number: 1 },
            MergeDisc { track_ids: vec!["d3t1".into()], number: 2 },
        ];
        let id = db.merge_albums(&[more]).unwrap().remove(0);
        let t = db.get_all_tracks().unwrap().into_iter().find(|t| t.id == "d3t1").unwrap();
        assert_eq!(t.disk_number, Some(3), "the merged album already takes two numbers");
        assert_eq!(db.kv_cache_get_all(NS_MERGE).unwrap().len(), 1);
        assert_eq!(db.split_album(&id).unwrap(), [json!({ "stars": 4 }), json!({ "stars": 5 })]);
        assert_eq!(snapshot(&db), before);
    }

    #[test]
    fn test_nothing_half_done() {
        let db = library();
        let before = snapshot(&db);
        let alone = MergeRequest { discs: request().discs[..1].to_vec(), ..request() };
        assert!(db.merge_albums(&[request(), alone]).is_err());
        assert_eq!(snapshot(&db), before);
    }

    #[test]
    fn test_backup_moves_merges_to_another_library() {
        let db = library();
        db.merge_albums(&[request()]).unwrap();
        let kv = |ns: &str| json!(db.kv_cache_get_all(ns).unwrap());
        let mut tracks = db.get_all_tracks().unwrap();
        tracks.iter_mut().for_each(|t| t.id = format!("new-{}", t.id));

        let other = LibraryDatabase::in_memory().unwrap();
        other.bulk_upsert_tracks(&tracks).unwrap();
        let ids = tracks.iter().map(|t| (t.id[4..].to_string(), t.id.clone())).collect();
        let cover = |c: &str| c.replace("C:/", "E:/");
        assert_eq!(other.import_merges(&kv(NS_MERGE), &kv(NS_MERGE_TRACK), &ids, &cover).unwrap(), 4);
        assert_eq!(albums(&other), [("Hits".to_string(), 4)]);
        let id = other.kv_cache_get_all(NS_MERGE).unwrap().into_keys().next().unwrap();
        other.split_album(&id).unwrap();
        assert_eq!(albums(&other), [("Hits (CD1)".to_string(), 2), ("Hits (CD2)".to_string(), 2)]);
        assert!(other.get_all_tracks().unwrap().iter().all(|t| t.cover_path.as_deref().unwrap().starts_with("E:/")));

        // Column names come from the file and never reach the database
        let bad = StoredRow { table: "mb_album_matches".into(), album: String::new(), row: serde_json::Map::from_iter([("x) SELECT 1; --".into(), json!(1))]) };
        restore_row(&other.conn.lock().unwrap(), &bad).unwrap();
    }

    #[test]
    fn test_disc_markings() {
        for (title, base, number) in [
            ("Hits (CD1)", "Hits", Some(1)),
            ("Hits [Disc 2]", "Hits", Some(2)),
            ("Hits - CD 03", "Hits", Some(3)),
            ("Hits Disc II", "Hits", Some(2)),
            ("Hits (Disc 1 of 2)", "Hits", Some(1)),
            ("Hits CD2 (Remastered)", "Hits (Remastered)", Some(2)),
            ("Hits (Live, CD1)", "Hits (Live)", Some(1)),
            ("精選（ＣＤ２）", "精選", Some(2)),
            ("精選 第二張", "精選", Some(2)),
            ("精選 第十二碟", "精選", Some(12)),
            ("精選(上)", "精選", Some(1)),
            ("精選 下集", "精選", Some(2)),
            ("SACD Sampler", "SACD Sampler", None),
            ("Hits Vol. 2", "Hits Vol. 2", None),
            ("第3張專輯精選三首", "專輯精選三首", Some(3)),
            ("Discovery 1", "Discovery 1", None),
            ("1989", "1989", None),
            ("天下第一", "天下第一", None),
            ("ABCD 1", "ABCD 1", None),
        ] {
            assert_eq!(disc_of(title), (base.to_string(), number), "{title}");
        }
    }

    #[test]
    fn test_suggestions() {
        let album = |title: &str, folder: &str, artist: &str, songs: &str| -> Vec<TrackRecord> {
            (1..4)
                .map(|n| {
                    TrackRecord::from_json_value(&json!({ "id": format!("{folder}{n}"), "filePath": format!("C:/m/{folder}/{n}.flac"),
                        "title": format!("{songs} {n}"), "artist": artist, "albumArtist": artist, "album": title, "trackNumber": n, "duration": 100.0 * n as f64 }))
                })
                .collect()
        };
        let mut tracks = [
            album("Set (CD2)", "a/two", "A", "s2"),
            album("Set (CD1)", "a/one", "A", "s1"),
            // The same set a second time
            album("Set (CD1)", "b/one", "A", "s1"),
            album("Set (CD2)", "b/two", "A", "s2"),
            // A disc is missing
            album("Gap CD1", "g1", "G", "g1"),
            album("Gap CD3", "g3", "G", "g3"),
            // The same recording in two editions
            album("Same CD1", "s1", "S", "same"),
            album("Same CD2", "s2", "S", "same"),
            // Two unrelated albums that share a name
            album("Greatest Hits", "x/x", "X", "x"),
            album("Greatest Hits", "y/y", "Y", "y"),
            album("Lone CD1", "l", "L", "l"),
        ]
        .concat();
        let catalog = LibraryCatalog::build_from_tracks(&mut tracks);
        let found = suggest_merges(&catalog, &HashSet::new());
        let shown: Vec<_> = found
            .iter()
            .map(|s| (s.title.as_str(), s.complete, s.discs.iter().map(|d| (catalog.payload.albums[d.album].title.as_str(), d.number)).collect::<Vec<_>>()))
            .collect();
        let set = ("Set", true, vec![("Set (CD1)", 1), ("Set (CD2)", 2)]);
        assert_eq!(shown, [set.clone(), set, ("Gap", false, vec![("Gap CD1", 1), ("Gap CD3", 3)])]);
        let dismissed = HashSet::from([found[2].key.clone()]);
        assert_eq!(suggest_merges(&catalog, &dismissed).len(), 2);
    }
}
