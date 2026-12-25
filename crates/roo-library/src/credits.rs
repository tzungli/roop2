use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use lofty::file::TaggedFileExt;
use lofty::tag::{ItemKey, Tag};
use serde::{Deserialize, Serialize};
use crate::db::TrackRecord;
use crate::matching::{fold_char_ascii_diacritic, fold_t2s_char};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreditRecord {
    pub track_id: String,
    pub album_key: String,
    pub person_name: String,
    pub person_norm: String,
    pub role: String,
    #[serde(default)]
    pub role_raw: String,
    #[serde(default = "default_source")]
    pub source: String,
    #[serde(default)]
    pub updated_at: u64,
}

fn default_source() -> String {
    "local_tag".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedCreditPerson {
    pub person_name: String,
    pub person_norm: String,
    pub src_roles: Vec<String>,
    pub cand_roles: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumComparisonMatch {
    pub album_key: String,
    pub album_title: String,
    pub album_artist: String,
    pub is_tidal: bool,
    pub tidal_album_id: Option<String>,
    pub year: Option<u32>,
    pub cover_path: Option<String>,
    pub track_ids: Vec<String>,
    pub shared_count: usize,
    pub score: usize,
    pub shared_people: Vec<SharedCreditPerson>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonCreditAlbumEntry {
    pub album_key: String,
    pub album_title: String,
    pub album_artist: String,
    pub is_tidal: bool,
    pub tidal_album_id: Option<String>,
    pub year: Option<u32>,
    pub cover_path: Option<String>,
    pub track_ids: Vec<String>,
    pub roles: Vec<String>,
    pub role_details: Vec<String>,
    pub track_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonCreditTrackEntry {
    pub track_id: String,
    pub album_key: String,
    pub album_title: String,
    pub track_title: String,
    pub artist: String,
    pub role: String,
    pub role_raw: String,
    pub is_tidal: bool,
    pub tidal_id: Option<String>,
    pub tidal_album_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonCollaborator {
    pub person_name: String,
    pub person_norm: String,
    /// Songs both took part in.
    pub shared_songs: usize,
    /// Albums that name both without telling the songs.
    pub shared_albums: usize,
    pub roles: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonCreditsBundle {
    pub person_name: String,
    pub person_norm: String,
    pub role_counts: HashMap<String, usize>,
    pub albums: Vec<PersonCreditAlbumEntry>,
    pub tracks: Vec<PersonCreditTrackEntry>,
    pub collaborators: Vec<PersonCollaborator>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreditDirectoryEntry {
    pub person_name: String,
    pub person_norm: String,
    pub roles: Vec<String>,
    pub album_count: usize,
    pub track_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CreditStatsSummary {
    pub total_credits: usize,
    pub albums_checked: usize,
    pub composer_count: usize,
    pub producer_count: usize,
    pub lyricist_count: usize,
    pub arranger_count: usize,
    pub musician_count: usize,
    pub artist_count: usize,
}

pub fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn normalize_space_lower(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_lowercase()
}

pub fn normalize_person_name(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';' | '、' | '|' | '｜'))
        .trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lowered = normalize_space_lower(trimmed);
    // Filter known non-person placeholder labels
    if matches!(
        lowered.as_str(),
        "" | "unknown" | "unknown artist" | "various" | "various artists" | "n/a" | "none" | "-" | "--"
    ) {
        return String::new();
    }
    lowered
}

/// Spelling-insensitive form of a name, used only to compare names (never stored): ignores case,
/// accents, punctuation, spaces and Traditional/Simplified differences. Names that consist of
/// symbols only are returned as they are, so they never match each other by accident.
pub fn person_match_key(raw: &str) -> String {
    let norm = normalize_person_name(raw);
    let key: String = norm
        .chars()
        .map(|ch| fold_t2s_char(fold_char_ascii_diacritic(ch)))
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    if key.is_empty() {
        norm
    } else {
        key
    }
}

/// Music publishers are companies that own the rights, not people who took part in the recording.
pub fn is_publisher_role(raw_role: &str) -> bool {
    raw_role.to_lowercase().contains("publish") || raw_role.contains("出版")
}

/// A publisher role with no musical role next to it (unlike "Composer, Publisher").
pub fn is_publisher_only_role(raw_role: &str) -> bool {
    is_publisher_role(raw_role)
        && raw_role
            .split([',', '/', ';', '&'])
            .all(|part| part.trim().is_empty() || is_publisher_role(part))
}

/// Tag names that look like a credit but hold something else: the lyrics themselves
/// (`UNSYNCEDLYRICS`, `LYRICS`) or a sort name (`COMPOSERSORT`).
pub fn is_lyrics_text_or_sort_key(raw_key: &str) -> bool {
    let k = raw_key.to_uppercase();
    if k.contains("SORT") {
        return true;
    }
    k.contains("LYRIC") && !k.contains("LYRICIST") && !k.contains("LYRICS BY") && !k.contains("LYRICSBY") && !k.contains("LYRIC BY")
}

pub fn canonical_album_key(
    is_tidal: bool,
    tidal_album_id: Option<&str>,
    album_title: &str,
    album_artist: &str,
) -> String {
    if is_tidal {
        if let Some(tid) = tidal_album_id {
            let clean = tid.trim().trim_start_matches("tidal_album_").trim_start_matches("tidal_");
            if !clean.is_empty() {
                return format!("tidal:{}", clean);
            }
        }
    }
    let title_norm = normalize_space_lower(album_title);
    let artist_norm = normalize_space_lower(album_artist);
    format!("local:{}||{}", title_norm, artist_norm)
}

pub fn canonical_album_key_for_track(t: &TrackRecord) -> String {
    let effective_artist = if t.album_artist.trim().is_empty() {
        &t.artist
    } else {
        &t.album_artist
    };
    canonical_album_key(
        t.is_tidal,
        t.tidal_album_id.as_deref(),
        &t.album,
        effective_artist,
    )
}

/// Maps raw credit/tag role strings to one of the standardized Roon-style roles:
/// `"artist" | "producer" | "composer" | "lyricist" | "arranger" | "musician" | "engineer"`.
/// Note: Compound TIDAL roles like `"Composer Lyricist"` should call `normalize_credit_roles`.
pub fn normalize_credit_roles(raw_role: &str) -> Vec<&'static str> {
    let lower = raw_role.trim().to_lowercase();
    if lower.is_empty() {
        return vec![];
    }

    // Filter non-musical administrative, visual, and fashion roles returned by album-wide TIDAL credits
    if lower.contains("hair")
        || lower.contains("make-up")
        || lower.contains("makeup")
        || lower.contains("wardrobe")
        || lower.contains("stylist")
        || lower.contains("photograph")
        || lower.contains("art direction")
        || lower.contains("artwork")
        || lower.contains("cover design")
        || lower == "design"
        || lower.contains("graphic design")
        || lower.contains("distributor")
        || lower.contains("record label")
        || lower == "label"
        || lower.contains("release coordinator")
        || lower.contains("production coordination")
        || lower.contains("contractor")
        || lower.contains("management")
        || lower.contains("publicist")
        || lower.contains("liner notes")
        || lower.contains("copyright")
        || is_publisher_only_role(&lower)
    {
        return vec![];
    }

    let mut out = Vec::new();
    let push_uniq = |vec: &mut Vec<&'static str>, r: &'static str| {
        if !vec.contains(&r) {
            vec.push(r);
        }
    };

    if lower.contains("lyric") || lower.contains("words") || lower.contains("text") || lower.contains("作詞") {
        push_uniq(&mut out, "lyricist");
    }
    if lower.contains("compos") || lower.contains("songwriter") || lower.contains("作曲") || lower == "music" {
        push_uniq(&mut out, "composer");
    }
    if lower.contains("arrang") || lower.contains("orchestrat") || lower.contains("編曲") {
        push_uniq(&mut out, "arranger");
    }
    if lower.contains("produc") && !lower.contains("coordination") || lower.contains("製作") || lower == "a&r" {
        push_uniq(&mut out, "producer");
    }
    if (lower.contains("writer") || lower.contains("author")) && !out.contains(&"lyricist") && !out.contains(&"composer") {
        push_uniq(&mut out, "composer");
    }
    if lower.contains("artist")
        || lower.contains("lead vocal")
        || lower == "vocal"
        || lower == "vocals"
        || lower == "singer"
        || lower.contains("featuring")
        || lower.contains("歌手")
        || lower.contains("主唱")
    {
        push_uniq(&mut out, "artist");
    }
    if lower.contains("engineer")
        || lower.contains("mixer")
        || lower.contains("mixing")
        || lower.contains("surround mix")
        || lower.contains("mastering")
        || lower.contains("stereo master")
        || lower.contains("recorded")
        || lower.contains("studio personnel")
        || lower.contains("混音")
        || lower.contains("母帶")
        || lower.contains("錄音")
    {
        push_uniq(&mut out, "engineer");
    }
    if !out.is_empty() {
        return out;
    }

    if lower.contains("performer")
        || lower.contains("musician")
        || lower.contains("conductor")
        || lower.contains("instrument")
        || lower.contains("guitar")
        || lower.contains("piano")
        || lower.contains("keyboard")
        || lower.contains("synth")
        || lower.contains("drum")
        || lower.contains("percussion")
        || lower.contains("bass")
        || lower.contains("violin")
        || lower.contains("viola")
        || lower.contains("cello")
        || lower.contains("sax")
        || lower.contains("trumpet")
        || lower.contains("flute")
        || lower.contains("harp")
        || lower.contains("strings")
        || lower.contains("brass")
        || lower.contains("backing vocal")
        || lower.contains("background vocal")
        || lower.contains("choir")
        || lower.contains("chorus")
        || lower.contains("program")
        || lower.contains("remix")
        || lower.contains("dj")
        || lower.contains("樂手")
        || lower.contains("演奏")
        || lower.contains("指揮")
    {
        return vec!["musician"];
    }

    // Any remaining named contributor role (specific instruments like "Cello", "Oboe", "Harmonica", etc.)
    vec!["musician"]
}

fn split_multi_delimiters(raw: &str) -> Vec<String> {
    let mut normalized = raw
        .replace('\0', "\n")
        .replace('；', ";")
        .replace('、', "\n")
        .replace('｜', "\n")
        .replace('|', "\n")
        .replace('\r', "\n")
        .replace(';', "\n");

    // Replace spaced slash and case-insensitive feat./ft. markers safely
    normalized = normalized.replace(" / ", "\n");
    for pat in [" feat. ", " feat ", " ft. ", " ft ", " featuring "] {
        let lower = normalized.to_lowercase();
        if let Some(pos) = lower.find(pat) {
            let mut next = String::with_capacity(normalized.len());
            next.push_str(&normalized[..pos]);
            next.push('\n');
            next.push_str(&normalized[pos + pat.len()..]);
            normalized = next;
        }
    }

    let mut pieces = Vec::new();
    for line in normalized.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        // Split compact `/` unless classic short token like "AC/DC" or URL
        if t.contains('/') && !t.contains("://") && !t.eq_ignore_ascii_case("AC/DC") {
            let slash_parts: Vec<&str> = t.split('/').collect();
            if slash_parts.iter().all(|p| p.trim().chars().count() >= 2) {
                for p in slash_parts {
                    split_comma_candidates(p.trim(), &mut pieces);
                }
                continue;
            }
        }
        split_comma_candidates(t, &mut pieces);
    }
    pieces
}

fn split_comma_candidates(input: &str, out: &mut Vec<String>) {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return;
    }
    // Split on full-width comma or ASCII comma when it doesn't look like ", Jr." / ", Sr." / ", Inc."
    let s = trimmed.replace('，', ", ");
    if !s.contains(',') {
        out.push(trimmed.to_string());
        return;
    }
    let parts: Vec<&str> = s.split(',').map(|p| p.trim()).collect();
    if parts.len() <= 1 {
        out.push(trimmed.to_string());
        return;
    }
    let has_honorific_suffix = parts.iter().skip(1).any(|p| {
        let low = p.to_lowercase();
        matches!(low.as_str(), "jr" | "jr." | "sr" | "sr." | "ii" | "iii" | "iv" | "inc" | "inc." | "ltd" | "ltd.")
    });
    if has_honorific_suffix {
        out.push(trimmed.to_string());
        return;
    }
    for p in parts {
        if !p.is_empty() {
            out.push(p.to_string());
        }
    }
}

/// Extracts optional trailing role note from `"Eric Clapton (Guitar)"` -> `("Eric Clapton", Some("Guitar"))`
fn parse_name_and_paren_role(token: &str) -> (String, Option<String>) {
    let t = token.trim();
    if let Some(open_idx) = t.rfind('(') {
        if t.ends_with(')') && open_idx > 1 {
            let name = t[..open_idx].trim();
            let inner = t[open_idx + 1..t.len() - 1].trim();
            // Only treat parenthetical as role when it looks like a role/instrument keyword (not disambiguation like "(TW)" or CJK alt name)
            let low = inner.to_lowercase();
            let looks_like_role = low.contains("vocal")
                || low.contains("guitar")
                || low.contains("piano")
                || low.contains("drum")
                || low.contains("bass")
                || low.contains("violin")
                || low.contains("cello")
                || low.contains("sax")
                || low.contains("synth")
                || low.contains("key")
                || low.contains("produc")
                || low.contains("arrang")
                || low.contains("compos")
                || low.contains("lyric")
                || low.contains("mix")
                || low.contains("master")
                || low.contains("conductor")
                || low.contains("orchestr")
                || low.contains("string")
                || low.contains("percussion")
                || low.contains("flute")
                || low.contains("trumpet");
            if looks_like_role && !name.is_empty() {
                return (name.to_string(), Some(inner.to_string()));
            }
        }
    }
    (t.to_string(), None)
}

fn push_credit_entry(
    out: &mut Vec<CreditRecord>,
    seen: &mut HashSet<(String, String)>,
    track_id: &str,
    album_key: &str,
    name: &str,
    role: &str,
    role_raw: &str,
    source: &str,
    updated_at: u64,
) {
    let clean_name = name.trim();
    let norm = normalize_person_name(clean_name);
    if norm.is_empty() {
        return;
    }
    let dedup_key = (norm.clone(), role.to_string());
    if !seen.insert(dedup_key) {
        return;
    }
    out.push(CreditRecord {
        track_id: track_id.to_string(),
        album_key: album_key.to_string(),
        person_name: clean_name.to_string(),
        person_norm: norm,
        role: role.to_string(),
        role_raw: role_raw.trim().to_string(),
        source: source.to_string(),
        updated_at,
    });
}

fn parse_involved_or_musician_pairs(
    raw: &str,
    default_role: &str,
    track_id: &str,
    album_key: &str,
    source: &str,
    updated_at: u64,
    out: &mut Vec<CreditRecord>,
    seen: &mut HashSet<(String, String)>,
) {
    // Handles TMCL / TIPL / IPLS paired null-delimited or "Role: Name" lines
    if raw.contains('\0') {
        let parts: Vec<&str> = raw.split('\0').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2 && parts.len() % 2 == 0 {
            for pair in parts.chunks(2) {
                let role_label = pair[0];
                let person_str = pair[1];
                if is_publisher_only_role(role_label) {
                    continue;
                }
                let roles = normalize_credit_roles(role_label);
                let eff_role = roles.first().copied().unwrap_or(default_role);
                for name in split_multi_delimiters(person_str) {
                    push_credit_entry(out, seen, track_id, album_key, &name, eff_role, role_label, source, updated_at);
                }
            }
            return;
        }
    }

    for token in split_multi_delimiters(raw) {
        if let Some((left, right)) = token.split_once(':') {
            let l = left.trim();
            let r = right.trim();
            if !l.is_empty() && !r.is_empty() && l.len() <= 40 {
                if is_publisher_only_role(l) {
                    continue;
                }
                let roles = normalize_credit_roles(l);
                let eff_role = roles.first().copied().unwrap_or(default_role);
                push_credit_entry(out, seen, track_id, album_key, r, eff_role, l, source, updated_at);
                continue;
            }
        }
        let (name, paren_role) = parse_name_and_paren_role(&token);
        if let Some(ref pr) = paren_role {
            let roles = normalize_credit_roles(pr);
            for r in roles {
                push_credit_entry(out, seen, track_id, album_key, &name, r, pr, source, updated_at);
            }
        } else {
            push_credit_entry(out, seen, track_id, album_key, &name, default_role, default_role, source, updated_at);
        }
    }
}

pub fn extract_credits_from_tag(
    tag: &Tag,
    track_id: &str,
    album_key: &str,
    source: &str,
) -> Vec<CreditRecord> {
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let ts = now_unix_secs();

    for item in tag.items() {
        let Some(text) = item.value().text() else {
            continue;
        };
        let val = text.trim();
        if val.is_empty() {
            continue;
        }

        match item.key() {
            ItemKey::TrackArtist | ItemKey::AlbumArtist => {
                for name in split_multi_delimiters(val) {
                    push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "artist", "Artist", source, ts);
                }
            }
            ItemKey::Producer => {
                for token in split_multi_delimiters(val) {
                    let (name, pr) = parse_name_and_paren_role(&token);
                    push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "producer", pr.as_deref().unwrap_or("Producer"), source, ts);
                }
            }
            ItemKey::Composer => {
                for token in split_multi_delimiters(val) {
                    let (name, pr) = parse_name_and_paren_role(&token);
                    push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "composer", pr.as_deref().unwrap_or("Composer"), source, ts);
                }
            }
            ItemKey::Lyricist | ItemKey::OriginalLyricist => {
                for token in split_multi_delimiters(val) {
                    let (name, pr) = parse_name_and_paren_role(&token);
                    push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "lyricist", pr.as_deref().unwrap_or("Lyricist"), source, ts);
                }
            }
            ItemKey::Writer => {
                for token in split_multi_delimiters(val) {
                    let (name, pr) = parse_name_and_paren_role(&token);
                    let role = pr.as_deref().and_then(|p| normalize_credit_roles(p).into_iter().next()).unwrap_or("composer");
                    push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, role, pr.as_deref().unwrap_or("Writer"), source, ts);
                }
            }
            ItemKey::Arranger => {
                for token in split_multi_delimiters(val) {
                    let (name, pr) = parse_name_and_paren_role(&token);
                    push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "arranger", pr.as_deref().unwrap_or("Arranger"), source, ts);
                }
            }
            ItemKey::Performer => {
                parse_involved_or_musician_pairs(val, "musician", track_id, album_key, source, ts, &mut out, &mut seen);
            }
            ItemKey::MusicianCredits => {
                parse_involved_or_musician_pairs(val, "musician", track_id, album_key, source, ts, &mut out, &mut seen);
            }
            ItemKey::Conductor => {
                for name in split_multi_delimiters(val) {
                    push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "musician", "Conductor", source, ts);
                }
            }
            ItemKey::Remixer => {
                for name in split_multi_delimiters(val) {
                    push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "musician", "Remixer", source, ts);
                }
            }
            ItemKey::Engineer | ItemKey::MixEngineer | ItemKey::MixDj => {
                let raw_label = match item.key() {
                    ItemKey::MixEngineer | ItemKey::MixDj => "Mixing Engineer",
                    _ => "Engineer",
                };
                for name in split_multi_delimiters(val) {
                    push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "engineer", raw_label, source, ts);
                }
            }
            ItemKey::Unknown(raw_key) => {
                let k_up = raw_key.trim().to_uppercase();
                let k_clean = k_up
                    .trim_start_matches("TXXX:")
                    .trim_start_matches("----:COM.APPLE.ITUNES:")
                    .trim();
                if is_lyrics_text_or_sort_key(k_clean) {
                    continue;
                }
                if matches!(k_clean, "INVOLVEDPEOPLE" | "TIPL" | "IPLS" | "TMCL" | "CREDITS") {
                    parse_involved_or_musician_pairs(val, "musician", track_id, album_key, source, ts, &mut out, &mut seen);
                } else if k_clean.contains("PRODUCER") || k_clean.contains("EXECUTIVE PRODUCER") {
                    for token in split_multi_delimiters(val) {
                        let (name, pr) = parse_name_and_paren_role(&token);
                        push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "producer", pr.as_deref().unwrap_or(raw_key.trim()), source, ts);
                    }
                } else if k_clean.contains("LYRIC") || k_clean == "WORDS BY" {
                    for token in split_multi_delimiters(val) {
                        let (name, pr) = parse_name_and_paren_role(&token);
                        push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "lyricist", pr.as_deref().unwrap_or(raw_key.trim()), source, ts);
                    }
                } else if k_clean.contains("ARRANG") || k_clean.contains("ORCHESTRAT") {
                    for token in split_multi_delimiters(val) {
                        let (name, pr) = parse_name_and_paren_role(&token);
                        push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "arranger", pr.as_deref().unwrap_or(raw_key.trim()), source, ts);
                    }
                } else if k_clean.contains("COMPOS") || k_clean == "SONGWRITER" {
                    for token in split_multi_delimiters(val) {
                        let (name, pr) = parse_name_and_paren_role(&token);
                        push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "composer", pr.as_deref().unwrap_or(raw_key.trim()), source, ts);
                    }
                } else if matches!(
                    k_clean,
                    "ORCHESTRA" | "ENSEMBLE" | "CHOIR" | "CHORUS" | "SOLOIST" | "SOLOISTS"
                ) {
                    let label = match k_clean {
                        "ORCHESTRA" => "Orchestra",
                        "ENSEMBLE" => "Ensemble",
                        "CHOIR" | "CHORUS" => "Choir",
                        _ => "Soloist",
                    };
                    for token in split_multi_delimiters(val) {
                        let (name, _) = parse_name_and_paren_role(&token);
                        push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "musician", label, source, ts);
                    }
                } else if matches!(
                    k_clean,
                    "GUITAR" | "PIANO" | "DRUMS" | "BASS" | "VIOLIN" | "CELLO" | "STRINGS" | "VOCALS" | "KEYBOARDS" | "SYNTHESIZER" | "SAXOPHONE" | "INSTRUMENTS"
                ) {
                    for name in split_multi_delimiters(val) {
                        push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "musician", raw_key.trim(), source, ts);
                    }
                } else if k_clean.contains("ENGINEER") || k_clean.contains("MASTER") || k_clean.contains("MIXER") {
                    for name in split_multi_delimiters(val) {
                        push_credit_entry(&mut out, &mut seen, track_id, album_key, &name, "engineer", raw_key.trim(), source, ts);
                    }
                }
            }
            _ => {}
        }
    }

    out
}

pub fn extract_credits_from_audio_file(
    file_path: &Path,
    track_id: &str,
    album_key: &str,
) -> Option<Vec<CreditRecord>> {
    let tagged_file = crate::tagged::read_tagged_file(file_path).ok()?;
    let mut combined = Vec::new();
    let mut seen = HashSet::new();

    if let Some(primary) = tagged_file.primary_tag() {
        for rec in extract_credits_from_tag(primary, track_id, album_key, "local_tag") {
            let k = (rec.person_norm.clone(), rec.role.clone());
            if seen.insert(k) {
                combined.push(rec);
            }
        }
    }
    for tag in tagged_file.tags() {
        for rec in extract_credits_from_tag(tag, track_id, album_key, "local_tag") {
            let k = (rec.person_norm.clone(), rec.role.clone());
            if seen.insert(k) {
                combined.push(rec);
            }
        }
    }

    Some(combined)
}

/// Builds baseline artist credits from TrackRecord fields (fast SQLite seed for existing/upgraded users).
pub fn extract_artist_credits_from_track(t: &TrackRecord) -> Vec<CreditRecord> {
    let album_key = canonical_album_key_for_track(t);
    let ts = now_unix_secs();
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    for name in split_multi_delimiters(&t.artist) {
        push_credit_entry(&mut out, &mut seen, &t.id, &album_key, &name, "artist", "Artist", "track_meta", ts);
    }
    if !t.album_artist.trim().is_empty() {
        for name in split_multi_delimiters(&t.album_artist) {
            push_credit_entry(&mut out, &mut seen, &t.id, &album_key, &name, "artist", "Album Artist", "track_meta", ts);
        }
    }
    out
}

pub fn parse_credit_inputs(items: &[serde_json::Value], default_source: &str) -> Vec<CreditRecord> {
    let ts = now_unix_secs();
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String, String, String)> = HashSet::new();

    for v in items {
        let track_id = v.get("trackId").or_else(|| v.get("track_id")).and_then(|x| {
            x.as_str().map(|s| s.to_string()).or_else(|| x.as_i64().map(|n| format!("tidal_{}", n)))
        }).unwrap_or_default();
        let album_key = v.get("albumKey").or_else(|| v.get("album_key")).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        let person_raw = v.get("personName").or_else(|| v.get("person_name")).and_then(|x| x.as_str()).unwrap_or("").trim();
        let role_raw_str = v.get("roleRaw").or_else(|| v.get("role_raw")).or_else(|| v.get("role")).and_then(|x| x.as_str()).unwrap_or("").trim();
        let explicit_role = v.get("role").and_then(|x| x.as_str()).unwrap_or("").trim();
        let source = v.get("source").and_then(|x| x.as_str()).unwrap_or(default_source).trim().to_string();

        if album_key.is_empty() || person_raw.is_empty() || is_publisher_only_role(role_raw_str) {
            continue;
        }
        let roles: Vec<&'static str> = if matches!(explicit_role, "artist" | "producer" | "composer" | "lyricist" | "arranger" | "musician" | "engineer") {
            vec![match explicit_role {
                "artist" => "artist",
                "producer" => "producer",
                "composer" => "composer",
                "lyricist" => "lyricist",
                "arranger" => "arranger",
                "engineer" => "engineer",
                _ => "musician",
            }]
        } else {
            normalize_credit_roles(role_raw_str)
        };

        for norm_role in roles {
            let person_norm = normalize_person_name(person_raw);
            if person_norm.is_empty() {
                continue;
            }
            let dedup = (track_id.clone(), album_key.clone(), person_norm.clone(), norm_role.to_string());
            if !seen.insert(dedup) {
                continue;
            }
            out.push(CreditRecord {
                track_id: track_id.clone(),
                album_key: album_key.clone(),
                person_name: person_raw.to_string(),
                person_norm,
                role: norm_role.to_string(),
                role_raw: role_raw_str.to_string(),
                source: source.clone(),
                updated_at: ts,
            });
        }
    }

    out
}

pub fn role_match_weight(role: &str) -> usize {
    match role {
        "producer" => 35,
        "composer" => 26,
        "lyricist" => 24,
        "arranger" => 24,
        "artist" => 28,
        "musician" => 18,
        "engineer" => 14,
        _ => 12,
    }
}

pub fn sort_roles_canonically(roles: &mut Vec<String>) {
    let rank = |r: &str| match r {
        "artist" => 0,
        "producer" => 1,
        "composer" => 2,
        "lyricist" => 3,
        "arranger" => 4,
        "musician" => 5,
        "engineer" => 6,
        _ => 9,
    };
    roles.sort_by_key(|r| (rank(r.as_str()), r.clone()));
}

pub fn dedup_roles_sorted(set: BTreeSet<String>) -> Vec<String> {
    let mut v: Vec<String> = set.into_iter().collect();
    sort_roles_canonically(&mut v);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_compound_and_instrument_roles() {
        assert_eq!(normalize_credit_roles("Composer Lyricist"), vec!["lyricist", "composer"]);
        assert_eq!(normalize_credit_roles("Executive Producer"), vec!["producer"]);
        assert_eq!(normalize_credit_roles("String Arranger"), vec!["arranger"]);
        assert_eq!(normalize_credit_roles("Acoustic Guitar"), vec!["musician"]);
        assert_eq!(normalize_credit_roles("Mixing Engineer"), vec!["engineer"]);
        assert_eq!(normalize_credit_roles("Stereo Master"), vec!["engineer"]);
        assert!(normalize_credit_roles("Art Direction").is_empty());
        assert!(normalize_credit_roles("Make-Up").is_empty());
        assert!(normalize_credit_roles("Production Coordination").is_empty());
    }

    #[test]
    fn test_split_delimiters_and_tmcl_musician_pairs() {
        let split_cjk = split_multi_delimiters("李宗盛、林夕 / 方文山; 周杰倫");
        assert_eq!(split_cjk, vec!["李宗盛", "林夕", "方文山", "周杰倫"]);

        let tmcl = "Guitar\0Eric Clapton\0Drums\0Steve Gadd";
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        parse_involved_or_musician_pairs(tmcl, "musician", "t1", "a1", "local_tag", 1, &mut out, &mut seen);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].person_name, "Eric Clapton");
        assert_eq!(out[0].role, "musician");
        assert_eq!(out[0].role_raw, "Guitar");
        assert_eq!(out[1].person_name, "Steve Gadd");
        assert_eq!(out[1].role_raw, "Drums");
    }

    #[test]
    fn test_person_match_key_ignores_spelling_differences_only() {
        assert_eq!(person_match_key("Antonín Dvořák"), person_match_key("ANTONIN DVORAK"));
        assert_eq!(person_match_key("J.S. Bach"), person_match_key("J. S. Bach"));
        assert_eq!(person_match_key("張學友"), person_match_key("张学友"));
        assert_ne!(person_match_key("張學友"), person_match_key("張學良"));
        assert_ne!(person_match_key("Jacky Cheung"), person_match_key("張學友"));
        assert_eq!(person_match_key("!!!"), "!!!");
        assert_eq!(person_match_key("Unknown Artist"), "");
    }

    #[test]
    fn test_lyrics_text_sort_names_and_publishers_are_not_people() {
        for key in ["UNSYNCEDLYRICS", "LYRICS", "COMPOSERSORT", "ALBUMARTISTSORT"] {
            assert!(is_lyrics_text_or_sort_key(key), "{key}");
        }
        for key in ["LYRICIST", "LYRICS BY", "COMPOSER", "WORDS BY"] {
            assert!(!is_lyrics_text_or_sort_key(key), "{key}");
        }

        let mut tag = Tag::new(lofty::tag::TagType::VorbisComments);
        for (key, value) in [
            ("UNSYNCEDLYRICS", "First line of the song"),
            ("COMPOSERSORT", "Bach, Johann Sebastian"),
            ("ORCHESTRA", "Berliner Philharmoniker"),
            ("WORDS BY", "林夕"),
        ] {
            tag.insert_unchecked(lofty::tag::TagItem::new(
                ItemKey::Unknown(key.to_string()),
                lofty::tag::ItemValue::Text(value.to_string()),
            ));
        }
        let mut got: Vec<(String, String, String)> = extract_credits_from_tag(&tag, "t1", "a1", "local_tag")
            .into_iter()
            .map(|c| (c.person_name, c.role, c.role_raw))
            .collect();
        got.sort();
        assert_eq!(
            got,
            vec![
                ("Berliner Philharmoniker".to_string(), "musician".to_string(), "Orchestra".to_string()),
                ("林夕".to_string(), "lyricist".to_string(), "WORDS BY".to_string()),
            ]
        );

        assert!(normalize_credit_roles("Music Publisher").is_empty());
        let items = vec![serde_json::json!({
            "trackId": "tidal_1", "albumKey": "tidal:1", "personName": "Some Music Ltd",
            "role": "musician", "roleRaw": "Music Publisher"
        })];
        assert!(parse_credit_inputs(&items, "tidal").is_empty());

        let mut out = Vec::new();
        parse_involved_or_musician_pairs("Publisher\0Some Music\0Piano\0Ann", "musician", "t", "a", "local_tag", 1, &mut out, &mut HashSet::new());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].person_name, "Ann");
    }

    #[test]
    fn test_parse_tidal_credit_inputs_compound_role() {
        let items = vec![serde_json::json!({
            "trackId": "tidal_555",
            "albumKey": "tidal:999",
            "personName": "Max Martin",
            "role": "Composer Lyricist",
            "roleRaw": "Composer Lyricist",
            "source": "tidal"
        })];
        let parsed = parse_credit_inputs(&items, "tidal");
        assert_eq!(parsed.len(), 2);
        let roles: HashSet<&str> = parsed.iter().map(|r| r.role.as_str()).collect();
        assert!(roles.contains("composer"));
        assert!(roles.contains("lyricist"));
    }
}
