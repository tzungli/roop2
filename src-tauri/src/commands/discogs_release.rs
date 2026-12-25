//! Discogs releases in the shape the album editor compares (that of MusicBrainz). Nothing is kept on
//! disk and no pictures are taken: Discogs asks that its data is not shown when older than six hours,
//! and its images may not be passed on.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use roo_library::{is_cjk_char, normalize_credit_roles};

use crate::commands::metadata::{discogs_get, plain_discogs_name};

const KEPT: usize = 24;
const KEPT_FOR: Duration = Duration::from_secs(3600);
static LOADED: Mutex<Vec<(Instant, String, Value)>> = Mutex::new(Vec::new());

/// One document of the Discogs API, kept in memory for as long as somebody compares results.
pub async fn load(path: &str) -> Result<Value, &'static str> {
    {
        let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
        loaded.retain(|(at, _, _)| at.elapsed() < KEPT_FOR);
        if let Some((_, _, v)) = loaded.iter().find(|(_, p, _)| p == path) {
            return Ok(v.clone());
        }
    }
    let reply = discogs_get(path).await?;
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if loaded.len() >= KEPT {
        loaded.remove(0);
    }
    loaded.push((Instant::now(), path.to_string(), reply.clone()));
    Ok(reply)
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("").trim()
}

fn list<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(is_cjk_char)
}

/// "十年 = Ten Years" names the same thing twice; keeps the one in the script of the local album.
fn one_title(raw: &str, chinese: bool) -> String {
    let parts: Vec<&str> = raw.split(" = ").map(str::trim).filter(|p| !p.is_empty()).collect();
    let wanted = parts.iter().find(|p| has_cjk(p) == chinese).or(parts.first());
    wanted.copied().unwrap_or("").to_string()
}

/// The main name, unless only the sleeve spells it in Chinese characters.
fn person(a: &Value) -> String {
    let (name, printed) = (plain_discogs_name(text(a, "name")), plain_discogs_name(text(a, "anv")));
    match name.as_str() {
        "Various" => "Various Artists".to_string(),
        _ if name.is_empty() || (has_cjk(&printed) && !has_cjk(&name)) => printed,
        _ => name,
    }
}

fn artist_credit(owner: &Value) -> Vec<Value> {
    let artists: Vec<&Value> = list(owner, "artists").collect();
    artists
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let join = match text(a, "join") {
                _ if i + 1 == artists.len() => String::new(),
                "" | "," => ", ".to_string(),
                word => format!(" {word} "),
            };
            let spelling = plain_discogs_name(text(a, "anv"));
            json!({ "name": person(a), "joinphrase": join, "artist": { "name": plain_discogs_name(text(a, "name")), "aliases": [{ "name": spelling }] } })
        })
        .collect()
}

fn milliseconds(duration: &str) -> Option<f64> {
    let mut seconds = 0.0;
    for part in duration.trim().split(':') {
        seconds = seconds * 60.0 + part.trim().parse::<f64>().ok()?;
    }
    (seconds > 0.0).then_some(seconds * 1000.0)
}

/// Which disc a position is on. A record has two sides: A1 and B2 are on the first, C1 on the second.
fn medium_of(position: &str) -> String {
    let p = position.trim().to_ascii_uppercase();
    if let Some((disc, number)) = p.rsplit_once(['-', '.']) {
        if !disc.is_empty() && number.starts_with(|c: char| c.is_ascii_digit()) {
            return disc.trim().to_string();
        }
    }
    let mut chars = p.chars();
    match (chars.next(), chars.next()) {
        (Some(side @ 'A'..='Z'), second) if second.is_none_or(|c| c.is_ascii_digit()) => format!("record {}", (side as u8 - b'A') / 2),
        _ => String::new(),
    }
}

struct Row<'a> {
    /// Every position the track is known by; the parts of one track have their own.
    positions: Vec<String>,
    title: String,
    entry: &'a Value,
}

/// The tracks, disc by disc, without the headings between them.
fn discs<'a>(release: &'a Value, chinese: bool) -> Vec<Vec<Row<'a>>> {
    let mut out: Vec<(String, Vec<Row<'a>>)> = Vec::new();
    let mut add = |row: Row<'a>| {
        let medium = match row.positions.iter().find(|p| !p.is_empty()) {
            Some(p) => medium_of(p),
            None => out.last().map(|(m, _)| m.clone()).unwrap_or_default(),
        };
        match out.iter_mut().find(|(m, _)| *m == medium) {
            Some((_, rows)) => rows.push(row),
            None => out.push((medium, vec![row])),
        }
    };
    for entry in list(release, "tracklist") {
        if text(entry, "type_") == "heading" {
            continue;
        }
        let title = one_title(text(entry, "title"), chinese);
        let parts: Vec<&Value> = list(entry, "sub_tracks").collect();
        let position = text(entry, "position").to_string();
        if parts.is_empty() || !position.is_empty() {
            let positions = std::iter::once(position).chain(parts.iter().map(|p| text(p, "position").to_string())).collect();
            add(Row { positions, title, entry });
            continue;
        }
        // A work with its movements, each of them a track
        for part in parts {
            let own = one_title(text(part, "title"), chinese);
            let title = if title.is_empty() { own } else { format!("{title}: {own}") };
            add(Row { positions: vec![text(part, "position").to_string()], title, entry: part });
        }
    }
    out.into_iter().map(|(_, rows)| rows).collect()
}

fn letters(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_uppercase).collect()
}

fn same_code(a: &str, b: &str) -> bool {
    let (a, b) = (letters(a), letters(b));
    !a.is_empty() && a.trim_start_matches('0') == b.trim_start_matches('0')
}

/// `barcode` and `catalog` are what the local album says; a release often lists several of each.
pub fn as_release(raw: &Value, chinese: bool, barcode: &str, catalog: &str) -> Value {
    let id = raw.get("id").map(Value::to_string).unwrap_or_default();
    let everyone = artist_credit(raw);
    let media: Vec<Value> = discs(raw, chinese)
        .iter()
        .enumerate()
        .map(|(d, rows)| {
            let tracks: Vec<Value> = rows
                .iter()
                .enumerate()
                .map(|(t, row)| {
                    let own = artist_credit(row.entry);
                    json!({ "position": t + 1, "title": row.title, "length": milliseconds(text(row.entry, "duration")),
                        "artist-credit": if own.is_empty() { &everyone } else { &own } })
                })
                .collect();
            json!({ "position": d + 1, "tracks": tracks })
        })
        .collect();

    let barcodes: Vec<String> = list(raw, "identifiers")
        .filter(|i| text(i, "type") == "Barcode")
        .map(|i| text(i, "value").chars().filter(char::is_ascii_digit).collect::<String>())
        .filter(|b| b.len() >= 8)
        .collect();
    let mut labels: Vec<(String, &str)> = list(raw, "labels")
        .map(|l| (plain_discogs_name(text(l, "name")), if text(l, "catno").eq_ignore_ascii_case("none") { "" } else { text(l, "catno") }))
        .filter(|(name, _)| !name.starts_with("Not On Label"))
        .collect();
    labels.sort_by_key(|(_, c)| !same_code(c, catalog));

    let genres = list(raw, "styles").chain(list(raw, "genres")).filter_map(Value::as_str);
    let format = list(raw, "formats").next().map(|f| {
        let kind = text(f, "name");
        match text(f, "qty") {
            "" | "1" => kind.to_string(),
            n => format!("{n}×{kind}"),
        }
    });
    let year = raw.get("year").and_then(Value::as_u64).filter(|y| *y > 0).map(|y| y.to_string()).unwrap_or_default();
    let released = text(raw, "released");
    json!({
        "id": id,
        "title": one_title(text(raw, "title"), chinese),
        "artist-credit": everyone,
        "date": if released.len() >= 4 { released } else { year.as_str() },
        "country": text(raw, "country"),
        "barcode": barcodes.iter().find(|b| same_code(b, barcode)).or(barcodes.first()),
        "label-info": labels.iter().map(|(name, c)| json!({ "label": { "name": name }, "catalog-number": c })).collect::<Vec<_>>(),
        "media": media,
        "roo": { "url": format!("https://www.discogs.com/release/{id}"), "genre": genres.collect::<Vec<_>>().join("; "),
            "format": format.unwrap_or_default() },
    })
}

/// The roles of the database for one Discogs role, and how to write it. Empty for people who made the
/// sleeve rather than the music.
fn roles_of(role: &str) -> Vec<(&'static str, String)> {
    let (base, detail) = match role.split_once('[') {
        Some((b, d)) => (b.trim(), d.trim_end_matches(']').trim()),
        None => (role.trim(), ""),
    };
    let lower = base.to_lowercase().replace('-', " ");
    const NOT_MUSIC: [&str; 47] = [
        "design", "illustrat", "sleeve", "layout", "legal", "coordinat", "ordinator", "liner", "translat", "typograph", "crew", "painting",
        "cover", "film", "camera", "cinemat", "video", "light", "technician", "interview", "booking", "advis", "concept", "research", "model",
        "authoring", "compile", "sponsor", "host", "notes", "photo", "art", "image", "graphic", "sculpt", "logo", "manage", "a&r", "supervis",
        "print", "commission", "thanks", "administrat", "contractor", "copyist", "project", "public",
    ];
    if lower.is_empty() || lower.starts_with("other") || (lower.contains("direct") && !lower.contains("music")) {
        return Vec::new();
    }
    if NOT_MUSIC.iter().any(|w| lower.split(' ').any(|word| word.starts_with(w))) && !lower.contains("arrang") {
        return Vec::new();
    }
    let known: Option<(&'static str, &str)> = match lower.as_str() {
        "written by" | "songwriter" | "words & music by" => Some(("composer", "Writer")),
        "composed by" | "music by" => Some(("composer", "Composer")),
        "lyrics by" | "words by" | "text by" | "libretto by" => Some(("lyricist", "Lyricist")),
        "arranged by" => Some(("arranger", "Arranger")),
        "producer" | "produced by" => Some(("producer", "Producer")),
        _ if ["mixed", "mastered", "remastered", "recorded", "lacquer", "edited", "engineer"].iter().any(|w| lower.starts_with(w)) => {
            Some(("engineer", base))
        }
        _ => None,
    };
    let written = |plain: &str| if detail.is_empty() { plain.to_string() } else { format!("{plain} ({detail})") };
    match known {
        Some((role, plain)) => vec![(role, written(plain))],
        None => normalize_credit_roles(base).into_iter().map(|r| (r, written(base))).collect(),
    }
}

/// "Producer, Guitar [Lead, Rhythm]" holds two roles.
fn split_roles(raw: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut depth = 0;
    for c in raw.chars() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            _ => {}
        }
        if c == ',' && depth == 0 {
            out.push(String::new());
        } else if let Some(last) = out.last_mut() {
            last.push(c);
        }
    }
    out.into_iter().map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect()
}

pub struct Person {
    /// Position among all tracks; `None` for the whole release.
    pub track: Option<usize>,
    pub name: String,
    pub role: &'static str,
    pub role_raw: String,
}

pub fn people(raw: &Value) -> Vec<Person> {
    let discs = discs(raw, false);
    let rows: Vec<&Row> = discs.iter().flatten().collect();
    let places: HashMap<String, usize> = rows
        .iter()
        .enumerate()
        .flat_map(|(i, r)| r.positions.iter().filter(|p| !p.is_empty()).map(move |p| (p.to_uppercase(), i)))
        .collect();
    let place = |p: &str| places.get(&p.trim().to_uppercase()).copied();
    // "A1 to A3, B2"; what cannot be read is left out instead of being given to every track
    let listed = |tracks: &str| -> Vec<Option<usize>> {
        if tracks.is_empty() {
            return vec![None];
        }
        let mut out: Vec<Option<usize>> = Vec::new();
        for part in tracks.split([',', ';']) {
            match part.split_once(" to ") {
                Some((from, to)) => {
                    if let (Some(a), Some(b)) = (place(from), place(to)) {
                        out.extend((a..=b).map(Some));
                    }
                }
                None => out.extend(place(part).map(Some)),
            }
        }
        out.dedup();
        out
    };
    let mut out = Vec::new();
    let mut add = |entry: &Value, tracks: &[Option<usize>]| {
        let name = person(entry);
        if name.is_empty() {
            return;
        }
        for (role, role_raw) in split_roles(text(entry, "role")).iter().flat_map(|r| roles_of(r)) {
            out.extend(tracks.iter().map(|t| Person { track: *t, name: name.clone(), role, role_raw: role_raw.clone() }));
        }
    };
    for entry in list(raw, "extraartists") {
        add(entry, &listed(text(entry, "tracks")));
    }
    for (i, row) in rows.iter().enumerate() {
        for entry in list(row.entry, "extraartists") {
            add(entry, &[Some(i)]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Value {
        json!({ "id": 77, "title": "十年 = Ten Years", "year": 1999, "released": "1999-05-00", "country": "Taiwan",
            "artists": [{ "name": "Wakin Chau (2)", "anv": "周華健*", "join": "&" }, { "name": "Band*", "anv": "", "join": "" }],
            "labels": [{ "name": "Rock Records (3)", "catno": "none" }, { "name": "Rock Records (3)", "catno": "RD-1234" }],
            "identifiers": [{ "type": "Matrix / Runout", "value": "12345678" }, { "type": "Barcode", "value": "4 710149 123456" }, { "type": "Barcode", "value": "0 77774-64452 7" }],
            "formats": [{ "name": "Vinyl", "qty": "2" }], "genres": ["Pop"], "styles": ["Ballad"],
            "tracklist": [
                { "position": "", "type_": "heading", "title": "Side one", "duration": "" },
                { "position": "A1", "type_": "track", "title": "花心 = Flower Heart", "duration": "4:32" },
                { "position": "B1", "type_": "track", "title": "Two", "duration": "", "extraartists": [{ "name": "Ann", "anv": "", "role": "Piano", "tracks": "" }] },
                { "position": "C1", "type_": "track", "title": "Three", "duration": "1:02:03", "artists": [{ "name": "Guest (5)", "anv": "", "join": "" }] },
                { "position": "", "type_": "index", "title": "Suite", "duration": "", "sub_tracks": [
                    { "position": "D1", "type_": "track", "title": "I. Slow", "duration": "2:00" }, { "position": "D2", "type_": "track", "title": "II. Fast", "duration": "3:00" }] },
                { "position": "D3", "type_": "index", "title": "Medley", "duration": "5:00", "sub_tracks": [{ "position": "D3a", "title": "x" }, { "position": "D3b", "title": "y" }] }
            ],
            "extraartists": [
                { "name": "Bob (4)", "anv": "", "role": "Written-By, Guitar [Lead, Rhythm]", "tracks": "A1 to C1" },
                { "name": "Cat", "anv": "", "role": "Producer", "tracks": "" },
                { "name": "Dan", "anv": "", "role": "Mastered By", "tracks": "D3b" },
                { "name": "Eve", "anv": "", "role": "Design, Photography By, Art Direction, Other [Make-up]", "tracks": "" },
                { "name": "Fay", "anv": "", "role": "Drums", "tracks": "Z9" }
            ] })
    }

    #[test]
    fn test_names_and_positions_are_made_plain() {
        let r = as_release(&record(), true, "0077774644527", "rd1234");
        assert_eq!((r["title"].as_str(), r["date"].as_str(), r["country"].as_str()), (Some("十年"), Some("1999-05-00"), Some("Taiwan")));
        let artists: Vec<&str> = list(&r, "artist-credit").map(|a| text(a, "name")).collect();
        assert_eq!(artists, ["周華健", "Band"]);
        assert_eq!(r["barcode"], "077774644527", "the barcode of this copy among several");
        assert_eq!((r["label-info"][0]["catalog-number"].as_str(), r["label-info"][0]["label"]["name"].as_str()), (Some("RD-1234"), Some("Rock Records")));
        assert_eq!(r["roo"]["format"], "2×Vinyl");
        let tracks: Vec<(u64, u64, &str, Option<f64>)> = list(&r, "media")
            .flat_map(|m| list(m, "tracks").map(move |t| (m["position"].as_u64().unwrap(), t["position"].as_u64().unwrap(), text(t, "title"), t["length"].as_f64())))
            .collect();
        assert_eq!(tracks, [
            (1, 1, "花心", Some(272_000.0)), (1, 2, "Two", None), (2, 1, "Three", Some(3_723_000.0)),
            (2, 2, "Suite: I. Slow", Some(120_000.0)), (2, 3, "Suite: II. Fast", Some(180_000.0)), (2, 4, "Medley", Some(300_000.0)),
        ]);
        assert_eq!(r["media"][1]["tracks"][0]["artist-credit"][0]["name"], "Guest");
        assert_eq!(as_release(&record(), false, "", "")["title"], "Ten Years");
    }

    #[test]
    fn test_several_discs() {
        for (position, medium) in [("1", ""), ("12", ""), ("1-03", "1"), ("CD2-1", "CD2"), ("2.4", "2"), ("A", "record 0"), ("B12", "record 0"), ("C1", "record 1"), ("", "")] {
            assert_eq!(medium_of(position), medium, "{position}");
        }
    }

    #[test]
    fn test_people() {
        let mut got: Vec<_> = people(&record()).into_iter().map(|p| (p.name, p.role, p.role_raw, p.track)).collect();
        got.sort();
        let row = |n: &str, r: &'static str, raw: &str, t: Option<usize>| (n.to_string(), r, raw.to_string(), t);
        assert_eq!(got, [
            row("Ann", "musician", "Piano", Some(1)),
            row("Bob", "composer", "Writer", Some(0)), row("Bob", "composer", "Writer", Some(1)), row("Bob", "composer", "Writer", Some(2)),
            row("Bob", "musician", "Guitar (Lead, Rhythm)", Some(0)), row("Bob", "musician", "Guitar (Lead, Rhythm)", Some(1)), row("Bob", "musician", "Guitar (Lead, Rhythm)", Some(2)),
            row("Cat", "producer", "Producer", None),
            row("Dan", "engineer", "Mastered By", Some(5)),
        ]);
    }
}
