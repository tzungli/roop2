//! Podcast Directory, RSS Parser, OPML Import/Export & Offline Download Manager (`podcast`)
//!
//! Pure-Rust, zero-external-dependency implementation:
//! - Apple iTunes Search API & Apple Podcasts Top Charts (TW / US / JP, no API key required)
//! - RSS 2.0 / iTunes XML feed parser with CDATA, HTML entity decoding & duration parsing
//! - OPML 1.0 / 2.0 import & export via native file dialog (`rfd`)
//! - Atomic offline episode downloader with live progress events (`podcast:downloadProgress`)

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;
use crate::commands::file_dialog::file_dialog;
use crate::commands::metadata::{HostError, ITUNES_LIMITER};
use tauri::{AppHandle, Emitter};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PodcastShow {
    pub id: String,
    pub title: String,
    pub author: String,
    pub feed_url: String,
    pub artwork_url: String,
    pub genre: String,
    pub country: String,
    pub description: String,
    pub track_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PodcastEpisode {
    pub id: String,
    pub title: String,
    pub audio_url: String,
    pub mime_type: String,
    pub pub_date: String,
    pub duration_secs: u64,
    pub description: String,
    pub artwork_url: String,
    pub file_size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PodcastFeedResult {
    pub title: String,
    pub author: String,
    pub description: String,
    pub artwork_url: String,
    pub feed_url: String,
    pub episodes: Vec<PodcastEpisode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpmlFeedEntry {
    pub title: String,
    pub feed_url: String,
    pub html_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PodcastDownloadInfo {
    pub episode_key: String,
    pub file_path: String,
    pub file_size: u64,
}

fn podcast_downloads_dir() -> Result<PathBuf, String> {
    let base = dirs::data_local_dir()
        .or_else(dirs::data_dir)
        .ok_or_else(|| "無法取得本機資料目錄".to_string())?;
    let dir = base.join("rooPlayer").join("podcasts");
    fs::create_dir_all(&dir).map_err(|e| format!("無法建立 Podcast 下載目錄: {}", e))?;
    Ok(dir)
}

fn podcast_downloads_index_path() -> Result<PathBuf, String> {
    Ok(podcast_downloads_dir()?.join("index.json"))
}

fn load_downloads_index() -> HashMap<String, PodcastDownloadInfo> {
    let Ok(path) = podcast_downloads_index_path() else {
        return HashMap::new();
    };
    let Ok(raw) = fs::read_to_string(&path) else {
        return HashMap::new();
    };
    let mut map: HashMap<String, PodcastDownloadInfo> =
        serde_json::from_str(&raw).unwrap_or_default();
    // Prune entries whose files were manually deleted
    map.retain(|_, info| std::path::Path::new(&info.file_path).exists());
    map
}

pub(super) fn downloaded_episode(episode_key: &str) -> Option<PathBuf> {
    load_downloads_index().remove(episode_key).map(|info| PathBuf::from(info.file_path))
}

fn save_downloads_index(map: &HashMap<String, PodcastDownloadInfo>) {
    if let Ok(path) = podcast_downloads_index_path() {
        if let Ok(json) = serde_json::to_string_pretty(map) {
            let _ = fs::write(path, json);
        }
    }
}

fn hash_key(s: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(s.as_bytes());
    let digest = hasher.finalize();
    digest[..12]
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect::<String>()
}

fn guess_audio_ext(url: &str, mime: &str) -> &'static str {
    let m = mime.to_ascii_lowercase();
    if m.contains("mp4") || m.contains("m4a") || m.contains("aac") {
        return "m4a";
    }
    if m.contains("ogg") || m.contains("opus") {
        return "ogg";
    }
    if m.contains("wav") {
        return "wav";
    }
    if m.contains("flac") {
        return "flac";
    }
    let clean_u = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    if clean_u.ends_with(".m4a") || clean_u.ends_with(".mp4") || clean_u.ends_with(".aac") {
        "m4a"
    } else if clean_u.ends_with(".ogg") || clean_u.ends_with(".opus") {
        "ogg"
    } else if clean_u.ends_with(".wav") {
        "wav"
    } else if clean_u.ends_with(".flac") {
        "flac"
    } else {
        "mp3"
    }
}

fn build_http_client(timeout_secs: u64) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .redirect(reqwest::redirect::Policy::limited(10))
        .user_agent(concat!("rooPlayer/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

// ============================================================================
// Pure-Rust XML / RSS / OPML Parser Helpers
// ============================================================================

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            if semi <= 10 {
                let ent = &after[..semi];
                let decoded = match ent {
                    "amp" => Some("&".to_string()),
                    "lt" => Some("<".to_string()),
                    "gt" => Some(">".to_string()),
                    "quot" => Some("\"".to_string()),
                    "apos" | "#39" | "#x27" => Some("'".to_string()),
                    "nbsp" | "#160" => Some(" ".to_string()),
                    _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                        u32::from_str_radix(&ent[2..], 16)
                            .ok()
                            .and_then(char::from_u32)
                            .map(|c| c.to_string())
                    }
                    _ if ent.starts_with('#') => ent[1..]
                        .parse::<u32>()
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string()),
                    _ => None,
                };
                if let Some(d) = decoded {
                    out.push_str(&d);
                    rest = &after[semi + 1..];
                    continue;
                }
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn strip_cdata(s: &str) -> &str {
    let t = s.trim();
    if let Some(inner) = t.strip_prefix("<![CDATA[") {
        if let Some(end) = inner.rfind("]]>") {
            return &inner[..end];
        }
    }
    t
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    let mut tag_buf = String::new();
    for ch in input.chars() {
        if ch == '<' {
            in_tag = true;
            tag_buf.clear();
        } else if ch == '>' && in_tag {
            in_tag = false;
            let tl = tag_buf.trim().to_ascii_lowercase();
            if tl == "br"
                || tl == "br/"
                || tl == "br /"
                || tl == "/p"
                || tl == "/div"
                || tl == "/li"
            {
                out.push('\n');
            }
        } else if in_tag {
            if tag_buf.len() < 16 {
                tag_buf.push(ch);
            }
        } else {
            out.push(ch);
        }
    }
    // Collapse excessive blank lines
    let mut cleaned = String::with_capacity(out.len());
    let mut nl_run = 0;
    for ch in out.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            nl_run += 1;
            if nl_run <= 2 {
                cleaned.push('\n');
            }
        } else {
            nl_run = 0;
            cleaned.push(ch);
        }
    }
    cleaned.trim().to_string()
}

/// Extract inner text of the first `<tag ...>...</tag>` (case-insensitive tag match).
fn extract_tag_text(xml: &str, tag: &str) -> Option<String> {
    let lower = xml.to_ascii_lowercase();
    let open_pat = format!("<{}", tag.to_ascii_lowercase());
    let close_pat = format!("</{}>", tag.to_ascii_lowercase());
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find(&open_pat) {
        let pos = search_from + rel;
        let after_name = pos + open_pat.len();
        let next_ch = xml.as_bytes().get(after_name).copied().unwrap_or(b' ');
        if next_ch != b'>' && !next_ch.is_ascii_whitespace() && next_ch != b'/' {
            search_from = after_name;
            continue;
        }
        let open_end_rel = xml[after_name..].find('>')?;
        let open_end = after_name + open_end_rel;
        if xml.as_bytes().get(open_end.saturating_sub(1)) == Some(&b'/') {
            return None; // self-closing
        }
        let content_start = open_end + 1;
        let close_rel = lower[content_start..].find(&close_pat)?;
        let raw = &xml[content_start..content_start + close_rel];
        let inner = strip_cdata(raw);
        return Some(decode_xml_entities(inner).trim().to_string());
    }
    None
}

/// Extract attribute value from an XML opening tag string (e.g., `url="..."` or `href='...'`).
fn extract_attr(tag_str: &str, attr_name: &str) -> Option<String> {
    let lower = tag_str.to_ascii_lowercase();
    let pat = attr_name.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find(&pat) {
        let start = pos + rel;
        if start > 0 {
            let prev = tag_str.as_bytes()[start - 1];
            if !prev.is_ascii_whitespace() && prev != b'<' {
                pos = start + pat.len();
                continue;
            }
        }
        let after = &tag_str[start + pat.len()..];
        let trimmed = after.trim_start();
        if let Some(eq_rest) = trimmed.strip_prefix('=') {
            let val_part = eq_rest.trim_start();
            if let Some(q) = val_part.chars().next() {
                if q == '"' || q == '\'' {
                    if let Some(end_q) = val_part[1..].find(q) {
                        return Some(decode_xml_entities(&val_part[1..1 + end_q]).trim().to_string());
                    }
                }
            }
        }
        pos = start + pat.len();
    }
    None
}

/// Find first opening tag `<tag ...>` and return its full slice.
fn find_opening_tag<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let lower = xml.to_ascii_lowercase();
    let open_pat = format!("<{}", tag.to_ascii_lowercase());
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find(&open_pat) {
        let start = pos + rel;
        let after_name = start + open_pat.len();
        let next_ch = xml.as_bytes().get(after_name).copied().unwrap_or(b' ');
        if next_ch != b'>' && !next_ch.is_ascii_whitespace() && next_ch != b'/' {
            pos = after_name;
            continue;
        }
        let end_rel = xml[after_name..].find('>')?;
        return Some(&xml[start..=after_name + end_rel]);
    }
    None
}

pub(crate) fn parse_itunes_duration(raw: &str) -> u64 {
    let s = raw.trim();
    if s.is_empty() {
        return 0;
    }
    if let Ok(secs) = s.parse::<u64>() {
        return secs;
    }
    let parts: Vec<u64> = s
        .split(':')
        .filter_map(|p| p.trim().parse::<u64>().ok())
        .collect();
    match parts.as_slice() {
        [h, m, sec] => h * 3600 + m * 60 + sec,
        [m, sec] => m * 60 + sec,
        [sec] => *sec,
        _ => 0,
    }
}

pub(crate) fn parse_rss_feed(xml: &str, feed_url: &str) -> Result<PodcastFeedResult, String> {
    let lower = xml.to_ascii_lowercase();
    let first_item = lower.find("<item").unwrap_or(xml.len());
    let header_xml = &xml[..first_item];

    let title = extract_tag_text(header_xml, "title").unwrap_or_else(|| "Podcast".to_string());
    let author = extract_tag_text(header_xml, "itunes:author")
        .or_else(|| extract_tag_text(header_xml, "managingEditor"))
        .unwrap_or_default();
    let description = extract_tag_text(header_xml, "itunes:summary")
        .or_else(|| extract_tag_text(header_xml, "description"))
        .map(|s| strip_html_tags(&s))
        .unwrap_or_default();
    let artwork_url = find_opening_tag(header_xml, "itunes:image")
        .and_then(|t| extract_attr(t, "href"))
        .or_else(|| {
            extract_tag_text(header_xml, "image").and_then(|img| extract_tag_text(&img, "url"))
        })
        .unwrap_or_default();

    let mut episodes = Vec::new();
    let mut cursor = first_item;
    while cursor < xml.len() && episodes.len() < 200 {
        let Some(rel_start) = lower[cursor..].find("<item") else {
            break;
        };
        let item_start = cursor + rel_start;
        let after_tag = item_start + 5;
        let next_ch = xml.as_bytes().get(after_tag).copied().unwrap_or(b' ');
        if next_ch != b'>' && !next_ch.is_ascii_whitespace() {
            cursor = after_tag;
            continue;
        }
        let Some(rel_end) = lower[item_start..].find("</item>") else {
            break;
        };
        let item_end = item_start + rel_end + 7;
        let item_xml = &xml[item_start..item_end];
        cursor = item_end;

        let enclosure_tag = find_opening_tag(item_xml, "enclosure")
            .or_else(|| find_opening_tag(item_xml, "media:content"));
        let Some(enc) = enclosure_tag else {
            continue;
        };
        let Some(audio_url) = extract_attr(enc, "url") else {
            continue;
        };
        if !audio_url.starts_with("http://") && !audio_url.starts_with("https://") {
            continue;
        }
        let mime_type = extract_attr(enc, "type").unwrap_or_else(|| "audio/mpeg".to_string());
        let file_size = extract_attr(enc, "length")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);

        let ep_title = extract_tag_text(item_xml, "title").unwrap_or_else(|| "未命名單集".to_string());
        let ep_id = extract_tag_text(item_xml, "guid")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| audio_url.clone());
        let pub_date = extract_tag_text(item_xml, "pubDate").unwrap_or_default();
        let duration_secs = extract_tag_text(item_xml, "itunes:duration")
            .map(|s| parse_itunes_duration(&s))
            .unwrap_or(0);
        let ep_desc = extract_tag_text(item_xml, "content:encoded")
            .or_else(|| extract_tag_text(item_xml, "description"))
            .or_else(|| extract_tag_text(item_xml, "itunes:summary"))
            .map(|s| strip_html_tags(&s))
            .unwrap_or_default();
        let ep_art = find_opening_tag(item_xml, "itunes:image")
            .and_then(|t| extract_attr(t, "href"))
            .unwrap_or_else(|| artwork_url.clone());

        episodes.push(PodcastEpisode {
            id: ep_id,
            title: ep_title,
            audio_url,
            mime_type,
            pub_date,
            duration_secs,
            description: ep_desc,
            artwork_url: ep_art,
            file_size,
        });
    }

    Ok(PodcastFeedResult {
        title,
        author,
        description,
        artwork_url,
        feed_url: feed_url.to_string(),
        episodes,
    })
}

pub(crate) fn parse_opml(xml: &str) -> Vec<OpmlFeedEntry> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let lower = xml.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("<outline") {
        let start = pos + rel;
        let Some(end_rel) = xml[start..].find('>') else {
            break;
        };
        let tag_str = &xml[start..=start + end_rel];
        pos = start + end_rel + 1;

        let Some(feed_url) = extract_attr(tag_str, "xmlUrl") else {
            continue;
        };
        if !feed_url.starts_with("http://") && !feed_url.starts_with("https://") {
            continue;
        }
        if !seen.insert(feed_url.clone()) {
            continue;
        }
        let title = extract_attr(tag_str, "text")
            .or_else(|| extract_attr(tag_str, "title"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| feed_url.clone());
        let html_url = extract_attr(tag_str, "htmlUrl").unwrap_or_default();
        out.push(OpmlFeedEntry {
            title,
            feed_url,
            html_url,
        });
    }
    out
}

fn escape_xml_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub(crate) fn build_opml(entries: &[OpmlFeedEntry]) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<opml version=\"2.0\">\n  <head>\n    <title>rooPlayer Podcast Subscriptions</title>\n  </head>\n  <body>\n",
    );
    for e in entries {
        let t = escape_xml_attr(&e.title);
        let u = escape_xml_attr(&e.feed_url);
        let h = escape_xml_attr(&e.html_url);
        if h.is_empty() {
            xml.push_str(&format!(
                "    <outline type=\"rss\" text=\"{}\" title=\"{}\" xmlUrl=\"{}\" />\n",
                t, t, u
            ));
        } else {
            xml.push_str(&format!(
                "    <outline type=\"rss\" text=\"{}\" title=\"{}\" xmlUrl=\"{}\" htmlUrl=\"{}\" />\n",
                t, t, u, h
            ));
        }
    }
    xml.push_str("  </body>\n</opml>\n");
    xml
}

// ============================================================================
// Tauri Commands
// ============================================================================

async fn itunes_send(request: reqwest::RequestBuilder, failure: &str) -> Result<reqwest::Response, String> {
    ITUNES_LIMITER.send(request, false).await.map_err(|e| match e {
        HostError::Busy => format!("{failure}: iTunes 忙碌，請稍後再試"),
        HostError::Network => format!("{failure}: 無法連線"),
    })
}

#[tauri::command]
pub async fn podcast_search(
    query: String,
    country: Option<String>,
    limit: Option<u32>,
) -> Result<Vec<PodcastShow>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let cc = country
        .unwrap_or_else(|| "TW".to_string())
        .trim()
        .to_ascii_uppercase();
    let lim = limit.unwrap_or(30).clamp(1, 50);
    let url = format!(
        "https://itunes.apple.com/search?media=podcast&entity=podcast&country={}&limit={}&term={}",
        urlencoding::encode(&cc),
        lim,
        urlencoding::encode(q)
    );
    let client = build_http_client(10)?;
    let resp = itunes_send(client.get(&url), "搜尋 Podcast 失敗").await?;
    if !resp.status().is_success() {
        return Err(format!("iTunes API 回應錯誤: {}", resp.status()));
    }
    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("解析 Podcast 搜尋結果失敗: {}", e))?;
    let shows = json
        .get("results")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let feed_url = item
                .get("feedUrl")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if !feed_url.starts_with("http://") && !feed_url.starts_with("https://") {
                return None;
            }
            let title = item
                .get("collectionName")
                .or_else(|| item.get("trackName"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if title.is_empty() {
                return None;
            }
            Some(PodcastShow {
                id: item
                    .get("collectionId")
                    .and_then(|v| v.as_u64())
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| hash_key(&feed_url)),
                title,
                author: item
                    .get("artistName")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                feed_url,
                artwork_url: item
                    .get("artworkUrl600")
                    .or_else(|| item.get("artworkUrl100"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                genre: item
                    .get("primaryGenreName")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                country: cc.clone(),
                description: String::new(),
                track_count: item
                    .get("trackCount")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u32,
            })
        })
        .collect();
    Ok(shows)
}

#[tauri::command]
pub async fn podcast_top_charts(
    country: Option<String>,
    limit: Option<u32>,
) -> Result<Vec<PodcastShow>, String> {
    let cc = country
        .unwrap_or_else(|| "tw".to_string())
        .trim()
        .to_ascii_lowercase();
    let lim = limit.unwrap_or(30).clamp(1, 50);
    let chart_url = format!(
        "https://rss.applemarketingtools.com/api/v2/{}/podcasts/top/{}/podcasts.json",
        urlencoding::encode(&cc),
        lim
    );
    let client = build_http_client(10)?;
    let _online = crate::commands::net_activity::begin();
    let resp = client
        .get(&chart_url)
        .send()
        .await
        .map_err(|e| format!("無法取得 Podcast 排行榜: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("Apple Podcasts 排行榜回應錯誤: {}", resp.status()));
    }
    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("解析排行榜失敗: {}", e))?;
    let ids: Vec<String> = json
        .pointer("/feed/results")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|item| {
            item.get("id")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }

    // Batch-hydrate feedUrl & high-res artwork via iTunes Lookup API
    let lookup_url = format!(
        "https://itunes.apple.com/lookup?id={}&entity=podcast&country={}",
        ids.join(","),
        urlencoding::encode(&cc.to_ascii_uppercase())
    );
    let lookup_resp = itunes_send(client.get(&lookup_url), "取得 Podcast 訂閱網址失敗").await?;
    let lookup_json: serde_json::Value = lookup_resp
        .json()
        .await
        .map_err(|e| format!("解析 Podcast 詳情失敗: {}", e))?;

    let mut by_id: HashMap<String, PodcastShow> = HashMap::new();
    for item in lookup_json
        .get("results")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        let feed_url = item
            .get("feedUrl")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if !feed_url.starts_with("http://") && !feed_url.starts_with("https://") {
            continue;
        }
        let Some(cid) = item.get("collectionId").and_then(|v| v.as_u64()) else {
            continue;
        };
        let id_str = cid.to_string();
        let title = item
            .get("collectionName")
            .or_else(|| item.get("trackName"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if title.is_empty() {
            continue;
        }
        by_id.insert(
            id_str.clone(),
            PodcastShow {
                id: id_str,
                title,
                author: item
                    .get("artistName")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                feed_url,
                artwork_url: item
                    .get("artworkUrl600")
                    .or_else(|| item.get("artworkUrl100"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                genre: item
                    .get("primaryGenreName")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                country: cc.to_ascii_uppercase(),
                description: String::new(),
                track_count: item
                    .get("trackCount")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u32,
            },
        );
    }

    // Preserve chart ranking order
    let ordered: Vec<PodcastShow> = ids
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .collect();
    Ok(ordered)
}

#[tauri::command]
pub async fn podcast_fetch_feed(feed_url: String) -> Result<PodcastFeedResult, String> {
    let url = feed_url.trim().to_string();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err("僅支援 http:// 或 https:// RSS 網址".to_string());
    }
    let _online = crate::commands::net_activity::begin_for(&url);
    let client = build_http_client(15)?;
    let resp = client
        .get(&url)
        .header("Accept", "application/rss+xml, application/xml, text/xml, */*")
        .send()
        .await
        .map_err(|e| format!("無法讀取 RSS 訂閱源: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("RSS 伺服器回應錯誤: {}", resp.status()));
    }
    let xml = resp
        .text()
        .await
        .map_err(|e| format!("讀取 RSS 內容失敗: {}", e))?;
    parse_rss_feed(&xml, &url)
}

#[tauri::command]
pub async fn podcast_import_opml(app: AppHandle) -> Result<Vec<OpmlFeedEntry>, String> {
    let picked = file_dialog(&app, |dialog| {
        dialog
            .set_title(crate::ui_language::pick("匯入 Podcast OPML 訂閱清單", "Import podcast subscriptions (OPML)"))
            .add_filter("OPML / XML", &["opml", "xml"])
            .pick_file()
    })
    .await?;

    let Some(path) = picked else {
        return Ok(Vec::new());
    };
    let xml = fs::read_to_string(&path).map_err(|e| format!("無法讀取 OPML 檔案: {}", e))?;
    Ok(parse_opml(&xml))
}

#[tauri::command]
pub async fn podcast_export_opml(app: AppHandle, entries: Vec<OpmlFeedEntry>) -> Result<Option<String>, String> {
    let xml = build_opml(&entries);
    let saved = file_dialog(&app, |dialog| {
        dialog
            .set_title(crate::ui_language::pick("匯出 Podcast OPML 訂閱清單", "Export podcast subscriptions (OPML)"))
            .set_file_name("rooplayer-podcasts.opml")
            .add_filter("OPML", &["opml", "xml"])
            .save_file()
    })
    .await?;

    let Some(path) = saved else {
        return Ok(None);
    };
    fs::write(&path, xml).map_err(|e| format!("寫入 OPML 檔案失敗: {}", e))?;
    Ok(Some(path.to_string_lossy().to_string()))
}

#[tauri::command]
pub async fn podcast_download_episode(
    app: AppHandle,
    episode_key: String,
    audio_url: String,
    mime_type: Option<String>,
) -> Result<PodcastDownloadInfo, String> {
    let url = audio_url.trim().to_string();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err("無效的單集音訊網址".to_string());
    }
    let dir = podcast_downloads_dir()?;
    let ext = guess_audio_ext(&url, mime_type.as_deref().unwrap_or(""));
    let fname = format!("{}.{}", hash_key(&episode_key), ext);
    let final_path = dir.join(&fname);
    let part_path = dir.join(format!("{}.part", fname));

    let client = build_http_client(300)?;
    let mut resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("下載失敗: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("下載伺服器回應錯誤: {}", resp.status()));
    }

    let total_bytes = resp.content_length().unwrap_or(0);
    let mut file =
        fs::File::create(&part_path).map_err(|e| format!("無法建立下載暫存檔: {}", e))?;
    let mut downloaded: u64 = 0;
    let mut last_emit_pct: i32 = -1;

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("下載中斷: {}", e))?
    {
        file.write_all(&chunk)
            .map_err(|e| format!("寫入下載檔案失敗: {}", e))?;
        downloaded += chunk.len() as u64;
        let pct = if total_bytes > 0 {
            ((downloaded as f64 / total_bytes as f64) * 100.0).round() as i32
        } else {
            -1
        };
        if pct != last_emit_pct || (total_bytes == 0 && downloaded % 262_144 < chunk.len() as u64) {
            last_emit_pct = pct;
            let _ = app.emit(
                "podcast:downloadProgress",
                serde_json::json!({
                    "episodeKey": episode_key,
                    "downloadedBytes": downloaded,
                    "totalBytes": total_bytes,
                    "percent": pct.max(0),
                    "status": "downloading",
                }),
            );
        }
    }
    file.flush().map_err(|e| e.to_string())?;
    drop(file);

    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    fs::rename(&part_path, &final_path).map_err(|e| format!("完成下載檔案失敗: {}", e))?;

    let info = PodcastDownloadInfo {
        episode_key: episode_key.clone(),
        file_path: final_path.to_string_lossy().to_string(),
        file_size: downloaded,
    };

    let mut idx = load_downloads_index();
    idx.insert(episode_key.clone(), info.clone());
    save_downloads_index(&idx);

    let _ = app.emit(
        "podcast:downloadProgress",
        serde_json::json!({
            "episodeKey": episode_key,
            "downloadedBytes": downloaded,
            "totalBytes": downloaded,
            "percent": 100,
            "status": "done",
            "filePath": info.file_path,
        }),
    );

    Ok(info)
}

#[tauri::command]
pub fn podcast_delete_download(episode_key: String) -> Result<bool, String> {
    let mut idx = load_downloads_index();
    if let Some(info) = idx.remove(&episode_key) {
        let _ = fs::remove_file(&info.file_path);
        save_downloads_index(&idx);
        return Ok(true);
    }
    Ok(false)
}

#[tauri::command]
pub fn podcast_list_downloads() -> Result<Vec<PodcastDownloadInfo>, String> {
    Ok(load_downloads_index().into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_rss_feed_basic() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd">
  <channel>
    <title><![CDATA[股癌 Gooaye]]></title>
    <itunes:author>謝孟恭</itunes:author>
    <itunes:image href="https://example.com/cover.jpg" />
    <description>測試節目</description>
    <item>
      <guid>ep-500</guid>
      <title>EP500 | 測試單集</title>
      <pubDate>Sun, 20 Dec 2026 08:00:00 GMT</pubDate>
      <itunes:duration>01:02:03</itunes:duration>
      <description><![CDATA[<p>00:05:30 市場重點</p>]]></description>
      <enclosure url="https://cdn.example.com/ep500.mp3" length="51200000" type="audio/mpeg" />
    </item>
  </channel>
</rss>"#;
        let parsed = parse_rss_feed(xml, "https://example.com/feed.xml").unwrap();
        assert_eq!(parsed.title, "股癌 Gooaye");
        assert_eq!(parsed.author, "謝孟恭");
        assert_eq!(parsed.artwork_url, "https://example.com/cover.jpg");
        assert_eq!(parsed.episodes.len(), 1);
        assert_eq!(parsed.episodes[0].id, "ep-500");
        assert_eq!(parsed.episodes[0].duration_secs, 3723);
        assert_eq!(parsed.episodes[0].audio_url, "https://cdn.example.com/ep500.mp3");
        assert!(parsed.episodes[0].description.contains("00:05:30 市場重點"));
    }

    #[test]
    fn test_opml_roundtrip() {
        let entries = vec![
            OpmlFeedEntry {
                title: "Test & Show".to_string(),
                feed_url: "https://example.com/a.xml".to_string(),
                html_url: "https://example.com".to_string(),
            },
            OpmlFeedEntry {
                title: "繁體中文節目".to_string(),
                feed_url: "https://example.com/b.xml".to_string(),
                html_url: String::new(),
            },
        ];
        let opml = build_opml(&entries);
        let parsed = parse_opml(&opml);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].title, "Test & Show");
        assert_eq!(parsed[0].feed_url, "https://example.com/a.xml");
        assert_eq!(parsed[1].title, "繁體中文節目");
        assert_eq!(parsed[1].feed_url, "https://example.com/b.xml");
    }

    #[test]
    fn test_parse_itunes_duration() {
        assert_eq!(parse_itunes_duration("3661"), 3661);
        assert_eq!(parse_itunes_duration("01:01:01"), 3661);
        assert_eq!(parse_itunes_duration("45:30"), 2730);
    }
}
