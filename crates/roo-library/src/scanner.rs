use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::tag::Accessor;
use serde::{Deserialize, Serialize};
use crate::credits::{canonical_album_key_for_track, extract_artist_credits_from_track, extract_credits_from_tag, CreditRecord};
use crate::db::{ScannedFileStamp, ScannedFileState, TrackRecord};
use crate::tagged::{read_tagged_file, read_tagged_file_with};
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
    /// Size and modification time of every file in `tracks`, to be stored once the tracks are.
    pub stamps: Vec<ScannedFileStamp>,
    pub canceled: bool,
    /// The genre text of every file that was read, by track.
    pub genres: Vec<(String, String)>,
    /// Path of every audio file in the folder, including the ones that did not have to be read.
    pub found: Vec<String>,
}

struct AudioFileEntry {
    path: PathBuf,
    /// (size, modification time in ms) as reported by the directory listing
    stamp: Option<(i64, i64)>,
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
struct ScanContext {
    existing_covers: Mutex<HashSet<String>>,
    dir_cover_cache: Mutex<HashMap<(PathBuf, u64), String>>,
}

impl ScanContext {
    fn new(covers_dir: &Path) -> Self {
        let _ = fs::create_dir_all(covers_dir);
        let mut existing = HashSet::new();
        if let Ok(entries) = fs::read_dir(covers_dir) {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str() {
                    existing.insert(name.to_string());
                }
            }
        }
        Self {
            existing_covers: Mutex::new(existing),
            dir_cover_cache: Mutex::new(HashMap::new()),
        }
    }
}

#[inline]
fn fast_cover_fingerprint(data: &[u8]) -> u64 {
    let len = data.len();
    let mut hash: u64 = 0xcbf29ce484222325 ^ (len as u64).wrapping_mul(0x9e3779b97f4a7c15);
    let mix = |h: &mut u64, slice: &[u8]| {
        for &b in slice {
            *h ^= b as u64;
            *h = h.wrapping_mul(0x100000001b3);
        }
    };
    if len <= 256 {
        mix(&mut hash, data);
    } else {
        mix(&mut hash, &data[..64]);
        let mid = len / 2;
        mix(&mut hash, &data[mid - 32..mid + 32]);
        mix(&mut hash, &data[len - 64..]);
    }
    hash
}

fn resolve_cover_art(
    file_path: &Path,
    covers_dir: &Path,
    pic_data: &[u8],
    ctx: Option<&ScanContext>,
) -> Option<String> {
    let parent_dir = file_path.parent().map(Path::to_path_buf);
    let fingerprint = if ctx.is_some() && parent_dir.is_some() {
        Some(fast_cover_fingerprint(pic_data))
    } else {
        None
    };

    if let (Some(c), Some(dir), Some(fp)) = (ctx, parent_dir.as_ref(), fingerprint) {
        if let Ok(cache) = c.dir_cover_cache.lock() {
            if let Some(cached_path) = cache.get(&(dir.clone(), fp)) {
                return Some(cached_path.clone());
            }
        }
    }

    let hash = format!("{:x}", md5_hash(pic_data));
    let filename = format!("{}.jpg", hash);
    let cover_file = covers_dir.join(&filename);

    if let Some(c) = ctx {
        if let Ok(mut existing) = c.existing_covers.lock() {
            if !existing.contains(&filename) {
                let _ = fs::write(&cover_file, pic_data);
                existing.insert(filename);
            }
        }
    } else if !cover_file.exists() {
        let _ = fs::create_dir_all(covers_dir);
        let _ = fs::write(&cover_file, pic_data);
    }

    let resolved = cover_file.to_string_lossy().to_string();
    if let (Some(c), Some(dir), Some(fp)) = (ctx, parent_dir, fingerprint) {
        if let Ok(mut cache) = c.dir_cover_cache.lock() {
            cache.insert((dir, fp), resolved.clone());
        }
    }
    Some(resolved)
}

pub fn scan_directory_with_credits_cancelable<F>(
    dir_path: &Path,
    covers_dir: &Path,
    cancel: &AtomicBool,
    on_progress: F,
) -> Result<ScanDirectoryOutcome>
where
    F: Fn(ScanProgress) + Send + Sync,
{
    scan_directory_incremental(dir_path, covers_dir, &HashMap::new(), cancel, on_progress)
}

/// True when the file was read by an earlier scan, did not change since, and its extracted cover still exists.
fn is_unchanged(file: &AudioFileEntry, known: &HashMap<String, ScannedFileState>, ctx: &ScanContext) -> bool {
    let Some((size, mtime_ms)) = file.stamp else { return false };
    let Some(state) = known.get(file.path.to_string_lossy().as_ref()) else { return false };
    if state.file_size != size || state.file_mtime_ms != mtime_ms {
        return false;
    }
    let Some(cover) = state.cover_path.as_deref().filter(|c| !c.is_empty()) else { return true };
    // Covers chosen by the user or found online do not come from the file, so reading it again cannot restore them
    if cover.contains("custom_") || cover.starts_with("http") {
        return true;
    }
    let cover_path = Path::new(cover);
    let extracted = cover_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|name| ctx.existing_covers.lock().map(|set| set.contains(name)).unwrap_or(false))
        .unwrap_or(false);
    extracted || cover_path.exists()
}

/// Like `scan_directory_with_credits_cancelable`, but only reads files that are new or changed
/// compared with `known` (keyed by path). Unchanged files are left out of the outcome.
pub fn scan_directory_incremental<F>(
    dir_path: &Path,
    covers_dir: &Path,
    known: &HashMap<String, ScannedFileState>,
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
            stamps: Vec::new(),
            genres: Vec::new(),
            found: Vec::new(),
            canceled: true,
        });
    }

    let found: Vec<String> = files.iter().map(|f| f.path.to_string_lossy().to_string()).collect();
    let total = files.len();
    if total == 0 {
        return Ok(ScanDirectoryOutcome {
            tracks: Vec::new(),
            credits: Vec::new(),
            stamps: Vec::new(),
            genres: Vec::new(),
            found,
            canceled: false,
        });
    }

    let ctx = ScanContext::new(covers_dir);
    files.retain(|f| !is_unchanged(f, known, &ctx));
    let to_read = files.len();
    if to_read == 0 {
        on_progress(ScanProgress {
            current: total,
            total,
            file: String::new(),
        });
        return Ok(ScanDirectoryOutcome {
            tracks: Vec::new(),
            credits: Vec::new(),
            stamps: Vec::new(),
            genres: Vec::new(),
            found,
            canceled: false,
        });
    }
    let next_idx = AtomicUsize::new(0);
    let completed = AtomicUsize::new(total - to_read);
    let start_time = Instant::now();
    let last_progress_ms = AtomicU64::new(0);
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 12)
        .min(to_read);

    let files_ref = &files;
    let ctx_ref = &ctx;
    let on_progress_ref = &on_progress;

    let worker_batches: Vec<Vec<(usize, TrackRecord, Vec<CreditRecord>, String)>> = std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(s.spawn(|| {
                let mut local = Vec::new();
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= to_read {
                        break;
                    }
                    let file_path = &files_ref[idx].path;
                    if let Ok((track, track_credits, raw_genre)) =
                        read_file_metadata_with_credits_ctx(file_path, covers_dir, Some(ctx_ref))
                    {
                        local.push((idx, track, track_credits, raw_genre));
                    }

                    let done = completed.fetch_add(1, Ordering::AcqRel) + 1;
                    if !cancel.load(Ordering::Relaxed) {
                        let now_ms = start_time.elapsed().as_millis() as u64;
                        let should_emit = if done == 1 || done == total {
                            last_progress_ms.store(now_ms, Ordering::Relaxed);
                            true
                        } else {
                            let prev = last_progress_ms.load(Ordering::Relaxed);
                            now_ms.saturating_sub(prev) >= 50
                                && last_progress_ms
                                    .compare_exchange(prev, now_ms, Ordering::AcqRel, Ordering::Relaxed)
                                    .is_ok()
                        };
                        if should_emit {
                            on_progress_ref(ScanProgress {
                                current: done,
                                total,
                                file: file_path.to_string_lossy().to_string(),
                            });
                        }
                    }
                }
                local
            }));
        }
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect()
    });

    if cancel.load(Ordering::Relaxed) {
        return Ok(ScanDirectoryOutcome {
            tracks: Vec::new(),
            credits: Vec::new(),
            stamps: Vec::new(),
            genres: Vec::new(),
            found: Vec::new(),
            canceled: true,
        });
    }

    let mut indexed_results: Vec<(usize, TrackRecord, Vec<CreditRecord>, String)> =
        Vec::with_capacity(total);
    for batch in worker_batches {
        indexed_results.extend(batch);
    }
    indexed_results.sort_unstable_by_key(|(idx, ..)| *idx);

    let mut tracks = Vec::with_capacity(indexed_results.len());
    let mut credits = Vec::with_capacity(indexed_results.len() * 3);
    let mut stamps = Vec::with_capacity(indexed_results.len());
    let mut genres = Vec::with_capacity(indexed_results.len());
    for (idx, track, mut track_credits, raw_genre) in indexed_results {
        genres.push((track.id.clone(), raw_genre));
        if let Some((file_size, file_mtime_ms)) = files[idx].stamp {
            stamps.push(ScannedFileStamp {
                track_id: track.id.clone(),
                file_size,
                file_mtime_ms,
            });
        }
        tracks.push(track);
        credits.append(&mut track_credits);
    }

    Ok(ScanDirectoryOutcome {
        tracks,
        credits,
        genres,
        stamps,
        found,
        canceled: false,
    })
}

fn collect_audio_files_cancelable(dir: &Path, files: &mut Vec<AudioFileEntry>, cancel: &AtomicBool) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let p = entry.path();
            // On Windows the directory listing already carries type, size and time, so this costs
            // no extra round trip on network drives. Links are resolved to their target.
            let meta = match entry.metadata() {
                Ok(m) if m.file_type().is_symlink() => fs::metadata(&p).ok(),
                Ok(m) => Some(m),
                Err(_) => fs::metadata(&p).ok(),
            };
            if meta.as_ref().map(|m| m.is_dir()).unwrap_or(false) {
                collect_audio_files_cancelable(&p, files, cancel);
            } else if is_supported_audio(&p) {
                let stamp = meta.as_ref().and_then(file_stamp);
                files.push(AudioFileEntry { path: p, stamp });
            }
        }
    }
}

fn file_stamp(meta: &fs::Metadata) -> Option<(i64, i64)> {
    let modified = meta.modified().ok()?;
    let mtime_ms = match modified.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        Err(e) => -(e.duration().as_millis() as i64),
    };
    Some((meta.len() as i64, mtime_ms))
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
    let tagged_file = read_tagged_file_with(file_path, opts).ok()?;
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
    read_file_metadata_with_credits_ctx(file_path, covers_dir, None).map(|(track, credits, _)| (track, credits))
}

fn read_file_metadata_with_credits_ctx(
    file_path: &Path,
    covers_dir: &Path,
    ctx: Option<&ScanContext>,
) -> Result<(TrackRecord, Vec<CreditRecord>, String)> {
    let tagged_file = read_tagged_file(file_path)?;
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
    let raw_genre = tag.and_then(|t| t.genre().map(|s| s.to_string())).unwrap_or_default();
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
            cover_path = resolve_cover_art(file_path, covers_dir, pic.data(), ctx);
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
        merge_id: None,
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

    Ok((track, credits, raw_genre))
}

pub(crate) fn md5_hash(data: &[u8]) -> u128 {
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

    #[test]
    fn test_scan_directory_parallel_ordering_and_cover_dedup() {
        let base = std::env::temp_dir().join(format!(
            "roo_scan_parallel_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let music_dir = base.join("album");
        let covers_dir = base.join("covers");
        fs::create_dir_all(&music_dir).unwrap();

        let mut names = Vec::new();
        for i in 1..=18 {
            let name = format!("{:02}_track.wav", i);
            write_minimal_wav(&music_dir.join(&name));
            names.push(name);
        }

        // Pre-seed one cover file and confirm resolve_cover_art reuses it and caches sibling lookup
        fs::create_dir_all(&covers_dir).unwrap();
        let fake_pic = vec![0xABu8; 4096];
        let expected_hash = format!("{:x}", md5_hash(&fake_pic));
        let expected_cover = covers_dir.join(format!("{}.jpg", expected_hash));
        let ctx = ScanContext::new(&covers_dir);
        let first = resolve_cover_art(&music_dir.join("01_track.wav"), &covers_dir, &fake_pic, Some(&ctx));
        let second = resolve_cover_art(&music_dir.join("02_track.wav"), &covers_dir, &fake_pic, Some(&ctx));
        assert_eq!(first.as_deref(), Some(expected_cover.to_string_lossy().as_ref()));
        assert_eq!(first, second);
        assert!(expected_cover.exists());

        let cancel = AtomicBool::new(false);
        let outcome = scan_directory_with_credits_cancelable(&music_dir, &covers_dir, &cancel, |_| {}).unwrap();
        assert!(!outcome.canceled);
        assert_eq!(outcome.tracks.len(), 18);

        // Results must remain deterministically ordered matching collected file sequence
        let mut expected_files = Vec::new();
        collect_audio_files_cancelable(&music_dir, &mut expected_files, &cancel);
        let got_paths: Vec<String> = outcome.tracks.iter().map(|t| t.path.clone()).collect();
        let expected_paths: Vec<String> = expected_files.iter().map(|f| f.path.to_string_lossy().to_string()).collect();
        assert_eq!(got_paths, expected_paths);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_incremental_scan_reads_only_new_or_changed_files() {
        let base = std::env::temp_dir().join(format!("roo_scan_incremental_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let music_dir = base.join("music");
        let covers_dir = base.join("covers");
        fs::create_dir_all(music_dir.join("sub")).unwrap();
        let (one, two) = (music_dir.join("01.wav"), music_dir.join("sub").join("02.wav"));
        write_minimal_wav(&one);
        write_minimal_wav(&two);

        let db = crate::db::LibraryDatabase::in_memory().unwrap();
        let cancel = AtomicBool::new(false);
        let last_progress = Mutex::new((0usize, 0usize));
        let scan = || {
            let known = db.get_scanned_file_states().unwrap();
            let outcome = scan_directory_incremental(&music_dir, &covers_dir, &known, &cancel, |p| {
                *last_progress.lock().unwrap() = (p.current, p.total);
            })
            .unwrap();
            db.bulk_upsert_tracks(&outcome.tracks).unwrap();
            db.set_scanned_file_stamps(&outcome.stamps).unwrap();
            let mut names: Vec<String> = outcome.tracks.iter().map(|t| t.title.clone()).collect();
            names.sort();
            names
        };

        assert_eq!(scan(), vec!["01", "02"]);
        assert!(scan().is_empty());
        assert_eq!(*last_progress.lock().unwrap(), (2, 2));

        // Changed content (same size, newer time), then a new file
        let later = SystemTime::now() + std::time::Duration::from_secs(60);
        fs::File::options().write(true).open(&one).unwrap().set_modified(later).unwrap();
        assert_eq!(scan(), vec!["01"]);
        write_minimal_wav(&music_dir.join("03.wav"));
        assert_eq!(scan(), vec!["03"]);
        assert_eq!(*last_progress.lock().unwrap(), (3, 3));

        // A file whose extracted cover disappeared is read again; an existing cover is not a reason to
        let cover = covers_dir.join("abc.jpg");
        fs::write(&cover, b"x").unwrap();
        let mut track = db.get_all_tracks().unwrap().into_iter().find(|t| t.title == "02").unwrap();
        track.cover_path = Some(cover.to_string_lossy().to_string());
        db.bulk_upsert_tracks(&[track]).unwrap();
        assert!(scan().is_empty());
        fs::remove_file(&cover).unwrap();
        assert_eq!(scan(), vec!["02"]);
        assert!(scan().is_empty());

        let _ = fs::remove_dir_all(&base);
    }
}
