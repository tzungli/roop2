//! Who worked with whom, judged song by song: people are related when they took part in the same
//! recording, not when they only appear on the same album. Singers who recorded the same song apart
//! from each other are a kind of their own. Feeds the relation map on the artist page.
//!
//! Everything is worked out from what the library already knows; nothing is stored.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::analytics::normalize_song_key;
use crate::catalog::{is_unknown_artist_label, LibraryCatalog};
use crate::credits::{canonical_album_key, is_publisher_role, person_match_key};
use crate::db::LibraryDatabase;
use crate::explore::{is_telling_name, ArtistChoice, ArtistRelation, NS_EXPLORE, NS_EXPLORE_PICKED};
use crate::genre_class::{genre_artists, is_composer_of_classical};
use crate::han_fold::fold_han;
use crate::links::{edition_key, is_not_a_person};
use crate::relations::{is_company, is_han_or_kana, is_minor_part, is_single_word, RelationIndex, RelationSources};

const ARTIST: u8 = 1;
const COMPOSER: u8 = 2;
const LYRICIST: u8 = 4;
const PRODUCER: u8 = 8;
const ARRANGER: u8 = 16;
const MUSICIAN: u8 = 32;
const WRITE: u8 = COMPOSER | LYRICIST;
const MAKE: u8 = PRODUCER | ARRANGER;
/// Engineers are left out: they connect nearly everybody with everybody.
const ROLES: [(&str, u8); 6] = [
    ("artist", ARTIST),
    ("composer", COMPOSER),
    ("lyricist", LYRICIST),
    ("producer", PRODUCER),
    ("arranger", ARRANGER),
    ("musician", MUSICIAN),
];
/// Songs named for each reason; the count tells how many there are.
const SONGS_NAMED: usize = 5;
/// One person must not fill the outer ring.
const FAR_PER_PERSON: usize = 3;
/// Seats kept for artists who only recorded the same songs; more when there are free ones.
const COVER_SEATS: usize = 3;
/// "Tracy Huang" and "黃鶯鶯": with this many songs in common, a name in Latin letters and one in
/// Chinese or Japanese are most likely one person whose spellings nobody has joined yet.
const SAME_PERSON_SONGS: usize = 5;
/// Marks a credit that names an album and not the song.
const WHOLE_ALBUM: u32 = 1 << 31;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TieKind {
    Write,
    Make,
    Perform,
    Member,
    /// Recorded the same song, but not together.
    Cover,
}

impl TieKind {
    const SONGS: [TieKind; 4] = [TieKind::Write, TieKind::Make, TieKind::Perform, TieKind::Cover];

    fn name(self) -> &'static str {
        match self {
            TieKind::Write => "write",
            TieKind::Make => "make",
            TieKind::Perform => "perform",
            TieKind::Member => "member",
            TieKind::Cover => "cover",
        }
    }
}

/// What one person did for the other; "my" is the person in the middle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TieHow {
    PerformedTogether,
    SangTheirSongs,
    SangMySongs,
    TheyMade,
    IMade,
    TheyPlayed,
    IPlayed,
    WroteTogether,
    MadeTogether,
    PlayedTogether,
    RecordedToo,
}

impl TieHow {
    /// The roles that tell about it are those of the person in the middle.
    fn is_mine(self) -> bool {
        matches!(self, TieHow::SangMySongs | TieHow::IMade | TieHow::IPlayed)
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TieSong {
    /// Empty when the credits only name the album.
    pub track_id: String,
    /// Empty when the credits only name the album.
    pub title: String,
    pub album: String,
    pub year: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TieReason {
    pub kind: TieKind,
    pub how: TieHow,
    pub roles: Vec<&'static str>,
    /// Instruments and voices as the credits name them, the most frequent first.
    pub parts: Vec<String>,
    pub songs: usize,
    /// Albums whose credits do not say which song.
    pub albums: usize,
    /// `Cover`: the writers agree, not only the titles.
    pub verified: bool,
    pub examples: Vec<TieSong>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MapPerson {
    pub name: String,
    /// Every other spelling, the most frequent first.
    pub other_names: Vec<String>,
    /// The spelling whose artist page lists the albums.
    pub page: String,
    pub albums: usize,
    /// One word, or a name that several known artists have.
    pub uncertain: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TieStrand {
    pub kind: TieKind,
    pub count: usize,
    pub verified: bool,
}

/// What the other person is to the one in the middle, from MusicBrainz.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MapMember {
    pub group: String,
    pub years: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MapNode {
    #[serde(flatten)]
    pub person: MapPerson,
    /// 100 for the closest person on the map.
    pub strength: u32,
    pub main: TieKind,
    pub strands: Vec<TieStrand>,
    pub songs: usize,
    pub whole_albums: usize,
    pub member: Option<MapMember>,
    pub reasons: Vec<TieReason>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MapVia {
    /// Position in `nodes`.
    pub node: usize,
    pub kind: TieKind,
    pub member: Option<MapMember>,
    pub reasons: Vec<TieReason>,
}

/// An artist of the library who never worked with the one in the middle, only with the people around.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MapFar {
    #[serde(flatten)]
    pub person: MapPerson,
    pub via: Vec<MapVia>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistMap {
    pub center: MapPerson,
    pub nodes: Vec<MapNode>,
    pub far: Vec<MapFar>,
    /// Pairs of `nodes` that worked with each other as well.
    pub links: Vec<(usize, usize)>,
    /// All related people, also those that do not fit on the map.
    pub total: usize,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ArtistMapOptions {
    /// Kinds of ties to leave out: `write`, `make`, `perform`, `member`, `cover`.
    pub without: Vec<String>,
    pub verified_only: bool,
    pub limit: usize,
    /// How many artists in the outer ring.
    pub far: usize,
}

impl Default for ArtistMapOptions {
    fn default() -> Self {
        Self { without: Vec::new(), verified_only: false, limit: 14, far: 7 }
    }
}

impl LibraryDatabase {
    /// Band members and the like, from answers MusicBrainz already gave ("explore beyond the
    /// library"): the match key of a name or `mb:<id>`, and what the other one is to it.
    pub(crate) fn known_artist_ties(&self) -> ArtistTies {
        let mut out = ArtistTies::default();
        for (key, raw) in self.kv_cache_get_all(NS_EXPLORE).unwrap_or_default() {
            if let Some(id) = key.strip_prefix("relations:") {
                if let Ok((_, relations)) = serde_json::from_str::<(u64, Vec<ArtistRelation>)>(&raw) {
                    out.ties.extend(relations.into_iter().map(|r| (id.to_string(), r)));
                }
            } else if let Some(name) = key.strip_prefix("name:") {
                // One answer only: the page takes that artist too
                if let Ok((_, choices)) = serde_json::from_str::<(u64, Vec<ArtistChoice>)>(&raw) {
                    if let [only] = choices.as_slice() {
                        if is_telling_name(&only.name) {
                            out.called.push((name.to_string(), only.artist_id.clone()));
                        }
                    }
                }
            }
        }
        for (key, raw) in self.kv_cache_get_all(NS_EXPLORE_PICKED).unwrap_or_default() {
            if let Ok(picked) = serde_json::from_str::<ArtistChoice>(&raw) {
                out.called.push((key, picked.artist_id));
            }
        }
        out.ties.sort_by(|a, b| (&a.0, &a.1.artist_id).cmp(&(&b.0, &b.1.artist_id)));
        out
    }

    /// Changes whenever `artist_relation_sources` does.
    pub fn artist_ties_stamp(&self) -> String {
        let credits = self.credits_stamp();
        let conn = self.conn.lock().unwrap();
        let answers = conn.query_row(
            "SELECT COUNT(*) || ':' || COALESCE(MAX(updated_at), 0) FROM metadata_kv_cache
             WHERE namespace = ?2 OR (namespace = ?1 AND (entry_key LIKE 'relations:%' OR entry_key LIKE 'name:%'))",
            [NS_EXPLORE, NS_EXPLORE_PICKED],
            |r| r.get::<_, String>(0),
        );
        format!("{credits}|{}", answers.unwrap_or_default())
    }

    pub fn artist_relation_sources(&self) -> Result<(RelationSources, ArtistTies)> {
        Ok((self.relation_sources()?, self.known_artist_ties()))
    }
}

#[derive(Default)]
pub struct ArtistTies {
    /// Artist id and the other person.
    pub ties: Vec<(String, ArtistRelation)>,
    /// Match key of a name and the artist it stands for.
    pub called: Vec<(String, String)>,
}

// ---------- names ----------

fn name_key(name: &str) -> String {
    fold_han(&person_match_key(name))
}

const JOINERS: [&str; 7] = [" feat. ", " feat ", " ft. ", " ft ", " featuring ", " with ", " vs. "];

/// "Piano", "Main Artist": a role in the place of a name.
fn is_role_word(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    let word = lower.split(" - ").next().unwrap_or("").trim();
    const WORDS: [&str; 48] = [
        "main artist", "associated performer", "recording producer", "recording engineer", "recording", "composer", "producer", "lyricist",
        "orchestra", "organ", "soprano", "alto", "tenor", "bass", "clarinet", "oboe", "piano", "violin", "viola", "cello", "guitar", "flute",
        "chorus", "choir", "conductor", "vocal", "vocals", "performer", "performers", "artist", "strings", "original", "not applicable",
        "no artist", "n/a", "none", "null", "undefined", "classical", "soundtrack", "original soundtrack", "jvc", "演歌", "華語群星",
        "未知歌手", "未知演出者", "日本男歌手", "日本女歌手",
    ];
    WORDS.contains(&word)
        || lower.contains("{{")
        || lower.starts_with("選自")
        || lower.contains("51ape")
        || ["traditional", "studio musician", "warner music", "sony music", "universal music", " productions", " ltd", " inc."].iter().any(|w| lower.contains(w))
        || lower.ends_with(")records")
}

/// Composers of old who `is_composer_of_classical` does not know; ensembles named after them are fine.
fn is_old_composer(name: &str) -> bool {
    if is_composer_of_classical(name) {
        return true;
    }
    let lower = name.to_lowercase();
    ![ "orchest", "ensemble", "choir", "quartet", "trio", "collegium", "akademie", "solisten"].iter().any(|w| lower.contains(w))
        && [
            "richard strauss", "johann strauss", "tartini", "sarasate", "ketelbey", "monteverdi", "villa-lobos", "vaughan williams", "massenet",
            "wieniawski", "kreisler", "donizetti", "bellini", "gounod", "bizet", "offenbach", "de falla", "albéniz", "albeniz", "granados",
            "telemann", "corelli", "purcell", "scarlatti", "couperin", "rameau", "boccherini", "pachelbel", "janáček", "kodály", "poulenc",
            "messiaen", "scriabin", "borodin", "glazunov", "gustav holst", "benjamin britten", "samuel barber", "aaron copland", "respighi",
            "carl nielsen", "max bruch", "césar franck", "lehár", "von suppé",
        ]
        .iter()
        .any(|w| lower.contains(w))
}

/// "Glenn Gould (piano)" is about Glenn Gould.
fn without_part(name: &str) -> String {
    const PARTS: [&str; 15] =
        ["piano", "violin", "cello", "viola", "guitar", "vocal", "conductor", "flute", "organ", "harp", "soprano", "tenor", "bass", "drums", "live"];
    if let Some(at) = name.find(['(', '（', '[']) {
        let inside = name[at..].trim_start_matches(['(', '（', '[']).to_lowercase();
        if at > 0 && PARTS.iter().any(|p| inside.starts_with(p)) {
            return name[..at].trim().to_string();
        }
    }
    name.trim().to_string()
}

/// "孫燕姿 (Yanzi Sun)" and "Faye Wong 王菲": the same person twice.
pub(crate) fn two_spellings(name: &str) -> Option<(String, String)> {
    let is_wide = |c: char| is_han_or_kana(c) || matches!(c, '·' | '・');
    let trim = |s: &str| s.trim_matches(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '（' | '）')).to_string();
    let first = name.chars().next()?;
    let turn = if is_wide(first) { name.find(|c| !is_wide(c))? } else { name.find(is_wide)? };
    let (a, b) = (trim(&name[..turn]), trim(&name[turn..]));
    let (wide, latin) = if is_wide(first) { (a, b) } else { (b, a) };
    let wide_len = wide.chars().filter(|c| !c.is_whitespace()).count();
    let in_brackets = name.contains(['(', '（']);
    let is_latin = latin.starts_with(|c: char| c.is_ascii_alphabetic()) && latin.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '\'' | '-'));
    ((2..=8).contains(&wide_len)
        && wide.chars().all(|c| is_wide(c) || (in_brackets && c == ' '))
        && is_latin
        && latin.len() <= 29
        && (in_brackets || (latin.contains(' ') && latin.len() >= 5)))
        .then_some((wide, latin))
}

/// "Utada Hikaru" and "Hikaru Utada", "Olivia" and "Olivia Ong", a singer and the band named after
/// them: too close to say that somebody else recorded the song.
fn is_much_alike(a: &str, b: &str) -> bool {
    let words = |name: &str| -> BTreeSet<String> { name.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect() };
    let (a, b) = (words(a), words(b));
    a.is_subset(&b) || b.is_subset(&a)
}

/// Finds out which spellings are the same person.
#[derive(Default)]
struct Names {
    at: HashMap<String, usize>,
    parent: Vec<usize>,
    /// Folded name → artists that use it.
    owners: HashMap<String, HashSet<String>>,
}

impl Names {
    fn slot(&mut self, key: &str) -> usize {
        if let Some(&i) = self.at.get(key) {
            return i;
        }
        self.parent.push(self.parent.len());
        self.at.insert(key.to_string(), self.parent.len() - 1);
        self.parent.len() - 1
    }

    fn root(&self, mut i: usize) -> usize {
        while self.parent[i] != i {
            i = self.parent[i];
        }
        i
    }

    fn join(&mut self, a: &str, b: &str) {
        let (a, b) = (self.slot(a), self.slot(b));
        let (a, b) = (self.root(a), self.root(b));
        self.parent[b] = a;
    }

    /// Who this name stands for.
    fn who(&mut self, name: &str) -> usize {
        let slot = self.slot(&name_key(&without_part(name)));
        self.root(slot)
    }

    fn is_shared(&self, name: &str) -> bool {
        self.owners.get(&name_key(name)).is_some_and(|o| o.len() > 1)
    }

    fn is_known(&self, name: &str) -> bool {
        self.owners.contains_key(&name_key(name))
    }
}

/// Takes "A & B" apart, but keeps "Simon & Garfunkel" and "Peter, Paul & Mary".
struct Splitter {
    /// Single words that are the whole artist of a track or an album somewhere.
    alone: HashSet<String>,
    /// Every whole artist name.
    whole: HashSet<String>,
    /// Pairs joined by "&" that only ever appear together, on several albums.
    duos: HashSet<(String, String)>,
}

impl Splitter {
    fn new(catalog: &LibraryCatalog) -> Self {
        let albums = &catalog.payload.albums;
        let all = || catalog.track_records.iter().map(|t| t.artist.trim()).chain(albums.iter().map(|a| a.artist.trim()));
        let mut times: HashMap<String, usize> = HashMap::new();
        let mut pairs: HashMap<(String, String), usize> = HashMap::new();
        for album in albums {
            let parts: Vec<String> = Self::by_and(&album.artist).iter().map(|p| name_key(p)).collect();
            for p in &parts {
                *times.entry(p.clone()).or_insert(0) += 1;
            }
            if let [a, b] = parts.as_slice() {
                *pairs.entry((a.clone(), b.clone())).or_insert(0) += 1;
            }
        }
        Self {
            alone: all().filter(|n| is_single_word(n)).map(str::to_lowercase).collect(),
            whole: all().collect::<HashSet<_>>().into_iter().map(name_key).collect(),
            duos: pairs.into_iter().filter(|((a, b), n)| *n >= 2 && times[a] == *n && times[b] == *n).map(|(pair, _)| pair).collect(),
        }
    }

    fn by_and(raw: &str) -> Vec<&str> {
        raw.split(['&', '＆', '+', '×']).map(str::trim).filter(|p| !p.is_empty()).collect()
    }

    fn split(&self, names: &Names, raw: &str) -> Vec<String> {
        let raw = without_part(raw);
        if raw.is_empty() || names.is_known(&raw) || (raw.contains('/') && raw.split('/').all(|p| p.chars().count() <= 3)) {
            return vec![raw]; // AC/DC
        }
        let mut text = raw.clone();
        for word in JOINERS {
            while let Some(at) = text.to_ascii_lowercase().find(word) {
                text.replace_range(at..at + word.len(), ";");
            }
        }
        // "Peter, Paul & Mary"
        if text.contains(['&', '＆']) && text.split_once(',').is_some_and(|(first, _)| is_single_word(first)) {
            return vec![raw];
        }
        let parts: Vec<&str> = text.split([',', ';', '/', '、', '／', '；']).map(str::trim).filter(|p| !p.is_empty()).collect();
        // "Tamaki, Koji"
        if let ([last, first], true) = (parts.as_slice(), text.contains(',')) {
            let turned = format!("{first} {last}");
            if self.whole.contains(&name_key(&turned)) {
                return vec![turned];
            }
        }
        let mut out: Vec<String> = Vec::new();
        for part in parts {
            let pieces = Self::by_and(part);
            let keep = pieces.len() < 2
                || names.is_known(part)
                || pieces.iter().any(|p| is_single_word(p) && !self.alone.contains(&p.to_lowercase()))
                || matches!(pieces.as_slice(), [a, b] if {
                    let lower = b.to_lowercase();
                    lower.starts_with("the ") || lower.starts_with("his ") || lower.starts_with("her ") || self.duos.contains(&(name_key(a), name_key(b)))
                });
            match keep {
                true => out.push(part.to_string()),
                false => out.extend(pieces.into_iter().map(str::to_string)),
            }
        }
        if out.is_empty() {
            out.push(raw);
        }
        out
    }
}

// ---------- index ----------

struct Crew {
    person: u32,
    roles: u8,
    /// Position in `parts`: what a musician played.
    part: u32,
}

struct Song {
    /// The same for every recording of a song; `WHOLE_ALBUM` and the album when no song is named.
    key: u32,
    track: Option<u32>,
    album: u32,
    crew: Vec<Crew>,
}

/// The same song on a track of somebody else.
struct Cover {
    person: u32,
    key: u32,
    track: u32,
    sure: bool,
}

pub struct ArtistIndex {
    people: Vec<MapPerson>,
    songs: Vec<Song>,
    parts: Vec<String>,
    songs_of: Vec<Vec<u32>>,
    members_of: Vec<Vec<(u32, MapMember)>>,
    covers_of: Vec<Vec<Cover>>,
    /// Name key → person; "A & B" stands for A.
    by_name: HashMap<String, u32>,
}

#[derive(Default)]
struct Way {
    /// Song key → track, when known, and album.
    songs: BTreeMap<u32, (Option<u32>, u32)>,
    roles: u8,
    parts: HashMap<u32, usize>,
}

#[derive(Default)]
struct Strand {
    weight: f32,
    songs: BTreeSet<u32>,
    ways: BTreeMap<TieHow, Way>,
    /// Only the titles match.
    doubtful: bool,
}

impl Strand {
    /// Many songs count more, but not in proportion.
    fn score(&self) -> f32 {
        self.weight * (1.0 + self.songs.len() as f32).log2()
    }
}

#[derive(Default)]
struct Tie {
    person: u32,
    strands: BTreeMap<TieKind, Strand>,
    member: Option<MapMember>,
}

impl Tie {
    /// The songs both worked on, or else those both recorded.
    fn songs(&self) -> BTreeSet<u32> {
        let cover_only = self.is_cover_only();
        self.strands.iter().filter(|(k, _)| cover_only || **k != TieKind::Cover).flat_map(|(_, s)| s.songs.iter().copied()).collect()
    }

    fn is_cover_only(&self) -> bool {
        self.member.is_none() && self.strands.keys().all(|k| *k == TieKind::Cover)
    }
}

fn member_score(member: &Option<MapMember>) -> f32 {
    match member {
        Some(m) if matches!(m.group.as_str(), "member" | "band" | "subgroup" | "collaboration") => 3.0,
        Some(_) => 1.0,
        None => 0.0,
    }
}

fn count_songs(keys: impl Iterator<Item = u32>) -> (usize, usize) {
    keys.fold((0, 0), |(songs, albums), k| if k & WHOLE_ALBUM == 0 { (songs + 1, albums) } else { (songs, albums + 1) })
}

/// What the roles of two people on one song mean, and how much.
fn meaning(mine: u8, theirs: u8, my_part_minor: bool, their_part_minor: bool) -> Vec<(TieKind, TieHow, f32)> {
    use TieHow::*;
    use TieKind::*;
    let (i_sing, they_sing) = (mine & ARTIST != 0, theirs & ARTIST != 0);
    let has = |roles: u8, bits: u8| roles & bits != 0;
    let mut out = Vec::new();
    match (i_sing, they_sing) {
        (true, true) => {
            out.push((Perform, PerformedTogether, 1.3));
            if has(theirs, WRITE) && !has(mine, WRITE) {
                out.push((Write, SangTheirSongs, 0.6));
            }
            if has(mine, WRITE) && !has(theirs, WRITE) {
                out.push((Write, SangMySongs, 0.6));
            }
        }
        (true, false) => {
            if has(theirs, WRITE) {
                out.push((Write, SangTheirSongs, 1.0));
            }
            if has(theirs, MUSICIAN) {
                out.push((Perform, TheyPlayed, if their_part_minor { 0.45 } else { 0.75 }));
            }
        }
        (false, true) => {
            if has(mine, WRITE) {
                out.push((Write, SangMySongs, 1.0));
            }
            if has(mine, MUSICIAN) {
                out.push((Perform, IPlayed, if my_part_minor { 0.45 } else { 0.75 }));
            }
        }
        (false, false) => {
            if has(mine, WRITE) && has(theirs, WRITE) {
                out.push((Write, WroteTogether, 0.8));
            } else if has(mine, MAKE) && has(theirs, MAKE) {
                out.push((Make, MadeTogether, 0.6));
            } else if has(mine, MUSICIAN) && has(theirs, MUSICIAN) {
                out.push((Perform, PlayedTogether, 0.3));
            }
        }
    }
    if i_sing && has(theirs, MAKE) {
        out.push((Make, TheyMade, 1.0));
    }
    if they_sing && has(mine, MAKE) {
        out.push((Make, IMade, 1.0));
    }
    out
}

/// The spelling to show: the usual one, in Chinese or Japanese when that is common enough.
fn best_spelling(spellings: &HashMap<String, usize>) -> String {
    let total: usize = spellings.values().sum();
    let wide = spellings
        .iter()
        .filter(|(n, _)| n.chars().any(is_han_or_kana) && !n.contains(|c: char| c.is_ascii_alphabetic() || matches!(c, '(' | '（' | '@')))
        .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
        .filter(|(_, n)| *n * 6 >= total);
    if let Some((name, _)) = wide {
        return name.clone();
    }
    let shouted = |n: &str| n.chars().count() >= 5 && n == n.to_uppercase() && n != n.to_lowercase();
    let has_plain = spellings.keys().any(|n| !n.contains(['(', '（']));
    spellings
        .iter()
        .filter(|(n, _)| !has_plain || !n.contains(['(', '（']))
        .max_by_key(|(n, count)| (if shouted(n) { **count } else { **count * 3 }, std::cmp::Reverse(n.as_str())))
        .map(|(n, _)| n.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

impl ArtistIndex {
    pub fn build(catalog: &LibraryCatalog, sources: &RelationSources, ties: &ArtistTies, albums_index: &RelationIndex) -> Self {
        let albums = &catalog.payload.albums;
        let speakers = genre_artists(catalog, &catalog.track_records);
        // Names that only stand for a series ("100 test CDs") are nobody
        let series: HashSet<String> = albums.iter().zip(&speakers).filter(|(_, (_, is_series))| *is_series).map(|(a, _)| name_key(&a.artist)).collect();
        let mut judged: HashMap<String, bool> = HashMap::new();
        let mut is_person = |name: &str| {
            *judged.entry(name.to_string()).or_insert_with(|| {
                let key = name_key(name);
                !key.is_empty() && !series.contains(&key) && !is_not_a_person(name) && !is_unknown_artist_label(name) && !is_company(name) && !is_role_word(name)
            })
        };

        let mut names = Names::default();
        for (key, owners) in &sources.name_owners {
            names.owners.entry(fold_han(key)).or_default().extend(owners.iter().cloned());
        }
        let owned: Vec<(String, String)> = names
            .owners
            .iter()
            .filter(|(key, o)| o.len() == 1 && key.chars().count() >= 2)
            .map(|(key, o)| (format!("mb:{}", o.iter().next().unwrap()), key.clone()))
            .collect();
        for (id, key) in &owned {
            names.join(id, key);
        }
        for (key, id) in &ties.called {
            names.join(&format!("mb:{id}"), &fold_han(key));
        }

        let splitter = Splitter::new(catalog);
        let split_all: HashMap<&str, Vec<String>> = catalog
            .track_records
            .iter()
            .map(|t| t.artist.as_str())
            .chain(albums.iter().map(|a| a.artist.as_str()))
            .collect::<HashSet<_>>()
            .into_iter()
            .map(|raw| (raw, splitter.split(&names, raw)))
            .collect();

        // Two spellings in one name
        let written: HashSet<&str> =
            split_all.values().flatten().map(String::as_str).chain(sources.credits.iter().map(|c| c.person_name.trim())).collect();
        for name in written {
            if let Some((wide, latin)) = two_spellings(name).filter(|_| is_person(name)) {
                let key = name_key(name);
                names.join(&name_key(&wide), &key);
                // A single word may be anybody, unless the brackets only say how to read it: "Aimer(エメ)"
                if !is_single_word(&latin) || wide.chars().all(|c| ('\u{3040}'..='\u{30ff}').contains(&c)) {
                    names.join(&name_key(&latin), &key);
                }
            }
        }

        let mut album_keys: HashMap<String, usize> = HashMap::new();
        for (i, a) in albums.iter().enumerate() {
            album_keys.entry(canonical_album_key(a.is_tidal, a.tidal_id.as_deref(), &a.title, &a.artist)).or_insert(i);
        }
        let track_at: HashMap<&str, usize> = catalog.track_records.iter().enumerate().map(|(i, t)| (t.id.as_str(), i)).collect();
        // "Tamaki Koji" and "Koji Tamaki" on one album
        let mut turned: HashMap<(&str, String), String> = HashMap::new();
        for c in &sources.credits {
            let mut words: Vec<String> = c.person_name.to_lowercase().split_whitespace().map(str::to_string).collect();
            if words.len() == 2 && c.person_name.is_ascii() {
                words.sort();
                let key = name_key(&c.person_name);
                let first = turned.entry((c.album_key.as_str(), words.join(" "))).or_insert_with(|| key.clone());
                if *first != key {
                    let first = first.clone();
                    names.join(&first, &key);
                }
            }
        }

        // Everybody on every track
        let mut spellings: BTreeMap<usize, HashMap<String, usize>> = BTreeMap::new();
        let mut parts: Vec<String> = vec![String::new()];
        let mut part_at: HashMap<String, u32> = HashMap::from([(String::new(), 0)]);
        type Crews = BTreeMap<usize, (u8, BTreeMap<u32, usize>)>;
        let mut on_track: Vec<Crews> = vec![Crews::new(); catalog.track_records.len()];
        let mut on_album: BTreeMap<usize, Crews> = BTreeMap::new();
        for (i, t) in catalog.track_records.iter().enumerate() {
            for name in &split_all[t.artist.as_str()] {
                if is_person(name) {
                    let who = names.who(name);
                    *spellings.entry(who).or_default().entry(name.clone()).or_insert(0) += 1;
                    on_track[i].entry(who).or_default().0 |= ARTIST;
                }
            }
        }
        for c in &sources.credits {
            let Some(&(_, role)) = ROLES.iter().find(|(name, _)| *name == c.role) else { continue };
            let raw = c.role_raw.trim();
            let track = track_at.get(c.track_id.as_str()).copied();
            let album = album_keys.get(&c.album_key).copied();
            if is_publisher_role(raw) || raw == "Album Artist" || (raw == "Artist" && track.is_some() && matches!(c.source.as_str(), "track_meta" | "local_tag")) {
                continue; // The tracks tell this better
            }
            if role == MUSICIAN && ["masterer", "recording", "editor", "personnel", "assistant", "unknown"].iter().any(|w| raw.to_lowercase().contains(w)) {
                continue;
            }
            let written = if role == ARTIST { splitter.split(&names, &c.person_name) } else { vec![c.person_name.trim().to_string()] };
            for name in written {
                if !is_person(&name) || is_old_composer(&name) {
                    continue;
                }
                let who = names.who(&name);
                let crew = match (track, album) {
                    (Some(t), _) => &mut on_track[t],
                    (None, Some(a)) if role != ARTIST => on_album.entry(a).or_default(),
                    _ => continue,
                };
                *spellings.entry(who).or_default().entry(name).or_insert(0) += 1;
                let entry = crew.entry(who).or_default();
                entry.0 |= role;
                if role == MUSICIAN && !raw.is_empty() {
                    let part = *part_at.entry(raw.to_string()).or_insert_with(|| {
                        parts.push(raw.to_string());
                        parts.len() as u32 - 1
                    });
                    *entry.1.entry(part).or_insert(0) += 1;
                }
            }
        }

        // Whose albums the library has
        let mut own: HashMap<usize, HashSet<String>> = HashMap::new();
        let mut pages: HashMap<usize, HashMap<&str, usize>> = HashMap::new();
        for album in albums {
            let whole = &split_all[album.artist.as_str()];
            for name in whole {
                if is_person(name) {
                    let who = names.who(name);
                    own.entry(who).or_default().insert(edition_key(&album.title));
                    *spellings.entry(who).or_default().entry(name.clone()).or_insert(0) += 1;
                    if whole.len() == 1 {
                        *pages.entry(who).or_default().entry(album.artist.as_str()).or_insert(0) += 1;
                    }
                }
            }
        }

        let mut people: Vec<MapPerson> = Vec::new();
        let mut person_at: HashMap<usize, u32> = HashMap::new();
        let mut describe = |who: usize, spellings: &HashMap<String, usize>, names: &Names| -> Option<u32> {
            if let Some(&at) = person_at.get(&who) {
                return Some(at);
            }
            let name = best_spelling(spellings);
            if name.is_empty() || is_old_composer(&name) {
                return None;
            }
            let albums = own.get(&who).map_or(0, HashSet::len);
            let mut other_names: Vec<(&String, &usize)> = spellings.iter().filter(|(n, _)| **n != name).collect();
            other_names.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
            let page = pages.get(&who).and_then(|p| p.iter().max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))).map_or(name.clone(), |(n, _)| n.to_string());
            people.push(MapPerson {
                page,
                other_names: other_names.into_iter().take(6).map(|(n, _)| n.clone()).collect(),
                albums,
                uncertain: albums == 0 && (spellings.keys().all(|n| is_single_word(n)) || spellings.keys().any(|n| names.is_shared(n))),
                name,
            });

            person_at.insert(who, people.len() as u32 - 1);
            Some(people.len() as u32 - 1)
        };

        let mut songs: Vec<Song> = Vec::new();
        let mut song_keys: HashMap<String, u32> = HashMap::new();
        let mut key_of_track: Vec<u32> = Vec::with_capacity(on_track.len());
        let mut add_song = |crews: &Crews, key: u32, track: Option<u32>, album: usize, describe: &mut dyn FnMut(usize) -> Option<u32>| {
            let classical = albums[album].genre == "Classical";
            let mut crew = Vec::new();
            for (&who, (roles, played)) in crews {
                let roles = if classical { roles & !WRITE } else { *roles };
                if roles == 0 {
                    continue;
                }
                if let Some(person) = describe(who) {
                    let part = played.iter().max_by_key(|(part, n)| (**n, std::cmp::Reverse(**part))).map_or(0, |(p, _)| *p);
                    crew.push(Crew { person, roles, part });
                }
            }
            if crew.len() > 1 {
                songs.push(Song { key, track, album: album as u32, crew });
            }
        };
        for (i, crews) in on_track.iter().enumerate() {
            let title = catalog.track_records[i].title.trim();
            let key = Some(normalize_song_key(title)).filter(|k| !k.is_empty()).unwrap_or_else(|| title.to_string());
            let next = song_keys.len() as u32;
            let key = *song_keys.entry(key).or_insert(next);
            key_of_track.push(key);
            add_song(crews, key, Some(i as u32), catalog.track_to_album_index[i] as usize, &mut |who| describe(who, &spellings[&who], &names));
        }
        // Credits that only name the album count for the artist of that album
        for (album, mut crews) in on_album {
            let mut any = false;
            for name in split_all[albums[album].artist.as_str()].iter().filter(|n| is_person(n)) {
                crews.entry(names.who(name)).or_default().0 |= ARTIST;
                any = true;
            }
            if any {
                add_song(&crews, WHOLE_ALBUM | album as u32, None, album, &mut |who| describe(who, &spellings[&who], &names));
            }
        }

        // Band members and the like
        let mut member_pairs: Vec<(u32, u32, MapMember)> = Vec::new();
        for (id, relation) in &ties.ties {
            let opposite = match relation.group.as_str() {
                "member" | "subgroup" => "band",
                "band" => "member",
                "collaboration" => "collaboration",
                "orchestra" => "conductor",
                "conductor" => "orchestra",
                "student" => "teacher",
                "teacher" => "student",
                "support" => "support",
                _ => continue,
            };
            let me = names.slot(&format!("mb:{id}"));
            let me = names.root(me);
            let other_id = format!("mb:{}", relation.artist_id);
            let key = name_key(&relation.name);
            // The name leads to a person of the library unless somebody else may have it
            if !names.at.contains_key(&other_id) && names.at.contains_key(&key) && !names.owners.contains_key(&key) && is_telling_name(&relation.name) {
                names.join(&key, &other_id);
            }
            let other = names.slot(&other_id);
            let other = names.root(other);
            if me == other {
                continue;
            }
            let Some(mine) = spellings.get(&me).cloned() else { continue };
            let theirs = spellings.entry(other).or_insert_with(|| HashMap::from([(relation.name.clone(), 1)])).clone();
            if let (Some(me), Some(other)) = (describe(me, &mine, &names), describe(other, &theirs, &names)) {
                let member = |group: &str| MapMember { group: group.to_string(), years: relation.years.clone() };
                member_pairs.push((me, other, member(&relation.group)));
                member_pairs.push((other, me, member(opposite)));
            }
        }

        let mut songs_of = vec![Vec::new(); people.len()];
        for (i, song) in songs.iter().enumerate() {
            for c in &song.crew {
                songs_of[c.person as usize].push(i as u32);
            }
        }
        let mut members_of: Vec<Vec<(u32, MapMember)>> = vec![Vec::new(); people.len()];
        for (me, other, member) in member_pairs {
            if !members_of[me as usize].iter().any(|(o, _)| *o == other) {
                members_of[me as usize].push((other, member));
            }
        }

        let singers = |ids: &[String]| -> Vec<(u32, u32)> {
            let tracks = ids.iter().filter_map(|id| track_at.get(id.as_str()));
            tracks
                .flat_map(|&t| on_track[t].iter().filter(|(_, (roles, _))| roles & ARTIST != 0).filter_map(move |(who, _)| Some((who, t))))
                .filter_map(|(who, t)| Some((*person_at.get(who)?, t as u32)))
                .collect()
        };
        let mut covers_of: Vec<Vec<Cover>> = people.iter().map(|_| Vec::new()).collect();
        for (a, b, sure) in albums_index.songs_by_others() {
            let (a, b) = (singers(a), singers(b));
            if a.iter().any(|(p, _)| b.iter().any(|(q, _)| p == q)) {
                continue;
            }
            for &(p, track_p) in &a {
                for &(q, track_q) in &b {
                    let key = key_of_track[track_p as usize];
                    covers_of[p as usize].push(Cover { person: q, key, track: track_q, sure });
                    covers_of[q as usize].push(Cover { person: p, key, track: track_p, sure });
                }
            }
        }

        let is_wide = |p: u32| people[p as usize].name.chars().any(is_han_or_kana);
        for (me, covers) in covers_of.iter_mut().enumerate() {
            let mut common: HashMap<u32, HashSet<u32>> = HashMap::new();
            for c in covers.iter() {
                common.entry(c.person).or_default().insert(c.key);
            }
            covers.retain(|c| {
                !is_much_alike(&people[me].name, &people[c.person as usize].name)
                    && (common[&c.person].len() < SAME_PERSON_SONGS || is_wide(me as u32) == is_wide(c.person))
            });
        }

        let mut by_name: HashMap<String, u32> = names.at.iter().filter_map(|(key, &slot)| Some((key.clone(), *person_at.get(&names.root(slot))?))).collect();
        for (raw, whole) in split_all.iter().filter(|(_, whole)| whole.len() > 1) {
            if let Some(&first) = whole.iter().find_map(|n| by_name.get(&name_key(&without_part(n)))) {
                by_name.entry(name_key(&without_part(raw))).or_insert(first);
            }
        }
        Self { people, songs, parts, songs_of, members_of, covers_of, by_name }
    }

    /// Everybody related to one person, the closest first.
    fn ties(&self, catalog: &LibraryCatalog, me: u32) -> Vec<Tie> {
        let mut found: BTreeMap<u32, Tie> = BTreeMap::new();
        for &at in &self.songs_of[me as usize] {
            let song = &self.songs[at as usize];
            let Some(mine) = song.crew.iter().find(|c| c.person == me) else { continue };
            let minor = |c: &Crew| is_minor_part(&self.parts[c.part as usize]);
            for theirs in song.crew.iter().filter(|c| c.person != me) {
                // Two musicians of one album need not have met on a song
                if song.track.is_none() && (mine.roles | theirs.roles) & ARTIST == 0 {
                    continue;
                }
                for (kind, how, weight) in meaning(mine.roles, theirs.roles, minor(mine), minor(theirs)) {
                    let tie = found.entry(theirs.person).or_insert_with(|| Tie { person: theirs.person, ..Default::default() });
                    let strand = tie.strands.entry(kind).or_default();
                    strand.weight = strand.weight.max(weight);
                    strand.songs.insert(song.key);
                    let way = strand.ways.entry(how).or_default();
                    way.songs.entry(song.key).or_insert((song.track, song.album));
                    let told = if how.is_mine() { mine } else { theirs };
                    way.roles |= told.roles;
                    if kind == TieKind::Perform && told.part != 0 {
                        *way.parts.entry(told.part).or_insert(0) += 1;
                    }
                }
            }
        }
        for cover in &self.covers_of[me as usize] {
            let tie = found.entry(cover.person).or_insert_with(|| Tie { person: cover.person, ..Default::default() });
            let strand = tie.strands.entry(TieKind::Cover).or_insert_with(|| Strand { weight: 0.4, doubtful: true, ..Default::default() });
            strand.doubtful &= !cover.sure;
            strand.songs.insert(cover.key);
            let album = catalog.track_to_album_index[cover.track as usize] as u32;
            strand.ways.entry(TieHow::RecordedToo).or_default().songs.entry(cover.key).or_insert((Some(cover.track), album));
        }
        for (other, member) in &self.members_of[me as usize] {
            found.entry(*other).or_insert_with(|| Tie { person: *other, ..Default::default() }).member = Some(member.clone());
        }
        let mut out: Vec<(f32, Tie)> = found.into_values().map(|t| (self.score(&t), t)).collect();
        out.sort_by(|a, b| b.0.total_cmp(&a.0));
        out.into_iter().map(|(_, t)| t).collect()
    }

    fn score(&self, tie: &Tie) -> f32 {
        let person = &self.people[tie.person as usize];
        let base = tie.strands.values().map(Strand::score).sum::<f32>() + member_score(&tie.member) + if person.albums > 0 { 0.8 } else { 0.0 };
        base * if person.uncertain { 0.6 } else { 1.0 }
    }

    fn reasons(&self, catalog: &LibraryCatalog, tie: &Tie) -> Vec<TieReason> {
        let mut out = Vec::new();
        for (&kind, strand) in &tie.strands {
            for (&how, way) in &strand.ways {
                let (songs, albums) = count_songs(way.songs.keys().copied());
                let telling = match kind {
                    TieKind::Write => WRITE,
                    TieKind::Make => MAKE,
                    _ => 0,
                };
                let mut parts: Vec<(&u32, &usize)> = way.parts.iter().collect();
                parts.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
                let mut named: Vec<(Option<u32>, u32)> = way.songs.values().copied().collect();
                named.sort_by_key(|(track, _)| (track.is_none(), *track));
                out.push(TieReason {
                    kind,
                    how,
                    roles: ROLES.iter().filter(|(_, bit)| way.roles & telling & bit != 0).map(|(name, _)| *name).collect(),
                    parts: parts.into_iter().take(6).map(|(p, _)| self.parts[*p as usize].clone()).collect(),
                    songs,
                    albums,
                    verified: !strand.doubtful,
                    examples: named
                        .into_iter()
                        .take(SONGS_NAMED)
                        .map(|(track, album)| {
                            let album = &catalog.payload.albums[album as usize];
                            TieSong {
                                track_id: track.map_or_else(String::new, |t| catalog.track_records[t as usize].id.clone()),
                                title: track.map_or_else(String::new, |t| catalog.track_records[t as usize].title.trim().to_string()),
                                album: album.title.clone(),
                                year: album.year.filter(|y| *y > 0),
                            }
                        })
                        .collect(),
                });
            }
        }
        out
    }

    /// The map around one artist. `None` when the library does not know the name.
    pub fn graph(&self, catalog: &LibraryCatalog, name: &str, options: &ArtistMapOptions) -> Option<ArtistMap> {
        let me = *self.by_name.get(&name_key(&without_part(name)))?;
        let all = self.ties(catalog, me);
        let is_on = |kind: TieKind| !options.without.iter().any(|w| w == kind.name());
        let mut known: HashSet<u32> = all.iter().filter(|t| !t.is_cover_only()).map(|t| t.person).chain([me]).collect();
        let filtered = |mut tie: Tie| {
            tie.strands.retain(|kind, s| is_on(*kind) && !(options.verified_only && s.doubtful));
            tie.member = tie.member.filter(|_| is_on(TieKind::Member));
            (!tie.strands.is_empty() || tie.member.is_some()).then_some(tie)
        };
        let mut ring: Vec<(f32, Tie)> = all
            .into_iter()
            .filter(|t| !(options.verified_only && self.people[t.person as usize].uncertain))
            .filter_map(filtered)
            .map(|t| (self.score(&t), t))
            .collect();
        ring.sort_by(|a, b| b.0.total_cmp(&a.0));
        let total = ring.len();
        // Those who worked together come first
        let (mut covers, worked): (Vec<_>, Vec<_>) = ring.into_iter().partition(|(_, t)| t.is_cover_only());
        ring = worked;
        ring.truncate(options.limit.saturating_sub(covers.len().min(COVER_SEATS)));
        covers.truncate(options.limit - ring.len());
        ring.append(&mut covers);
        known.extend(ring.iter().map(|(_, t)| t.person));
        let best = ring.iter().map(|(s, _)| *s).fold(0.1, f32::max);

        let place: HashMap<u32, usize> = ring.iter().enumerate().map(|(i, (_, t))| (t.person, i)).collect();
        let mut links = Vec::new();
        let mut far: BTreeMap<u32, (f32, Vec<(usize, TieKind, Tie)>)> = BTreeMap::new();
        for (i, (score, tie)) in ring.iter().enumerate() {
            let is_certain = !self.people[tie.person as usize].uncertain && !tie.is_cover_only();
            for next in self.ties(catalog, tie.person) {
                if let Some(&j) = place.get(&next.person) {
                    if j > i && next.strands.keys().any(|k| *k != TieKind::Cover) {
                        links.push((i, j));
                    }
                }
                let person = &self.people[next.person as usize];
                if options.far == 0 || !is_certain || known.contains(&next.person) || person.albums == 0 || person.uncertain {
                    continue;
                }
                // The person in between must have done something for the other artist
                let led = |s: &Strand| s.ways.keys().any(|h| h.is_mine() || *h == TieHow::PerformedTogether);
                let kinds: Vec<(TieKind, f32)> = next.strands.iter().filter(|(k, s)| is_on(**k) && led(s)).map(|(k, s)| (*k, s.score())).collect();
                let Some(&(kind, _)) = kinds.iter().max_by(|a, b| a.1.total_cmp(&b.1)) else { continue };
                let entry = far.entry(next.person).or_default();
                entry.0 += kinds.iter().map(|(_, s)| s).sum::<f32>().min(2.5) * (0.5 + 0.5 * (score / best).min(1.0));
                entry.1.push((i, kind, next));
            }
        }
        let mut far: Vec<(f32, u32, Vec<(usize, TieKind, Tie)>)> = far.into_iter().map(|(p, (score, via))| (score, p, via)).collect();
        far.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut per_person: HashMap<usize, usize> = HashMap::new();
        let far = far
            .into_iter()
            .map(|(_, person, mut via)| {
                via.sort_by_key(|(_, _, t)| std::cmp::Reverse(t.songs().len()));
                (person, via)
            })
            .filter(|(_, via)| {
                let n = per_person.entry(via[0].0).or_insert(0);
                *n += 1;
                *n <= FAR_PER_PERSON
            })
            .take(options.far)
            .map(|(person, via)| MapFar {
                person: self.people[person as usize].clone(),
                via: via.into_iter().map(|(node, kind, t)| MapVia { node, kind, reasons: self.reasons(catalog, &t), member: t.member }).collect(),
            })
            .collect();

        let nodes = ring
            .into_iter()
            .map(|(score, tie)| {
                let (songs, whole_albums) = count_songs(tie.songs().into_iter());
                let worked = tie.strands.iter().filter(|(k, _)| **k != TieKind::Cover).max_by(|a, b| a.1.score().total_cmp(&b.1.score()));
                let main = worked.map_or(if tie.member.is_some() { TieKind::Member } else { TieKind::Cover }, |(k, _)| *k);
                let mut strands: Vec<TieStrand> =
                    TieKind::SONGS.iter().filter_map(|k| tie.strands.get(k).map(|s| TieStrand { kind: *k, count: s.songs.len(), verified: !s.doubtful })).collect();
                if tie.member.is_some() {
                    strands.push(TieStrand { kind: TieKind::Member, count: 1, verified: true });
                }
                MapNode {
                    person: self.people[tie.person as usize].clone(),
                    strength: (100.0 * score / best).round() as u32,
                    main,
                    strands,
                    songs,
                    whole_albums,
                    reasons: self.reasons(catalog, &tie),
                    member: tie.member,
                }
            })
            .collect();
        Some(ArtistMap { center: self.people[me as usize].clone(), nodes, far, links, total })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credits::CreditRecord;
    use crate::db::TrackRecord;
    use serde_json::json;

    #[derive(Default)]
    struct Shelf {
        tracks: Vec<TrackRecord>,
        sources: RelationSources,
        ties: ArtistTies,
    }

    impl Shelf {
        fn album(&mut self, album: &str, artist: &str, songs: &[&str]) -> &mut Self {
            for (n, title) in songs.iter().enumerate() {
                self.tracks.push(TrackRecord::from_json_value(&json!({
                    "id": format!("{album}-{n}"), "path": format!("D:/Music/{artist}/{album}/{n}.flac"), "title": title,
                    "artist": artist, "albumArtist": artist, "album": album, "genre": "Jazz", "year": 1990, "duration": 200.0
                })));
            }
            self
        }

        fn credit(&mut self, track_id: &str, name: &str, role: &str, role_raw: &str) -> &mut Self {
            self.sources.credits.push(CreditRecord {
                track_id: track_id.into(),
                album_key: String::new(),
                person_name: name.into(),
                person_norm: name.to_lowercase(),
                role: role.into(),
                role_raw: role_raw.into(),
                source: "local_tag".into(),
                updated_at: 0,
            });
            self
        }

        fn graph(&mut self, name: &str, options: &ArtistMapOptions) -> Option<ArtistMap> {
            let catalog = LibraryCatalog::build_from_tracks(&mut self.tracks);
            ArtistIndex::build(&catalog, &self.sources, &self.ties, &RelationIndex::build(&catalog, &self.sources)).graph(&catalog, name, options)
        }

        fn around(&mut self, name: &str) -> Vec<String> {
            self.graph(name, &Default::default()).unwrap().nodes.into_iter().map(|n| n.person.name).collect()
        }
    }

    #[test]
    fn test_only_the_same_song_relates_people() {
        let mut shelf = Shelf::default();
        shelf
            .album("One", "Ann Lee", &["Dawn", "Dusk"])
            .credit("One-0", "Gus Hill", "composer", "")
            .credit("One-0", "Hal Moon", "producer", "")
            .credit("One-1", "Ivy Park", "musician", "Piano")
            .credit("One-1", "Jon Webb", "engineer", "");
        let map = shelf.graph("Ann Lee", &Default::default()).unwrap();
        assert_eq!(map.nodes.len(), 3);
        let gus = map.nodes.iter().find(|n| n.person.name == "Gus Hill").unwrap();
        assert_eq!((gus.main, gus.reasons[0].how, gus.reasons[0].roles.as_slice()), (TieKind::Write, TieHow::SangTheirSongs, &["composer"][..]));
        assert_eq!((gus.reasons[0].examples[0].title.as_str(), gus.songs), ("Dawn", 1));
        // On the same album, but on different songs
        assert_eq!(shelf.around("Ivy Park"), ["Ann Lee"]);
        let ivy = shelf.graph("Ivy Park", &Default::default()).unwrap();
        assert_eq!((ivy.nodes[0].reasons[0].how, ivy.nodes[0].reasons[0].parts.as_slice()), (TieHow::IPlayed, &["Piano".to_string()][..]));
        assert!(shelf.graph("Nobody Here", &Default::default()).is_none());
    }

    #[test]
    fn test_switches_and_artists_reached_through_others() {
        let mut shelf = Shelf::default();
        shelf
            .album("One", "Ann Lee", &["Dawn", "Dusk"])
            .album("Two", "Bob Ray", &["Noon"])
            .album("Three", "Cid Fox", &["Night"])
            .credit("One-0", "Gus Hill", "composer", "")
            .credit("One-1", "Hal Moon", "producer", "")
            .credit("Two-0", "Gus Hill", "composer", "")
            .credit("Three-0", "Hal Moon", "composer", "");
        let map = shelf.graph("Ann Lee", &Default::default()).unwrap();
        let far: Vec<(&str, &str)> = map.far.iter().map(|f| (f.person.name.as_str(), map.nodes[f.via[0].node].person.name.as_str())).collect();
        assert_eq!(far.len(), 2);
        assert!(far.contains(&("Bob Ray", "Gus Hill")) && far.contains(&("Cid Fox", "Hal Moon")));
        let without = ArtistMapOptions { without: vec!["make".into()], ..Default::default() };
        let map = shelf.graph("Ann Lee", &without).unwrap();
        assert_eq!((map.nodes.len(), map.far.len(), map.total), (1, 1, 1));
        let near = shelf.graph("Ann Lee", &ArtistMapOptions { limit: 1, far: 0, ..Default::default() }).unwrap();
        assert_eq!((near.nodes.len(), near.far.len(), near.total), (1, 0, 2));
    }

    #[test]
    fn test_people_with_common_names_can_be_left_out() {
        let mut shelf = Shelf::default();
        shelf.album("One", "Ann Lee", &["Dawn"]);
        for name in ["Taku", "Mao", "Gus Hill"] {
            shelf.credit("One-0", name, "composer", "");
        }
        let map = shelf.graph("Ann Lee", &Default::default()).unwrap();
        assert_eq!(map.nodes.iter().filter(|n| n.person.uncertain).count(), 2);
        let map = shelf.graph("Ann Lee", &ArtistMapOptions { verified_only: true, ..Default::default() }).unwrap();
        assert_eq!(map.nodes.iter().map(|n| n.person.name.as_str()).collect::<Vec<_>>(), ["Gus Hill"]);
    }

    #[test]
    fn test_artists_who_recorded_the_same_song() {
        let mut shelf = Shelf::default();
        shelf
            .album("One", "Ann Lee", &["The Moon Over Town", "Dusk", "Long Way From Home"])
            .album("Two", "Bob Ray", &["The Moon Over Town"])
            .album("Three", "Cid Fox", &["Long Way From Home"])
            .album("Four", "Dee Kay", &["Dusk"])
            .credit("One-0", "Gus Hill", "composer", "")
            .credit("Two-0", "Gus Hill", "composer", "");
        let map = shelf.graph("Ann Lee", &Default::default()).unwrap();
        let found: Vec<(&str, TieKind, bool)> = map.nodes.iter().map(|n| (n.person.name.as_str(), n.main, n.strands[0].verified)).collect();
        // A short title proves nothing, a long one is a hint, and those who worked together come first
        assert_eq!(found[0], ("Gus Hill", TieKind::Write, true));
        assert_eq!(found[1..].iter().collect::<BTreeSet<_>>(), BTreeSet::from([&("Bob Ray", TieKind::Cover, true), &("Cid Fox", TieKind::Cover, false)]));
        let bob = map.nodes.iter().find(|n| n.person.name == "Bob Ray").unwrap();
        assert_eq!((bob.reasons[0].how, bob.reasons[0].examples[0].album.as_str(), bob.reasons[0].examples[0].track_id.as_str()), (TieHow::RecordedToo, "Two", "Two-0"));
        // Songs recorded apart do not count as work done together
        let both = {
            shelf.credit("One-1", "Bob Ray", "producer", "");
            shelf.graph("Ann Lee", &Default::default()).unwrap().nodes.into_iter().find(|n| n.person.name == "Bob Ray").unwrap()
        };
        assert_eq!((both.main, both.songs, both.strands.len()), (TieKind::Make, 1, 2));
        shelf.sources.credits.pop();
        let sure = shelf.graph("Ann Lee", &ArtistMapOptions { verified_only: true, ..Default::default() }).unwrap();
        assert_eq!(sure.nodes.len(), 2);
        let off = shelf.graph("Ann Lee", &ArtistMapOptions { without: vec!["cover".into()], ..Default::default() }).unwrap();
        assert_eq!(off.nodes.len(), 1);
        // Bob Ray is then reached through the composer
        assert_eq!(off.far.iter().map(|f| f.person.name.as_str()).collect::<Vec<_>>(), ["Bob Ray"]);
    }

    #[test]
    fn test_other_spellings_did_not_record_the_song_too() {
        let songs = ["The Moon Over Town", "Long Way From Home", "Rain On My Window", "All The Quiet Nights", "Letters To My Sister"];
        let mut shelf = Shelf::default();
        shelf.album("One", "Ann Lee", &songs).album("Two", "Lee Ann", &songs[..1]).album("Three", "Ann Lee Trio", &songs[..1]).album("Four", "李安", &songs);
        assert!(shelf.around("Ann Lee").is_empty());
        shelf.album("Five", "林白", &songs[..2]).album("Six", "Bob Ray", &songs);
        let mut names = shelf.around("Ann Lee");
        names.sort();
        assert_eq!(names, ["Bob Ray", "林白"]);
    }

    #[test]
    fn test_page_of_several_artists_shows_the_first() {
        let mut shelf = Shelf::default();
        shelf.album("One", "Ann Lee, Bob Ray", &["Dawn"]);
        assert_eq!(shelf.graph("Ann Lee, Bob Ray", &Default::default()).unwrap().center.name, "Ann Lee");
    }

    #[test]
    fn test_spellings_of_one_person_are_joined() {
        let mut shelf = Shelf::default();
        shelf
            .album("One", "孫燕姿 (Yanzi Sun)", &["Dawn", "Dusk"])
            .album("Two", "孙燕姿", &["Noon"])
            .credit("One-0", "Koji Tamaki", "composer", "")
            .credit("One-1", "玉置浩二", "composer", "")
            .credit("Two-0", "Yanzi Sun", "lyricist", "")
            .credit("Two-0", "鮑比達", "arranger", "")
            .credit("One-0", "鲍比达", "arranger", "");
        for name in ["Koji Tamaki", "玉置浩二"] {
            shelf.sources.name_owners.insert(person_match_key(name), HashSet::from(["id".to_string()]));
        }
        let map = shelf.graph("Yanzi Sun", &Default::default()).unwrap();
        assert_eq!((map.center.albums, map.nodes.len()), (2, 2));
        assert_eq!(map.nodes.iter().map(|n| n.songs).collect::<Vec<_>>(), [2, 2]);
    }

    #[test]
    fn test_bands_stay_whole_and_guests_do_not() {
        let mut shelf = Shelf::default();
        shelf
            .album("One", "Simon & Garfunkel", &["Dawn"])
            .album("Two", "Peter, Paul & Mary", &["Dusk"])
            .album("Three", "Ann Lee feat. Bob Ray", &["Noon"])
            .album("Four", "Tom Petty & The Heartbreakers", &["Night"])
            .credit("One-0", "Gus Hill", "producer", "")
            .credit("Two-0", "Gus Hill", "producer", "")
            .credit("Four-0", "Gus Hill", "producer", "")
            .credit("Four-0", "Piano", "musician", "");
        let mut names = shelf.around("Gus Hill");
        names.sort();
        assert_eq!(names, ["Peter, Paul & Mary", "Simon & Garfunkel", "Tom Petty & The Heartbreakers"]);
        assert_eq!(shelf.around("Ann Lee"), ["Bob Ray"]);
    }

    #[test]
    fn test_credits_of_a_whole_album() {
        let mut shelf = Shelf::default();
        shelf.album("One", "Ann Lee", &["Dawn", "Dusk"]).credit("", "Gus Hill", "producer", "").credit("", "Hal Moon", "producer", "");
        for c in &mut shelf.sources.credits {
            c.album_key = canonical_album_key(false, None, "One", "Ann Lee");
        }
        let map = shelf.graph("Gus Hill", &Default::default()).unwrap();
        // The two producers need not have met on a song
        assert_eq!(map.nodes.len(), 1);
        assert_eq!((map.nodes[0].songs, map.nodes[0].whole_albums, map.nodes[0].reasons[0].examples[0].title.as_str()), (0, 1, ""));
    }

    #[test]
    fn test_band_members_known_from_musicbrainz() {
        let mut shelf = Shelf::default();
        shelf.album("One", "The Moons", &["Dawn"]).album("Two", "Gus Hill", &["Dusk"]).credit("One-0", "Hal Moon", "producer", "");
        shelf.ties.called.push((person_match_key("The Moons"), "band".into()));
        let relation = |group: &str, id: &str, name: &str| {
            let r = ArtistRelation { group: group.into(), artist_id: id.into(), name: name.into(), disambiguation: String::new(), years: "1990–".into() };
            ("band".to_string(), r)
        };
        shelf.ties.ties = vec![relation("member", "g", "Gus Hill"), relation("member", "x", "Xavier New"), relation("alias", "y", "Someone")];
        let map = shelf.graph("The Moons", &Default::default()).unwrap();
        assert_eq!((map.nodes[0].person.name.as_str(), map.nodes[0].person.albums), ("Gus Hill", 1));
        assert_eq!((map.nodes[0].main, map.nodes[0].member.as_ref().unwrap().group.as_str()), (TieKind::Member, "member"));
        assert_eq!(map.nodes.len(), 3);
        let back = shelf.graph("Gus Hill", &Default::default()).unwrap();
        assert_eq!((back.nodes[0].person.name.as_str(), back.nodes[0].member.as_ref().unwrap().group.as_str()), ("The Moons", "band"));
    }

    #[test]
    fn test_two_spellings() {
        let pair = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(two_spellings("孫燕姿 (Yanzi Sun)"), pair("孫燕姿", "Yanzi Sun"));
        assert_eq!(two_spellings("Faye Wong 王菲"), pair("王菲", "Faye Wong"));
        assert_eq!(two_spellings("aiko（柳井愛子）"), pair("柳井愛子", "aiko"));
        for name in ["王菲", "Faye Wong", "五月天 Live", "MISIA和田"] {
            assert_eq!(two_spellings(name), None, "{name}");
        }
    }
}
