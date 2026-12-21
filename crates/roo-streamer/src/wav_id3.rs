//! RIFF WAV Embedded Metadata (`LIST/INFO` + `id3 ` ID3v2.3 with High-Res Cover Art)
//!
//! Builds spec-compliant RIFF WAV headers with embedded UTF-16LE ID3v2.3 (`TIT2`, `TPE1`,
//! `TALB`, `APIC` Front Cover) and `LIST/INFO` (`INAM`, `IART`, `IPRD`) chunks placed
//! cleanly between `fmt ` and `data`, so audiophile hardware DLNA / OpenHome streamers
//! (Shanling, AURALiC, Matrix Audio, Lumin, WiiM, etc.) display full track metadata and
//! album artwork directly on their front-panel screens — even on live/chunked WAV streams.

/// Track metadata to embed into a RIFF WAV header.
#[derive(Debug, Clone, Default)]
pub struct WavMetadata<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    pub album: &'a str,
    /// Optional JPEG or PNG cover art bytes (capped at 512 KiB for fast streamer parsing).
    pub cover_bytes: Option<&'a [u8]>,
    /// MIME type of `cover_bytes`, e.g. `"image/jpeg"` or `"image/png"`.
    pub cover_mime: &'a str,
}

impl<'a> WavMetadata<'a> {
    pub fn is_empty(&self) -> bool {
        self.title.trim().is_empty()
            && self.artist.trim().is_empty()
            && self.album.trim().is_empty()
            && self.cover_bytes.is_none_or(|b| b.is_empty())
    }
}

/// Encode a 28-bit ID3v2 synchsafe integer (4 bytes, MSB of each byte = 0).
fn encode_synchsafe(val: u32) -> [u8; 4] {
    [
        ((val >> 21) & 0x7F) as u8,
        ((val >> 14) & 0x7F) as u8,
        ((val >> 7) & 0x7F) as u8,
        (val & 0x7F) as u8,
    ]
}

/// Build one ID3v2.3 text frame (`TIT2`, `TPE1`, `TALB`) encoded as UTF-16LE with BOM
/// for maximum compatibility with Chinese / Japanese / Unicode hardware streamers.
fn push_id3v23_text_frame(out: &mut Vec<u8>, frame_id: &[u8; 4], text: &str) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut payload = Vec::with_capacity(3 + trimmed.len() * 2);
    payload.push(0x01); // 0x01 = UTF-16 with BOM
    payload.extend_from_slice(&[0xFF, 0xFE]); // UTF-16LE BOM
    for unit in trimmed.encode_utf16() {
        payload.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(frame_id);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(&[0x00, 0x00]); // frame flags
    out.extend_from_slice(&payload);
}

/// Build an ID3v2.3 `APIC` (Attached Picture, Front Cover = 0x03) frame.
fn push_id3v23_apic_frame(out: &mut Vec<u8>, mime: &str, img_bytes: &[u8]) {
    const MAX_COVER_BYTES: usize = 512 * 1024;
    if img_bytes.is_empty() || img_bytes.len() > MAX_COVER_BYTES {
        return;
    }
    let eff_mime = if mime.trim().is_empty() {
        if img_bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
            "image/png"
        } else {
            "image/jpeg"
        }
    } else {
        mime.trim()
    };
    let payload_len = 1 + eff_mime.len() + 1 + 1 + 1 + img_bytes.len();
    out.extend_from_slice(b"APIC");
    out.extend_from_slice(&(payload_len as u32).to_be_bytes());
    out.extend_from_slice(&[0x00, 0x00]); // frame flags
    out.push(0x00); // ISO-8859-1 description encoding
    out.extend_from_slice(eff_mime.as_bytes());
    out.push(0x00); // null-terminated MIME
    out.push(0x03); // Picture type 0x03 = Cover (front)
    out.push(0x00); // empty null-terminated description
    out.extend_from_slice(img_bytes);
}

/// Build an ID3v2.3 tag block (header + frames).
pub fn build_id3v23_tag(meta: &WavMetadata<'_>) -> Vec<u8> {
    if meta.is_empty() {
        return Vec::new();
    }
    let mut frames = Vec::with_capacity(256 + meta.cover_bytes.map_or(0, |b| b.len()));
    push_id3v23_text_frame(&mut frames, b"TIT2", meta.title);
    push_id3v23_text_frame(&mut frames, b"TPE1", meta.artist);
    push_id3v23_text_frame(&mut frames, b"TALB", meta.album);
    if let Some(cov) = meta.cover_bytes {
        push_id3v23_apic_frame(&mut frames, meta.cover_mime, cov);
    }
    if frames.is_empty() {
        return Vec::new();
    }
    let mut tag = Vec::with_capacity(10 + frames.len());
    tag.extend_from_slice(b"ID3");
    tag.push(3); // ID3v2.3
    tag.push(0); // revision 0
    tag.push(0); // flags
    tag.extend_from_slice(&encode_synchsafe(frames.len() as u32));
    tag.extend_from_slice(&frames);
    tag
}

/// Build RIFF `LIST/INFO` + `id3 ` chunks (already word-aligned to even byte lengths).
pub fn build_wav_metadata_chunks(meta: &WavMetadata<'_>) -> Vec<u8> {
    if meta.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();

    // 1. RIFF LIST/INFO chunk (UTF-8 fallback for legacy streamers)
    let mut info_body = Vec::new();
    info_body.extend_from_slice(b"INFO");
    let push_info = |buf: &mut Vec<u8>, fourcc: &[u8; 4], val: &str| {
        let t = val.trim();
        if t.is_empty() {
            return;
        }
        let bytes = t.as_bytes();
        let sz = bytes.len() + 1; // null-terminated
        buf.extend_from_slice(fourcc);
        buf.extend_from_slice(&(sz as u32).to_le_bytes());
        buf.extend_from_slice(bytes);
        buf.push(0);
        if sz % 2 == 1 {
            buf.push(0); // RIFF word-alignment pad
        }
    };
    push_info(&mut info_body, b"INAM", meta.title);
    push_info(&mut info_body, b"IART", meta.artist);
    push_info(&mut info_body, b"IPRD", meta.album);
    if info_body.len() > 4 {
        out.extend_from_slice(b"LIST");
        out.extend_from_slice(&(info_body.len() as u32).to_le_bytes());
        out.extend_from_slice(&info_body);
    }

    // 2. RIFF `id3 ` chunk (ID3v2.3 with UTF-16LE + APIC cover art)
    let id3 = build_id3v23_tag(meta);
    if !id3.is_empty() {
        out.extend_from_slice(b"id3 ");
        out.extend_from_slice(&(id3.len() as u32).to_le_bytes());
        out.extend_from_slice(&id3);
        if id3.len() % 2 == 1 {
            out.push(0); // RIFF word-alignment pad
        }
    }

    out
}

/// Build a complete RIFF WAV header (`RIFF` + `WAVE` + `fmt ` + optional `LIST/INFO` + `id3 ` + `data`).
/// When `pcm_data_size` is `None`, writes a standard streaming placeholder (`0x7FFF_F000`).
pub fn build_wav_header_with_metadata(
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    pcm_data_size: Option<u32>,
    meta: Option<&WavMetadata<'_>>,
) -> Vec<u8> {
    let ch = channels.max(1);
    let bps = bits_per_sample.max(8);
    let block_align = ch * (bps / 8);
    let byte_rate = sample_rate.saturating_mul(block_align as u32);

    let meta_chunks = meta.map(build_wav_metadata_chunks).unwrap_or_default();
    let data_sz = pcm_data_size.unwrap_or(0x7FFF_F000u32);
    // RIFF chunk size = 4 ("WAVE") + 24 ("fmt " chunk) + meta_chunks.len() + 8 ("data" hdr) + data_sz
    let riff_size = (36u64 + meta_chunks.len() as u64 + data_sz as u64).min(u32::MAX as u64) as u32;

    let mut hdr = Vec::with_capacity(44 + meta_chunks.len());
    hdr.extend_from_slice(b"RIFF");
    hdr.extend_from_slice(&riff_size.to_le_bytes());
    hdr.extend_from_slice(b"WAVE");
    hdr.extend_from_slice(b"fmt ");
    hdr.extend_from_slice(&16u32.to_le_bytes());
    hdr.extend_from_slice(&1u16.to_le_bytes()); // PCM
    hdr.extend_from_slice(&ch.to_le_bytes());
    hdr.extend_from_slice(&sample_rate.to_le_bytes());
    hdr.extend_from_slice(&byte_rate.to_le_bytes());
    hdr.extend_from_slice(&block_align.to_le_bytes());
    hdr.extend_from_slice(&bps.to_le_bytes());
    hdr.extend_from_slice(&meta_chunks);
    hdr.extend_from_slice(b"data");
    hdr.extend_from_slice(&data_sz.to_le_bytes());
    hdr
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wav_header_without_meta_is_standard_44_bytes() {
        let hdr = build_wav_header_with_metadata(44_100, 2, 24, Some(6000), None);
        assert_eq!(hdr.len(), 44);
        assert_eq!(&hdr[0..4], b"RIFF");
        assert_eq!(&hdr[8..12], b"WAVE");
        assert_eq!(&hdr[36..40], b"data");
        assert_eq!(u32::from_le_bytes(hdr[40..44].try_into().unwrap()), 6000);
        assert_eq!(u32::from_le_bytes(hdr[4..8].try_into().unwrap()), 6036);
    }

    #[test]
    fn test_wav_header_with_id3_and_cover_is_word_aligned() {
        let fake_jpg = [0xFFu8, 0xD8, 0xFF, 0xE0, 0x01, 0x02, 0x03];
        let meta = WavMetadata {
            title: "夜曲",
            artist: "周杰倫",
            album: "十一月的蕭邦",
            cover_bytes: Some(&fake_jpg),
            cover_mime: "image/jpeg",
        };
        let hdr = build_wav_header_with_metadata(96_000, 2, 24, Some(12_000), Some(&meta));
        assert!(hdr.len() > 100);
        assert_eq!(hdr.len() % 2, 0);
        assert_eq!(&hdr[0..4], b"RIFF");
        assert_eq!(&hdr[hdr.len() - 8..hdr.len() - 4], b"data");
        assert_eq!(
            u32::from_le_bytes(hdr[hdr.len() - 4..].try_into().unwrap()),
            12_000
        );
        // Verify RIFF size == (hdr.len() - 8) + 12_000
        assert_eq!(
            u32::from_le_bytes(hdr[4..8].try_into().unwrap()),
            (hdr.len() as u32 - 8) + 12_000
        );
        // Verify id3 chunk exists
        assert!(hdr.windows(4).any(|w| w == b"id3 "));
        assert!(hdr.windows(4).any(|w| w == b"APIC"));
        assert!(hdr.windows(4).any(|w| w == b"TIT2"));
    }
}
