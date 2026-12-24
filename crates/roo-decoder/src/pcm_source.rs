//! Sequential access to tracks whose exact length is known up front, so that playback can start
//! before the whole track has been decoded.

use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::Arc;
use anyhow::Result;
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};

use crate::*;

#[derive(Clone)]
enum Length {
    /// Linear or lossless PCM: frames in the file.
    Pcm(u64),
    /// DSF is read in whole blocks and flushed at the end.
    Dsf { blocks: u64, block_bits: u64, dsd_rate: u32, decimation: u64, flush_bits: u64 },
    Dff { octets: u64, dsd_rate: u32, decimation: u64 },
}

/// WAV, AIFF, FLAC, DSF or DFF file. Decodes to exactly the same samples as [`read_pcm_samples`].
#[derive(Clone)]
pub struct PcmSource {
    path: String,
    /// FLAC extracted from TIDAL's CMAF wrapping, shared by all readers.
    unwrapped: Option<Arc<[u8]>>,
    length: Length,
    pub sample_rate: u32,
}

impl PcmSource {
    /// `None` for formats that cannot be seeked sample-accurately or do not state an exact length.
    pub fn open(path: &str) -> Option<Self> {
        let ext = Path::new(path).extension()?.to_str()?.to_lowercase();
        let mut file = File::open(path).ok()?;
        let file_len = file.metadata().ok()?.len();
        let mut unwrapped = None;
        let (sample_rate, length) = match ext.as_str() {
            "wav" => {
                let (rate, frames) = probe_pcm_frames(path).ok()?;
                (rate, Length::Pcm(frames))
            }
            "aiff" | "aif" | "aifc" => {
                let h = parse_aiff(&mut file).ok()?;
                let frame_size = h.channels as u64 * (h.bits_per_sample / 8) as u64;
                let available = file_len.saturating_sub(h.data_offset).checked_div(frame_size)?;
                (h.sample_rate, Length::Pcm((h.num_sample_frames as u64).min(available)))
            }
            "flac" => {
                let mut head = [0u8; 16];
                file.read_exact(&mut head).ok()?;
                if is_isobmff(&head) {
                    unwrapped = Some(Arc::from(extract_flac_from_isobmff(&std::fs::read(path).ok()?)?));
                }
                let (rate, frames) = probe_symphonia_frames(open_flac(path, unwrapped.as_ref()).ok()?, Some("flac")).ok()?;
                (rate, Length::Pcm(frames))
            }
            "dsf" => {
                let info = parse_dsf(&mut file).ok()?;
                let decim = DsdToPcmDecimator::new(info.dsd_rate);
                let block_bits = info.block_size as u64 * 8;
                let group = info.block_size as u64 * (info.channels as u64).max(1);
                let blocks = info
                    .sample_count
                    .div_ceil(block_bits.max(1))
                    .min(file_len.saturating_sub(info.data_offset).checked_div(group)?);
                let length = Length::Dsf {
                    blocks,
                    block_bits,
                    dsd_rate: info.dsd_rate,
                    decimation: decim.r_cic as u64 * 4,
                    flush_bits: decim.flush_octets() as u64 * 8,
                };
                (decim.out_rate, length)
            }
            "dff" => {
                let info = parse_dff(&mut file).ok()?;
                let decim = DsdToPcmDecimator::new(info.dsd_rate);
                let bytes = info.data_size.min(file_len.saturating_sub(info.data_offset));
                let length = Length::Dff {
                    octets: bytes / (info.channels as u64).max(1),
                    dsd_rate: info.dsd_rate,
                    decimation: decim.r_cic as u64 * 4,
                };
                (decim.out_rate, length)
            }
            _ => return None,
        };
        (sample_rate > 0).then(|| Self { path: path.to_string(), unwrapped, length, sample_rate })
    }

    /// Frames delivered by [`Self::stream_from`] when starting at `start_sec`.
    pub fn frames_from(&self, start_sec: f64) -> usize {
        let start = start_sec.max(0.0);
        let frames = match self.length {
            Length::Pcm(frames) => frames.saturating_sub((start * self.sample_rate as f64).round() as u64),
            Length::Dsf { blocks, block_bits, dsd_rate, decimation, flush_bits } => {
                let first = ((start * dsd_rate as f64) / block_bits as f64).floor() as u64;
                match blocks.saturating_sub(first) {
                    0 => 0,
                    n => (n * block_bits + flush_bits) / decimation,
                }
            }
            Length::Dff { octets, dsd_rate, decimation } => {
                let first = ((start * dsd_rate as f64) / 8.0).floor() as u64;
                octets.saturating_sub(first) * 8 / decimation
            }
        };
        frames as usize
    }

    /// Where to start decoding to leave out at most the first `frames` of a decode from `start_sec`:
    /// the new start, and how many frames are left out. The rest is the same audio, apart from the
    /// first moments of DSD.
    pub fn skip_frames(&self, start_sec: f64, frames: usize) -> (f64, usize) {
        let start = start_sec.max(0.0);
        let frames = frames as u64;
        // Aim at the middle of a DSD block, so that rounding cannot end up in the one before
        let (sec, skipped) = match self.length {
            Length::Pcm(_) => {
                let first = (start * self.sample_rate as f64).round() as u64;
                ((first + frames) as f64 / self.sample_rate as f64, frames)
            }
            Length::Dsf { block_bits, dsd_rate, decimation, .. } => {
                let per_block = block_bits / decimation;
                if per_block == 0 || block_bits % decimation != 0 {
                    return (start_sec, 0);
                }
                let blocks = frames / per_block;
                let first = ((start * dsd_rate as f64) / block_bits as f64).floor() as u64;
                (((first + blocks) as f64 + 0.5) * block_bits as f64 / dsd_rate as f64, blocks * per_block)
            }
            Length::Dff { dsd_rate, decimation, .. } => {
                let first = ((start * dsd_rate as f64) / 8.0).floor() as u64;
                let frames = frames / 8 * 8;
                (((first + frames * decimation / 8) as f64 + 0.5) * 8.0 / dsd_rate as f64, frames)
            }
        };
        if skipped == 0 { (start_sec, 0) } else { (sec, skipped as usize) }
    }

    /// Decode from `start_sec` to the end, or until `on_chunk(left, right)` returns `false`.
    pub fn stream_from<F>(&self, start_sec: f64, mut on_chunk: F) -> Result<()>
    where
        F: FnMut(&[f64], &[f64]) -> bool,
    {
        if let Some(flac) = &self.unwrapped {
            let mss = open_flac(&self.path, Some(flac))?;
            stream_symphonia_pcm_from_mss(mss, Some("flac"), start_sec, |_, l, r| on_chunk(l, r))?;
        } else {
            stream_pcm_chunks_from(&self.path, start_sec, |_, l, r| on_chunk(l, r))?;
        }
        Ok(())
    }

    /// Read the file once so that concurrent readers are served from the OS cache instead of making
    /// a hard disk or network share seek back and forth.
    pub fn warm_os_cache(&self) {
        const MAX_BYTES: u64 = 2 << 30;
        if self.unwrapped.is_some() {
            return;
        }
        if let Ok(mut file) = File::open(&self.path) {
            if file.metadata().is_ok_and(|m| m.len() <= MAX_BYTES) {
                let mut buf = vec![0u8; 1 << 20];
                while matches!(file.read(&mut buf), Ok(n) if n > 0) {}
            }
        }
    }

    /// Decode from `start_sec` in windows of `first` and then `chunk` frames, each with up to `pre` /
    /// `post` frames of surrounding audio so that filters can settle.
    /// `on_window(left, right, pre_frames, window_frames)` returns `false` to stop.
    pub fn stream_windows<F>(
        &self,
        start_sec: f64,
        first: usize,
        chunk: usize,
        pre: usize,
        post: usize,
        mut on_window: F,
    ) -> Result<()>
    where
        F: FnMut(&[f64], &[f64], usize, usize) -> bool,
    {
        let (mut buf_l, mut buf_r) = (Vec::new(), Vec::new());
        let mut pos = 0usize;
        let mut want = first.max(1);
        let mut stopped = false;
        let mut deliver = |buf_l: &mut Vec<f64>, buf_r: &mut Vec<f64>, at_end: bool| -> bool {
            loop {
                let avail = buf_l.len() - pos;
                if avail == 0 || (!at_end && avail < want + post) {
                    return true;
                }
                let n = want.min(avail);
                let from = pos.saturating_sub(pre);
                let to = (pos + n + post).min(buf_l.len());
                if !on_window(&buf_l[from..to], &buf_r[from..to], pos - from, n) {
                    return false;
                }
                let drop = (pos + n).saturating_sub(pre);
                buf_l.drain(..drop);
                buf_r.drain(..drop);
                pos = pos + n - drop;
                want = chunk.max(1);
            }
        };
        self.stream_from(start_sec, |l, r| {
            buf_l.extend_from_slice(l);
            buf_r.extend_from_slice(r);
            stopped = !deliver(&mut buf_l, &mut buf_r, false);
            !stopped
        })?;
        if !stopped {
            deliver(&mut buf_l, &mut buf_r, true);
        }
        Ok(())
    }
}

fn open_flac(path: &str, unwrapped: Option<&Arc<[u8]>>) -> Result<MediaSourceStream> {
    let options = MediaSourceStreamOptions { buffer_len: 262_144 };
    Ok(match unwrapped {
        Some(raw) => MediaSourceStream::new(Box::new(Cursor::new(Arc::clone(raw))), options),
        None => MediaSourceStream::new(Box::new(File::open(path)?), options),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(i: u32) -> u8 {
        (i.wrapping_mul(2_654_435_761) >> 13) as u8
    }

    fn check(name: &str, bytes: Vec<u8>) {
        let tmp = std::env::temp_dir().join(format!("roo_test_pcm_source_{}_{name}", std::process::id()));
        std::fs::write(&tmp, bytes).unwrap();
        let path = tmp.to_string_lossy().to_string();
        let src = PcmSource::open(&path).unwrap();
        for start in [0.0, 0.7, 1.2345] {
            let (rate, l, r) = read_pcm_samples(&path, start, 1e6).unwrap();
            assert_eq!(src.sample_rate, rate);
            assert_eq!(src.frames_from(start), l.len(), "{name} length from {start}");
            let (mut wl, mut wr) = (Vec::new(), Vec::new());
            src.stream_windows(start, 5000, 7001, 900, 333, |a, b, pre, n| {
                wl.extend_from_slice(&a[pre..pre + n]);
                wr.extend_from_slice(&b[pre..pre + n]);
                true
            })
            .unwrap();
            assert!(wl == l && wr == r, "{name} samples from {start}");

            let (later, skipped) = src.skip_frames(start, l.len() / 2 + 1);
            assert!(skipped + 2000 > l.len() / 2 && skipped <= l.len() / 2 + 1, "{name} skipped {skipped}");
            assert_eq!(src.frames_from(later), l.len() - skipped, "{name} length after skipping from {start}");
            let mut rest = Vec::new();
            src.stream_from(later, |a, _| {
                rest.extend_from_slice(a);
                true
            })
            .unwrap();
            let settle = if name.ends_with(".wav") { 0 } else { 4000 }; // the DSD filter starts anew
            let worst = rest[settle..].iter().zip(&l[skipped + settle..]).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
            assert!(worst < 1e-9, "{name} differs by {worst} after skipping from {start}");
        }
        assert_eq!(src.frames_from(1e5), 0);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn test_pcm_source_matches_whole_file_decode() {
        // 24-bit stereo WAV whose header announces more data than the file holds
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF\xff\xff\xff\x7fWAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&44_100u32.to_le_bytes());
        wav.extend_from_slice(&(44_100u32 * 6).to_le_bytes());
        wav.extend_from_slice(&6u16.to_le_bytes());
        wav.extend_from_slice(&24u16.to_le_bytes());
        wav.extend_from_slice(b"data\x00\x00\x00\x70");
        wav.extend((0..44_100 * 6 * 2 + 600).map(noise));
        check("a.wav", wav);

        // DSD64 .dsf, 2 s plus a partly filled last block
        let samples = 2_822_400u64 * 2 + 1000;
        let blocks = samples.div_ceil(32_768);
        let data = blocks * 8192;
        let mut dsf = Vec::new();
        dsf.extend_from_slice(b"DSD ");
        dsf.extend_from_slice(&28u64.to_le_bytes());
        dsf.extend_from_slice(&(92 + data).to_le_bytes());
        dsf.extend_from_slice(&0u64.to_le_bytes());
        dsf.extend_from_slice(b"fmt ");
        dsf.extend_from_slice(&52u64.to_le_bytes());
        for v in [1u32, 0, 2, 2, 2_822_400, 1] {
            dsf.extend_from_slice(&v.to_le_bytes());
        }
        dsf.extend_from_slice(&samples.to_le_bytes());
        dsf.extend_from_slice(&4096u32.to_le_bytes());
        dsf.extend_from_slice(&0u32.to_le_bytes());
        dsf.extend_from_slice(b"data");
        dsf.extend_from_slice(&(12 + data).to_le_bytes());
        dsf.extend((0..data as u32).map(noise));
        check("b.dsf", dsf);
    }
}
