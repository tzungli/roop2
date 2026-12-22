use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use byteorder::{LittleEndian, ReadBytesExt};
use anyhow::{bail, Result};

#[derive(Debug, Clone)]
pub struct WavHeader {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub block_align: u16,
    pub is_float: bool,
    pub data_offset: u64,
    pub data_size: u64,
}

pub fn parse_wav(file: &mut (impl Read + Seek)) -> Result<WavHeader> {
    file.seek(SeekFrom::Start(0))?;
    let mut riff_buf = [0u8; 12];
    file.read_exact(&mut riff_buf)?;
    if &riff_buf[0..4] != b"RIFF" || &riff_buf[8..12] != b"WAVE" {
        bail!("Not a valid WAV/RIFF file");
    }

    let mut fmt: Option<(bool, u16, u32, u16, u16)> = None;
    let mut data_offset = 0u64;
    let mut data_size = 0u64;

    loop {
        let mut chunk_id = [0u8; 4];
        if file.read_exact(&mut chunk_id).is_err() {
            break;
        }
        let chunk_size = file.read_u32::<LittleEndian>()? as u64;
        let chunk_start = file.stream_position()?;

        if &chunk_id == b"fmt " {
            let format_tag = file.read_u16::<LittleEndian>()?;
            let channels = file.read_u16::<LittleEndian>()?;
            let sample_rate = file.read_u32::<LittleEndian>()?;
            let _byte_rate = file.read_u32::<LittleEndian>()?;
            let block_align = file.read_u16::<LittleEndian>()?;
            let bits_per_sample = file.read_u16::<LittleEndian>()?;

            let mut is_float = format_tag == 3;
            // Handle WAVE_FORMAT_EXTENSIBLE (0xFFFE): SubFormat GUID starts at byte 24 of fmt chunk
            if format_tag == 0xFFFE && chunk_size >= 40 {
                // Skip cbSize (2), wValidBitsPerSample (2), dwChannelMask (4) = 8 bytes
                file.seek(SeekFrom::Start(chunk_start + 24))?;
                let subformat_tag = file.read_u16::<LittleEndian>()?;
                is_float = subformat_tag == 3;
            }
            fmt = Some((is_float, channels, sample_rate, block_align, bits_per_sample));

            let next_pos = chunk_start + chunk_size + (chunk_size & 1);
            file.seek(SeekFrom::Start(next_pos))?;
        } else if &chunk_id == b"data" {
            data_offset = chunk_start;
            data_size = chunk_size;
            break;
        } else {
            let next_pos = chunk_start + chunk_size + (chunk_size & 1);
            file.seek(SeekFrom::Start(next_pos))?;
        }
    }

    let (is_float, channels, sample_rate, block_align, bits_per_sample) = match fmt {
        Some(f) => f,
        None => bail!("Missing 'fmt ' chunk in WAV file"),
    };

    Ok(WavHeader {
        sample_rate,
        channels,
        bits_per_sample,
        block_align,
        is_float,
        data_offset,
        data_size,
    })
}

pub fn read_wav_pcm(path: &str, start_sec: f64, max_duration_sec: f64) -> Result<(u32, Vec<f64>, Vec<f64>)> {
    let mut file = File::open(path)?;
    let header = parse_wav(&mut file)?;

    let bytes_per_sample = (header.bits_per_sample / 8) as usize;
    let frame_size = header.channels as usize * bytes_per_sample;
    let sample_rate = header.sample_rate;

    let start_frame = (start_sec * sample_rate as f64).round() as u64;
    let max_frames = (max_duration_sec * sample_rate as f64).round() as u64;

    let total_frames = header.data_size / frame_size as u64;
    let frames_to_read = max_frames.min(total_frames.saturating_sub(start_frame)) as usize;

    let start_offset = header.data_offset + start_frame * frame_size as u64;
    file.seek(SeekFrom::Start(start_offset))?;

    let mut left = Vec::with_capacity(frames_to_read);
    let mut right = Vec::with_capacity(frames_to_read);

    const CHUNK_TARGET_BYTES: usize = 262_144;
    let chunk_frames = (CHUNK_TARGET_BYTES / frame_size).max(1);
    let mut buf = vec![0u8; chunk_frames * frame_size];
    let mut remaining_frames = frames_to_read;
    let mut carry_len = 0usize;

    while remaining_frames > 0 {
        let want_bytes = remaining_frames.min(chunk_frames) * frame_size;
        let to_read = want_bytes.saturating_sub(carry_len);
        if to_read == 0 {
            break;
        }
        let n = file.read(&mut buf[carry_len..carry_len + to_read])?;
        if n == 0 {
            break;
        }
        let total = carry_len + n;
        let full_frames = (total / frame_size).min(remaining_frames);
        for frame_idx in 0..full_frames {
            let base = frame_idx * frame_size;
            let l_sample = parse_sample(&buf[base..base + bytes_per_sample], header.bits_per_sample, header.is_float);
            let r_sample = if header.channels >= 2 {
                parse_sample(&buf[base + bytes_per_sample..base + 2 * bytes_per_sample], header.bits_per_sample, header.is_float)
            } else {
                l_sample
            };
            left.push(l_sample);
            right.push(r_sample);
        }
        remaining_frames -= full_frames;
        let consumed = full_frames * frame_size;
        carry_len = total - consumed;
        if carry_len > 0 {
            buf.copy_within(consumed..total, 0);
        }
    }

    Ok((sample_rate, left, right))
}

/// Read arbitrary-channel WAV PCM samples (e.g. 1ch mono, 2ch stereo, or 4ch True-Stereo LL/LR/RL/RR IR).
pub fn read_wav_pcm_multichannel(path: &str, start_sec: f64, max_duration_sec: f64) -> Result<(u32, Vec<Vec<f64>>)> {
    let mut file = File::open(path)?;
    let header = parse_wav(&mut file)?;

    let ch_count = (header.channels as usize).max(1);
    let bytes_per_sample = (header.bits_per_sample / 8) as usize;
    let frame_size = ch_count * bytes_per_sample;
    let sample_rate = header.sample_rate;
    if bytes_per_sample == 0 || frame_size == 0 || sample_rate == 0 {
        anyhow::bail!("Invalid WAV header parameters");
    }

    let start_frame = (start_sec * sample_rate as f64).round() as u64;
    let max_frames = (max_duration_sec * sample_rate as f64).round() as u64;
    let total_frames = header.data_size / frame_size as u64;
    let frames_to_read = max_frames.min(total_frames.saturating_sub(start_frame)) as usize;

    let start_offset = header.data_offset + start_frame * frame_size as u64;
    file.seek(SeekFrom::Start(start_offset))?;

    let mut channels = vec![Vec::with_capacity(frames_to_read); ch_count];
    const CHUNK_TARGET_BYTES: usize = 262_144;
    let chunk_frames = (CHUNK_TARGET_BYTES / frame_size).max(1);
    let mut buf = vec![0u8; chunk_frames * frame_size];
    let mut remaining_frames = frames_to_read;
    let mut carry_len = 0usize;

    while remaining_frames > 0 {
        let want_bytes = remaining_frames.min(chunk_frames) * frame_size;
        let to_read = want_bytes.saturating_sub(carry_len);
        if to_read == 0 {
            break;
        }
        let n = file.read(&mut buf[carry_len..carry_len + to_read])?;
        if n == 0 {
            break;
        }
        let total = carry_len + n;
        let full_frames = (total / frame_size).min(remaining_frames);
        for frame_idx in 0..full_frames {
            let base = frame_idx * frame_size;
            for c in 0..ch_count {
                let off = base + c * bytes_per_sample;
                channels[c].push(parse_sample(
                    &buf[off..off + bytes_per_sample],
                    header.bits_per_sample,
                    header.is_float,
                ));
            }
        }
        remaining_frames -= full_frames;
        let consumed = full_frames * frame_size;
        carry_len = total - consumed;
        if carry_len > 0 {
            buf.copy_within(consumed..total, 0);
        }
    }

    Ok((sample_rate, channels))
}

/// Stream decoded WAV PCM samples in bounded chunks so callers can analyze arbitrarily
/// long audio files in O(1) memory and abort early if `on_chunk` returns `false`.
pub fn stream_wav_pcm<F>(path: &str, on_chunk: F) -> Result<u32>
where
    F: FnMut(u32, &[f64], &[f64]) -> bool,
{
    stream_wav_pcm_from(path, 0.0, on_chunk)
}

/// Same as `stream_wav_pcm`, starting `start_sec` seconds into the file.
pub fn stream_wav_pcm_from<F>(path: &str, start_sec: f64, mut on_chunk: F) -> Result<u32>
where
    F: FnMut(u32, &[f64], &[f64]) -> bool,
{
    let mut file = File::open(path)?;
    let header = parse_wav(&mut file)?;
    if header.bits_per_sample == 0 || header.channels == 0 || header.sample_rate == 0 {
        anyhow::bail!("Invalid WAV header parameters");
    }

    let bytes_per_sample = (header.bits_per_sample / 8) as usize;
    let frame_size = header.channels as usize * bytes_per_sample;
    if frame_size == 0 {
        anyhow::bail!("Invalid WAV frame size");
    }

    let total_frames = header.data_size / frame_size as u64;
    let start_frame = ((start_sec.max(0.0) * header.sample_rate as f64).round() as u64).min(total_frames);
    file.seek(SeekFrom::Start(header.data_offset + start_frame * frame_size as u64))?;

    const CHUNK_FRAMES: usize = 4096;
    let mut buf = vec![0u8; CHUNK_FRAMES * frame_size];
    let mut left = Vec::with_capacity(CHUNK_FRAMES);
    let mut right = Vec::with_capacity(CHUNK_FRAMES);
    let mut remaining = total_frames - start_frame;

    while remaining > 0 {
        let to_read_frames = (remaining as usize).min(CHUNK_FRAMES);
        let bytes_target = to_read_frames * frame_size;
        let bytes_read = file.read(&mut buf[..bytes_target])?;
        if bytes_read == 0 {
            break;
        }
        let actual_frames = bytes_read / frame_size;
        if actual_frames == 0 {
            break;
        }

        left.clear();
        right.clear();
        for frame_idx in 0..actual_frames {
            let base = frame_idx * frame_size;
            let l_sample = parse_sample(&buf[base..base + bytes_per_sample], header.bits_per_sample, header.is_float);
            let r_sample = if header.channels >= 2 {
                parse_sample(&buf[base + bytes_per_sample..base + 2 * bytes_per_sample], header.bits_per_sample, header.is_float)
            } else {
                l_sample
            };
            left.push(l_sample);
            right.push(r_sample);
        }

        remaining = remaining.saturating_sub(actual_frames as u64);
        if !on_chunk(header.sample_rate, &left, &right) {
            break;
        }
    }

    Ok(header.sample_rate)
}

#[inline]
fn parse_sample(buf: &[u8], bits: u16, is_float: bool) -> f64 {
    if is_float {
        if bits == 32 {
            let mut b = [0u8; 4];
            b.copy_from_slice(buf);
            f32::from_le_bytes(b) as f64
        } else if bits == 64 {
            let mut b = [0u8; 8];
            b.copy_from_slice(buf);
            f64::from_le_bytes(b)
        } else {
            0.0
        }
    } else {
        match bits {
            16 => {
                let v = i16::from_le_bytes([buf[0], buf[1]]) as f64;
                v / 32768.0
            }
            24 => {
                // 24-bit sign-extended
                let b = [buf[0], buf[1], buf[2]];
                let raw = (b[0] as i32) | ((b[1] as i32) << 8) | ((b[2] as i8 as i32) << 16);
                raw as f64 / 8388608.0
            }
            32 => {
                let mut b = [0u8; 4];
                b.copy_from_slice(buf);
                let v = i32::from_le_bytes(b) as f64;
                v / 2147483648.0
            }
            _ => 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_read_wav_pcm_multichannel_4ch() {
        let tmp = std::env::temp_dir().join("roo_test_4ch_ir.wav");
        let frames = 8usize;
        let channels = 4u16;
        let data_size = (frames * channels as usize * 2) as u32;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_size).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&channels.to_le_bytes());
        wav.extend_from_slice(&48000u32.to_le_bytes());
        wav.extend_from_slice(&(48000u32 * 8).to_le_bytes());
        wav.extend_from_slice(&8u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_size.to_le_bytes());
        for f in 0..frames {
            let v0 = (f as i16 + 1) * 1000;
            let v1 = -v0;
            let v2 = v0 / 2;
            let v3 = -v2;
            for v in [v0, v1, v2, v3] {
                wav.extend_from_slice(&v.to_le_bytes());
            }
        }
        std::fs::write(&tmp, &wav).unwrap();

        let (sr, chs) = read_wav_pcm_multichannel(tmp.to_str().unwrap(), 0.0, 10.0).unwrap();
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(sr, 48000);
        assert_eq!(chs.len(), 4);
        for c in &chs {
            assert_eq!(c.len(), frames);
        }
        assert!((chs[0][0] - (1000.0 / 32768.0)).abs() < 1e-6);
        assert!((chs[1][0] + (1000.0 / 32768.0)).abs() < 1e-6);
        assert!((chs[2][0] - (500.0 / 32768.0)).abs() < 1e-6);
        assert!((chs[3][0] + (500.0 / 32768.0)).abs() < 1e-6);
    }
}
