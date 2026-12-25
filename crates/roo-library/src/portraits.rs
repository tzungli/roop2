//! Whose picture is it? Picks the right artist out of a search, and finds stored pictures that
//! belong to somebody else.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::credits::person_match_key;
use crate::han_fold::fold_han;
use crate::identity::name_similarity;
use crate::relations::is_han_or_kana;

/// How much better known an artist has to be than others of the same name.
const FAR_BETTER_KNOWN: f64 = 10.0;

fn key(name: &str) -> String {
    fold_han(&person_match_key(name))
}

/// "孫燕姿 (Yanzi Sun)" is also "孫燕姿" and "Yanzi Sun". Guests are not the artist.
fn spellings(name: &str) -> HashSet<String> {
    let mut out = HashSet::from([key(name)]);
    if let Some((bare, inside)) = name.split_once(['(', '（', '[', '【']) {
        out.insert(key(bare));
        let inside = inside.split([')', '）', ']', '】']).next().unwrap_or("").trim();
        if name.trim_end().ends_with([')', '）', ']', '】']) {
            out.insert(key(inside));
        }
    } else if let Some((wide, latin)) = crate::artist_relations::two_spellings(name) {
        out.extend([key(&wide), key(&latin)]);
    }
    out.retain(|k| k.chars().any(char::is_alphanumeric));
    out
}

/// The same name, apart from case, accents, punctuation and a second spelling in brackets.
pub fn is_same_artist_name(a: &str, b: &str) -> bool {
    !spellings(a).is_disjoint(&spellings(b))
}

/// The search hit with this name that has a picture. `hits` are the names of an artist, the
/// address of the picture and how well known the artist is. Several artists of the same name
/// give nothing, unless one is by far the best known.
pub fn picture_of_artist(name: &str, hits: &[(Vec<String>, String, f64)]) -> Option<String> {
    let mut found: Vec<(&str, f64)> = Vec::new();
    for (names, picture, known) in hits {
        if !picture.is_empty() && names.iter().any(|n| is_same_artist_name(name, n)) && !found.iter().any(|(p, _)| p == picture) {
            found.push((picture, *known));
        }
    }
    found.sort_by(|a, b| b.1.total_cmp(&a.1));
    match found[..] {
        [] => None,
        [(_, first), (_, second), ..] if first < second.max(1.0) * FAR_BETTER_KNOWN => None,
        [(picture, _), ..] => Some(picture.to_string()),
    }
}

/// What tells pictures apart. TIDAL pictures come as an id or as an address in some size.
pub fn picture_id(url: &str) -> String {
    let url = url.trim();
    url.split_once("resources.tidal.com/images/")
        .and_then(|(_, rest)| rest.rsplit_once('/'))
        .map_or_else(|| url.to_string(), |(id, _)| id.replace('/', "-").to_lowercase())
}

/// An address that Deezer gives artists without a picture.
fn is_blank(url: &str) -> bool {
    url.contains("/images/artist//")
}

fn wide_part(name: &str) -> Vec<Vec<char>> {
    let close: String = name.chars().filter(|c| !c.is_whitespace() && !matches!(c, '·' | '・')).collect();
    fold_han(&close).split(|c: char| !is_han_or_kana(c)).filter(|s| !s.is_empty()).map(|s| s.chars().collect()).collect()
}

fn latin_words(name: &str) -> Vec<String> {
    name.split(|c: char| !c.is_alphanumeric() || is_han_or_kana(c))
        .map(person_match_key)
        .filter(|w| w.chars().count() > 1 && !["cv", "feat", "ft", "the", "and", "with", "of", "vs"].contains(&w.as_str()))
        .collect()
}

/// `None` when the names have no script in common.
fn look_different(a: &str, b: &str) -> Option<bool> {
    let (wide_a, wide_b) = (wide_part(a), wide_part(b));
    let (latin_a, latin_b) = (latin_words(a), latin_words(b));
    let long = |parts: &[Vec<char>]| parts.iter().any(|p| p.len() > 1);
    let wide = (long(&wide_a) && long(&wide_b)).then(|| {
        let pairs: HashSet<&[char]> = wide_a.iter().flat_map(|p| p.windows(2)).collect();
        !wide_b.iter().flat_map(|p| p.windows(2)).any(|p| pairs.contains(p))
    });
    let latin = (!latin_a.is_empty() && !latin_b.is_empty()).then(|| {
        let (whole_a, whole_b) = (latin_a.concat(), latin_b.concat());
        !latin_a.iter().any(|w| latin_b.contains(w))
            && !whole_a.contains(&whole_b)
            && !whole_b.contains(&whole_a)
            && name_similarity(&whole_a, &whole_b) < 0.6
    });
    match (wide, latin) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(true) && b.unwrap_or(true)),
    }
}

/// Certain that these are two people. `other_names` gives the match keys of an artist's names.
fn are_different(a: &str, b: &str, other_names: &dyn Fn(&str) -> HashSet<String>) -> bool {
    if is_same_artist_name(a, b) {
        return false;
    }
    let names = |name: &str| -> HashSet<String> { other_names(name).iter().map(|n| fold_han(n)).chain([key(name)]).collect() };
    let (names_a, names_b) = (names(a), names(b));
    if !names_a.is_disjoint(&names_b) {
        return false;
    }
    look_different(a, b).unwrap_or_else(|| {
        // "Hebe Tien" is known as 田馥甄 and as nothing like 劉虹嬅
        let verdicts: Vec<bool> =
            names_b.iter().filter_map(|n| look_different(a, n)).chain(names_a.iter().filter_map(|n| look_different(n, b))).collect();
        !verdicts.is_empty() && verdicts.iter().all(|different| *different)
    })
}

/// Names whose stored picture belongs to somebody else. Only what is certain: the owner of the
/// picture is known and is another person, or people who are not the same share one picture.
///
/// `stored` are names with their picture, `owners` the artists TIDAL lists for a `picture_id`.
pub fn misplaced_portraits(
    stored: &[(String, String)],
    owners: &HashMap<String, HashSet<String>>,
    other_names: &dyn Fn(&str) -> HashSet<String>,
) -> Vec<String> {
    let mut by_picture: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    let mut out: Vec<String> = Vec::new();
    for (name, url) in stored.iter().filter(|(_, url)| !url.is_empty()) {
        if is_blank(url) {
            out.push(name.clone());
        } else {
            by_picture.entry(picture_id(url)).or_default().push(name);
        }
    }
    for (picture, names) in by_picture {
        let wrong = |name: &str| match owners.get(&picture) {
            Some(owners) => owners.iter().all(|owner| are_different(name, owner, other_names)),
            None => names.iter().any(|other| are_different(name, other, other_names)),
        };
        out.extend(names.iter().filter(|name| wrong(name)).map(|name| name.to_string()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(name: &str, picture: &str, known: f64) -> (Vec<String>, String, f64) {
        (vec![name.to_string()], picture.to_string(), known)
    }

    #[test]
    fn test_the_first_hit_is_not_good_enough() {
        let hits = [hit("田馥甄", "hebe", 900.0), hit("Utada", "utada", 10.0)];
        assert_eq!(picture_of_artist("宇多田ヒカル", &hits), None);
        assert_eq!(picture_of_artist("utada", &hits).as_deref(), Some("utada"));
        assert_eq!(picture_of_artist("孫燕姿", &[hit("孙燕姿 (Yanzi Sun)", "sun", 1.0)]).as_deref(), Some("sun"));
        assert_eq!(picture_of_artist("Beyonce", &[hit("Beyoncé", "b", 1.0)]).as_deref(), Some("b"));
        assert_eq!(picture_of_artist("?????", &[hit("????", "q", 1.0)]), None);
        assert_eq!(picture_of_artist("Aimer", &[hit("Aimer", "", 1.0)]), None);
    }

    #[test]
    fn test_artists_of_the_same_name_are_not_guessed() {
        assert_eq!(picture_of_artist("Nana", &[hit("Nana", "a", 500.0), hit("NANA", "b", 300.0)]), None);
        assert_eq!(picture_of_artist("Nana", &[hit("NANA", "b", 3.0), hit("Nana", "a", 500.0)]).as_deref(), Some("a"));
        assert_eq!(picture_of_artist("Nana", &[hit("NANA", "a", 0.0), hit("Nana", "b", 0.0)]), None);
        assert_eq!(picture_of_artist("Nana", &[hit("NANA", "a", 0.0), hit("Nana", "a", 0.0)]).as_deref(), Some("a"));
    }

    #[test]
    fn test_only_pictures_that_are_certainly_wrong_are_misplaced() {
        let tidal = |id: &str| format!("https://resources.tidal.com/images/{}/750x750.jpg", id.replace('-', "/"));
        let stored: Vec<(String, String)> = [
            ("宇多田ヒカル", tidal("aa-1")),
            ("田馥甄", "aa-1".to_string()),
            ("hebe tien", tidal("aa-1")),
            ("劉虹嬅", tidal("aa-1")),
            ("鄧麗君", "bb-1".to_string()),
            ("楊宗緯", "bb-2".to_string()),
            ("andrew lloyd weber", "cc-1".to_string()),
            ("stevie ray vaughan and double trouble", "cc-2".to_string()),
            ("絢香&kreva", "dd-1".to_string()),
            ("中島みゆき", "dd-2".to_string()),
            ("王菲", "dd-3".to_string()),
            ("????", "dd-4".to_string()),
            // Nobody knows whose these are
            ("岡部啓一", "https://example.com/1.jpg".to_string()),
            ("帆足圭吾", "https://example.com/1.jpg".to_string()),
            ("judy & mary", "https://example.com/2.jpg".to_string()),
            ("judy and mary", "https://example.com/2.jpg".to_string()),
            ("酷龍", "https://example.com/3.jpg".to_string()),
            ("g-dragon", "https://example.com/3.jpg".to_string()),
            ("alone", "https://example.com/4.jpg".to_string()),
            ("kapori", "https://cdn.example.com/images/artist//500x500.jpg".to_string()),
        ]
        .into_iter()
        .map(|(n, u)| (n.to_string(), u))
        .collect();
        let owners: HashMap<String, HashSet<String>> = [
            ("aa-1", "田馥甄"),
            ("bb-1", "Teresa Teng"),
            ("bb-2", "Aska Yang"),
            ("cc-1", "Andrew Lloyd Webber"),
            ("cc-2", "Stevie Ray Vaughan & Double Trouble"),
            ("dd-1", "Aimer"),
            ("dd-2", "中島美雪"),
            ("dd-3", "王靖雯"),
            ("dd-4", "?????"),
        ]
        .into_iter()
        .map(|(id, n)| (id.to_string(), HashSet::from([n.to_string()])))
        .collect();
        let groups = [vec!["田馥甄", "Hebe Tien"], vec!["鄧麗君", "Teresa Teng"], vec!["王菲", "王靖雯", "Faye Wong"]];
        let other_names = |name: &str| -> HashSet<String> {
            groups.iter().filter(|g| g.iter().any(|n| key(n) == key(name))).flatten().map(|n| person_match_key(n)).collect()
        };
        let mut wrong = misplaced_portraits(&stored, &owners, &other_names);
        wrong.sort();
        let mut expected = vec!["宇多田ヒカル", "劉虹嬅", "絢香&kreva", "岡部啓一", "帆足圭吾", "kapori"];
        expected.sort();
        assert_eq!(wrong, expected);
    }
}
