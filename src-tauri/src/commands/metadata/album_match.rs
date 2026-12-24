//! Decides whether something found online is about one particular local album. A search service
//! returns whatever mentions the words, so an article only counts when it says itself that it is
//! about an album with this title, and by this artist or with these tracks.

use super::han_fold::fold_han;
use super::*;
use roo_library::matching::{fold_latin_and_fullwidth, fold_traditional_to_simplified, normalize_cjk_numerals_for_match};

/// Lower case, without accents, in simplified characters, with single spaces between words and
/// between Chinese and Latin text.
fn words(text: &str) -> String {
    let folded = fold_latin_and_fullwidth(text).to_lowercase();
    let folded = fold_han(&fold_traditional_to_simplified(&normalize_cjk_numerals_for_match(&folded)));
    let mut out = String::with_capacity(folded.len());
    let mut prev: Option<bool> = None;
    for ch in folded.chars() {
        if !ch.is_alphanumeric() {
            prev = None;
            continue;
        }
        let wide = is_wide(ch);
        if prev != Some(wide) && !out.is_empty() {
            out.push(' ');
        }
        out.push(ch);
        prev = Some(wide);
    }
    out
}

fn is_wide(ch: char) -> bool {
    ('\u{3040}'..='\u{30ff}').contains(&ch) || ('\u{3400}'..='\u{9fff}').contains(&ch) || ('\u{ac00}'..='\u{d7af}').contains(&ch)
}

fn key(text: &str) -> String {
    words(text).replace(' ', "")
}

fn without_parens(text: &str) -> String {
    let mut depth = 0usize;
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '(' | '（' | '[' | '【' => depth += 1,
            ')' | '）' | ']' | '】' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    out.trim().to_string()
}

/// Words that describe an artist and name nobody, as in the tag "Skye 歌手".
pub(super) fn is_role_word(name: &str) -> bool {
    matches!(
        key(name).as_str(),
        "歌手" | "女歌手" | "男歌手" | "歌星" | "艺人" | "艺术家" | "音乐家" | "乐团" | "乐队" | "乐坛" | "组合" | "合唱团"
            | "演唱" | "主唱" | "原唱" | "独唱" | "合唱" | "演奏" | "作曲" | "作曲家" | "钢琴" | "吉他"
            | "singer" | "band" | "artist" | "vocal" | "vocals" | "vocalist" | "feat" | "with"
    )
}

/// The variants without the name of another work in brackets, such as the film in
/// "小幸運 (電影《我的少女時代》主題曲)".
fn own_titles(variants: &[String]) -> Vec<String> {
    let mut others: Vec<String> = Vec::new();
    for variant in variants {
        let mut depth = 0usize;
        let mut quoted: Option<String> = None;
        for ch in variant.chars() {
            match ch {
                '(' | '（' | '[' | '【' => depth += 1,
                ')' | '）' | ']' | '】' => depth = depth.saturating_sub(1),
                '《' | '「' | '『' if depth > 0 => quoted = Some(String::new()),
                '》' | '」' | '』' => others.extend(quoted.take().map(|q| key(&q))),
                _ => {
                    if let Some(q) = quoted.as_mut() {
                        q.push(ch);
                    }
                }
            }
        }
    }
    variants.iter().filter(|v| !others.contains(&key(v))).cloned().collect()
}

/// The titles to search for: "小幸運 (電影《我的少女時代》主題曲)" is only found as "小幸運".
pub(super) fn search_titles(variants: &[String]) -> Vec<String> {
    let mut titles = Vec::new();
    for variant in &own_titles(variants) {
        let short = without_parens(variant);
        push_unique_variant(&mut titles, if short.is_empty() { variant } else { &short });
    }
    titles
}

/// The words to look up on Baidu, which needs the exact name of an entry.
pub(super) fn baidu_keys(pq: &PreparedAlbumQuery) -> Vec<String> {
    let mut variants = vec![pq.clean_title_cn.clone()];
    variants.extend(pq.title_variants.iter().cloned());
    variants.retain(|v| !v.is_empty());
    let mut keys = Vec::new();
    for title in search_titles(&variants) {
        // "1949 月光" is "1949月光" there
        if has_cjk(&title) && !title.chars().any(|c| c.is_ascii_alphabetic()) {
            push_unique_variant(&mut keys, &title.replace(' ', ""));
        }
        push_unique_variant(&mut keys, &title);
    }
    keys.truncate(4);
    keys
}

/// True when `name` stands in `text` as a name of its own.
fn mentions(text_words: &str, name: &str) -> bool {
    let name = words(name);
    let len = name.chars().filter(|c| *c != ' ').count();
    if name.chars().any(is_wide) {
        len >= 2 && text_words.replace(' ', "").contains(&name.replace(' ', ""))
    } else {
        len >= 2 && format!(" {text_words} ").contains(&format!(" {name} "))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Fit {
    No,
    Near,
    Exact,
}

/// What is known about the local album.
pub(super) struct AlbumIdentity {
    titles: Vec<String>,
    raw_titles: Vec<String>,
    artists: Vec<String>,
    tracks: Vec<String>,
    track_total: usize,
}

impl AlbumIdentity {
    pub(super) fn new(pq: &PreparedAlbumQuery, track_titles: &[String], track_total: usize) -> Self {
        let artists: Vec<String> = pq
            .artist_variants
            .iter()
            .filter(|a| !is_role_word(a) && !is_unknown_artist(a) && !roo_library::identity::is_collective_artist(a))
            .cloned()
            .collect();
        let artist_keys: Vec<String> = artists.iter().map(|a| key(a)).collect();
        let whole = key(&pq.clean_title);
        let raw_titles = own_titles(&pq.title_variants);
        let mut titles = Vec::new();
        for title in &raw_titles {
            for form in [key(title), key(&without_parens(title))] {
                // "鄧紫棋 Best" also yields "鄧紫棋", which is not the title of the album
                let only_artist = form != whole && artist_keys.contains(&form);
                if !form.is_empty() && !only_artist && !titles.contains(&form) {
                    titles.push(form);
                }
            }
        }
        let mut tracks: Vec<String> = track_titles.iter().map(|t| key(&without_parens(t))).filter(|t| t.chars().count() >= 2).collect();
        tracks.sort();
        tracks.dedup();
        Self { titles, raw_titles, artists, tracks, track_total: track_total.max(track_titles.len()) }
    }

    pub(super) fn is_single(&self) -> bool {
        (1..=3).contains(&self.track_total)
    }

    pub(super) fn title_fit(&self, candidate: &str) -> Fit {
        let mut forms: Vec<String> = [candidate.to_string(), without_parens(candidate)]
            .iter()
            .flat_map(|c| extract_bilingual_title_variants(c))
            .map(|c| key(&c))
            .collect();
        forms.extend(clean_forms(candidate));
        forms.retain(|f| !f.is_empty());
        if forms.iter().any(|f| self.titles.contains(f)) {
            return Fit::Exact;
        }
        let whole = key(candidate);
        // An album named after the artist is another one than "鄧紫棋 Best"
        if self.artists.iter().any(|a| key(a) == whole) {
            return Fit::No;
        }
        if self.titles.iter().any(|t| editions_differ(&whole, t)) {
            return Fit::No;
        }
        let near = self.titles.iter().any(|t| {
            forms.iter().any(|f| {
                let (short, long) = if f.chars().count() <= t.chars().count() { (f, t) } else { (t, f) };
                let (s, l) = (short.chars().count(), long.chars().count());
                s >= 2 && long.contains(short.as_str()) && s as f64 / l as f64 >= 0.4
            })
        });
        let fuzzy = || self.raw_titles.iter().any(|t| album_title_fuzzy_token_matches_ex(candidate, t, &self.artists));
        if near || fuzzy() {
            Fit::Near
        } else {
            Fit::No
        }
    }

    /// `None` when the local album names no artist.
    pub(super) fn artist_fit<S: AsRef<str>>(&self, names: &[S]) -> Option<Fit> {
        if self.artists.is_empty() {
            return None;
        }
        let mut best = Fit::No;
        for name in names.iter().flat_map(|n| extract_artist_variants(n.as_ref())).filter(|n| !is_role_word(n)) {
            let name_words = words(&name);
            for artist in &self.artists {
                if key(artist) == key(&name) || key(&without_parens(artist)) == key(&without_parens(&name)) {
                    return Some(Fit::Exact);
                }
                if mentions(&name_words, artist) || mentions(&words(artist), &name) {
                    best = Fit::Near;
                }
            }
        }
        Some(best)
    }

    /// How well a search result fits, 0 when it is another album. `tracks` is its track count.
    pub(super) fn hit_score<S: AsRef<str>>(&self, title: &str, artists: &[S], tracks: Option<usize>) -> u8 {
        let same_count = tracks.is_some_and(|t| t == self.track_total);
        match (self.title_fit(title), self.artist_fit(artists)) {
            (Fit::Exact, Some(Fit::Exact)) => 4,
            (Fit::Near, Some(Fit::Exact)) => 3,
            (Fit::Exact, Some(Fit::Near)) => 2,
            (Fit::Exact, None) if same_count && self.track_total >= 4 => 1,
            // The same person can be written in two scripts, such as "Mao Buyi" and "毛不易"
            (Fit::Exact, Some(Fit::No)) if same_count => {
                let wide = |s: &str| s.chars().any(is_wide);
                let theirs = artists.iter().any(|a| wide(a.as_ref()));
                let ours = self.artists.iter().any(|a| wide(a));
                u8::from(theirs != ours)
            }
            _ => 0,
        }
    }

    /// Whether an album found through some of the tracks is this album, and not another one,
    /// such as a compilation, that also has these songs.
    pub(super) fn same_tracklist(&self, title: &str, overlap: usize, remote_total: usize) -> bool {
        let local = self.tracks.len().max(1);
        if self.title_fit(title) > Fit::No {
            return overlap >= 1 && overlap * 10 >= local * 3;
        }
        // A concert has the songs of the studio album too
        let live = |t: &str| {
            let t = format!(" {} ", words(t));
            [" live ", " concert ", " tour ", "演唱会", "音乐会", "ライブ", "ライヴ"].iter().any(|k| t.contains(k))
        };
        if live(title) && !self.raw_titles.iter().any(|t| live(t)) {
            return false;
        }
        // Another title: only the very same album under a translated name has all the songs
        local >= 4
            && overlap * 10 >= local * 9
            && remote_total * 5 >= self.track_total * 4
            && remote_total * 5 <= self.track_total * 6 + 5
    }

    /// Whether a text lists enough of the tracks: at least two, and half of them.
    fn lists_tracks(&self, text: &str) -> bool {
        let text = key(text);
        let found = self.tracks.iter().filter(|t| text.contains(t.as_str())).count();
        found >= 2 && found * 2 >= self.tracks.len()
    }

    fn named_in(&self, text: &str) -> bool {
        let text = words(text);
        self.artists.iter().any(|a| mentions(&text, a))
    }

    /// Baidu returns one entry for a word, whatever it is about: a colour, a chemical term,
    /// another singer's song of the same name.
    pub(super) fn is_baidu_entry(&self, entry: &serde_json::Value) -> bool {
        let field = |name: &str| entry.get(name).and_then(|v| v.as_str()).unwrap_or("");
        let text = strip_html_tags(field("abstract"));
        if self.title_fit(field("title")).max(self.title_fit(field("key"))) != Fit::Exact {
            return false;
        }
        let head = format!("{}。{}", field("desc"), first_clause(&text));
        let album = ["专辑", "唱片", "大碟", "原声", "精选", "EP"].iter().any(|k| head.contains(k));
        let song = ["歌曲", "单曲"].iter().any(|k| head.contains(k));
        let song_of_album = text.contains("同名") && (text.contains("专辑") || text.contains("EP"));
        if !(album && !song) && !(song && (self.is_single() || song_of_album)) {
            return false;
        }
        self.named_in(&head) || self.credited_in(&text) || (album && self.lists_tracks(&text))
    }

    /// The artist comes after "由" or "歌手" in the first sentence.
    fn credited_in(&self, text: &str) -> bool {
        let sentence = key(text.split('。').next().unwrap_or(""));
        self.artists.iter().map(|a| key(a)).filter(|a| a.chars().count() >= 2).any(|a| {
            ["由", "歌手"].iter().any(|before| sentence.contains(&format!("{before}{a}")))
        })
    }

    /// An entry about one of the tracks, sung by this artist.
    pub(super) fn is_baidu_track_entry(&self, track: &str, entry: &serde_json::Value) -> bool {
        let field = |name: &str| entry.get(name).and_then(|v| v.as_str()).unwrap_or("");
        let text = strip_html_tags(field("abstract"));
        let head = format!("{}。{}", field("desc"), first_clause(&text));
        let track = key(&without_parens(track));
        [field("title"), field("key")].iter().any(|t| key(&without_parens(t)) == track)
            && ["歌曲", "单曲", "演唱", "专辑"].iter().any(|k| head.contains(k))
            && (self.named_in(&head) || self.credited_in(&text))
    }

    pub(super) fn judge(&self, article: &Article) -> Verdict {
        let facts = article.facts();
        let title = facts.names.iter().map(|n| self.title_fit(n)).max().unwrap_or(Fit::No);
        let artist = self.artist_fit(&facts.artists).unwrap_or(Fit::No);
        match (facts.kind, title, artist) {
            (Kind::Song, _, _) if !self.is_single() => Verdict::No,
            (Kind::Album | Kind::Song, Fit::Exact, Fit::Exact) => Verdict::Yes,
            (Kind::Album | Kind::Song, Fit::Exact, _) => Verdict::AskPerformer,
            (Kind::Album, Fit::Near, Fit::Exact) => Verdict::AskTracks,
            _ => Verdict::No,
        }
    }
}

/// "國語精選" is not "粵語精選", and the second volume is not the first.
fn editions_differ(a: &str, b: &str) -> bool {
    let language = |t: &str| ["国语", "普通话", "粤语", "闽南语", "台语", "英文", "日语"].into_iter().find(|l| t.contains(l));
    if let (Some(x), Some(y)) = (language(a), language(b)) {
        if x != y {
            return true;
        }
    }
    let numbers = |t: &str| -> Vec<String> {
        t.split(|c: char| !c.is_ascii_digit()).filter(|n| !n.is_empty()).map(|n| n.trim_start_matches('0').to_string()).collect()
    };
    let (x, y) = (numbers(a), numbers(b));
    !x.is_empty() && !y.is_empty() && !x.iter().any(|n| y.contains(n))
}

fn clean_forms(title: &str) -> [String; 2] {
    let cleaned = clean_album_title_for_metadata(title);
    [key(&cleaned), key(&without_parens(&cleaned))]
}

fn first_clause(text: &str) -> &str {
    text.split(['，', '。', '；', '\n']).next().unwrap_or("")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    Yes,
    /// The title fits, but the artist is written differently: ask Wikidata who it is.
    AskPerformer,
    /// The title is only similar: the article has to list the tracks.
    AskTracks,
    No,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Album,
    Song,
    Other,
}

/// The opening section of a Wikipedia article.
#[derive(Debug, Clone, Default)]
pub(super) struct Article {
    pub(super) title: String,
    pub(super) lead: String,
    pub(super) wikidata_id: String,
}

struct ArticleFacts {
    kind: Kind,
    names: Vec<String>,
    artists: Vec<String>,
}

impl Article {
    fn facts(&self) -> ArticleFacts {
        let text = super::credits::strip_xml_comments_and_refs(&self.lead);
        let (boxes, prose) = split_templates(&text);
        for body in &boxes {
            let fields = template_fields(body);
            let name = fields[0].1.to_lowercase();
            if !(name.contains("infobox") || name.contains("資訊框") || name.contains("信息框") || name.contains("藝人") || name.contains("艺人")) {
                continue;
            }
            let has = |options: &[&str]| options.iter().any(|o| name.contains(o));
            let kind = if has(&["discography", "作品列表"]) {
                Kind::Other
            } else if has(&["album", "專輯", "专辑", "soundtrack", "原聲", "原声", " ep"]) {
                Kind::Album
            } else if has(&["single", "song", "單曲", "单曲", "歌曲"]) {
                Kind::Song
            } else {
                Kind::Other
            };
            let values = |wanted: &[&str]| -> Vec<String> {
                fields.iter().filter(|(k, _)| wanted.contains(&k.as_str())).flat_map(|(_, v)| plain_values(v)).collect()
            };
            let mut names = values(&["name", "original_name", "專輯名稱", "专辑名称", "名稱", "名称", "原名", "英文名稱", "英文名称"]);
            names.push(without_parens(&self.title));
            let artists = values(&["artist", "歌手", "藝人", "艺人", "演唱者", "表演者"]);
            return ArticleFacts { kind, names, artists };
        }

        // Short articles often have no box, but say in the first sentence what they are about
        let prose = super::credits::clean_wiki_value(&prose).replace('\'', "");
        let first = prose.trim().split(['。', '\n']).next().unwrap_or("");
        let first = first.split(". ").next().unwrap_or("");
        let lower = first.to_lowercase();
        let has = |options: &[&str]| options.iter().any(|o| lower.contains(o));
        let title = without_parens(&self.title);
        let opens_with_title = key(&first.chars().take(title.chars().count() + 12).collect::<String>()).contains(&key(&title));
        let kind = if !opens_with_title {
            Kind::Other
        } else if has(&["專輯", "专辑", "album", "アルバム", "大碟", "精選輯", "精选辑", "原聲帶", "原声带"]) {
            Kind::Album
        } else if has(&["歌曲", "單曲", "单曲", " song", " single", "シングル"]) {
            Kind::Song
        } else {
            Kind::Other
        };
        // The whole sentence stands in for the artist field, cut where names can end
        let artists = first
            .split(|c: char| matches!(c, '，' | '、' | '（' | '）' | '(' | ')' | '《' | '》' | '〈' | '〉' | ','))
            .flat_map(|part| ["歌手", "樂團", "乐团", "組合", "组合", " by "].into_iter().filter_map(move |w| part.split_once(w)))
            .map(|(_, after)| after.split(['的', '於', '于', '演', '發', '发', '第', '首']).next().unwrap_or("").trim().to_string())
            .filter(|n| n.chars().count() >= 2)
            .collect();
        ArticleFacts { kind, names: vec![title], artists }
    }
}

/// Separates the templates `{{…}}` of a text from the rest.
fn split_templates(text: &str) -> (Vec<String>, String) {
    let (mut boxes, mut prose) = (Vec::new(), String::new());
    let (mut depth, mut start, mut i) = (0usize, 0usize, 0usize);
    let bytes = text.as_bytes();
    let mut kept_from = 0usize;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"{{") {
            if depth == 0 {
                prose.push_str(&text[kept_from..i]);
                start = i + 2;
            }
            depth += 1;
            i += 2;
        } else if bytes[i..].starts_with(b"}}") && depth > 0 {
            depth -= 1;
            if depth == 0 {
                boxes.push(text[start..i].to_string());
                kept_from = i + 2;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    if depth == 0 {
        prose.push_str(&text[kept_from..]);
    }
    (boxes, prose)
}

/// The parts of a template. The first one is its name, with an empty key.
fn template_fields(body: &str) -> Vec<(String, String)> {
    let mut parts = vec![String::new()];
    let mut depth = 0usize;
    let mut chars = body.chars().peekable();
    while let Some(ch) = chars.next() {
        let double = chars.peek() == Some(&ch);
        match ch {
            '{' | '[' if double => {
                depth += 1;
                chars.next();
                parts.last_mut().unwrap().extend([ch, ch]);
            }
            '}' | ']' if double => {
                depth = depth.saturating_sub(1);
                chars.next();
                parts.last_mut().unwrap().extend([ch, ch]);
            }
            '|' if depth == 0 => parts.push(String::new()),
            _ => parts.last_mut().unwrap().push(ch),
        }
    }
    parts
        .into_iter()
        .enumerate()
        .map(|(i, part)| match part.split_once('=') {
            Some((k, v)) if i > 0 => (k.trim().to_lowercase(), v.trim().to_string()),
            _ => (String::new(), part.trim().to_string()),
        })
        .collect()
}

/// The names in a template value: links give both their target and their label.
fn plain_values(value: &str) -> Vec<String> {
    let mut text = value.to_string();
    for mark in ["[[", "]]", "{{", "}}", "-{", "}-", "|", "\n", "、", "；", "/", "*"] {
        text = text.replace(mark, "\u{1}");
    }
    let mut out = Vec::new();
    for part in text.split('\u{1}').flat_map(|p| p.split('<').map(|q| q.rsplit('>').next().unwrap_or(""))) {
        let part = part.replace("''", "");
        let part = part.trim();
        if !part.is_empty() && !out.iter().any(|o| o == part) {
            out.push(part.to_string());
        }
    }
    out
}

// =========================================================================
// Finding the article
// =========================================================================

pub(super) struct ArticleText {
    pub(super) lang: &'static str,
    pub(super) text: String,
}

/// `Err` when the service asked to wait, so that the caller does not take it for "not found".
async fn wiki_json(host: &str, query: &str) -> Result<Option<serde_json::Value>, HostError> {
    let request = shared_http_client()
        .get(format!("https://{host}/w/api.php?format=json&{query}"))
        .timeout(std::time::Duration::from_secs(8))
        .header("User-Agent", APP_USER_AGENT);
    match WIKI_LIMITER.send(request, false).await {
        Ok(resp) => Ok(resp.json().await.ok()),
        Err(HostError::Busy) => Err(HostError::Busy),
        Err(HostError::Network) => Ok(None),
    }
}

fn wikitext_of(page: &serde_json::Value) -> &str {
    page.pointer("/revisions/0/slots/main/*").and_then(|v| v.as_str()).unwrap_or("")
}

/// One request for the opening sections of everything a search finds, best first.
async fn search_articles(lang: &str, search: &str) -> Result<Vec<Article>, HostError> {
    let query = format!(
        "action=query&generator=search&gsrlimit=8&gsrsearch={}&prop=revisions%7Cpageprops&rvprop=content&rvslots=main&rvsection=0&ppprop=wikibase_item%7Cdisambiguation",
        urlencoding::encode(search)
    );
    let Some(json) = wiki_json(&format!("{lang}.wikipedia.org"), &query).await? else {
        return Ok(Vec::new());
    };
    let mut pages: Vec<&serde_json::Value> = json.pointer("/query/pages").and_then(|v| v.as_object()).into_iter().flat_map(|p| p.values()).collect();
    pages.sort_by_key(|p| p["index"].as_i64().unwrap_or(i64::MAX));
    Ok(pages
        .into_iter()
        .filter(|p| p.pointer("/pageprops/disambiguation").is_none())
        .map(|p| Article {
            title: p["title"].as_str().unwrap_or("").to_string(),
            lead: wikitext_of(p).to_string(),
            wikidata_id: p.pointer("/pageprops/wikibase_item").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        })
        .collect())
}

/// The readable text of an article and its source text.
async fn read_article(lang: &'static str, title: &str) -> Result<Option<(ArticleText, String)>, HostError> {
    let variant = if lang == "zh" { "&variant=zh-tw" } else { "" };
    let query = format!(
        "action=query&prop=extracts%7Crevisions&explaintext=1&redirects=1&rvprop=content&rvslots=main{variant}&titles={}",
        urlencoding::encode(title)
    );
    let Some(json) = wiki_json(&format!("{lang}.wikipedia.org"), &query).await? else {
        return Ok(None);
    };
    let Some(page) = json.pointer("/query/pages").and_then(|v| v.as_object()).and_then(|p| p.values().next()) else {
        return Ok(None);
    };
    let text = clean_wikipedia_extract(page["extract"].as_str().unwrap_or(""), 2200);
    let enough = if lang == "en" { 80 } else { 40 };
    if text.chars().count() < enough {
        return Ok(None);
    }
    Ok(Some((ArticleText { lang, text }, wikitext_of(page).to_string())))
}

/// Every spelling Wikidata has for the performers of an article's album.
async fn performer_names(lang: &str, article: &Article) -> Result<Vec<String>, HostError> {
    let wikidata_id = article.wikidata_id.as_str();
    if wikidata_id.is_empty() {
        return names_of_linked_artists(lang, article).await;
    }
    let query = format!("action=wbgetentities&props=claims&ids={wikidata_id}");
    let Some(json) = wiki_json("www.wikidata.org", &query).await? else {
        return Ok(Vec::new());
    };
    let ids: Vec<&str> = json
        .pointer(&format!("/entities/{wikidata_id}/claims/P175"))
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|c| c.pointer("/mainsnak/datavalue/value/id").and_then(|v| v.as_str()))
        .take(5)
        .collect();
    if ids.is_empty() {
        return names_of_linked_artists(lang, article).await;
    }
    names_of(&ids).await
}

/// Many items do not name the performer. The artist in the box of the article usually has an
/// article too, and that one leads to the other ways to write the name.
async fn names_of_linked_artists(lang: &str, article: &Article) -> Result<Vec<String>, HostError> {
    let artists = article.facts().artists;
    if artists.is_empty() {
        return Ok(Vec::new());
    }
    let titles: Vec<String> = artists.iter().take(3).map(|a| urlencoding::encode(a).into_owned()).collect();
    let query = format!(
        "action=query&prop=pageprops&ppprop=wikibase_item&redirects=1&titles={}",
        titles.join("%7C")
    );
    let Some(json) = wiki_json(&format!("{lang}.wikipedia.org"), &query).await? else {
        return Ok(Vec::new());
    };
    let pages = json.pointer("/query/pages").and_then(|v| v.as_object());
    let ids: Vec<&str> = pages.into_iter().flat_map(|p| p.values()).filter_map(|p| p.pointer("/pageprops/wikibase_item").and_then(|v| v.as_str())).collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    names_of(&ids).await
}

/// Every name and alias of some Wikidata items.
async fn names_of(ids: &[&str]) -> Result<Vec<String>, HostError> {
    let query = format!("action=wbgetentities&props=labels%7Caliases&ids={}", ids.join("%7C"));
    let Some(json) = wiki_json("www.wikidata.org", &query).await? else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    for entity in json["entities"].as_object().into_iter().flat_map(|e| e.values()) {
        let labels = entity["labels"].as_object().into_iter().flat_map(|l| l.values());
        let aliases = entity["aliases"].as_object().into_iter().flat_map(|a| a.values()).filter_map(|a| a.as_array()).flatten();
        names.extend(labels.chain(aliases).filter_map(|n| n["value"].as_str()).map(str::to_string));
    }
    names.sort();
    names.dedup();
    Ok(names)
}

/// The articles that Wikidata links to a MusicBrainz release group. No guessing is involved.
pub(super) async fn article_of_release_group(group_id: &str, kana: bool) -> Result<Option<ArticleText>, HostError> {
    if group_id.len() != 36 || !group_id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return Ok(None);
    }
    let query = format!("action=query&list=search&srlimit=1&srsearch=haswbstatement:P436={group_id}");
    let Some(json) = wiki_json("www.wikidata.org", &query).await? else {
        return Ok(None);
    };
    let Some(item) = json.pointer("/query/search/0/title").and_then(|v| v.as_str()) else {
        return Ok(None);
    };
    let query = format!("action=wbgetentities&props=sitelinks&sitefilter=zhwiki%7Cjawiki%7Cenwiki&ids={item}");
    let Some(json) = wiki_json("www.wikidata.org", &query).await? else {
        return Ok(None);
    };
    let langs: &[&'static str] = if kana { &["zh", "ja", "en"] } else { &["zh", "en"] };
    for lang in langs.iter().copied() {
        let link = json.pointer(&format!("/entities/{item}/sitelinks/{lang}wiki/title")).and_then(|v| v.as_str());
        if let Some(title) = link {
            if let Some((article, _)) = read_article(lang, title).await? {
                return Ok(Some(article));
            }
        }
    }
    Ok(None)
}

/// The Wikipedia article about this album, or nothing.
pub(super) async fn find_article(pq: &PreparedAlbumQuery, album: &AlbumIdentity) -> Result<Option<ArticleText>, HostError> {
    let wide_artist = album.artists.iter().find(|a| has_cjk(a));
    let any_artist = album.artists.first();
    let quoted = |t: &str| t.replace('"', " ");
    let titles = search_titles(&pq.title_variants);
    let mut plans: Vec<(&'static str, String)> = Vec::new();
    for title in titles.iter().filter(|t| has_cjk(t)).take(3) {
        if let Some(artist) = wide_artist.or(any_artist) {
            plans.push(("zh", format!("{} {} 專輯", title, artist)));
        }
        plans.push(("zh", format!("intitle:\"{}\" (專輯 OR 专辑 OR 歌曲)", quoted(title))));
    }
    if plans.is_empty() && pq.cjk {
        if let Some(artist) = wide_artist {
            plans.push(("zh", format!("{} {} 專輯", pq.clean_title, artist)));
        }
    }
    if pq.kana {
        plans.push(("ja", format!("{} {}", pq.clean_title, any_artist.map(String::as_str).unwrap_or("アルバム"))));
    }
    for title in titles.iter().filter(|t| t.chars().any(|c| c.is_ascii_alphanumeric())).take(2) {
        plans.push(("en", format!("{} {} album", title, any_artist.map(String::as_str).unwrap_or(""))));
    }

    let mut seen: HashSet<(&str, String)> = HashSet::new();
    let mut asked = 0usize;
    for (lang, search) in plans {
        let mut found: Vec<(Verdict, Article)> = search_articles(lang, &search)
            .await?
            .into_iter()
            .filter(|a| seen.insert((lang, a.title.clone())))
            .map(|a| (album.judge(&a), a))
            .filter(|(v, _)| *v != Verdict::No)
            .collect();
        found.sort_by_key(|(v, _)| *v != Verdict::Yes);
        for (verdict, article) in found {
            if verdict != Verdict::Yes {
                asked += 1;
                if asked > 3 {
                    continue;
                }
            }
            let Some((text, source)) = read_article(lang, &article.title).await? else {
                continue;
            };
            let sure = verdict == Verdict::Yes
                || album.lists_tracks(&source)
                || (verdict == Verdict::AskPerformer
                    && album.artist_fit(&performer_names(lang, &article).await?) == Some(Fit::Exact));
            if sure {
                return Ok(Some(text));
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn album(title: &str, artist: &str, tracks: &[&str]) -> AlbumIdentity {
        let clean_title = clean_album_title_for_metadata(title);
        let artist_variants = extract_artist_variants(artist);
        let mut title_variants = extract_bilingual_title_variants(&clean_title);
        if let Some(t) = strip_leading_artist_prefix(&clean_title, &artist_variants) {
            push_unique_variant(&mut title_variants, &t);
        }
        let pq = PreparedAlbumQuery {
            clean_title_cn: clean_title.clone(),
            primary_artist: artist.to_string(),
            clean_artist_cn: artist.to_string(),
            artist_joined: artist_variants.join(" / "),
            cjk: has_cjk(title),
            kana: has_kana(title),
            clean_title,
            artist_variants,
            title_variants,
        };
        let tracks: Vec<String> = tracks.iter().map(|t| t.to_string()).collect();
        AlbumIdentity::new(&pq, &tracks, tracks.len())
    }

    fn article(title: &str, lead: &str) -> Article {
        Article { title: title.into(), lead: lead.into(), ..Default::default() }
    }

    const TEN: [&str; 10] = ["一人行", "兩地書", "三月天", "四季歌", "五月雪", "六本木", "七夕夜", "八里路", "九重葛", "十字街"];

    #[test]
    fn test_a_person_who_played_on_another_album_is_not_the_album() {
        let deep_blue = album("Deep Blue 深藍", "Skye 歌手", &TEN);
        let person = article(
            "蔡科俊",
            "{{藝人\n| 姓名 = 蔡科俊\n| 類型 = 音樂製作人\n}}\n'''蔡科俊'''（Again），台灣知名吉他手、[[歌手]]，曾參與陳昇《五十米深藍》專輯。",
        );
        assert_eq!(deep_blue.judge(&person), Verdict::No);
        // The describing word in the tag must not stand for the artist
        assert_eq!(deep_blue.artist_fit(&["歌手"]), Some(Fit::No));
        let other = article("深藍 (專輯)", "{{Infobox album\n| name = 深藍\n| artist = [[某某|某某歌手]]\n}}");
        assert_eq!(deep_blue.judge(&other), Verdict::AskPerformer);
    }

    #[test]
    fn test_articles_about_the_album_are_kept() {
        let second = album("第二天堂", "林俊傑 (JJ Lin)", &TEN);
        let lead = "{{Infobox Album | <!-- comment -->\n| name = 第二天堂\n| original_name = Haven\n| type = [[專輯]]\n| artist = [[林俊傑]]\n}}";
        assert_eq!(second.judge(&article("第二天堂", lead)), Verdict::Yes);
        assert_eq!(album("Haven", "林俊傑", &TEN).judge(&article("第二天堂", lead)), Verdict::Yes);
        // Traditional and simplified, and a link with a label
        let lead = "{{noteTA|G1=Music}}\n{{Album infobox<!-- x -->\n| name = 说到爱\n| artist = [[蔡健雅 (歌手)|蔡健雅]]<br />[[某人]]\n}}";
        assert_eq!(album("說到愛", "蔡健雅", &TEN).judge(&article("说到爱", lead)), Verdict::Yes);
        // Romanised artist: the performer has to be looked up
        assert_eq!(album("說到愛", "Tanya Chua", &TEN).judge(&article("说到爱", lead)), Verdict::AskPerformer);
        // No box at all
        let lead = "《'''蕙兒絕版'''》為台灣歌手[[周蕙]]的首張新歌加精選專輯，2003年2月14日發行。";
        assert_eq!(album("蕙兒絕版", "周蕙", &TEN).judge(&article("蕙兒絕版", lead)), Verdict::Yes);
    }

    #[test]
    fn test_other_things_with_the_same_name_are_refused() {
        let world = album("世界", "逃跑計劃", &TEN);
        // At most a reason to look further, never enough by itself
        assert_ne!(world.judge(&article("世界", "'''世界'''是人類社會的總稱，也有同名專輯。")), Verdict::Yes);
        assert_eq!(world.judge(&article("逃跑計劃", "{{Infobox musical artist\n| name = 逃跑計劃\n}}")), Verdict::No);
        let film = article("雄獅少年", "{{Infobox film\n| name = 雄獅少年\n| artist = 毛不易\n}}");
        assert_eq!(album("雄獅少年", "毛不易", &["無名的人"]).judge(&film), Verdict::No);
        // A song article describes a single, not the album named after the song
        let song = article("小幸運", "{{Infobox song\n| name = 小幸運\n| artist = [[田馥甄]]\n}}");
        assert_eq!(album("小幸運", "田馥甄", &["小幸運"]).judge(&song), Verdict::Yes);
        assert_eq!(album("小幸運", "田馥甄", &TEN).judge(&song), Verdict::No);
    }

    #[test]
    fn test_titles() {
        let title = |local: &str, artist: &str, found: &str| album(local, artist, &TEN).title_fit(found);
        assert_eq!(title("Céline une seule fois Live 2013 (CD1)", "Céline Dion", "Céline une seule fois / Live 2013"), Fit::Exact);
        assert_eq!(title("張清芳十年精選 CD1", "張清芳", "10年串起每一刻 精選I"), Fit::Near);
        assert_eq!(title("國語精華集", "陳潔麗", "陳潔麗 粵語精華集"), Fit::No);
        assert_eq!(title("演歌 Vol.1 名曲集", "木村好夫", "演歌 名曲集 第2集"), Fit::No);
        assert_eq!(title("世界", "逃跑計劃", "世界的中心是大阪 難波自治區"), Fit::No);
        // The artist's name inside a title is not a title of its own
        assert_eq!(title("鄧紫棋 Best", "鄧紫棋", "鄧紫棋"), Fit::No);
    }

    #[test]
    fn test_the_film_of_a_theme_song_is_not_its_title() {
        let variants: Vec<String> =
            ["小幸運 (電影《我的少女時代》主題曲)", "我的少女時代"].iter().map(|s| s.to_string()).collect();
        assert_eq!(search_titles(&variants), ["小幸運"]);
        let both: Vec<String> = ["淚海 (Sea Of Tears)", "Sea Of Tears"].iter().map(|s| s.to_string()).collect();
        assert_eq!(search_titles(&both), ["淚海", "Sea Of Tears"]);
    }

    #[test]
    fn test_search_results_need_title_and_artist() {
        let deep_blue = album("Deep Blue 深藍", "Skye 歌手", &TEN);
        assert_eq!(deep_blue.hit_score("Deep Blue", &["Skye"], None), 4);
        assert_eq!(deep_blue.hit_score("Blue", &["Joni Mitchell"], Some(10)), 0);
        assert_eq!(deep_blue.hit_score("Ordinary Love - Single", &["Skye"], Some(1)), 0);
        let romanised = album("無名的人", "Mao Buyi", &["無名的人"]);
        assert_eq!(romanised.hit_score("无名的人", &["毛不易"], Some(1)), 1);
        assert_eq!(romanised.hit_score("无名的人", &["毛不易"], Some(12)), 0);
        assert_eq!(album("Black Coffee", "Louise Rogers", &TEN).hit_score("Black Coffee", &["Ella Fitzgerald"], Some(10)), 0);
    }

    #[test]
    fn test_a_compilation_with_the_same_songs_is_another_album() {
        let local = album("完整", "李玟", &TEN);
        assert!(!local.same_tracklist("今天到永遠", 3, 13));
        assert!(!local.same_tracklist("超級精選", 8, 40));
        assert!(!local.same_tracklist("另一張", 7, 10));
        assert!(!local.same_tracklist("Concert Tour 2022", 10, 10));
        assert!(local.same_tracklist("Complete", 9, 11));
        assert!(local.same_tracklist("完整", 3, 12));
        assert!(!album("嚣张", "en", &["嚣张"]).same_tracklist("熱門合輯", 1, 1));
    }

    #[test]
    fn test_baidu_entries() {
        let entry = |title: &str, desc: &str, text: &str| json!({ "key": title, "title": title, "desc": desc, "abstract": text });
        let loved = album("我愛過", "江蕙", &TEN);
        assert!(!loved.is_baidu_entry(&entry("我爱过", "黄小琥演唱的歌曲", "《我爱过》是由中国台湾歌手黄小琥演唱的闽南语歌曲，翻唱自江蕙的同名作品，收录于专辑《The Voice》。")));
        assert!(!album("燃點", "胡夏", &TEN).is_baidu_entry(&entry("燃点", "科学名词", "燃点，又称着火点。")));
        let world = album("范范的世界", "范瑋琪", &TEN);
        assert!(world.is_baidu_entry(&entry("范范的世界", "2000年范玮琪发行的音乐专辑", "《范范的世界》是歌手范玮琪的首张个人音乐专辑。")));
        let noise = album("声色扰人 (翻唱)", "孙露", &TEN);
        assert!(noise.is_baidu_entry(&entry("声色扰人", "音乐专辑", "《声色扰人》是在2009年4月22日发行的音乐专辑，由孙露演唱，共收录了17首歌曲。")));
    }
}
