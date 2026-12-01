use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::Accessor;
use serde::{Deserialize, Serialize};
use crate::credits::{canonical_album_key_for_track, extract_artist_credits_from_track, extract_credits_from_tag, CreditRecord};
use crate::db::TrackRecord;
use anyhow::Result;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanProgress {
    pub current: usize,
    pub total: usize,
    pub file: String,
}

#[derive(Debug, Clone)]
pub struct ScanDirectoryOutcome {
    pub tracks: Vec<TrackRecord>,
    pub credits: Vec<CreditRecord>,
    pub canceled: bool,
}

pub fn scan_directory<F>(
    dir_path: &Path,
    covers_dir: &Path,
    on_progress: F,
) -> Result<Vec<TrackRecord>>
where
    F: Fn(ScanProgress) + Send + Sync,
{
    let (tracks, _) = scan_directory_with_credits(dir_path, covers_dir, on_progress)?;
    Ok(tracks)
}

pub fn scan_directory_with_credits<F>(
    dir_path: &Path,
    covers_dir: &Path,
    on_progress: F,
) -> Result<(Vec<TrackRecord>, Vec<CreditRecord>)>
where
    F: Fn(ScanProgress) + Send + Sync,
{
    let cancel = AtomicBool::new(false);
    let outcome = scan_directory_with_credits_cancelable(dir_path, covers_dir, &cancel, on_progress)?;
    Ok((outcome.tracks, outcome.credits))
}

/// Scans `dir_path` for supported audio files while polling `cancel` between directory entries and files.
pub fn scan_directory_with_credits_cancelable<F>(
    dir_path: &Path,
    covers_dir: &Path,
    cancel: &AtomicBool,
    on_progress: F,
) -> Result<ScanDirectoryOutcome>
where
    F: Fn(ScanProgress) + Send + Sync,
{
    let mut files = Vec::new();
    collect_audio_files_cancelable(dir_path, &mut files, cancel);
    if cancel.load(Ordering::Relaxed) {
        return Ok(ScanDirectoryOutcome {
            tracks: Vec::new(),
            credits: Vec::new(),
            canceled: true,
        });
    }

    let total = files.len();
    let mut tracks = Vec::with_capacity(total);
    let mut credits = Vec::with_capacity(total * 3);

    for (idx, file_path) in files.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(ScanDirectoryOutcome {
                tracks,
                credits,
                canceled: true,
            });
        }

        on_progress(ScanProgress {
            current: idx + 1,
            total,
            file: file_path.to_string_lossy().to_string(),
        });

        if let Ok((track, mut track_credits)) = read_file_metadata_with_credits(&file_path, covers_dir) {
            if cancel.load(Ordering::Relaxed) {
                return Ok(ScanDirectoryOutcome {
                    tracks,
                    credits,
                    canceled: true,
                });
            }
            tracks.push(track);
            credits.append(&mut track_credits);
        }
    }

    Ok(ScanDirectoryOutcome {
        tracks,
        credits,
        canceled: cancel.load(Ordering::Relaxed),
    })
}

fn collect_audio_files_cancelable(dir: &Path, files: &mut Vec<PathBuf>, cancel: &AtomicBool) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let p = entry.path();
            if p.is_dir() {
                collect_audio_files_cancelable(&p, files, cancel);
            } else if is_supported_audio(&p) {
                files.push(p);
            }
        }
    }
}

fn is_supported_audio(p: &Path) -> bool {
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
    matches!(
        ext.as_str(),
        "flac" | "wav" | "aiff" | "aif" | "aifc" | "dsf" | "dff" | "mp3" | "m4a" | "aac" | "ogg"
    )
}

/// Fast header-only read of embedded ReplayGain / R128 tags without decoding audio or parsing stream properties.
pub fn read_file_replaygain_tags(file_path: &Path) -> Option<ReplayGainTags> {
    let opts = lofty::config::ParseOptions::new().read_properties(false);
    let tagged_file = Probe::open(file_path).ok()?.options(opts).read().ok()?;
    Some(extract_replaygain_from_tagged_file(&tagged_file))
}

pub fn file_has_replaygain_tag(file_path: &Path) -> Option<bool> {
    let rg = read_file_replaygain_tags(file_path)?;
    Some(rg.track_gain.is_some() || rg.album_gain.is_some())
}

pub fn read_file_metadata(file_path: &Path, covers_dir: &Path) -> Result<TrackRecord> {
    let (track, _) = read_file_metadata_with_credits(file_path, covers_dir)?;
    Ok(track)
}

pub fn read_file_metadata_with_credits(
    file_path: &Path,
    covers_dir: &Path,
) -> Result<(TrackRecord, Vec<CreditRecord>)> {
    let tagged_file = Probe::open(file_path)?.read()?;
    let tag = tagged_file.primary_tag().or_else(|| tagged_file.first_tag());
    let properties = tagged_file.properties();

    let title = tag.and_then(|t| t.title().map(|s| s.to_string()))
        .unwrap_or_else(|| file_path.file_stem().and_then(|s| s.to_str()).unwrap_or("Unknown").to_string());

    let artist = tag.and_then(|t| t.artist().map(|s| s.to_string()))
        .unwrap_or_else(|| "Unknown Artist".to_string());

    let album_artist = tag.and_then(|t| t.get_string(&lofty::tag::ItemKey::AlbumArtist).map(|s| s.to_string()))
        .unwrap_or_else(|| artist.clone());

    let album = tag.and_then(|t| t.album().map(|s| s.to_string()))
        .unwrap_or_else(|| "Unknown Album".to_string());

    let year = tag.and_then(|t| t.year());
    let raw_genre = tag.and_then(|t| t.genre().map(|s| s.to_string()))
        .unwrap_or_else(|| "Unknown".to_string());
    let genre = crate::genre::canonicalize_genre(&raw_genre, &raw_genre, "", &title, &album, &artist, &album_artist).to_string();

    let track_number = tag.and_then(|t| t.track());
    let disk_number = tag.and_then(|t| t.disk());

    let duration = properties.duration().as_secs_f64();
    let sample_rate = properties.sample_rate().unwrap_or(44100);
    let bits_per_sample = properties.bit_depth().unwrap_or(16) as u32;

    let format = file_path.extension().and_then(|s| s.to_str()).unwrap_or("unknown").to_uppercase();

    // Check embedded cover art
    let mut cover_path = None;
    if let Some(t) = tag {
        let pictures = t.pictures();
        if let Some(pic) = pictures.first() {
            let hash = format!("{:x}", md5_hash(&pic.data()));
            let cover_file = covers_dir.join(format!("{}.jpg", hash));
            if !cover_file.exists() {
                let _ = fs::create_dir_all(covers_dir);
                let _ = fs::write(&cover_file, pic.data());
            }
            cover_path = Some(cover_file.to_string_lossy().to_string());
        }
    }

    let id = format!("{:x}", md5_hash(file_path.to_string_lossy().as_bytes()));
    let date_added = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs();

    let track = TrackRecord {
        id: id.clone(),
        path: file_path.to_string_lossy().to_string(),
        title,
        artist,
        album_artist,
        album,
        year,
        genre,
        track_number,
        disk_number,
        duration,
        sample_rate,
        bits_per_sample,
        format,
        cover_path,
        date_added,
        is_tidal: false,
        tidal_id: None,
        tidal_album_id: None,
        audio_quality: None,
        rg_track_gain: None,
        rg_track_peak: None,
        rg_album_gain: None,
        rg_album_peak: None,
        rg_source: None,
    };
    let rg = extract_replaygain_from_tagged_file(&tagged_file);
    let rg_source = if rg.track_gain.is_some() || rg.album_gain.is_some() {
        Some("tag".to_string())
    } else {
        None
    };
    let track = TrackRecord {
        rg_track_gain: rg.track_gain,
        rg_track_peak: rg.track_peak,
        rg_album_gain: rg.album_gain,
        rg_album_peak: rg.album_peak,
        rg_source,
        ..track
    };

    let album_key = canonical_album_key_for_track(&track);
    let mut credits = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    if let Some(primary) = tagged_file.primary_tag() {
        for c in extract_credits_from_tag(primary, &track.id, &album_key, "local_tag") {
            let k = (c.person_norm.clone(), c.role.clone());
            if seen.insert(k) {
                credits.push(c);
            }
        }
    }
    for t in tagged_file.tags() {
        for c in extract_credits_from_tag(t, &track.id, &album_key, "local_tag") {
            let k = (c.person_norm.clone(), c.role.clone());
            if seen.insert(k) {
                credits.push(c);
            }
        }
    }
    for c in extract_artist_credits_from_track(&track) {
        let k = (c.person_norm.clone(), c.role.clone());
        if seen.insert(k) {
            credits.push(c);
        }
    }

    Ok((track, credits))
}

fn md5_hash(data: &[u8]) -> u128 {
    // Simple 128-bit FNV-1a hash
    let mut hash = 0x6c62272e07bb014262b821756295c58du128;
    for &b in data {
        hash ^= b as u128;
        hash = hash.wrapping_mul(0x1000000000000000000013b);
    }
    hash
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct ReplayGainTags {
    pub track_gain: Option<f64>,
    pub track_peak: Option<f64>,
    pub album_gain: Option<f64>,
    pub album_peak: Option<f64>,
}

fn normalize_decimal_token(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains(',') && !trimmed.contains('.') && trimmed.matches(',').count() == 1 {
        trimmed.replace(',', ".")
    } else {
        trimmed.to_string()
    }
}

pub fn parse_replaygain_db(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_unit = trimmed
        .strip_suffix("dB")
        .or_else(|| trimmed.strip_suffix("DB"))
        .or_else(|| trimmed.strip_suffix("db"))
        .or_else(|| trimmed.strip_suffix("Db"))
        .unwrap_or(trimmed);
    let normalized = normalize_decimal_token(without_unit);
    let v = normalized.parse::<f64>().ok()?;
    if v.is_finite() && (-60.0..=60.0).contains(&v) {
        Some((v * 1000.0).round() / 1000.0)
    } else {
        None
    }
}

/// Convert EBU R128 Q7.8 gain (referenced to -23 LUFS) to ReplayGain dB (-18 LUFS).
pub fn parse_r128_gain_db(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(q7_8) = trimmed.parse::<i32>() {
        let db = (q7_8 as f64) / 256.0 + 5.0;
        if db.is_finite() && (-60.0..=60.0).contains(&db) {
            return Some((db * 1000.0).round() / 1000.0);
        }
        return None;
    }
    parse_replaygain_db(trimmed)
}

pub fn parse_replaygain_peak(raw: &str) -> Option<f64> {
    let normalized = normalize_decimal_token(raw);
    let v = normalized.parse::<f64>().ok()?;
    if v.is_finite() && v > 0.0 && v <= 10.0 {
        Some(v)
    } else {
        None
    }
}

fn collect_replaygain_from_tag(
    tag: &lofty::tag::Tag,
    rg: &mut ReplayGainTags,
    r128_track_gain: &mut Option<f64>,
    r128_album_gain: &mut Option<f64>,
) {
    use lofty::tag::ItemKey;

    for item in tag.items() {
        let Some(val_text) = item.value().text() else {
            continue;
        };
        let text = val_text.trim();
        if text.is_empty() {
            continue;
        }
        match item.key() {
            ItemKey::ReplayGainTrackGain => {
                if rg.track_gain.is_none() {
                    rg.track_gain = parse_replaygain_db(text);
                }
            }
            ItemKey::ReplayGainTrackPeak => {
                if rg.track_peak.is_none() {
                    rg.track_peak = parse_replaygain_peak(text);
                }
            }
            ItemKey::ReplayGainAlbumGain => {
                if rg.album_gain.is_none() {
                    rg.album_gain = parse_replaygain_db(text);
                }
            }
            ItemKey::ReplayGainAlbumPeak => {
                if rg.album_peak.is_none() {
                    rg.album_peak = parse_replaygain_peak(text);
                }
            }
            ItemKey::Unknown(raw_key) => {
                let up = raw_key.trim().to_ascii_uppercase();
                let clean = up
                    .strip_prefix("TXXX:")
                    .or_else(|| up.strip_prefix("----:COM.APPLE.ITUNES:"))
                    .unwrap_or(&up)
                    .trim();
                match clean {
                    "REPLAYGAIN_TRACK_GAIN" => {
                        if rg.track_gain.is_none() {
                            rg.track_gain = parse_replaygain_db(text);
                        }
                    }
                    "REPLAYGAIN_TRACK_PEAK" => {
                        if rg.track_peak.is_none() {
                            rg.track_peak = parse_replaygain_peak(text);
                        }
                    }
                    "REPLAYGAIN_ALBUM_GAIN" => {
                        if rg.album_gain.is_none() {
                            rg.album_gain = parse_replaygain_db(text);
                        }
                    }
                    "REPLAYGAIN_ALBUM_PEAK" => {
                        if rg.album_peak.is_none() {
                            rg.album_peak = parse_replaygain_peak(text);
                        }
                    }
                    "R128_TRACK_GAIN" => {
                        if r128_track_gain.is_none() {
                            *r128_track_gain = parse_r128_gain_db(text);
                        }
                    }
                    "R128_ALBUM_GAIN" => {
                        if r128_album_gain.is_none() {
                            *r128_album_gain = parse_r128_gain_db(text);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

pub fn extract_replaygain_from_tagged_file(tagged_file: &lofty::file::TaggedFile) -> ReplayGainTags {
    use lofty::file::TaggedFileExt;

    let mut rg = ReplayGainTags::default();
    let mut r128_track: Option<f64> = None;
    let mut r128_album: Option<f64> = None;

    if let Some(primary) = tagged_file.primary_tag() {
        collect_replaygain_from_tag(primary, &mut rg, &mut r128_track, &mut r128_album);
    }
    for t in tagged_file.tags() {
        collect_replaygain_from_tag(t, &mut rg, &mut r128_track, &mut r128_album);
    }

    rg.track_gain = rg.track_gain.or(r128_track);
    rg.album_gain = rg.album_gain.or(r128_album);
    rg
}

#[cfg(test)]
mod tests {
    use super::*;
    use lofty::tag::{ItemKey, ItemValue, Tag, TagItem, TagType};

    #[test]
    fn test_parse_replaygain_values() {
        assert_eq!(parse_replaygain_db("-6.42 dB"), Some(-6.42));
        assert_eq!(parse_replaygain_db("+2.50dB"), Some(2.5));
        assert_eq!(parse_replaygain_db(" -0.125 DB "), Some(-0.125));
        assert_eq!(parse_replaygain_db("-3,5 dB"), Some(-3.5));
        assert_eq!(parse_replaygain_db("invalid"), None);
        assert_eq!(parse_replaygain_db("-80 dB"), None);

        assert_eq!(parse_replaygain_peak("0.98812"), Some(0.98812));
        assert_eq!(parse_replaygain_peak("0.0"), None);
        assert_eq!(parse_replaygain_peak("-0.2"), None);

        // -1664 / 256 = -6.5 LU relative to -23 LUFS -> +5.0 = -1.5 dB RG
        assert_eq!(parse_r128_gain_db("-1664"), Some(-1.5));
        assert_eq!(parse_r128_gain_db("-1280"), Some(0.0));
    }

    #[test]
    fn test_collect_replaygain_from_tag_variants() {
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.insert_text(ItemKey::ReplayGainTrackGain, "-7.25 dB".to_string());
        tag.insert_text(ItemKey::ReplayGainTrackPeak, "0.9912".to_string());
        tag.push_unchecked(TagItem::new(
            ItemKey::Unknown("REPLAYGAIN_ALBUM_GAIN".to_string()),
            ItemValue::Text("-8.10 dB".to_string()),
        ));
        tag.push_unchecked(TagItem::new(
            ItemKey::Unknown("----:com.apple.iTunes:replaygain_album_peak".to_string()),
            ItemValue::Text("1.0".to_string()),
        ));

        let mut rg = ReplayGainTags::default();
        let mut r128_t = None;
        let mut r128_a = None;
        collect_replaygain_from_tag(&tag, &mut rg, &mut r128_t, &mut r128_a);
        assert_eq!(rg.track_gain, Some(-7.25));
        assert_eq!(rg.track_peak, Some(0.9912));
        assert_eq!(rg.album_gain, Some(-8.10));
        assert_eq!(rg.album_peak, Some(1.0));
    }

    #[test]
    fn test_r128_fallback_in_tag() {
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.push_unchecked(TagItem::new(
            ItemKey::Unknown("R128_TRACK_GAIN".to_string()),
            ItemValue::Text("-1536".to_string()),
        ));
        tag.push_unchecked(TagItem::new(
            ItemKey::Unknown("R128_ALBUM_GAIN".to_string()),
            ItemValue::Text("-1792".to_string()),
        ));
        let mut rg = ReplayGainTags::default();
        let mut r128_t = None;
        let mut r128_a = None;
        collect_replaygain_from_tag(&tag, &mut rg, &mut r128_t, &mut r128_a);
        rg.track_gain = rg.track_gain.or(r128_t);
        rg.album_gain = rg.album_gain.or(r128_a);
        assert_eq!(rg.track_gain, Some(-1.0));
        assert_eq!(rg.album_gain, Some(-2.0));
    }

    fn write_minimal_wav(path: &Path) {
        let mut wav = Vec::with_capacity(48);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&40u32.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&2u16.to_le_bytes()); // stereo
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&176400u32.to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&4u32.to_le_bytes());
        wav.extend_from_slice(&[0u8; 4]);
        fs::write(path, wav).unwrap();
    }

    #[test]
    fn test_scan_directory_cancelable_pre_canceled_and_mid_scan() {
        let base = std::env::temp_dir().join(format!(
            "roo_scan_cancel_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let music_dir = base.join("music");
        let covers_dir = base.join("covers");
        fs::create_dir_all(&music_dir).unwrap();
        write_minimal_wav(&music_dir.join("01.wav"));
        write_minimal_wav(&music_dir.join("02.wav"));
        write_minimal_wav(&music_dir.join("03.wav"));

        // 1. Pre-canceled returns immediately with 0 tracks and canceled=true
        let pre_cancel = AtomicBool::new(true);
        let pre_outcome = scan_directory_with_credits_cancelable(
            &music_dir,
            &covers_dir,
            &pre_cancel,
            |_| {},
        )
        .unwrap();
        assert!(pre_outcome.canceled);
        assert!(pre_outcome.tracks.is_empty());

        // 2. Cancel triggered during first progress callback stops before processing remaining files
        let mid_cancel = AtomicBool::new(false);
        let mid_outcome = scan_directory_with_credits_cancelable(
            &music_dir,
            &covers_dir,
            &mid_cancel,
            |prog| {
                if prog.current >= 1 {
                    mid_cancel.store(true, Ordering::SeqCst);
                }
            },
        )
        .unwrap();
        assert!(mid_outcome.canceled);
        assert!(mid_outcome.tracks.is_empty());

        // 3. Uncanceled scans all 3 files
        let no_cancel = AtomicBool::new(false);
        let ok_outcome = scan_directory_with_credits_cancelable(
            &music_dir,
            &covers_dir,
            &no_cancel,
            |_| {},
        )
        .unwrap();
        assert!(!ok_outcome.canceled);
        assert_eq!(ok_outcome.tracks.len(), 3);

        let _ = fs::remove_dir_all(&base);
    }
}
