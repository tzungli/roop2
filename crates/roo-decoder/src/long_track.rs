//! Bounded-memory access to tracks that are too long to decode into RAM in one piece.

use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use anyhow::Result;
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};

use crate::*;

/// Longest stretch of a track that is decoded into RAM in one piece. Anything after it is decoded
/// in windows by [`stream_pcm_windows`].
pub const MAX_IN_RAM_SECS: f64 = 3600.0;

/// Seconds dropped from the end of the in-RAM part, so that the windows can take over from audio
/// that is unaffected by the artificial end of that part.
const JOIN_MARGIN_SECS: usize = 64;

/// Raw frames kept from the in-RAM part to locate the join sample-accurately.
const ALIGN_FRAMES: usize = 4096;

fn ext_of(path: &str) -> String {
    Path::new(path).extension().and_then(|s| s.to_str()).unwrap_or("").to_lowercase()
}

fn open_symphonia_source(path: &str, ext: &str) -> Result<MediaSourceStream> {
    let options = MediaSourceStreamOptions { buffer_len: 262_144 };
    let mut file = File::open(path)?;
    if ext == "flac" {
        // TIDAL wraps FLAC in CMAF ISO-BMFF
        let mut head = [0u8; 16];
        if file.read_exact(&mut head).is_ok() && is_isobmff(&head) {
            if let Some(raw) = extract_flac_from_isobmff(&std::fs::read(path)?) {
                return Ok(MediaSourceStream::new(Box::new(Cursor::new(raw)), options));
            }
        }
        file.seek(SeekFrom::Start(0))?;
    }
    Ok(MediaSourceStream::new(Box::new(file), options))
}

/// Decoded PCM sample rate and total frame count, without decoding the audio.
pub fn probe_pcm_frames(path: &str) -> Result<(u32, u64)> {
    let ext = ext_of(path);
    match ext.as_str() {
        "wav" => {
            let mut file = File::open(path)?;
            let h = parse_wav(&mut file)?;
            let frame_size = h.channels as u64 * (h.bits_per_sample / 8) as u64;
            if frame_size == 0 {
                anyhow::bail!("Invalid WAV frame size");
            }
            let bytes = h.data_size.min(file.metadata()?.len().saturating_sub(h.data_offset));
            Ok((h.sample_rate, bytes / frame_size))
        }
        "aiff" | "aif" | "aifc" => {
            let h = parse_aiff(&mut File::open(path)?)?;
            Ok((h.sample_rate, h.num_sample_frames as u64))
        }
        "dsf" => {
            let info = parse_dsf(&mut File::open(path)?)?;
            let decim = DsdToPcmDecimator::new(info.dsd_rate);
            Ok((decim.out_rate, info.sample_count as u64 / (decim.r_cic as u64 * 4)))
        }
        "dff" => {
            let info = parse_dff(&mut File::open(path)?)?;
            let decim = DsdToPcmDecimator::new(info.dsd_rate);
            let samples = info.data_size as u64 / (info.channels as u64).max(1) * 8;
            Ok((decim.out_rate, samples / (decim.r_cic as u64 * 4)))
        }
        _ => probe_symphonia_frames(open_symphonia_source(path, &ext)?, Some(&ext)),
    }
}

/// Sample rate and bits per sample of a file with integer PCM. `None` for lossy, floating point and DSD files.
pub fn probe_pcm_bits(path: &str) -> Option<(u32, u16)> {
    let ext = ext_of(path);
    let (rate, bits) = match ext.as_str() {
        "wav" => {
            let h = parse_wav(&mut File::open(path).ok()?).ok()?;
            (h.sample_rate, if h.is_float { 0 } else { h.bits_per_sample })
        }
        "aiff" | "aif" | "aifc" => {
            let h = parse_aiff(&mut File::open(path).ok()?).ok()?;
            (h.sample_rate, h.bits_per_sample)
        }
        "dsf" | "dff" => return None,
        _ => probe_symphonia_bits(open_symphonia_source(path, &ext).ok()?, Some(&ext))?,
    };
    (rate > 0 && bits > 0).then_some((rate, bits))
}

/// Like [`stream_pcm_chunks`], starting `start_sec` seconds into the track.
pub fn stream_pcm_chunks_from<F>(path: &str, start_sec: f64, on_chunk: F) -> Result<u32>
where
    F: FnMut(u32, &[f64], &[f64]) -> bool,
{
    let ext = ext_of(path);
    match ext.as_str() {
        "wav" => stream_wav_pcm_from(path, start_sec, on_chunk),
        "aiff" | "aif" | "aifc" => stream_aiff_pcm_from(path, start_sec, on_chunk),
        "dsf" => stream_dsf_pcm_from(path, start_sec, on_chunk),
        "dff" => stream_dff_pcm_from(path, start_sec, on_chunk),
        _ => stream_symphonia_pcm_from_mss(open_symphonia_source(path, &ext)?, Some(&ext), start_sec, on_chunk),
    }
}

/// The part of a track that follows its in-RAM part.
#[derive(Clone)]
pub struct LongTail {
    /// Frames of the in-RAM part to keep (a whole number of seconds); the tail starts right after.
    pub join_frame: usize,
    /// Frames from the join to the end of the track.
    pub frames: usize,
    sample_rate: u32,
    join_sec: f64,
    align_l: Vec<f64>,
    align_r: Vec<f64>,
}

impl LongTail {
    /// `left` / `right` are the raw samples returned by `read_pcm_samples(path, start_sec, MAX_IN_RAM_SECS)`.
    /// Returns `None` when they already reach the end of the track.
    pub fn detect(path: &str, start_sec: f64, sample_rate: u32, left: &[f64], right: &[f64]) -> Option<Self> {
        let sr = sample_rate as usize;
        if sr == 0 || left.len() + sr < MAX_IN_RAM_SECS as usize * sr {
            return None;
        }
        let (probed_rate, total) = probe_pcm_frames(path).ok()?;
        let start_frame = (start_sec.max(0.0) * sr as f64).round() as u64;
        let remaining = total.saturating_sub(start_frame) as usize;
        if probed_rate != sample_rate || remaining <= left.len() {
            return None;
        }
        let join_secs = left.len() / sr - JOIN_MARGIN_SECS;
        let join_frame = join_secs * sr;
        Some(Self {
            join_frame,
            frames: remaining - join_frame,
            sample_rate,
            join_sec: start_sec.max(0.0) + join_secs as f64,
            align_l: left[join_frame - ALIGN_FRAMES..join_frame].to_vec(),
            align_r: right[join_frame - ALIGN_FRAMES..join_frame].to_vec(),
        })
    }

    /// Position of the join inside a freshly decoded buffer. Seeking may land a little off in some
    /// formats, so look for the samples that precede the join, nearest to `expected` first.
    fn locate_join(&self, l: &[f64], r: &[f64], expected: usize) -> usize {
        let matches = |end: usize| {
            let start = end - ALIGN_FRAMES;
            let same = |a: &[f64], b: &[f64]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6);
            same(&l[start..end], &self.align_l) && same(&r[start..end], &self.align_r)
        };
        for d in 0..=self.sample_rate as usize {
            for end in [expected.checked_sub(d), Some(expected + d)].into_iter().flatten() {
                if end >= ALIGN_FRAMES && end <= l.len() && matches(end) {
                    return end;
                }
            }
        }
        expected.min(l.len())
    }

    /// Decode the tail in windows of `chunk_secs`, each with up to `pre_secs` / `post_secs` of
    /// surrounding audio so that filters can settle. `on_window(left, right, pre_frames, chunk_frames)`
    /// returns `false` to stop.
    pub fn stream_windows<F>(
        &self,
        path: &str,
        chunk_secs: usize,
        pre_secs: usize,
        post_secs: usize,
        cancelled: &AtomicBool,
        mut on_window: F,
    ) -> Result<()>
    where
        F: FnMut(&[f64], &[f64], usize, usize) -> bool,
    {
        let sr = self.sample_rate as usize;
        let (chunk, pre, post) = (chunk_secs * sr, pre_secs * sr, post_secs * sr);
        let open_sec = (self.join_sec - pre_secs as f64 - 2.0).max(0.0);
        let expected = ((self.join_sec - open_sec) * sr as f64).round() as usize;

        let (mut buf_l, mut buf_r) = (Vec::new(), Vec::new());
        let mut pos: Option<usize> = None; // buffer index of the next frame to deliver
        let mut left_to_do = self.frames;
        let mut stopped = false;

        let mut deliver = |buf_l: &mut Vec<f64>, buf_r: &mut Vec<f64>, pos: &mut Option<usize>, at_end: bool| -> bool {
            if pos.is_none() {
                if !at_end && buf_l.len() < expected + sr {
                    return true;
                }
                *pos = Some(self.locate_join(buf_l, buf_r, expected));
            }
            while let Some(p) = *pos {
                let avail = buf_l.len() - p;
                if left_to_do == 0 || avail == 0 || (!at_end && avail < (chunk + post).min(left_to_do)) {
                    break;
                }
                let n = chunk.min(left_to_do).min(avail);
                let from = p.saturating_sub(pre);
                let to = (p + n + post).min(buf_l.len());
                if !on_window(&buf_l[from..to], &buf_r[from..to], p - from, n) {
                    return false;
                }
                left_to_do -= n;
                let drop = (p + n).saturating_sub(pre);
                buf_l.drain(..drop);
                buf_r.drain(..drop);
                *pos = Some(p + n - drop);
            }
            left_to_do > 0
        };

        stream_pcm_chunks_from(path, open_sec, |_, l, r| {
            buf_l.extend_from_slice(l);
            buf_r.extend_from_slice(r);
            stopped = cancelled.load(Ordering::Relaxed) || !deliver(&mut buf_l, &mut buf_r, &mut pos, false);
            !stopped
        })?;
        if !stopped {
            deliver(&mut buf_l, &mut buf_r, &mut pos, true);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_long_tail_continues_sample_accurately_past_the_in_ram_limit() {
        let rate = 8000u32;
        let frames = rate as usize * 3700 + 123;
        let data_bytes = (frames * 2) as u32;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames as u32 {
            wav.extend_from_slice(&((i.wrapping_mul(2_654_435_761) >> 16) as u16).to_le_bytes());
        }
        let tmp = std::env::temp_dir().join(format!("roo_test_long_tail_{}.wav", std::process::id()));
        std::fs::write(&tmp, &wav).unwrap();
        let path = tmp.to_string_lossy().to_string();

        for start_sec in [0.0, 10.5] {
            let (sr, l, r) = read_pcm_samples(&path, start_sec, MAX_IN_RAM_SECS).unwrap();
            let tail = LongTail::detect(&path, start_sec, sr, &l, &r).expect("track exceeds the in-RAM limit");
            let mut joined = l[..tail.join_frame].to_vec();
            tail.stream_windows(&path, 60, 5, 2, &AtomicBool::new(false), |wl, _, pre, n| {
                joined.extend_from_slice(&wl[pre..pre + n]);
                true
            })
            .unwrap();

            let (_, whole, _) = read_pcm_samples(&path, start_sec, 1e6).unwrap();
            assert_eq!(joined.len(), whole.len());
            assert!(joined == whole, "tail must match a continuous decode (start {start_sec})");
        }

        // Within the limit there is no tail.
        let (sr, l, r) = read_pcm_samples(&path, 200.0, MAX_IN_RAM_SECS).unwrap();
        assert!(LongTail::detect(&path, 200.0, sr, &l, &r).is_none());
        let _ = std::fs::remove_file(&tmp);
    }
}
