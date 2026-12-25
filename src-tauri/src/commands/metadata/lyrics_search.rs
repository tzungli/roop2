//! Finds lyrics online: which entries of each source belong to the song that is playing, and
//! whether their timing fits this recording.
//!
//! Rules, from strict to loose:
//! 1. Same title and same artist: the words are right. The timing is only used when the
//!    lengths differ by less than `TIMING_TOLERANCE_SECS`; otherwise plain text is shown.
//! 2. Same title, other or unknown artist: only used when several artists' versions agree on
//!    the words (a standard, not two songs that share a title), and then as plain text.

use super::han_fold::{fold_han, fold_han_char};
use roo_library::han_traditional::both_scripts_of;
use super::*;
use roo_library::fold_char_ascii_diacritic;

/// Measured on LRCLIB entries of the same song: with lengths less than 5 s apart about 90 % of
/// the timings agree to 1.5 s, above that it drops to between 30 % and 80 %.
const TIMING_TOLERANCE_SECS: f64 = 5.0;

// =========================================================================
// Titles and names
// =========================================================================

/// Form of a title or name used only for comparing: ignores case, accents, punctuation, spaces,
/// full-width letters, hiragana/katakana and Traditional/Simplified/Japanese character forms.
pub(super) fn match_key(raw: &str) -> String {
    raw.replace('&', " and ")
        .chars()
        .map(|ch| match fold_char_ascii_diacritic(ch) {
            c @ '\u{30a1}'..='\u{30f6}' => char::from_u32(c as u32 - 0x60).unwrap_or(c),
            c => fold_han_char(c),
        })
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn is_cjk(ch: char) -> bool {
    matches!(ch, '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' | '\u{4e00}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}' | '々')
}

/// True when `text` contains one of `words`; Latin words must stand alone, so that "live" is
/// not found in "Olive" nor "mix" in "Mixed Emotions".
fn has_word(text: &str, words: &[&str]) -> bool {
    let lower = text.to_lowercase();
    words.iter().any(|w| {
        if !w.is_ascii() {
            return lower.contains(w);
        }
        lower.match_indices(w).any(|(i, _)| {
            let before = lower[..i].chars().next_back();
            let after = lower[i + w.len()..].chars().next();
            !before.is_some_and(|c| c.is_ascii_alphabetic()) && !after.is_some_and(|c| c.is_ascii_alphabetic())
        })
    })
}

/// Words that mark a note about the recording, not a part of the title.
const NOTE_WORDS: &[&str] = &[
    "feat", "ft", "featuring", "live", "version", "ver", "remaster", "remastered", "remasterd", "mix", "remix",
    "acoustic", "edit", "deluxe", "bonus", "bonus track", "stereo", "mono", "24bit", "16bit", "24-bit", "16-bit", "hi-res",
    "hires", "sacd", "xrcd", "hdcd", "hqcd", "dsd", "flac", "wav", "disc", "cd", "anniversary", "edition", "unplugged",
    "demo", "outtake", "take", "alternate", "alternatetake", "previously unreleased", "unreleased", "rehearsal",
    "single", "album version", "explicit", "clean", "re-arrange", "rearrange", "recorded", "recording", "session",
    "sessions", "soundtrack", "ost", "tv size", "theme from", "from", "with", "prod", "performed by", "cover",
    "en duo", "duet", "duo", "medley", "concert", "reprise", "karaoke", "instrumental", "off vocal",
    "翻唱", "現場", "现场", "伴奏", "純音樂", "纯音乐", "演唱會", "演唱会", "版", "預購", "精裝", "影音", "限量", "限定", "通常",
    "豪華", "初回", "主題曲", "主题曲", "片頭曲", "片尾曲", "插曲", "重唱", "合唱", "獨唱", "配唱", "ライブ", "ヴァージョン", "バージョン",
    "主題歌", "テーマ",
];

/// Recordings without the words.
const WORDLESS: &[&str] = &[
    "instrumental", "inst", "karaoke", "off vocal", "offvocal", "backing track", "伴奏", "純音樂", "纯音乐", "カラオケ", "オフボーカル",
];

/// Versions whose timing cannot be expected to follow the studio recording.
const OTHER_TAKE: &[&str] = &[
    "live", "remix", "mix", "acoustic", "unplugged", "demo", "edit", "sped up", "slowed", "concert", "dj", "現場", "现场", "演唱會",
    "演唱会", "加速", "慢速", "ライブ",
];

fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The spellings a title can be listed under; the first one is used for searching.
fn title_forms(raw: &str) -> Vec<String> {
    let decoded = decode_html_entities(raw);
    let mut text: String = decoded
        .chars()
        .map(|c| match c {
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            '\u{3000}' => ' ',
            '【' | '〔' => '[',
            '】' | '〕' => ']',
            '〜' => '~',
            _ => c,
        })
        .collect();
    let lower = text.to_ascii_lowercase();
    if let Some(ext) = [".flac", ".wav", ".mp3", ".m4a", ".alac", ".aac", ".ogg", ".dsf", ".dff", ".aiff", ".aif"]
        .iter()
        .find(|e| lower.ends_with(**e))
    {
        text.truncate(text.len() - ext.len());
    }
    // Track number: "01 - ", "15." or "09 ", but not "99 Red Balloons" or "10,000 Reasons"
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=3).contains(&digits) {
        let rest = &text[digits..];
        let body = rest.trim_start().trim_start_matches(['.', '-', '_', '、']).trim_start();
        let marked = body.len() < rest.trim_start().len();
        if !body.is_empty() && !body.starts_with(|c: char| c.is_ascii_digit()) && (marked || (text.starts_with('0') && rest.starts_with(' '))) {
            text = body.to_string();
        }
    }

    // Take the bracketed parts out: notes are dropped, the rest may be another title
    let (mut base, mut asides, mut kept) = (String::new(), Vec::new(), String::new());
    let mut rest = text.as_str();
    while let Some(open) = rest.find(['(', '[']) {
        let close = if rest[open..].starts_with('(') { ')' } else { ']' };
        let Some(len) = rest[open + 1..].find(close) else { break };
        let inner = rest[open + 1..open + 1 + len].trim();
        base.push_str(&rest[..open]);
        kept.push_str(&rest[..open]);
        if !inner.is_empty() && !has_word(inner, NOTE_WORDS) {
            asides.push(inner.to_string());
            kept.push_str(inner);
            kept.push(' ');
        }
        base.push(' ');
        rest = &rest[open + 1 + len + 1..];
    }
    base.push_str(rest);
    kept.push_str(rest);

    // " - Remastered 2011", " - Live at ...", " feat. somebody"
    let cut_notes = |s: &str| -> String {
        let mut s = squeeze(s);
        while let Some(i) = s.rfind(" - ").filter(|&i| i > 0 && has_word(&s[i + 3..], NOTE_WORDS)) {
            s.truncate(i);
        }
        let low = s.to_ascii_lowercase();
        if let Some(i) = [" feat. ", " feat ", " ft. ", " featuring "].iter().filter_map(|w| low.find(w)).min().filter(|&i| i > 0) {
            s.truncate(i);
        }
        s.trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '~')).to_string()
    };
    let (base, kept) = (cut_notes(&base), cut_notes(&kept));

    let mut out: Vec<String> = Vec::new();
    let mut add = |s: &str| {
        let s = squeeze(s);
        if !match_key(&s).is_empty() && !out.iter().any(|o| match_key(o) == match_key(&s)) {
            out.push(s);
        }
    };
    add(&base);
    add(&kept);
    asides.iter().for_each(|a| add(a));
    for (open, close) in [('「', '」'), ('《', '》'), ('『', '』')] {
        if let Some((before, after)) = base.split_once(open) {
            if let Some((inner, tail)) = after.split_once(close) {
                add(&format!("{before} {tail}"));
                add(inner);
            }
        }
    }
    for sep in [" = ", " / ", "/"] {
        if let Some((left, right)) = base.split_once(sep) {
            add(left);
            add(right);
        }
    }
    // "紅 Rouge", "牧Herdsman": the two languages apart
    if base.chars().any(is_cjk) && base.chars().any(|c| c.is_ascii_alphabetic()) {
        let part = |cjk: bool| -> String {
            base.chars().map(|c| if c.is_alphanumeric() && is_cjk(c) != cjk && !c.is_ascii_digit() { ' ' } else { c }).collect()
        };
        let (native, latin) = (part(true), part(false));
        if native.chars().filter(|c| is_cjk(*c)).count() >= 2 {
            add(&native);
        }
        if latin.chars().filter(|c| c.is_ascii_alphabetic()).count() >= 4 {
            add(&latin);
        }
    }
    if out.is_empty() {
        out.push(squeeze(raw));
    }
    out
}

fn is_no_artist(raw: &str) -> bool {
    let low = raw.trim().to_lowercase();
    is_unknown_artist(raw)
        || roo_library::is_generic_or_unknown_artist(raw)
        || (low.starts_with("var") && low.contains(" art"))
        || ["群星", "合輯", "歌手", "va"].contains(&low.as_str())
}

/// Comparable forms of every name in an artist field, which may hold several people and names
/// in two languages ("孫燕姿 (Yanzi Sun)", "A & B feat. C").
fn artist_keys(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if is_no_artist(raw) {
        return out;
    }
    let raw = decode_html_entities(raw);
    let mut add = |s: &str| {
        let k = match_key(s);
        if k.chars().count() >= 2 && !out.contains(&k) {
            out.push(k);
        }
    };
    add(&raw);
    let mut split = raw.clone();
    for sep in [" feat. ", " feat ", " Feat. ", " ft. ", " with ", " and ", " x ", " X ", "×", " vs ", " + ", "＋", "＆", "，", "；", "。"] {
        split = split.replace(sep, ",");
    }
    for variant in extract_artist_variants(&split) {
        add(&variant);
        // "孫燕姿Yanzi" written together
        if variant.chars().any(is_cjk) && variant.chars().any(|c| c.is_ascii_alphabetic()) {
            add(&variant.chars().filter(|c| is_cjk(*c)).collect::<String>());
        }
    }
    out
}

fn same_artist(a: &[String], b: &[String]) -> bool {
    a.iter().any(|x| {
        b.iter().any(|y| {
            let (short, long) = if x.len() <= y.len() { (x, y) } else { (y, x) };
            let enough = if short.chars().any(is_cjk) { 3 } else { 6 };
            short == long || (short.chars().count() >= enough && long.contains(short.as_str()))
        })
    })
}

/// Share of characters two titles have in common, in order.
fn likeness(a: &str, b: &str) -> f64 {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row = vec![0usize; b.len() + 1];
    for ca in &a {
        let mut diagonal = 0;
        for (j, cb) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if ca == cb { diagonal + 1 } else { above.max(row[j]) };
            diagonal = above;
        }
    }
    row[b.len()] as f64 / a.len().max(b.len()).max(1) as f64
}

// =========================================================================
// Lyrics text
// =========================================================================

/// The words without time stamps, one line each.
fn strip_timestamps(text: &str) -> String {
    let lines = text.trim_start_matches('\u{feff}').lines().map(|line| {
        let mut rest = line.trim();
        while let Some(inner) = rest.strip_prefix('[') {
            let Some(end) = inner.find(']') else { break };
            let tag = &inner[..end];
            let is_time = tag.starts_with(|c: char| c.is_ascii_digit()) && tag.contains(':');
            let is_header = ["ti:", "ar:", "al:", "by:", "offset:", "kana:", "hash:", "sign:", "qq:", "total:", "id:", "length:", "re:", "ve:", "language:"]
                .iter()
                .any(|h| tag.to_ascii_lowercase().starts_with(h));
            if !is_time && !is_header {
                break;
            }
            rest = inner[end + 1..].trim_start();
        }
        rest
    });
    collapse_blank_lines(&lines.collect::<Vec<_>>().join("\n"))
}

/// The lines that are sung, without the credits many Chinese sources put on top.
fn sung_lines(plain: &str) -> Vec<String> {
    plain
        .lines()
        .enumerate()
        .filter(|(i, l)| {
            let label = l.split([':', '：']).next().unwrap_or("");
            let credit = label.len() < l.len() && label.trim().chars().count() <= 12 && *i < 30;
            !credit && !(*i == 0 && l.contains(" - "))
        })
        .map(|(_, l)| match_key(l))
        .filter(|k| !k.is_empty())
        .collect()
}

#[derive(Debug, PartialEq)]
enum Words {
    Sung { synced: bool },
    /// The source says that there are no words.
    Instrumental,
    Nothing,
}

fn classify(text: &str) -> Words {
    let plain = strip_timestamps(text);
    let sung = sung_lines(&plain);
    let says_none = ["纯音乐，请欣赏", "純音樂，請欣賞", "纯音乐,请欣赏", "没有填词的纯音乐", "沒有填詞的純音樂", "此歌曲为纯音乐"]
        .iter()
        .any(|m| plain.contains(m));
    if says_none && sung.len() <= 4 {
        return Words::Instrumental;
    }
    if ["暂无歌词", "暫無歌詞", "没有歌词", "沒有歌詞", "求歌词"].iter().any(|m| plain.contains(m)) && sung.len() <= 4 {
        return Words::Nothing;
    }
    if sung.len() < 3 && sung.iter().map(|l| l.chars().count()).sum::<usize>() < 40 {
        return Words::Nothing;
    }
    let mut times: Vec<i64> = parse_lrc(text).iter().map(|l| (l.time * 10.0) as i64).collect();
    times.dedup();
    Words::Sung { synced: times.len() >= 4 && times.len() * 2 >= sung.len().min(20) }
}

/// Pairs of neighbouring words (single characters in Chinese and Japanese).
fn word_pairs(text: &str) -> HashSet<(String, String)> {
    let plain = strip_timestamps(text);
    let mut words: Vec<String> = Vec::new();
    for line in plain.lines().filter(|l| !sung_lines(&format!("\n{l}")).is_empty()) {
        let mut word = String::new();
        for ch in line.chars().chain(['\n']) {
            let key = match_key(&ch.to_string());
            if ch.is_alphanumeric() && !is_cjk(ch) {
                word.push_str(&key);
                continue;
            }
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            if is_cjk(ch) && !key.is_empty() {
                words.push(key);
            }
        }
    }
    words.windows(2).map(|w| (w[0].clone(), w[1].clone())).collect()
}

/// Whether two texts are the words of the same song (one may be shorter or misheard in places).
fn same_words(a: &HashSet<(String, String)>, b: &HashSet<(String, String)>) -> bool {
    let least = a.len().min(b.len());
    least >= 8 && a.intersection(b).count() * 5 >= least * 2
}

// =========================================================================
// Matching
// =========================================================================

/// The song that is playing.
#[derive(Clone)]
struct Wanted {
    titles: Vec<String>,
    title_keys: Vec<String>,
    /// First artist as written, for searching; empty when unknown.
    artist: String,
    artist_keys: Vec<String>,
    album_key: String,
    duration: f64,
    other_take: bool,
}

impl Wanted {
    fn new(req: &LyricsLookupRequest) -> Self {
        let mut titles = title_forms(&req.title);
        let mut keys = artist_keys(&req.artist);
        let mut artist = String::new();
        if !keys.is_empty() {
            let cleaned = clean_artist_for_lyrics(&decode_html_entities(&req.artist));
            let first = cleaned
                .split([',', ';', '/', '、', '×', '，', '&'])
                .map(str::trim)
                .find(|s| match_key(s).chars().count() >= 2)
                .unwrap_or(&cleaned);
            // Search with one language only: "Natural Q 自然捲" is listed under either name
            let native = first.split_whitespace().filter(|w| w.chars().any(is_cjk)).collect::<Vec<_>>().join(" ");
            artist = if native.chars().count() >= 2 && first.split_whitespace().any(|w| !w.chars().any(is_cjk)) { native } else { first.to_string() };
        }
        // Compilations often put the singer in the title: "Bibb, Eric / Look over yonder"
        let full = squeeze(&decode_html_entities(&req.title));
        for sep in [" / ", "/", " - ", "／"] {
            let Some((left, right)) = full.split_once(sep) else { continue };
            let left_keys = artist_keys(left);
            if left_keys.is_empty() || match_key(right).chars().count() < 2 || has_word(right, NOTE_WORDS) {
                continue;
            }
            if keys.is_empty() {
                artist = left.split(',').rev().map(str::trim).collect::<Vec<_>>().join(" ");
                keys = left_keys;
                keys.push(match_key(&artist));
            } else if !same_artist(&keys, &left_keys) {
                break;
            }
            titles = title_forms(right);
            break;
        }
        Self {
            title_keys: titles.iter().map(|t| match_key(t)).collect(),
            titles,
            artist,
            artist_keys: keys,
            album_key: match_key(&strip_edition_parens(&req.album)),
            duration: if req.duration.is_finite() { req.duration.max(0.0) } else { 0.0 },
            other_take: has_word(&req.title, OTHER_TAKE) || has_word(&req.album, &["live", "現場", "现场", "演唱會", "演唱会", "unplugged", "concert"]),
        }
    }

    fn query(&self) -> String {
        squeeze(&format!("{} {}", self.titles[0], self.artist))
    }

    fn is_cjk(&self) -> bool {
        self.query().chars().any(is_cjk)
    }

    /// Title and artist in Chinese or Japanese where known, for sources that list songs so.
    fn native_names(&self) -> (String, String) {
        let native = |s: &&String| s.chars().any(is_cjk);
        (
            self.titles.iter().find(native).unwrap_or(&self.titles[0]).clone(),
            if self.artist.chars().any(is_cjk) { None } else { self.artist_keys.iter().find(native) }.unwrap_or(&self.artist).clone(),
        )
    }

    /// Learns other names of the song or artist; returns whether anything was new.
    fn learn(&mut self, titles: &[String], artists: Vec<String>) -> bool {
        let before = self.title_keys.len() + self.artist_keys.len();
        for t in titles {
            let k = match_key(t);
            if !k.is_empty() && !self.title_keys.contains(&k) {
                self.title_keys.push(k);
                self.titles.push(t.clone());
            }
        }
        for k in artists {
            if !self.artist_keys.contains(&k) {
                self.artist_keys.push(k);
            }
        }
        self.title_keys.len() + self.artist_keys.len() > before
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Source {
    Lrclib,
    Netease,
    Kugou,
    Qq,
}

impl Source {
    fn label(self) -> &'static str {
        match self {
            Source::Lrclib => "LRCLIB",
            Source::Netease => "網易雲音樂",
            Source::Kugou => "酷狗音樂",
            Source::Qq => "QQ 音樂",
        }
    }
}

/// One entry of a source. `text` is filled in later for sources that need another request.
#[derive(Clone)]
struct Entry {
    source: Source,
    id: String,
    title: String,
    /// Translated or alternative titles the source gives.
    more_titles: Vec<String>,
    artist: String,
    album: String,
    duration: f64,
    text: Option<String>,
    instrumental: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Fit {
    /// The same song by the same artist; `timing` tells whether the time stamps can be used.
    Same { timing: bool },
    /// Same title by somebody else, or the artist is unknown.
    TitleOnly,
    No,
}

fn fit(want: &Wanted, entry: &Entry) -> Fit {
    if has_word(&entry.title, WORDLESS) && !entry.instrumental {
        return Fit::No;
    }
    let mut titles: Vec<String> = title_forms(&entry.title);
    titles.extend(entry.more_titles.iter().flat_map(|t| title_forms(t)));
    let titles: Vec<String> = titles.iter().map(|t| match_key(t)).collect();
    let gap = (want.duration > 10.0 && entry.duration > 10.0).then(|| (want.duration - entry.duration).abs());
    let exact = titles.iter().any(|t| want.title_keys.contains(t));
    let album = match_key(&strip_edition_parens(&entry.album));
    let same_album = !want.album_key.is_empty() && want.album_key == album;
    let artist_ok = same_artist(&want.artist_keys, &artist_keys(&entry.artist))
        // The same track of the same album, listed under the artist's name in another language
        || (exact && same_album && gap.is_some_and(|g| g <= 3.0));
    let title_ok = exact
        // Small spelling differences, only for the same artist and length
        || (artist_ok
            && gap.is_some_and(|g| g <= 2.5)
            && titles.iter().any(|t| {
                want.title_keys.iter().any(|w| {
                    let shorter = t.chars().count().min(w.chars().count());
                    let enough = if t.chars().any(is_cjk) { 3 } else { 6 };
                    shorter >= enough && (likeness(t, w) >= 0.75 || (shorter >= enough + 2 && (t.contains(w.as_str()) || w.contains(t.as_str()))))
                })
            }));
    if !title_ok {
        return Fit::No;
    }
    if !artist_ok {
        return Fit::TitleOnly;
    }
    let other_take = has_word(&entry.title, OTHER_TAKE);
    let tolerance = if other_take != want.other_take { 2.0 } else { TIMING_TOLERANCE_SECS };
    Fit::Same { timing: want.duration <= 10.0 || gap.is_some_and(|g| g < tolerance) }
}

/// Order among entries of the right song; higher is better.
fn preference(want: &Wanted, entry: &Entry) -> f64 {
    let gap = if want.duration > 10.0 && entry.duration > 10.0 { (want.duration - entry.duration).abs() } else { 20.0 };
    let mut score = -gap.min(60.0);
    if !want.album_key.is_empty() && match_key(&strip_edition_parens(&entry.album)) == want.album_key {
        score += 1.5;
    }
    // Prefer the script the library uses, so that Traditional titles get Traditional lyrics
    if let Some(text) = &entry.text {
        let title = &want.titles[0];
        let traditional = |t: &str| t.chars().any(is_cjk) && fold_han(t) != t;
        if want.is_cjk() && traditional(title) == traditional(text) {
            score += 2.5;
        }
    }
    score
}

struct Best {
    entry: Entry,
    synced: bool,
    /// The words come from another artist's version of the same song.
    other_version: bool,
}

/// The best entry of the right song among those whose text is known.
fn best_same(want: &Wanted, pool: &[Entry]) -> Option<Best> {
    let mut best: Option<(bool, f64, &Entry)> = None;
    let kana = |e: &Entry| e.text.as_deref().is_some_and(has_kana);
    let japanese = pool.iter().any(|e| kana(e) && matches!(fit(want, e), Fit::Same { timing: true }));
    for entry in pool {
        let Fit::Same { mut timing } = fit(want, entry) else { continue };
        let Some(text) = &entry.text else { continue };
        let Words::Sung { synced } = classify(text) else { continue };
        // KuGou names the version in the first line: "Lounge Act (1992/Live at Reading) - Nirvana"
        let heading = strip_timestamps(text).lines().next().unwrap_or("").to_string();
        if heading.contains(" - ") && !want.other_take && has_word(&heading, OTHER_TAKE) {
            timing = false;
        }
        let last = parse_lrc(text).last().map_or(0.0, |l| l.time);
        let synced = synced && timing && (want.duration <= 10.0 || last <= want.duration + 4.0);
        // Some entries spell Japanese lyrics in Latin letters
        let romanised = if japanese && !kana(entry) { 20.0 } else { 0.0 };
        let rank = (synced, preference(want, entry) - romanised, entry);
        if best.as_ref().is_none_or(|b| (rank.0, rank.1) > (b.0, b.1)) {
            best = Some(rank);
        }
    }
    best.map(|(synced, _, entry)| Best { entry: entry.clone(), synced, other_version: false })
}

/// Whether a source lists this very recording as instrumental.
fn is_instrumental(want: &Wanted, pool: &[Entry]) -> bool {
    pool.iter().any(|e| {
        let none = e.instrumental || e.text.as_deref().is_some_and(|t| classify(t) == Words::Instrumental);
        none && matches!(fit(want, e), Fit::Same { .. })
    })
}

/// Words shared by several artists' versions of a title. A title that different songs use does
/// not get a result, because its entries disagree.
fn agreed_version(want: &Wanted, pool: &[Entry]) -> Option<Best> {
    struct Version<'a> {
        entry: &'a Entry,
        singer: String,
        words: HashSet<(String, String)>,
    }
    let mut versions: Vec<Version> = Vec::new();
    for entry in pool {
        let Some(text) = &entry.text else { continue };
        let singer = match_key(&entry.artist);
        if fit(want, entry) == Fit::No || singer.is_empty() || versions.iter().any(|v| v.singer == singer) {
            continue;
        }
        if matches!(classify(text), Words::Sung { .. }) {
            versions.push(Version { entry, singer, words: word_pairs(text) });
        }
    }
    let supporters = |v: &Version| versions.iter().filter(|o| same_words(&v.words, &o.words)).count();
    let lead = versions
        .iter()
        .map(|v| (supporters(v), preference(want, v.entry), v))
        .max_by(|a, b| (a.0, a.1).partial_cmp(&(b.0, b.1)).unwrap_or(std::cmp::Ordering::Equal))?;
    let (agree, total) = (lead.0, versions.len());
    // Long titles are rarely shared by two songs
    let long_title = want.title_keys[0].chars().count() >= if want.title_keys[0].chars().any(is_cjk) { 5 } else { 14 };
    // and titles of one or two characters often are
    let short_title = want.title_keys[0].chars().count() <= 2;
    let enough = agree >= if short_title { 4 } else { 3 } || (agree == 2 && long_title);
    (enough && agree * 5 >= total * 4).then(|| Best { entry: lead.2.entry.clone(), synced: false, other_version: true })
}

// =========================================================================
// Sources
// =========================================================================

/// Keeps count of the requests of one lookup and of sources that did not answer.
struct Session {
    requests: std::sync::atomic::AtomicUsize,
    complete: std::sync::atomic::AtomicBool,
}

impl Session {
    async fn get(&self, limiter: &HostRateLimiter, request: reqwest::RequestBuilder) -> Option<serde_json::Value> {
        let answer = self.try_get(limiter, request).await;
        if answer.is_none() {
            self.complete.store(false, Ordering::Relaxed);
        }
        answer
    }

    async fn try_get(&self, limiter: &HostRateLimiter, request: reqwest::RequestBuilder) -> Option<serde_json::Value> {
        if limiter.cooldown_remaining_ms() > 0 {
            return None;
        }
        self.requests.fetch_add(1, Ordering::Relaxed);
        let resp = match limiter.send(request.timeout(std::time::Duration::from_secs(6)), false).await {
            Ok(resp) => resp,
            Err(HostError::Busy) => return None,
            Err(HostError::Network) => {
                // Do not make every following song wait for a source that is down
                limiter.trigger_cooldown(20_000);
                return None;
            }
        };
        if !resp.status().is_success() {
            return None;
        }
        resp.json().await.ok()
    }
}

fn text_of(v: &serde_json::Value, key: &str) -> String {
    v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36";

/// LRCLIB returns the lyrics together with the search results.
async fn search_lrclib(session: &Session, title: &str, artist: &str) -> Vec<Entry> {
    // A Chinese song may be listed in the other script only
    for (title, artist) in both_scripts_of(title, artist) {
        let found = ask_lrclib(session, &title, &artist).await;
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

async fn ask_lrclib(session: &Session, title: &str, artist: &str) -> Vec<Entry> {
    let mut url = format!("https://lrclib.net/api/search?track_name={}", urlencoding::encode(title));
    if !artist.is_empty() {
        url.push_str(&format!("&artist_name={}", urlencoding::encode(artist)));
    }
    let request = shared_http_client()
        .get(url)
        .header("User-Agent", concat!("rooPlayer/", env!("CARGO_PKG_VERSION")));
    let Some(json) = session.get(&LRCLIB_LIMITER, request).await else { return Vec::new() };
    let hits = json.as_array().cloned().unwrap_or_default();
    hits.iter()
        .map(|h| Entry {
            source: Source::Lrclib,
            id: h.get("id").map(|v| v.to_string()).unwrap_or_default(),
            title: text_of(h, "trackName"),
            more_titles: Vec::new(),
            artist: text_of(h, "artistName"),
            album: text_of(h, "albumName"),
            duration: h.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0),
            text: [text_of(h, "syncedLyrics"), text_of(h, "plainLyrics")].into_iter().find(|t| !t.trim().is_empty()),
            instrumental: h.get("instrumental").and_then(|v| v.as_bool()).unwrap_or(false),
        })
        .collect()
}

async fn search_netease(session: &Session, query: &str) -> Vec<Entry> {
    let url = format!(
        "https://music.163.com/api/search/get/web?s={}&type=1&offset=0&limit=10",
        urlencoding::encode(&fold_han(query))
    );
    session.requests.fetch_add(1, Ordering::Relaxed);
    let Some(json) = fetch_netease_json(shared_http_client(), &url).await else {
        session.complete.store(false, Ordering::Relaxed);
        return Vec::new();
    };
    let songs = json.pointer("/result/songs").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let names = |v: Option<&serde_json::Value>| -> Vec<String> {
        v.and_then(|x| x.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().or_else(|| x.get("name")?.as_str())).map(str::to_string).collect())
            .unwrap_or_default()
    };
    songs
        .iter()
        .map(|s| Entry {
            source: Source::Netease,
            id: s.get("id").map(|v| v.to_string()).unwrap_or_default(),
            title: text_of(s, "name"),
            more_titles: names(s.get("transNames")),
            artist: names(s.get("artists")).join(", "),
            album: s.pointer("/album/name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            duration: s.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0,
            text: None,
            instrumental: false,
        })
        .collect()
}

/// KuGou's lyrics search lists the lyrics files themselves, with the length they were timed to.
async fn search_kugou(session: &Session, title: &str, artist: &str, duration: f64) -> Vec<Entry> {
    let keyword = if artist.is_empty() { fold_han(title) } else { fold_han(&format!("{artist} - {title}")) };
    let url = format!(
        "http://lyrics.kugou.com/search?ver=1&man=yes&client=pc&keyword={}&duration={}&hash=",
        urlencoding::encode(&keyword),
        (duration * 1000.0) as u64
    );
    let request = shared_http_client().get(url).header("User-Agent", BROWSER_UA);
    let Some(json) = session.get(&KUGOU_LIMITER, request).await else { return Vec::new() };
    kugou_entries(&json)
}

fn kugou_entries(json: &serde_json::Value) -> Vec<Entry> {
    let hits = json.get("candidates").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    hits.iter()
        .map(|c| Entry {
            source: Source::Kugou,
            id: format!("{}/{}", text_of(c, "id"), text_of(c, "accesskey")),
            title: text_of(c, "song"),
            more_titles: Vec::new(),
            artist: text_of(c, "singer"),
            album: String::new(),
            duration: c.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0,
            text: None,
            instrumental: false,
        })
        .collect()
}

/// The way round through KuGou's song catalogue, which also finds singers under other spellings
/// ("Arthur \"Big Boy\" Crudup"); it needs one request more. Asks in the original
/// spelling, as folding turns the Japanese 浜 into a character KuGou does not take for the same.
async fn search_kugou_songs(session: &Session, want: &Wanted, title: &str, artist: &str) -> Vec<Entry> {
    let url = format!(
        "http://mobilecdn.kugou.com/api/v3/search/song?format=json&keyword={}&page=1&pagesize=8&showtype=1",
        urlencoding::encode(&format!("{title} {artist}"))
    );
    let request = shared_http_client().get(url).header("User-Agent", BROWSER_UA);
    let Some(json) = session.get(&KUGOU_LIMITER, request).await else { return Vec::new() };
    let songs = json.pointer("/data/info").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let candidate = songs
        .iter()
        .map(|s| Entry {
            source: Source::Kugou,
            id: text_of(s, "hash"),
            title: text_of(s, "songname"),
            more_titles: Vec::new(),
            artist: text_of(s, "singername"),
            album: text_of(s, "album_name"),
            duration: s.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0),
            text: None,
            instrumental: false,
        })
        .filter(|e| matches!(fit(want, e), Fit::Same { .. }))
        .max_by(|a, b| preference(want, a).total_cmp(&preference(want, b)));
    let Some(song) = candidate else { return Vec::new() };
    let url = format!(
        "http://krcs.kugou.com/search?ver=1&man=yes&client=mobi&keyword=&duration={}&hash={}",
        (song.duration * 1000.0) as u64,
        urlencoding::encode(&song.id)
    );
    let request = shared_http_client().get(url).header("User-Agent", BROWSER_UA);
    let Some(json) = session.get(&KUGOU_LIMITER, request).await else { return Vec::new() };
    kugou_entries(&json)
}

/// QQ Music's suggestion list: at most four songs, without their length.
async fn search_qq(session: &Session, query: &str) -> Vec<Entry> {
    let url = format!(
        "https://c.y.qq.com/splcloud/fcgi-bin/smartbox_new.fcg?format=json&key={}",
        urlencoding::encode(&fold_han(query))
    );
    let request = shared_http_client().get(url).header("Referer", "https://y.qq.com/").header("User-Agent", BROWSER_UA);
    let Some(json) = session.get(&QQ_LIMITER, request).await else { return Vec::new() };
    let songs = json.pointer("/data/song/itemlist").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    songs
        .iter()
        .map(|s| Entry {
            source: Source::Qq,
            id: text_of(s, "mid"),
            title: text_of(s, "name"),
            more_titles: Vec::new(),
            artist: text_of(s, "singer"),
            album: String::new(),
            duration: 0.0,
            text: None,
            instrumental: false,
        })
        .collect()
}

async fn load_text(session: &Session, entry: &mut Entry) {
    let client = shared_http_client();
    let text = match entry.source {
        Source::Lrclib => return,
        Source::Netease => {
            let url = format!("https://music.163.com/api/song/lyric?os=pc&id={}&lv=-1&kv=-1&tv=-1", entry.id);
            session.requests.fetch_add(1, Ordering::Relaxed);
            let json = fetch_netease_json(client, &url).await;
            if json.is_none() {
                session.complete.store(false, Ordering::Relaxed);
            }
            let json = json.unwrap_or_default();
            entry.instrumental = json.get("nolyric").and_then(|v| v.as_bool()).unwrap_or(false);
            json.pointer("/lrc/lyric").and_then(|v| v.as_str()).unwrap_or("").to_string()
        }
        Source::Kugou => {
            let (id, key) = entry.id.split_once('/').unwrap_or((&entry.id, ""));
            let url = format!(
                "http://lyrics.kugou.com/download?ver=1&client=pc&id={}&accesskey={}&fmt=lrc&charset=utf8",
                urlencoding::encode(id),
                urlencoding::encode(key)
            );
            let json = session.get(&KUGOU_LIMITER, client.get(url).header("User-Agent", BROWSER_UA)).await.unwrap_or_default();
            decode_base64_utf8(&text_of(&json, "content"))
        }
        Source::Qq => {
            let url = format!(
                "https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={}&format=json&g_tk=5381&nobase64=1",
                urlencoding::encode(&entry.id)
            );
            let request = client.get(url).header("Referer", "https://y.qq.com/").header("User-Agent", BROWSER_UA);
            let json = session.get(&QQ_LIMITER, request).await.unwrap_or_default();
            decode_html_entities(&text_of(&json, "lyric"))
        }
    };
    entry.text = Some(text.trim_start_matches('\u{feff}').trim().to_string());
}

/// Downloads the text of the most promising entries: those of the right song, best timing
/// first, until one has synced lyrics.
async fn load_best(session: &Session, want: &Wanted, entries: &mut [Entry], most: usize) {
    let mut order: Vec<(bool, f64, usize)> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.text.is_none())
        .filter_map(|(i, e)| match fit(want, e) {
            Fit::Same { timing } => Some((timing, preference(want, e), i)),
            _ => None,
        })
        .collect();
    order.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    for (_, _, i) in order.into_iter().take(most) {
        load_text(session, &mut entries[i]).await;
        if best_same(want, &entries[i..=i]).is_some_and(|b| b.synced) || is_instrumental(want, &entries[i..=i]) {
            break;
        }
    }
}

/// Asks KKBOX's catalogue, which lists most Asian artists and songs in both languages, how the
/// song and the artist are called: "Yanzi Sun" is 孫燕姿, "Xin Ai Bao Bei" is 心愛寶貝.
async fn learn_names(session: &Session, want: &mut Wanted) -> bool {
    if want.artist.is_empty() || !KKBOX_LIMITER.acquire().await {
        return false;
    }
    session.requests.fetch_add(1, Ordering::Relaxed);
    let endpoint = format!("/search?q={}&type=track&territory=TW&limit=5", urlencoding::encode(&want.query()));
    let Ok(json) = crate::commands::kkbox::kkbox_api(endpoint, None).await else { return false };
    let tracks = json.pointer("/tracks/data").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let (mut titles, mut artists) = (Vec::new(), Vec::new());
    for (rank, track) in tracks.iter().enumerate() {
        let singer = artist_keys(track.pointer("/album/artist/name").and_then(|v| v.as_str()).unwrap_or(""));
        if !same_artist(&want.artist_keys, &singer) {
            continue;
        }
        artists.extend(singer);
        let forms = title_forms(&text_of(track, "name"));
        let gap = (track.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0 - want.duration).abs();
        let same_title = forms.iter().any(|f| want.title_keys.contains(&match_key(f)));
        // A Latin title whose first result is a Chinese or Japanese one of the same length
        let translated = rank == 0 && gap <= 2.5 && !want.titles[0].chars().any(is_cjk) && forms[0].chars().any(is_cjk);
        if same_title || translated {
            titles.extend(forms);
        }
    }
    want.learn(&titles, artists)
}

pub(super) struct Outcome {
    pub(super) found: Option<LyricsLookupResponse>,
    /// Every source that was asked gave an answer.
    pub(super) complete: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) requests: usize,
}

pub(super) async fn find_online(req: &LyricsLookupRequest) -> Outcome {
    let session = Session { requests: 0.into(), complete: true.into() };
    let found = search(&session, req).await;
    Outcome {
        found,
        complete: session.complete.load(Ordering::Relaxed),
        requests: session.requests.load(Ordering::Relaxed),
    }
}

fn wordless_response(source: &str) -> LyricsLookupResponse {
    LyricsLookupResponse { instrumental: true, ..make_lyrics_resp(source, None, None) }
}

fn respond(best: Best) -> LyricsLookupResponse {
    let entry = best.entry;
    let text = entry.text.unwrap_or_default();
    let mut source = entry.source.label().to_string();
    if best.other_version {
        source.push_str("（其他歌手版本）");
    }
    LyricsLookupResponse {
        matched: format!("{} | {} | {:.0}s", entry.title, entry.artist, entry.duration),
        ..make_lyrics_resp(&source, best.synced.then(|| text.clone()), Some(strip_timestamps(&text)))
    }
}

async fn search(session: &Session, req: &LyricsLookupRequest) -> Option<LyricsLookupResponse> {
    if has_word(&req.title, WORDLESS) {
        return Some(wordless_response(""));
    }
    let mut want = Wanted::new(req);
    let mut pool: Vec<Entry> = Vec::new();

    // Looks at everything collected so far; `true` ends the search early
    macro_rules! finish_if_synced {
        () => {
            if let Some(best) = best_same(&want, &pool).filter(|b| b.synced) {
                return Some(respond(best));
            }
            if best_same(&want, &pool).is_none() {
                if let Some(e) = pool.iter().find(|e| is_instrumental(&want, std::slice::from_ref(*e))) {
                    return Some(wordless_response(e.source.label()));
                }
            }
        };
    }

    // 1. LRCLIB; for Chinese and Japanese songs KuGou at the same time, which has more of them
    let kugou = |want: Wanted, title: String, artist: String| async move {
        let mut entries = search_kugou(session, &title, &artist, want.duration).await;
        if !entries.iter().any(|e| matches!(fit(&want, e), Fit::Same { .. })) && !artist.is_empty() {
            entries.extend(search_kugou_songs(session, &want, &title, &artist).await);
        }
        load_best(session, &want, &mut entries, 2).await;
        entries
    };
    let chinese = want.artist.chars().any(is_cjk) || (want.artist.is_empty() && want.is_cjk());
    if chinese {
        let (a, b) = tokio::join!(
            search_lrclib(session, &want.titles[0], &want.artist),
            kugou(want.clone(), want.titles[0].clone(), want.artist.clone())
        );
        pool.extend(a);
        pool.extend(b);
        finish_if_synced!();
    } else {
        pool.extend(search_lrclib(session, &want.titles[0], &want.artist).await);
        finish_if_synced!();
        // The artist may be better known under a Chinese or Japanese name
        learn_names(session, &mut want).await;
        finish_if_synced!();
        let (title, artist) = want.native_names();
        pool.extend(kugou(want.clone(), title, artist).await);
        finish_if_synced!();
    }

    // 2. NetEase, which allows only few requests, and QQ Music, which does not tell the length
    let (title, artist) = want.native_names();
    let query = format!("{title} {artist}");
    let mut entries = search_netease(session, &query).await;
    load_best(session, &want, &mut entries, 2).await;
    pool.extend(entries);
    finish_if_synced!();
    if best_same(&want, &pool).is_none() && query.chars().any(is_cjk) {
        let mut entries = search_qq(session, &query).await;
        load_best(session, &want, &mut entries, 1).await;
        pool.extend(entries);
    }

    // 3. Entries that list a Chinese or Japanese artist under another name
    if best_same(&want, &pool).is_none() && chinese && pool.iter().any(|e| fit(&want, e) == Fit::TitleOnly) && learn_names(session, &mut want).await {
        load_best(session, &want, &mut pool, 1).await;
        finish_if_synced!();
    }
    if let Some(best) = best_same(&want, &pool) {
        return Some(respond(best));
    }

    // 4. Other artists' versions of the same song. Not for classical works, whose movements
    // share names such as "Allegro" and are rarely sung.
    if req.genre.eq_ignore_ascii_case("classical") || want.title_keys[0].chars().count() < 2 {
        return None;
    }
    for title in want.titles.clone().iter().take(2) {
        pool.extend(search_lrclib(session, title, "").await);
        finish_if_synced!();
        if best_same(&want, &pool).is_some() || agreed_version(&want, &pool).is_some() {
            break;
        }
    }
    if let Some(best) = best_same(&want, &pool).or_else(|| agreed_version(&want, &pool)) {
        return Some(respond(best));
    }
    if want.is_cjk() {
        let mut singers: HashSet<String> = HashSet::new();
        for entry in pool.iter_mut() {
            if entry.text.is_none() && singers.len() < 4 && fit(&want, entry) == Fit::TitleOnly && singers.insert(match_key(&entry.artist)) {
                load_text(session, entry).await;
            }
        }
        return agreed_version(&want, &pool).map(respond);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(title: &str, artist: &str, album: &str, duration: f64) -> Wanted {
        Wanted::new(&LyricsLookupRequest {
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            duration,
            file_path: None,
            genre: String::new(),
        })
    }

    fn entry(title: &str, artist: &str, duration: f64, text: &str) -> Entry {
        Entry {
            source: Source::Lrclib,
            id: String::new(),
            title: title.into(),
            more_titles: Vec::new(),
            artist: artist.into(),
            album: String::new(),
            duration,
            text: (!text.is_empty()).then(|| text.to_string()),
            instrumental: false,
        }
    }

    const SYNCED: &str = "[00:10.00]one two three four\n[00:15.00]five six seven\n[00:20.00]eight nine ten\n[00:25.00]eleven twelve thirteen\n[00:30.00]fourteen fifteen";

    #[test]
    fn titles_lose_notes_but_keep_their_words() {
        for (raw, first) in [
            ("Hotel California - 2013 Remaster", "Hotel California"),
            ("See You Again (feat. Charlie Puth)", "See You Again"),
            ("Only You feat. Somebody", "Only You"),
            ("妖怪人間 (LIVE)", "妖怪人間"),
            ("01 - 晴天.flac", "晴天"),
            ("09 Apollon", "Apollon"),
            ("99 Red Balloons", "99 Red Balloons"),
            ("7 Years", "7 Years"),
            ("１９４９", "1949"),
            ("Olive (Alive)", "Olive"),
            ("Take The &quot;A&quot; Train", "Take The \"A\" Train"),
        ] {
            assert_eq!(title_forms(raw)[0], first, "{raw}");
        }
        assert!(title_forms("Be True To Me (Sabor A Mi)").contains(&"Sabor A Mi".to_string()));
        assert!(title_forms("牧Herdsman").contains(&"Herdsman".to_string()));
        assert!(title_forms("(I Love You) For Sentimental Reasons").contains(&"I Love You For Sentimental Reasons".to_string()));
    }

    #[test]
    fn names_match_across_scripts_and_lists() {
        for (a, b) in [
            ("孫燕姿 (Yanzi Sun)", "Yanzi Sun"),
            ("龍千玉", "龙千玉"),
            ("Beyoncé", "Beyonce"),
            ("Wiz Khalifa, Charlie Puth", "Charlie Puth"),
            ("Natural Q 自然捲", "自然卷"),
            ("Peter, Paul and Mary", "Peter, Paul & Mary"),
        ] {
            assert!(same_artist(&artist_keys(a), &artist_keys(b)), "{a} = {b}");
        }
        assert!(!same_artist(&artist_keys("王菲"), &artist_keys("方大同")));
        assert!(artist_keys("Varius Artusts").is_empty() && artist_keys("群星").is_empty());
    }

    #[test]
    fn timing_is_only_used_for_the_same_length() {
        let want = wanted("紅豆", "王菲", "唱遊", 257.0);
        assert_eq!(fit(&want, &entry("红豆", "王菲", 256.0, "")), Fit::Same { timing: true });
        assert_eq!(fit(&want, &entry("红豆", "王菲", 266.0, "")), Fit::Same { timing: false });
        assert_eq!(fit(&want, &entry("红豆 (Live)", "王菲", 261.0, "")), Fit::Same { timing: false });
        assert_eq!(fit(&want, &entry("红豆", "方大同", 257.0, "")), Fit::TitleOnly);
        assert_eq!(fit(&want, &entry("红豆 (伴奏)", "王菲", 257.0, "")), Fit::No);
        assert_eq!(fit(&want, &entry("红豆生南国", "王菲", 257.0, "")), Fit::No);

        let far = [entry("红豆", "王菲", 280.0, SYNCED)];
        assert!(!best_same(&want, &far).unwrap().synced);
        let both = [entry("红豆", "王菲", 280.0, SYNCED), entry("红豆", "王菲", 258.0, SYNCED)];
        let best = best_same(&want, &both).unwrap();
        assert!(best.synced && best.entry.duration == 258.0);
    }

    #[test]
    fn other_versions_need_to_agree() {
        let want = wanted("Moon River", "noon", "", 238.0);
        let a = "moon river wider than a mile\nI'm crossing you in style some day\noh dream maker you heart breaker";
        let b = "a completely different set of words\nabout something that has nothing to do\nwith any water in the world at all";
        let agree = [entry("Moon River", "A Singer", 160.0, a), entry("Moon River", "B Singer", 170.0, a), entry("Moon River", "C Singer", 180.0, a)];
        let best = agreed_version(&want, &agree).unwrap();
        assert!(best.other_version && !best.synced);
        let mixed = [agree[0].clone(), agree[1].clone(), entry("Moon River", "D", 200.0, b), entry("Moon River", "E", 238.0, b)];
        assert!(agreed_version(&want, &mixed).is_none());
    }

    #[test]
    fn text_without_words_is_not_lyrics() {
        assert_eq!(classify("[00:00.00]作曲 : 某人\n[00:05.00]纯音乐，请欣赏"), Words::Instrumental);
        assert_eq!(classify("[00:00.00] 作词 : 某人\n[00:01.00] 作曲 : 某人"), Words::Nothing);
        assert_eq!(classify(SYNCED), Words::Sung { synced: true });
        assert_eq!(strip_timestamps("\u{feff}[ti:x]\n[00:10.00][00:20.00]word"), "word");
    }

    #[test]
    fn singer_in_the_title_of_a_compilation() {
        let want = wanted("Bibb, Eric / Look over yonder", "Various Artists", "", 152.0);
        assert_eq!(want.titles[0], "Look over yonder");
        assert!(same_artist(&want.artist_keys, &artist_keys("Eric Bibb")));
    }
}
