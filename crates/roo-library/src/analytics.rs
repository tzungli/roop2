use std::collections::HashMap;
use serde::{Deserialize, Serialize};
use crate::db::TrackRecord;
use crate::genre::canonicalize_genre;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsArtistEntryInput {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub secs: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsAlbumEntryInput {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub cover: String,
    #[serde(default)]
    pub secs: f64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsLedgerInput {
    #[serde(default)]
    pub days: HashMap<String, f64>,
    #[serde(default)]
    pub genres: HashMap<String, f64>,
    #[serde(default)]
    pub artists: HashMap<String, AnalyticsArtistEntryInput>,
    #[serde(default)]
    pub albums: HashMap<String, AnalyticsAlbumEntryInput>,
    #[serde(default)]
    pub stats_tracks: HashMap<String, f64>,
    #[serde(default)]
    pub today_ymd: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsWeekBucket {
    pub secs: f64,
    pub active_days: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsGenreSlice {
    pub name: String,
    pub secs: f64,
    pub pct: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsArtistRank {
    pub name: String,
    pub secs: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalyticsAlbumRank {
    pub title: String,
    pub artist: String,
    pub cover: String,
    pub secs: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListeningAnalyticsOutput {
    #[serde(rename = "total4WeeksSecs")]
    pub total_4weeks_secs: f64,
    pub weeks: Vec<AnalyticsWeekBucket>,
    pub top_genres: Vec<AnalyticsGenreSlice>,
    pub top_artists: Vec<AnalyticsArtistRank>,
    pub top_albums: Vec<AnalyticsAlbumRank>,
}

fn parse_ymd(raw: &str) -> Option<(i32, u32, u32)> {
    let mut parts = raw.trim().split('-');
    let y: i32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some((y, m, d))
}

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let m = m as i64;
    let d = d as i64;
    let y = (y as i64) - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn is_unknown_analytics_artist(s: &str) -> bool {
    let l = s.trim().to_lowercase();
    matches!(
        l.as_str(),
        "" | "unknown" | "unknown artist" | "unknown artists" | "未知藝術家" | "未知演出者" | "未知歌手"
    )
}

pub fn compute_listening_analytics(
    input: &AnalyticsLedgerInput,
    tracks: &[TrackRecord],
) -> ListeningAnalyticsOutput {
    let today_days = parse_ymd(&input.today_ymd)
        .map(|(y, m, d)| days_from_civil(y, m, d))
        .unwrap_or(0);
    let mon_offset = (today_days + 3).rem_euclid(7); // 0=Mon..6=Sun
    let this_week_mon_days = today_days - mon_offset;

    let mut week_secs = [0.0f64; 4];
    let mut week_days = [[false; 7]; 4];

    if today_days > 0 {
        for (date_key, &raw_secs) in &input.days {
            if !(raw_secs > 0.0) {
                continue;
            }
            let Some((y, m, d)) = parse_ymd(date_key) else {
                continue;
            };
            let day_num = days_from_civil(y, m, d);
            let diff = day_num - this_week_mon_days;
            let week_idx = if (0..7).contains(&diff) {
                Some(0usize)
            } else if diff < 0 {
                let ago = ((-diff - 1) / 7) + 1;
                if (1..=3).contains(&ago) {
                    Some(ago as usize)
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(wi) = week_idx {
                week_secs[wi] += raw_secs;
                let day_idx = diff.rem_euclid(7) as usize;
                if day_idx < 7 {
                    week_days[wi][day_idx] = true;
                }
            }
        }
    }

    let weeks: Vec<AnalyticsWeekBucket> = (0..4)
        .map(|wi| AnalyticsWeekBucket {
            secs: week_secs[wi],
            active_days: (0..7u8).filter(|&d| week_days[wi][d as usize]).collect(),
        })
        .collect();
    let total_4weeks_secs: f64 = week_secs.iter().sum();

    let mut genre_secs: HashMap<String, f64> = HashMap::new();
    let mut artist_secs: HashMap<String, AnalyticsArtistRank> = HashMap::new();
    let mut album_secs: HashMap<String, AnalyticsAlbumRank> = HashMap::new();

    let has_ledger_breakdowns =
        !input.genres.is_empty() || !input.artists.is_empty() || !input.albums.is_empty();

    if has_ledger_breakdowns {
        for (g, &s) in &input.genres {
            if s > 0.0 {
                genre_secs.insert(g.clone(), s);
            }
        }
        for (ak, obj) in &input.artists {
            if obj.secs > 0.0 {
                artist_secs.insert(
                    ak.clone(),
                    AnalyticsArtistRank {
                        name: obj.name.clone(),
                        secs: obj.secs,
                    },
                );
            }
        }
        for (bk, obj) in &input.albums {
            if obj.secs > 0.0 {
                album_secs.insert(
                    bk.clone(),
                    AnalyticsAlbumRank {
                        title: obj.title.clone(),
                        artist: obj.artist.clone(),
                        cover: obj.cover.clone(),
                        secs: obj.secs,
                    },
                );
            }
        }
    } else if !input.stats_tracks.is_empty() {
        for t in tracks {
            let t_key = if !t.id.is_empty() {
                t.id.clone()
            } else {
                format!("{}___{}", t.title, t.artist)
            };
            let plays = input.stats_tracks.get(&t_key).copied().unwrap_or(0.0);
            if !(plays > 0.0) {
                continue;
            }
            let base_dur = if t.duration > 0.0 { t.duration } else { 180.0 };
            let d = (base_dur * plays).clamp(10.0, 1800.0);

            let cg = canonicalize_genre(
                &t.genre,
                "",
                "",
                &t.title,
                &t.album,
                &t.artist,
                &t.album_artist,
            );
            *genre_secs.entry(cg.to_string()).or_insert(0.0) += d;

            let ar_trim = t.artist.trim();
            if !ar_trim.is_empty() && !is_unknown_analytics_artist(ar_trim) {
                let ak = ar_trim.to_lowercase();
                artist_secs
                    .entry(ak)
                    .and_modify(|e| e.secs += d)
                    .or_insert(AnalyticsArtistRank {
                        name: ar_trim.to_string(),
                        secs: d,
                    });
            }

            let alb_trim = t.album.trim();
            if !alb_trim.is_empty() {
                let bk = format!("{}___{}", alb_trim.to_lowercase(), ar_trim.to_lowercase());
                let cover = t.cover_path.clone().unwrap_or_default();
                album_secs
                    .entry(bk)
                    .and_modify(|e| {
                        e.secs += d;
                        if e.cover.is_empty() && !cover.is_empty() {
                            e.cover = cover.clone();
                        }
                    })
                    .or_insert(AnalyticsAlbumRank {
                        title: alb_trim.to_string(),
                        artist: ar_trim.to_string(),
                        cover,
                        secs: d,
                    });
            }
        }
    }

    let mut genres_sorted: Vec<(String, f64)> = genre_secs.into_iter().collect();
    genres_sorted.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top4: Vec<(String, f64)> = genres_sorted.into_iter().take(4).collect();
    let total_g_secs: f64 = top4.iter().map(|x| x.1).sum();
    let denom = if total_g_secs > 0.0 { total_g_secs } else { 1.0 };
    let mut current_pct: u32 = 0;
    let top_genres: Vec<AnalyticsGenreSlice> = top4
        .iter()
        .enumerate()
        .map(|(idx, (name, secs))| {
            let pct = if idx + 1 == top4.len() {
                100u32.saturating_sub(current_pct).max(1)
            } else {
                let p = ((*secs / denom) * 100.0).round() as u32;
                p.max(1)
            };
            current_pct += pct;
            AnalyticsGenreSlice {
                name: name.clone(),
                secs: *secs,
                pct,
            }
        })
        .collect();

    let mut artists_sorted: Vec<AnalyticsArtistRank> = artist_secs.into_values().collect();
    artists_sorted.sort_by(|a, b| b.secs.total_cmp(&a.secs).then_with(|| a.name.cmp(&b.name)));
    // The page adds up Simplified and Traditional spellings and shows four of them
    artists_sorted.truncate(12);

    let mut albums_sorted: Vec<AnalyticsAlbumRank> = album_secs.into_values().collect();
    albums_sorted.sort_by(|a, b| b.secs.total_cmp(&a.secs).then_with(|| a.title.cmp(&b.title)));
    albums_sorted.truncate(4);

    ListeningAnalyticsOutput {
        total_4weeks_secs,
        weeks,
        top_genres,
        top_artists: artists_sorted,
        top_albums: albums_sorted,
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SongMatchQuery {
    pub title: String,
    #[serde(default)]
    pub artist: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SongMatchHit {
    pub query_index: usize,
    pub kind: String, // "local" or "tidal"
    pub track_id: String,
    pub album: String,
    pub artist: String,
    pub title: String,
    pub file_path: String,
    pub tidal_album_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_index: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_id: Option<String>,
}

pub fn normalize_song_key(raw: &str) -> String {
    let mut s = crate::matching::fold_latin_and_fullwidth(raw)
        .trim()
        .to_lowercase();
    // Strip parenthetical/bracketed suffixes and feat. clauses
    for open in ['(', '[', '（'] {
        if let Some(idx) = s.find(open) {
            let tail = &s[idx..];
            if open == '(' || open == '[' || tail.contains("live") {
                s.truncate(idx);
            }
        }
    }
    for kw in [" feat.", " feat ", " ft.", " ft ", " featuring ", " with ", " vs.", " pres."] {
        if let Some(idx) = s.find(kw) {
            s.truncate(idx);
        }
    }
    if let Some(idx) = s.find(" - ") {
        let tail = &s[idx + 3..];
        if tail.contains("remaster")
            || tail.contains("remix")
            || tail.contains("single")
            || tail.contains("edit")
            || tail.contains("version")
            || tail.contains("live")
            || tail.contains("acoustic")
            || tail.contains("mono")
            || tail.contains("stereo")
            || tail.contains("deluxe")
            || tail.contains("bonus")
            || tail.contains("instrumental")
            || tail.contains("demo")
            || tail.contains("karaoke")
            || tail.contains("cover")
        {
            s.truncate(idx);
        } else {
            // Also strip " - 2011 Remastered"
            let mut words = tail.split_whitespace();
            let first = words.next().unwrap_or("");
            let second = words.next().unwrap_or("");
            if first.len() == 4
                && first.chars().all(|c| c.is_ascii_digit())
                && (second.starts_with("remaster") || second.starts_with("remix") || second == "mix")
            {
                s.truncate(idx);
            }
        }
    }
    s = crate::matching::fold_traditional_to_simplified(&s);
    s.chars()
        .filter(|c| c.is_alphanumeric() || crate::matching::is_cjk_char(*c))
        .collect()
}

pub fn artist_keys_match(a: &str, b: &str) -> bool {
    let split_parts = |s: &str| -> Vec<String> {
        let folded = crate::matching::fold_traditional_to_simplified(
            &crate::matching::fold_latin_and_fullwidth(s).to_lowercase(),
        );
        folded
            .split([',', ';', '&', '/', '+', '、', '＆', '／'])
            .flat_map(|chunk| chunk.split(" feat."))
            .flat_map(|chunk| chunk.split(" feat "))
            .flat_map(|chunk| chunk.split(" ft."))
            .flat_map(|chunk| chunk.split(" ft "))
            .flat_map(|chunk| chunk.split(" vs."))
            .flat_map(|chunk| chunk.split(" and "))
            .map(|p| {
                p.chars()
                    .filter(|c| c.is_alphanumeric() || crate::matching::is_cjk_char(*c))
                    .collect::<String>()
            })
            .filter(|p| !p.is_empty())
            .collect()
    };
    let pa = split_parts(a);
    let pb = split_parts(b);
    if pa.is_empty() || pb.is_empty() {
        return false;
    }
    if pa.iter().any(|x| pb.iter().any(|y| x == y)) {
        return true;
    }

    // Also allow explicit collaboration prefix match ("Queen" vs "Queen feat. Adam Lambert")
    // while rejecting tributes/cover bands ("Beatles" vs "Beatles Cover Band").
    let norm_a = normalize_song_key(a);
    let norm_b = normalize_song_key(b);
    if norm_a.is_empty() || norm_b.is_empty() {
        return false;
    }
    let (shorter, longer, raw_shorter, raw_longer) = if norm_a.len() <= norm_b.len() {
        (&norm_a, &norm_b, a, b)
    } else {
        (&norm_b, &norm_a, b, a)
    };
    if shorter.chars().count() < 2 || !longer.starts_with(shorter.as_str()) {
        return false;
    }
    let raw_l = raw_longer.to_lowercase();
    let raw_s = raw_shorter.to_lowercase();
    if let Some(pos) = raw_l.find(raw_s.trim()) {
        let rest = raw_l[pos + raw_s.trim().len()..].trim_start();
        return rest.starts_with(',')
            || rest.starts_with('&')
            || rest.starts_with('/')
            || rest.starts_with('+')
            || rest.starts_with('／')
            || rest.starts_with('＆')
            || rest.starts_with("feat")
            || rest.starts_with("ft.")
            || rest.starts_with("vs.")
            || rest.starts_with("and ");
    }
    false
}

/// Fast O(N + Q) HashMap batch matcher for matching KKBOX/external chart songs against the local + TIDAL SQLite library.
pub fn match_songs_against_library(queries: &[SongMatchQuery], tracks: &[TrackRecord]) -> Vec<SongMatchHit> {
    let mut index: HashMap<String, Vec<&TrackRecord>> = HashMap::with_capacity(tracks.len());
    for t in tracks {
        let key = normalize_song_key(&t.title);
        if !key.is_empty() {
            index.entry(key).or_default().push(t);
        }
    }

    let mut hits = Vec::new();
    for (qi, q) in queries.iter().enumerate() {
        let qk = normalize_song_key(&q.title);
        if qk.is_empty() {
            continue;
        }
        let Some(cands) = index.get(&qk) else { continue };
        let mut has_local = false;
        let mut has_tidal = false;
        for tr in cands {
            if !q.artist.trim().is_empty() && !artist_keys_match(&q.artist, &tr.artist) && !artist_keys_match(&q.artist, &tr.album_artist) {
                continue;
            }
            let is_tidal = tr.is_tidal || tr.path.starts_with("tidal://");
            if is_tidal && has_tidal {
                continue;
            }
            if !is_tidal && has_local {
                continue;
            }
            if is_tidal { has_tidal = true; } else { has_local = true; }
            hits.push(SongMatchHit {
                query_index: qi,
                kind: if is_tidal { "tidal".to_string() } else { "local".to_string() },
                track_id: tr.id.clone(),
                album: tr.album.clone(),
                artist: tr.artist.clone(),
                title: tr.title.clone(),
                file_path: tr.path.clone(),
                tidal_album_id: tr.tidal_album_id.clone(),
                album_index: None,
                album_id: None,
            });
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_song_and_artist_matching() {
        assert_eq!(normalize_song_key("Take Five (Single Edit)"), normalize_song_key("Take Five"));
        assert_eq!(normalize_song_key("Legacy Song (Remastered 2011)"), normalize_song_key("Legacy Song - 2011 Remastered"));
        assert!(artist_keys_match("張學友", "張學友 / 高勝美"));
        assert!(artist_keys_match("Queen + David Bowie", "Queen & David Bowie"));
        assert!(!artist_keys_match("Queen", "Queen Worship Ensemble"));
    }

    #[test]
    fn test_compute_listening_analytics_buckets_and_fallback() {
        // 2026-12-03 is a Thursday; Monday of that week is 2026-11-30
        let mut days = HashMap::new();
        days.insert("2026-12-03".to_string(), 120.0); // This week Thu (day 3)
        days.insert("2026-11-30".to_string(), 60.0);  // This week Mon (day 0)
        days.insert("2026-11-23".to_string(), 300.0); // 1 week ago Mon (day 0)
        days.insert("2026-11-09".to_string(), 90.0);  // 3 weeks ago Mon (day 0)
        days.insert("2026-10-01".to_string(), 500.0); // > 4 weeks ago -> ignored

        let tracks = vec![TrackRecord::from_json_value(&serde_json::json!({
            "id": "trk_1",
            "title": "Blue in Green",
            "artist": "Miles Davis",
            "album": "Kind of Blue",
            "genre": "Jazz",
            "duration": 300.0
        }))];

        let mut stats_tracks = HashMap::new();
        stats_tracks.insert("trk_1".to_string(), 2.0);

        let input = AnalyticsLedgerInput {
            days,
            stats_tracks,
            today_ymd: "2026-12-03".to_string(),
            ..Default::default()
        };
        let out = compute_listening_analytics(&input, &tracks);
        assert_eq!(out.total_4weeks_secs, 570.0);
        assert_eq!(out.weeks[0].secs, 180.0);
        assert_eq!(out.weeks[0].active_days, vec![0, 3]);
        assert_eq!(out.weeks[1].secs, 300.0);
        assert_eq!(out.weeks[2].secs, 0.0);
        assert_eq!(out.weeks[3].secs, 90.0);
        assert_eq!(out.top_genres[0].name, "Jazz");
        assert_eq!(out.top_genres[0].pct, 100);
        assert_eq!(out.top_artists[0].name, "Miles Davis");
        assert_eq!(out.top_albums[0].title, "Kind of Blue");
    }
}
