use super::*;

// =========================================================================
// 1. Native Multi-Source Lyrics Engine
// =========================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricsLookupRequest {
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub duration: f64,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub kkbox_id: Option<String>,
    #[serde(default)]
    pub kkbox_web_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ParsedLyricLine {
    pub time: f64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricsLookupResponse {
    pub source: String,
    pub synced: Option<String>,
    pub plain: Option<String>,
    pub lines: Vec<ParsedLyricLine>,
}

pub(super) struct LyricCandidate {
    pub(super) track_name: String,
    pub(super) artist_name: String,
    pub(super) album_name: String,
    pub(super) duration: f64,
    pub(super) synced: bool,
}


pub(super) fn score_lyrics_candidate(
    cand: &LyricCandidate,
    target_title: &str,
    target_artist: &str,
    target_album: &str,
    target_duration: f64,
) -> i32 {
    let c_title = normalize_match_str(&clean_title_for_lyrics(&cand.track_name));
    let t_title = normalize_match_str(target_title);
    if c_title.is_empty() || t_title.is_empty() {
        return -100;
    }

    let mut score = 0i32;
    let mut title_exact = false;

    if c_title == t_title {
        score += 60;
        title_exact = true;
    } else if c_title.contains(&t_title) || t_title.contains(&c_title) {
        let min_len = c_title.chars().count().min(t_title.chars().count()) as f64;
        let max_len = c_title.chars().count().max(t_title.chars().count()) as f64;
        if min_len / max_len.max(1.0) >= 0.55 {
            score += 38;
        } else {
            score -= 20;
        }
    } else {
        return -100;
    }

    let t_art_norm = normalize_match_str(target_artist);
    let c_art_norm = normalize_match_str(&cand.artist_name);
    let primary_raw = target_artist
        .split([',', ';', '&', '/', '、'])
        .next()
        .unwrap_or("");
    let t_primary = normalize_match_str(primary_raw);

    let mut artist_matched = false;
    if !t_art_norm.is_empty() {
        if c_art_norm == t_art_norm || (!t_primary.is_empty() && c_art_norm == t_primary) {
            score += 50;
            artist_matched = true;
        } else if !c_art_norm.is_empty()
            && (c_art_norm.contains(&t_art_norm)
                || t_art_norm.contains(&c_art_norm)
                || (!t_primary.is_empty() && (c_art_norm.contains(&t_primary) || t_primary.contains(&c_art_norm))))
        {
            score += 32;
            artist_matched = true;
        } else {
            score -= 45;
        }
    }

    if target_duration > 10.0 && cand.duration > 10.0 {
        let diff = (cand.duration - target_duration).abs();
        if diff <= 3.0 {
            score += 25;
        } else if diff <= 8.0 {
            score += 15;
        } else if diff <= 15.0 {
            score += 5;
        } else if diff > 30.0 {
            score -= 35;
        } else {
            score -= 12;
        }
    }

    let t_alb = normalize_match_str(target_album);
    let c_alb = normalize_match_str(&cand.album_name);
    if !t_alb.is_empty() && !c_alb.is_empty() && (c_alb == t_alb || c_alb.contains(&t_alb) || t_alb.contains(&c_alb)) {
        score += 12;
    }

    if cand.synced {
        score += 10;
    }

    if !t_art_norm.is_empty() && !artist_matched {
        let dur_close = target_duration > 10.0 && cand.duration > 10.0 && (cand.duration - target_duration).abs() <= 4.0;
        if !(title_exact && dur_close) {
            return -50;
        }
    }

    score
}

pub(super) fn score_lyrics_candidate_bilingual(
    cand: &LyricCandidate,
    titles: &[String],
    artists: &[String],
    albums: &[String],
    target_duration: f64,
) -> i32 {
    let mut best = i32::MIN;
    for t in titles {
        if t.is_empty() {
            continue;
        }
        for a in artists {
            for alb in albums {
                let sc = score_lyrics_candidate(cand, t, a, alb, target_duration);
                if sc > best {
                    best = sc;
                }
            }
        }
    }
    best
}

pub fn parse_lrc(lrc_text: &str) -> Vec<ParsedLyricLine> {
    let mut result = Vec::new();
    for line in lrc_text.lines() {
        let mut times = Vec::new();
        let mut rest = line.trim();
        while rest.starts_with('[') {
            let Some(close) = rest.find(']') else { break };
            let inner = &rest[1..close];
            if let Some(colon) = inner.find(':') {
                let min_str = &inner[..colon];
                let sec_full = &inner[colon + 1..];
                if let (Ok(min), Some((sec_s, frac_s))) = (
                    min_str.parse::<u32>(),
                    sec_full.split_once('.').or(Some((sec_full, ""))),
                ) {
                    if let Ok(sec) = sec_s.parse::<u32>() {
                        let frac = if frac_s.is_empty() {
                            0.0
                        } else {
                            format!("0.{}", frac_s).parse::<f64>().unwrap_or(0.0)
                        };
                        times.push(min as f64 * 60.0 + sec as f64 + frac);
                        rest = rest[close + 1..].trim_start();
                        continue;
                    }
                }
            }
            break;
        }
        let text = rest.trim();
        if !times.is_empty() && !text.is_empty() {
            for t in times {
                result.push(ParsedLyricLine {
                    time: t,
                    text: text.to_string(),
                });
            }
        }
    }
    result.sort_by(|a, b| a.time.partial_cmp(&b.time).unwrap_or(std::cmp::Ordering::Equal));
    result
}

pub(super) fn has_lrc_timestamps(text: &str) -> bool {
    !parse_lrc(text).is_empty()
}

pub(super) fn extract_kkbox_lyrics_from_html(html: &str) -> Option<String> {
    // 1. JSON-LD <script type="application/ld+json">
    let mut rest = html;
    while let Some(pos) = rest.find("application/ld+json") {
        let after = &rest[pos..];
        if let Some(gt) = after.find('>') {
            let body_start = &after[gt + 1..];
            if let Some(end) = body_start.find("</script>") {
                let json_str = &body_start[..end];
                if let Ok(obj) = serde_json::from_str::<serde_json::Value>(json_str) {
                    let raw = obj
                        .pointer("/lyrics/text")
                        .or_else(|| obj.pointer("/recordingOf/lyrics/text"))
                        .and_then(|v| v.as_str());
                    if let Some(r) = raw {
                        let cleaned = strip_html_tags(r);
                        if cleaned.chars().count() > 15 {
                            return Some(cleaned);
                        }
                    }
                }
                rest = &body_start[end + 9..];
                continue;
            }
        }
        break;
    }

    // 2. Classic KKBOX container class="lyrics"
    if let Some(idx) = html.find("class=\"lyrics\"").or_else(|| html.find("class='lyrics'")) {
        let sub = &html[idx..];
        if let Some(gt) = sub.find('>') {
            let inner = &sub[gt + 1..];
            if let Some(end) = inner.find("</div>").or_else(|| inner.find("</p>")) {
                let cleaned = strip_html_tags(&inner[..end]);
                if cleaned.chars().count() > 15
                    && !cleaned.contains("目前沒有歌詞")
                    && !cleaned.contains("暫無歌詞")
                    && !cleaned.to_lowercase().contains("no lyrics")
                {
                    return Some(cleaned);
                }
            }
        }
    }
    None
}

pub(super) fn make_lyrics_resp(source: &str, synced: Option<String>, plain: Option<String>) -> LyricsLookupResponse {
    let lines = synced.as_deref().map(parse_lrc).unwrap_or_default();
    LyricsLookupResponse {
        source: source.to_string(),
        synced,
        plain,
        lines,
    }
}

#[tauri::command]
pub async fn metadata_fetch_lyrics(req: LyricsLookupRequest) -> Result<Option<LyricsLookupResponse>, String> {
    let title_raw = req.title.trim();
    if title_raw.is_empty() {
        return Ok(None);
    }

    // 1 & 2. Local .lrc sidecar & embedded audio file lyrics tag
    if let Some(ref fp) = req.file_path {
        if !fp.trim().is_empty() {
            if let Ok(Some(local)) = crate::commands::library::library_read_track_lyrics(fp.clone()).await {
                let source = local.get("source").and_then(|v| v.as_str()).unwrap_or("本機歌詞");
                let synced = local.get("synced").and_then(|v| v.as_str()).map(|s| s.to_string());
                let plain = local.get("plain").and_then(|v| v.as_str()).map(|s| s.to_string());
                if synced.is_some() || plain.is_some() {
                    return Ok(Some(make_lyrics_resp(source, synced, plain)));
                }
            }
        }
    }

    let clean_title = clean_title_for_lyrics(title_raw);
    let clean_art = clean_artist_for_lyrics(&req.artist);
    let clean_alb = strip_edition_parens(&req.album).trim().to_string();
    let dur_rounded = if req.duration.is_finite() && req.duration > 0.0 {
        req.duration.round()
    } else {
        0.0
    };

    let cjk = has_cjk(&format!("{} {} {}", clean_title, clean_art, clean_alb));
    let (simp_title, simp_art, simp_alb) = if cjk {
        tokio::join!(
            to_simplified_for_search(&clean_title),
            async {
                if clean_art.is_empty() {
                    String::new()
                } else {
                    to_simplified_for_search(&clean_art).await
                }
            },
            async {
                if clean_alb.is_empty() {
                    String::new()
                } else {
                    to_simplified_for_search(&clean_alb).await
                }
            }
        )
    } else {
        (clean_title.clone(), clean_art.clone(), clean_alb.clone())
    };

    let mut titles = vec![clean_title.clone()];
    if simp_title != clean_title && !simp_title.is_empty() {
        titles.push(simp_title.clone());
    }
    let mut artists = Vec::new();
    if !clean_art.is_empty() {
        artists.push(clean_art.clone());
    }
    if simp_art != clean_art && !simp_art.is_empty() {
        artists.push(simp_art.clone());
    }
    if artists.is_empty() {
        artists.push(String::new());
    }
    let mut albums = Vec::new();
    if !clean_alb.is_empty() {
        albums.push(clean_alb.clone());
    }
    if simp_alb != clean_alb && !simp_alb.is_empty() {
        albums.push(simp_alb.clone());
    }
    if albums.is_empty() {
        albums.push(String::new());
    }

    let client = shared_http_client();

    // 4. KKBOX Web Lyrics (when kkbox_id / kkbox_web_url is supplied or found via KKBOX Open API)
    let mut kkbox_url = req
        .kkbox_web_url
        .as_deref()
        .filter(|u| u.contains("kkbox.com"))
        .map(|s| s.to_string());
    if kkbox_url.is_none() {
        if let Some(kid) = req.kkbox_id.as_deref().filter(|s| !s.trim().is_empty()) {
            kkbox_url = Some(format!("https://www.kkbox.com/tw/tc/song/{}", urlencoding::encode(kid)));
        } else {
            let q = format!("{}{}", clean_title, if clean_art.is_empty() { String::new() } else { format!(" {}", clean_art) });
            if let Ok(k_json) = crate::commands::kkbox::kkbox_api(
                format!("/search?q={}&type=track&territory=TW&limit=10", urlencoding::encode(&q)),
                Some("TW".to_string()),
            )
            .await
            {
                if let Some(items) = k_json.pointer("/tracks/data").and_then(|v| v.as_array()) {
                    let mut best_url: Option<String> = None;
                    let mut best_sc = i32::MIN;
                    for kt in items {
                        let cand = LyricCandidate {
                            track_name: kt.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            artist_name: kt.pointer("/album/artist/name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            album_name: kt.pointer("/album/name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            duration: kt.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0,
                            synced: false,
                        };
                        let sc = score_lyrics_candidate_bilingual(&cand, &titles, &artists, &albums, dur_rounded);
                        if sc > best_sc {
                            best_sc = sc;
                            let id_opt = kt.get("id").and_then(|v| v.as_str());
                            let url_opt = kt.get("url").and_then(|v| v.as_str());
                            best_url = url_opt
                                .map(|s| s.to_string())
                                .or_else(|| id_opt.map(|id| format!("https://www.kkbox.com/tw/tc/song/{}", urlencoding::encode(id))));
                        }
                    }
                    if best_sc >= 58 {
                        kkbox_url = best_url;
                    }
                }
            }
        }
    }
    if let Some(url) = kkbox_url {
        if let Ok(resp) = client
            .get(&url)
            .timeout(std::time::Duration::from_secs(6))
            .header("Accept-Language", "zh-TW,zh;q=0.9")
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(html) = resp.text().await {
                    if let Some(extracted) = extract_kkbox_lyrics_from_html(&html) {
                        let synced = if has_lrc_timestamps(&extracted) { Some(extracted.clone()) } else { None };
                        return Ok(Some(make_lyrics_resp("KKBOX 線上歌詞", synced, Some(extracted))));
                    }
                }
            }
        }
    }

    let lrclib_ua = concat!("rooPlayer/", env!("CARGO_PKG_VERSION"), " (https://github.com/tzungli/roop2)");
    let variant_pairs: Vec<(&str, &str, &str)> = if simp_title != clean_title || simp_art != clean_art {
        vec![(&clean_title, &clean_art, &clean_alb), (&simp_title, &simp_art, &simp_alb)]
    } else {
        vec![(&clean_title, &clean_art, &clean_alb)]
    };

    // 5a. LRCLIB Exact Match
    if !clean_art.is_empty() && dur_rounded > 0.0 {
        for (tq, aq, albq) in &variant_pairs {
            let mut url = format!(
                "https://lrclib.net/api/get?track_name={}&artist_name={}&duration={}",
                urlencoding::encode(tq),
                urlencoding::encode(aq),
                dur_rounded as u64
            );
            if !albq.is_empty() {
                url.push_str(&format!("&album_name={}", urlencoding::encode(albq)));
            }
            if let Ok(resp) = client
                .get(&url)
                .timeout(std::time::Duration::from_secs(6))
                .header("User-Agent", lrclib_ua)
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(hit) = resp.json::<serde_json::Value>().await {
                        if !hit.get("instrumental").and_then(|v| v.as_bool()).unwrap_or(false) {
                            let synced = hit.get("syncedLyrics").and_then(|v| v.as_str()).map(|s| s.to_string()).filter(|s| !s.trim().is_empty());
                            let plain = hit.get("plainLyrics").and_then(|v| v.as_str()).map(|s| s.to_string()).filter(|s| !s.trim().is_empty());
                            if synced.is_some() || plain.is_some() {
                                return Ok(Some(make_lyrics_resp("LRCLIB 精準比對", synced, plain)));
                            }
                        }
                    }
                }
            }
        }
    }

    let pick_best_lrclib = |hits: &[serde_json::Value]| -> Option<(Option<String>, Option<String>)> {
        let mut best_sc = i32::MIN;
        let mut best: Option<(Option<String>, Option<String>)> = None;
        for h in hits {
            let synced = h.get("syncedLyrics").and_then(|v| v.as_str()).map(|s| s.to_string()).filter(|s| !s.trim().is_empty());
            let plain = h.get("plainLyrics").and_then(|v| v.as_str()).map(|s| s.to_string()).filter(|s| !s.trim().is_empty());
            if synced.is_none() && plain.is_none() {
                continue;
            }
            let cand = LyricCandidate {
                track_name: h.get("trackName").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                artist_name: h.get("artistName").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                album_name: h.get("albumName").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                duration: h.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0),
                synced: synced.is_some(),
            };
            let sc = score_lyrics_candidate_bilingual(&cand, &titles, &artists, &albums, dur_rounded);
            if sc > best_sc {
                best_sc = sc;
                best = Some((synced, plain));
            }
        }
        if best_sc >= 55 { best } else { None }
    };

    // 5b & 5c. LRCLIB Structured Search & Free-Text Search
    for (tq, aq, albq) in &variant_pairs {
        let mut url = format!("https://lrclib.net/api/search?track_name={}", urlencoding::encode(tq));
        if !aq.is_empty() {
            url.push_str(&format!("&artist_name={}", urlencoding::encode(aq)));
        }
        if !albq.is_empty() {
            url.push_str(&format!("&album_name={}", urlencoding::encode(albq)));
        }
        if let Ok(resp) = client.get(&url).timeout(std::time::Duration::from_secs(6)).header("User-Agent", lrclib_ua).send().await {
            if resp.status().is_success() {
                if let Ok(hits) = resp.json::<Vec<serde_json::Value>>().await {
                    if let Some((synced, plain)) = pick_best_lrclib(&hits) {
                        return Ok(Some(make_lyrics_resp("LRCLIB 線上音樂資料庫", synced, plain)));
                    }
                }
            }
        }
    }

    for (tq, aq, _) in &variant_pairs {
        let q = if aq.is_empty() { tq.to_string() } else { format!("{} {}", aq, tq) };
        let url = format!("https://lrclib.net/api/search?q={}", urlencoding::encode(&q));
        if let Ok(resp) = client.get(&url).timeout(std::time::Duration::from_secs(6)).header("User-Agent", lrclib_ua).send().await {
            if resp.status().is_success() {
                if let Ok(hits) = resp.json::<Vec<serde_json::Value>>().await {
                    if let Some((synced, plain)) = pick_best_lrclib(&hits) {
                        return Ok(Some(make_lyrics_resp("LRCLIB 線上音樂資料庫", synced, plain)));
                    }
                }
            }
        }
    }

    let zh_query = if simp_art.is_empty() {
        simp_title.clone()
    } else {
        format!("{} {}", simp_title, simp_art)
    };

    // 6. NetEase Cloud Music Lyric API
    let ne_search_url = format!(
        "https://music.163.com/api/search/get/web?s={}&type=1&offset=0&limit=8",
        urlencoding::encode(&zh_query)
    );
    if let Some(s_json) = fetch_netease_json(&client, &ne_search_url).await {
        if let Some(songs) = s_json.pointer("/result/songs").and_then(|v| v.as_array()) {
            let mut best_id: Option<i64> = None;
            let mut best_sc = i32::MIN;
            for s in songs {
                let artists_joined = s
                    .get("artists")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|a| a.get("name").and_then(|n| n.as_str()))
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let cand = LyricCandidate {
                    track_name: s.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    artist_name: artists_joined,
                    album_name: s.pointer("/album/name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                    duration: s.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0) / 1000.0,
                    synced: true,
                };
                let sc = score_lyrics_candidate_bilingual(&cand, &titles, &artists, &albums, dur_rounded);
                if sc > best_sc {
                    best_sc = sc;
                    best_id = s.get("id").and_then(|v| v.as_i64());
                }
            }
            if best_sc >= 55 {
                if let Some(id) = best_id {
                    let lrc_url = format!(
                        "https://music.163.com/api/song/lyric?os=pc&id={}&lv=-1&kv=-1&tv=-1",
                        id
                    );
                    if let Some(l_json) = fetch_netease_json(&client, &lrc_url).await {
                        if let Some(raw) = l_json.pointer("/lrc/lyric").and_then(|v| v.as_str()) {
                            let trimmed = raw.trim();
                            if !trimmed.is_empty()
                                && !trimmed.contains("纯音乐，请欣赏")
                                && !trimmed.contains("純音樂，請欣賞")
                            {
                                let synced = if has_lrc_timestamps(trimmed) {
                                    Some(trimmed.to_string())
                                } else {
                                    None
                                };
                                return Ok(Some(make_lyrics_resp(
                                    "網易雲音樂歌詞庫",
                                    synced,
                                    Some(trimmed.to_string()),
                                )));
                            }
                        }
                    }
                }
            }
        }
    }

    // 7. QQ Music Lyric API
    if let Ok(q_resp) = client
        .get(&format!(
            "https://c.y.qq.com/soso/fcgi-bin/client_search_cp?w={}&p=1&n=8&format=json&cr=1&g_tk=5381",
            urlencoding::encode(&zh_query)
        ))
        .timeout(std::time::Duration::from_secs(6))
        .header("Referer", "https://y.qq.com/")
        .header("Origin", "https://y.qq.com")
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
        .send()
        .await
    {
        if q_resp.status().is_success() {
            if let Ok(q_json) = q_resp.json::<serde_json::Value>().await {
                if let Some(songs) = q_json.pointer("/data/song/list").and_then(|v| v.as_array()) {
                    let mut best_mid: Option<String> = None;
                    let mut best_sc = i32::MIN;
                    for s in songs {
                        let singers = s
                            .get("singer")
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|a| a.get("name").and_then(|n| n.as_str()))
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            })
                            .unwrap_or_default();
                        let cand = LyricCandidate {
                            track_name: s.get("songname").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            artist_name: singers,
                            album_name: s.get("albumname").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            duration: s.get("interval").and_then(|v| v.as_f64()).unwrap_or(0.0),
                            synced: true,
                        };
                        let sc = score_lyrics_candidate_bilingual(&cand, &titles, &artists, &albums, dur_rounded);
                        if sc > best_sc {
                            best_sc = sc;
                            best_mid = s.get("songmid").and_then(|v| v.as_str()).map(|m| m.to_string());
                        }
                    }
                    if best_sc >= 55 {
                        if let Some(mid) = best_mid {
                            if let Ok(ql_resp) = client
                                .get(&format!(
                                    "https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={}&format=json&g_tk=5381&nobase64=1",
                                    urlencoding::encode(&mid)
                                ))
                                .timeout(std::time::Duration::from_secs(6))
                                .header("Referer", "https://y.qq.com/")
                                .header("Origin", "https://y.qq.com")
                                .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
                                .send()
                                .await
                            {
                                if let Ok(ql_json) = ql_resp.json::<serde_json::Value>().await {
                                    let raw0 = ql_json.get("lyric").and_then(|v| v.as_str()).unwrap_or("");
                                    let decoded = if !raw0.is_empty() && !raw0.contains('[') {
                                        decode_base64_utf8(raw0)
                                    } else {
                                        raw0.to_string()
                                    };
                                    let raw = decode_html_entities(&decoded).trim().to_string();
                                    if raw.chars().count() > 10 && !raw.contains("此歌曲为没有填词的纯音乐") {
                                        let synced = if has_lrc_timestamps(&raw) { Some(raw.clone()) } else { None };
                                        return Ok(Some(make_lyrics_resp("QQ 音樂歌詞庫", synced, Some(raw))));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 8. KuGou Music Lyric API
    if let Ok(kg_resp) = client
        .get(&format!(
            "http://mobilecdn.kugou.com/api/v3/search/song?format=json&keyword={}&page=1&pagesize=8&showtype=1",
            urlencoding::encode(&zh_query)
        ))
        .timeout(std::time::Duration::from_secs(6))
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
        .send()
        .await
    {
        if kg_resp.status().is_success() {
            if let Ok(kg_json) = kg_resp.json::<serde_json::Value>().await {
                if let Some(songs) = kg_json.pointer("/data/info").and_then(|v| v.as_array()) {
                    let mut best_hash: Option<String> = None;
                    let mut best_dur = dur_rounded;
                    let mut best_sc = i32::MIN;
                    for s in songs {
                        let d = s.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let cand = LyricCandidate {
                            track_name: s.get("songname").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            artist_name: s.get("singername").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            album_name: s.get("album_name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            duration: d,
                            synced: true,
                        };
                        let sc = score_lyrics_candidate_bilingual(&cand, &titles, &artists, &albums, dur_rounded);
                        if sc > best_sc {
                            best_sc = sc;
                            best_hash = s.get("hash").and_then(|v| v.as_str()).map(|h| h.to_string());
                            if d > 0.0 {
                                best_dur = d;
                            }
                        }
                    }
                    if best_sc >= 55 {
                        if let Some(hash) = best_hash {
                            let dur_ms = (best_dur * 1000.0).round() as u64;
                            if let Ok(krc_resp) = client
                                .get(&format!(
                                    "http://krcs.kugou.com/search?ver=1&man=yes&client=mobi&keyword={}&duration={}&hash={}",
                                    urlencoding::encode(&zh_query),
                                    dur_ms,
                                    urlencoding::encode(&hash)
                                ))
                                .timeout(std::time::Duration::from_secs(6))
                                .send()
                                .await
                            {
                                if let Ok(krc_json) = krc_resp.json::<serde_json::Value>().await {
                                    if let Some(cand0) = krc_json.get("candidates").and_then(|v| v.as_array()).and_then(|a| a.first()) {
                                        let id = cand0.get("id").and_then(|v| v.as_str()).unwrap_or("");
                                        let key = cand0.get("accesskey").and_then(|v| v.as_str()).unwrap_or("");
                                        if !id.is_empty() && !key.is_empty() {
                                            if let Ok(dl_resp) = client
                                                .get(&format!(
                                                    "http://lyrics.kugou.com/download?ver=1&client=pc&id={}&accesskey={}&fmt=lrc&charset=utf8",
                                                    urlencoding::encode(id),
                                                    urlencoding::encode(key)
                                                ))
                                                .timeout(std::time::Duration::from_secs(6))
                                                .send()
                                                .await
                                            {
                                                if let Ok(dl_json) = dl_resp.json::<serde_json::Value>().await {
                                                    let b64 = dl_json.get("content").and_then(|v| v.as_str()).unwrap_or("");
                                                    let raw = decode_base64_utf8(b64).trim().to_string();
                                                    if raw.chars().count() > 10 {
                                                        let synced = if has_lrc_timestamps(&raw) { Some(raw.clone()) } else { None };
                                                        return Ok(Some(make_lyrics_resp("酷狗音樂歌詞庫", synced, Some(raw))));
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(None)
}

