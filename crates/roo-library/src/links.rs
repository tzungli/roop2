//! What the album lists have in common: which names mean the same artist, which albums are
//! editions of one another, which language an album is sung in, and the "related albums" list.
use crate::analytics::{artist_keys_match, normalize_song_key};
use crate::catalog::{is_unknown_artist_label, LibraryCatalog};
use crate::credits::{person_match_key, AlbumComparisonMatch, SharedCreditPerson};
use crate::identity::is_collective_artist;
use std::collections::{HashMap, HashSet};

const ZH: u8 = 1;
const JA: u8 = 2;
const KO: u8 = 4;
const WESTERN: u8 = 8;

/// Language of the songs on an album, judged by the writing of its titles.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct AlbumLanguage {
    /// The artist's usual language; 0 when nothing tells it.
    main: u8,
    /// Every language that at least half of the titles are written in.
    titles: u8,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum LanguageFit {
    Same,
    Partly,
    Different,
}

/// Titles counted by the writing they use.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TitleScripts {
    zh: u32,
    ja: u32,
    ko: u32,
    western: u32,
}

fn script_of(text: &str) -> u8 {
    let (mut han, mut latin) = (false, 0);
    for c in text.chars() {
        match c {
            '\u{3041}'..='\u{30fa}' => return JA,
            '\u{ac00}'..='\u{d7af}' => return KO,
            '\u{3400}'..='\u{9fff}' => han = true,
            _ if c.is_alphabetic() => latin += 1,
            _ => {}
        }
    }
    if han {
        ZH
    } else if latin >= 2 {
        WESTERN
    } else {
        0
    }
}

impl TitleScripts {
    pub(crate) fn add_title(&mut self, title: &str) {
        let lower = title.trim().to_lowercase();
        // "Track 01" says nothing about the language
        let bare = lower.trim_matches(|c: char| !c.is_alphabetic());
        if matches!(bare, "track" | "audiotrack" | "audio track") {
            return;
        }
        match script_of(&lower) {
            ZH => self.zh += 1,
            JA => self.ja += 1,
            KO => self.ko += 1,
            WESTERN => self.western += 1,
            _ => {}
        }
    }

    pub(crate) fn merge(&mut self, other: &TitleScripts) {
        self.zh += other.zh;
        self.ja += other.ja;
        self.ko += other.ko;
        self.western += other.western;
    }

    fn total(&self) -> u32 {
        self.zh + self.ja + self.ko + self.western
    }

    /// Japanese titles are often written without kana, so some kana decides for all of them.
    fn is_japanese(&self) -> bool {
        self.ja > 0 && self.ja * 100 >= self.total() * 15
    }

    fn main(&self, artist: &str) -> u8 {
        if self.is_japanese() {
            return JA;
        }
        match script_of(artist) {
            s @ (ZH | JA | KO) => s,
            _ => [(self.zh, ZH), (self.ko, KO), (self.western, WESTERN)]
                .into_iter()
                .filter(|(n, _)| *n > 0)
                .max_by_key(|(n, _)| *n)
                .map_or(0, |(_, s)| s),
        }
    }

    /// `artist_titles` counts all titles of the artist in the library.
    pub(crate) fn language(&self, artist: &str, artist_titles: Option<&TitleScripts>) -> AlbumLanguage {
        let main = match artist_titles {
            Some(all) => all.main(artist),
            None => self.main(""),
        };
        let (zh, ja) = if main == JA || self.is_japanese() { (0, self.zh + self.ja) } else { (self.zh, self.ja) };
        let total = self.total();
        let titles = [(zh, ZH), (ja, JA), (self.ko, KO), (self.western, WESTERN)]
            .into_iter()
            .filter(|(n, _)| *n > 0 && *n * 100 >= total * 50)
            .fold(0, |acc, (_, s)| acc | s);
        AlbumLanguage { main, titles }
    }
}

impl AlbumLanguage {
    pub(crate) fn is_chinese(self) -> bool {
        self.main == ZH
    }

    pub(crate) fn is_japanese(self) -> bool {
        self.main == JA
    }

    pub(crate) fn is_korean(self) -> bool {
        self.main == KO
    }

    pub(crate) fn is_western(self) -> bool {
        self.main == WESTERN
    }

    /// Albums whose language is not known fit everywhere.
    pub(crate) fn fit(self, other: AlbumLanguage) -> LanguageFit {
        if self.main == 0 || other.main == 0 {
            return LanguageFit::Same;
        }
        let titles_meet = self.titles == 0 || other.titles == 0 || self.titles & other.titles != 0;
        match (self.main == other.main, titles_meet) {
            (true, true) => LanguageFit::Same,
            (false, false) => LanguageFit::Different,
            _ => LanguageFit::Partly,
        }
    }
}

/// Music that is mostly played, or sung in the language of the work, whoever performs it.
pub(crate) fn genre_ignores_language(genre: &str) -> bool {
    matches!(genre, "Classical" | "Jazz" | "New Age" | "Electronic" | "Avant-Garde" | "Stage & Screen")
}

/// The same for every disc, remaster and format of one album.
pub(crate) fn edition_key(title: &str) -> String {
    let mut depth = 0usize;
    let mut plain = String::new();
    for c in title.chars() {
        match c {
            '(' | '[' | '（' | '【' => depth += 1,
            ')' | ']' | '）' | '】' => depth = depth.saturating_sub(1),
            _ if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    let mut words: Vec<String> = plain
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    let is_number = |w: &str| w.chars().all(|c| c.is_ascii_digit() || matches!(c, 'i' | 'v' | 'x'));
    let is_disc = |w: &str| matches!(w, "cd" | "disc" | "disk" | "vol" | "volume");
    while words.len() > 1 {
        let last = words[words.len() - 1].as_str();
        let numbered = ["cd", "disc", "disk", "vol"]
            .iter()
            .any(|p| last.strip_prefix(p).is_some_and(|n| !n.is_empty() && is_number(n)));
        if numbered || matches!(last, "remaster" | "remastered" | "sacd" | "mfsl" | "xrcd" | "k2hd" | "hqcd" | "shm") {
            words.pop();
        } else if words.len() > 2 && is_number(last) && is_disc(&words[words.len() - 2]) {
            words.truncate(words.len() - 2);
        } else {
            break;
        }
    }
    let key = person_match_key(&words.concat());
    if key.is_empty() {
        person_match_key(title)
    } else {
        key
    }
}

/// `own_names` are the match keys of every name the source artist goes by.
pub(crate) fn is_same_artist(artist: &str, other: &str, own_names: &HashSet<String>) -> bool {
    if is_collective_artist(artist) || is_unknown_artist_label(artist) || is_collective_artist(other) {
        return false;
    }
    artist.eq_ignore_ascii_case(other)
        || artist_keys_match(artist, other)
        || other.split([',', ';', '/', '&', '、']).any(|part| own_names.contains(&person_match_key(part)))
}

/// Credits that do not name somebody who took part: "Traditional", "Audiophile CD 100".
pub(crate) fn is_not_a_person(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    is_collective_artist(name)
        || is_unknown_artist_label(name)
        || matches!(lower.as_str(), "traditional" | "trad" | "trad." | "anonymous" | "anon" | "anon." | "佚名" | "傳統" | "民謠")
        || (lower.contains(|c: char| c.is_ascii_digit())
            && ["cd", "lp", "disc", "vol"].iter().any(|w| lower.contains(w)))
}

/// How much one shared person ties two albums together. `albums` counts the albums they are on.
fn person_link(person: &SharedCreditPerson, albums: usize, classical: bool) -> i32 {
    let common = person.src_roles.iter().filter(|r| person.cand_roles.contains(r));
    let best = common
        .map(|r| match r.as_str() {
            "producer" => 300,
            "artist" => 260,
            // One composer wrote for very many classical records
            "composer" if classical => 90,
            "composer" | "arranger" | "musician" => 220,
            "lyricist" => 160,
            "engineer" => 80,
            _ => 60,
        })
        .max();
    let weight = best.unwrap_or_else(|| {
        // Wrote or produced this album and sings on the other one, or the other way round
        let sings = |roles: &[String]| roles.iter().any(|r| r == "artist");
        let engineer_only = |roles: &[String]| roles.iter().all(|r| r == "engineer");
        if (sings(&person.src_roles) || sings(&person.cand_roles))
            && !engineer_only(&person.src_roles)
            && !engineer_only(&person.cand_roles)
        {
            150
        } else {
            60
        }
    });
    weight
        * match albums {
            0..=5 => 10,
            6..=15 => 8,
            16..=40 => 5,
            _ => 3,
        }
        / 10
}

/// The album that the related list is made for.
#[derive(Debug, Clone, Default)]
pub struct LinkSource {
    pub title: String,
    pub artist: String,
    pub own_names: HashSet<String>,
}

impl LibraryCatalog {
    /// Albums by other artists that share people with the source, the strongest link first.
    /// `matches` is everything that `compare_album_credits` found.
    pub fn related_albums(
        &self,
        source: &LinkSource,
        mut matches: Vec<AlbumComparisonMatch>,
        limit: usize,
    ) -> Vec<AlbumComparisonMatch> {
        const STRONG: i32 = 100;
        const WEAK_FILL: usize = 6;
        let mut albums_of: HashMap<String, usize> = HashMap::new();
        for p in matches.iter().flat_map(|m| &m.shared_people) {
            *albums_of.entry(p.person_norm.clone()).or_insert(0) += 1;
        }
        let source_edition = edition_key(&source.title);
        let source_collective = is_collective_artist(&source.artist);
        matches.retain(|m| {
            !is_same_artist(&source.artist, &m.album_artist, &source.own_names)
                && !(source_collective
                    && is_collective_artist(&m.album_artist)
                    && edition_key(&m.album_title) == source_edition)
        });

        let wanted: HashSet<&str> = matches.iter().flat_map(|m| &m.track_ids).map(String::as_str).collect();
        let genre_of: HashMap<&str, &str> = self
            .track_records
            .iter()
            .filter(|t| wanted.contains(t.id.as_str()))
            .map(|t| (t.id.as_str(), t.genre.as_str()))
            .collect();
        let classical: Vec<bool> = matches
            .iter()
            .map(|m| m.track_ids.iter().any(|id| genre_of.get(id.as_str()) == Some(&"Classical")))
            .collect();

        let mut ranked: Vec<(i32, AlbumComparisonMatch)> = Vec::new();
        for (mut m, classical) in matches.into_iter().zip(classical) {
            let mut people: Vec<(i32, SharedCreditPerson)> = m
                .shared_people
                .drain(..)
                .filter(|p| !is_not_a_person(&p.person_name))
                .map(|p| (person_link(&p, albums_of[&p.person_norm], classical), p))
                .collect();
            if people.is_empty() {
                continue;
            }
            people.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.person_name.cmp(&b.1.person_name)));
            let mut score: i32 = people.iter().take(5).map(|(w, _)| w).sum();
            // Anybody can appear on a sampler
            if is_collective_artist(&m.album_artist) {
                score /= 2;
            }
            m.shared_people = people.into_iter().map(|(_, p)| p).collect();
            m.shared_count = m.shared_people.len();
            m.score = score.max(0) as usize;
            ranked.push((score, m));
        }
        ranked.sort_by(|(a, x), (b, y)| {
            b.cmp(a)
                .then_with(|| y.shared_count.cmp(&x.shared_count))
                .then_with(|| y.year.cmp(&x.year))
                .then_with(|| x.album_title.cmp(&y.album_title))
                .then_with(|| x.album_key.cmp(&y.album_key))
        });

        let mut per_artist: HashMap<String, usize> = HashMap::new();
        let mut editions: HashSet<(String, String)> = HashSet::new();
        let mut out = Vec::new();
        for (score, m) in ranked {
            if out.len() >= limit || (score < STRONG && out.len() >= WEAK_FILL) {
                break;
            }
            let artist = if is_collective_artist(&m.album_artist) { String::new() } else { person_match_key(&m.album_artist) };
            if !editions.insert((edition_key(&m.album_title), artist.clone())) {
                continue;
            }
            let shown = per_artist.entry(artist).or_insert(0);
            if *shown >= 3 {
                continue;
            }
            *shown += 1;
            out.push(m);
        }
        out
    }

    /// Positions in the album list of the given matches.
    pub fn album_indices_of(&self, matches: &[AlbumComparisonMatch]) -> HashSet<usize> {
        let ids: HashSet<&str> = matches.iter().flat_map(|m| &m.track_ids).map(String::as_str).collect();
        self.track_records
            .iter()
            .zip(&self.track_to_album_index)
            .filter(|(t, &i)| i != u32::MAX && ids.contains(t.id.as_str()))
            .map(|(_, &i)| i as usize)
            .collect()
    }
}

/// Orders equally good albums differently every day, and the same way within one day.
pub(crate) fn daily_order(day: u32, source: &str, title: &str, artist: &str) -> u64 {
    // FNV-1a with a final mix, so the order does not depend on the Rust version
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for part in [day.to_string().as_str(), source, title, artist] {
        for b in part.bytes().chain([0]) {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^ (h >> 33)
}

/// Titles such as "Unknown Album" collect unrelated songs.
pub(crate) fn is_unnamed_album(title: &str) -> bool {
    is_unknown_artist_label(title) || normalize_song_key(title).is_empty() || matches!(title.trim(), "未知專輯" | "未知专辑")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn language(artist: &str, titles: &[&str], others: &[&str]) -> AlbumLanguage {
        let mut album = TitleScripts::default();
        titles.iter().for_each(|t| album.add_title(t));
        let mut all = album;
        others.iter().for_each(|t| all.add_title(t));
        album.language(artist, Some(&all))
    }

    #[test]
    fn test_album_language() {
        let mandarin = language("孫燕姿", &["天黑黑", "超快感", "Leave Me Alone"], &[]);
        let english = language("Coldplay", &["Yellow", "Trouble"], &[]);
        let japanese = language("宇多田光", &["光", "Movin' On", "真夏の通り雨"], &[]);
        // Kanji only, but the artist's other songs show that it is Japanese
        let kanji = language("宇多田光", &["道", "初恋"], &["あなた", "ともだち"]);
        let covers = language("孫燕姿", &["Up2U", "Venus"], &["天黑黑", "超快感", "開始懂了"]);
        let untitled = language("", &["Track 01", "Track 02"], &[]);
        assert_eq!(mandarin.fit(english), LanguageFit::Different);
        assert_eq!(mandarin.fit(japanese), LanguageFit::Different);
        assert_eq!(kanji.fit(japanese), LanguageFit::Same);
        assert_eq!(covers.fit(english), LanguageFit::Partly);
        assert_eq!(covers.fit(mandarin), LanguageFit::Partly);
        assert_eq!(untitled.fit(mandarin), LanguageFit::Same);
    }

    #[test]
    fn test_edition_key() {
        for other in ["Kind of Blue (Legacy Edition)", "Kind Of Blue - CD 2", "Kind of Blue [SACD]", "Kind of Blue Disc2"] {
            assert_eq!(edition_key(other), edition_key("Kind of Blue"), "{other}");
        }
        assert_ne!(edition_key("Symphony No. 5"), edition_key("Symphony No. 6"));
        assert_ne!(edition_key("Led Zeppelin II"), edition_key("Led Zeppelin"));
        assert!(!edition_key("(1990)").is_empty());
    }
}
