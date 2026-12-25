use super::lyrics_search::{find_online, match_key};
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
    pub genre: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ParsedLyricLine {
    pub time: f64,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricsLookupResponse {
    pub source: String,
    pub synced: Option<String>,
    pub plain: Option<String>,
    pub lines: Vec<ParsedLyricLine>,
    /// A source lists this recording as having no words.
    #[serde(default)]
    pub instrumental: bool,
    /// The entry the lyrics were taken from, for checking matches.
    #[serde(default)]
    pub matched: String,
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

pub(super) fn make_lyrics_resp(source: &str, synced: Option<String>, plain: Option<String>) -> LyricsLookupResponse {
    let lines = synced.as_deref().map(parse_lrc).unwrap_or_default();
    LyricsLookupResponse { source: source.to_string(), synced, plain, lines, instrumental: false, matched: String::new() }
}

/// How long a result is reused. Plain text is looked up again sooner, because a synced version
/// may have been added since, and songs without a result sooner still.
fn keep_days(found: Option<&LyricsLookupResponse>) -> i64 {
    match found {
        Some(l) if l.synced.is_some() || l.instrumental => 180,
        Some(_) => 21,
        None => 7,
    }
}

const CACHE_NAMESPACE: &str = "lyrics_v1";

#[derive(Serialize, Deserialize)]
struct CachedLyrics {
    found: Option<LyricsLookupResponse>,
}

#[tauri::command]
pub async fn metadata_fetch_lyrics(
    state: tauri::State<'_, crate::commands::library::LibraryState>,
    req: LyricsLookupRequest,
) -> Result<Option<LyricsLookupResponse>, String> {
    if req.title.trim().is_empty() {
        return Ok(None);
    }

    // 1 & 2. Local .lrc sidecar & embedded audio file lyrics tag
    if let Some(fp) = req.file_path.as_ref().filter(|p| !p.trim().is_empty()) {
        if let Ok(Some(local)) = crate::commands::library::library_read_track_lyrics(fp.clone()).await {
            let text = |k: &str| local.get(k).and_then(|v| v.as_str()).map(str::to_string);
            let (synced, plain) = (text("synced"), text("plain"));
            if synced.is_some() || plain.is_some() {
                return Ok(Some(make_lyrics_resp(&text("source").unwrap_or_else(|| "本機歌詞".into()), synced, plain)));
            }
        }
    }

    // 3. Earlier result, kept in the library database's general-purpose cache table
    let key = format!("{}|{}|{}", match_key(&req.title), match_key(&req.artist), req.duration.max(0.0).round());
    let now_ms = limiter_now_ms() as i64;
    let (db, cache_key) = (state.db.clone(), key.clone());
    let cached = tokio::task::spawn_blocking(move || db.kv_cache_get_with_time(CACHE_NAMESPACE, &cache_key))
        .await
        .ok()
        .and_then(Result::ok)
        .flatten();
    if let Some((json, saved_ms)) = cached {
        if let Ok(entry) = serde_json::from_str::<CachedLyrics>(&json) {
            if now_ms - saved_ms < keep_days(entry.found.as_ref()) * 86_400_000 {
                return Ok(entry.found);
            }
        }
    }

    // 4. Online sources
    let outcome = about(Topic::Lyrics, find_online(&req)).await;
    // A miss is only remembered when every source gave an answer.
    if outcome.found.is_some() || outcome.complete {
        let entry = CachedLyrics { found: outcome.found };
        if let Ok(json) = serde_json::to_string(&entry) {
            let db = state.db.clone();
            let _ = tokio::task::spawn_blocking(move || db.kv_cache_set(CACHE_NAMESPACE, &key, &json, now_ms)).await;
        }
        return Ok(entry.found);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the real lookup over a list of songs, to compare the hit rate before and after a
    /// change: `ROO_LYRICS_SAMPLE=<json> ROO_LYRICS_OUT=<json> cargo test lyrics_survey -- --ignored`
    #[tokio::test]
    #[ignore]
    async fn lyrics_survey() {
        let sample = std::fs::read_to_string(std::env::var("ROO_LYRICS_SAMPLE").unwrap()).unwrap();
        let songs: Vec<serde_json::Value> = serde_json::from_str(&sample).unwrap();
        let mut out = Vec::new();
        for song in songs {
            let text = |k: &str| song.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
            let req = LyricsLookupRequest {
                title: text("title"),
                artist: text("artist"),
                album: text("album"),
                duration: song.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0),
                file_path: None,
                genre: text("genre"),
            };
            let busy = || LRCLIB_LIMITER.cooldown_remaining_ms().max(KUGOU_LIMITER.cooldown_remaining_ms());
            let mut result = None;
            for _ in 0..3 {
                tokio::time::sleep(std::time::Duration::from_millis(busy())).await;
                let started = std::time::Instant::now();
                let o = find_online(&req).await;
                result = Some(serde_json::json!({
                    "song": song, "seconds": started.elapsed().as_secs_f64(), "found": o.found,
                    "complete": busy() == 0, "requests": o.requests,
                }));
                if busy() == 0 {
                    break;
                }
            }
            out.push(result.unwrap());
            std::fs::write(std::env::var("ROO_LYRICS_OUT").unwrap(), serde_json::to_string(&out).unwrap()).unwrap();
        }
    }
}
