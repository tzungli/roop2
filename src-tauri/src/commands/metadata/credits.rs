use super::*;
use super::bio::*;

// =========================================================================
// 5. Native Album Credits, Online Genre & Unknown Artist Resolvers
// =========================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumCreditsResponse {
    pub producer: Option<String>,
    pub label: Option<String>,
    pub release_date: Option<String>,
    pub copyright: Option<String>,
    pub composer: Option<String>,
    pub cover_url: Option<String>,
    pub resolved_title: Option<String>,
}

#[tauri::command]
pub async fn metadata_fetch_album_credits(
    state: tauri::State<'_, crate::commands::library::LibraryState>,
    title: String,
    artist: String,
    track_titles: Option<Vec<String>>,
    album_key: Option<String>,
) -> Result<AlbumCreditsResponse, String> {
    let album_key = album_key.unwrap_or_default();
    let req = AlbumBioRequest {
        release_group_id: recognised_release_group(&state, &album_key).await,
        album_key,
        title,
        artist,
        year: None,
        track_titles: track_titles.unwrap_or_default(),
        track_count: 0,
    };
    let bio = about(Topic::Intro, resolve_album_meta_and_bio(req)).await;

    let Some(b) = bio else {
        return Ok(AlbumCreditsResponse {
            producer: None,
            label: None,
            release_date: None,
            copyright: None,
            composer: None,
            cover_url: None,
            resolved_title: None,
        });
    };

    Ok(AlbumCreditsResponse {
        producer: None,
        label: if b.label.trim().is_empty() { None } else { Some(b.label) },
        release_date: if b.release_date.trim().is_empty() { None } else { Some(b.release_date) },
        copyright: if b.copyright.trim().is_empty() { None } else { Some(b.copyright) },
        composer: None,
        cover_url: if b.cover_url.trim().is_empty() { None } else { Some(b.cover_url) },
        resolved_title: if b.resolved_title.trim().is_empty() { None } else { Some(b.resolved_title) },
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineGenreResponse {
    pub genre: String,
    pub raw: String,
    pub source: String,
}

#[tauri::command]
pub async fn metadata_fetch_online_genre(
    album_title: String,
    artist_name: String,
) -> Result<Option<OnlineGenreResponse>, String> {
    about(Topic::Genres, fetch_online_genre(album_title, artist_name, false)).await
}

pub(crate) async fn fetch_online_genre(
    album_title: String,
    artist_name: String,
    background: bool,
) -> Result<Option<OnlineGenreResponse>, String> {
    let mut pq = prepare_album_query(&album_title, &artist_name).await;
    if pq.clean_title.chars().count() < 2 {
        return Ok(None);
    }
    if let Some(cached) = lookup_cached_album_meta_by_prefix(&pq.clean_title, &pq.primary_artist).await {
        if !cached.resolved_title.is_empty() {
            push_unique_variant(&mut pq.title_variants, &cached.resolved_title);
        }
        for tg in &cached.tags {
            if let Some(mapped) = roo_library::genre::genre_of_tag(tg) {
                return Ok(Some(OnlineGenreResponse {
                    genre: mapped.to_string(),
                    raw: tg.to_string(),
                    source: "cached_meta".to_string(),
                }));
            }
        }
    }
    let clean_title = pq.clean_title;
    let title_variants = pq.title_variants;
    let primary_artist = pq.primary_artist;
    let artist_joined = pq.artist_joined;
    let client = shared_http_client();
    let mut hit_rate_limit = false;

    // 1. iTunes Search API (TW -> Global across bilingual variants)
    let mut queries = Vec::new();
    for tv in title_variants.iter().take(2) {
        if !primary_artist.is_empty() {
            push_unique_variant(&mut queries, &format!("{} {}", tv, primary_artist));
        } else {
            push_unique_variant(&mut queries, tv);
        }
    }
    'it_genre_loop: for query in queries.into_iter().take(2) {
        for url in [
            format!("https://itunes.apple.com/search?term={}&entity=album&country=tw&limit=6", urlencoding::encode(&query)),
            format!("https://itunes.apple.com/search?term={}&entity=album&limit=6", urlencoding::encode(&query)),
        ] {
            let request = client.get(&url).timeout(std::time::Duration::from_secs(6));
            let reply = ITUNES_LIMITER.send(request, background).await;
            hit_rate_limit |= reply.is_err();
            if matches!(reply, Err(HostError::Busy)) {
                break 'it_genre_loop;
            }
            if let Ok(resp) = reply {
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    let results = json.get("results").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                    let hit = results
                        .iter()
                        .find(|r| {
                            let gn = r.get("primaryGenreName").and_then(|v| v.as_str()).unwrap_or("");
                            let cname = r.get("collectionName").and_then(|v| v.as_str()).unwrap_or("");
                            let aname = r.get("artistName").and_then(|v| v.as_str()).unwrap_or("");
                            !gn.is_empty()
                                && gn != "Music"
                                && title_variants.iter().any(|tv| album_title_matches(cname, tv, ""))
                                && artist_name_matches(aname, &artist_joined, "")
                        })
                        .or_else(|| {
                            if !has_cjk(&primary_artist) {
                                results.iter().find(|r| {
                                    let gn = r.get("primaryGenreName").and_then(|v| v.as_str()).unwrap_or("");
                                    let cname = r.get("collectionName").and_then(|v| v.as_str()).unwrap_or("");
                                    !gn.is_empty()
                                        && gn != "Music"
                                        && title_variants.iter().any(|tv| album_title_matches(cname, tv, ""))
                                })
                            } else {
                                None
                            }
                        });
                    if let Some(h) = hit {
                        if let Some(raw_g) = h.get("primaryGenreName").and_then(|v| v.as_str()) {
                            if let Some(mapped) = roo_library::genre::genre_of_tag(raw_g) {
                                return Ok(Some(OnlineGenreResponse {
                                    genre: mapped.to_string(),
                                    raw: raw_g.to_string(),
                                    source: "itunes".to_string(),
                                }));
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. MusicBrainz Release-Group tags fallback
    {
        let mb_title = title_variants.first().map(|s| s.as_str()).unwrap_or(clean_title.as_str());
        let art_clause = if primary_artist.is_empty() {
            String::new()
        } else {
            format!("+AND+artist:{}", urlencoding::encode(&format!("\"{}\"", primary_artist)))
        };
        let mb_url = format!(
            "https://musicbrainz.org/ws/2/release-group/?query=releasegroup:{}{}&fmt=json&limit=5",
            urlencoding::encode(&format!("\"{}\"", mb_title)),
            art_clause
        );
        let request = client
            .get(&mb_url)
            .timeout(std::time::Duration::from_secs(7))
            .header("User-Agent", concat!("rooPlayer/", env!("CARGO_PKG_VERSION"), " (https://github.com/tzungli/roop2)"));
        let reply = mb_send(request, background).await;
        if !matches!(reply, MbReply::Response(_)) {
            hit_rate_limit = true;
        }
        if let MbReply::Response(resp) = reply {
            if let Ok(json) = resp.json::<serde_json::Value>().await {
                if let Some(rg) = json.get("release-groups").and_then(|v| v.as_array()).and_then(|arr| {
                    arr.iter().find(|r| {
                        let rt = r.get("title").and_then(|v| v.as_str()).unwrap_or("");
                        title_variants.iter().any(|tv| album_title_matches(rt, tv, ""))
                    })
                }) {
                    let mut tag_pairs: Vec<(i64, String)> = rg
                        .get("tags")
                        .and_then(|v| v.as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|t| {
                            let name = t.get("name").and_then(|v| v.as_str())?;
                            let cnt = t.get("count").and_then(|v| v.as_i64()).unwrap_or(0);
                            Some((cnt, name.to_string()))
                        })
                        .collect();
                    tag_pairs.sort_by(|a, b| b.0.cmp(&a.0));
                    for (_, tg) in tag_pairs {
                        if let Some(mapped) = roo_library::genre::genre_of_tag(&tg) {
                            return Ok(Some(OnlineGenreResponse {
                                genre: mapped.to_string(),
                                raw: tg,
                                source: "musicbrainz".to_string(),
                            }));
                        }
                    }
                }
            }
        }
    }

    if hit_rate_limit {
        return Err("RATE_LIMITED".to_string());
    }
    Ok(None)
}

#[tauri::command]
pub async fn metadata_find_artist_by_album(album_title: String) -> Result<Option<String>, String> {
    about(Topic::Artists, find_artist_by_album(album_title, false)).await
}

/// An error means that a service was busy or offline, so the artist may still be found later.
pub(crate) async fn find_artist_by_album(album_title: String, background: bool) -> Result<Option<String>, String> {
    let unanswered = unanswered_requests();
    let clean_title = clean_album_title_for_metadata(album_title.trim());
    if clean_title.chars().count() < 2 {
        return Ok(None);
    }
    let title_variants = extract_bilingual_title_variants(&clean_title);
    let client = shared_http_client();

    // 1. KKBOX TW (when CJK)
    if has_cjk(&clean_title) {
        if let Some(kb) = search_kkbox_album_tw(&title_variants, &[], None).await {
            if !kb.artist.is_empty() && !is_unknown_artist(&kb.artist) {
                return Ok(Some(kb.artist));
            }
        }
    }

    // 2. iTunes Search API (TW -> Global)
    'it_find_loop: for tv in title_variants.iter().take(2) {
        for country_param in ["&country=tw", ""] {
            let it_url = format!(
                "https://itunes.apple.com/search?term={}&entity=album{}&limit=5",
                urlencoding::encode(tv),
                country_param
            );
            let request = client.get(&it_url).timeout(std::time::Duration::from_secs(6));
            let reply = ITUNES_LIMITER.send(request, background).await;
            if matches!(reply, Err(HostError::Busy)) {
                break 'it_find_loop;
            }
            if let Ok(resp) = reply {
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    for r in json.get("results").and_then(|v| v.as_array()).into_iter().flatten() {
                        let cname = r.get("collectionName").and_then(|v| v.as_str()).unwrap_or("");
                        if !album_title_matches(cname, tv, "") {
                            continue;
                        }
                        if let Some(a) = r.get("artistName").and_then(|v| v.as_str()) {
                            if !a.trim().is_empty() && !is_unknown_artist(a) {
                                return Ok(Some(a.trim().to_string()));
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. MusicBrainz Release API fallback
    {
        let mb_url = format!(
            "https://musicbrainz.org/ws/2/release/?query=release:{}&fmt=json&limit=5",
            urlencoding::encode(&clean_title)
        );
        let request = client
            .get(&mb_url)
            .timeout(std::time::Duration::from_secs(7))
            .header("User-Agent", concat!("rooPlayer/", env!("CARGO_PKG_VERSION"), " (https://github.com/tzungli/roop2)"));
        if let MbReply::Response(resp) = mb_send(request, background).await {
            if let Ok(json) = resp.json::<serde_json::Value>().await {
                for rel in json.get("releases").and_then(|v| v.as_array()).into_iter().flatten() {
                    let names: Vec<&str> = rel
                        .get("artist-credit")
                        .and_then(|v| v.as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|a| a.get("name").and_then(|v| v.as_str()))
                        .collect();
                    let joined = names.join(", ");
                    if !joined.is_empty() && !is_unknown_artist(&joined) {
                        return Ok(Some(joined));
                    }
                }
            }
        }
    }

    if unanswered != unanswered_requests() {
        return Err("RATE_LIMITED".to_string());
    }
    Ok(None)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WikiTrackStub {
    pub id: String,
    pub title: String,
    pub track_number: usize,
    pub disc_number: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WikiCreditItem {
    pub track_id: String,
    pub person_name: String,
    pub role: String,
    pub role_raw: String,
    pub source: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WikiAlbumCreditsResponse {
    pub found: bool,
    pub rate_limited: bool,
    pub wiki_title: String,
    pub label: String,
    pub year: Option<u32>,
    pub tracks: Vec<WikiTrackStub>,
    pub credits: Vec<WikiCreditItem>,
}

pub(super) struct ParsedWikiAlbumCredits {
    pub(super) label: String,
    pub(super) year: Option<u32>,
    pub(super) tracks: Vec<WikiTrackStub>,
    pub(super) credits: Vec<WikiCreditItem>,
}

pub(super) fn strip_xml_comments_and_refs(input: &str) -> String {
    // 1. Strip <!-- ... -->
    let mut no_comm = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("<!--") {
        no_comm.push_str(&rest[..pos]);
        if let Some(end) = rest[pos + 4..].find("-->") {
            rest = &rest[pos + 4 + end + 3..];
        } else {
            rest = "";
            break;
        }
    }
    no_comm.push_str(rest);

    // 2. Replace <br>, <br/>, <br /> with ", " so multi-line credits split cleanly
    let mut br_norm = String::with_capacity(no_comm.len());
    let mut r = no_comm.as_str();
    while let Some(pos) = r.find('<') {
        br_norm.push_str(&r[..pos]);
        let after = &r[pos..];
        let lower_prefix: String = after.chars().take(12).collect::<String>().to_ascii_lowercase();
        if lower_prefix.starts_with("<br") {
            if let Some(gt) = after.find('>') {
                br_norm.push_str(", ");
                r = &after[gt + 1..];
                continue;
            }
        }
        if lower_prefix.starts_with("<ref") {
            if let Some(gt) = after.find('>') {
                let tag_body = &after[..gt];
                if tag_body.ends_with('/') {
                    r = &after[gt + 1..];
                    continue;
                }
                let after_open = &after[gt + 1..];
                if let Some(close_idx) = after_open.to_ascii_lowercase().find("</ref>") {
                    r = &after_open[close_idx + 6..];
                    continue;
                }
                r = &after[gt + 1..];
                continue;
            }
        }
        br_norm.push('<');
        r = &after[1..];
    }
    br_norm.push_str(r);
    br_norm
}

pub(super) fn clean_wiki_value(raw: &str) -> String {
    let mut s = strip_xml_comments_and_refs(raw);

    // Unwrap [[Target|Label]] -> Label and [[Target]] -> Target
    let mut link_out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(op) = rest.find("[[") {
        link_out.push_str(&rest[..op]);
        let after = &rest[op + 2..];
        if let Some(cl) = after.find("]]") {
            let inner = &after[..cl];
            if let Some(pipe) = inner.rfind('|') {
                link_out.push_str(inner[pipe + 1..].trim());
            } else {
                link_out.push_str(inner.trim());
            }
            rest = &after[cl + 2..];
        } else {
            link_out.push_str(&rest[op..]);
            rest = "";
            break;
        }
    }
    link_out.push_str(rest);
    s = link_out;

    // Strip / unwrap simple {{...}} templates
    let mut tpl_out = String::with_capacity(s.len());
    let mut trest = s.as_str();
    while let Some(op) = trest.find("{{") {
        tpl_out.push_str(&trest[..op]);
        let after = &trest[op + 2..];
        if let Some(cl) = after.find("}}") {
            let inner = after[..cl].trim();
            let parts: Vec<&str> = inner.split('|').collect();
            let name_l = parts.first().map(|x| x.trim().to_ascii_lowercase()).unwrap_or_default();
            if matches!(name_l.as_str(), "link" | "ilh" | "le" | "tsl" | "nowrap" | "lang" | "zh-hant" | "zh-hans") {
                if let Some(disp) = parts.get(1) {
                    let cleaned_disp = disp.split('=').next_back().unwrap_or(disp).trim();
                    if !cleaned_disp.is_empty() {
                        tpl_out.push_str(cleaned_disp);
                    }
                }
            } else if name_l.starts_with("start date") {
                let digits: String = parts
                    .iter()
                    .skip(1)
                    .filter(|p| p.trim().chars().all(|c| c.is_ascii_digit()))
                    .take(3)
                    .map(|p| p.trim())
                    .collect::<Vec<_>>()
                    .join("-");
                tpl_out.push_str(&digits);
            }
            trest = &after[cl + 2..];
        } else {
            tpl_out.push_str(&trest[op..]);
            trest = "";
            break;
        }
    }
    tpl_out.push_str(trest);

    let stripped = tpl_out.replace("'''", "").replace("''", "");
    decode_html_entities(&stripped).trim().to_string()
}

pub(super) fn split_wiki_people(val: &str) -> Vec<String> {
    let cleaned = strip_edition_parens(&clean_wiki_value(val));
    let mut people = Vec::new();
    for raw_part in cleaned.split([',', '，', '、', '/', '；', ';', '\n']) {
        let mut p = raw_part.trim().to_string();
        // Strip leading inline role labels like "詞：" / "曲：" / "編曲："
        for prefix in ["作詞：", "作詞:", "作词：", "作词:", "作曲：", "作曲:", "編曲：", "編曲:", "编曲：", "编曲:", "製作人：", "製作人:", "製作：", "製作:", "監製：", "監製:", "詞：", "詞:", "曲：", "曲:"] {
            if let Some(stripped) = p.strip_prefix(prefix) {
                p = stripped.trim().to_string();
            }
        }
        let p_l = p.to_ascii_lowercase();
        if p.is_empty()
            || p == "-"
            || p == "—"
            || p == "無"
            || p == "无"
            || p == "純音樂"
            || p == "纯音乐"
            || p_l == "instrumental"
            || p_l == "n/a"
            || p.chars().count() > 40
        {
            continue;
        }
        if !people.iter().any(|x: &String| x.eq_ignore_ascii_case(&p)) {
            people.push(p);
        }
    }
    people
}

pub(super) fn map_wiki_extra_role(extra_col: &str, raw_val: &str) -> (&'static str, String) {
    let col_l = extra_col.trim().to_ascii_lowercase();
    let val_l = raw_val.trim();
    if val_l.contains("監製") || val_l.contains("监制") || val_l.contains("製作") || val_l.contains("制作") {
        return ("producer", "製作人".to_string());
    }
    if val_l.contains("混音") || val_l.contains("錄音") || val_l.contains("录音") {
        return ("engineer", "錄音 / 混音工程".to_string());
    }
    if col_l.contains("監製") || col_l.contains("监制") || col_l.contains("製作") || col_l.contains("制作") || col_l.contains("producer") {
        return ("producer", clean_wiki_value(extra_col));
    }
    if col_l.contains("混音") || col_l.contains("錄音") || col_l.contains("录音") || col_l.contains("engineer") {
        return ("engineer", clean_wiki_value(extra_col));
    }
    ("arranger", "編曲".to_string())
}

pub(super) fn extract_year_from_str(s: &str) -> Option<u32> {
    let chars: Vec<char> = s.chars().collect();
    for w in chars.windows(4) {
        if w.iter().all(|c| c.is_ascii_digit()) {
            let y_str: String = w.iter().collect();
            if let Ok(y) = y_str.parse::<u32>() {
                if (1940..=2035).contains(&y) {
                    return Some(y);
                }
            }
        }
    }
    None
}

pub(super) fn parse_zh_wiki_album_credits(wikitext: &str) -> ParsedWikiAlbumCredits {
    let mut label = String::new();
    let mut year: Option<u32> = None;
    let mut album_producers: Vec<String> = Vec::new();
    let mut tracks: Vec<WikiTrackStub> = Vec::new();
    let mut credits: Vec<WikiCreditItem> = Vec::new();

    #[derive(Default)]
    struct DiscSection {
        disc_num: usize,
        all_lyrics: String,
        all_music: String,
        extra_column: String,
        titles: std::collections::BTreeMap<usize, String>,
        lyrics: std::collections::BTreeMap<usize, String>,
        music: std::collections::BTreeMap<usize, String>,
        extra: std::collections::BTreeMap<usize, String>,
    }

    let mut sections: Vec<DiscSection> = Vec::new();
    let mut cur_sec = DiscSection {
        disc_num: 1,
        ..Default::default()
    };

    for raw_line in wikitext.lines() {
        let line = raw_line.trim();
        let lower = line.to_ascii_lowercase();
        if lower.contains("{{tracklist") || lower.contains("{{track listing") {
            if !cur_sec.titles.is_empty() {
                let next_disc = cur_sec.disc_num + 1;
                sections.push(cur_sec);
                cur_sec = DiscSection {
                    disc_num: next_disc,
                    ..Default::default()
                };
            }
            continue;
        }

        if !line.starts_with('|') {
            continue;
        }
        let body = line.trim_start_matches('|').trim();
        let Some((k_raw, v_raw)) = body.split_once('=') else {
            continue;
        };
        let key = k_raw.trim().to_ascii_lowercase();
        let val = v_raw.trim();
        if val.is_empty() {
            continue;
        }

        if matches!(key.as_str(), "producer" | "製作人" | "制作人" | "監製" | "监制") {
            for p in split_wiki_people(val) {
                if !album_producers.iter().any(|x| x.eq_ignore_ascii_case(&p)) {
                    album_producers.push(p);
                }
            }
            continue;
        }
        if matches!(key.as_str(), "label" | "唱片公司") && label.is_empty() {
            let cleaned = clean_wiki_value(val);
            if !cleaned.is_empty() {
                label = cleaned;
            }
            continue;
        }
        if matches!(key.as_str(), "released" | "發行日期" | "发行日期") && year.is_none() {
            year = extract_year_from_str(&clean_wiki_value(val));
            continue;
        }

        match key.as_str() {
            "all_lyrics" => cur_sec.all_lyrics = val.to_string(),
            "all_music" => cur_sec.all_music = val.to_string(),
            "extra_column" => cur_sec.extra_column = val.to_string(),
            _ => {
                if let Some(num_str) = key.strip_prefix("title") {
                    if let Ok(n) = num_str.parse::<usize>() {
                        let cleaned = clean_wiki_value(val);
                        if !cleaned.is_empty() {
                            cur_sec.titles.insert(n, cleaned);
                        }
                    }
                } else if let Some(num_str) = key.strip_prefix("lyrics") {
                    if let Ok(n) = num_str.parse::<usize>() {
                        cur_sec.lyrics.insert(n, val.to_string());
                    }
                } else if let Some(num_str) = key.strip_prefix("music") {
                    if let Ok(n) = num_str.parse::<usize>() {
                        cur_sec.music.insert(n, val.to_string());
                    }
                } else if let Some(num_str) = key.strip_prefix("extra") {
                    if let Ok(n) = num_str.parse::<usize>() {
                        cur_sec.extra.insert(n, val.to_string());
                    }
                }
            }
        }
    }
    if !cur_sec.titles.is_empty() {
        sections.push(cur_sec);
    }

    for p in album_producers {
        credits.push(WikiCreditItem {
            track_id: String::new(),
            person_name: p,
            role: "producer".to_string(),
            role_raw: "製作人".to_string(),
            source: "wikipedia".to_string(),
        });
    }

    for sec in sections {
        for (n, title) in &sec.titles {
            let tid = format!("wiki_{}_{}", sec.disc_num, n);
            tracks.push(WikiTrackStub {
                id: tid.clone(),
                title: title.clone(),
                track_number: *n,
                disc_number: sec.disc_num,
            });

            let lyric_src = sec.lyrics.get(n).map(|s| s.as_str()).unwrap_or(sec.all_lyrics.as_str());
            for person in split_wiki_people(lyric_src) {
                credits.push(WikiCreditItem {
                    track_id: tid.clone(),
                    person_name: person,
                    role: "lyricist".to_string(),
                    role_raw: "作詞".to_string(),
                    source: "wikipedia".to_string(),
                });
            }

            let music_src = sec.music.get(n).map(|s| s.as_str()).unwrap_or(sec.all_music.as_str());
            for person in split_wiki_people(music_src) {
                credits.push(WikiCreditItem {
                    track_id: tid.clone(),
                    person_name: person,
                    role: "composer".to_string(),
                    role_raw: "作曲".to_string(),
                    source: "wikipedia".to_string(),
                });
            }

            if let Some(ex_val) = sec.extra.get(n) {
                let (role, role_raw) = map_wiki_extra_role(&sec.extra_column, ex_val);
                for person in split_wiki_people(ex_val) {
                    credits.push(WikiCreditItem {
                        track_id: tid.clone(),
                        person_name: person,
                        role: role.to_string(),
                        role_raw: role_raw.clone(),
                        source: "wikipedia".to_string(),
                    });
                }
            }
        }
    }

    ParsedWikiAlbumCredits {
        label,
        year,
        tracks,
        credits,
    }
}

#[tauri::command]
pub async fn metadata_fetch_wiki_album_credits(
    title: String,
    artist: String,
) -> Result<WikiAlbumCreditsResponse, String> {
    about(Topic::Credits, fetch_wiki_album_credits(title, artist, false)).await
}

pub(crate) async fn fetch_wiki_album_credits(
    title: String,
    artist: String,
    background: bool,
) -> Result<WikiAlbumCreditsResponse, String> {
    let empty_resp = |rate_limited: bool| WikiAlbumCreditsResponse {
        found: false,
        rate_limited,
        wiki_title: String::new(),
        label: String::new(),
        year: None,
        tracks: Vec::new(),
        credits: Vec::new(),
    };
    let mut pq = prepare_album_query(&title, &artist).await;
    if pq.clean_title.is_empty() {
        return Ok(empty_resp(false));
    }
    if let Some(cached) = lookup_cached_album_meta_by_prefix(&pq.clean_title, &pq.primary_artist).await {
        if !cached.resolved_title.is_empty() {
            push_unique_variant(&mut pq.title_variants, &cached.resolved_title);
        }
    }
    let clean_title = pq.clean_title;
    let title_variants = pq.title_variants;
    let primary_artist = pq.primary_artist;
    let artist_joined = pq.artist_joined;

    let mut queries = Vec::new();
    for tv in title_variants.iter().take(3) {
        if !primary_artist.is_empty() {
            push_unique_variant(&mut queries, &format!("{} {} 專輯", tv, primary_artist));
        }
        push_unique_variant(&mut queries, &format!("{} 專輯", tv));
        push_unique_variant(&mut queries, tv);
    }

    let client = shared_http_client();
    let mut tried_titles = Vec::new();
    let mut rev_fetches = 0usize;

    for wq in queries.into_iter().take(3) {
        if rev_fetches >= 4 {
            break;
        }
        let search_url = format!(
            "https://zh.wikipedia.org/w/api.php?action=query&list=search&srlimit=3&srsearch={}&format=json&origin=*",
            urlencoding::encode(&wq)
        );
        let request = client
            .get(&search_url)
            .timeout(std::time::Duration::from_secs(7))
            .header("User-Agent", APP_USER_AGENT);
        let resp = match WIKI_LIMITER.send(request, background).await {
            Ok(resp) => resp,
            Err(HostError::Busy) => return Ok(empty_resp(true)),
            Err(HostError::Network) => continue,
        };
        let Ok(json) = resp.json::<serde_json::Value>().await else {
            continue;
        };
        for h in json.pointer("/query/search").and_then(|v| v.as_array()).into_iter().flatten().take(2) {
            if rev_fetches >= 4 {
                break;
            }
            let hit_title = h.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
            if hit_title.is_empty() || tried_titles.iter().any(|t: &String| t == hit_title) {
                continue;
            }
            tried_titles.push(hit_title.to_string());
            if !primary_artist.is_empty()
                && normalize_album_match(hit_title) == normalize_album_match(&primary_artist)
                && normalize_album_match(&clean_title) != normalize_album_match(&primary_artist)
            {
                continue;
            }

            rev_fetches += 1;
            let rev_url = format!(
                "https://zh.wikipedia.org/w/api.php?action=query&prop=revisions&rvprop=content&rvslots=main&redirects=1&titles={}&format=json&origin=*",
                urlencoding::encode(hit_title)
            );
            let request = client
                .get(&rev_url)
                .timeout(std::time::Duration::from_secs(8))
                .header("User-Agent", APP_USER_AGENT);
            let rev_resp = match WIKI_LIMITER.send(request, background).await {
                Ok(resp) => resp,
                Err(HostError::Busy) => return Ok(empty_resp(true)),
                Err(HostError::Network) => continue,
            };
            let Ok(rev_json) = rev_resp.json::<serde_json::Value>().await else {
                continue;
            };
            let Some(pages) = rev_json.pointer("/query/pages").and_then(|v| v.as_object()) else {
                continue;
            };
            let Some(wikitext) = pages
                .values()
                .next()
                .and_then(|p| p.get("revisions"))
                .and_then(|r| r.as_array())
                .and_then(|a| a.first())
                .and_then(|r| r.pointer("/slots/main/*"))
                .and_then(|v| v.as_str())
            else {
                continue;
            };

            let w_lower = wikitext.to_ascii_lowercase();
            let looks_like_album = w_lower.contains("infobox album")
                || wikitext.contains("音樂專輯")
                || wikitext.contains("音乐专辑")
                || wikitext.contains("錄音室專輯")
                || wikitext.contains("录音室专辑")
                || w_lower.contains("{{tracklist")
                || w_lower.contains("{{track listing");
            if !looks_like_album {
                continue;
            }
            if !artist_joined.is_empty() && !artist_name_matches(wikitext, &artist_joined, "") {
                continue;
            }

            let parsed = parse_zh_wiki_album_credits(wikitext);
            if !parsed.credits.is_empty() {
                return Ok(WikiAlbumCreditsResponse {
                    found: true,
                    rate_limited: false,
                    wiki_title: hit_title.to_string(),
                    label: parsed.label,
                    year: parsed.year,
                    tracks: parsed.tracks,
                    credits: parsed.credits,
                });
            }
        }
    }

    Ok(empty_resp(false))
}

#[derive(Debug, Clone)]
pub(super) enum RatingFetchHttpOutcome<T> {
    Hit(T),
    Miss,
    RateLimited,
    AuthFailed,
    NetworkError,
}

pub(crate) fn extract_discogs_api_url_from_web_url(raw_url: &str) -> Option<(bool, String)> {
    let lower = raw_url.trim().to_ascii_lowercase();
    if !lower.contains("discogs.com/") {
        return None;
    }
    for (marker, is_master) in [("/master/", true), ("/release/", false)] {
        if let Some(pos) = lower.find(marker) {
            let tail = &raw_url[pos + marker.len()..];
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                let api_url = if is_master {
                    format!("https://api.discogs.com/masters/{}", digits)
                } else {
                    format!("https://api.discogs.com/releases/{}", digits)
                };
                return Some((is_master, api_url));
            }
        }
    }
    None
}

pub(super) fn strip_discogs_numeric_disambiguation(s: &str) -> &str {
    let trimmed = s.trim();
    if trimmed.ends_with(')') {
        if let Some(open) = trimmed.rfind(" (") {
            let inner = &trimmed[open + 2..trimmed.len() - 1];
            if !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit()) {
                return trimmed[..open].trim();
            }
        }
    }
    trimmed
}

pub(super) fn parse_discogs_artist_candidates(raw_artist_part: &str) -> Vec<String> {
    let mut out = Vec::new();
    for seg in raw_artist_part.split(" = ") {
        let no_star = seg.trim().trim_end_matches('*').trim();
        let cleaned = strip_discogs_numeric_disambiguation(no_star);
        if !cleaned.is_empty() && !out.iter().any(|x| x == cleaned) {
            out.push(cleaned.to_string());
        }
        if !no_star.is_empty() && !out.iter().any(|x| x == no_star) {
            out.push(no_star.to_string());
        }
    }
    out
}

pub(super) fn discogs_result_title_matches(raw_title: &str, pq: &PreparedAlbumQuery) -> bool {
    let no_target_artist = pq.artist_joined.trim().is_empty() && pq.clean_artist_cn.trim().is_empty();
    let title_matched = |cand_alb: &str| -> bool {
        if pq
            .title_variants
            .iter()
            .any(|tv| album_title_matches(cand_alb, tv, &pq.clean_title_cn))
        {
            return true;
        }
        if pq.cjk || has_cjk(cand_alb) {
            return album_title_fuzzy_token_matches_ex(cand_alb, &pq.clean_title, &pq.artist_variants);
        }
        false
    };

    if let Some((dg_art_raw, dg_alb)) = raw_title.split_once(" - ") {
        let art_ok = no_target_artist || {
            let art_cands = parse_discogs_artist_candidates(dg_art_raw);
            art_cands
                .iter()
                .any(|da| artist_name_matches(da, &pq.artist_joined, &pq.clean_artist_cn))
        };
        art_ok && title_matched(dg_alb)
    } else {
        let art_ok = no_target_artist
            || artist_name_matches(raw_title, &pq.artist_joined, &pq.clean_artist_cn);
        art_ok && title_matched(raw_title)
    }
}

pub(super) fn extract_discogs_community_rating(json: &serde_json::Value) -> Option<(f64, u64)> {
    let avg = json
        .pointer("/community/rating/average")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let cnt = json
        .pointer("/community/rating/count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if avg > 0.0 && avg <= 5.0 && cnt > 0 {
        Some((avg, cnt))
    } else {
        None
    }
}

pub(super) async fn fetch_discogs_json(
    client: &reqwest::Client,
    ua: &str,
    url: &str,
    background: bool,
) -> RatingFetchHttpOutcome<serde_json::Value> {
    if background {
        let last_ms = DISCOGS_LAST_RESP_MS.load(Ordering::Relaxed);
        let now = limiter_now_ms();
        if last_ms > 0 && now.saturating_sub(last_ms) > 62_000 {
            DISCOGS_LAST_REMAINING.store(if has_discogs_credentials() { 60 } else { 25 }, Ordering::Relaxed);
        } else if DISCOGS_LAST_REMAINING.load(Ordering::Relaxed) <= 10 {
            return RatingFetchHttpOutcome::RateLimited;
        }
    }
    let _online = (!DISCOGS_LIMITER.is_cooling_down()).then(net_activity::begin);
    if !DISCOGS_LIMITER.acquire_with_priority(background).await {
        return RatingFetchHttpOutcome::RateLimited;
    }
    let mut req = client
        .get(url)
        .timeout(std::time::Duration::from_secs(8))
        .header("User-Agent", ua);
    if let Some(auth) = discogs_auth_header_value() {
        req = req.header("Authorization", auth);
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(_) => return RatingFetchHttpOutcome::NetworkError,
    };
    DISCOGS_LAST_RESP_MS.store(limiter_now_ms(), Ordering::Relaxed);
    if let Some(rem) = resp
        .headers()
        .get("x-discogs-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        DISCOGS_LAST_REMAINING.store(rem, Ordering::Relaxed);
    }
    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let asked = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        DISCOGS_LAST_REMAINING.store(0, Ordering::Relaxed);
        DISCOGS_LIMITER.refused(asked);
        return RatingFetchHttpOutcome::RateLimited;
    }
    DISCOGS_LIMITER.answered();
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED
        || resp.status() == reqwest::StatusCode::FORBIDDEN
    {
        return RatingFetchHttpOutcome::AuthFailed;
    }
    if !resp.status().is_success() {
        return RatingFetchHttpOutcome::Miss;
    }
    match resp.json::<serde_json::Value>().await {
        Ok(json) => RatingFetchHttpOutcome::Hit(json),
        Err(_) => RatingFetchHttpOutcome::Miss,
    }
}

/// One document of the Discogs API for something a person is waiting for. `missing`, `busy`,
/// `denied` (the token is not accepted) or `failed` when there is none.
pub(crate) async fn discogs_get(path: &str) -> Result<serde_json::Value, &'static str> {
    let ua = concat!("rooPlayer/", env!("CARGO_PKG_VERSION"), " (https://github.com/tzungli/roop2)");
    match fetch_discogs_json(shared_http_client(), ua, &format!("https://api.discogs.com/{path}"), false).await {
        RatingFetchHttpOutcome::Hit(v) => Ok(v),
        RatingFetchHttpOutcome::Miss => Err("missing"),
        RatingFetchHttpOutcome::RateLimited => Err("busy"),
        RatingFetchHttpOutcome::AuthFailed => Err("denied"),
        RatingFetchHttpOutcome::NetworkError => Err("failed"),
    }
}

/// A Discogs name without the "(2)" that tells namesakes apart and the "*" of another spelling.
pub(crate) fn plain_discogs_name(raw: &str) -> String {
    strip_discogs_numeric_disambiguation(raw.trim().trim_end_matches('*')).to_string()
}

pub(super) async fn fetch_discogs_rating_from_api_url(
    client: &reqwest::Client,
    ua: &str,
    is_master: bool,
    api_url: &str,
    background: bool,
) -> RatingFetchHttpOutcome<(f64, u64)> {
    let json = match fetch_discogs_json(client, ua, api_url, background).await {
        RatingFetchHttpOutcome::Hit(j) => j,
        RatingFetchHttpOutcome::Miss => return RatingFetchHttpOutcome::Miss,
        RatingFetchHttpOutcome::RateLimited => return RatingFetchHttpOutcome::RateLimited,
        RatingFetchHttpOutcome::AuthFailed => return RatingFetchHttpOutcome::AuthFailed,
        RatingFetchHttpOutcome::NetworkError => return RatingFetchHttpOutcome::NetworkError,
    };
    if is_master {
        let Some(main_rel_url) = json.get("main_release_url").and_then(|v| v.as_str()) else {
            return RatingFetchHttpOutcome::Miss;
        };
        return match fetch_discogs_json(client, ua, main_rel_url, background).await {
            RatingFetchHttpOutcome::Hit(rel_json) => match extract_discogs_community_rating(&rel_json) {
                Some(r) => RatingFetchHttpOutcome::Hit(r),
                None => RatingFetchHttpOutcome::Miss,
            },
            RatingFetchHttpOutcome::RateLimited => RatingFetchHttpOutcome::RateLimited,
            RatingFetchHttpOutcome::AuthFailed => RatingFetchHttpOutcome::AuthFailed,
            RatingFetchHttpOutcome::NetworkError => RatingFetchHttpOutcome::NetworkError,
            RatingFetchHttpOutcome::Miss => RatingFetchHttpOutcome::Miss,
        };
    }

    match extract_discogs_community_rating(&json) {
        Some(r) => RatingFetchHttpOutcome::Hit(r),
        None => RatingFetchHttpOutcome::Miss,
    }
}

pub(super) async fn try_fetch_musicbrainz_rating(
    client: &reqwest::Client,
    ua: &str,
    pq: &PreparedAlbumQuery,
    background: bool,
) -> (RatingFetchHttpOutcome<(f64, u64)>, Option<(bool, String)>) {
    let mut discogs_hint: Option<(bool, String)> = None;
    let art_clause = if pq.primary_artist.is_empty() {
        String::new()
    } else {
        format!("+AND+artist:{}", urlencoding::encode(&format!("\"{}\"", pq.primary_artist)))
    };
    let mb_search_url = format!(
        "https://musicbrainz.org/ws/2/release-group/?query=releasegroup:{}{}&fmt=json&limit=5",
        urlencoding::encode(&format!("\"{}\"", pq.clean_title)),
        art_clause
    );
    let request = client
        .get(&mb_search_url)
        .timeout(std::time::Duration::from_secs(8))
        .header("User-Agent", ua);
    let resp = match mb_send(request, background).await {
        MbReply::Response(r) => r,
        MbReply::Busy => return (RatingFetchHttpOutcome::RateLimited, None),
        MbReply::NetworkError => return (RatingFetchHttpOutcome::NetworkError, None),
    };
    if !resp.status().is_success() {
        return (RatingFetchHttpOutcome::Miss, None);
    }
    let Ok(json) = resp.json::<serde_json::Value>().await else {
        return (RatingFetchHttpOutcome::Miss, None);
    };
    let rg_hit = json
        .get("release-groups")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter().find(|rg| {
                let art_name = rg
                    .get("artist-credit")
                    .and_then(|v| v.as_array())
                    .map(|credits| {
                        credits
                            .iter()
                            .filter_map(|ac| {
                                ac.get("name")
                                    .or_else(|| ac.pointer("/artist/name"))
                                    .and_then(|v| v.as_str())
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let mb_title = rg.get("title").and_then(|v| v.as_str()).unwrap_or("");
                pq.title_variants
                    .iter()
                    .any(|tv| album_title_matches(mb_title, tv, &pq.clean_title_cn))
                    && (pq.primary_artist.is_empty()
                        || artist_name_matches(&art_name, &pq.artist_joined, &pq.clean_artist_cn))
            })
        });
    let Some(rg) = rg_hit else {
        return (RatingFetchHttpOutcome::Miss, None);
    };
    let Some(rg_id) = rg.get("id").and_then(|v| v.as_str()) else {
        return (RatingFetchHttpOutcome::Miss, None);
    };
    let det_url = format!(
        "https://musicbrainz.org/ws/2/release-group/{}?inc=ratings+url-rels&fmt=json",
        rg_id
    );
    let request = client
        .get(&det_url)
        .timeout(std::time::Duration::from_secs(8))
        .header("User-Agent", ua);
    let det_resp = match mb_send(request, background).await {
        MbReply::Response(r) => r,
        MbReply::Busy => return (RatingFetchHttpOutcome::RateLimited, None),
        MbReply::NetworkError => return (RatingFetchHttpOutcome::NetworkError, None),
    };
    if !det_resp.status().is_success() {
        return (RatingFetchHttpOutcome::Miss, None);
    }
    if let Ok(det) = det_resp.json::<serde_json::Value>().await {
        let val = det
            .pointer("/rating/value")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let votes = det
            .pointer("/rating/votes-count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        if val > 0.0 && val <= 5.0 && votes > 0 {
            return (RatingFetchHttpOutcome::Hit((val, votes)), None);
        }
        if let Some(rels) = det.get("relations").and_then(|v| v.as_array()) {
            for rel in rels {
                if let Some(u) = rel.pointer("/url/resource").and_then(|v| v.as_str()) {
                    if let Some(parsed) = extract_discogs_api_url_from_web_url(u) {
                        discogs_hint = Some(parsed);
                        break;
                    }
                }
            }
        }
    }
    (RatingFetchHttpOutcome::Miss, discogs_hint)
}

pub(super) async fn try_fetch_discogs_search_rating(
    client: &reqwest::Client,
    ua: &str,
    pq: &PreparedAlbumQuery,
    background: bool,
) -> RatingFetchHttpOutcome<(f64, u64)> {
    if !has_discogs_credentials() {
        return RatingFetchHttpOutcome::Miss;
    }
    let mut queries = Vec::new();
    for tv in pq.title_variants.iter().take(2) {
        if pq.primary_artist.is_empty() {
            push_unique_variant(&mut queries, tv);
        } else {
            push_unique_variant(&mut queries, &format!("{} {}", pq.primary_artist, tv));
        }
    }
    if pq.artist_variants.len() > 1 {
        if let Some(alt_artist) = pq
            .artist_variants
            .iter()
            .skip(1)
            .find(|a| !a.eq_ignore_ascii_case(&pq.primary_artist) && !is_unknown_artist(a))
        {
            push_unique_variant(&mut queries, &format!("{} {}", alt_artist, pq.clean_title));
        }
    }
    if pq.cjk && !pq.clean_title_cn.is_empty() {
        if pq.clean_artist_cn.is_empty() {
            push_unique_variant(&mut queries, &pq.clean_title_cn);
        } else {
            push_unique_variant(&mut queries, &format!("{} {}", pq.clean_artist_cn, pq.clean_title_cn));
        }
    }

    let mut had_rate_limit = false;
    let mut had_auth_fail = false;
    let mut had_net_err = false;
    let match_take = if background { 1 } else { 2 };

    'outer_q: for query_str in queries.into_iter().take(2) {
        let mut matched_any_in_query = false;
        for search_type in ["master", "release"] {
            let dg_search_url = format!(
                "https://api.discogs.com/database/search?q={}&type={}&per_page=5",
                urlencoding::encode(&query_str),
                search_type
            );
            let json = match fetch_discogs_json(client, ua, &dg_search_url, background).await {
                RatingFetchHttpOutcome::Hit(j) => j,
                RatingFetchHttpOutcome::Miss => continue,
                RatingFetchHttpOutcome::RateLimited => {
                    had_rate_limit = true;
                    break 'outer_q;
                }
                RatingFetchHttpOutcome::AuthFailed => {
                    had_auth_fail = true;
                    break 'outer_q;
                }
                RatingFetchHttpOutcome::NetworkError => {
                    had_net_err = true;
                    continue;
                }
            };
            let Some(results) = json.get("results").and_then(|v| v.as_array()) else {
                continue;
            };
            let mut matched_items: Vec<(&serde_json::Value, u64)> = results
                .iter()
                .filter(|it| {
                    let rt = it.get("title").and_then(|v| v.as_str()).unwrap_or("");
                    discogs_result_title_matches(rt, pq)
                })
                .map(|it| {
                    let have = it.pointer("/community/have").and_then(|v| v.as_u64()).unwrap_or(0);
                    (it, have)
                })
                .collect();
            if !matched_items.is_empty() {
                matched_any_in_query = true;
            }
            matched_items.sort_by(|a, b| b.1.cmp(&a.1));

            let is_master = search_type == "master";
            for (item, _) in matched_items.into_iter().take(match_take) {
                let Some(res_url) = item.get("resource_url").and_then(|v| v.as_str()) else {
                    continue;
                };
                match fetch_discogs_rating_from_api_url(client, ua, is_master, res_url, background).await {
                    RatingFetchHttpOutcome::Hit(r) => return RatingFetchHttpOutcome::Hit(r),
                    RatingFetchHttpOutcome::Miss => {}
                    RatingFetchHttpOutcome::RateLimited => {
                        had_rate_limit = true;
                        break 'outer_q;
                    }
                    RatingFetchHttpOutcome::AuthFailed => {
                        had_auth_fail = true;
                        break 'outer_q;
                    }
                    RatingFetchHttpOutcome::NetworkError => had_net_err = true,
                }
            }
        }
        if matched_any_in_query {
            break 'outer_q;
        }
    }

    if had_auth_fail {
        RatingFetchHttpOutcome::AuthFailed
    } else if had_rate_limit {
        RatingFetchHttpOutcome::RateLimited
    } else if had_net_err {
        RatingFetchHttpOutcome::NetworkError
    } else {
        RatingFetchHttpOutcome::Miss
    }
}

pub(super) fn rating_hit_json(avg: f64, cnt: u64, source: &str) -> serde_json::Value {
    serde_json::json!({
        "found": true,
        "status": "ok",
        "rating": (avg * 100.0).round() / 100.0,
        "votes": cnt,
        "source": source
    })
}

pub(super) fn rating_miss_status_str(
    dg_outcomes: &[&RatingFetchHttpOutcome<(f64, u64)>],
    mb_outcome: Option<&RatingFetchHttpOutcome<(f64, u64)>>,
    prefer_discogs: bool,
) -> &'static str {
    if dg_outcomes.iter().any(|o| matches!(o, RatingFetchHttpOutcome::AuthFailed)) {
        return "auth_required";
    }
    if dg_outcomes.iter().any(|o| matches!(o, RatingFetchHttpOutcome::RateLimited)) {
        return "rate_limited";
    }
    if !prefer_discogs
        && matches!(mb_outcome, Some(RatingFetchHttpOutcome::RateLimited))
        && dg_outcomes.iter().all(|o| !matches!(o, RatingFetchHttpOutcome::Miss))
    {
        return "rate_limited";
    }
    if dg_outcomes.iter().any(|o| matches!(o, RatingFetchHttpOutcome::NetworkError))
        || matches!(mb_outcome, Some(RatingFetchHttpOutcome::NetworkError))
    {
        return "network_error";
    }
    "not_found"
}

#[tauri::command]
pub async fn metadata_fetch_album_rating(
    album_title: String,
    artist_name: Option<String>,
    prefer_discogs: Option<bool>,
    background: Option<bool>,
) -> Result<serde_json::Value, String> {
    about(Topic::Ratings, fetch_album_rating(album_title, artist_name, prefer_discogs, background)).await
}

async fn fetch_album_rating(
    album_title: String,
    artist_name: Option<String>,
    prefer_discogs: Option<bool>,
    background: Option<bool>,
) -> Result<serde_json::Value, String> {
    let mut pq = prepare_album_query(&album_title, artist_name.as_deref().unwrap_or("")).await;
    if pq.clean_title.is_empty() {
        return Ok(serde_json::json!({ "found": false, "status": "not_found" }));
    }
    if let Some(cached) = lookup_cached_album_meta_by_prefix(&pq.clean_title, &pq.primary_artist).await {
        if !cached.resolved_title.is_empty() {
            push_unique_variant(&mut pq.title_variants, &cached.resolved_title);
        }
    }

    let client = shared_http_client();
    let ua = concat!("rooPlayer/", env!("CARGO_PKG_VERSION"), " (https://github.com/tzungli/roop2)");
    let is_prefer_dg = prefer_discogs.unwrap_or(false);
    let is_bg = background.unwrap_or(false);
    let mut dg_misses: Vec<RatingFetchHttpOutcome<(f64, u64)>> = Vec::new();
    let mb_miss: Option<RatingFetchHttpOutcome<(f64, u64)>>;

    if !is_bg {
        // Foreground interactive album view: query Discogs and MusicBrainz concurrently
        // (~2x faster response) while preserving `prefer_discogs` priority order.
        let (dg_res, (mb_res, discogs_hint)) = tokio::join!(
            try_fetch_discogs_search_rating(client, ua, &pq, false),
            try_fetch_musicbrainz_rating(client, ua, &pq, false),
        );
        if is_prefer_dg {
            if let RatingFetchHttpOutcome::Hit((avg, cnt)) = dg_res {
                return Ok(rating_hit_json(avg, cnt, "Discogs"));
            }
            dg_misses.push(dg_res);
            if let Some((is_master, api_url)) = discogs_hint {
                let hint_res = fetch_discogs_rating_from_api_url(client, ua, is_master, &api_url, false).await;
                if let RatingFetchHttpOutcome::Hit((avg, cnt)) = hint_res {
                    return Ok(rating_hit_json(avg, cnt, "Discogs"));
                }
                dg_misses.push(hint_res);
            }
            if let RatingFetchHttpOutcome::Hit((avg, cnt)) = mb_res {
                return Ok(rating_hit_json(avg, cnt, "MusicBrainz"));
            }
            mb_miss = Some(mb_res);
        } else {
            if let RatingFetchHttpOutcome::Hit((avg, cnt)) = mb_res {
                return Ok(rating_hit_json(avg, cnt, "MusicBrainz"));
            }
            mb_miss = Some(mb_res);
            if let RatingFetchHttpOutcome::Hit((avg, cnt)) = dg_res {
                return Ok(rating_hit_json(avg, cnt, "Discogs"));
            }
            dg_misses.push(dg_res);
            if let Some((is_master, api_url)) = discogs_hint {
                let hint_res = fetch_discogs_rating_from_api_url(client, ua, is_master, &api_url, false).await;
                if let RatingFetchHttpOutcome::Hit((avg, cnt)) = hint_res {
                    return Ok(rating_hit_json(avg, cnt, "Discogs"));
                }
                dg_misses.push(hint_res);
            }
        }
    } else if is_prefer_dg {
        let dg_res = try_fetch_discogs_search_rating(client, ua, &pq, is_bg).await;
        if let RatingFetchHttpOutcome::Hit((avg, cnt)) = dg_res {
            return Ok(rating_hit_json(avg, cnt, "Discogs"));
        }
        dg_misses.push(dg_res);

        let (mb_res, discogs_hint) = try_fetch_musicbrainz_rating(client, ua, &pq, is_bg).await;
        if let Some((is_master, api_url)) = discogs_hint {
            let hint_res = fetch_discogs_rating_from_api_url(client, ua, is_master, &api_url, is_bg).await;
            if let RatingFetchHttpOutcome::Hit((avg, cnt)) = hint_res {
                return Ok(rating_hit_json(avg, cnt, "Discogs"));
            }
            dg_misses.push(hint_res);
        }
        if let RatingFetchHttpOutcome::Hit((avg, cnt)) = mb_res {
            return Ok(rating_hit_json(avg, cnt, "MusicBrainz"));
        }
        mb_miss = Some(mb_res);
    } else {
        // 1. Primary: MusicBrainz release-group community rating
        let (mb_res, discogs_hint) = try_fetch_musicbrainz_rating(client, ua, &pq, is_bg).await;
        if let RatingFetchHttpOutcome::Hit((avg, cnt)) = mb_res {
            return Ok(rating_hit_json(avg, cnt, "MusicBrainz"));
        }
        mb_miss = Some(mb_res);

        // 2. Fallback: Discogs community rating (direct link from MusicBrainz or search)
        if let Some((is_master, api_url)) = discogs_hint {
            let hint_res = fetch_discogs_rating_from_api_url(client, ua, is_master, &api_url, is_bg).await;
            if let RatingFetchHttpOutcome::Hit((avg, cnt)) = hint_res {
                return Ok(rating_hit_json(avg, cnt, "Discogs"));
            }
            dg_misses.push(hint_res);
        }

        let dg_res = try_fetch_discogs_search_rating(client, ua, &pq, is_bg).await;
        if let RatingFetchHttpOutcome::Hit((avg, cnt)) = dg_res {
            return Ok(rating_hit_json(avg, cnt, "Discogs"));
        }
        dg_misses.push(dg_res);
    }

    let dg_refs: Vec<&RatingFetchHttpOutcome<(f64, u64)>> = dg_misses.iter().collect();
    let status = rating_miss_status_str(&dg_refs, mb_miss.as_ref(), is_prefer_dg);
    Ok(serde_json::json!({ "found": false, "status": status }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackStubForCredits {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub artist: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompilationTrackCreditsRequest {
    pub album_title: String,
    #[serde(default)]
    pub album_artist: String,
    pub tracks: Vec<TrackStubForCredits>,
    #[serde(default)]
    pub max_tracks: Option<usize>,
    #[serde(default)]
    pub background: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompilationTrackCreditsResponse {
    pub credits: Vec<WikiCreditItem>,
    pub rate_limited: bool,
}

pub(super) fn split_credit_people_clean(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let cleaned = strip_edition_parens(raw)
        .replace(['《', '》', '“', '”', '"', '「', '」'], " ");
    for part in cleaned.split([',', '，', '、', '/', '；', ';', '与', '與']) {
        let mut p = part.trim().trim_start_matches('由').trim().to_string();
        for prefix in [
            "台湾知名音乐人", "台灣知名音樂人", "知名音乐人", "知名音樂人", "著名音乐人", "著名音樂人",
            "音乐人", "音樂人", "歌手", "台湾", "台灣", "香港", "老师", "老師",
        ] {
            if let Some(stripped) = p.strip_prefix(prefix) {
                let rem = stripped.trim();
                if rem.chars().count() >= 2 {
                    p = rem.to_string();
                }
            }
        }
        for suf in ["共同", "联合", "聯合", "联手", "聯手", "完成", "进行", "進行"] {
            if let Some(s) = p.strip_suffix(suf) {
                p = s.trim().to_string();
            }
        }
        if p.chars().count() < 2 || p.chars().count() > 28 {
            continue;
        }
        if ["专辑", "專輯", "歌曲", "单曲", "單曲", "演唱", "发行", "發行", "收录", "收錄", "打造", "代表作", "音乐作品", "的"]
            .iter()
            .any(|bad| p.contains(bad))
        {
            continue;
        }
        if !out.iter().any(|x: &String| x.eq_ignore_ascii_case(&p)) {
            out.push(p);
        }
    }
    out
}

pub(super) fn parse_baidu_single_credits(abs_text: &str) -> Vec<(String, &'static str, &'static str)> {
    let mut out: Vec<(String, &'static str, &'static str)> = Vec::new();
    let markers: [(&str, &'static str, &'static str); 9] = [
        ("作词", "lyricist", "作詞"),
        ("作詞", "lyricist", "作詞"),
        ("填词", "lyricist", "作詞"),
        ("填詞", "lyricist", "作詞"),
        ("作曲", "composer", "作曲"),
        ("谱曲", "composer", "作曲"),
        ("譜曲", "composer", "作曲"),
        ("编曲", "arranger", "編曲"),
        ("編曲", "arranger", "編曲"),
    ];

    let mut hits: Vec<(usize, usize, &'static str, &'static str)> = Vec::new();
    for (kw, role, role_raw) in markers {
        let mut search_from = 0usize;
        while let Some(rel) = abs_text[search_from..].find(kw) {
            let start = search_from + rel;
            let end = start + kw.len();
            hits.push((start, end, role, role_raw));
            search_from = end;
        }
    }
    hits.sort_by_key(|h| h.0);

    for (idx, (kw_start, kw_end, role, role_raw)) in hits.iter().enumerate() {
        let after = abs_text[*kw_end..].trim_start();
        if let Some(after_colon) = after.strip_prefix('：').or_else(|| after.strip_prefix(':')) {
            let next_kw_start = hits.get(idx + 1).map(|h| h.0).unwrap_or(abs_text.len());
            let slice_end = next_kw_start.min(abs_text.len());
            let tail = &after_colon[..after_colon.len().min(slice_end.saturating_sub(abs_text.len() - after_colon.len()))];
            let chunk = tail
                .split(['，', '。', '；', ';', '\n', '、'])
                .next()
                .unwrap_or("")
                .trim();
            for person in split_credit_people_clean(chunk) {
                out.push((person, *role, *role_raw));
            }
            continue;
        }

        // Attribution preceding keyword: e.g. "由姚谦填词，曹俊鸿谱曲" / "由林秋离作词、熊美玲作曲"
        let prev_limit = if idx > 0 { hits[idx - 1].1 } else { 0 };
        let before = &abs_text[prev_limit..*kw_start];
        let segment = before
            .rsplit(['。', '，', '；', ';', '、', '》', '：', ':', '\n'])
            .next()
            .unwrap_or(before);
        let segment = segment.rsplit('由').next().unwrap_or(segment);
        for person in split_credit_people_clean(segment) {
            out.push((person, *role, *role_raw));
        }
    }

    let mut deduped = Vec::new();
    let mut seen = HashSet::new();
    for (p, r, rr) in out {
        let k = format!("{}||{}", p.to_lowercase(), r);
        if seen.insert(k) {
            deduped.push((p, r, rr));
        }
    }
    deduped
}

pub(super) fn parse_netease_lrc_credit_headers(lrc_text: &str) -> Vec<(String, &'static str, &'static str)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for raw_line in lrc_text.lines().take(24) {
        let mut s = raw_line.trim();
        while s.starts_with('[') {
            if let Some(end_bracket) = s.find(']') {
                s = s[end_bracket + 1..].trim();
            } else {
                break;
            }
        }
        if s.is_empty() {
            continue;
        }
        let Some((lhs, rhs)) = s.split_once('：').or_else(|| s.split_once(':')) else {
            continue;
        };
        let key = lhs.trim().to_ascii_lowercase();
        let role_pair = if matches!(key.as_str(), "作词" | "作詞" | "填词" | "填詞" | "词" | "詞" | "lyricist" | "lyrics") {
            Some(("lyricist", "作詞"))
        } else if matches!(key.as_str(), "作曲" | "谱曲" | "譜曲" | "曲" | "composer") {
            Some(("composer", "作曲"))
        } else if matches!(key.as_str(), "编曲" | "編曲" | "arranger" | "arrangement") {
            Some(("arranger", "編曲"))
        } else if matches!(key.as_str(), "制作人" | "製作人" | "制作" | "製作" | "监制" | "監製" | "producer") {
            Some(("producer", "製作人"))
        } else {
            None
        };
        let Some((role, role_raw)) = role_pair else { continue };
        for person in split_credit_people_clean(rhs) {
            let k = format!("{}||{}", person.to_lowercase(), role);
            if seen.insert(k) {
                out.push((person, role, role_raw));
            }
        }
    }
    out
}

#[tauri::command]
pub async fn metadata_fetch_compilation_track_credits(
    req: CompilationTrackCreditsRequest,
) -> Result<CompilationTrackCreditsResponse, String> {
    about(Topic::Credits, fetch_compilation_track_credits(req)).await
}

async fn fetch_compilation_track_credits(
    req: CompilationTrackCreditsRequest,
) -> Result<CompilationTrackCreditsResponse, String> {
    let cap = req.max_tracks.unwrap_or(14).clamp(1, 20);
    let tracks_slice: Vec<&TrackStubForCredits> = req.tracks.iter().take(cap).collect();
    if tracks_slice.is_empty() {
        return Ok(CompilationTrackCreditsResponse {
            credits: Vec::new(),
            rate_limited: false,
        });
    }

    let album_pq = prepare_album_query(&req.album_title, &req.album_artist).await;
    let raw_titles: Vec<String> = tracks_slice.iter().map(|t| t.title.clone()).collect();
    let (clean_tracks, tracks_cn) = clean_track_candidates_and_cn(&raw_titles, album_pq.cjk || raw_titles.iter().any(|t| has_cjk(t))).await;
    let client = shared_http_client();
    let mb_ua = concat!("rooPlayer/", env!("CARGO_PKG_VERSION"), " (https://github.com/tzungli/roop2)");
    let mut raw_credits: Vec<WikiCreditItem> = Vec::new();
    let mut rate_limited = false;
    let mut mb_lookups = 0usize;

    for (idx, tr) in tracks_slice.iter().enumerate() {
        let tr_clean = clean_tracks.get(idx).cloned().unwrap_or_else(|| clean_title_for_lyrics(&tr.title));
        if tr_clean.chars().count() < 2 {
            continue;
        }
        let tr_cn = tracks_cn.get(idx).cloned().unwrap_or_else(|| tr_clean.clone());
        let tr_artist_raw = if tr.artist.trim().is_empty() || is_unknown_artist(&tr.artist) {
            album_pq.primary_artist.as_str()
        } else {
            tr.artist.as_str()
        };
        let tr_art_variants = extract_artist_variants(tr_artist_raw);
        let tr_primary_art = tr_art_variants.first().cloned().unwrap_or_else(|| album_pq.primary_artist.clone());
        let tr_art_joined = if tr_art_variants.is_empty() {
            album_pq.artist_joined.clone()
        } else {
            tr_art_variants.join(" / ")
        };

        let mut track_has_composer = false;
        let mut track_has_lyricist = false;

        // 1. Baidu Baike OpenAPI single lemma (great for classic Mandarin songs)
        if has_cjk(&tr_clean) || album_pq.cjk {
            if let Some(bd) = fetch_baidu_lemma(&client, &tr_cn, 450).await {
                let abs = bd.get("abstract").and_then(|v| v.as_str()).unwrap_or("").trim();
                let desc = bd.get("desc").and_then(|v| v.as_str()).unwrap_or("").trim();
                let combined = format!("{} {}", desc, abs);
                let is_song = ["歌曲", "演唱", "单曲", "专辑", "收录"].iter().any(|k| combined.contains(k));
                let art_ok = tr_art_joined.is_empty()
                    || artist_name_matches(&combined, &tr_art_joined, &album_pq.clean_artist_cn);
                if is_song && art_ok {
                    for (person, role, role_raw) in parse_baidu_single_credits(abs) {
                        if role == "composer" { track_has_composer = true; }
                        if role == "lyricist" { track_has_lyricist = true; }
                        raw_credits.push(WikiCreditItem {
                            track_id: tr.id.clone(),
                            person_name: person,
                            role: role.to_string(),
                            role_raw: role_raw.to_string(),
                            source: "baidu".to_string(),
                        });
                    }
                }
            } else if BAIDU_LIMITER.is_cooling_down() {
                rate_limited = true;
            }
        }

        // 2. NetEase LRC Credit Header fallback (when still missing composer/lyricist/arranger)
        if (!track_has_composer || !track_has_lyricist) && !NETEASE_LIMITER.is_cooling_down() {
            let q = if tr_primary_art.is_empty() {
                tr_cn.clone()
            } else {
                format!("{} {}", tr_cn, tr_primary_art)
            };
            let s_url = format!(
                "https://music.163.com/api/search/get/web?s={}&type=1&offset=0&limit=5",
                urlencoding::encode(&q)
            );
            if let Some(s_json) = fetch_netease_json(&client, &s_url).await {
                let songs = s_json.pointer("/result/songs").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                let mut best_id: Option<i64> = None;
                let mut best_sc = i32::MIN;
                for s in songs {
                    let artists_joined = s
                        .get("artists")
                        .and_then(|v| v.as_array())
                        .map(|arr| arr.iter().filter_map(|a| a.get("name").and_then(|n| n.as_str())).collect::<Vec<_>>().join(" "))
                        .unwrap_or_default();
                    let cand = LyricCandidate {
                        track_name: s.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        artist_name: artists_joined,
                        album_name: s.pointer("/album/name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        duration: 0.0,
                        synced: true,
                    };
                    let sc = score_lyrics_candidate_bilingual(
                        &cand,
                        &[tr_clean.clone(), tr_cn.clone()],
                        &tr_art_variants,
                        &album_pq.title_variants,
                        0.0,
                    );
                    if sc > best_sc {
                        best_sc = sc;
                        best_id = s.get("id").and_then(|v| v.as_i64());
                    }
                }
                if best_sc >= 65 {
                    if let Some(sid) = best_id {
                        let lrc_url = format!("https://music.163.com/api/song/lyric?os=pc&id={}&lv=-1&tv=-1", sid);
                        if let Some(l_json) = fetch_netease_json(&client, &lrc_url).await {
                            if let Some(raw_lrc) = l_json.pointer("/lrc/lyric").and_then(|v| v.as_str()) {
                                for (person, role, role_raw) in parse_netease_lrc_credit_headers(raw_lrc) {
                                    if role == "composer" { track_has_composer = true; }
                                    if role == "lyricist" { track_has_lyricist = true; }
                                    raw_credits.push(WikiCreditItem {
                                        track_id: tr.id.clone(),
                                        person_name: person,
                                        role: role.to_string(),
                                        role_raw: role_raw.to_string(),
                                        source: "netease".to_string(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
            if NETEASE_LIMITER.is_cooling_down() {
                rate_limited = true;
            }
        }

        // 3. MusicBrainz Recording Relation fallback (capped at 5 tracks to respect 1.15s/req budget)
        if !track_has_composer && !track_has_lyricist && mb_lookups < 5 {
            mb_lookups += 1;
            let mb_q = if tr_primary_art.is_empty() {
                format!("recording:\"{}\"", tr_clean.replace('"', ""))
            } else {
                format!(
                    "recording:\"{}\" AND artist:\"{}\"",
                    tr_clean.replace('"', ""),
                    tr_primary_art.replace('"', "")
                )
            };
            let mb_url = format!(
                "https://musicbrainz.org/ws/2/recording/?query={}&inc=artist-rels+work-rels&fmt=json&limit=4",
                urlencoding::encode(&mb_q)
            );
            let request = client.get(&mb_url).timeout(std::time::Duration::from_secs(7)).header("User-Agent", mb_ua);
            let reply = mb_send(request, req.background).await;
            if matches!(reply, MbReply::Busy) {
                rate_limited = true;
                mb_lookups = 5;
            }
            if let MbReply::Response(resp) = reply {
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    for rec in json.get("recordings").and_then(|v| v.as_array()).into_iter().flatten() {
                        let rec_title = rec.get("title").and_then(|v| v.as_str()).unwrap_or("");
                        if count_track_overlap(&[rec_title.to_string()], &[tr_clean.clone()], &[tr_cn.clone()]) == 0 {
                            continue;
                        }
                        for rel in rec.get("relations").and_then(|v| v.as_array()).into_iter().flatten() {
                            let rtype = rel.get("type").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
                            if let Some(art_name) = rel.pointer("/artist/name").and_then(|v| v.as_str()) {
                                let mapped = match rtype.as_str() {
                                    "composer" | "writer" => Some(("composer", "作曲")),
                                    "lyricist" => Some(("lyricist", "作詞")),
                                    "arranger" => Some(("arranger", "編曲")),
                                    "producer" => Some(("producer", "製作人")),
                                    _ => None,
                                };
                                if let Some((role, role_raw)) = mapped {
                                    raw_credits.push(WikiCreditItem {
                                        track_id: tr.id.clone(),
                                        person_name: art_name.to_string(),
                                        role: role.to_string(),
                                        role_raw: role_raw.to_string(),
                                        source: "musicbrainz".to_string(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Batch translate CJK person names extracted from Simplified sources -> Traditional Chinese
    let mut cn_names: Vec<String> = Vec::new();
    for item in &raw_credits {
        if matches!(item.source.as_str(), "baidu" | "netease") && has_cjk(&item.person_name) && !cn_names.contains(&item.person_name) {
            cn_names.push(item.person_name.clone());
        }
    }
    let mut name_map: HashMap<String, String> = HashMap::new();
    if !cn_names.is_empty() {
        let joined = cn_names.join("\n");
        if let Ok(translated) = crate::commands::library::util_translate_to_zh_tw(joined).await {
            let lines: Vec<&str> = translated.lines().collect();
            if lines.len() == cn_names.len() {
                for (orig, tw) in cn_names.iter().zip(lines.iter()) {
                    let clean_tw = tw.trim();
                    if !clean_tw.is_empty() {
                        name_map.insert(orig.clone(), clean_tw.to_string());
                    }
                }
            }
        }
    }

    let mut deduped = Vec::new();
    let mut seen = HashSet::new();
    for mut item in raw_credits {
        if let Some(tw) = name_map.get(&item.person_name) {
            item.person_name = tw.clone();
        }
        let k = format!("{}||{}||{}", item.track_id, item.person_name.to_lowercase(), item.role);
        if seen.insert(k) {
            deduped.push(item);
        }
    }

    Ok(CompilationTrackCreditsResponse {
        credits: deduped,
        rate_limited,
    })
}

