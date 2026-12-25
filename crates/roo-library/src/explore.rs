//! Looks past the library: who an artist is on MusicBrainz, everything they released and the
//! people around them. Nothing here is library data; the answers are only cached.

use crate::credits::person_match_key;
use crate::db::LibraryDatabase;
use crate::identity::{album_title_key, artist_spellings, credit_text, is_collective_artist, is_placeholder_artist, str_of};
use anyhow::Result;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// `metadata_kv_cache` namespaces: answers from MusicBrainz, and which artist a person picked.
pub const NS_EXPLORE: &str = "explore_v1";
pub const NS_EXPLORE_PICKED: &str = "explore_artist";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistChoice {
    pub artist_id: String,
    pub name: String,
    pub kind: String,
    pub disambiguation: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistRelease {
    pub group_id: String,
    pub title: String,
    pub artist: String,
    pub date: String,
    /// `album`, `ep`, `live`, `compilation` or `other` (soundtrack, remix, interview …).
    pub kind: String,
    /// The album in the library that is this release, if there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owned_album: Option<OwnedAlbum>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedAlbum {
    pub album_key: String,
    pub album_title: String,
    pub album_artist: String,
    pub year: Option<u32>,
    pub cover_path: Option<String>,
    pub track_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistRelation {
    /// What the other person is to this artist, see `relation_group`.
    pub group: String,
    pub artist_id: String,
    pub name: String,
    pub disambiguation: String,
    /// "1955–1989", "1996–" or empty.
    pub years: String,
}

fn list<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

fn choice(artist: &Value) -> Option<ArtistChoice> {
    let (id, name) = (str_of(artist, "id"), str_of(artist, "name"));
    if id.is_empty() || name.is_empty() || is_placeholder_artist(name) {
        return None;
    }
    Some(ArtistChoice {
        artist_id: id.to_string(),
        name: name.to_string(),
        kind: str_of(artist, "type").to_string(),
        disambiguation: str_of(artist, "disambiguation").to_string(),
    })
}

/// The artists in a search reply who are really called `name`, not merely something like it.
pub fn artists_called(name: &str, reply: &Value) -> Vec<ArtistChoice> {
    let key = person_match_key(name);
    if key.is_empty() {
        return Vec::new();
    }
    list(reply, "artists")
        .filter(|a| artist_spellings(a).iter().any(|s| person_match_key(s) == key))
        .filter_map(choice)
        .collect()
}

/// A name that hardly two artists share: several words, or at least three CJK characters.
/// "Vivian" alone says little about which Vivian is meant.
pub fn is_telling_name(name: &str) -> bool {
    let cjk = name.chars().filter(|c| matches!(*c as u32, 0x3040..=0x30ff | 0x3400..=0x9fff | 0xac00..=0xd7af)).count();
    cjk >= 3 || (cjk == 0 && name.split_whitespace().filter(|w| w.chars().filter(|c| c.is_alphanumeric()).count() > 1).count() >= 2)
}

/// One page of `release-group?artist=…`, and how many release groups there are in all.
pub fn releases_on_page(reply: &Value) -> (usize, Vec<ArtistRelease>) {
    let total = reply.get("release-group-count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let releases = list(reply, "release-groups")
        .filter(|g| !str_of(g, "id").is_empty() && !str_of(g, "title").is_empty())
        .map(|g| {
            let second: Vec<String> = list(g, "secondary-types").filter_map(Value::as_str).map(str::to_lowercase).collect();
            let kind = if second.iter().any(|s| s == "live") {
                "live"
            } else if second.iter().any(|s| s == "compilation") {
                "compilation"
            } else if !second.is_empty() {
                "other"
            } else if str_of(g, "primary-type").eq_ignore_ascii_case("ep") {
                "ep"
            } else {
                "album"
            };
            ArtistRelease {
                group_id: str_of(g, "id").to_string(),
                title: str_of(g, "title").to_string(),
                artist: credit_text(g),
                date: str_of(g, "first-release-date").to_string(),
                kind: kind.to_string(),
                owned_album: None,
            }
        })
        .collect();
    (total, releases)
}

/// Only relations that lead to more music; family, fans and tribute bands are left out.
fn relation_group(kind: &str, forward: bool) -> Option<&'static str> {
    Some(match (kind, forward) {
        ("member of band", false) => "member",
        ("member of band", true) => "band",
        ("subgroup", false) => "subgroup",
        ("subgroup", true) => "band",
        ("collaboration", _) => "collaboration",
        ("is person", _) => "alias",
        ("teacher", true) => "student",
        ("teacher", false) => "teacher",
        ("conductor position", true) => "orchestra",
        ("conductor position", false) => "conductor",
        ("supporting musician" | "vocal supporting musician" | "instrumental supporting musician", _) => "support",
        _ => return None,
    })
}

const RELATION_ORDER: [&str; 11] = [
    "alias", "member", "band", "subgroup", "collaboration", "orchestra", "conductor", "teacher", "student", "support", "",
];

pub fn relations_of(artist: &Value) -> Vec<ArtistRelation> {
    let mut found: Vec<(ArtistRelation, Vec<(String, String, bool)>)> = Vec::new();
    for r in list(artist, "relations") {
        let Some(group) = relation_group(str_of(r, "type"), str_of(r, "direction") != "backward") else { continue };
        let Some(other) = r.get("artist").and_then(choice) else { continue };
        let year = |key| str_of(r, key).get(..4).unwrap_or("").to_string();
        let span = (year("begin"), year("end"), r.get("ended").and_then(Value::as_bool).unwrap_or(false));
        // Someone who left and came back is listed once per stay
        match found.iter_mut().find(|(f, _)| f.group == group && f.artist_id == other.artist_id) {
            Some((_, spans)) => spans.push(span),
            None => found.push((
                ArtistRelation {
                    group: group.to_string(),
                    artist_id: other.artist_id,
                    name: other.name,
                    disambiguation: other.disambiguation,
                    years: String::new(),
                },
                vec![span],
            )),
        }
    }
    let place = |g: &str| RELATION_ORDER.iter().position(|o| *o == g);
    let mut out: Vec<ArtistRelation> = found
        .into_iter()
        .map(|(mut relation, spans)| {
            let from = spans.iter().map(|s| s.0.as_str()).filter(|y| !y.is_empty()).min().unwrap_or("");
            let open = spans.iter().any(|s| s.1.is_empty() && !s.2);
            let to = if open { "" } else { spans.iter().map(|s| s.1.as_str()).max().unwrap_or("") };
            relation.years = match (from, to) {
                ("", "") => String::new(),
                (a, b) if a == b => a.to_string(),
                (a, "") if !open => a.to_string(),
                (a, b) => format!("{a}–{b}"),
            };
            relation
        })
        .collect();
    out.sort_by_key(|r| place(&r.group));
    out
}

/// Marks the releases that the library already has: by the release group an album was recognised
/// as, otherwise by title. Each unrecognised album stands for at most one release, the one from
/// the nearest year, because titles such as "Symphony No. 3" come back again and again.
pub fn mark_owned(releases: &mut [ArtistRelease], albums: &[OwnedAlbum], groups: &HashMap<String, String>) {
    let mut by_title: HashMap<String, Vec<usize>> = HashMap::new();
    let mut by_group: HashMap<String, usize> = HashMap::new();
    for (i, r) in releases.iter_mut().enumerate() {
        r.owned_album = None;
        by_title.entry(album_title_key(&r.title)).or_default().push(i);
        by_group.insert(r.group_id.clone(), i);
    }
    let mut unrecognised = Vec::new();
    for album in albums {
        match groups.get(&album.album_key) {
            Some(group) => {
                if let Some(&i) = by_group.get(group) {
                    releases[i].owned_album.get_or_insert_with(|| album.clone());
                }
            }
            None => unrecognised.push(album),
        }
    }
    for album in unrecognised {
        let key = album_title_key(&album.album_title);
        let Some(same_title) = by_title.get(&key).filter(|_| !key.is_empty()) else { continue };
        let distance = |i: usize| {
            let released = releases[i].date.get(..4).and_then(|y| y.parse::<i64>().ok());
            match (album.year, released) {
                (Some(a), Some(b)) => (a as i64 - b).abs(),
                _ => 1000,
            }
        };
        if let Some(&i) = same_title.iter().min_by_key(|&&i| (distance(i), releases[i].kind != "album")) {
            releases[i].owned_album.get_or_insert_with(|| album.clone());
        }
    }
}

impl LibraryDatabase {
    /// Artists already known from recognised albums who are called one of `names`.
    pub fn known_artists_called(&self, names: &[String]) -> Result<Vec<ArtistChoice>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT a.artist_id, a.name, a.kind, a.disambiguation FROM mb_artist_names n
             JOIN mb_artists a ON a.artist_id = n.artist_id WHERE n.name_key = ?1 ORDER BY a.name, a.artist_id",
        )?;
        for name in names {
            let key = person_match_key(name);
            if key.is_empty() || is_collective_artist(name) {
                continue;
            }
            let found: Vec<ArtistChoice> = stmt
                .query_map(params![key], |r| {
                    Ok(ArtistChoice { artist_id: r.get(0)?, name: r.get(1)?, kind: r.get(2)?, disambiguation: r.get(3)? })
                })?
                .collect::<rusqlite::Result<_>>()?;
            if !found.is_empty() {
                return Ok(found);
            }
        }
        Ok(Vec::new())
    }

    /// Match keys of every known spelling of an artist, except those that someone else uses too.
    pub fn artist_name_keys(&self, artist_id: &str) -> Result<HashSet<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT n.name_key FROM mb_artist_names n WHERE n.artist_id = ?1 AND NOT EXISTS (
                 SELECT 1 FROM mb_artist_names o WHERE o.name_key = n.name_key AND o.artist_id <> n.artist_id)",
        )?;
        let keys = stmt.query_map(params![artist_id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(keys)
    }

    /// Recognised albums that credit an artist in any role.
    pub fn album_keys_crediting(&self, artist_id: &str) -> Result<HashSet<String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT DISTINCT album_key FROM mb_track_artists WHERE artist_id = ?1")?;
        let keys = stmt.query_map(params![artist_id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(keys)
    }

    /// Album key to release group, for every recognised album.
    pub fn album_release_groups(&self) -> Result<HashMap<String, String>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT album_key, release_group_id FROM mb_album_matches WHERE status = 'matched' AND release_group_id <> ''",
        )?;
        let groups = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(groups)
    }

    /// Release group of one recognised album.
    pub fn album_release_group(&self, album_key: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT release_group_id FROM mb_album_matches WHERE album_key = ?1 AND status = 'matched' AND release_group_id <> ''",
                params![album_key],
                |r| r.get(0),
            )
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn release(id: &str, title: &str, date: &str) -> ArtistRelease {
        ArtistRelease { group_id: id.into(), title: title.into(), date: date.into(), kind: "album".into(), ..Default::default() }
    }

    fn owned(key: &str, title: &str, year: Option<u32>) -> OwnedAlbum {
        OwnedAlbum { album_key: key.into(), album_title: title.into(), year, ..Default::default() }
    }

    #[test]
    fn test_only_exact_names_are_offered() {
        let reply = json!({ "artists": [
            { "id": "a", "name": "Coldplay", "type": "Group" },
            { "id": "b", "name": "Viva La Coldplay", "disambiguation": "tribute band" },
            { "id": "c", "name": "Someone", "aliases": [{ "name": "COLDPLAY" }] },
            { "id": "d", "name": "[unknown]", "aliases": [{ "name": "Coldplay" }] },
        ]});
        let ids: Vec<String> = artists_called("coldplay", &reply).into_iter().map(|a| a.artist_id).collect();
        assert_eq!(ids, ["a", "c"]);
        assert!(artists_called("", &reply).is_empty());
    }

    #[test]
    fn test_telling_names() {
        for name in ["Herbert von Karajan", "張學友", "久石譲"] {
            assert!(is_telling_name(name), "{name}");
        }
        for name in ["Vivian", "J. D.", "伍佰", "Air"] {
            assert!(!is_telling_name(name), "{name}");
        }
    }

    #[test]
    fn test_release_kinds() {
        let (total, list) = releases_on_page(&json!({ "release-group-count": 35, "release-groups": [
            { "id": "1", "title": "Parachutes", "primary-type": "Album", "secondary-types": [], "first-release-date": "2000-07-10",
              "artist-credit": [{ "name": "A", "joinphrase": " & " }, { "name": "B" }] },
            { "id": "2", "title": "Trouble", "primary-type": "EP", "secondary-types": ["Live"] },
            { "id": "3", "title": "Kaleidoscope EP", "primary-type": "EP", "secondary-types": [] },
            { "id": "4", "title": "Songs", "primary-type": "Album", "secondary-types": ["Compilation"] },
            { "id": "5", "title": "Score", "primary-type": "Album", "secondary-types": ["Soundtrack"] },
            { "id": "", "title": "broken" },
        ]}));
        assert_eq!(total, 35);
        assert_eq!(list.iter().map(|r| r.kind.as_str()).collect::<Vec<_>>(), ["album", "live", "ep", "compilation", "other"]);
        assert_eq!(list[0].artist, "A & B");
    }

    #[test]
    fn test_relations() {
        let rel = |kind: &str, direction: &str, id: &str, begin: Value, end: Value, ended: bool| {
            json!({ "type": kind, "direction": direction, "begin": begin, "end": end, "ended": ended, "artist": { "id": id, "name": id } })
        };
        let out = relations_of(&json!({ "relations": [
            rel("teacher", "forward", "student", Value::Null, Value::Null, false),
            rel("married", "backward", "spouse", json!("1958"), Value::Null, false),
            rel("tribute", "backward", "copy", Value::Null, Value::Null, false),
            rel("conductor position", "forward", "orchestra", json!("1955"), json!("1989-07"), true),
            rel("member of band", "backward", "drummer", json!("1990"), json!("1993"), true),
            rel("member of band", "backward", "drummer", json!("1998-05"), Value::Null, false),
            rel("member of band", "backward", "gone", json!("1990"), Value::Null, true),
        ]}));
        let seen: Vec<(&str, &str, &str)> = out.iter().map(|r| (r.group.as_str(), r.name.as_str(), r.years.as_str())).collect();
        assert_eq!(
            seen,
            [
                ("member", "drummer", "1990–"),
                ("member", "gone", "1990"),
                ("orchestra", "orchestra", "1955–1989"),
                ("student", "student", ""),
            ]
        );
    }

    #[test]
    fn test_owned_albums_are_marked_once() {
        let mut list = vec![
            release("g1", "Symphonie Nr. 3", "1964"),
            release("g2", "Symphonie Nr. 3", "1978"),
            release("g3", "Fidelio", "1971"),
            release("g4", "Parachutes", "2000-07-10"),
        ];
        let albums = [
            owned("k-fidelio", "Beethoven Opera", None),
            owned("k-third", "Symphonie Nr. 3", Some(1977)),
            owned("k-para", "PARACHUTES", None),
            // Recognised as something that is not on this list: its title must not mark another album
            owned("k-other", "Symphonie Nr. 3", Some(1964)),
        ];
        let groups = HashMap::from([
            ("k-fidelio".to_string(), "g3".to_string()),
            ("k-other".to_string(), "elsewhere".to_string()),
        ]);
        mark_owned(&mut list, &albums, &groups);
        let keys: Vec<Option<&str>> = list.iter().map(|r| r.owned_album.as_ref().map(|a| a.album_key.as_str())).collect();
        assert_eq!(keys, [None, Some("k-third"), Some("k-fidelio"), Some("k-para")]);
    }
}
