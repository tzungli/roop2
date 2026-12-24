//! Tag and property reading for every supported format. lofty knows neither DSF nor DSDIFF, so their
//! properties come from `roo-decoder` and lofty only parses the ID3v2 block they carry.
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use lofty::config::ParseOptions;
use lofty::file::{FileType, TaggedFile, TaggedFileExt};
use lofty::probe::Probe;
use lofty::properties::FileProperties;
use lofty::tag::{Accessor, Tag, TagType};

/// Upper bound for an embedded tag, so a damaged size field cannot exhaust memory
const MAX_TAG_BYTES: u64 = 64 * 1024 * 1024;

pub fn read_tagged_file(path: &Path) -> Result<TaggedFile> {
    read_tagged_file_with(path, ParseOptions::new())
}

pub fn read_tagged_file_with(path: &Path, options: ParseOptions) -> Result<TaggedFile> {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "dsf" => read_dsf(path),
        "dff" => read_dff(path),
        _ => Ok(Probe::open(path)?.options(options).read()?),
    }
}

fn dsd_tagged_file(dsd_rate: u32, channels: u16, duration_sec: f64, tags: Vec<Tag>) -> TaggedFile {
    let properties = FileProperties::new(
        Duration::try_from_secs_f64(duration_sec).unwrap_or_default(),
        None,
        None,
        Some(dsd_rate),
        Some(1),
        u8::try_from(channels).ok(),
        None,
    );
    // Both formats carry ID3v2, which is also the primary tag type of an MPEG file
    TaggedFile::new(FileType::Mpeg, properties, tags)
}

fn read_dsf(path: &Path) -> Result<TaggedFile> {
    let mut file = File::open(path)?;
    let info = roo_decoder::parse_dsf(&mut file)?;
    let file_len = file.metadata()?.len();
    let mut pointer = [0u8; 8];
    file.seek(SeekFrom::Start(20))?;
    file.read_exact(&mut pointer)?;
    let offset = u64::from_le_bytes(pointer);
    let tags = if offset > 0 && offset < file_len {
        read_id3_block(&mut file, offset, file_len - offset)
    } else {
        Vec::new()
    };
    Ok(dsd_tagged_file(info.dsd_rate, info.channels, info.duration_sec, tags))
}

fn read_dff(path: &Path) -> Result<TaggedFile> {
    let mut file = File::open(path)?;
    let info = roo_decoder::parse_dff(&mut file)?;
    let file_len = file.metadata()?.len();
    let byte_rate = u64::from(info.dsd_rate) * u64::from(info.channels) / 8;
    let data_bytes = info.data_size.min(file_len.saturating_sub(info.data_offset));
    let duration = if byte_rate > 0 { data_bytes as f64 / byte_rate as f64 } else { 0.0 };

    let mut tags = Vec::new();
    let mut edited = Tag::new(TagType::Id3v2);
    // Chunks follow the 16-byte FRM8 header and are padded to an even size
    for_each_chunk(&mut file, 16, file_len, |file, id, start, size| match id {
        b"ID3 " => tags.extend(read_id3_block(file, start, size)),
        b"DIIN" => for_each_chunk(file, start, start + size, |file, id, start, size| match id {
            b"DITI" => {
                if let Some(text) = read_counted_text(file, start, size) {
                    edited.set_title(text);
                }
            }
            b"DIAR" => {
                if let Some(text) = read_counted_text(file, start, size) {
                    edited.set_artist(text);
                }
            }
            _ => {}
        }),
        _ => {}
    });
    if tags.is_empty() && edited.item_count() > 0 {
        tags.push(edited);
    }
    Ok(dsd_tagged_file(info.dsd_rate, info.channels, duration, tags))
}

/// Calls `visit(file, id, body_start, body_size)` for every complete chunk in `start..end`.
fn for_each_chunk(file: &mut File, start: u64, end: u64, mut visit: impl FnMut(&mut File, &[u8; 4], u64, u64)) {
    let mut pos = start;
    while pos.saturating_add(12) <= end {
        let mut header = [0u8; 12];
        if file.seek(SeekFrom::Start(pos)).is_err() || file.read_exact(&mut header).is_err() {
            return;
        }
        let id = [header[0], header[1], header[2], header[3]];
        let size = u64::from_be_bytes([
            header[4], header[5], header[6], header[7], header[8], header[9], header[10], header[11],
        ]);
        let body = pos + 12;
        if size > end - body {
            return;
        }
        visit(file, &id, body, size);
        pos = body + size + (size & 1);
    }
}

/// DSDIFF text: a 32-bit character count followed by the characters.
fn read_counted_text(file: &mut File, start: u64, size: u64) -> Option<String> {
    let bytes = read_range(file, start, size)?;
    let count = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    let raw = &bytes[4..];
    let text = String::from_utf8_lossy(&raw[..count.min(raw.len())]);
    let text = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    (!text.is_empty()).then(|| text.to_string())
}

fn read_range(file: &mut File, start: u64, size: u64) -> Option<Vec<u8>> {
    if size > MAX_TAG_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(start)).ok()?;
    file.take(size).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// An unreadable tag is ignored: the track still belongs in the library under its file name.
fn read_id3_block(file: &mut File, start: u64, size: u64) -> Vec<Tag> {
    let Some(mut bytes) = read_range(file, start, size).filter(|b| b.starts_with(b"ID3")) else {
        return Vec::new();
    };
    // lofty reads a tag as part of an audio file; the padding stands in for the audio after it
    bytes.resize(bytes.len() + 256, 0);
    Probe::with_file_type(Cursor::new(bytes), FileType::Mpeg)
        .options(ParseOptions::new().read_properties(false))
        .read()
        .map(|tagged| tagged.tags().to_vec())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::{read_file_metadata, read_file_replaygain_tags, scan_directory_incremental};
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;

    fn frame(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend((body.len() as u32).to_be_bytes());
        out.extend([0, 0]);
        out.extend(body);
        out
    }

    fn id3() -> Vec<u8> {
        let mut frames = Vec::new();
        for (id, text) in [(b"TIT2", "Song"), (b"TPE1", "Singer"), (b"TALB", "Record"), (b"TRCK", "3")] {
            frames.extend(frame(id, &[&[3u8], text.as_bytes()].concat()));
        }
        frames.extend(frame(b"TXXX", b"\x03REPLAYGAIN_TRACK_GAIN\0-4.50 dB"));
        frames.extend(frame(b"APIC", b"\x00image/jpeg\0\x03\0\xff\xd8\xff\xe0cover"));
        let n = frames.len() as u32;
        let mut out = b"ID3\x03\0\0".to_vec();
        out.extend([(n >> 21) as u8 & 0x7f, (n >> 14) as u8 & 0x7f, (n >> 7) as u8 & 0x7f, n as u8 & 0x7f]);
        out.extend(frames);
        out
    }

    fn dsf(rate: u32, tag: &[u8]) -> Vec<u8> {
        let data = vec![0x69u8; 8192];
        let audio_end = 28 + 52 + 12 + data.len() as u64;
        let mut out = b"DSD ".to_vec();
        out.extend(28u64.to_le_bytes());
        out.extend((audio_end + tag.len() as u64).to_le_bytes());
        out.extend(if tag.is_empty() { 0 } else { audio_end }.to_le_bytes());
        out.extend(b"fmt ");
        out.extend(52u64.to_le_bytes());
        for v in [1u32, 0, 2, 2, rate, 1] {
            out.extend(v.to_le_bytes());
        }
        out.extend(u64::from(rate).to_le_bytes()); // one second
        out.extend(4096u32.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend(b"data");
        out.extend((12 + data.len() as u64).to_le_bytes());
        out.extend(data);
        out.extend(tag);
        out
    }

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend((body.len() as u64).to_be_bytes());
        out.extend(body);
        if body.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn dff(extra: &[u8]) -> Vec<u8> {
        let prop = [
            b"SND ".to_vec(),
            chunk(b"FS  ", &2_822_400u32.to_be_bytes()),
            chunk(b"CHNL", b"\0\x02SLFTSRGT"),
        ]
        .concat();
        let body = [b"DSD ".to_vec(), chunk(b"PROP", &prop), chunk(b"DSD ", &vec![0x69u8; 705_600]), extra.to_vec()].concat();
        chunk(b"FRM8", &body)
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("roo_tagged_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn dsd_files_are_scanned_with_tags_cover_and_real_rate() {
        let dir = temp_dir("scan");
        let covers = dir.join("covers");
        let music = dir.join("music");
        std::fs::create_dir_all(&music).unwrap();
        std::fs::write(music.join("a.dsf"), dsf(5_644_800, &id3())).unwrap();
        std::fs::write(music.join("b.dff"), dff(&chunk(b"ID3 ", &id3()))).unwrap();

        let outcome =
            scan_directory_incremental(&music, &covers, &HashMap::new(), &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(outcome.tracks.len(), 2);
        assert_eq!(outcome.stamps.len(), 2);
        for (format, rate) in [("DSF", 5_644_800), ("DFF", 2_822_400)] {
            // The order of a folder listing depends on the file system
            let track = outcome.tracks.iter().find(|t| t.format == format).unwrap();
            assert_eq!((track.title.as_str(), track.artist.as_str(), track.album.as_str()), ("Song", "Singer", "Record"));
            assert_eq!(track.track_number, Some(3));
            assert_eq!((track.format.as_str(), track.sample_rate, track.bits_per_sample), (format, rate, 1));
            assert!((track.duration - 1.0).abs() < 0.001, "{}", track.duration);
            assert_eq!(track.rg_track_gain, Some(-4.5));
            assert!(Path::new(track.cover_path.as_deref().unwrap()).exists());
        }
        assert_eq!(read_file_replaygain_tags(&music.join("a.dsf")).unwrap().track_gain, Some(-4.5));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dsd_files_without_a_usable_tag_keep_their_file_name() {
        let dir = temp_dir("untagged");
        std::fs::write(dir.join("plain.dsf"), dsf(2_822_400, b"")).unwrap();
        std::fs::write(dir.join("broken.dsf"), dsf(2_822_400, b"ID3\x03\0\0\x7f\x7f\x7f\x7fTIT2")).unwrap();
        let diin = [chunk(b"DIAR", b"\0\0\0\x03Duo"), chunk(b"DITI", b"\0\0\0\x04Tune")].concat();
        std::fs::write(dir.join("edited.dff"), dff(&chunk(b"DIIN", &diin))).unwrap();

        assert_eq!(read_file_metadata(&dir.join("plain.dsf"), &dir).unwrap().title, "plain");
        assert_eq!(read_file_metadata(&dir.join("broken.dsf"), &dir).unwrap().title, "broken");
        let edited = read_file_metadata(&dir.join("edited.dff"), &dir).unwrap();
        assert_eq!((edited.title.as_str(), edited.artist.as_str()), ("Tune", "Duo"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
