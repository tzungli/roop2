use super::*;

// =========================================================================
// 2. Native Multi-Source Album Review & Metadata Engine
// =========================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumBioRequest {
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub year: Option<String>,
    #[serde(default)]
    pub track_titles: Vec<String>,
    #[serde(default)]
    pub track_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumBioResponse {
    pub original_text: String,
    pub translated_text: String,
    pub is_from_en_wiki: bool,
    pub source_label: String,
    pub release_date: String,
    pub label: String,
    pub copyright: String,
    pub tags: Vec<String>,
    pub primary_type: String,
    pub secondary_types: Vec<String>,
    #[serde(default)]
    pub cover_url: String,
    #[serde(default)]
    pub resolved_title: String,
}

pub(super) fn normalize_album_match(s: &str) -> String {
    let cleaned = strip_trailing_disc_suffix(&strip_edition_parens(s));
    let folded = roo_library::matching::normalize_cjk_numerals_for_match(&cleaned);
    normalize_match_str(&folded)
}

pub(super) fn album_title_matches(cand: &str, t1: &str, t2: &str) -> bool {
    let cn = normalize_album_match(cand);
    if cn.is_empty() {
        return false;
    }
    let a = normalize_album_match(t1);
    let b = normalize_album_match(t2);
    (!a.is_empty() && (cn == a || (cn.chars().count() >= 2 && a.chars().count() >= 2 && (cn.contains(&a) || a.contains(&cn)))))
        || (!b.is_empty() && (cn == b || (cn.chars().count() >= 2 && b.chars().count() >= 2 && (cn.contains(&b) || b.contains(&cn)))))
}

pub(super) fn strip_artist_tokens_from_norm(norm_str: &str, artist_variants: &[String]) -> String {
    let mut s = norm_str.to_string();
    for av in artist_variants {
        let an = normalize_match_str(av);
        if an.chars().count() >= 2 {
            s = s.replace(&an, "");
        }
    }
    s
}

/// Checks non-contiguous CJK character / token overlap for compilation titles that omit a subtitle
/// (e.g. "十年精選" vs "10年串起每一刻 精選I") while stripping artist substrings so matching an
/// artist's own name inside unrelated albums (e.g. "只是張清芳") never produces a false positive.
pub(super) fn album_title_fuzzy_token_matches_ex(cand: &str, local_title: &str, artist_variants: &[String]) -> bool {
    let cn_raw = normalize_album_match(cand);
    let ln_raw = normalize_album_match(local_title);
    let cn = strip_artist_tokens_from_norm(&cn_raw, artist_variants);
    let ln = strip_artist_tokens_from_norm(&ln_raw, artist_variants);
    if cn.chars().count() < 2 || ln.chars().count() < 2 {
        return false;
    }
    if cn == ln || (cn.chars().count() >= 3 && ln.chars().count() >= 3 && (cn.contains(&ln) || ln.contains(&cn))) {
        return true;
    }
    if cn.chars().count() < 3 || ln.chars().count() < 3 {
        return false;
    }
    let l_chars: Vec<char> = ln.chars().collect();
    let shared_chars = l_chars.iter().filter(|ch| cn.contains(**ch)).count();
    let ratio = shared_chars as f64 / l_chars.len() as f64;
    if ratio >= 0.70 && shared_chars >= 3 {
        return true;
    }
    let bigrams = l_chars.windows(2).filter(|w| cn.contains(&w.iter().collect::<String>())).count();
    ratio >= 0.50 && shared_chars >= 3 && bigrams >= 2
}

pub(super) fn album_title_fuzzy_token_matches(cand: &str, local_title: &str) -> bool {
    album_title_fuzzy_token_matches_ex(cand, local_title, &[])
}

pub(super) fn artist_name_matches(cand: &str, a1: &str, a2: &str) -> bool {
    if a1.trim().is_empty() && a2.trim().is_empty() {
        return true;
    }
    let mut target_norms: Vec<String> = Vec::new();
    for src in [a1, a2] {
        for v in extract_artist_variants(src) {
            let n = normalize_match_str(&v);
            if !n.is_empty() && !target_norms.contains(&n) {
                target_norms.push(n);
            }
        }
    }
    if target_norms.is_empty() {
        return true;
    }
    let mut cand_norms: Vec<String> = Vec::new();
    let cn_full = normalize_match_str(cand);
    if !cn_full.is_empty() {
        cand_norms.push(cn_full);
    }
    for v in extract_artist_variants(cand) {
        let n = normalize_match_str(&v);
        if !n.is_empty() && !cand_norms.contains(&n) {
            cand_norms.push(n);
        }
    }
    if cand_norms.is_empty() {
        return false;
    }
    for cn in &cand_norms {
        for tn in &target_norms {
            if cn == tn {
                return true;
            }
            if cn.chars().count() >= 2 && tn.chars().count() >= 2 && (cn.contains(tn) || tn.contains(cn)) {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(super) struct KkboxAlbumHit {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) artist: String,
    pub(super) release_date: String,
    pub(super) cover_url: String,
}

pub(super) async fn search_kkbox_album_tw(
    title_variants: &[String],
    artist_variants: &[String],
) -> Option<KkboxAlbumHit> {
    let mut queries = Vec::new();
    let primary_artist = artist_variants.first().map(|s| s.as_str()).unwrap_or("");
    for t in title_variants.iter().take(2) {
        if !primary_artist.is_empty() {
            push_unique_variant(&mut queries, &format!("{} {}", t, primary_artist));
        }
        push_unique_variant(&mut queries, t);
    }

    for q in queries.into_iter().take(3) {
        if !KKBOX_LIMITER.acquire().await {
            return None;
        }
        let endpoint = format!(
            "/search?q={}&type=album&territory=TW&limit=5",
            urlencoding::encode(&q)
        );
        let json = match crate::commands::kkbox::kkbox_api(endpoint, None).await {
            Ok(j) => j,
            Err(e) => {
                if e.contains("429") {
                    KKBOX_LIMITER.trigger_cooldown(30_000);
                    return None;
                }
                continue;
            }
        };
        let items = json
            .pointer("/albums/data")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        for item in items {
            let alb_id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let alb_name = item.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if alb_id.is_empty() || alb_name.is_empty() {
                continue;
            }
            let title_ok = title_variants.iter().any(|tv| album_title_matches(&alb_name, tv, ""));
            if !title_ok {
                continue;
            }
            let mut art_name = item
                .pointer("/artist/name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if art_name.is_empty() {
                if let Some(arr) = item.get("artists").and_then(|v| v.as_array()) {
                    art_name = arr
                        .iter()
                        .filter_map(|a| a.get("name").and_then(|v| v.as_str()))
                        .collect::<Vec<_>>()
                        .join(", ");
                }
            }
            // Fetch album detail if artist is missing on search item and we need artist verification
            if art_name.is_empty() {
                if !KKBOX_LIMITER.acquire().await {
                    return None;
                }
                match crate::commands::kkbox::kkbox_api(
                    format!("/albums/{}?territory=TW", urlencoding::encode(&alb_id)),
                    None,
                )
                .await
                {
                    Ok(det) => {
                        art_name = det
                            .pointer("/artist/name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                    }
                    Err(e) if e.contains("429") => {
                        KKBOX_LIMITER.trigger_cooldown(30_000);
                        return None;
                    }
                    Err(_) => {}
                }
            }
            let artist_ok = if artist_variants.is_empty() {
                true
            } else {
                !art_name.is_empty()
                    && artist_variants
                        .iter()
                        .any(|av| artist_name_matches(&art_name, av, ""))
            };
            if !artist_ok {
                continue;
            }
            let release_date = item
                .get("release_date")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let cover_url = item
                .get("images")
                .and_then(|v| v.as_array())
                .and_then(|imgs| imgs.last())
                .and_then(|img| img.get("url"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            return Some(KkboxAlbumHit {
                id: alb_id,
                name: alb_name,
                artist: art_name,
                release_date,
                cover_url,
            });
        }
    }
    None
}

pub(super) fn trim_review_length(text: &str, max_chars: usize) -> String {
    let s = collapse_blank_lines(text);
    if s.chars().count() <= max_chars {
        return s;
    }
    let cut: String = s.chars().take(max_chars).collect();
    if let Some(pos) = cut.rfind("\n\n").or_else(|| cut.rfind('。')).or_else(|| cut.rfind(". ")) {
        if pos > cut.len() / 2 {
            return cut[..=pos].trim().to_string();
        }
    }
    format!("{}...", cut.trim())
}

pub(super) fn clean_wikipedia_extract(raw: &str, max_chars: usize) -> String {
    let mut kept = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with("==") && t.ends_with("==") {
            let h = t.trim_matches('=').trim().to_lowercase();
            if ["曲目", "track listing", "tracks", "personnel", "credits", "charts", "external links", "references", "參見", "參考資料", "外部連結", "外部链接", "製作人員", "制作人员"]
                .iter()
                .any(|stop| h.contains(stop))
            {
                break;
            }
            continue;
        }
        if !t.is_empty() {
            kept.push(t);
        }
    }
    trim_review_length(&kept.join("\n\n"), max_chars)
}

pub(super) fn is_genuine_album_wiki(hit_title: &str, extract: &str, title: &str, artist: &str, title_cn: &str) -> bool {
    let lower = extract.to_lowercase();
    if lower.contains("may refer to:") || lower.contains("可以指") {
        return false;
    }
    let album_markers = ["album", "record", "studio", "soundtrack", "ep", "專輯", "专辑", "唱片", "錄音室", "发行", "發行", "アルバム"];
    if !album_markers.iter().any(|m| lower.contains(m)) {
        return false;
    }
    let title_ok = album_title_matches(hit_title, title, title_cn)
        || lower.contains(&title.to_lowercase())
        || lower.contains(&title_cn.to_lowercase());
    let artist_ok = artist.is_empty()
        || !has_cjk(artist)
        || artist_name_matches(extract, artist, "")
        || artist_name_matches(hit_title, artist, "");
    title_ok && artist_ok
}

pub(super) fn merge_tags(tags: &mut Vec<String>, items: &[String]) {
    for it in items {
        let clean = it.trim();
        if clean.is_empty() {
            continue;
        }
        if !tags.iter().any(|x| x.eq_ignore_ascii_case(clean)) {
            tags.push(clean.to_string());
        }
    }
}

pub(super) struct PreparedAlbumQuery {
    pub(super) clean_title: String,
    pub(super) clean_title_cn: String,
    pub(super) primary_artist: String,
    pub(super) clean_artist_cn: String,
    pub(super) artist_variants: Vec<String>,
    pub(super) artist_joined: String,
    pub(super) title_variants: Vec<String>,
    pub(super) cjk: bool,
    pub(super) kana: bool,
}

pub(super) async fn prepare_album_query(raw_title: &str, raw_artist: &str) -> PreparedAlbumQuery {
    let clean_title = clean_album_title_for_metadata(raw_title.trim());
    let mut artist_variants = extract_artist_variants(raw_artist);
    let clean_artist = artist_variants.first().cloned().unwrap_or_default();
    let mut title_variants = extract_bilingual_title_variants(&clean_title);

    let cjk = has_cjk(&format!("{} {}", clean_title, clean_artist));
    let kana = has_kana(&format!("{} {}", clean_title, clean_artist));
    let (clean_title_cn, clean_artist_cn) = if cjk && !clean_title.is_empty() {
        tokio::join!(
            to_simplified_for_search(&clean_title),
            async {
                if clean_artist.is_empty() {
                    String::new()
                } else {
                    to_simplified_for_search(&clean_artist).await
                }
            }
        )
    } else {
        (clean_title.clone(), clean_artist.clone())
    };
    if !clean_title_cn.is_empty() {
        push_unique_variant(&mut title_variants, &clean_title_cn);
    }
    if !clean_artist_cn.is_empty() {
        push_unique_variant(&mut artist_variants, &clean_artist_cn);
    }
    if let Some(stripped) = strip_leading_artist_prefix(&clean_title, &artist_variants) {
        push_unique_variant(&mut title_variants, &stripped);
    }
    if let Some(stripped_cn) = strip_leading_artist_prefix(&clean_title_cn, &artist_variants) {
        push_unique_variant(&mut title_variants, &stripped_cn);
    }

    let primary_artist = artist_variants
        .iter()
        .find(|a| !a.contains('(') && !a.contains('（') && !a.contains('/'))
        .cloned()
        .unwrap_or_else(|| clean_artist.clone());
    let artist_joined = artist_variants.join(" / ");

    PreparedAlbumQuery {
        clean_title,
        clean_title_cn,
        primary_artist,
        clean_artist_cn,
        artist_variants,
        artist_joined,
        title_variants,
        cjk,
        kana,
    }
}

pub(super) async fn clean_track_candidates_and_cn(raw_tracks: &[String], cjk: bool) -> (Vec<String>, Vec<String>) {
    let mut clean = Vec::new();
    let mut seen = HashSet::new();
    for raw in raw_tracks.iter().take(12) {
        let c = clean_title_for_lyrics(raw);
        let t = c.trim();
        if t.chars().count() < 2 {
            continue;
        }
        let key = t.to_lowercase();
        if seen.insert(key) {
            clean.push(t.to_string());
        }
        if clean.len() >= 10 {
            break;
        }
    }
    if clean.is_empty() || !cjk {
        let cn = clean.clone();
        return (clean, cn);
    }
    let joined = clean.join("\n");
    let translated = to_simplified_for_search(&joined).await;
    let lines: Vec<String> = translated.lines().map(|l| l.trim().to_string()).collect();
    if lines.len() == clean.len() {
        (clean, lines)
    } else {
        let cn = clean.clone();
        (clean, cn)
    }
}

pub(super) fn count_track_overlap(remote_titles: &[String], local_clean: &[String], local_cn: &[String]) -> usize {
    if remote_titles.is_empty() || local_clean.is_empty() {
        return 0;
    }
    let remote_norms: Vec<String> = remote_titles
        .iter()
        .map(|t| normalize_match_str(&clean_title_for_lyrics(t)))
        .filter(|n| n.chars().count() >= 2)
        .collect();
    let mut matched = 0usize;
    for (idx, loc) in local_clean.iter().enumerate() {
        let l1 = normalize_match_str(loc);
        let l2 = local_cn.get(idx).map(|s| normalize_match_str(s)).unwrap_or_default();
        let hit = remote_norms.iter().any(|rn| {
            (!l1.is_empty() && (rn == &l1 || (l1.chars().count() >= 3 && (rn.contains(&l1) || l1.contains(rn)))))
                || (!l2.is_empty() && (rn == &l2 || (l2.chars().count() >= 3 && (rn.contains(&l2) || l2.contains(rn)))))
        });
        if hit {
            matched += 1;
        }
    }
    matched
}

pub(super) fn upgrade_itunes_artwork_url(raw: &str) -> String {
    let u = raw.trim();
    if !(u.starts_with("http://") || u.starts_with("https://")) {
        return String::new();
    }
    u.replace("100x100bb", "600x600bb").replace("60x60bb", "600x600bb")
}

pub(super) fn extract_copyright_label(cp: &str) -> String {
    let trimmed = cp
        .trim()
        .trim_start_matches(|c: char| !c.is_alphabetic() && !has_cjk(&c.to_string()))
        .trim();
    if trimmed.chars().count() > 2 {
        trimmed.to_string()
    } else {
        String::new()
    }
}

pub(super) fn epoch_ms_to_ymd_taipei(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let z = ms.div_euclid(1000).saturating_add(8 * 3600).div_euclid(86400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    if (1900..=2100).contains(&year) {
        format!("{:04}-{:02}-{:02}", year, m, d)
    } else {
        String::new()
    }
}

pub(super) fn parse_chinese_date_str(raw: &str) -> String {
    let mut digits = String::new();
    let mut parts: Vec<u32> = Vec::new();
    for ch in raw.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if !digits.is_empty() {
            if let Ok(n) = digits.parse::<u32>() {
                parts.push(n);
            }
            digits.clear();
        }
    }
    if !digits.is_empty() {
        if let Ok(n) = digits.parse::<u32>() {
            parts.push(n);
        }
    }
    let Some(&year) = parts.iter().find(|&&n| (1920..=2100).contains(&n)) else {
        return String::new();
    };
    let y_idx = parts.iter().position(|&n| n == year).unwrap_or(0);
    let month = parts.get(y_idx + 1).copied().filter(|&m| (1..=12).contains(&m));
    let day = parts.get(y_idx + 2).copied().filter(|&d| (1..=31).contains(&d));
    match (month, day) {
        (Some(m), Some(d)) => format!("{:04}-{:02}-{:02}", year, m, d),
        (Some(m), None) => format!("{:04}-{:02}", year, m),
        _ => format!("{:04}", year),
    }
}

pub(super) async fn reverse_lookup_kkbox_by_tracks(
    track_cands: &[String],
    track_cn: &[String],
    artist_variants: &[String],
    local_title: &str,
) -> Option<KkboxAlbumHit> {
    if track_cands.is_empty() {
        return None;
    }
    let primary_artist = artist_variants.first().map(|s| s.as_str()).unwrap_or("");
    let artist_joined = artist_variants.join(" / ");
    let mut seen_albums: HashSet<String> = HashSet::new();
    let mut candidates: Vec<KkboxAlbumHit> = Vec::new();

    for tr in track_cands.iter().take(2) {
        if !KKBOX_LIMITER.acquire().await {
            break;
        }
        let q = if primary_artist.is_empty() {
            tr.clone()
        } else {
            format!("{} {}", tr, primary_artist)
        };
        let ep = format!("/search?q={}&type=track&territory=TW&limit=6", urlencoding::encode(&q));
        let json = match crate::commands::kkbox::kkbox_api(ep, None).await {
            Ok(j) => j,
            Err(e) => {
                if e.contains("429") {
                    KKBOX_LIMITER.trigger_cooldown(30_000);
                    return None;
                }
                continue;
            }
        };
        for t_item in json.pointer("/tracks/data").and_then(|v| v.as_array()).into_iter().flatten() {
            let Some(alb) = t_item.get("album") else { continue };
            let alb_id = alb.get("id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let alb_name = alb.get("name").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if alb_id.is_empty() || alb_name.is_empty() || !seen_albums.insert(alb_id.clone()) {
                continue;
            }
            let art_name = alb
                .pointer("/artist/name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if !artist_variants.is_empty()
                && !art_name.is_empty()
                && !artist_name_matches(&art_name, &artist_joined, "")
            {
                continue;
            }
            let release_date = alb.get("release_date").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let cover_url = alb
                .get("images")
                .and_then(|v| v.as_array())
                .and_then(|imgs| imgs.last())
                .and_then(|img| img.get("url"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            candidates.push(KkboxAlbumHit {
                id: alb_id,
                name: alb_name,
                artist: art_name,
                release_date,
                cover_url,
            });
        }
    }

    candidates.sort_by_key(|c| std::cmp::Reverse(album_title_fuzzy_token_matches(&c.name, local_title)));
    let min_needed = if track_cands.len() <= 2 { 1 } else { 2 };

    for cand in candidates.into_iter().take(3) {
        if !KKBOX_LIMITER.acquire().await {
            break;
        }
        let ep = format!("/albums/{}/tracks?territory=TW&limit=50", urlencoding::encode(&cand.id));
        let Ok(tjson) = crate::commands::kkbox::kkbox_api(ep, None).await else {
            continue;
        };
        let remote_titles: Vec<String> = tjson
            .get("data")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|t| t.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()))
            .collect();
        let overlap = count_track_overlap(&remote_titles, track_cands, track_cn);
        if overlap >= min_needed || (overlap >= 1 && album_title_fuzzy_token_matches(&cand.name, local_title)) {
            return Some(cand);
        }
    }
    None
}

pub(super) async fn reverse_lookup_itunes_by_tracks(
    client: &reqwest::Client,
    track_cands: &[String],
    track_cn: &[String],
    primary_artist: &str,
    artist_joined: &str,
    clean_artist_cn: &str,
    local_title: &str,
) -> Option<serde_json::Value> {
    let tr0 = track_cands.first()?;
    let q = if primary_artist.is_empty() {
        tr0.clone()
    } else {
        format!("{} {}", tr0, primary_artist)
    };
    let mut collection_ids: Vec<(i64, bool)> = Vec::new();
    let mut seen_cids: HashSet<i64> = HashSet::new();

    for country in ["&country=tw", ""] {
        if !ITUNES_LIMITER.acquire().await {
            return None;
        }
        let url = format!(
            "https://itunes.apple.com/search?term={}&entity=song{}&limit=6",
            urlencoding::encode(&q),
            country
        );
        let Ok(resp) = client.get(&url).timeout(std::time::Duration::from_secs(6)).send().await else {
            continue;
        };
        if resp.status() == reqwest::StatusCode::FORBIDDEN || resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            ITUNES_LIMITER.trigger_cooldown(60_000);
            return None;
        }
        let Ok(json) = resp.json::<serde_json::Value>().await else {
            continue;
        };
        for r in json.get("results").and_then(|v| v.as_array()).into_iter().flatten() {
            let cid = r.get("collectionId").and_then(|v| v.as_i64()).unwrap_or(0);
            let cname = r.get("collectionName").and_then(|v| v.as_str()).unwrap_or("");
            let aname = r.get("artistName").and_then(|v| v.as_str()).unwrap_or("");
            let tname = r.get("trackName").and_then(|v| v.as_str()).unwrap_or("");
            if cid == 0 || cname.is_empty() || !seen_cids.insert(cid) {
                continue;
            }
            let art_ok = artist_joined.is_empty() || artist_name_matches(aname, artist_joined, clean_artist_cn);
            let track_ok = count_track_overlap(&[tname.to_string()], track_cands, track_cn) > 0;
            if art_ok && track_ok {
                collection_ids.push((cid, album_title_fuzzy_token_matches(cname, local_title)));
            }
        }
        if !collection_ids.is_empty() {
            break;
        }
    }

    collection_ids.sort_by_key(|x| std::cmp::Reverse(x.1));
    let min_needed = if track_cands.len() <= 2 { 1 } else { 2 };

    for (cid, fuzzy_title_ok) in collection_ids.into_iter().take(2) {
        if !ITUNES_LIMITER.acquire().await {
            return None;
        }
        let lookup_url = format!("https://itunes.apple.com/lookup?id={}&entity=song", cid);
        let Ok(resp) = client.get(&lookup_url).timeout(std::time::Duration::from_secs(6)).send().await else {
            continue;
        };
        if resp.status() == reqwest::StatusCode::FORBIDDEN || resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            ITUNES_LIMITER.trigger_cooldown(60_000);
            return None;
        }
        let Ok(json) = resp.json::<serde_json::Value>().await else {
            continue;
        };
        let results = json.get("results").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let Some(coll) = results.first().cloned() else {
            continue;
        };
        let remote_titles: Vec<String> = results
            .iter()
            .skip(1)
            .filter_map(|r| r.get("trackName").and_then(|v| v.as_str()).map(|s| s.to_string()))
            .collect();
        let overlap = count_track_overlap(&remote_titles, track_cands, track_cn);
        if overlap >= min_needed || (overlap >= 1 && fuzzy_title_ok) {
            return Some(coll);
        }
    }
    None
}

pub(super) struct MbAlbumReverseHit {
    mbid: String,
    title: String,
    rg_id: String,
    rg_title: String,
    release_date: String,
    label: String,
    primary_type: String,
    secondary_types: Vec<String>,
    cover_url: String,
}

pub(super) async fn reverse_lookup_mb_by_tracks(
    client: &reqwest::Client,
    mb_ua: &str,
    track_cands: &[String],
    track_cn: &[String],
    primary_artist: &str,
    artist_joined: &str,
    clean_artist_cn: &str,
    local_title: &str,
) -> Option<MbAlbumReverseHit> {
    if track_cands.is_empty() {
        return None;
    }
    let mut scores: HashMap<String, (i32, String)> = HashMap::new();
    let probe_count = if primary_artist.is_empty() { 1 } else { 2 };

    for idx in 0..probe_count.min(track_cands.len()) {
        if !MB_LIMITER.acquire().await {
            return None;
        }
        let tr = track_cn.get(idx).filter(|s| !s.is_empty()).unwrap_or(&track_cands[idx]);
        let q = if !primary_artist.is_empty() {
            format!(
                "recording:\"{}\" AND artist:\"{}\"",
                track_cands[idx].replace('"', ""),
                primary_artist.replace('"', "")
            )
        } else if tr != &track_cands[idx] && !clean_artist_cn.is_empty() {
            format!(
                "recording:\"{}\" AND artist:\"{}\"",
                tr.replace('"', ""),
                clean_artist_cn.replace('"', "")
            )
        } else {
            format!("recording:\"{}\"", track_cands[idx].replace('"', ""))
        };
        let url = format!(
            "https://musicbrainz.org/ws/2/recording/?query={}&fmt=json&limit=8",
            urlencoding::encode(&q)
        );
        let Ok(resp) = client
            .get(&url)
            .timeout(std::time::Duration::from_secs(8))
            .header("User-Agent", mb_ua)
            .send()
            .await
        else {
            continue;
        };
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
            || resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
        {
            MB_LIMITER.trigger_cooldown(45_000);
            return None;
        }
        let Ok(json) = resp.json::<serde_json::Value>().await else {
            continue;
        };
        for rec in json.get("recordings").and_then(|v| v.as_array()).into_iter().flatten() {
            let rec_title = rec.get("title").and_then(|v| v.as_str()).unwrap_or("");
            if count_track_overlap(&[rec_title.to_string()], track_cands, track_cn) == 0 {
                continue;
            }
            let rec_art: String = rec
                .get("artist-credit")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|ac| ac.get("name").or_else(|| ac.pointer("/artist/name")).and_then(|v| v.as_str()))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            if !artist_joined.is_empty() && !rec_art.is_empty() && !artist_name_matches(&rec_art, artist_joined, clean_artist_cn) {
                continue;
            }
            for rel in rec.get("releases").and_then(|v| v.as_array()).into_iter().flatten() {
                let rel_id = rel.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
                let rel_title = rel.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
                let status = rel.get("status").and_then(|v| v.as_str()).unwrap_or("");
                if rel_id.is_empty() || rel_title.is_empty() || status.eq_ignore_ascii_case("Bootleg") || status.eq_ignore_ascii_case("Pseudo-Release") {
                    continue;
                }
                let mut pts = 30;
                if album_title_fuzzy_token_matches(rel_title, local_title) {
                    pts += 35;
                }
                if status.eq_ignore_ascii_case("Official") {
                    pts += 10;
                }
                let entry = scores.entry(rel_id.to_string()).or_insert((0, rel_title.to_string()));
                entry.0 += pts;
            }
        }
    }

    let mut ranked: Vec<(String, i32)> = scores.into_iter().map(|(id, (sc, _))| (id, sc)).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1));

    let min_needed = if track_cands.len() <= 2 { 1 } else { 2 };
    for (mbid, _) in ranked.into_iter().take(3) {
        if !MB_LIMITER.acquire().await {
            return None;
        }
        let det_url = format!(
            "https://musicbrainz.org/ws/2/release/{}?inc=recordings+labels+release-groups+url-rels&fmt=json",
            urlencoding::encode(&mbid)
        );
        let Ok(resp) = client
            .get(&det_url)
            .timeout(std::time::Duration::from_secs(8))
            .header("User-Agent", mb_ua)
            .send()
            .await
        else {
            continue;
        };
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
            || resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
        {
            MB_LIMITER.trigger_cooldown(45_000);
            return None;
        }
        let Ok(det) = resp.json::<serde_json::Value>().await else {
            continue;
        };
        let mut remote_tracks = Vec::new();
        for media in det.get("media").and_then(|v| v.as_array()).into_iter().flatten() {
            for tr in media.get("tracks").and_then(|v| v.as_array()).into_iter().flatten() {
                if let Some(t) = tr.get("title").and_then(|v| v.as_str()) {
                    remote_tracks.push(t.to_string());
                }
            }
        }
        let overlap = count_track_overlap(&remote_tracks, track_cands, track_cn);
        let rel_title = det.get("title").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        if overlap < min_needed && !(overlap >= 1 && album_title_fuzzy_token_matches(&rel_title, local_title)) {
            continue;
        }
        let labels: Vec<String> = det
            .get("label-info")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|l| l.pointer("/label/name").and_then(|n| n.as_str()).map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("[no label]"))
            .take(2)
            .collect();
        let release_date = det.get("date").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        let rg = det.get("release-group");
        let rg_id = rg.and_then(|g| g.get("id")).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let rg_title = rg.and_then(|g| g.get("title")).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let primary_type = rg.and_then(|g| g.get("primary-type")).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let secondary_types = rg
            .and_then(|g| g.get("secondary-types"))
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(|s| s.to_string()))
            .collect();
        let has_caa_front = det.pointer("/cover-art-archive/front").and_then(|v| v.as_bool()).unwrap_or(false);
        let cover_url = if has_caa_front {
            format!("https://coverartarchive.org/release/{}/front-500", mbid)
        } else {
            String::new()
        };
        return Some(MbAlbumReverseHit {
            mbid,
            title: rel_title,
            rg_id,
            rg_title,
            release_date,
            label: labels.join(", "),
            primary_type,
            secondary_types,
            cover_url,
        });
    }
    None
}

pub(super) struct WikiArtistAlbumHit {
    title: String,
    release_date: String,
    label: String,
    bio_snippet: String,
}

pub(super) async fn fetch_wiki_artist_discography_match(
    client: &reqwest::Client,
    primary_artist: &str,
    title_variants: &[String],
    track_cands: &[String],
    track_cn: &[String],
) -> Option<WikiArtistAlbumHit> {
    if primary_artist.is_empty() || !WIKI_LIMITER.acquire().await {
        return None;
    }
    let ua = concat!("rooPlayer/", env!("CARGO_PKG_VERSION"), " (https://github.com/tzungli/roop2)");
    let rev_url = format!(
        "https://zh.wikipedia.org/w/api.php?action=query&prop=revisions&rvprop=content&rvslots=main&redirects=1&titles={}&format=json&origin=*",
        urlencoding::encode(primary_artist)
    );
    let resp = client.get(&rev_url).timeout(std::time::Duration::from_secs(7)).header("User-Agent", ua).send().await.ok()?;
    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS || resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE {
        WIKI_LIMITER.trigger_cooldown(60_000);
        return None;
    }
    let json: serde_json::Value = resp.json().await.ok()?;
    let pages = json.pointer("/query/pages")?.as_object()?;
    let wikitext = pages
        .values()
        .next()?
        .get("revisions")?
        .as_array()?
        .first()?
        .pointer("/slots/main/*")?
        .as_str()?;

    let mut best_score = 0usize;
    let mut best_row: Option<(String, String, String, Vec<String>)> = None;

    for row in wikitext.split("\n|-") {
        if !row.contains('#') && !row.contains("唱片") && !row.contains('《') {
            continue;
        }
        let mut row_tracks = Vec::new();
        let mut cells = Vec::new();
        for raw_line in row.lines() {
            let t = raw_line.trim();
            if let Some(after_hash) = t.strip_prefix('#') {
                let tr = clean_wiki_value(after_hash).trim().to_string();
                if !tr.is_empty() {
                    row_tracks.push(tr);
                }
            } else if let Some(after_bar) = t.strip_prefix('|') {
                if after_bar.starts_with('}') || after_bar.starts_with('+') || after_bar.starts_with('-') {
                    continue;
                }
                for seg in after_bar.split("||") {
                    let body = seg.split_once('|').map(|(_, rhs)| rhs).unwrap_or(seg);
                    let val = clean_wiki_value(body);
                    if !val.is_empty() {
                        cells.push(val);
                    }
                }
            }
        }
        let overlap = count_track_overlap(&row_tracks, track_cands, track_cn);
        let row_title = cells
            .iter()
            .find(|c| c.contains('《') || c.contains('》'))
            .map(|c| c.trim_matches(|ch| matches!(ch, '《' | '》' | ' ')).to_string())
            .or_else(|| cells.get(1).cloned())
            .unwrap_or_default();
        let title_hit = !row_title.is_empty()
            && title_variants.iter().any(|tv| album_title_fuzzy_token_matches(&row_title, tv));
        let score = overlap * 10 + if title_hit { 6 } else { 0 };
        let min_overlap = if track_cands.len() <= 2 { 1 } else { 2 };
        if (overlap >= min_overlap || (title_hit && overlap >= 1)) && score > best_score {
            let date_str = cells
                .iter()
                .find_map(|c| {
                    let parsed = parse_chinese_date_str(c);
                    if parsed.is_empty() { None } else { Some(parsed) }
                })
                .unwrap_or_default();
            let label_str = cells
                .iter()
                .find(|c| {
                    *c != &row_title
                        && parse_chinese_date_str(c).is_empty()
                        && (c.contains("唱片") || c.contains("音樂") || c.contains("娛樂") || c.chars().count() <= 18)
                })
                .cloned()
                .unwrap_or_default();
            best_score = score;
            best_row = Some((row_title, date_str, label_str, row_tracks));
        }
    }

    let (title, release_date, label, row_tracks) = best_row?;
    let mut prose_bits = Vec::new();
    let tr0 = track_cands.first().map(|s| s.as_str()).unwrap_or("");
    for line in wikitext.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('|') || t.starts_with('{') || t.starts_with('=') || t.starts_with('#') || t.starts_with('*') {
            continue;
        }
        let plain = clean_wiki_value(t);
        if plain.chars().count() < 25 {
            continue;
        }
        let mentions_album = !title.is_empty() && plain.contains(&title);
        let mentions_lead = tr0.chars().count() >= 3 && plain.contains(tr0);
        if mentions_album || mentions_lead {
            prose_bits.push(plain);
            if prose_bits.len() >= 2 {
                break;
            }
        }
    }
    if prose_bits.is_empty() && !row_tracks.is_empty() {
        prose_bits.push(format!(
            "根據中文維基百科{}作品條目紀錄，《{}》全輯共收錄 {} 首作品，代表曲目包含〈{}〉等。",
            primary_artist,
            title,
            row_tracks.len(),
            row_tracks.iter().take(4).cloned().collect::<Vec<_>>().join("〉、〈")
        ));
    }

    Some(WikiArtistAlbumHit {
        title,
        release_date,
        label,
        bio_snippet: prose_bits.join("\n\n"),
    })
}

pub(super) struct NetEaseAlbumHit {
    name: String,
    company: String,
    release_date: String,
    cover_url: String,
}

pub(super) async fn search_netease_album_fallback(
    client: &reqwest::Client,
    queries: &[String],
    title_variants: &[String],
    track_cands: &[String],
    track_cn: &[String],
    artist_variants: &[String],
    artist_joined: &str,
    clean_artist_cn: &str,
    expected_year: &str,
) -> Option<NetEaseAlbumHit> {
    let mut best_score = 0i32;
    let mut best_hit: Option<NetEaseAlbumHit> = None;

    for q in queries.iter().take(2) {
        if q.trim().is_empty() {
            continue;
        }
        let url = format!(
            "https://music.163.com/api/search/get/web?s={}&type=10&offset=0&limit=6",
            urlencoding::encode(q)
        );
        let Some(json) = fetch_netease_json(client, &url).await else {
            continue;
        };
        let albums = json.pointer("/result/albums").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        for a in albums {
            let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
            if name.is_empty() {
                continue;
            }
            let art = a
                .pointer("/artist/name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if !artist_joined.is_empty() && !artist_name_matches(art, artist_joined, clean_artist_cn) {
                continue;
            }
            let mut sc = 0i32;
            let fuzzy_ok = title_variants
                .iter()
                .any(|tv| album_title_fuzzy_token_matches_ex(name, tv, artist_variants));
            let track_in_title = track_cands
                .iter()
                .chain(track_cn.iter())
                .filter(|tr| tr.chars().count() >= 3)
                .any(|tr| album_title_matches(name, tr, ""));
            if !fuzzy_ok && !track_in_title {
                continue;
            }
            if fuzzy_ok {
                sc += 45;
            }
            if track_in_title {
                sc += 45;
            }

            let raw_pic = a.get("picUrl").and_then(|v| v.as_str()).unwrap_or("").trim();
            let cover_url = if raw_pic.starts_with("http://") || raw_pic.starts_with("https://") {
                raw_pic.replacen("http://", "https://", 1)
            } else {
                String::new()
            };
            if !cover_url.is_empty() {
                sc += 10;
            }
            let company = a.get("company").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let pub_ms = a.get("publishTime").and_then(|v| v.as_i64()).unwrap_or(0);
            let release_date = epoch_ms_to_ymd_taipei(pub_ms);
            if expected_year.len() >= 4 && release_date.len() >= 4 {
                if &expected_year[..4] == &release_date[..4] {
                    sc += 30;
                } else {
                    sc -= 25;
                }
            }
            if sc >= 45 && sc > best_score {
                best_score = sc;
                best_hit = Some(NetEaseAlbumHit {
                    name: name.to_string(),
                    company,
                    release_date,
                    cover_url,
                });
            }
        }
    }
    best_hit
}

pub(super) async fn fetch_baidu_track_backstory(
    client: &reqwest::Client,
    track_cands: &[String],
    track_cn: &[String],
    artist_joined: &str,
    clean_artist_cn: &str,
) -> Vec<String> {
    let mut notes = Vec::new();
    for idx in 0..track_cands.len().min(3) {
        let key = track_cn.get(idx).filter(|s| !s.is_empty()).unwrap_or(&track_cands[idx]);
        let Some(bd) = fetch_baidu_lemma(client, key, 450).await else {
            continue;
        };
        let abs = bd.get("abstract").and_then(|v| v.as_str()).unwrap_or("").trim();
        if abs.is_empty() {
            continue;
        }
        let desc = bd.get("desc").and_then(|v| v.as_str()).unwrap_or("").trim();
        let combined = format!("{} {}", desc, abs);
        let is_song = ["歌曲", "演唱", "单曲", "专辑", "专辑《", "收录"].iter().any(|k| combined.contains(k));
        let art_ok = artist_name_matches(&combined, artist_joined, clean_artist_cn);
        if is_song && art_ok {
            let cleaned = strip_html_tags(abs);
            if cleaned.chars().count() >= 20 {
                notes.push(cleaned);
            }
        }
    }
    notes
}

pub(super) struct AlbumMetaCacheEntry {
    ts_ms: u64,
    resp: Option<AlbumBioResponse>,
}

pub(super) static ALBUM_META_CACHE: LazyLock<Mutex<HashMap<String, AlbumMetaCacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
pub(super) static ALBUM_META_INFLIGHT: LazyLock<Mutex<HashMap<String, watch::Receiver<Option<Option<AlbumBioResponse>>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) async fn lookup_cached_album_meta_by_prefix(clean_title: &str, primary_artist: &str) -> Option<AlbumBioResponse> {
    let prefix_key = format!("{}::{}::", clean_title.to_lowercase(), primary_artist.to_lowercase());
    let now = limiter_now_ms();
    let cache = ALBUM_META_CACHE.lock().await;
    cache
        .iter()
        .find(|(k, entry)| k.starts_with(&prefix_key) && entry.resp.is_some() && now.saturating_sub(entry.ts_ms) < 900_000)
        .and_then(|(_, entry)| entry.resp.clone())
}

pub(super) async fn resolve_album_meta_and_bio(req: AlbumBioRequest) -> Option<AlbumBioResponse> {
    let pq = prepare_album_query(&req.title, &req.artist).await;
    if pq.clean_title.is_empty() {
        return None;
    }
    let (track_cands, track_cn) = clean_track_candidates_and_cn(&req.track_titles, pq.cjk).await;
    let first_tr_key = track_cands.first().cloned().unwrap_or_default().to_lowercase();
    let cache_key = format!(
        "{}::{}::{}",
        pq.clean_title.to_lowercase(),
        pq.primary_artist.to_lowercase(),
        first_tr_key
    );

    // Check in-memory TTL cache first
    {
        let cache = ALBUM_META_CACHE.lock().await;
        if let Some(hit) = cache.get(&cache_key) {
            let ttl = if hit.resp.is_some() { 900_000 } else { 120_000 };
            if limiter_now_ms().saturating_sub(hit.ts_ms) < ttl {
                return hit.resp.clone();
            }
        }
    }

    // Deduplicate concurrent requests for the same album (e.g. fetchAlbumBio + fetchAlbumCredits on open)
    let mut tx_opt = None;
    let wait_rx = {
        let mut inflight = ALBUM_META_INFLIGHT.lock().await;
        if let Some(rx) = inflight.get(&cache_key) {
            Some(rx.clone())
        } else {
            let (tx, rx) = watch::channel(None);
            inflight.insert(cache_key.clone(), rx);
            tx_opt = Some(tx);
            None
        }
    };
    if let Some(mut rx) = wait_rx {
        while rx.borrow().is_none() {
            if rx.changed().await.is_err() {
                break;
            }
        }
        return rx.borrow().clone().flatten();
    }

    let result = resolve_album_meta_and_bio_uncached(req, pq, track_cands, track_cn).await;
    {
        let mut cache = ALBUM_META_CACHE.lock().await;
        if cache.len() >= 240 {
            cache.clear();
        }
        cache.insert(
            cache_key.clone(),
            AlbumMetaCacheEntry {
                ts_ms: limiter_now_ms(),
                resp: result.clone(),
            },
        );
    }
    {
        let mut inflight = ALBUM_META_INFLIGHT.lock().await;
        inflight.remove(&cache_key);
    }
    if let Some(tx) = tx_opt {
        let _ = tx.send(Some(result.clone()));
    }
    result
}

#[tauri::command]
pub async fn metadata_fetch_album_bio(req: AlbumBioRequest) -> Result<Option<AlbumBioResponse>, String> {
    Ok(resolve_album_meta_and_bio(req).await)
}

pub(super) async fn resolve_album_meta_and_bio_uncached(
    req: AlbumBioRequest,
    mut pq: PreparedAlbumQuery,
    track_cands: Vec<String>,
    track_cn: Vec<String>,
) -> Option<AlbumBioResponse> {
    let client = shared_http_client();
    let mb_ua = concat!("rooPlayer/", env!("CARGO_PKG_VERSION"), " (https://github.com/tzungli/roop2)");
    let mut release_date = String::new();
    let mut label = String::new();
    let mut copyright = String::new();
    let mut cover_url = String::new();
    let mut resolved_title = String::new();
    let mut tags: Vec<String> = Vec::new();
    let mut primary_type = String::new();
    let mut secondary_types: Vec<String> = Vec::new();
    let mut raw_bio_text = String::new();
    let mut is_from_en_wiki = false;
    let mut source_label = String::new();
    let mut source_lang_is_cn = false;
    let mut kkbox_matched = false;
    let mut itunes_matched = false;
    let mut label_needs_zh_tw = false;
    let mut mb_rg_id_hint = String::new();
    let mut mb_rg_title_hint = String::new();

    // 1. KKBOX TW Lookup (title first, then tracklist reverse lookup if CJK)
    if pq.cjk || has_cjk(&pq.clean_title) {
        let kb_hit = match search_kkbox_album_tw(&pq.title_variants, &pq.artist_variants).await {
            Some(kb) => Some(kb),
            None => reverse_lookup_kkbox_by_tracks(&track_cands, &track_cn, &pq.artist_variants, &pq.clean_title).await,
        };
        if let Some(kb) = kb_hit {
            kkbox_matched = true;
            if release_date.is_empty() && !kb.release_date.is_empty() {
                release_date = kb.release_date;
            }
            if cover_url.is_empty() && !kb.cover_url.is_empty() {
                cover_url = kb.cover_url;
            }
            let kb_clean_title = clean_album_title_for_metadata(&kb.name);
            if !kb_clean_title.is_empty() {
                if resolved_title.is_empty() {
                    resolved_title = kb_clean_title.clone();
                }
                push_unique_variant(&mut pq.title_variants, &kb_clean_title);
            }
            for av in extract_artist_variants(&kb.artist) {
                push_unique_variant(&mut pq.artist_variants, &av);
            }
        }
    }

    // 2. iTunes Search Metadata (TW -> Global, plus song-to-album reverse lookup fallback)
    let mut it_queries = Vec::new();
    for tv in pq.title_variants.iter().take(2) {
        if !pq.primary_artist.is_empty() {
            push_unique_variant(&mut it_queries, &format!("{} {}", tv, pq.primary_artist));
        } else {
            push_unique_variant(&mut it_queries, tv);
        }
    }
    let mut it_hit_val: Option<serde_json::Value> = None;
    'it_outer: for q in it_queries.into_iter().take(2) {
        for country_param in ["&country=tw", ""] {
            if !ITUNES_LIMITER.acquire().await {
                break 'it_outer;
            }
            if let Ok(resp) = client
                .get(&format!(
                    "https://itunes.apple.com/search?term={}&entity=album{}&limit=6",
                    urlencoding::encode(&q),
                    country_param
                ))
                .timeout(std::time::Duration::from_secs(6))
                .send()
                .await
            {
                if resp.status() == reqwest::StatusCode::FORBIDDEN
                    || resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
                {
                    ITUNES_LIMITER.trigger_cooldown(60_000);
                    break 'it_outer;
                }
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    let results = json.get("results").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                    let found = results
                        .iter()
                        .find(|r| {
                            let cname = r.get("collectionName").and_then(|v| v.as_str()).unwrap_or("");
                            let aname = r.get("artistName").and_then(|v| v.as_str()).unwrap_or("");
                            pq.title_variants.iter().any(|tv| album_title_matches(cname, tv, &pq.clean_title_cn))
                                && artist_name_matches(aname, &pq.artist_joined, &pq.clean_artist_cn)
                        })
                        .or_else(|| {
                            if !has_cjk(&pq.primary_artist) {
                                results.iter().find(|r| {
                                    let cname = r.get("collectionName").and_then(|v| v.as_str()).unwrap_or("");
                                    pq.title_variants.iter().any(|tv| album_title_matches(cname, tv, &pq.clean_title_cn))
                                })
                            } else {
                                None
                            }
                        });
                    if let Some(h) = found {
                        it_hit_val = Some(h.clone());
                        break 'it_outer;
                    }
                }
            }
        }
    }
    if it_hit_val.is_none() && !track_cands.is_empty() {
        it_hit_val = reverse_lookup_itunes_by_tracks(
            &client,
            &track_cands,
            &track_cn,
            &pq.primary_artist,
            &pq.artist_joined,
            &pq.clean_artist_cn,
            &pq.clean_title,
        )
        .await;
    }
    if let Some(h) = it_hit_val {
        itunes_matched = true;
        if resolved_title.is_empty() {
            if let Some(cn) = h.get("collectionName").and_then(|v| v.as_str()) {
                let c_clean = clean_album_title_for_metadata(cn);
                if !c_clean.is_empty() {
                    resolved_title = c_clean.clone();
                    push_unique_variant(&mut pq.title_variants, &c_clean);
                }
            }
        }
        if release_date.is_empty() {
            if let Some(rd) = h.get("releaseDate").and_then(|v| v.as_str()) {
                release_date = rd.chars().take(10).collect();
            }
        }
        if cover_url.is_empty() {
            if let Some(art) = h.get("artworkUrl100").and_then(|v| v.as_str()) {
                cover_url = upgrade_itunes_artwork_url(art);
            }
        }
        if copyright.is_empty() {
            if let Some(cp) = h.get("copyright").and_then(|v| v.as_str()) {
                copyright = cp.trim().to_string();
                if label.is_empty() {
                    let clean_lbl = extract_copyright_label(&copyright);
                    if !clean_lbl.is_empty() {
                        label = clean_lbl;
                    }
                }
            }
        }
        if let Some(gn) = h.get("primaryGenreName").and_then(|v| v.as_str()) {
            if gn != "Music" {
                merge_tags(&mut tags, &[gn.to_string()]);
            }
        }
    }

    // 3. MusicBrainz Track-to-Release Reverse Lookup when canonical title/label/date is missing
    if (!kkbox_matched && !itunes_matched && !track_cands.is_empty())
        || (label.is_empty() && !track_cands.is_empty())
    {
        if let Some(mb_rev) = reverse_lookup_mb_by_tracks(
            &client,
            mb_ua,
            &track_cands,
            &track_cn,
            &pq.primary_artist,
            &pq.artist_joined,
            &pq.clean_artist_cn,
            &pq.clean_title,
        )
        .await
        {
            if !mb_rev.title.is_empty() {
                if resolved_title.is_empty() {
                    resolved_title = mb_rev.title.clone();
                }
                push_unique_variant(&mut pq.title_variants, &mb_rev.title);
            }
            if !mb_rev.rg_title.is_empty() {
                if mb_rg_title_hint.is_empty() {
                    mb_rg_title_hint = mb_rev.rg_title.clone();
                }
                push_unique_variant(&mut pq.title_variants, &mb_rev.rg_title);
            }
            if release_date.is_empty() && !mb_rev.release_date.is_empty() {
                release_date = mb_rev.release_date;
            }
            if label.is_empty() && !mb_rev.label.is_empty() {
                label = mb_rev.label;
            }
            if primary_type.is_empty() && !mb_rev.primary_type.is_empty() {
                primary_type = mb_rev.primary_type;
            }
            if secondary_types.is_empty() && !mb_rev.secondary_types.is_empty() {
                secondary_types = mb_rev.secondary_types;
            }
            if cover_url.is_empty() && !mb_rev.cover_url.is_empty() {
                cover_url = mb_rev.cover_url;
            }
            if mb_rg_id_hint.is_empty() && !mb_rev.rg_id.is_empty() {
                mb_rg_id_hint = mb_rev.rg_id;
            }
            let _ = mb_rev.mbid;
        }
    }

    // 4. Wikipedia (zh -> ja -> en) album article lookup
    if raw_bio_text.is_empty() {
        let mut wiki_plans: Vec<(&str, String, bool)> = vec![];
        for tv in pq.title_variants.iter().take(4) {
            if has_cjk(tv) || pq.cjk {
                if !pq.primary_artist.is_empty() {
                    wiki_plans.push(("zh", format!("{} {} 專輯", tv, pq.primary_artist), false));
                }
                wiki_plans.push(("zh", format!("{} 專輯", tv), false));
                wiki_plans.push(("zh", tv.clone(), false));
            }
        }
        if pq.kana {
            if !pq.primary_artist.is_empty() {
                wiki_plans.push(("ja", format!("{} {}", pq.clean_title, pq.primary_artist), true));
            }
            wiki_plans.push(("ja", format!("{} アルバム", pq.clean_title), true));
        }
        for tv in pq.title_variants.iter().take(2) {
            if !pq.primary_artist.is_empty() {
                wiki_plans.push(("en", format!("{} {} album", tv, pq.primary_artist), true));
            } else {
                wiki_plans.push(("en", format!("{} album", tv), true));
            }
        }

        let artist_check_str = if pq.artist_joined.is_empty() {
            pq.primary_artist.as_str()
        } else {
            pq.artist_joined.as_str()
        };

        'wiki_bio_loop: for (lang, wq, en_flag) in wiki_plans {
            if !WIKI_LIMITER.acquire().await {
                break 'wiki_bio_loop;
            }
            let search_url = format!(
                "https://{}.wikipedia.org/w/api.php?action=query&list=search&srlimit=5&srsearch={}&format=json&origin=*",
                lang,
                urlencoding::encode(&wq)
            );
            if let Ok(resp) = client
                .get(&search_url)
                .timeout(std::time::Duration::from_secs(7))
                .header("User-Agent", concat!("rooPlayer/", env!("CARGO_PKG_VERSION")))
                .send()
                .await
            {
                if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
                    || resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
                {
                    WIKI_LIMITER.trigger_cooldown(60_000);
                    break 'wiki_bio_loop;
                }
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    for h in json.pointer("/query/search").and_then(|v| v.as_array()).into_iter().flatten().take(4) {
                        let hit_title = h.get("title").and_then(|v| v.as_str()).unwrap_or("");
                        if hit_title.is_empty() {
                            continue;
                        }
                        if !pq.primary_artist.is_empty()
                            && normalize_album_match(hit_title) == normalize_album_match(&pq.primary_artist)
                            && normalize_album_match(&pq.clean_title) != normalize_album_match(&pq.primary_artist)
                        {
                            continue;
                        }
                        if !WIKI_LIMITER.acquire().await {
                            break 'wiki_bio_loop;
                        }
                        let variant = if lang == "zh" { "&variant=zh-tw" } else { "" };
                        let ext_url = format!(
                            "https://{}.wikipedia.org/w/api.php?action=query&prop=extracts&explaintext=1&redirects=1{}&titles={}&format=json&origin=*",
                            lang,
                            variant,
                            urlencoding::encode(hit_title)
                        );
                        if let Ok(ext_resp) = client
                            .get(&ext_url)
                            .timeout(std::time::Duration::from_secs(7))
                            .header("User-Agent", concat!("rooPlayer/", env!("CARGO_PKG_VERSION")))
                            .send()
                            .await
                        {
                            if ext_resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
                                || ext_resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
                            {
                                WIKI_LIMITER.trigger_cooldown(60_000);
                                break 'wiki_bio_loop;
                            }
                            if let Ok(ext_json) = ext_resp.json::<serde_json::Value>().await {
                                if let Some(pages) = ext_json.pointer("/query/pages").and_then(|v| v.as_object()) {
                                    if let Some(raw_ext) = pages.values().next().and_then(|p| p.get("extract")).and_then(|v| v.as_str()) {
                                        let cleaned = clean_wikipedia_extract(raw_ext, 2200);
                                        let min_len = if lang == "en" { 80 } else { 55 };
                                        let matches_any = pq.title_variants.iter().any(|tv| {
                                            is_genuine_album_wiki(hit_title, &cleaned, tv, artist_check_str, &pq.clean_title_cn)
                                        });
                                        if cleaned.chars().count() >= min_len && matches_any {
                                            raw_bio_text = cleaned;
                                            is_from_en_wiki = en_flag;
                                            source_label = "維基百科專輯資料庫".to_string();
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if !raw_bio_text.is_empty() {
                break;
            }
        }
    }

    // 4b. Wikipedia Artist Discography Wikitext Table Match (for compilations without standalone pages)
    let mut wiki_discog_bio = String::new();
    if raw_bio_text.is_empty() && pq.cjk && !pq.primary_artist.is_empty() {
        if let Some(w_art) = fetch_wiki_artist_discography_match(
            &client,
            &pq.primary_artist,
            &pq.title_variants,
            &track_cands,
            &track_cn,
        )
        .await
        {
            if !w_art.title.is_empty() {
                if resolved_title.is_empty() {
                    resolved_title = w_art.title.clone();
                }
                push_unique_variant(&mut pq.title_variants, &w_art.title);
            }
            if label.is_empty() && !w_art.label.is_empty() {
                label = w_art.label;
            }
            if release_date.is_empty() && !w_art.release_date.is_empty() {
                release_date = w_art.release_date;
            }
            if !w_art.bio_snippet.is_empty() {
                wiki_discog_bio = w_art.bio_snippet;
            }
        }
    }

    // 5. Baidu Baike OpenAPI (album entries first, then representative track lemmas)
    if raw_bio_text.is_empty() && pq.cjk {
        let mut bk_keys = Vec::new();
        if !pq.clean_title_cn.is_empty() {
            push_unique_variant(&mut bk_keys, &pq.clean_title_cn);
        }
        for tv in &pq.title_variants {
            push_unique_variant(&mut bk_keys, tv);
        }
        for bk_key in bk_keys.into_iter().take(4) {
            let Some(bd) = fetch_baidu_lemma(&client, &bk_key, 800).await else {
                continue;
            };
            let abs = bd.get("abstract").and_then(|v| v.as_str()).unwrap_or("");
            if abs.is_empty() {
                continue;
            }
            let desc = bd.get("desc").and_then(|v| v.as_str()).unwrap_or("");
            let combined = format!("{} {}", desc, abs);
            let is_album = ["专辑", "唱片", "大碟", "单曲", "原声", "精选", "录音室"].iter().any(|k| combined.contains(k));
            let art_ok = artist_name_matches(&combined, &pq.artist_joined, &pq.clean_artist_cn)
                || (!has_cjk(&pq.primary_artist) && (desc.contains("发行专辑") || desc.contains("音乐专辑")));
            if is_album && art_ok {
                let cleaned = strip_html_tags(abs);
                if cleaned.chars().count() >= 45 {
                    raw_bio_text = cleaned;
                    source_lang_is_cn = true;
                    source_label = "百度百科專輯資料庫".to_string();
                    break;
                }
            }
        }
    }

    // 6. MusicBrainz Release-Group -> Annotation + Tags
    if raw_bio_text.is_empty() {
        let mut rg_id_to_fetch = mb_rg_id_hint.clone();
        if rg_id_to_fetch.is_empty() {
            let mut mb_queries = Vec::new();
            for tv in pq.title_variants.iter().take(3) {
                if !pq.primary_artist.is_empty() {
                    mb_queries.push(format!(
                        "https://musicbrainz.org/ws/2/release-group/?query=releasegroup:{}+AND+artist:{}&fmt=json&limit=5",
                        urlencoding::encode(&format!("\"{}\"", tv)),
                        urlencoding::encode(&format!("\"{}\"", pq.primary_artist))
                    ));
                }
                mb_queries.push(format!(
                    "https://musicbrainz.org/ws/2/release-group/?query=releasegroup:{}&fmt=json&limit=8",
                    urlencoding::encode(&format!("\"{}\"", tv))
                ));
            }
            'mb_bio_loop: for mb_url in mb_queries.into_iter().take(3) {
                if !MB_LIMITER.acquire().await {
                    break 'mb_bio_loop;
                }
                if let Ok(resp) = client.get(&mb_url).timeout(std::time::Duration::from_secs(8)).header("User-Agent", mb_ua).send().await {
                    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
                        || resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
                    {
                        MB_LIMITER.trigger_cooldown(45_000);
                        break 'mb_bio_loop;
                    }
                    if let Ok(json) = resp.json::<serde_json::Value>().await {
                        if let Some(rg_hit) = json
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
                                                .filter_map(|ac| ac.get("name").or_else(|| ac.pointer("/artist/name")).and_then(|v| v.as_str()))
                                                .collect::<Vec<_>>()
                                                .join(" ")
                                        })
                                        .unwrap_or_default();
                                    let rg_title = rg.get("title").and_then(|v| v.as_str()).unwrap_or("");
                                    pq.title_variants.iter().any(|tv| album_title_matches(rg_title, tv, &pq.clean_title_cn))
                                        && artist_name_matches(&art_name, &pq.artist_joined, &pq.clean_artist_cn)
                                })
                            })
                        {
                            if release_date.is_empty() {
                                if let Some(rd) = rg_hit.get("first-release-date").and_then(|v| v.as_str()) {
                                    release_date = rd.to_string();
                                }
                            }
                            if primary_type.is_empty() {
                                if let Some(pt) = rg_hit.get("primary-type").and_then(|v| v.as_str()) {
                                    primary_type = pt.to_string();
                                }
                            }
                            if secondary_types.is_empty() {
                                for st in rg_hit.get("secondary-types").and_then(|v| v.as_array()).into_iter().flatten() {
                                    if let Some(s) = st.as_str() {
                                        secondary_types.push(s.to_string());
                                    }
                                }
                            }
                            if let Some(id) = rg_hit.get("id").and_then(|v| v.as_str()) {
                                rg_id_to_fetch = id.to_string();
                            }
                            break 'mb_bio_loop;
                        }
                    }
                }
            }
        }
        if !rg_id_to_fetch.is_empty() && MB_LIMITER.acquire().await {
            if let Ok(det_resp) = client
                .get(&format!(
                    "https://musicbrainz.org/ws/2/release-group/{}?inc=url-rels+tags+annotation&fmt=json",
                    rg_id_to_fetch
                ))
                .timeout(std::time::Duration::from_secs(8))
                .header("User-Agent", mb_ua)
                .send()
                .await
            {
                if det_resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
                    || det_resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
                {
                    MB_LIMITER.trigger_cooldown(45_000);
                } else if let Ok(det) = det_resp.json::<serde_json::Value>().await {
                    let top_tags: Vec<String> = det
                        .get("tags")
                        .and_then(|v| v.as_array())
                        .into_iter()
                        .flatten()
                        .filter(|t| t.get("count").and_then(|c| c.as_i64()).unwrap_or(0) > 0)
                        .filter_map(|t| t.get("name").and_then(|n| n.as_str()).map(|s| s.to_string()))
                        .take(6)
                        .collect();
                    merge_tags(&mut tags, &top_tags);

                    let ann = strip_html_tags(det.get("annotation").and_then(|v| v.as_str()).unwrap_or(""));
                    if ann.chars().count() >= 45 {
                        raw_bio_text = ann;
                        is_from_en_wiki = !has_cjk(&raw_bio_text);
                        source_label = "MusicBrainz 專輯典藏註記".to_string();
                    }
                }
            }
        }
    }

    // 7. TheAudioDB Album Database
    if raw_bio_text.is_empty() && !pq.primary_artist.is_empty() {
        let tadb_title = pq.title_variants.last().filter(|t| !has_cjk(t)).cloned().unwrap_or_else(|| pq.clean_title.clone());
        let tadb_url = format!(
            "https://www.theaudiodb.com/api/v1/json/2/searchalbum.php?s={}&a={}",
            urlencoding::encode(&pq.primary_artist),
            urlencoding::encode(&tadb_title)
        );
        if let Ok(resp) = client.get(&tadb_url).timeout(std::time::Duration::from_secs(7)).send().await {
            if let Ok(json) = resp.json::<serde_json::Value>().await {
                if let Some(hit) = json
                    .get("album")
                    .and_then(|v| v.as_array())
                    .and_then(|arr| arr.iter().find(|a| album_title_matches(a.get("strAlbum").and_then(|v| v.as_str()).unwrap_or(""), &pq.clean_title, &pq.clean_title_cn)))
                {
                    if label.is_empty() {
                        if let Some(l) = hit.get("strLabel").and_then(|v| v.as_str()) { label = l.trim().to_string(); }
                    }
                    if release_date.is_empty() {
                        if let Some(y) = hit.get("intYearReleased").and_then(|v| v.as_str()) { release_date = y.trim().to_string(); }
                    }
                    if cover_url.is_empty() {
                        if let Some(t) = hit.get("strAlbumThumb").and_then(|v| v.as_str()) {
                            let tr = t.trim();
                            if tr.starts_with("http") { cover_url = tr.to_string(); }
                        }
                    }
                    if let Some(g) = hit.get("strGenre").and_then(|v| v.as_str()) {
                        merge_tags(&mut tags, &[g.to_string()]);
                    }
                    let zh_d = hit.get("strDescriptionZH").or_else(|| hit.get("strDescriptionCN")).and_then(|v| v.as_str()).unwrap_or("").trim();
                    let en_d = hit.get("strDescriptionEN").and_then(|v| v.as_str()).unwrap_or("").trim();
                    if zh_d.chars().count() >= 40 {
                        raw_bio_text = zh_d.to_string();
                        is_from_en_wiki = false;
                        source_label = "TheAudioDB 專輯資料庫".to_string();
                    } else if en_d.chars().count() >= 40 {
                        raw_bio_text = en_d.to_string();
                        is_from_en_wiki = true;
                        source_label = "TheAudioDB 專輯資料庫".to_string();
                    }
                }
            }
        }
    }

    // 8. NetEase album search (type=10) fallback for missing cover / label / date on CJK albums
    if pq.cjk && (cover_url.is_empty() || label.is_empty() || release_date.is_empty()) {
        let mut ne_queries = Vec::new();
        let pref_title = if !mb_rg_title_hint.is_empty() {
            mb_rg_title_hint.as_str()
        } else if !resolved_title.is_empty() {
            resolved_title.as_str()
        } else {
            ""
        };
        if !pref_title.is_empty() {
            let r_cn = to_simplified_for_search(pref_title).await;
            if !pq.clean_artist_cn.is_empty() {
                push_unique_variant(&mut ne_queries, &format!("{} {}", r_cn, pq.clean_artist_cn));
            } else {
                push_unique_variant(&mut ne_queries, &r_cn);
            }
        }
        if let Some(tr0) = track_cn.first() {
            if !pq.clean_artist_cn.is_empty() {
                push_unique_variant(&mut ne_queries, &format!("{} {}", tr0, pq.clean_artist_cn));
            }
        }
        if ne_queries.is_empty() {
            if !pq.clean_artist_cn.is_empty() {
                push_unique_variant(&mut ne_queries, &format!("{} {}", pq.clean_title_cn, pq.clean_artist_cn));
            } else {
                push_unique_variant(&mut ne_queries, &pq.clean_title_cn);
            }
        }
        let expected_yr = if !release_date.is_empty() {
            release_date.as_str()
        } else {
            req.year.as_deref().unwrap_or("")
        };
        if let Some(ne) = search_netease_album_fallback(
            &client,
            &ne_queries,
            &pq.title_variants,
            &track_cands,
            &track_cn,
            &pq.artist_variants,
            &pq.artist_joined,
            &pq.clean_artist_cn,
            expected_yr,
        )
        .await
        {
            if cover_url.is_empty() && !ne.cover_url.is_empty() {
                cover_url = ne.cover_url;
            }
            if label.is_empty() && !ne.company.is_empty() {
                label = ne.company;
                label_needs_zh_tw = has_cjk(&label);
            }
            if release_date.is_empty() && !ne.release_date.is_empty() {
                release_date = ne.release_date;
            }
            if resolved_title.is_empty() && !ne.name.is_empty() {
                resolved_title = if has_cjk(&ne.name) {
                    crate::commands::library::util_translate_to_zh_tw(ne.name.clone())
                        .await
                        .unwrap_or(ne.name)
                } else {
                    ne.name
                };
            }
        }
    }

    // 9. Baidu Baike representative track backstory + Wikipedia artist discography fallback
    let mut baidu_track_notes = Vec::new();
    if raw_bio_text.is_empty() && pq.cjk && !track_cands.is_empty() {
        baidu_track_notes = fetch_baidu_track_backstory(
            &client,
            &track_cands,
            &track_cn,
            &pq.artist_joined,
            &pq.clean_artist_cn,
        )
        .await;
    }

    // Translate simplified label/title if extracted from NetEase/Baidu
    if label_needs_zh_tw && !label.is_empty() {
        label = crate::commands::library::util_translate_to_zh_tw(label.clone())
            .await
            .unwrap_or(label);
    }

    if raw_bio_text.is_empty()
        && (!wiki_discog_bio.is_empty()
            || !baidu_track_notes.is_empty()
            || !release_date.is_empty()
            || !label.is_empty()
            || !tags.is_empty()
            || !primary_type.is_empty())
    {
        let mut parts = Vec::new();
        let disp_title = if !resolved_title.is_empty() {
            resolved_title.as_str()
        } else {
            pq.clean_title.as_str()
        };
        let art_disp = if pq.primary_artist.is_empty() { "未知藝術家" } else { pq.primary_artist.as_str() };
        let type_key = secondary_types.first().map(|s| s.as_str()).unwrap_or(primary_type.as_str());
        let type_label = match type_key {
            "Album" => "錄音室專輯",
            "EP" => "迷你專輯 (EP)",
            "Single" => "單曲",
            "Live" => "現場錄音專輯",
            "Compilation" => "精選輯",
            "Soundtrack" => "原聲帶",
            _ => {
                if pq.clean_title.contains("精選") || resolved_title.contains("精選") {
                    "精選輯"
                } else {
                    "專輯"
                }
            }
        };
        let rel_str = if !release_date.is_empty() {
            format!("於 {} ", release_date)
        } else if let Some(y) = req.year.as_deref().filter(|s| !s.is_empty()) {
            format!("於 {} 年", y)
        } else {
            String::new()
        };
        let lbl_str = if !label.is_empty() { format!("由 {} ", label) } else { String::new() };
        parts.push(format!("《{}》是 {} {}{}發行的{}。", disp_title, art_disp, rel_str, lbl_str, type_label));
        if !tags.is_empty() {
            let zh_tags: Vec<String> = tags
                .iter()
                .take(4)
                .map(|tg| {
                    let zh = roo_library::genre::get_roon_genre_zh_name(tg);
                    if zh != tg { format!("{} ({})", zh, tg) } else { tg.clone() }
                })
                .collect();
            parts.push(format!("曲風與標籤涵蓋 {}。", zh_tags.join("、")));
        }
        if req.track_count > 0 {
            parts.push(format!("本版本共收錄 {} 首曲目。", req.track_count));
        }
        if !copyright.is_empty() {
            parts.push(format!("版權資訊：{}。", copyright));
        }

        let mut sections = vec![parts.join("")];
        if !wiki_discog_bio.is_empty() {
            sections.push(wiki_discog_bio);
        }
        if !baidu_track_notes.is_empty() {
            let joined_cn = baidu_track_notes.join("\n");
            let tw_notes = crate::commands::library::util_translate_to_zh_tw(joined_cn.clone())
                .await
                .unwrap_or(joined_cn);
            sections.push(format!("收錄曲目背景：\n{}", tw_notes));
        }

        let summary = sections.join("\n\n");
        let mut src_names = Vec::new();
        if kkbox_matched { src_names.push("KKBOX"); }
        if itunes_matched { src_names.push("iTunes"); }
        if !mb_rg_id_hint.is_empty() || !primary_type.is_empty() { src_names.push("MusicBrainz"); }
        if !label.is_empty() && !src_names.contains(&"iTunes") && !src_names.contains(&"MusicBrainz") {
            src_names.push("維基百科 / 網易雲");
        }
        if !baidu_track_notes.is_empty() { src_names.push("百度百科單曲庫"); }
        let fallback_src = if src_names.is_empty() {
            "線上音樂資料庫".to_string()
        } else {
            format!("{} 唱片檔案", src_names.join(" / "))
        };

        return Some(AlbumBioResponse {
            original_text: summary.clone(),
            translated_text: summary,
            is_from_en_wiki: false,
            source_label: fallback_src,
            release_date,
            label,
            copyright,
            tags,
            primary_type,
            secondary_types,
            cover_url,
            resolved_title,
        });
    }

    if raw_bio_text.is_empty() {
        return None;
    }

    let translated_text = if is_from_en_wiki || source_lang_is_cn {
        crate::commands::library::util_translate_to_zh_tw(raw_bio_text.clone())
            .await
            .unwrap_or_else(|_| raw_bio_text.clone())
    } else {
        raw_bio_text.clone()
    };

    Some(AlbumBioResponse {
        original_text: raw_bio_text,
        translated_text,
        is_from_en_wiki,
        source_label: if source_label.is_empty() { "線上專輯資料庫".to_string() } else { source_label },
        release_date,
        label,
        copyright,
        tags,
        primary_type,
        secondary_types,
        cover_url,
        resolved_title,
    })
}

// =========================================================================
// 3. Native Artist Portrait Fetcher
// =========================================================================

#[tauri::command]
pub async fn metadata_fetch_artist_portrait(artist_name: String) -> Result<Option<String>, String> {
    let name = artist_name.trim();
    if name.is_empty() || is_unknown_artist(name) {
        return Ok(None);
    }
    let client = shared_http_client();
    let target_norm = normalize_match_str(name);

    // 1. Deezer Public Artist Search API
    if let Ok(resp) = client
        .get(&format!(
            "https://api.deezer.com/search/artist?q={}&limit=5",
            urlencoding::encode(name)
        ))
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(json) = resp.json::<serde_json::Value>().await {
                let list = json.get("data").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                let hit = list
                    .iter()
                    .find(|a| normalize_match_str(a.get("name").and_then(|v| v.as_str()).unwrap_or("")) == target_norm)
                    .or_else(|| list.first());
                if let Some(h) = hit {
                    if let Some(pic) = h
                        .get("picture_medium")
                        .or_else(|| h.get("picture_big"))
                        .or_else(|| h.get("picture"))
                        .and_then(|v| v.as_str())
                    {
                        if pic.starts_with("http://") || pic.starts_with("https://") {
                            return Ok(Some(pic.to_string()));
                        }
                    }
                }
            }
        }
    }

    // 2. Wikipedia REST Summary thumbnail (zh -> en)
    for lang in ["zh", "en"] {
        if let Ok(resp) = client
            .get(&format!(
                "https://{}.wikipedia.org/api/rest_v1/page/summary/{}",
                lang,
                urlencoding::encode(name)
            ))
            .timeout(std::time::Duration::from_secs(6))
            .header("User-Agent", concat!("rooPlayer/", env!("CARGO_PKG_VERSION")))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    if let Some(src) = json.pointer("/thumbnail/source").and_then(|v| v.as_str()) {
                        if src.starts_with("http://") || src.starts_with("https://") {
                            return Ok(Some(src.to_string()));
                        }
                    }
                }
            }
        }
    }

    Ok(None)
}

// =========================================================================
// 4. Native Artist Biography + Concurrent Portrait Engine
// =========================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistBioResponse {
    pub original_text: String,
    pub translated_text: String,
    pub wiki_page_url: String,
    pub avatar_url: String,
    pub original_image_url: String,
    pub is_from_en_wiki: bool,
}

#[tauri::command]
pub async fn metadata_fetch_artist_bio(
    artist_name: String,
    name_variants: Vec<String>,
) -> Result<ArtistBioResponse, String> {
    let variants: Vec<String> = if name_variants.is_empty() {
        vec![artist_name.trim().to_string()]
    } else {
        name_variants
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };
    let primary = variants.first().cloned().unwrap_or_default();
    let client = shared_http_client();

    let portrait_fut = async {
        let mut found = String::new();
        // 1. NetEase artist search (strong for Mandarin / Asian artists)
        let primary_cn = if has_cjk(&primary) {
            to_simplified_for_search(&primary).await
        } else {
            primary.clone()
        };
        let mut ne_queries = vec![primary_cn.clone()];
        if primary != primary_cn {
            ne_queries.push(primary.clone());
        }
        if let Some(v1) = variants.get(1) {
            if !ne_queries.contains(v1) {
                ne_queries.push(v1.clone());
            }
        }
        for q in ne_queries {
            if q.is_empty() {
                continue;
            }
            let url = format!(
                "https://music.163.com/api/search/get/web?s={}&type=100&offset=0&limit=5",
                urlencoding::encode(&q)
            );
            if let Some(json) = fetch_netease_json(&client, &url).await {
                let artists = json.pointer("/result/artists").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                let hit = artists
                    .iter()
                    .find(|a| {
                        let an = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        artist_name_matches(an, &primary, &primary_cn)
                    })
                    .or_else(|| artists.first());
                if let Some(h) = hit {
                    if let Some(pic) = h.get("img1v1Url").or_else(|| h.get("picUrl")).and_then(|v| v.as_str()) {
                        if !pic.contains("5639395138885805") {
                            found = format!("{}?param=640y640", pic.replacen("http://", "https://", 1));
                            break;
                        }
                    }
                }
            }
        }
        // 2. Deezer artist search fallback
        if found.is_empty() {
            for q in variants.iter().take(2) {
                if let Ok(resp) = client
                    .get(&format!(
                        "https://api.deezer.com/search/artist?q={}&limit=5",
                        urlencoding::encode(q)
                    ))
                    .timeout(std::time::Duration::from_secs(6))
                    .send()
                    .await
                {
                    if let Ok(json) = resp.json::<serde_json::Value>().await {
                        let items = json.get("data").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                        let hit = items
                            .iter()
                            .find(|a| artist_name_matches(a.get("name").and_then(|v| v.as_str()).unwrap_or(""), q, ""))
                            .or_else(|| items.first());
                        if let Some(h) = hit {
                            if let Some(pic) = h
                                .get("picture_xl")
                                .or_else(|| h.get("picture_big"))
                                .or_else(|| h.get("picture_medium"))
                                .and_then(|v| v.as_str())
                            {
                                if !pic.contains("/images/artist//") {
                                    found = pic.to_string();
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        found
    };

    let wiki_fut = async {
        let mut raw_bio = String::new();
        let mut wiki_url = String::new();
        let mut avatar = String::new();
        let mut orig_img = String::new();
        let mut from_en = false;
        let ua = concat!("rooPlayer/", env!("CARGO_PKG_VERSION"));

        for v in &variants {
            if let Ok(resp) = client
                .get(&format!(
                    "https://zh.wikipedia.org/api/rest_v1/page/summary/{}",
                    urlencoding::encode(v)
                ))
                .timeout(std::time::Duration::from_secs(7))
                .header("User-Agent", ua)
                .header("Accept-Language", "zh-tw,zh-hant;q=0.9")
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(json) = resp.json::<serde_json::Value>().await {
                        if json.get("type").and_then(|x| x.as_str()) != Some("disambiguation") {
                            if let Some(ext) = json.get("extract").and_then(|x| x.as_str()) {
                                if !ext.trim().is_empty() {
                                    raw_bio = ext.to_string();
                                    wiki_url = json
                                        .pointer("/content_urls/desktop/page")
                                        .and_then(|x| x.as_str())
                                        .map(|s| s.to_string())
                                        .unwrap_or_else(|| format!("https://zh.wikipedia.org/wiki/{}", urlencoding::encode(v)));
                                    if let Some(o) = json.pointer("/originalimage/source").and_then(|x| x.as_str()) {
                                        orig_img = o.to_string();
                                    }
                                    if let Some(t) = json.pointer("/thumbnail/source").and_then(|x| x.as_str()) {
                                        avatar = t.to_string();
                                    }
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }

        if raw_bio.is_empty() || (orig_img.is_empty() && avatar.is_empty()) {
            for v in &variants {
                if let Ok(resp) = client
                    .get(&format!(
                        "https://en.wikipedia.org/api/rest_v1/page/summary/{}",
                        urlencoding::encode(v)
                    ))
                    .timeout(std::time::Duration::from_secs(7))
                    .header("User-Agent", ua)
                    .send()
                    .await
                {
                    if resp.status().is_success() {
                        if let Ok(json) = resp.json::<serde_json::Value>().await {
                            if json.get("type").and_then(|x| x.as_str()) != Some("disambiguation") {
                                if let Some(ext) = json.get("extract").and_then(|x| x.as_str()) {
                                    if !ext.trim().is_empty() {
                                        if raw_bio.is_empty() {
                                            raw_bio = ext.to_string();
                                            from_en = true;
                                        }
                                        if wiki_url.is_empty() {
                                            wiki_url = json
                                                .pointer("/content_urls/desktop/page")
                                                .and_then(|x| x.as_str())
                                                .map(|s| s.to_string())
                                                .unwrap_or_else(|| format!("https://en.wikipedia.org/wiki/{}", urlencoding::encode(v)));
                                        }
                                        if orig_img.is_empty() {
                                            if let Some(o) = json.pointer("/originalimage/source").and_then(|x| x.as_str()) {
                                                orig_img = o.to_string();
                                            }
                                        }
                                        if avatar.is_empty() {
                                            if let Some(t) = json.pointer("/thumbnail/source").and_then(|x| x.as_str()) {
                                                avatar = t.to_string();
                                            }
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        (raw_bio, wiki_url, avatar, orig_img, from_en)
    };

    let (online_portrait, (raw_bio, wiki_url, mut avatar, mut orig_img, from_en)) =
        tokio::join!(portrait_fut, wiki_fut);

    if !online_portrait.is_empty() {
        avatar = online_portrait.clone();
        if orig_img.is_empty() {
            orig_img = online_portrait;
        }
    }

    let translated = if !raw_bio.is_empty() && from_en {
        crate::commands::library::util_translate_to_zh_tw(raw_bio.clone())
            .await
            .unwrap_or_else(|_| raw_bio.clone())
    } else {
        raw_bio.clone()
    };

    Ok(ArtistBioResponse {
        original_text: raw_bio,
        translated_text: translated,
        wiki_page_url: wiki_url,
        avatar_url: avatar,
        original_image_url: orig_img,
        is_from_en_wiki: from_en,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumSearchCandidateRequest {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub artist: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumSearchCandidate {
    pub title: String,
    pub artist: String,
    pub year: String,
    pub genre: String,
    pub label: String,
    pub source: String,
    pub thumb_url: String,
    pub cover_url: String,
    pub resolution: String,
}

fn push_itunes_album_candidates(
    json: &serde_json::Value,
    seen: &mut HashSet<String>,
    out: &mut Vec<AlbumSearchCandidate>,
) {
    let Some(results) = json.get("results").and_then(|v| v.as_array()) else {
        return;
    };
    for r in results {
        let title = r
            .get("collectionName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let artist = r
            .get("artistName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if title.is_empty() {
            continue;
        }
        let dedup_key = format!("itunes|{}|{}", title.to_lowercase(), artist.to_lowercase());
        if !seen.insert(dedup_key) {
            continue;
        }
        let year = r
            .get("releaseDate")
            .and_then(|v| v.as_str())
            .map(|s| s.chars().take(4).collect::<String>())
            .filter(|y| y.len() == 4 && y.chars().all(|c| c.is_ascii_digit()))
            .unwrap_or_default();
        let genre = r
            .get("primaryGenreName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let label = r
            .get("copyright")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let art100 = r
            .get("artworkUrl100")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let (thumb_url, cover_url, resolution) = if !art100.is_empty() {
            let thumb = art100.replace("100x100bb", "300x300bb");
            let full = art100.replace("100x100bb", "1000x1000bb");
            (thumb, full, "1000×1000".to_string())
        } else {
            (String::new(), String::new(), String::new())
        };
        out.push(AlbumSearchCandidate {
            title,
            artist,
            year,
            genre,
            label,
            source: "iTunes".to_string(),
            thumb_url,
            cover_url,
            resolution,
        });
    }
}

#[tauri::command]
pub async fn metadata_search_album_candidates(
    req: AlbumSearchCandidateRequest,
) -> Result<Vec<AlbumSearchCandidate>, String> {
    let q_main = req.query.trim().to_string();
    let q_artist = req.artist.trim().to_string();
    if q_main.is_empty() && q_artist.is_empty() {
        return Ok(Vec::new());
    }

    let search_term = if q_main.is_empty() {
        q_artist.clone()
    } else if q_artist.is_empty()
        || q_main
            .to_lowercase()
            .contains(&q_artist.to_lowercase())
    {
        q_main.clone()
    } else {
        format!("{} {}", q_main, q_artist)
    };

    let client = shared_http_client();

    let term_it = search_term.clone();
    let itunes_fut = async move {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for country_param in ["&country=tw", ""] {
            if !ITUNES_LIMITER.acquire().await {
                break;
            }
            let url = format!(
                "https://itunes.apple.com/search?term={}&entity=album{}&limit=8",
                urlencoding::encode(&term_it),
                country_param
            );
            if let Ok(resp) = client
                .get(&url)
                .timeout(std::time::Duration::from_secs(7))
                .send()
                .await
            {
                if resp.status() == reqwest::StatusCode::FORBIDDEN
                    || resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
                {
                    ITUNES_LIMITER.trigger_cooldown(60_000);
                    break;
                }
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    push_itunes_album_candidates(&json, &mut seen, &mut out);
                }
            }
            if out.len() >= 6 {
                break;
            }
        }
        out
    };

    let term_mb = search_term.clone();
    let mb_fut = async move {
        let mut out = Vec::new();
        if !MB_LIMITER.acquire().await {
            return out;
        }
        let lucene_q = if !q_main.is_empty() && !q_artist.is_empty() {
            format!("release:\"{}\" AND artist:\"{}\"", q_main.replace('"', ""), q_artist.replace('"', ""))
        } else {
            term_mb.replace('"', "")
        };
        let mb_url = format!(
            "https://musicbrainz.org/ws/2/release/?query={}&fmt=json&limit=6",
            urlencoding::encode(&lucene_q)
        );
        let resp = match client
            .get(&mb_url)
            .timeout(std::time::Duration::from_secs(7))
            .header(
                "User-Agent",
                concat!("rooPlayer/", env!("CARGO_PKG_VERSION"), " (https://github.com)"),
            )
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => return out,
        };
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
            || resp.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
        {
            MB_LIMITER.trigger_cooldown(60_000);
            return out;
        }
        let Ok(json) = resp.json::<serde_json::Value>().await else {
            return out;
        };
        let Some(releases) = json.get("releases").and_then(|v| v.as_array()) else {
            return out;
        };

        struct MbParsed {
            mbid: String,
            rg_id: String,
            title: String,
            artist: String,
            year: String,
            label: String,
        }
        let mut parsed = Vec::new();
        let mut seen = HashSet::new();
        for rel in releases {
            let mbid = rel.get("id").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let title = rel.get("title").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if mbid.is_empty() || title.is_empty() {
                continue;
            }
            let artist = rel
                .get("artist-credit")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    let mut s = String::new();
                    for item in arr {
                        if let Some(name) = item.pointer("/artist/name").and_then(|n| n.as_str()) {
                            s.push_str(name);
                        } else if let Some(name) = item.get("name").and_then(|n| n.as_str()) {
                            s.push_str(name);
                        }
                        if let Some(jp) = item.get("joinphrase").and_then(|n| n.as_str()) {
                            s.push_str(jp);
                        }
                    }
                    s.trim().to_string()
                })
                .unwrap_or_default();
            let dedup_key = format!("mb|{}|{}", title.to_lowercase(), artist.to_lowercase());
            if !seen.insert(dedup_key) {
                continue;
            }
            let year = rel
                .get("date")
                .and_then(|v| v.as_str())
                .map(|s| s.chars().take(4).collect::<String>())
                .filter(|y| y.len() == 4 && y.chars().all(|c| c.is_ascii_digit()))
                .unwrap_or_default();
            let label = rel
                .get("label-info")
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.first())
                .and_then(|l| l.pointer("/label/name").and_then(|n| n.as_str()))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("[no label]"))
                .unwrap_or_default();
            let rg_id = rel
                .pointer("/release-group/id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            parsed.push(MbParsed {
                mbid,
                rg_id,
                title,
                artist,
                year,
                label,
            });
            if parsed.len() >= 5 {
                break;
            }
        }

        let mut probe_handles = Vec::with_capacity(parsed.len());
        for p in &parsed {
            let mbid = p.mbid.clone();
            let rg_id = p.rg_id.clone();
            probe_handles.push(tokio::spawn(async move {
                let c = shared_http_client();
                let rel_thumb = format!("https://coverartarchive.org/release/{}/front-250", mbid);
                if let Ok(r) = c
                    .head(&rel_thumb)
                    .timeout(std::time::Duration::from_secs(3))
                    .send()
                    .await
                {
                    if r.status().is_success() {
                        return (
                            rel_thumb,
                            format!("https://coverartarchive.org/release/{}/front-500", mbid),
                            "500×500".to_string(),
                        );
                    }
                }
                if !rg_id.is_empty() {
                    let rg_thumb = format!("https://coverartarchive.org/release-group/{}/front-250", rg_id);
                    if let Ok(r) = c
                        .head(&rg_thumb)
                        .timeout(std::time::Duration::from_secs(3))
                        .send()
                        .await
                    {
                        if r.status().is_success() {
                            return (
                                rg_thumb,
                                format!("https://coverartarchive.org/release-group/{}/front-500", rg_id),
                                "500×500".to_string(),
                            );
                        }
                    }
                }
                (String::new(), String::new(), String::new())
            }));
        }

        for (p, handle) in parsed.into_iter().zip(probe_handles.into_iter()) {
            let (thumb_url, cover_url, resolution) = handle.await.unwrap_or_default();
            out.push(AlbumSearchCandidate {
                title: p.title,
                artist: p.artist,
                year: p.year,
                genre: String::new(),
                label: p.label,
                source: "MusicBrainz".to_string(),
                thumb_url,
                cover_url,
                resolution,
            });
        }
        out
    };

    let (it_list, mb_list) = tokio::join!(itunes_fut, mb_fut);
    let mut combined = Vec::new();
    let mut global_seen = HashSet::new();
    for item in it_list.into_iter().chain(mb_list.into_iter()) {
        let key = format!(
            "{}|{}|{}",
            item.source,
            item.title.to_lowercase(),
            item.artist.to_lowercase()
        );
        if global_seen.insert(key) {
            combined.push(item);
        }
    }
    combined.truncate(12);
    Ok(combined)
}

