//! Untouched DSD files from any position. The samples come straight from the file behind a new header,
//! because a player cannot start in the middle of a DSF or DSDIFF file by itself.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use anyhow::{bail, Result};
use axum::http::{header, HeaderValue};
use axum::response::{IntoResponse, Response};

const DSF_HEADER: usize = 92;
/// Bytes per channel in a DSF block.
const DSF_BLOCK: u64 = 4096;
const CHUNK: usize = 256 * 1024;

pub(crate) struct DsdFileStream {
    path: PathBuf,
    header: Vec<u8>,
    offset: u64,
    len: u64,
    mime: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DsdFileInfo {
    /// Bits per second and channel.
    pub rate: u32,
    /// Where the audio really starts. Only whole blocks can be sent.
    pub start_sec: f64,
    pub total_sec: f64,
}

static STREAMS: LazyLock<Mutex<HashMap<String, Arc<DsdFileStream>>>> = LazyLock::new(Default::default);

pub(crate) fn get(token: &str) -> Option<Arc<DsdFileStream>> {
    STREAMS.lock().unwrap_or_else(|e| e.into_inner()).get(token).cloned()
}

pub(crate) fn cancel(token: &str) {
    STREAMS.lock().unwrap_or_else(|e| e.into_inner()).remove(token);
}

pub(crate) fn cancel_all() {
    STREAMS.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// Offers a DSD file at `/stream/{token}/…` until the token is cancelled.
pub fn register_dsd_file_stream(token: &str, path: &Path, start_sec: f64) -> Result<DsdFileInfo> {
    let (stream, info) = open(path, start_sec.max(0.0))?;
    STREAMS.lock().unwrap_or_else(|e| e.into_inner()).insert(token.to_string(), Arc::new(stream));
    Ok(info)
}

fn open(path: &Path, start_sec: f64) -> Result<(DsdFileStream, DsdFileInfo)> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)?;
    if &magic == b"DSD " {
        open_dsf(path, file, file_len, start_sec)
    } else {
        open_dff(path, file, file_len, start_sec)
    }
}

fn open_dsf(path: &Path, mut file: File, file_len: u64, start_sec: f64) -> Result<(DsdFileStream, DsdFileInfo)> {
    let info = roo_decoder::parse_dsf(&mut file)?;
    let channels = info.channels as u64;
    if !(1..=2).contains(&channels) || info.block_size as u64 != DSF_BLOCK || info.dsd_rate == 0 || info.data_offset != DSF_HEADER as u64 {
        bail!("Unusual DSF layout");
    }
    let group = DSF_BLOCK * channels;
    let block_samples = DSF_BLOCK * 8;
    let blocks = info.data_size.min(file_len.saturating_sub(info.data_offset)) / group;
    let samples = info.sample_count.min(blocks * block_samples);
    let first = (start_sec * info.dsd_rate as f64) as u64 / block_samples;
    if first * block_samples >= samples {
        bail!("Nothing to play after {start_sec} s");
    }
    let left = samples - first * block_samples;
    let len = left.div_ceil(block_samples) * group;

    let mut header = vec![0u8; DSF_HEADER];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut header)?;
    header[12..20].copy_from_slice(&(DSF_HEADER as u64 + len).to_le_bytes());
    header[20..28].fill(0); // no tag at the end
    header[64..72].copy_from_slice(&left.to_le_bytes());
    header[84..92].copy_from_slice(&(12 + len).to_le_bytes());

    let rate = info.dsd_rate as f64;
    Ok((
        DsdFileStream { path: path.to_path_buf(), header, offset: info.data_offset + first * group, len, mime: "audio/x-dsf" },
        DsdFileInfo { rate: info.dsd_rate, start_sec: (first * block_samples) as f64 / rate, total_sec: samples as f64 / rate },
    ))
}

fn open_dff(path: &Path, mut file: File, file_len: u64, start_sec: f64) -> Result<(DsdFileStream, DsdFileInfo)> {
    let info = roo_decoder::parse_dff(&mut file)?;
    let channels = info.channels as u64;
    if !(1..=2).contains(&channels) || info.dsd_rate == 0 {
        bail!("Unusual DSDIFF layout");
    }
    let octets = info.data_size.min(file_len.saturating_sub(info.data_offset)) / channels;
    // Players take 32 bits at a time
    let first = (start_sec * info.dsd_rate as f64 / 8.0) as u64 / 4 * 4;
    if first >= octets {
        bail!("Nothing to play after {start_sec} s");
    }
    let len = (octets - first) * channels;
    let rate = info.dsd_rate as f64 / 8.0;
    Ok((
        DsdFileStream {
            path: path.to_path_buf(),
            header: dff_header(info.dsd_rate, info.channels, len),
            offset: info.data_offset + first * channels,
            len,
            mime: "audio/x-dff",
        },
        DsdFileInfo { rate: info.dsd_rate, start_sec: first as f64 / rate, total_sec: octets as f64 / rate },
    ))
}

fn dff_header(rate: u32, channels: u16, data_len: u64) -> Vec<u8> {
    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&id[..], &(body.len() as u64).to_be_bytes(), body].concat()
    }
    let names: &[u8] = if channels == 1 { b"C   " } else { b"SLFTSRGT" };
    let prop = [
        b"SND ".to_vec(),
        chunk(b"FS  ", &rate.to_be_bytes()),
        chunk(b"CHNL", &[&channels.to_be_bytes()[..], names].concat()),
        chunk(b"CMPR", b"DSD \x0enot compressed\0"),
    ]
    .concat();
    let inner = [b"DSD ".to_vec(), chunk(b"FVER", &[1, 5, 0, 0]), chunk(b"PROP", &prop), b"DSD ".to_vec(), data_len.to_be_bytes().to_vec()].concat();
    [b"FRM8".to_vec(), (inner.len() as u64 + data_len).to_be_bytes().to_vec(), inner].concat()
}

pub(crate) fn serve(token: &str, stream: Arc<DsdFileStream>) -> Response {
    let total = stream.header.len() as u64 + stream.len;
    let mime = stream.mime;
    let start = (stream, token.to_string(), None::<File>, 0u64);
    let body = futures_util::stream::unfold(start, |(stream, token, file, sent)| async move {
        // A released stream ends here, so that a player that hangs does not keep the file open
        if get(&token).is_none() {
            return None;
        }
        let Some(mut file) = file else {
            let opened = File::open(&stream.path).and_then(|mut f| f.seek(SeekFrom::Start(stream.offset)).map(|_| f));
            return match opened {
                Ok(f) => {
                    let head = bytes::Bytes::from(stream.header.clone());
                    Some((Ok(head), (stream, token, Some(f), 0)))
                }
                Err(e) => Some((Err(e), (stream, token, None, u64::MAX))),
            };
        };
        let want = stream.len.saturating_sub(sent).min(CHUNK as u64) as usize;
        if want == 0 {
            return None;
        }
        let read = tokio::task::spawn_blocking(move || {
            let mut buf = vec![0u8; want];
            file.read_exact(&mut buf).map(|_| (file, buf))
        })
        .await
        .unwrap_or_else(|e| Err(std::io::Error::other(e)));
        match read {
            Ok((file, buf)) => Some((Ok(bytes::Bytes::from(buf)), (stream, token, Some(file), sent + want as u64))),
            Err(e) => {
                cancel(&token);
                Some((Err(e), (stream, token, None, sent)))
            }
        }
    });
    let mut resp = axum::body::Body::from_stream(body).into_response();
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    resp.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from(total));
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str, data: &[u8]) -> Self {
            let path = std::env::temp_dir().join(format!("roo_dsd_stream_{}_{name}", std::process::id()));
            std::fs::write(&path, data).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 4096) as u8).collect()
    }

    /// What a player receives, as a file.
    fn received(path: &Path, start: f64) -> (Vec<u8>, DsdFileInfo) {
        let (s, info) = open(path, start).unwrap();
        let mut f = File::open(&s.path).unwrap();
        f.seek(SeekFrom::Start(s.offset)).unwrap();
        let mut body = vec![0u8; s.len as usize];
        f.read_exact(&mut body).unwrap();
        ([s.header.clone(), body].concat(), info)
    }

    #[test]
    fn dsf_starts_at_a_block_and_drops_the_tag() {
        let (rate, blocks) = (2_822_400u32, 200usize);
        let data = pattern(blocks * 8192);
        let samples = blocks as u64 * 32768 - 1000;
        let mut file = roo_dsp::build_dsf_header(92 + data.len() as u64, rate, samples, 4096);
        file.extend_from_slice(&data);
        file.extend_from_slice(b"ID3 tag");
        let f = Temp::new("a.dsf", &file);

        let (all, info) = received(&f.0, 0.0);
        assert!(all[92..] == data[..]);
        assert_eq!((info.rate, info.start_sec, info.total_sec), (rate, 0.0, samples as f64 / rate as f64));

        let (part, info) = received(&f.0, 1.0);
        let first = 2_822_400 / 32768;
        assert!(part[92..] == data[first * 8192..]);
        assert!(info.start_sec <= 1.0 && info.start_sec > 0.98);
        let parsed = roo_decoder::parse_dsf(&mut std::io::Cursor::new(&part)).unwrap();
        assert_eq!(parsed.sample_count, samples - first as u64 * 32768);
        assert_eq!(parsed.data_size as usize, part.len() - 92);
        assert!(open(&f.0, 60.0).is_err());
    }

    #[test]
    fn dff_header_is_valid_from_any_position() {
        let data = pattern(2 * 352_800);
        let mut file = dff_header(2_822_400, 2, data.len() as u64);
        file.extend_from_slice(&data);
        let f = Temp::new("a.dff", &file);
        for (start, skip) in [(0.0, 0), (0.5, 352_800)] {
            let (got, info) = received(&f.0, start);
            let parsed = roo_decoder::parse_dff(&mut std::io::Cursor::new(&got)).unwrap();
            assert_eq!((parsed.dsd_rate, parsed.channels, parsed.data_size as usize), (2_822_400, 2, data.len() - skip));
            assert!(got[parsed.data_offset as usize..] == data[skip..]);
            assert_eq!((info.start_sec, info.total_sec), (start, 1.0));
        }
    }
}
