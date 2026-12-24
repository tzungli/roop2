//! Files that were moved, renamed or deleted since the last scan.
//!
//! A song is known by its id, so a moved file keeps the id (and everything stored under it) and
//! only gets a new path. A deleted file stays in the library with a mark until the user clears it.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf};

use anyhow::Result;
use rusqlite::params;
use serde::Serialize;

use crate::credits::now_unix_secs;
use crate::db::LibraryDatabase;
use crate::scanner::{md5_hash, ScanDirectoryOutcome};

/// `metadata_kv_cache` rows: track id -> marked as missing. No table or column of its own, so
/// versions that do not know the mark keep working on the same database.
const NS_MISSING: &str = "missing_file";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MovedTrack {
    pub id: String,
    pub from: String,
    pub to: String,
}

struct StoredFile {
    id: String,
    path: String,
    title: String,
    album: String,
    duration: f64,
    size: Option<i64>,
    mtime_ms: Option<i64>,
    cover: String,
}

/// The same file however its path is written.
fn fold_path(path: &str) -> String {
    if cfg!(windows) {
        path.replace('/', "\\").trim_end_matches('\\').to_lowercase()
    } else {
        path.trim_end_matches('/').to_string()
    }
}

fn is_not_found(e: &io::Error) -> bool {
    if cfg!(windows) {
        // Only "no such file" and "no such folder": a network that does not answer is also NotFound to Rust
        matches!(e.raw_os_error(), Some(2) | Some(3))
    } else {
        e.kind() == io::ErrorKind::NotFound
    }
}

/// The drive, network share or mount point a path is on.
fn volume_of(path: &Path) -> PathBuf {
    let mut parts = path.components();
    let mut root: PathBuf = parts.by_ref().take_while(|c| !matches!(c, Component::RootDir)).collect();
    root.push(std::path::MAIN_SEPARATOR_STR);
    let rest: Vec<_> = path.components().filter(|c| matches!(c, Component::Normal(_))).collect();
    let mounted_below = if cfg!(windows) {
        0
    } else {
        match rest.first().and_then(|c| c.as_os_str().to_str()) {
            Some("Volumes" | "mnt") => 2,
            Some("media") => 3,
            Some("run") => 4,
            _ => 0,
        }
    };
    root.extend(rest.into_iter().take(mounted_below));
    root
}

fn has_entries(dir: &Path) -> bool {
    std::fs::read_dir(dir).map(|mut d| d.next().is_some()).unwrap_or(false)
}

/// The paths where there certainly is no file any more. A path on a drive or share that cannot be
/// read right now is not one of them.
fn gone_files<'a>(paths: impl Iterator<Item = &'a str>) -> HashSet<&'a str> {
    let mut gone: HashSet<&str> = paths
        .filter(|p| matches!(std::fs::symlink_metadata(p), Err(e) if is_not_found(&e)))
        .collect();
    // Asked afterwards, so a drive that was unplugged meanwhile counts as well
    let mut online: HashMap<PathBuf, bool> = HashMap::new();
    gone.retain(|p| {
        let volume = volume_of(Path::new(p));
        *online.entry(volume).or_insert_with_key(|v| has_entries(v))
    });
    gone
}

impl LibraryDatabase {
    fn stored_files(&self) -> Result<Vec<StoredFile>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, path, COALESCE(title, ''), COALESCE(album, ''), COALESCE(duration, 0), file_size, file_mtime_ms, COALESCE(cover_path, '')
             FROM tracks WHERE COALESCE(is_tidal, 0) = 0 AND path IS NOT NULL AND path != ''",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(StoredFile {
                id: r.get(0)?,
                path: r.get(1)?,
                title: r.get(2)?,
                album: r.get(3)?,
                duration: r.get(4)?,
                size: r.get(5)?,
                mtime_ms: r.get(6)?,
                cover: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Finds the files of a scan that the library knows under another path and moves their songs
    /// there. The rest of the outcome is ready to be stored: every song has the id it has in the
    /// library, and no new song takes the id of another one.
    pub fn adopt_moved_files(&self, outcome: &mut ScanDirectoryOutcome) -> Result<Vec<MovedTrack>> {
        if outcome.canceled || outcome.tracks.is_empty() {
            return Ok(Vec::new());
        }
        let stored = self.stored_files()?;
        let by_path: HashMap<&str, usize> = stored.iter().enumerate().map(|(i, s)| (s.path.as_str(), i)).collect();
        let found: HashSet<&str> = outcome.found.iter().map(String::as_str).collect();
        let stamps: HashMap<&str, (i64, i64)> =
            outcome.stamps.iter().map(|s| (s.track_id.as_str(), (s.file_size, s.file_mtime_ms))).collect();
        let new_files: Vec<usize> =
            (0..outcome.tracks.len()).filter(|&i| !by_path.contains_key(outcome.tracks[i].path.as_str())).collect();

        // (scanned track, stored file)
        let mut pairs: Vec<(usize, usize)> = Vec::new();

        // Only written differently, such as another case on Windows
        let mut same_file: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, s) in stored.iter().enumerate().filter(|(_, s)| !found.contains(s.path.as_str())) {
            same_file.entry(fold_path(&s.path)).or_default().push(i);
        }
        for &n in &new_files {
            if let Some([old]) = same_file.get(&fold_path(&outcome.tracks[n].path)).map(Vec::as_slice) {
                pairs.push((n, *old));
            }
        }
        let paired: HashSet<usize> = pairs.iter().map(|p| p.0).collect();
        let taken: HashSet<usize> = pairs.iter().map(|p| p.1).collect();

        // Moved: the old file is gone and exactly one new file is the same song
        let size_of = |n: usize| stamps.get(outcome.tracks[n].id.as_str()).copied();
        let sizes: HashSet<i64> =
            new_files.iter().filter(|n| !paired.contains(n)).filter_map(|&n| size_of(n)).map(|s| s.0).collect();
        let candidates: Vec<usize> = (0..stored.len())
            .filter(|i| !taken.contains(i) && stored[*i].size.is_some_and(|s| sizes.contains(&s)))
            .filter(|&i| !found.contains(stored[i].path.as_str()))
            .collect();
        let gone = gone_files(candidates.iter().map(|&i| stored[i].path.as_str()));
        let mut old_by_size: HashMap<i64, Vec<usize>> = HashMap::new();
        for i in candidates.into_iter().filter(|&i| gone.contains(stored[i].path.as_str())) {
            old_by_size.entry(stored[i].size.unwrap_or_default()).or_default().push(i);
        }
        let mut matches: Vec<(usize, usize)> = Vec::new();
        for &n in new_files.iter().filter(|n| !paired.contains(n)) {
            let Some((size, mtime_ms)) = size_of(n) else { continue };
            let t = &outcome.tracks[n];
            for &old in old_by_size.get(&size).into_iter().flatten() {
                let s = &stored[old];
                // The names in the library may have been edited; moving a file keeps its time
                let same_song = (s.title == t.title && s.album == t.album) || s.mtime_ms == Some(mtime_ms);
                if same_song && (s.duration - t.duration).abs() < 0.05 {
                    matches.push((n, old));
                }
            }
        }
        let mut new_count: HashMap<usize, usize> = HashMap::new();
        let mut old_count: HashMap<usize, usize> = HashMap::new();
        for (n, old) in &matches {
            *new_count.entry(*n).or_default() += 1;
            *old_count.entry(*old).or_default() += 1;
        }
        pairs.extend(matches.into_iter().filter(|(n, old)| new_count[n] == 1 && old_count[old] == 1));

        // scanned id -> id in the library
        let mut ids: HashMap<String, String> = HashMap::new();
        for t in &outcome.tracks {
            if let Some(&i) = by_path.get(t.path.as_str()).filter(|i| stored[**i].id != t.id) {
                ids.insert(t.id.clone(), stored[i].id.clone());
            }
        }
        let mut moved = Vec::with_capacity(pairs.len());
        let mut covers: Vec<Option<String>> = Vec::with_capacity(pairs.len());
        let mut unchanged: HashSet<String> = HashSet::new();
        for &(n, old) in &pairs {
            let (t, s) = (&outcome.tracks[n], &stored[old]);
            if size_of(n).is_some_and(|(size, mtime)| s.size == Some(size) && s.mtime_ms == Some(mtime)) {
                // Nothing to read again, so what was found online for the song stays too
                unchanged.insert(t.id.clone());
            }
            let keep_cover = s.cover.contains("custom_") || s.cover.starts_with("http") || t.cover_path.is_none();
            covers.push(if keep_cover { None } else { t.cover_path.clone() });
            ids.insert(t.id.clone(), s.id.clone());
            moved.push(MovedTrack { id: s.id.clone(), from: s.path.clone(), to: t.path.clone() });
        }
        // A new file where a moved one used to be would get the id that went with the moved song
        let used: HashSet<&str> = stored.iter().map(|s| s.id.as_str()).collect();
        for &n in &new_files {
            let t = &outcome.tracks[n];
            if ids.contains_key(&t.id) || !used.contains(t.id.as_str()) {
                continue;
            }
            let free = (2..)
                .map(|k| format!("{:x}", md5_hash(format!("{}#{k}", t.path).as_bytes())))
                .find(|id| !used.contains(id.as_str()))
                .unwrap_or_default();
            ids.insert(t.id.clone(), free);
        }

        if !moved.is_empty() {
            let mut conn = self.conn.lock().unwrap();
            let tx = conn.transaction()?;
            for (m, cover) in moved.iter().zip(&covers) {
                tx.prepare_cached("UPDATE tracks SET path = ?2, cover_path = COALESCE(?3, cover_path) WHERE id = ?1")?
                    .execute(params![m.id, m.to, cover])?;
            }
            tx.commit()?;
        }

        outcome.tracks.retain(|t| !unchanged.contains(&t.id));
        outcome.credits.retain(|c| !unchanged.contains(&c.track_id));
        outcome.stamps.retain(|s| !unchanged.contains(&s.track_id));
        outcome.genres.retain(|g| !unchanged.contains(&g.0));
        let rename = |id: &mut String| {
            if let Some(known) = ids.get(id.as_str()) {
                *id = known.clone();
            }
        };
        outcome.tracks.iter_mut().for_each(|t| rename(&mut t.id));
        outcome.credits.iter_mut().for_each(|c| rename(&mut c.track_id));
        outcome.stamps.iter_mut().for_each(|s| rename(&mut s.track_id));
        outcome.genres.iter_mut().for_each(|g| rename(&mut g.0));
        Ok(moved)
    }

    /// After a scan of `folder` that listed the files `found`: marks its songs whose file is gone
    /// and takes the mark off the ones that are there. A folder without any song is taken as not
    /// connected, and nothing in it is marked.
    pub fn mark_missing_files(&self, folder: &Path, found: &[String]) -> Result<()> {
        if found.is_empty() {
            return Ok(());
        }
        let stored = self.stored_files()?;
        let here: HashSet<&str> = found.iter().map(String::as_str).collect();
        let mut prefix = fold_path(&folder.to_string_lossy());
        prefix.push(std::path::MAIN_SEPARATOR);
        let gone = gone_files(
            stored
                .iter()
                .map(|s| s.path.as_str())
                .filter(|p| !here.contains(p) && fold_path(p).starts_with(&prefix)),
        );
        let still_connected = has_entries(folder);

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let now = now_unix_secs() as i64;
        for s in &stored {
            if here.contains(s.path.as_str()) {
                tx.prepare_cached("DELETE FROM metadata_kv_cache WHERE namespace = ?1 AND entry_key = ?2")?
                    .execute(params![NS_MISSING, s.id])?;
            } else if still_connected && gone.contains(s.path.as_str()) {
                tx.prepare_cached(
                    "INSERT OR IGNORE INTO metadata_kv_cache (namespace, entry_key, value_json, updated_at) VALUES (?1, ?2, 'true', ?3)",
                )?
                .execute(params![NS_MISSING, s.id, now])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Songs in the library whose file was not found.
    pub fn missing_track_ids(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT t.id FROM metadata_kv_cache k JOIN tracks t ON t.id = k.entry_key WHERE k.namespace = ?1",
        )?;
        let rows = stmt.query_map(params![NS_MISSING], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Takes the marked songs out of the library. Looks for every file once more: a song whose file
    /// is back loses its mark, and one on a drive that is not connected stays as it is.
    pub fn remove_missing_tracks(&self) -> Result<usize> {
        let marked: HashSet<String> = self.missing_track_ids()?.into_iter().collect();
        let mut stored = self.stored_files()?;
        stored.retain(|s| marked.contains(&s.id));
        let gone = gone_files(stored.iter().map(|s| s.path.as_str()));
        let back: HashSet<&str> =
            stored.iter().filter(|s| Path::new(&s.path).exists()).map(|s| s.id.as_str()).collect();

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let mut removed = 0;
        for s in &stored {
            let is_gone = gone.contains(s.path.as_str());
            if is_gone {
                removed += tx.execute("DELETE FROM tracks WHERE id = ?1 AND path = ?2", params![s.id, s.path])?;
                tx.execute(
                    "DELETE FROM track_credits WHERE track_id = ?1 AND source IN ('track_meta', 'local_tag')",
                    params![s.id],
                )?;
            }
            if is_gone || back.contains(s.id.as_str()) {
                tx.execute(
                    "DELETE FROM metadata_kv_cache WHERE namespace = ?1 AND entry_key = ?2",
                    params![NS_MISSING, s.id],
                )?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::scan_directory_incremental;
    use std::fs;
    use std::sync::atomic::AtomicBool;

    struct Library {
        base: PathBuf,
        db: LibraryDatabase,
    }

    impl Library {
        fn new(name: &str) -> Self {
            let base = std::env::temp_dir().join(format!("roo_missing_{name}_{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            fs::create_dir_all(base.join("music")).unwrap();
            Self { base, db: LibraryDatabase::in_memory().unwrap() }
        }

        fn path(&self, rel: &str) -> PathBuf {
            rel.split('/').fold(self.base.clone(), |p, part| p.join(part))
        }

        /// A wav whose length sets it apart from the others.
        fn write(&self, rel: &str, samples: u32) {
            let path = self.path(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let data = samples * 2;
            let mut b = Vec::new();
            b.extend_from_slice(b"RIFF");
            b.extend_from_slice(&(36 + data).to_le_bytes());
            b.extend_from_slice(b"WAVEfmt ");
            b.extend_from_slice(&16u32.to_le_bytes());
            b.extend_from_slice(&1u16.to_le_bytes());
            b.extend_from_slice(&1u16.to_le_bytes());
            b.extend_from_slice(&44100u32.to_le_bytes());
            b.extend_from_slice(&88200u32.to_le_bytes());
            b.extend_from_slice(&2u16.to_le_bytes());
            b.extend_from_slice(&16u16.to_le_bytes());
            b.extend_from_slice(b"data");
            b.extend_from_slice(&data.to_le_bytes());
            b.resize(b.len() + data as usize, 0);
            fs::write(path, b).unwrap();
        }

        fn rename(&self, from: &str, to: &str) {
            let to = self.path(to);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::rename(self.path(from), to).unwrap();
        }

        fn scan(&self, rel: &str) -> Vec<MovedTrack> {
            let folder = self.path(rel);
            let known = self.db.get_scanned_file_states().unwrap();
            let mut outcome =
                scan_directory_incremental(&folder, &self.path("covers"), &known, &AtomicBool::new(false), |_| {}).unwrap();
            let moved = self.db.adopt_moved_files(&mut outcome).unwrap();
            self.db.bulk_upsert_tracks(&outcome.tracks).unwrap();
            self.db.set_scanned_file_stamps(&outcome.stamps).unwrap();
            self.db.mark_missing_files(&folder, &outcome.found).unwrap();
            moved
        }

        fn id(&self, rel: &str) -> Option<String> {
            let path = self.path(rel).to_string_lossy().to_string();
            self.db.get_all_tracks().unwrap().into_iter().find(|t| t.path == path).map(|t| t.id)
        }

        fn count(&self) -> usize {
            self.db.get_all_tracks().unwrap().len()
        }

        fn missing(&self) -> usize {
            self.db.missing_track_ids().unwrap().len()
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn a_moved_or_renamed_file_keeps_its_song() {
        let lib = Library::new("moved");
        lib.write("music/a.wav", 5000);
        lib.write("music/b.wav", 6000);
        assert!(lib.scan("music").is_empty());
        let (a, b) = (lib.id("music/a.wav").unwrap(), lib.id("music/b.wav").unwrap());
        lib.db.conn.lock().unwrap().execute("UPDATE tracks SET title = 'My title' WHERE id = ?1", params![a]).unwrap();

        lib.rename("music/a.wav", "music/album/01.wav");
        lib.rename("music/b.wav", "elsewhere/b.wav");
        let moved = lib.scan("music");
        assert_eq!(moved.len(), 1);
        assert_eq!((moved[0].id.as_str(), moved[0].from.as_str()), (a.as_str(), lib.path("music/a.wav").to_str().unwrap()));
        assert_eq!(lib.id("music/album/01.wav"), Some(a.clone()));
        assert_eq!(lib.db.get_all_tracks().unwrap().iter().filter(|t| t.title == "My title").count(), 1);
        assert_eq!((lib.count(), lib.missing()), (2, 1));

        // The other one turns up in another folder, after it was marked
        assert_eq!(lib.scan("elsewhere").len(), 1);
        assert_eq!(lib.id("elsewhere/b.wav"), Some(b));
        assert_eq!((lib.count(), lib.missing()), (2, 0));
        assert!(lib.scan("music").is_empty() && lib.scan("elsewhere").is_empty());

        // Read again after a change, and a new file where the moved one was: both keep to their own song
        lib.write("music/album/01.wav", 5500);
        lib.write("music/a.wav", 7000);
        assert!(lib.scan("music").is_empty());
        assert_eq!(lib.id("music/album/01.wav"), Some(a.clone()));
        assert!(lib.id("music/a.wav").is_some_and(|id| id != a));
        assert_eq!((lib.count(), lib.missing()), (3, 0));
    }

    #[test]
    fn copies_and_doubtful_files_are_not_moved() {
        let lib = Library::new("copies");
        lib.write("music/a.wav", 5000);
        lib.write("music/keep.wav", 6000);
        lib.scan("music");
        let (a, keep) = (lib.id("music/a.wav").unwrap(), lib.id("music/keep.wav").unwrap());

        // A copy while the original is still there
        fs::copy(lib.path("music/keep.wav"), lib.path("music/copy.wav")).unwrap();
        assert!(lib.scan("music").is_empty());
        assert_eq!(lib.id("music/keep.wav"), Some(keep));

        // Two files that could both be the old one
        fs::create_dir_all(lib.path("music/x")).unwrap();
        fs::copy(lib.path("music/a.wav"), lib.path("music/x/a.wav")).unwrap();
        lib.rename("music/a.wav", "music/y/a.wav");
        assert!(lib.scan("music").is_empty());
        assert!(lib.id("music/x/a.wav").is_some_and(|id| id != a) && lib.id("music/y/a.wav").is_some_and(|id| id != a));
        assert_eq!(lib.db.missing_track_ids().unwrap(), vec![a]);
    }

    #[test]
    fn missing_files_are_marked_come_back_and_are_cleared() {
        let lib = Library::new("marked");
        lib.write("music/a.wav", 5000);
        lib.write("music/b.wav", 6000);
        lib.write("music/c.wav", 7000);
        lib.write("music2/d.wav", 8000);
        lib.scan("music");
        lib.scan("music2");

        lib.rename("music/a.wav", "away/a.wav");
        lib.rename("music/b.wav", "away/b.wav");
        lib.scan("music2");
        assert_eq!(lib.missing(), 0);
        lib.scan("music");
        assert_eq!((lib.count(), lib.missing()), (4, 2));

        lib.rename("away/a.wav", "music/a.wav");
        lib.scan("music");
        assert_eq!(lib.missing(), 1);

        // Clearing looks again: b is back although no scan has seen it
        lib.rename("music/c.wav", "away/c.wav");
        lib.scan("music");
        assert_eq!(lib.missing(), 2);
        lib.rename("away/b.wav", "music/b.wav");
        assert_eq!(lib.db.remove_missing_tracks().unwrap(), 1);
        assert_eq!((lib.count(), lib.missing()), (3, 0));
        assert!(lib.id("music/c.wav").is_none() && lib.id("music/b.wav").is_some());
    }

    #[test]
    fn nothing_is_marked_while_the_folder_cannot_be_read() {
        let lib = Library::new("offline");
        lib.write("music/a.wav", 5000);
        lib.scan("music");
        lib.rename("music", "unplugged");
        lib.scan("music");
        assert_eq!((lib.count(), lib.missing()), (1, 0));
        // An empty folder is what is left where a drive used to be
        fs::create_dir_all(lib.path("music")).unwrap();
        lib.scan("music");
        assert_eq!((lib.count(), lib.missing()), (1, 0));
    }

    #[test]
    fn a_drive_that_is_not_there_does_not_count_as_deleted() {
        let absent = if cfg!(windows) {
            let Some(letter) = (b'A'..=b'Z').map(char::from).find(|l| !Path::new(&format!("{l}:\\")).exists()) else { return };
            format!("{letter}:\\music\\a.flac")
        } else {
            "/Volumes/not-connected/music/a.flac".to_string()
        };
        let deleted = std::env::temp_dir().join("roo_never_there.flac").to_string_lossy().to_string();
        assert_eq!(gone_files([absent.as_str(), deleted.as_str()].into_iter()), HashSet::from([deleted.as_str()]));
        if cfg!(windows) {
            assert_eq!(volume_of(Path::new(r"\\nas\music\x\a.flac")), PathBuf::from(r"\\nas\music\"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn another_way_to_write_the_path_is_the_same_file() {
        let lib = Library::new("case");
        lib.write("music/a.wav", 5000);
        lib.scan("music");
        let id = lib.id("music/a.wav");
        lib.rename("music/a.wav", "music/A.wav");
        assert_eq!(lib.scan("music").len(), 1);
        assert_eq!(lib.id("music/A.wav"), id);
        assert_eq!((lib.count(), lib.missing()), (1, 0));
    }
}
