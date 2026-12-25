//! Which albums belong together and why: people on both of them, the same song by somebody else, the
//! same small label. Feeds the "other versions of the songs" list and the relation map on the album page.
//!
//! Everything is worked out from what the library already knows; nothing is stored.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::analytics::normalize_song_key;
use crate::catalog::{is_unknown_artist_label, LibraryCatalog};
use crate::credits::{canonical_album_key, person_match_key, CreditRecord};
use crate::db::LibraryDatabase;
use crate::genre_class::{genre_artists, is_composer_of_classical};
use crate::identity::{is_collective_artist, WorkEntry};
use crate::links::{edition_key, is_not_a_person, is_unnamed_album};

/// Role, its bit and how much a person in that role on both albums is worth.
const ROLES: [(&str, u8, f32); 7] = [
    ("producer", 1, 28.0),
    ("artist", 2, 26.0),
    ("composer", 4, 20.0),
    ("arranger", 8, 20.0),
    ("musician", 16, 20.0),
    ("lyricist", 32, 18.0),
    ("engineer", 64, 16.0),
];
const ARTIST: u8 = 2;
const COMPOSER: u8 = 4;
const ENGINEER: u8 = 64;
/// Links weaker than this say too little.
const MIN_SCORE: f32 = 7.0;
/// One reason, or one artist, must not fill the whole map.
const MAX_PER_REASON: usize = 6;
const MAX_PER_ARTIST: usize = 2;
const MAX_REASONS: usize = 12;
/// A company with more albums than this is not a hint any more.
const SMALL_LABEL: usize = 12;

fn role_bit(role: &str) -> u8 {
    ROLES.iter().find(|(name, ..)| *name == role).map_or(0, |(_, bit, _)| *bit)
}

fn role_names(bits: u8) -> Vec<String> {
    ROLES.iter().filter(|(_, bit, _)| bits & bit != 0).map(|(name, ..)| name.to_string()).collect()
}

/// What two albums share gets less telling the more albums share it.
fn rarity(albums: usize) -> f32 {
    (1.25 - 0.25 * (albums.max(2) as f32 / 2.0).log2()).max(0.2)
}

/// The first reason counts in full, each further one a little less.
fn total(points: impl Iterator<Item = f32>) -> f32 {
    points.fold((0.0, 1.0), |(sum, weight), p| (sum + p * weight, weight * 0.75)).0
}

/// Background singers, assistants and unnamed "performers" are a weaker link.
pub(crate) fn is_minor_part(role_raw: &str) -> bool {
    let raw = role_raw.to_lowercase();
    ["background", "backing", "choir", "chorus", "assistant", "vocalist", "additional", "和聲", "associated performer", "studio musician", "second eng"]
        .iter()
        .any(|w| raw.contains(w))
}

pub(crate) fn is_company(name: &str) -> bool {
    let lower = name.to_lowercase();
    ["唱片", "公司", "有限", "著作", "出版", "音樂事業", "music publish", "publishing", "entertainment", "copyright", "public domain", "not documented"]
        .iter()
        .any(|w| lower.contains(w))
        || lower.ends_with(" records")
        || name.chars().count() > 60
}

/// "Satomi" may be anybody, "林夕" or "Koji Tamaki" hardly.
pub(crate) fn is_single_word(name: &str) -> bool {
    let name = name.trim();
    name.chars().count() < 2 || (name.is_ascii() && !name.contains(' '))
}

pub(crate) fn is_han_or_kana(c: char) -> bool {
    matches!(c, '\u{3041}'..='\u{30fa}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}')
}

/// Long enough that two songs of this name are most likely the same song.
fn is_telling_title(title: &str) -> bool {
    let plain = title.split(['(', '[', '（', '【']).next().unwrap_or("").trim();
    match plain.chars().filter(|c| is_han_or_kana(*c)).count() {
        0 => plain.split_whitespace().count() >= 3 || plain.chars().count() >= 13,
        n => n >= 4,
    }
}

/// "Track 01", "Intro", "II. Adagio": names that many unrelated pieces have.
fn is_generic_title(title: &str) -> bool {
    let lower = title.trim().to_lowercase();
    let bare = lower.trim_start_matches(|c: char| !c.is_alphanumeric());
    let after_number = bare.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, 'i' | 'v' | 'x'));
    if after_number.len() < bare.len() && after_number.trim_start().starts_with(['.', ':', '．']) {
        return true;
    }
    if after_number.trim().is_empty() || ["卡拉", "カラオケ", "karaoke", "伴奏"].iter().any(|w| lower.contains(w)) {
        return true;
    }
    [
        "track", "audiotrack", "audio track", "音軌", "音轨", "曲目", "unknown", "未知", "intro", "outro", "prelude", "prologue", "epilogue", "overture",
        "interlude", "adagio", "allegro", "allegretto", "andante", "largo", "larghetto", "lento", "moderato", "presto", "vivace", "menuet",
        "minuet", "minuetto", "scherzo", "rondo", "serenade", "intermezzo", "finale", "introduction", "sonata", "symphony", "concerto",
        "waltz", "bonus", "medley", "untitled", "suite", "etude", "aria", "nocturne", "序曲", "前奏", "間奏", "尾聲", "組曲", "instrumental",
    ]
    .iter()
    .any(|w| bare.strip_prefix(w).is_some_and(|rest| !w.is_ascii() || !rest.starts_with(|c: char| c.is_ascii_alphabetic())))
}

/// The names in "A & B feat. C".
fn split_names(raw: &str) -> Vec<String> {
    let mut text = raw.to_string();
    for word in [" feat. ", " feat ", " ft. ", " ft ", " featuring ", " Feat. ", " Ft. "] {
        text = text.replace(word, ";");
    }
    text.split([',', ';', '/', '&', '、', '＆', '／', '+']).map(str::trim).filter(|p| !p.is_empty()).map(str::to_string).collect()
}

/// All discs and editions of one album by one artist.
struct Group {
    albums: Vec<usize>,
    /// The album that stands for the group.
    shown: usize,
    /// Empty for compilations.
    artists: BTreeSet<String>,
    genre: String,
    year: Option<u32>,
    language: crate::links::AlbumLanguage,
    tracks: usize,
}

#[derive(Default)]
struct Part {
    roles: u8,
    /// Roles held only as a background singer, assistant and so on.
    minor: u8,
    songs: Vec<(u8, String)>,
}

struct Person {
    key: String,
    name: String,
    /// One word, or a name that several known artists have.
    uncertain: bool,
    classical: bool,
    on: Vec<(usize, Part)>,
}

struct SongOn {
    group: usize,
    title: String,
    track_ids: Vec<String>,
    performers: BTreeSet<String>,
    performer_text: String,
    writers: BTreeSet<String>,
}

struct Song {
    title: String,
    telling: bool,
    /// Writers that the albums agree on.
    known_writers: BTreeSet<String>,
    /// Albums name different writers, so the title alone proves nothing.
    disputed: bool,
    on: Vec<SongOn>,
}

/// Whether two recordings of one title are the same song.
#[derive(Clone, Copy, PartialEq)]
enum SameSong {
    No,
    ByTitle,
    ByWriters,
}

impl Song {
    fn same(&self, a: &SongOn, b: &SongOn) -> SameSong {
        let agree = |x: &BTreeSet<String>, y: &BTreeSet<String>| !x.is_disjoint(y);
        let verdict = |ok: bool| if ok { SameSong::ByWriters } else { SameSong::No };
        match (a.writers.is_empty(), b.writers.is_empty()) {
            (false, false) => verdict(agree(&a.writers, &b.writers)),
            (true, true) => SameSong::ByTitle,
            _ if self.known_writers.is_empty() => SameSong::ByTitle,
            (true, false) => verdict(agree(&b.writers, &self.known_writers)),
            (false, true) => verdict(agree(&a.writers, &self.known_writers)),
        }
    }

    /// A short or disputed title is no proof on its own.
    fn title_is_enough(&self) -> bool {
        !self.disputed && (self.telling || !self.known_writers.is_empty())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RelationKind {
    /// Took part in both albums.
    People,
    /// The artist of one album worked on the other one.
    Crossover,
    /// The artist of one album also performs on the other one.
    Guest,
    /// The same song by somebody else.
    Song,
    /// The same recording on two compilations.
    Recording,
    Label,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelationReason {
    /// The same for every album that shares it.
    pub id: String,
    pub kind: RelationKind,
    /// `people`, `song`, `engineer` or `label`: what the person can switch off.
    pub group: &'static str,
    pub name: String,
    pub verified: bool,
    /// `Crossover` and `Guest`: it is the artist of the album in the middle.
    pub is_own_artist: bool,
    pub roles_here: Vec<String>,
    pub roles_there: Vec<String>,
    pub songs_here: Vec<String>,
    pub songs_there: Vec<String>,
    /// Albums in the library that share it.
    pub albums: usize,
    pub points: f32,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelationAlbum {
    pub album_key: String,
    pub album_id: String,
    pub album_title: String,
    pub album_artist: String,
    pub year: Option<u32>,
    pub cover_path: Option<String>,
    pub is_tidal: bool,
    pub tidal_album_id: Option<String>,
    pub track_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelationNode {
    #[serde(flatten)]
    pub album: RelationAlbum,
    /// 100 for the closest album on the map.
    pub strength: u32,
    pub reasons: Vec<RelationReason>,
    pub reason_count: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelationGraph {
    pub center: RelationAlbum,
    pub nodes: Vec<RelationNode>,
    /// Pairs of `nodes` that are related to each other as well.
    pub links: Vec<(usize, usize)>,
    /// All related albums, also those that do not fit on the map.
    pub total: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RelationOptions {
    /// Groups of reasons to leave out.
    pub without: Vec<String>,
    pub verified_only: bool,
    pub limit: usize,
}

impl Default for RelationOptions {
    fn default() -> Self {
        Self { without: Vec::new(), verified_only: false, limit: 18 }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SongVersion {
    #[serde(flatten)]
    pub album: RelationAlbum,
    pub performer: String,
    pub verified: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SongVersions {
    pub title: String,
    pub composer: String,
    pub versions: Vec<SongVersion>,
}

struct Related {
    group: usize,
    score: f32,
    reasons: Vec<RelationReason>,
}

/// What the database knows besides the catalog.
#[derive(Default)]
pub struct RelationSources {
    pub credits: Vec<CreditRecord>,
    /// Match key of a name → the artists that use it (`mb_artist_names`).
    pub name_owners: HashMap<String, HashSet<String>>,
    /// Album key → label.
    pub labels: HashMap<String, String>,
}

impl LibraryDatabase {
    pub fn relation_sources(&self) -> Result<RelationSources> {
        let credits = self.get_all_credits()?;
        let labels = self
            .kv_cache_get_all(crate::album_edit::NS_LABEL)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(key, raw)| {
                let label = serde_json::from_str::<serde_json::Value>(&raw).ok()?["label"].as_str()?.trim().to_string();
                (!label.is_empty()).then_some((key, label))
            })
            .collect();
        Ok(RelationSources { credits, name_owners: self.artist_name_owners(), labels })
    }
}

pub struct RelationIndex {
    groups: Vec<Group>,
    group_of: HashMap<usize, usize>,
    people: Vec<Person>,
    songs: Vec<Song>,
    labels: Vec<(String, Vec<usize>)>,
    people_on: Vec<Vec<(usize, usize)>>,
    songs_on: Vec<Vec<(usize, usize)>>,
    labels_on: Vec<Vec<usize>>,
}

/// Turns every spelling of a name into one key.
struct Names<'a> {
    owners: &'a HashMap<String, HashSet<String>>,
    /// Single words that are the whole artist of a track or an album somewhere.
    alone: HashSet<String>,
}

impl Names<'_> {
    fn key(&self, name: &str) -> String {
        let key = person_match_key(name);
        match self.owners.get(&key) {
            Some(owners) if owners.len() == 1 && key.chars().count() >= 2 => format!("mb:{}", owners.iter().next().unwrap()),
            _ => key,
        }
    }

    fn is_shared(&self, name: &str) -> bool {
        self.owners.get(&person_match_key(name)).is_some_and(|owners| owners.len() > 1)
    }

    /// The artists of "A & B", without the "Paul" and "Mary" of a band.
    fn split(&self, raw: &str) -> Vec<String> {
        let mut parts = split_names(raw);
        if parts.len() > 1 {
            parts.retain(|p| !is_single_word(p) || self.alone.contains(&p.to_lowercase()));
        }
        parts
    }
}

impl RelationIndex {
    pub fn build(catalog: &LibraryCatalog, sources: &RelationSources) -> Self {
        let albums = &catalog.payload.albums;
        let whole_names = catalog.track_records.iter().map(|t| t.artist.as_str()).chain(albums.iter().map(|a| a.artist.as_str()));
        let names = Names {
            owners: &sources.name_owners,
            alone: whole_names.map(str::trim).filter(|n| is_single_word(n)).map(str::to_lowercase).collect(),
        };
        let speakers = genre_artists(catalog, &catalog.track_records);
        // Names that only stand for a series ("100 test CDs") are nobody
        let series: HashSet<String> =
            albums.iter().zip(&speakers).filter(|(_, (_, is_series))| *is_series).map(|(a, _)| person_match_key(&a.artist)).collect();
        let is_person = |name: &str| {
            let key = person_match_key(name);
            !key.is_empty() && !series.contains(&key) && !is_not_a_person(name) && !is_company(name)
        };

        // Discs and editions of one album count once
        let mut groups: Vec<Group> = Vec::new();
        let mut group_of: HashMap<usize, usize> = HashMap::new();
        let mut by_name: HashMap<(String, String), usize> = HashMap::new();
        for (i, album) in albums.iter().enumerate() {
            if is_unnamed_album(&album.title) {
                continue;
            }
            let speaker = speakers[i].0.trim();
            let collective = catalog.is_various_artists(i) || is_collective_artist(speaker) || is_unknown_artist_label(speaker);
            let artists: BTreeSet<String> = if collective {
                BTreeSet::new()
            } else {
                std::iter::once(speaker.to_string()).chain(names.split(speaker)).map(|n| names.key(&n)).filter(|k| !k.is_empty()).collect()
            };
            let owner = if collective { String::new() } else { names.key(speaker) };
            let at = *by_name.entry((edition_key(&album.title), owner)).or_insert_with(|| {
                groups.push(Group {
                    albums: Vec::new(),
                    shown: i,
                    artists: BTreeSet::new(),
                    genre: album.genre.clone(),
                    year: album.year,
                    language: catalog.album_language(i),
                    tracks: 0,
                });
                groups.len() - 1
            });
            let group = &mut groups[at];
            if (album.cover.is_some(), album.track_indices.len()) > (albums[group.shown].cover.is_some(), albums[group.shown].track_indices.len()) {
                group.shown = i;
            }
            group.albums.push(i);
            group.artists.extend(artists);
            group.year = group.year.into_iter().chain(album.year).min();
            group.tracks += album.track_indices.len();
            group_of.insert(i, at);
        }

        // People, from the credits and from the performers of the tracks
        let track_at: HashMap<&str, usize> = catalog.track_records.iter().enumerate().map(|(i, t)| (t.id.as_str(), i)).collect();
        let track_group = |t: usize| group_of.get(&(catalog.track_to_album_index[t] as usize)).copied();
        let mut album_keys: HashMap<String, usize> = HashMap::new();
        for (&i, &g) in &group_of {
            let a = &albums[i];
            album_keys.insert(canonical_album_key(a.is_tidal, a.tidal_id.as_deref(), &a.title, &a.artist), g);
        }
        let mut found: BTreeMap<String, (HashMap<String, usize>, BTreeMap<usize, Part>)> = BTreeMap::new();
        let mut take = |name: &str, role: u8, minor: bool, group: usize, title: Option<&str>| {
            let role = if role & (ARTIST | 32) != 0 && is_composer_of_classical(name) { COMPOSER } else { role };
            let (spellings, on) = found.entry(names.key(name)).or_default();
            *spellings.entry(name.trim().to_string()).or_insert(0) += 1;
            let part = on.entry(group).or_default();
            if !minor {
                part.minor &= !role;
            } else if part.roles & role == 0 {
                part.minor |= role;
            }
            part.roles |= role;
            if let Some(title) = title.map(str::trim).filter(|t| !t.is_empty()) {
                if part.songs.iter().filter(|(r, _)| *r == role).count() < 3 && !part.songs.iter().any(|(r, t)| *r == role && t == title) {
                    part.songs.push((role, title.to_string()));
                }
            }
        };
        let mut writers: HashMap<usize, BTreeSet<String>> = HashMap::new();
        for c in &sources.credits {
            let track = track_at.get(c.track_id.as_str()).copied();
            let Some(group) = track.and_then(track_group).or_else(|| album_keys.get(&c.album_key).copied()) else { continue };
            let bit = role_bit(&c.role);
            if bit == 0 || !is_person(&c.person_name) {
                continue;
            }
            take(&c.person_name, bit, is_minor_part(&c.role_raw), group, track.map(|t| catalog.track_records[t].title.as_str()));
            if let (Some(t), "composer" | "lyricist") = (track, c.role.as_str()) {
                writers.entry(t).or_default().insert(names.key(&c.person_name));
            }
        }
        for (i, t) in catalog.track_records.iter().enumerate() {
            let Some(group) = track_group(i) else { continue };
            for name in names.split(&t.artist).iter().filter(|n| is_person(n)) {
                take(name, ARTIST, false, group, Some(&t.title));
            }
        }

        let mut own_albums: HashMap<&str, usize> = HashMap::new();
        for artist in groups.iter().flat_map(|g| &g.artists) {
            *own_albums.entry(artist).or_insert(0) += 1;
        }
        let mut people_on = vec![Vec::new(); groups.len()];
        let mut people = Vec::new();
        for (key, (spellings, on)) in found {
            if on.len() < 2 {
                continue;
            }
            let (name, _) = spellings.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0))).unwrap();
            for (at, &group) in on.keys().enumerate() {
                people_on[group].push((people.len(), at));
            }
            let known_artist = own_albums.get(key.as_str()).copied().unwrap_or(0) >= 2;
            people.push(Person {
                key,
                uncertain: !known_artist && (is_single_word(&name) || names.is_shared(&name)),
                classical: is_composer_of_classical(&name),
                name,
                on: on.into_iter().collect(),
            });
        }

        // Songs
        let mut titles: BTreeMap<String, BTreeMap<usize, SongOn>> = BTreeMap::new();
        for (i, t) in catalog.track_records.iter().enumerate() {
            let Some(group) = track_group(i).filter(|&g| groups[g].genre != "Classical") else { continue };
            let title = t.title.trim();
            let key = normalize_song_key(title);
            if key.chars().count() < 2 || is_generic_title(title) {
                continue;
            }
            let on = titles.entry(key).or_default().entry(group).or_insert_with(|| SongOn {
                group,
                title: title.to_string(),
                track_ids: Vec::new(),
                performers: BTreeSet::new(),
                performer_text: t.artist.trim().to_string(),
                writers: BTreeSet::new(),
            });
            on.track_ids.push(t.id.clone());
            on.performers.extend(names.split(&t.artist).iter().chain([&t.artist]).filter(|n| is_person(n)).map(|n| names.key(n)));
            on.writers.extend(writers.get(&i).into_iter().flatten().cloned());
        }
        let mut songs_on = vec![Vec::new(); groups.len()];
        let mut songs = Vec::new();
        for on in titles.into_values().filter(|on| on.len() > 1) {
            let on: Vec<SongOn> = on.into_values().collect();
            let mut count: HashMap<&String, usize> = HashMap::new();
            for w in on.iter().flat_map(|s| &s.writers) {
                *count.entry(w).or_insert(0) += 1;
            }
            let agreed: BTreeSet<String> = count.into_iter().filter(|(_, n)| *n >= 2).map(|(w, _)| w.clone()).collect();
            let told = on.iter().filter(|s| !s.writers.is_empty()).count();
            let fitting = on.iter().filter(|s| !s.writers.is_disjoint(&agreed)).count();
            let settled = told >= 2 && fitting * 4 >= told * 3;
            for (at, s) in on.iter().enumerate() {
                songs_on[s.group].push((songs.len(), at));
            }
            songs.push(Song {
                title: on[0].title.clone(),
                telling: is_telling_title(&on[0].title),
                known_writers: if settled { agreed } else { BTreeSet::new() },
                disputed: told >= 2 && !settled,
                on,
            });
        }

        let mut by_label: BTreeMap<String, (String, BTreeSet<usize>)> = BTreeMap::new();
        for (key, label) in &sources.labels {
            if let Some(&group) = album_keys.get(key) {
                by_label.entry(label.to_lowercase()).or_insert_with(|| (label.clone(), BTreeSet::new())).1.insert(group);
            }
        }
        let mut labels_on = vec![Vec::new(); groups.len()];
        let mut labels = Vec::new();
        for (name, on) in by_label.into_values().filter(|(_, on)| on.len() > 1 && on.len() <= SMALL_LABEL) {
            for &group in &on {
                labels_on[group].push(labels.len());
            }
            labels.push((name, on.into_iter().collect()));
        }
        Self { groups, group_of, people, songs, labels, people_on, songs_on, labels_on }
    }

    /// Tracks of two albums with the same song by different performers, and whether the writers agree.
    pub(crate) fn songs_by_others(&self) -> impl Iterator<Item = (&[String], &[String], bool)> {
        self.songs.iter().flat_map(|song| {
            song.on.iter().enumerate().flat_map(move |(i, a)| {
                song.on[i + 1..].iter().filter_map(move |b| {
                    if a.performers.is_empty() || b.performers.is_empty() || !a.performers.is_disjoint(&b.performers) {
                        return None;
                    }
                    let sure = match song.same(a, b) {
                        SameSong::ByWriters => true,
                        SameSong::ByTitle if song.title_is_enough() => false,
                        _ => return None,
                    };
                    Some((a.track_ids.as_slice(), b.track_ids.as_slice(), sure))
                })
            })
        })
    }

    fn person_reason(&self, id: usize, here: &Part, there: &Part, src: &Group, cand: &Group, key_is_here: bool, key_is_there: bool) -> Option<RelationReason> {
        let person = &self.people[id];
        if key_is_here && key_is_there {
            return None; // The same artist has a list of their own
        }
        if person.uncertain && src.language.fit(cand.language) != crate::links::LanguageFit::Same {
            return None;
        }
        let common = here.roles & there.roles;
        let mut points = ROLES
            .iter()
            .filter(|(_, bit, _)| common & bit != 0)
            .map(|(_, bit, p)| if (here.minor | there.minor) & bit != 0 { p / 2.0 } else { *p })
            .fold(0.0, f32::max);
        let worked = |part: &Part| part.roles & !ARTIST != 0;
        let kind = if (key_is_here && worked(there)) || (key_is_there && worked(here)) {
            points = points.max(30.0);
            RelationKind::Crossover
        } else if key_is_here || key_is_there {
            points = 24.0;
            RelationKind::Guest
        } else {
            points = points.max(10.0);
            RelationKind::People
        };
        points *= rarity(person.on.len()) * if person.classical { 0.35 } else { 1.0 } * if person.uncertain { 0.5 } else { 1.0 };
        let same_role = kind == RelationKind::People && common != 0;
        let roles = |part: &Part| if same_role { common } else { part.roles };
        let songs = |part: &Part| {
            let mut out: Vec<String> = Vec::new();
            for (role, title) in &part.songs {
                if roles(part) & role != 0 && !out.contains(title) && out.len() < 3 {
                    out.push(title.clone());
                }
            }
            out
        };
        Some(RelationReason {
            id: format!("p{id}"),
            kind,
            group: if kind == RelationKind::People && roles(here) == ENGINEER { "engineer" } else { "people" },
            name: person.name.clone(),
            verified: !person.uncertain,
            is_own_artist: key_is_here,
            roles_here: role_names(roles(here)),
            roles_there: role_names(roles(there)),
            songs_here: songs(here),
            songs_there: songs(there),
            albums: person.on.len(),
            points,
        })
    }

    /// Every album that shares something with this one, the closest first.
    fn related(&self, src_at: usize, options: &RelationOptions) -> Vec<Related> {
        let src = &self.groups[src_at];
        let mut found: BTreeMap<usize, Vec<(RelationReason, bool)>> = BTreeMap::new();
        for &(id, at) in &self.people_on[src_at] {
            let person = &self.people[id];
            let is_artist_of = |g: &Group| g.artists.contains(&person.key);
            let here_main = is_artist_of(src);
            for (group, part) in person.on.iter().filter(|(g, _)| *g != src_at) {
                let cand = &self.groups[*group];
                if let Some(reason) = self.person_reason(id, &person.on[at].1, part, src, cand, here_main, is_artist_of(cand)) {
                    found.entry(*group).or_default().push((reason, true));
                }
            }
        }
        for &(id, at) in &self.songs_on[src_at] {
            let song = &self.songs[id];
            let here = &song.on[at];
            for there in song.on.iter().filter(|s| s.group != src_at) {
                if here.performers.is_empty() || there.performers.is_empty() {
                    continue;
                }
                let same_performer = !here.performers.is_disjoint(&there.performers);
                let verdict = song.same(here, there);
                if !same_performer && verdict == SameSong::No {
                    continue;
                }
                let sure = same_performer || verdict == SameSong::ByWriters;
                let points = match (same_performer, sure) {
                    (true, _) => 3.0,
                    (_, true) => 22.0 * rarity(song.on.len()),
                    _ => 14.0 * rarity(song.on.len()),
                };
                let reason = RelationReason {
                    id: format!("s{id}"),
                    kind: if same_performer { RelationKind::Recording } else { RelationKind::Song },
                    group: "song",
                    name: song.title.clone(),
                    verified: sure,
                    is_own_artist: false,
                    roles_here: Vec::new(),
                    roles_there: Vec::new(),
                    songs_here: Vec::new(),
                    songs_there: Vec::new(),
                    albums: song.on.len(),
                    points,
                };
                found.entry(there.group).or_default().push((reason, sure || song.title_is_enough()));
            }
        }
        for &id in &self.labels_on[src_at] {
            let (name, on) = &self.labels[id];
            for &group in on.iter().filter(|g| **g != src_at) {
                let reason = RelationReason {
                    id: format!("l{id}"),
                    kind: RelationKind::Label,
                    group: "label",
                    name: name.clone(),
                    verified: true,
                    is_own_artist: false,
                    roles_here: Vec::new(),
                    roles_there: Vec::new(),
                    songs_here: Vec::new(),
                    songs_there: Vec::new(),
                    albums: on.len(),
                    points: 8.0,
                };
                found.entry(group).or_default().push((reason, true));
            }
        }

        let mut out: Vec<Related> = Vec::new();
        for (group, reasons) in found {
            let cand = &self.groups[group];
            if !src.artists.is_disjoint(&cand.artists) {
                continue;
            }
            let count = |kind: RelationKind| reasons.iter().filter(|(r, _)| r.kind == kind).count();
            let recordings = count(RelationKind::Recording);
            // Mostly the same recordings: another edition of the same album
            if recordings >= 3 && recordings * 2 >= src.tracks.min(cand.tracks) {
                continue;
            }
            let several_songs = count(RelationKind::Song) >= 2;
            let mut reasons: Vec<RelationReason> = reasons
                .into_iter()
                .filter(|(r, enough)| (*enough || several_songs) && (r.kind != RelationKind::Recording || recordings >= 2))
                .map(|(r, _)| r)
                .filter(|r| (r.verified || !options.verified_only) && !options.without.iter().any(|w| w == r.group))
                .collect();
            if reasons.is_empty() {
                continue;
            }
            reasons.sort_by(|a, b| b.points.total_cmp(&a.points).then_with(|| a.name.cmp(&b.name)));
            let mut score = total(reasons.iter().map(|r| r.points));
            // Anybody can appear on a sampler
            if cand.artists.is_empty() && !src.artists.is_empty() {
                score *= 0.7;
            }
            // Style and time only tell apart what is related anyway
            if src.genre == cand.genre && !matches!(src.genre.as_str(), "" | "Various" | crate::genre::UNCLASSIFIED) {
                score += 1.5;
            }
            if src.year.zip(cand.year).is_some_and(|(a, b)| a > 0 && b > 0 && a.abs_diff(b) <= 3) {
                score += 1.5;
            }
            if score >= MIN_SCORE {
                out.push(Related { group, score, reasons });
            }
        }
        out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.group.cmp(&b.group)));
        out
    }

    fn describe(&self, catalog: &LibraryCatalog, album: usize) -> RelationAlbum {
        let a = &catalog.payload.albums[album];
        let (album_key, track_ids) = catalog.album_credit_lookup(album);
        RelationAlbum {
            album_key,
            album_id: a.id.clone(),
            album_title: a.title.clone(),
            album_artist: a.artist.clone(),
            year: a.year,
            cover_path: a.cover.clone(),
            is_tidal: a.is_tidal,
            tidal_album_id: a.tidal_id.clone(),
            track_ids,
        }
    }

    /// The album in the middle and the albums closest to it. `None` when the album has no name.
    pub fn graph(&self, catalog: &LibraryCatalog, album: usize, options: &RelationOptions) -> Option<RelationGraph> {
        let src_at = *self.group_of.get(&album)?;
        let related = self.related(src_at, options);
        let all = related.len();
        let mut per_artist: HashMap<&str, usize> = HashMap::new();
        let mut per_reason: HashMap<String, usize> = HashMap::new();
        let mut picked: Vec<Related> = Vec::new();
        for r in related {
            if picked.len() >= options.limit {
                break;
            }
            let artist = self.groups[r.group].artists.iter().next().map(String::as_str);
            let reason = per_reason.get(&r.reasons[0].id).copied().unwrap_or(0);
            if reason >= MAX_PER_REASON || artist.is_some_and(|a| per_artist.get(a).copied().unwrap_or(0) >= MAX_PER_ARTIST) {
                continue;
            }
            if let Some(artist) = artist {
                *per_artist.entry(artist).or_insert(0) += 1;
            }
            *per_reason.entry(r.reasons[0].id.clone()).or_insert(0) += 1;
            picked.push(r);
        }
        let place: HashMap<usize, usize> = picked.iter().enumerate().map(|(i, r)| (r.group, i)).collect();
        let mut links = Vec::new();
        for (i, r) in picked.iter().enumerate() {
            links.extend(self.related(r.group, options).iter().filter(|o| o.score >= 14.0).filter_map(|o| place.get(&o.group)).filter(|&&j| i < j).map(|&j| (i, j)));
        }
        let best = picked.first().map_or(1.0, |r| r.score);
        Some(RelationGraph {
            center: self.describe(catalog, album),
            nodes: picked
                .into_iter()
                .map(|mut r| RelationNode {
                    album: self.describe(catalog, self.groups[r.group].shown),
                    strength: (100.0 * r.score / best).round() as u32,
                    reason_count: r.reasons.len(),
                    reasons: {
                        r.reasons.truncate(MAX_REASONS);
                        r.reasons
                    },
                })
                .collect(),
            links,
            total: all,
        })
    }

    /// The songs of this album that other people recorded too, in the order of the album.
    /// `works` is what MusicBrainz knows (`other_recordings_of_album_works`).
    pub fn song_versions(&self, catalog: &LibraryCatalog, album: usize, works: Vec<WorkEntry>) -> Vec<SongVersions> {
        let own: Vec<&str> =
            catalog.payload.albums[album].track_indices.iter().map(|&t| catalog.track_records[t as usize].id.as_str()).collect();
        let mut found: Vec<(usize, SongVersions)> = Vec::new();
        if let Some(&src_at) = self.group_of.get(&album) {
            for &(id, at) in &self.songs_on[src_at] {
                let song = &self.songs[id];
                let here = &song.on[at];
                // The other discs of the set have pages of their own
                let Some(place) = own.iter().position(|t| here.track_ids.iter().any(|h| h == t)) else { continue };
                let mut versions: Vec<SongVersion> = Vec::new();
                for there in song.on.iter().filter(|s| s.group != src_at) {
                    if here.performers.is_empty() || there.performers.is_empty() || !here.performers.is_disjoint(&there.performers) {
                        continue;
                    }
                    let verified = match song.same(here, there) {
                        SameSong::ByWriters => true,
                        SameSong::ByTitle if song.title_is_enough() => false,
                        _ => continue,
                    };
                    let Some(t) = there.track_ids.iter().find_map(|id| catalog.track_records.iter().position(|t| t.id == *id)) else { continue };
                    let mut album = self.describe(catalog, catalog.track_to_album_index[t] as usize);
                    album.track_ids = there.track_ids.clone();
                    versions.push(SongVersion { album, performer: there.performer_text.clone(), verified });
                }
                if !versions.is_empty() {
                    let title = catalog.track_records.iter().find(|t| t.id == own[place]).map_or_else(|| here.title.clone(), |t| t.title.trim().to_string());
                    found.push((place, SongVersions { title, composer: String::new(), versions }));
                }
            }
        }
        for work in works {
            let versions: Vec<SongVersion> = work
                .recordings
                .iter()
                .filter_map(|r| {
                    let t = catalog.track_records.iter().position(|t| r.track_ids.contains(&t.id))?;
                    let mut album = self.describe(catalog, catalog.track_to_album_index[t] as usize);
                    album.track_ids = r.track_ids.clone();
                    let performer = if r.performers.is_empty() { r.album_artist.clone() } else { r.performers.join("、") };
                    Some(SongVersion { album, performer, verified: true })
                })
                .collect();
            let same_album = |a: &SongVersion, b: &SongVersion| a.album.track_ids.iter().any(|t| b.album.track_ids.contains(t));
            let key = normalize_song_key(&work.title);
            match found.iter_mut().find(|(_, s)| normalize_song_key(&s.title) == key || s.versions.iter().any(|v| versions.iter().any(|w| same_album(v, w)))) {
                Some((_, song)) => {
                    for w in versions {
                        match song.versions.iter_mut().find(|v| same_album(v, &w)) {
                            Some(v) => v.verified = true,
                            None => song.versions.push(w),
                        }
                    }
                }
                None if !versions.is_empty() => found.push((usize::MAX, SongVersions { title: work.title, composer: work.composer, versions })),
                None => {}
            }
        }
        found.sort_by_key(|(place, _)| *place);
        found
            .into_iter()
            .map(|(_, mut s)| {
                s.versions.sort_by_key(|v| (!v.verified, v.album.year.unwrap_or(u32::MAX)));
                s
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::TrackRecord;
    use serde_json::json;

    struct Shelf {
        tracks: Vec<TrackRecord>,
        sources: RelationSources,
    }

    impl Shelf {
        fn new() -> Self {
            Self { tracks: Vec::new(), sources: RelationSources::default() }
        }

        fn album(&mut self, album: &str, artist: &str, songs: &[&str]) -> &mut Self {
            for (n, title) in songs.iter().enumerate() {
                self.tracks.push(TrackRecord::from_json_value(&json!({
                    "id": format!("{album}-{n}"), "path": format!("D:/Music/{artist}/{album}/{n}.flac"), "title": title,
                    "artist": artist, "albumArtist": artist, "album": album, "genre": "Jazz", "year": 1990, "duration": 200.0
                })));
            }
            self
        }

        fn credit(&mut self, album: &str, song: usize, name: &str, role: &str) -> &mut Self {
            self.sources.credits.push(CreditRecord {
                track_id: format!("{album}-{song}"),
                album_key: String::new(),
                person_name: name.into(),
                person_norm: name.to_lowercase(),
                role: role.into(),
                role_raw: String::new(),
                source: "local_tag".into(),
                updated_at: 0,
            });
            self
        }

        fn index(&mut self) -> (LibraryCatalog, RelationIndex) {
            let catalog = LibraryCatalog::build_from_tracks(&mut self.tracks);
            let index = RelationIndex::build(&catalog, &self.sources);
            (catalog, index)
        }

        fn versions(&mut self, album: &str) -> Vec<(String, Vec<(String, bool)>)> {
            let (catalog, index) = self.index();
            index
                .song_versions(&catalog, at(&catalog, album), Vec::new())
                .into_iter()
                .map(|s| (s.title, s.versions.into_iter().map(|v| (v.performer, v.verified)).collect()))
                .collect()
        }

        fn graph(&mut self, album: &str, options: &RelationOptions) -> RelationGraph {
            let (catalog, index) = self.index();
            index.graph(&catalog, at(&catalog, album), options).unwrap()
        }
    }

    fn at(catalog: &LibraryCatalog, title: &str) -> usize {
        catalog.payload.albums.iter().position(|a| a.title == title).unwrap()
    }

    fn titles(graph: &RelationGraph) -> Vec<&str> {
        graph.nodes.iter().map(|n| n.album.album_title.as_str()).collect()
    }

    #[test]
    fn test_song_versions_are_by_somebody_else() {
        let mut shelf = Shelf::new();
        shelf
            .album("One", "Ann Lee", &["Track 01", "Smoke Gets In Your Eyes", "Home", "The Way We Were"])
            .album("Two", "Bob Ray", &["Smoke Gets in Your Eyes (Live)", "Home", "Track 01"])
            .album("Three", "Ann Lee", &["Smoke Gets In Your Eyes"])
            .album("Four", "Cid Fox", &["The Way We Were"]);
        // "Home" is too short to go by, "Three" is the same singer
        assert_eq!(
            shelf.versions("One"),
            [
                ("Smoke Gets In Your Eyes".to_string(), vec![("Bob Ray".to_string(), false)]),
                ("The Way We Were".to_string(), vec![("Cid Fox".to_string(), false)]),
            ]
        );

        // The same writer proves the short title, another writer disproves the long one
        shelf
            .credit("One", 2, "Diana Ross", "composer")
            .credit("Two", 1, "Diana Ross", "composer")
            .credit("One", 3, "Marvin Hamlisch", "composer")
            .credit("Four", 0, "Eve Gray", "composer");
        assert_eq!(
            shelf.versions("One"),
            [
                ("Smoke Gets In Your Eyes".to_string(), vec![("Bob Ray".to_string(), false)]),
                ("Home".to_string(), vec![("Bob Ray".to_string(), true)]),
            ]
        );
    }

    #[test]
    fn test_graph_explains_people_and_leaves_the_artist_out() {
        let mut shelf = Shelf::new();
        shelf
            .album("Source", "Ann Lee", &["Aa", "Bb"])
            .album("Source CD2", "Ann Lee", &["Cc"])
            .album("Own", "Ann Lee", &["Dd"])
            .album("Produced", "Bob Ray", &["Ee", "Ff"])
            .album("Written", "Cid Fox", &["Gg"])
            .album("Mixed", "Dan Poe", &["Hh"])
            .album("Nothing", "Eve Gray", &["Ii"])
            .credit("Source", 0, "Gus Hill", "producer")
            .credit("Own", 0, "Gus Hill", "producer")
            .credit("Produced", 1, "Gus Hill", "producer")
            .credit("Written", 0, "Ann Lee", "composer")
            .credit("Source", 1, "Hal Moon", "engineer")
            .credit("Mixed", 0, "Hal Moon", "engineer")
            .credit("Source", 1, "Traditional", "composer")
            .credit("Nothing", 0, "Traditional", "composer");
        let graph = shelf.graph("Source", &RelationOptions::default());
        assert_eq!(titles(&graph), ["Written", "Produced", "Mixed"]);
        assert_eq!(graph.nodes[0].strength, 100);
        let written = &graph.nodes[0].reasons[0];
        assert_eq!((written.kind, written.is_own_artist), (RelationKind::Crossover, true));
        assert_eq!(written.roles_there, ["composer"]);
        let produced = &graph.nodes[1].reasons[0];
        assert_eq!((produced.kind, produced.name.as_str()), (RelationKind::People, "Gus Hill"));
        assert_eq!((produced.songs_here.as_slice(), produced.songs_there.as_slice()), (&["Aa".to_string()][..], &["Ff".to_string()][..]));

        let without = RelationOptions { without: vec!["engineer".into()], ..Default::default() };
        assert_eq!(titles(&shelf.graph("Source", &without)), ["Written", "Produced"]);
        let few = shelf.graph("Source", &RelationOptions { limit: 1, ..Default::default() });
        assert_eq!((few.nodes.len(), few.total), (1, 3));
    }

    #[test]
    fn test_graph_of_an_album_outside_the_library() {
        let mut shelf = Shelf::new();
        shelf
            .album("Written", "Bob Ray", &["Aa"])
            .album("Twin", "Cid Fox", &["Bb"])
            .credit("Written", 0, "Ann Lee", "composer");
        let library = LibraryCatalog::build_from_tracks(&mut shelf.tracks);
        // "Twin" by Cid Fox is not the album asked for
        assert_eq!(library.find_same_album("tidal_album_7", "Twin", "Ann Lee"), None);
        assert_eq!(library.find_same_album("", "twin", "cid fox"), Some(at(&library, "Twin")));

        let track = json!({ "id": "tidal_70", "title": "Cc", "artist": "Ann Lee", "albumArtist": "Ann Lee", "album": "Twin", "isTidal": true, "tidalId": "70", "tidalAlbumId": "7" });
        let catalog = library.with_visitor(vec![TrackRecord::from_json_value(&track)]);
        let album = catalog.find_same_album("tidal_album_7", "Twin", "Ann Lee").unwrap();
        let index = RelationIndex::build(&catalog, &shelf.sources);
        assert_eq!(titles(&index.graph(&catalog, album, &RelationOptions::default()).unwrap()), ["Written"]);
        assert_eq!(library.payload.albums.len(), 2);
    }

    #[test]
    fn test_graph_doubts_single_names_and_titles() {
        let mut shelf = Shelf::new();
        shelf
            .album("Source", "Ann Lee", &["Moon Over The River", "Bb"])
            .album("Same name", "Bob Ray", &["Cc"])
            .album("Same name in Chinese", "王小明", &["天黑黑"])
            .album("Same title", "Cid Fox", &["Moon Over The River"])
            .credit("Source", 1, "Taku", "producer")
            .credit("Same name", 0, "Taku", "producer")
            .credit("Same name in Chinese", 0, "Taku", "producer");
        let graph = shelf.graph("Source", &RelationOptions::default());
        assert_eq!(titles(&graph), ["Same title", "Same name"]);
        assert!(graph.nodes.iter().all(|n| !n.reasons[0].verified));
        assert!(shelf.graph("Source", &RelationOptions { verified_only: true, ..Default::default() }).nodes.is_empty());
    }

    #[test]
    fn test_other_spellings_are_one_person() {
        let mut shelf = Shelf::new();
        shelf
            .album("Source", "Ann Lee", &["Aa"])
            .album("Kanji", "Bob Ray", &["Bb"])
            .credit("Source", 0, "Koji Tamaki", "composer")
            .credit("Kanji", 0, "玉置浩二", "composer");
        assert!(shelf.graph("Source", &RelationOptions::default()).nodes.is_empty());
        for name in ["Koji Tamaki", "玉置浩二"] {
            shelf.sources.name_owners.insert(person_match_key(name), HashSet::from(["id".to_string()]));
        }
        assert_eq!(titles(&shelf.graph("Source", &RelationOptions::default())), ["Kanji"]);
    }

    #[test]
    fn test_band_members_named_in_a_band_are_nobody() {
        let mut shelf = Shelf::new();
        shelf
            .album("Source", "Peter, Paul & Mary", &["Aa", "Bb"])
            .album("Source 2", "Peter, Paul & Mary", &["Aa"])
            .album("Sampler", "Tom Paul; Mary; Vera Lynn", &["Cc"])
            .album("Duets", "Vera Lynn & Bob Ray", &["Dd"])
            .album("Vera", "Vera Lynn", &["Ee"]);
        // "Mary" stands alone nowhere
        assert!(shelf.graph("Source", &RelationOptions::default()).nodes.is_empty());
        assert!(shelf.graph("Vera", &RelationOptions::default()).nodes.is_empty());
    }

    #[test]
    fn test_works_from_musicbrainz_join_the_same_song() {
        let mut shelf = Shelf::new();
        shelf
            .album("One", "Ann Lee", &["Home", "Autumn Leaves"])
            .album("Two", "Bob Ray", &["Home"])
            .album("Three", "Cid Fox", &["Les feuilles mortes"]);
        let recording = |album: &str| crate::identity::WorkRecording { track_ids: vec![format!("{album}-0")], ..Default::default() };
        let work = |title: &str, album: &str| WorkEntry {
            work_id: title.into(),
            title: title.into(),
            composer: "Joseph Kosma".into(),
            recordings: vec![recording(album)],
        };
        let (catalog, index) = shelf.index();
        let songs = index.song_versions(&catalog, at(&catalog, "One"), vec![work("Les feuilles mortes", "Three"), work("Home", "Two")]);
        let found: Vec<(&str, &str, bool)> =
            songs.iter().map(|s| (s.title.as_str(), s.versions[0].album.album_title.as_str(), s.versions[0].verified)).collect();
        assert_eq!(found, [("Les feuilles mortes", "Three", true), ("Home", "Two", true)]);
    }

    #[test]
    fn test_generic_titles() {
        for title in ["Track 01", "II. Adagio", "Intro", "12", "音軌 03", "Allegro", "-Track10", "某首歌 (伴奏)"] {
            assert!(is_generic_title(title), "{title}");
        }
        for title in ["Vincent", "Introducing You", "Illusion", "1994", "月亮代表我的心", "Tracks of My Tears"] {
            assert_eq!(is_generic_title(title), title == "1994", "{title}");
        }
    }
}
