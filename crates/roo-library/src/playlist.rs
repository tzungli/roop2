use std::fs;
use std::path::Path;
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ParsedM3uEntry {
    pub file_path: String,
    pub title: String,
    pub artist: String,
    pub duration: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedM3uEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub file_path: String,
    pub file_name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_artist: Option<String>,
    pub duration: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_number: Option<u32>,
    pub sample_rate: u32,
    pub bits_per_sample: u32,
    pub format_name: String,
    pub is_lossless: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    pub is_tidal: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tidal_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_quality: Option<String>,
    pub matched_library: bool,
}

pub fn normalize_track_path_key(raw: &str) -> String {
    raw.trim().replace('\\', "/").to_lowercase()
}

pub fn is_supported_audio_ext(ext_upper: &str) -> bool {
    matches!(
        ext_upper,
        "FLAC" | "WAV" | "AIFF" | "AIF" | "DSF" | "DFF" | "MP3" | "M4A" | "AAC" | "OGG" | "OPUS" | "WV" | "DSD"
    )
}

pub fn build_unmatched_m3u_entry(entry: &ParsedM3uEntry) -> Option<ResolvedM3uEntry> {
    let raw_clean = entry.file_path.trim();
    let clean = raw_clean
        .strip_prefix("file:///")
        .or_else(|| raw_clean.strip_prefix("file://"))
        .unwrap_or(raw_clean)
        .trim();
    if clean.is_empty()
        || clean.to_ascii_lowercase().starts_with("http://")
        || clean.to_ascii_lowercase().starts_with("https://")
    {
        return None;
    }
    let file_name = clean
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(clean)
        .to_string();
    let ext = file_name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_uppercase())
        .unwrap_or_default();
    if !is_supported_audio_ext(&ext) {
        return None;
    }
    let fallback_stem = file_name
        .rsplit_once('.')
        .map(|(stem, _)| stem.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("未知曲目");
    let title = if !entry.title.trim().is_empty() {
        entry.title.trim().to_string()
    } else {
        fallback_stem.to_string()
    };
    let artist = if !entry.artist.trim().is_empty() {
        entry.artist.trim().to_string()
    } else {
        "未知藝術家".to_string()
    };
    Some(ResolvedM3uEntry {
        id: None,
        file_path: clean.to_string(),
        file_name,
        title,
        artist,
        album: "未知專輯".to_string(),
        album_artist: None,
        duration: if entry.duration > 0.0 { entry.duration } else { 0.0 },
        track_number: None,
        sample_rate: 0,
        bits_per_sample: 0,
        format_name: ext,
        is_lossless: false,
        year: None,
        genre: None,
        cover: None,
        is_tidal: false,
        tidal_id: None,
        audio_quality: None,
        matched_library: false,
    })
}

pub fn parse_m3u_text(text: &str) -> Vec<ParsedM3uEntry> {
    let mut items = Vec::new();
    let mut pending_title = String::new();
    let mut pending_artist = String::new();
    let mut pending_dur = 0.0f64;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.len() >= 7 && line[..7].eq_ignore_ascii_case("#EXTINF") {
            if let Some((meta_part, title_part)) = line.split_once(',') {
                if let Some((_, dur_s)) = meta_part.split_once(':') {
                    if let Ok(d) = dur_s.trim().parse::<f64>() {
                        if d > 0.0 {
                            pending_dur = d;
                        }
                    }
                }
                let raw_title = title_part.trim();
                if let Some((a, t)) = raw_title.split_once(" - ") {
                    pending_artist = a.trim().to_string();
                    pending_title = t.trim().to_string();
                } else {
                    pending_artist.clear();
                    pending_title = raw_title.to_string();
                }
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let fallback_title = Path::new(line)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(line)
            .to_string();
        items.push(ParsedM3uEntry {
            file_path: line.to_string(),
            title: if pending_title.is_empty() { fallback_title } else { pending_title.clone() },
            artist: pending_artist.clone(),
            duration: pending_dur,
        });
        pending_title.clear();
        pending_artist.clear();
        pending_dur = 0.0;
    }

    items
}

pub fn read_playlist_file(path: &Path) -> Result<Vec<String>> {
    let content = fs::read_to_string(path)?;
    let mut tracks = Vec::new();

    let parent = path.parent().unwrap_or(Path::new(""));

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let p = Path::new(trimmed);
        if p.is_absolute() {
            tracks.push(trimmed.to_string());
        } else {
            let abs = parent.join(p);
            tracks.push(abs.to_string_lossy().to_string());
        }
    }

    Ok(tracks)
}

pub fn write_playlist_file(path: &Path, tracks: &[String]) -> Result<()> {
    let mut out = String::from("#EXTM3U\n");
    for t in tracks {
        out.push_str(t);
        out.push('\n');
    }
    fs::write(path, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_m3u_text_extinf_and_paths() {
        let m3u = "#EXTM3U\n#EXTINF:245,Miles Davis - So What\nD:/Music/KindOfBlue/01_So_What.flac\n#EXTINF:180,Take Five\nD:/Music/TimeOut/03_Take_Five.wav\n";
        let parsed = parse_m3u_text(m3u);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].artist, "Miles Davis");
        assert_eq!(parsed[0].title, "So What");
        assert!((parsed[0].duration - 245.0).abs() < 1e-6);
        assert_eq!(parsed[1].artist, "");
        assert_eq!(parsed[1].title, "Take Five");
    }
}
