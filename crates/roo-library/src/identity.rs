//! Recognises which MusicBrainz release a local album is, and keeps the numbers that come with it
//! (people with all their spellings, works, recordings) in tables of their own.

use crate::credits::{person_match_key, CreditRecord};
use crate::db::LibraryDatabase;
use crate::han_fold::fold_han;
use crate::han_traditional::Spellings;
use crate::matching::{
    clean_album_title_for_search, normalize_credit_match_key, normalize_musicbrainz_credit_roles,
    normalize_track_match_key,
};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};

/// New tables only (v8). rooPlayer versions that do not know them keep working on this database.
pub(crate) const IDENTITY_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS mb_album_matches (
        album_key TEXT PRIMARY KEY,
        status TEXT NOT NULL,
        locked INTEGER NOT NULL DEFAULT 0,
        release_id TEXT NOT NULL DEFAULT '',
        release_group_id TEXT NOT NULL DEFAULT '',
        title TEXT NOT NULL DEFAULT '',
        artist TEXT NOT NULL DEFAULT '',
        date TEXT NOT NULL DEFAULT '',
        candidates_json TEXT NOT NULL DEFAULT '[]',
        checked_at INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX IF NOT EXISTS idx_mb_album_matches_status ON mb_album_matches(status);
    CREATE TABLE IF NOT EXISTS mb_artists (
        artist_id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        kind TEXT NOT NULL DEFAULT '',
        disambiguation TEXT NOT NULL DEFAULT '',
        names_checked_at INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS mb_artist_names (
        artist_id TEXT NOT NULL,
        name TEXT NOT NULL,
        name_key TEXT NOT NULL,
        PRIMARY KEY (artist_id, name)
    );
    CREATE INDEX IF NOT EXISTS idx_mb_artist_names_key ON mb_artist_names(name_key);
    CREATE TABLE IF NOT EXISTS mb_track_artists (
        track_id TEXT NOT NULL,
        album_key TEXT NOT NULL,
        artist_id TEXT NOT NULL,
        role TEXT NOT NULL,
        role_raw TEXT NOT NULL DEFAULT '',
        PRIMARY KEY (track_id, album_key, artist_id, role)
    );
    CREATE INDEX IF NOT EXISTS idx_mb_track_artists_artist ON mb_track_artists(artist_id);
    CREATE INDEX IF NOT EXISTS idx_mb_track_artists_album ON mb_track_artists(album_key);
    CREATE TABLE IF NOT EXISTS mb_works (
        work_id TEXT PRIMARY KEY,
        title TEXT NOT NULL,
        composer TEXT NOT NULL DEFAULT ''
    );
    CREATE TABLE IF NOT EXISTS mb_track_works (
        track_id TEXT NOT NULL,
        album_key TEXT NOT NULL,
        recording_id TEXT NOT NULL DEFAULT '',
        work_id TEXT NOT NULL,
        main_work_id TEXT NOT NULL,
        PRIMARY KEY (track_id, album_key, work_id)
    );
    CREATE INDEX IF NOT EXISTS idx_mb_track_works_main ON mb_track_works(main_work_id);
    CREATE INDEX IF NOT EXISTS idx_mb_track_works_album ON mb_track_works(album_key);";

#[derive(Debug, Clone, Default)]
pub struct LocalAlbum {
    pub album_key: String,
    pub title: String,
    pub artist: String,
    pub tracks: Vec<LocalTrack>,
}

#[derive(Debug, Clone, Default)]
pub struct LocalTrack {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub number: u32,
    pub disc: u32,
    pub duration: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Sure,
    /// Plausible, but a person has to decide.
    Check,
    No,
}

/// How well one release fits a local album. All shares are 0 to 1.
#[derive(Debug, Clone, Default)]
pub struct Alignment {
    /// Local track index, medium index, track index on that medium.
    pub pairs: Vec<(usize, usize, usize)>,
    pub local_count: usize,
    pub remote_count: usize,
    pub duration_share: f64,
    pub title_share: f64,
    pub both_share: f64,
    pub album_similarity: f64,
    pub artist_similarity: f64,
    pub track_artist_share: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseCandidate {
    pub release_id: String,
    pub title: String,
    pub artist: String,
    pub date: String,
    pub country: String,
    pub label: String,
    pub track_count: usize,
    /// Share of the local tracks whose title or length fits, in percent.
    pub fit: u32,
}

pub fn is_collective_artist(name: &str) -> bool {
    let key = name.trim().to_lowercase();
    key.is_empty()
        || key.chars().all(|c| c.is_ascii_digit())
        || matches!(key.as_str(), "various" | "various artists" | "various artist" | "va" | "群星" | "合輯" | "unknown" | "unknown artist")
}

pub(crate) fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

fn list_of<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

pub(crate) fn credit_text(v: &Value) -> String {
    list_of(v, "artist-credit")
        .map(|c| format!("{}{}", c.get("name").and_then(Value::as_str).unwrap_or(""), c.get("joinphrase").and_then(Value::as_str).unwrap_or("")))
        .collect::<String>()
        .trim()
        .to_string()
}

pub(crate) fn artist_spellings(artist: &Value) -> Vec<String> {
    let mut out = vec![str_of(artist, "name").to_string(), str_of(artist, "sort-name").to_string()];
    out.extend(list_of(artist, "aliases").map(|a| str_of(a, "name").to_string()));
    out.retain(|s| !s.is_empty());
    out
}

fn credited_spellings(v: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for credit in list_of(v, "artist-credit") {
        out.push(str_of(credit, "name").to_string());
        if let Some(artist) = credit.get("artist") {
            out.extend(artist_spellings(artist));
        }
    }
    out.retain(|s| !s.is_empty());
    out
}

/// Length of the common blocks of two texts, longest block first (Ratcliff/Obershelp).
fn common_blocks(a: &[char], b: &[char]) -> usize {
    let mut best = (0usize, 0usize, 0usize);
    let mut prev = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![0usize; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            if ca == cb {
                cur[j + 1] = prev[j] + 1;
                if cur[j + 1] > best.0 {
                    best = (cur[j + 1], i + 1 - cur[j + 1], j + 1 - cur[j + 1]);
                }
            }
        }
        prev = cur;
    }
    let (len, ia, ib) = best;
    if len == 0 {
        return 0;
    }
    len + common_blocks(&a[..ia], &b[..ib]) + common_blocks(&a[ia + len..], &b[ib + len..])
}

/// Similarity of two already normalised texts, 0 to 1.
fn similarity(a: &str, b: &str) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    // Simplified, traditional and Japanese characters are the same words
    let (a, b) = (&*fold_han(a), &*fold_han(b));
    if a == b {
        return 1.0;
    }
    let words_a: HashSet<&str> = a.split(' ').collect();
    let words_b: HashSet<&str> = b.split(' ').collect();
    let fewer = words_a.len().min(words_b.len());
    let by_words = if fewer >= 2 {
        0.9 * words_a.intersection(&words_b).count() as f64 / fewer as f64
    } else {
        0.0
    };
    let ca: Vec<char> = a.chars().filter(|c| *c != ' ').take(200).collect();
    let cb: Vec<char> = b.chars().filter(|c| *c != ' ').take(200).collect();
    let (short, long) = if ca.len() <= cb.len() { (&ca, &cb) } else { (&cb, &ca) };
    let contained = if short.len() >= 4 && long.windows(short.len()).any(|w| w == short.as_slice()) { 0.85 } else { 0.0 };
    let ratio = 2.0 * common_blocks(&ca, &cb) as f64 / (ca.len() + cb.len()).max(1) as f64;
    ratio.max(by_words).max(contained)
}

fn name_key(raw: &str) -> String {
    normalize_credit_match_key(raw, false, true)
}

pub(crate) fn album_title_key(raw: &str) -> String {
    normalize_credit_match_key(&clean_album_title_for_search(raw), true, true)
}

/// How alike two titles or names read, from 0 to 1.
pub fn name_similarity(a: &str, b: &str) -> f64 {
    similarity(&album_title_key(a), &album_title_key(b))
}

fn best_artist_similarity(local: &str, remote: &[String]) -> f64 {
    if is_collective_artist(local) {
        return 0.0;
    }
    let mut locals = vec![name_key(local)];
    locals.extend(local.split([',', '/', '&', '、', ';']).filter(|p| p.trim().chars().count() > 1).map(name_key));
    remote
        .iter()
        .map(|r| name_key(r))
        .flat_map(|r| locals.iter().map(move |l| similarity(l, &r)).collect::<Vec<_>>())
        .fold(0.0, f64::max)
}

/// Lines up the local tracks with a release (`inc=recordings+artist-credits`). Tries every
/// medium on its own, because albums are often stored one disc at a time, and the whole set.
pub fn align_release(album: &LocalAlbum, release: &Value) -> Option<Alignment> {
    struct Remote {
        medium: usize,
        index: usize,
        disc: u32,
        number: u32,
        title: String,
        seconds: Option<f64>,
        artists: Vec<String>,
    }
    if album.tracks.is_empty() {
        return None;
    }
    let mut media: Vec<Vec<Remote>> = Vec::new();
    for (m, medium) in list_of(release, "media").enumerate() {
        media.push(
            list_of(medium, "tracks")
                .enumerate()
                .map(|(t, track)| Remote {
                    medium: m,
                    index: t,
                    disc: medium.get("position").and_then(Value::as_u64).unwrap_or(m as u64 + 1) as u32,
                    number: track.get("position").and_then(Value::as_u64).unwrap_or(t as u64 + 1) as u32,
                    title: normalize_track_match_key(str_of(track, "title")),
                    seconds: track
                        .get("length")
                        .and_then(Value::as_f64)
                        .or_else(|| track.pointer("/recording/length").and_then(Value::as_f64))
                        .map(|ms| ms / 1000.0),
                    artists: credited_spellings(track),
                })
                .collect(),
        );
    }
    let mut pools: Vec<Vec<&Remote>> = media.iter().filter(|m| !m.is_empty()).map(|m| m.iter().collect()).collect();
    if pools.len() > 1 {
        pools.push(media.iter().flatten().collect());
    }
    let local_titles: Vec<String> = album.tracks.iter().map(|t| normalize_track_match_key(&t.title)).collect();
    let several_discs = album.tracks.iter().any(|t| t.disc > 1) && album.tracks.iter().any(|t| t.disc <= 1);
    let n = album.tracks.len();

    let mut best: Option<(f64, Alignment)> = None;
    for pool in pools {
        let whole_set = pool.first().map(|r| r.medium) != pool.last().map(|r| r.medium);
        let mut used = vec![false; pool.len()];
        let mut found = Alignment { local_count: n, remote_count: pool.len(), ..Default::default() };
        let (mut by_duration, mut by_title, mut by_both, mut by_artist) = (0usize, 0usize, 0usize, 0usize);
        for (i, track) in album.tracks.iter().enumerate() {
            let same_place = pool.iter().position(|r| {
                r.number == track.number && (!(whole_set && several_discs) || r.disc == track.disc.max(1))
            });
            let mut hit: Option<(i32, usize, bool, bool)> = None;
            for (j, remote) in pool.iter().enumerate() {
                if used[j] {
                    continue;
                }
                let in_place = Some(j) == same_place || j == i;
                let duration_fits = track.duration > 0.0 && remote.seconds.is_some_and(|s| (s - track.duration).abs() <= 4.0);
                let title_fits = similarity(&local_titles[i], &remote.title) >= 0.7;
                if !(title_fits || (duration_fits && in_place)) {
                    continue;
                }
                let score = 2 * (Some(j) == same_place) as i32 + 3 * duration_fits as i32 + 3 * title_fits as i32;
                if hit.is_none_or(|h| score > h.0) {
                    hit = Some((score, j, duration_fits, title_fits));
                }
            }
            if let Some((_, j, duration_fits, title_fits)) = hit {
                used[j] = true;
                by_duration += duration_fits as usize;
                by_title += title_fits as usize;
                by_both += (duration_fits && title_fits) as usize;
                by_artist += (best_artist_similarity(&track.artist, &pool[j].artists) >= 0.75) as usize;
                found.pairs.push((i, pool[j].medium, pool[j].index));
            }
        }
        let share = |k: usize| k as f64 / n as f64;
        found.duration_share = share(by_duration);
        found.title_share = share(by_title);
        found.both_share = share(by_both);
        found.track_artist_share = share(by_artist);
        let score = found.duration_share + found.title_share - 0.02 * (pool.len().abs_diff(n)) as f64;
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, found));
        }
    }
    let (_, mut found) = best?;
    (found.album_similarity, found.artist_similarity) = release_name_similarity(album, release);
    Some(found)
}

/// How alike the album titles and the artists are, each 0 to 1. Enough for search results, which
/// do not list any tracks.
pub fn release_name_similarity(album: &LocalAlbum, release: &Value) -> (f64, f64) {
    (
        similarity(&album_title_key(&album.title), &album_title_key(str_of(release, "title"))),
        best_artist_similarity(&album.artist, &credited_spellings(release)),
    )
}

impl Alignment {
    /// Order among candidates; not a probability.
    pub fn score(&self) -> f64 {
        self.duration_share + self.title_share + 0.5 * self.album_similarity + 0.4 * self.artist_similarity
            - 0.02 * self.remote_count.abs_diff(self.local_count) as f64
            + if self.remote_count == self.local_count { 0.1 } else { 0.0 }
    }

    pub fn verdict(&self) -> Verdict {
        let n = self.local_count;
        let complete = self.remote_count.abs_diff(n) <= (n / 10).max(1);
        let album_fits = self.album_similarity >= 0.75;
        let artist_fits = self.artist_similarity >= 0.75;
        if n >= 3 {
            let sure = (complete && self.duration_share >= 0.8 && (self.title_share >= 0.5 || album_fits || artist_fits))
                // Seven or more lengths in the right order do not agree by accident
                || (complete && n >= 7 && self.duration_share >= 0.95)
                || (self.both_share >= 0.8 && (album_fits || artist_fits))
                || (complete && self.title_share >= 0.9 && album_fits && artist_fits)
                || (self.remote_count == n && n >= 5 && self.title_share >= 0.99 && self.album_similarity >= 0.95);
            if sure {
                return Verdict::Sure;
            }
            if (self.duration_share >= 0.6 && complete) || self.title_share >= 0.6 {
                return Verdict::Check;
            }
            return Verdict::No;
        }
        let performer_fits = artist_fits || self.track_artist_share >= 0.99;
        if self.both_share >= 0.99 && performer_fits && self.album_similarity >= 0.5 {
            return Verdict::Sure;
        }
        if self.title_share >= 0.5 && (performer_fits || album_fits) {
            return Verdict::Check;
        }
        Verdict::No
    }
}

pub fn describe_candidate(release: &Value, alignment: &Alignment) -> ReleaseCandidate {
    ReleaseCandidate {
        release_id: str_of(release, "id").to_string(),
        title: str_of(release, "title").to_string(),
        artist: credit_text(release),
        date: str_of(release, "date").to_string(),
        country: str_of(release, "country").to_string(),
        label: list_of(release, "label-info")
            .filter_map(|l| l.pointer("/label/name").and_then(Value::as_str))
            .next()
            .unwrap_or("")
            .to_string(),
        track_count: alignment.remote_count,
        fit: (alignment.duration_share.max(alignment.title_share) * 100.0).round() as u32,
    }
}

/// The table of contents of the CD this album was ripped from, rebuilt from the track lengths.
/// MusicBrainz finds releases with a similar one, whatever language the titles are in.
pub fn toc_query(album: &LocalAlbum) -> Option<String> {
    let first_disc = album.tracks.iter().map(|t| t.disc.max(1)).min()?;
    let mut tracks: Vec<&LocalTrack> = album.tracks.iter().filter(|t| t.disc.max(1) == first_disc).collect();
    tracks.sort_by_key(|t| t.number);
    if !(4..=99).contains(&tracks.len()) || tracks.iter().any(|t| t.duration <= 0.0) {
        return None;
    }
    let mut offset = 150u64;
    let mut offsets = Vec::with_capacity(tracks.len());
    for t in &tracks {
        offsets.push(offset.to_string());
        offset += (t.duration * 75.0).round() as u64;
    }
    // A CD holds about 80 minutes; anything clearly longer was never one disc
    if offset > 100 * 60 * 75 {
        return None;
    }
    Some(format!("1+{}+{}+{}", tracks.len(), offset, offsets.join("+")))
}

#[derive(Debug, Clone, Default)]
pub struct ArtistFact {
    pub artist_id: String,
    pub name: String,
    pub kind: String,
    pub disambiguation: String,
    pub names: Vec<String>,
    /// Whether `names` holds every spelling MusicBrainz knows.
    pub names_complete: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ReleaseFacts {
    pub release_id: String,
    pub release_group_id: String,
    pub title: String,
    pub artist: String,
    pub date: String,
    pub label: String,
    pub artists: Vec<ArtistFact>,
    /// Track id, artist id, role, role as written.
    pub track_artists: Vec<(String, String, String, String)>,
    pub works: Vec<WorkFact>,
    pub credits: Vec<CreditRecord>,
}

#[derive(Debug, Clone, Default)]
pub struct WorkFact {
    pub track_id: String,
    pub recording_id: String,
    pub work_id: String,
    pub title: String,
    /// The symphony a movement belongs to; the work itself when it is not part of another.
    pub main_id: String,
    pub main_title: String,
    pub composer: String,
}

pub fn artist_fact(artist: &Value) -> Option<ArtistFact> {
    let id = str_of(artist, "id");
    let name = str_of(artist, "name");
    if id.is_empty() || name.is_empty() {
        return None;
    }
    Some(ArtistFact {
        artist_id: id.to_string(),
        name: name.to_string(),
        kind: str_of(artist, "type").to_string(),
        disambiguation: str_of(artist, "disambiguation").to_string(),
        names: artist_spellings(artist),
        names_complete: artist.get("aliases").is_some(),
    })
}

/// MusicBrainz's placeholder entries ("Various Artists", "[unknown]", "[traditional]").
pub(crate) fn is_placeholder_artist(name: &str) -> bool {
    is_collective_artist(name) || (name.starts_with('[') && name.ends_with(']'))
}

/// Reads people, works and label from a full release document for the tracks that were lined up.
pub fn release_facts(album: &LocalAlbum, release: &Value, alignment: &Alignment) -> ReleaseFacts {
    let mut facts = ReleaseFacts {
        release_id: str_of(release, "id").to_string(),
        release_group_id: release.pointer("/release-group/id").and_then(Value::as_str).unwrap_or("").to_string(),
        title: str_of(release, "title").to_string(),
        artist: credit_text(release),
        date: str_of(release, "date").to_string(),
        label: list_of(release, "label-info")
            .filter_map(|l| l.pointer("/label/name").and_then(Value::as_str))
            .find(|l| !l.starts_with('['))
            .unwrap_or("")
            .to_string(),
        ..Default::default()
    };
    let mut artists: BTreeMap<String, ArtistFact> = BTreeMap::new();
    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    let mut add = |facts: &mut ReleaseFacts, track_id: &str, artist: &Value, credited: &str, role: &str, raw: &str, local_name: &str| {
        let Some(fact) = artist_fact(artist) else { return };
        if is_placeholder_artist(&fact.name) || !seen.insert((track_id.to_string(), fact.artist_id.clone(), role.to_string())) {
            return;
        }
        // The file already names this performer, perhaps in another language
        let local_key = person_match_key(local_name);
        let already_listed = !local_key.is_empty() && fact.names.iter().any(|n| person_match_key(n) == local_key);
        facts.track_artists.push((track_id.to_string(), fact.artist_id.clone(), role.to_string(), raw.to_string()));
        if !already_listed {
            let person_name = if credited.is_empty() { fact.name.as_str() } else { credited };
            facts.credits.push(CreditRecord {
                track_id: track_id.to_string(),
                album_key: album.album_key.clone(),
                person_name: person_name.to_string(),
                person_norm: crate::credits::normalize_person_name(person_name),
                role: role.to_string(),
                role_raw: raw.to_string(),
                source: "musicbrainz".to_string(),
                updated_at: 0,
            });
        }
        let entry = artists.entry(fact.artist_id.clone()).or_insert_with(|| ArtistFact { names: Vec::new(), ..fact.clone() });
        entry.names_complete |= fact.names_complete;
        entry.names.extend(fact.names);
        if !credited.is_empty() {
            entry.names.push(credited.to_string());
        }
    };
    let add_relation = |facts: &mut ReleaseFacts,
                            add: &mut dyn FnMut(&mut ReleaseFacts, &str, &Value, &str, &str, &str, &str),
                            track_id: &str,
                            relation: &Value| {
        let Some(artist) = relation.get("artist") else { return };
        let kind = str_of(relation, "type");
        let attributes: Vec<String> = list_of(relation, "attributes").filter_map(|a| a.as_str().map(str::to_string)).collect();
        let raw = if attributes.is_empty() { kind.to_string() } else { format!("{} ({})", kind, attributes.join(", ")) };
        for role in normalize_musicbrainz_credit_roles(kind, &attributes) {
            add(facts, track_id, artist, str_of(relation, "target-credit"), role, &raw, "");
        }
    };

    let media: Vec<Vec<&Value>> = list_of(release, "media").map(|m| list_of(m, "tracks").collect()).collect();
    for &(local, medium, index) in &alignment.pairs {
        let (Some(track), Some(remote)) = (album.tracks.get(local), media.get(medium).and_then(|m| m.get(index))) else {
            continue;
        };
        for credit in list_of(remote, "artist-credit") {
            if let Some(artist) = credit.get("artist") {
                add(&mut facts, &track.id, artist, str_of(credit, "name"), "artist", "artist", &track.artist);
            }
        }
        let Some(recording) = remote.get("recording") else { continue };
        for relation in list_of(recording, "relations") {
            add_relation(&mut facts, &mut add, &track.id, relation);
            let Some(work) = relation.get("work") else { continue };
            let mut composer = String::new();
            let mut main: Option<(&str, &str)> = None;
            for inner in list_of(work, "relations") {
                add_relation(&mut facts, &mut add, &track.id, inner);
                if composer.is_empty() && str_of(inner, "type") == "composer" {
                    composer = inner.pointer("/artist/name").and_then(Value::as_str).unwrap_or("").to_string();
                }
                if str_of(inner, "type") == "parts" && str_of(inner, "direction") == "backward" {
                    if let Some(parent) = inner.get("work") {
                        main = main.or(Some((str_of(parent, "id"), str_of(parent, "title"))));
                    }
                }
            }
            let (id, title) = (str_of(work, "id"), str_of(work, "title"));
            if id.is_empty() || title.is_empty() {
                continue;
            }
            let (main_id, main_title) = main.filter(|m| !m.0.is_empty() && !m.1.is_empty()).unwrap_or((id, title));
            facts.works.push(WorkFact {
                track_id: track.id.clone(),
                recording_id: str_of(recording, "id").to_string(),
                work_id: id.to_string(),
                title: title.to_string(),
                main_id: main_id.to_string(),
                main_title: main_title.to_string(),
                composer,
            });
        }
    }
    for relation in list_of(release, "relations") {
        add_relation(&mut facts, &mut add, "", relation);
    }
    facts.artists = artists.into_values().collect();
    facts
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumMatch {
    pub album_key: String,
    /// `matched`, `review` or `none`.
    pub status: String,
    pub locked: bool,
    pub release_id: String,
    pub title: String,
    pub artist: String,
    pub date: String,
    pub candidates: Vec<ReleaseCandidate>,
    pub checked_at: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkRecording {
    pub album_key: String,
    pub album_title: String,
    pub album_artist: String,
    pub year: Option<u32>,
    pub cover_path: Option<String>,
    pub track_ids: Vec<String>,
    /// Conductor, orchestra and soloists where known, otherwise the performers.
    pub performers: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkEntry {
    pub work_id: String,
    pub title: String,
    pub composer: String,
    pub recordings: Vec<WorkRecording>,
}

fn row_to_match(r: &rusqlite::Row<'_>) -> rusqlite::Result<AlbumMatch> {
    Ok(AlbumMatch {
        album_key: r.get(0)?,
        status: r.get(1)?,
        locked: r.get::<_, i64>(2)? != 0,
        release_id: r.get(3)?,
        title: r.get(4)?,
        artist: r.get(5)?,
        date: r.get(6)?,
        candidates: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
        checked_at: r.get::<_, i64>(8)?.max(0) as u64,
    })
}

const MATCH_COLUMNS: &str = "album_key, status, locked, release_id, title, artist, date, candidates_json, checked_at";

fn clear_album_identity(conn: &Connection, album_key: &str) -> Result<()> {
    conn.execute("DELETE FROM mb_track_artists WHERE album_key = ?1", params![album_key])?;
    conn.execute("DELETE FROM mb_track_works WHERE album_key = ?1", params![album_key])?;
    conn.execute("DELETE FROM track_credits WHERE album_key = ?1 AND source = 'musicbrainz'", params![album_key])?;
    Ok(())
}

fn store_artist(conn: &Connection, a: &ArtistFact, now: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO mb_artists (artist_id, name, kind, disambiguation, names_checked_at) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(artist_id) DO UPDATE SET name = excluded.name, kind = excluded.kind,
             disambiguation = excluded.disambiguation, names_checked_at = MAX(names_checked_at, excluded.names_checked_at)",
        params![a.artist_id, a.name, a.kind, a.disambiguation, if a.names_complete { now } else { 0 }],
    )?;
    for name in &a.names {
        let key = person_match_key(name);
        if !key.is_empty() {
            conn.execute(
                "INSERT OR IGNORE INTO mb_artist_names (artist_id, name, name_key) VALUES (?1, ?2, ?3)",
                params![a.artist_id, name, key],
            )?;
        }
    }
    Ok(())
}

/// Every match key of the person `key` names. Only follows a name that belongs to exactly one
/// known artist, and leaves out spellings that another artist uses too, so two people who share
/// a name are never merged.
pub(crate) fn person_key_group(conn: &Connection, key: &str) -> Result<HashSet<String>> {
    let mut group = HashSet::from([key.to_string()]);
    let owners: Vec<String> = conn
        .prepare_cached("SELECT DISTINCT artist_id FROM mb_artist_names WHERE name_key = ?1 LIMIT 2")?
        .query_map(params![key], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if let [artist_id] = owners.as_slice() {
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT n.name_key FROM mb_artist_names n
             WHERE n.artist_id = ?1 AND NOT EXISTS (
                 SELECT 1 FROM mb_artist_names o WHERE o.name_key = n.name_key AND o.artist_id <> n.artist_id)",
        )?;
        for k in stmt.query_map(params![artist_id], |r| r.get::<_, String>(0))? {
            let k = k?;
            // A single letter or syllable is too weak to name someone
            if k.chars().count() >= 2 {
                group.insert(k);
            }
        }
    }
    Ok(group)
}

/// Leaves out what MusicBrainz says about a person whom the files already name in the same role
/// under another spelling ("J.S. Bach" and "Johann Sebastian Bach").
pub(crate) fn drop_repeated_people(conn: &Connection, credits: &mut Vec<CreditRecord>) -> Result<()> {
    if !credits.iter().any(|c| c.source == "musicbrainz") {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached("SELECT DISTINCT artist_id FROM mb_artist_names WHERE name_key = ?1 LIMIT 2")?;
    let mut artist_of: HashMap<String, Option<String>> = HashMap::new();
    for c in credits.iter() {
        if !artist_of.contains_key(&c.person_norm) {
            let ids: Vec<String> =
                stmt.query_map(params![person_match_key(&c.person_norm)], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            let only = if ids.len() == 1 { ids.into_iter().next() } else { None };
            artist_of.insert(c.person_norm.clone(), only);
        }
    }
    let named: HashSet<(String, String, String)> = credits
        .iter()
        .filter(|c| c.source != "musicbrainz")
        .filter_map(|c| Some((c.track_id.clone(), c.role.clone(), artist_of[&c.person_norm].clone()?)))
        .collect();
    credits.retain(|c| {
        c.source != "musicbrainz"
            || artist_of[&c.person_norm]
                .as_ref()
                .is_none_or(|id| !named.contains(&(c.track_id.clone(), c.role.clone(), id.clone())))
    });
    Ok(())
}

impl LibraryDatabase {
    pub fn album_match(&self, album_key: &str) -> Result<Option<AlbumMatch>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                &format!("SELECT {MATCH_COLUMNS} FROM mb_album_matches WHERE album_key = ?1"),
                params![album_key],
                row_to_match,
            )
            .optional()?)
    }

    pub fn album_matches(&self, status: Option<&str>) -> Result<Vec<AlbumMatch>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(&format!(
            "SELECT {MATCH_COLUMNS} FROM mb_album_matches WHERE ?1 IS NULL OR status = ?1 ORDER BY album_key"
        ))?;
        let rows = stmt.query_map(params![status], row_to_match)?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Stores the outcome of an automatic lookup that did not settle on a release. Never touches
    /// an album whose match a person confirmed.
    pub fn save_unmatched_album(&self, album_key: &str, candidates: &[ReleaseCandidate], now: u64) -> Result<bool> {
        let conn = self.conn.lock().unwrap();
        let changed = conn.execute(
            "INSERT INTO mb_album_matches (album_key, status, candidates_json, checked_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(album_key) DO UPDATE SET status = excluded.status, candidates_json = excluded.candidates_json,
                 checked_at = excluded.checked_at, release_id = '', release_group_id = '', title = '', artist = '', date = ''
             WHERE locked = 0",
            params![
                album_key,
                if candidates.is_empty() { "none" } else { "review" },
                serde_json::to_string(candidates)?,
                now as i64
            ],
        )?;
        Ok(changed > 0)
    }

    /// A person said that none of the suggestions is this album.
    pub fn reject_album_match(&self, album_key: &str, now: u64) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        clear_album_identity(&tx, album_key)?;
        tx.execute(
            "INSERT INTO mb_album_matches (album_key, status, locked, checked_at) VALUES (?1, 'none', 1, ?2)
             ON CONFLICT(album_key) DO UPDATE SET status = 'none', locked = 1, checked_at = excluded.checked_at,
                 release_id = '', release_group_id = '', title = '', artist = '', date = ''",
            params![album_key, now as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Replaces everything known about an album from MusicBrainz with this release. An automatic
    /// result (`by_person == false`) never replaces a confirmed one; returns whether it was stored.
    pub fn save_album_match(
        &self,
        album_key: &str,
        facts: &ReleaseFacts,
        candidates: &[ReleaseCandidate],
        by_person: bool,
        now: u64,
    ) -> Result<bool> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        let locked = tx
            .query_row("SELECT locked FROM mb_album_matches WHERE album_key = ?1", params![album_key], |r| r.get::<_, i64>(0))
            .optional()?
            .unwrap_or(0)
            != 0;
        if locked && !by_person {
            return Ok(false);
        }
        clear_album_identity(&tx, album_key)?;
        tx.execute(
            "INSERT OR REPLACE INTO mb_album_matches
                 (album_key, status, locked, release_id, release_group_id, title, artist, date, candidates_json, checked_at)
             VALUES (?1, 'matched', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                album_key,
                by_person as i64,
                facts.release_id,
                facts.release_group_id,
                facts.title,
                facts.artist,
                facts.date,
                serde_json::to_string(candidates)?,
                now as i64
            ],
        )?;
        for artist in &facts.artists {
            store_artist(&tx, artist, now as i64)?;
        }
        for (track_id, artist_id, role, raw) in &facts.track_artists {
            tx.execute(
                "INSERT OR IGNORE INTO mb_track_artists (track_id, album_key, artist_id, role, role_raw) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![track_id, album_key, artist_id, role, raw],
            )?;
        }
        for w in &facts.works {
            for (id, title) in [(&w.main_id, &w.main_title), (&w.work_id, &w.title)] {
                tx.execute(
                    "INSERT INTO mb_works (work_id, title, composer) VALUES (?1, ?2, ?3)
                     ON CONFLICT(work_id) DO UPDATE SET title = excluded.title,
                         composer = CASE WHEN excluded.composer = '' THEN composer ELSE excluded.composer END",
                    params![id, title, w.composer],
                )?;
            }
            tx.execute(
                "INSERT OR IGNORE INTO mb_track_works (track_id, album_key, recording_id, work_id, main_work_id) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![w.track_id, album_key, w.recording_id, w.work_id, w.main_id],
            )?;
        }
        for credit in &facts.credits {
            Self::upsert_credit_with_conn(&tx, credit)?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Artists whose other spellings have not been fetched yet, most credited first.
    /// How the artists and people of the library are written in traditional characters; the most
    /// frequent spelling counts.
    pub fn name_spellings(&self) -> Result<Spellings> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare_cached(
            "SELECT name FROM (SELECT artist AS name FROM tracks UNION ALL SELECT album_artist FROM tracks UNION ALL SELECT person_name FROM track_credits)
             GROUP BY name ORDER BY COUNT(*) DESC, name",
        )?;
        let names: Vec<Option<String>> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(Spellings::new(names.iter().flatten().map(String::as_str)))
    }

    pub fn artists_without_names(&self, limit: usize) -> Result<Vec<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT a.artist_id FROM mb_artists a WHERE a.names_checked_at = 0
             ORDER BY (SELECT COUNT(*) FROM mb_track_artists t WHERE t.artist_id = a.artist_id) DESC, a.artist_id LIMIT ?1",
        )?;
        let ids = stmt.query_map(params![limit as i64], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Stores the spellings of `artists` and marks every id in `asked` as done.
    pub fn save_artist_names(&self, asked: &[String], artists: &[ArtistFact], now: u64) -> Result<()> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        for a in artists {
            store_artist(&tx, a, now as i64)?;
        }
        for id in asked {
            tx.execute("UPDATE mb_artists SET names_checked_at = ?2 WHERE artist_id = ?1", params![id, now as i64])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The works on this album that the library also holds in another recording.
    pub fn other_recordings_of_album_works(&self, album_key: &str) -> Result<Vec<WorkEntry>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT o.main_work_id, w.title, w.composer, o.album_key, t.id, COALESCE(t.album, ''),
                    COALESCE(NULLIF(t.album_artist, ''), t.artist, ''), t.year, t.cover_path
             FROM (SELECT main_work_id, MIN(rowid) AS place FROM mb_track_works WHERE album_key = ?1 GROUP BY main_work_id) mine
             JOIN mb_track_works o ON o.main_work_id = mine.main_work_id AND o.album_key <> ?1
             JOIN mb_works w ON w.work_id = o.main_work_id
             JOIN tracks t ON t.id = o.track_id
             WHERE o.recording_id NOT IN (SELECT recording_id FROM mb_track_works WHERE album_key = ?1)
             ORDER BY mine.place, t.year IS NULL, t.year, o.album_key, t.disk_number, t.track_number",
        )?;
        let mut works: Vec<WorkEntry> = Vec::new();
        let mut rows = stmt.query(params![album_key])?;
        while let Some(r) = rows.next()? {
            let work_id: String = r.get(0)?;
            if works.last().is_none_or(|w| w.work_id != work_id) {
                works.push(WorkEntry { work_id, title: r.get(1)?, composer: r.get(2)?, recordings: Vec::new() });
            }
            let recordings = &mut works.last_mut().unwrap().recordings;
            let key: String = r.get(3)?;
            let at = match recordings.iter().position(|x| x.album_key == key) {
                Some(at) => at,
                None => {
                    recordings.push(WorkRecording {
                        album_key: key,
                        album_title: r.get(5)?,
                        album_artist: r.get(6)?,
                        year: r.get(7)?,
                        cover_path: r.get(8)?,
                        ..Default::default()
                    });
                    recordings.len() - 1
                }
            };
            let id: String = r.get(4)?;
            if !recordings[at].track_ids.contains(&id) {
                recordings[at].track_ids.push(id);
            }
        }
        let mut performers = conn.prepare(
            "SELECT a.name, ta.role_raw, ta.role FROM mb_track_artists ta JOIN mb_artists a ON a.artist_id = ta.artist_id
             WHERE ta.album_key = ?1 AND ta.track_id = ?2 AND ta.role IN ('artist', 'musician')
             ORDER BY ta.rowid",
        )?;
        for work in &mut works {
            for recording in &mut work.recordings {
                let Some(track_id) = recording.track_ids.first() else { continue };
                let mut named: Vec<(u8, String)> = Vec::new();
                for row in performers.query_map(params![recording.album_key, track_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
                })? {
                    let (name, raw, role) = row?;
                    let rank = if raw.contains("conductor") {
                        0
                    } else if raw.contains("orchestra") {
                        1
                    } else if role == "artist" {
                        2
                    } else {
                        3
                    };
                    if name == work.composer {
                        continue;
                    }
                    match named.iter_mut().find(|(_, n)| *n == name) {
                        Some(existing) => existing.0 = existing.0.min(rank),
                        None => named.push((rank, name)),
                    }
                }
                named.sort_by_key(|(rank, _)| *rank);
                recording.performers = named.into_iter().map(|(_, n)| n).take(4).collect();
            }
        }
        Ok(works)
    }
}

impl LibraryDatabase {
    /// Counts per status, for the progress display.
    pub fn album_match_counts(&self) -> Result<HashMap<String, usize>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT status, COUNT(*) FROM mb_album_matches GROUP BY status")?;
        let counts = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(counts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn local(key: &str, title: &str, artist: &str, tracks: &[(&str, f64)]) -> LocalAlbum {
        LocalAlbum {
            album_key: key.into(),
            title: title.into(),
            artist: artist.into(),
            tracks: tracks
                .iter()
                .enumerate()
                .map(|(i, (t, d))| LocalTrack {
                    id: format!("{key}-{}", i + 1),
                    title: t.to_string(),
                    artist: artist.into(),
                    number: i as u32 + 1,
                    disc: 1,
                    duration: *d,
                })
                .collect(),
        }
    }

    fn remote(title: &str, artist: &str, discs: &[&[(&str, f64)]]) -> Value {
        json!({ "id": "rel", "title": title, "artist-credit": [{ "name": artist, "artist": { "id": "x", "name": artist } }],
            "media": discs.iter().enumerate().map(|(d, tracks)| json!({ "position": d + 1,
                "tracks": tracks.iter().enumerate().map(|(i, (t, s))| json!({
                    "position": i + 1, "title": t, "length": s * 1000.0,
                    "recording": { "id": format!("rec{d}{i}") } })).collect::<Vec<_>>() })).collect::<Vec<_>>() })
    }

    const FIVE: &[(&str, f64)] = &[("One", 200.0), ("Two", 251.0), ("Three", 190.0), ("Four", 305.0), ("Five", 222.0)];

    #[test]
    fn test_verdicts() {
        let album = local("a", "Blue Songs", "Some Band", FIVE);
        let judge = |r: &Value| align_release(&album, r).unwrap().verdict();
        assert_eq!(judge(&remote("Blue Songs", "Some Band", &[FIVE])), Verdict::Sure);

        // Titles in another language, but the lengths and the artist agree
        let foreign: Vec<(&str, f64)> = FIVE.iter().zip(["壹", "貳", "參", "肆", "伍"]).map(|((_, d), t)| (t, d + 1.0)).collect();
        assert_eq!(judge(&remote("藍色的歌", "Some Band", &[&foreign])), Verdict::Sure);
        // Five lengths alone could be an accident
        assert_eq!(judge(&remote("藍色的歌", "某樂團", &[&foreign])), Verdict::Check);

        // The same songs by someone else, with other lengths: never decided automatically
        let cover: Vec<(&str, f64)> = FIVE.iter().map(|(t, d)| (*t, d + 30.0)).collect();
        assert_eq!(judge(&remote("Tribute", "Other Band", &[&cover])), Verdict::Check);
        assert_eq!(judge(&remote("Unrelated", "Nobody", &[&[("Eins", 10.0), ("Zwei", 20.0), ("Drei", 30.0)]])), Verdict::No);
    }

    #[test]
    fn test_one_disc_of_a_set() {
        let album = local("a", "Box", "Some Band", FIVE);
        let other: &[(&str, f64)] = &[("Alpha", 100.0), ("Beta", 120.0), ("Gamma", 140.0)];
        let a = align_release(&album, &remote("Box", "Some Band", &[other, FIVE])).unwrap();
        assert_eq!((a.verdict(), a.remote_count), (Verdict::Sure, 5));
        assert!(a.pairs.iter().all(|p| p.1 == 1));
    }

    #[test]
    fn test_single_tracks_need_name_title_and_length() {
        let album = local("a", "Demo CD 3", "Singer", &[("Song", 200.0)]);
        let judge = |r: &Value| align_release(&album, r).unwrap().verdict();
        assert_eq!(judge(&remote("Demo CD 3", "Singer", &[&[("Song", 201.0)]])), Verdict::Sure);
        assert_ne!(judge(&remote("Demo CD 3", "Singer", &[&[("Song", 240.0)]])), Verdict::Sure);
        assert_ne!(judge(&remote("Demo CD 3", "Other", &[&[("Song", 200.0)]])), Verdict::Sure);
        assert_eq!(judge(&remote("Else", "Other", &[&[("Song", 200.0)]])), Verdict::No);
    }

    #[test]
    fn test_toc_query() {
        let album = local("a", "x", "y", &[("1", 10.0), ("2", 20.0), ("3", 30.0), ("4", 40.0)]);
        assert_eq!(toc_query(&album).as_deref(), Some("1+4+7650+150+900+2400+4650"));
        assert_eq!(toc_query(&local("a", "x", "y", FIVE.get(..3).unwrap())), None);
        assert_eq!(toc_query(&local("a", "x", "y", &[("1", 0.0); 5])), None);
    }

    fn work_release(id: &str, conductor: (&str, &str, &str), recording: &str) -> Value {
        json!({ "id": id, "title": "Symphony No. 5", "date": "1963", "release-group": { "id": "rg" },
            "label-info": [{ "label": { "name": "Label" } }],
            "artist-credit": [{ "name": "Ludwig van Beethoven", "artist": { "id": "lvb", "name": "Ludwig van Beethoven" } }],
            "media": [{ "position": 1, "tracks": [{ "position": 1, "title": "I. Allegro", "length": 440000,
                "artist-credit": [{ "name": "Ludwig van Beethoven", "artist": { "id": "lvb", "name": "Ludwig van Beethoven", "aliases": [{ "name": "貝多芬" }] } }],
                "recording": { "id": recording, "relations": [
                    { "type": "conductor", "artist": { "id": conductor.0, "name": conductor.1, "aliases": [{ "name": conductor.2 }] } },
                    { "type": "performance", "work": { "id": "w51", "title": "Symphony No. 5: I", "relations": [
                        { "type": "composer", "artist": { "id": "lvb", "name": "Ludwig van Beethoven" } },
                        { "type": "parts", "direction": "backward", "work": { "id": "w5", "title": "Symphony No. 5" } }] } }] } }] }] })
    }

    fn db_with_two_recordings() -> (LibraryDatabase, LocalAlbum, LocalAlbum) {
        let db = LibraryDatabase::in_memory().unwrap();
        let a = local("local:a||beethoven", "Symphony No. 5", "貝多芬", &[("Allegro", 440.0)]);
        let b = local("local:b||beethoven", "Symphony No. 5", "Beethoven", &[("Allegro", 441.0)]);
        for (album, year) in [(&a, 1963), (&b, 1980)] {
            let t = &album.tracks[0];
            db.bulk_upsert_tracks(&[crate::TrackRecord::from_json_value(&json!({
                "id": t.id, "filePath": format!("C:/x/{}.flac", t.id), "title": t.title, "artist": album.artist,
                "albumArtist": album.artist, "album": album.title, "year": year }))])
                .unwrap();
        }
        (db, a, b)
    }

    fn store(db: &LibraryDatabase, album: &LocalAlbum, release: &Value, by_person: bool) -> bool {
        let facts = release_facts(album, release, &align_release(album, release).unwrap());
        db.save_album_match(&album.album_key, &facts, &[], by_person, 100).unwrap()
    }

    #[test]
    fn test_people_and_works_link_albums() {
        let (db, a, b) = db_with_two_recordings();
        assert!(store(&db, &a, &work_release("r1", ("hvk", "Herbert von Karajan", "卡拉揚"), "rec1"), false));
        assert!(store(&db, &b, &work_release("r2", ("ck", "Carlos Kleiber", "小克萊巴"), "rec2"), false));

        let works = db.other_recordings_of_album_works(&a.album_key).unwrap();
        assert_eq!(works.len(), 1);
        assert_eq!((works[0].title.as_str(), works[0].composer.as_str()), ("Symphony No. 5", "Ludwig van Beethoven"));
        assert_eq!(works[0].recordings.len(), 1);
        assert_eq!((works[0].recordings[0].album_key.as_str(), works[0].recordings[0].year), (b.album_key.as_str(), Some(1980)));
        assert_eq!(works[0].recordings[0].performers, ["Carlos Kleiber"]);

        // One person, whichever language the name is in
        for name in ["貝多芬", "Ludwig van Beethoven"] {
            assert_eq!(db.query_person_credits(name, None).unwrap().albums.len(), 2, "{name}");
        }
        assert_eq!(db.query_person_credits("卡拉揚", None).unwrap().albums.len(), 1);

        // The same recording on another album is not another recording
        assert!(store(&db, &b, &work_release("r3", ("hvk", "Herbert von Karajan", "卡拉揚"), "rec1"), false));
        assert!(db.other_recordings_of_album_works(&a.album_key).unwrap().is_empty());
        assert_eq!(db.query_person_credits("Carlos Kleiber", None).unwrap().albums.len(), 0, "replaced by the new match");
    }

    #[test]
    fn test_shared_names_are_never_merged() {
        let (db, a, b) = db_with_two_recordings();
        store(&db, &a, &work_release("r1", ("c1", "John Smith", "Johnny Smith"), "rec1"), false);
        store(&db, &b, &work_release("r2", ("c2", "John Smith", "J. R. Smith"), "rec2"), false);
        let conn = db.conn.lock().unwrap();
        let key = |n: &str| person_match_key(n);
        assert_eq!(person_key_group(&conn, &key("John Smith")).unwrap().len(), 1);
        let group = person_key_group(&conn, &key("Johnny Smith")).unwrap();
        assert!(!group.contains(&key("John Smith")) && !group.contains(&key("J. R. Smith")));
    }

    #[test]
    fn test_confirmed_match_is_never_replaced_automatically() {
        let (db, a, _) = db_with_two_recordings();
        let karajan = work_release("r1", ("hvk", "Herbert von Karajan", "卡拉揚"), "rec1");
        let kleiber = work_release("r2", ("ck", "Carlos Kleiber", "小克萊巴"), "rec2");
        assert!(store(&db, &a, &karajan, true));
        assert!(!store(&db, &a, &kleiber, false));
        assert!(!db.save_unmatched_album(&a.album_key, &[], 200).unwrap());
        assert_eq!(db.album_match(&a.album_key).unwrap().unwrap().release_id, "r1");

        db.reject_album_match(&a.album_key, 300).unwrap();
        assert!(!store(&db, &a, &kleiber, false));
        let m = db.album_match(&a.album_key).unwrap().unwrap();
        assert_eq!((m.status.as_str(), m.locked), ("none", true));
        assert!(db.get_credits_for_album(&a.album_key, &[]).unwrap().iter().all(|c| c.source != "musicbrainz"));
        assert!(store(&db, &a, &kleiber, true), "a person can still change their mind");
    }

    #[test]
    fn test_file_tags_win_over_another_spelling() {
        let (db, a, _) = db_with_two_recordings();
        db.upsert_credits(
            &[CreditRecord {
                track_id: a.tracks[0].id.clone(),
                album_key: a.album_key.clone(),
                person_name: "貝多芬".into(),
                person_norm: crate::credits::normalize_person_name("貝多芬"),
                role: "composer".into(),
                role_raw: "composer".into(),
                source: "local".into(),
                updated_at: 1,
            }],
            &[],
        )
        .unwrap();
        store(&db, &a, &work_release("r1", ("hvk", "Herbert von Karajan", "卡拉揚"), "rec1"), false);
        let credits = db.get_credits_for_album(&a.album_key, &[]).unwrap();
        let composers: Vec<&str> = credits.iter().filter(|c| c.role == "composer").map(|c| c.person_name.as_str()).collect();
        assert_eq!(composers, ["貝多芬"]);
        assert!(credits.iter().any(|c| c.person_name == "Herbert von Karajan"));
    }
}
