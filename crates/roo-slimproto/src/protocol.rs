//! SlimProto messages, as far as a Squeezelite player needs them.
//!
//! Server to player: u16 length, 4-byte opcode, payload. Player to server: 4-byte opcode, u32
//! length, payload. All numbers are big-endian.

use std::net::IpAddr;

use anyhow::{bail, Result};

/// Longest message accepted from a player. The longest real ones carry HTTP headers (4 KiB).
pub const MAX_CLIENT_PACKET: u32 = 16 * 1024;

/// Volume steps are half a decibel, so 1% is -49.5 dB and 100% leaves the samples untouched.
const VOLUME_STEP_DB: f64 = 0.5;
const UNITY_GAIN: u32 = 0x1_0000;

const PCM_RATES: [(u32, u8); 13] = [
    (44_100, b'3'),
    (48_000, b'4'),
    (32_000, b'2'),
    (96_000, b'9'),
    (88_200, b':'),
    (176_400, b';'),
    (192_000, b'<'),
    (352_800, b'='),
    (384_000, b'>'),
    (705_600, b'@'),
    (768_000, b'A'),
    (22_050, b'1'),
    (24_000, b'8'),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PcmFormat {
    pub rate: u32,
    pub bits: u16,
}

impl PcmFormat {
    pub fn is_supported(&self) -> bool {
        rate_code(self.rate).is_some() && matches!(self.bits, 16 | 24 | 32)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFormat {
    Pcm(PcmFormat),
    /// A DSF or DSDIFF file. The player sends it on as native DSD or DoP, as set there.
    Dsd { rate: u32 },
}

impl AudioFormat {
    pub fn rate(&self) -> u32 {
        match self {
            Self::Pcm(f) => f.rate,
            Self::Dsd { rate } => *rate,
        }
    }

    pub fn is_dsd(&self) -> bool {
        matches!(self, Self::Dsd { .. })
    }

    /// The output of the player does not stop between two streams of these formats.
    pub fn follows(&self, previous: &Self) -> bool {
        self.is_dsd() == previous.is_dsd() && self.rate() == previous.rate()
    }
}

/// Native DSD leaves the player in groups of 32 bits, whose rate counts as the sample rate. Above
/// its highest rate the player would turn the DSD into PCM by itself.
pub fn dsd_fits(dsd_rate: u32, max: u32) -> bool {
    dsd_rate / 32 <= max
}

fn rate_code(rate: u32) -> Option<u8> {
    PCM_RATES.iter().find(|(r, _)| *r == rate).map(|(_, c)| *c)
}

/// The highest rate of the same family (44.1 or 48 kHz) that is neither above `rate` nor `max`.
pub fn fit_rate(rate: u32, max: u32) -> u32 {
    let base = if rate % 11_025 == 0 { 44_100 } else { 48_000 };
    let limit = rate.min(max);
    [16, 8, 4, 2].iter().map(|m| base * m).find(|r| *r <= limit).unwrap_or(base)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    pub device_kind: u8,
    pub mac: String,
    /// The player lost the connection for a moment and may still be playing.
    pub reconnect: bool,
    pub model: String,
    pub max_rate: u32,
    pub takes_dsd: bool,
    /// Bit rate, for players whose highest DSD rate does not follow from `max_rate`.
    pub max_dsd_rate: Option<u32>,
    /// Where the device is, if the connection only passes through this computer.
    pub address: Option<IpAddr>,
}

impl Hello {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 10 {
            bail!("HELO is too short ({} bytes)", data.len());
        }
        let mac = data[2..8].iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":");
        // Old players stop after the MAC address, newer ones add a UUID and a list of capabilities
        let channels = data.get(24..26).map_or(0, |b| u16::from_be_bytes([b[0], b[1]]));
        let caps = String::from_utf8_lossy(data.get(36..).unwrap_or(&[])).into_owned();
        let value = |key: &str| {
            caps.split(',')
                .filter_map(|c| c.split_once('='))
                .find(|(k, _)| k.trim().eq_ignore_ascii_case(key))
                .map(|(_, v)| clean_text(v))
                .filter(|v| !v.is_empty())
        };
        Ok(Self {
            device_kind: data[0],
            mac,
            reconnect: channels & 0x4000 != 0,
            model: value("ModelName").or_else(|| value("Model")).unwrap_or_else(|| "Squeezelite".to_string()),
            max_rate: value("MaxSampleRate")
                .and_then(|v| v.parse::<u32>().ok())
                .filter(|r| *r >= 44_100)
                .unwrap_or(48_000)
                .min(768_000),
            max_dsd_rate: value("MaxDsdRate").and_then(|v| v.parse().ok()),
            address: value("Address").and_then(|v| v.parse().ok()),
            takes_dsd: ["dsf", "dff"].iter().all(|k| caps.split(',').any(|c| c.trim() == *k)),
        })
    }
}

/// Text from the network that will be shown: no control characters, not too long.
fn clean_text(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(80).collect::<String>().trim().to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stat {
    pub event: [u8; 4],
    /// Bytes that are not decoded yet.
    pub stream_fullness: u32,
    pub output_fullness: u32,
    pub elapsed_ms: u32,
}

impl Stat {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 47 {
            bail!("STAT is too short ({} bytes)", data.len());
        }
        let u32_at = |i: usize| u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
        Ok(Self {
            event: [data[0], data[1], data[2], data[3]],
            stream_fullness: u32_at(11),
            output_fullness: u32_at(33),
            elapsed_ms: u32_at(43),
        })
    }
}

/// The name set on the player (`squeezelite -n`), from its answer to [`query_name`].
pub fn parse_name(data: &[u8]) -> Option<String> {
    let (id, text) = data.split_first()?;
    if *id != 0 {
        return None;
    }
    let end = text.iter().position(|b| *b == 0).unwrap_or(text.len());
    Some(clean_text(&String::from_utf8_lossy(&text[..end]))).filter(|s| !s.is_empty())
}

fn message(opcode: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(6 + payload.len());
    out.extend_from_slice(&((4 + payload.len()) as u16).to_be_bytes());
    out.extend_from_slice(opcode);
    out.extend_from_slice(payload);
    out
}

pub fn query_name() -> Vec<u8> {
    message(b"setd", &[0])
}

pub fn enable_outputs() -> Vec<u8> {
    message(b"aude", &[1, 1])
}

/// 16.16 fixed-point gain for a volume of 0 to 100.
pub fn volume_gain(volume: u32) -> u32 {
    match volume {
        0 => 0,
        v if v >= 100 => UNITY_GAIN,
        v => (UNITY_GAIN as f64 * 10f64.powf(-VOLUME_STEP_DB * (100 - v) as f64 / 20.0)).round() as u32,
    }
}

pub fn set_volume(volume: u32) -> Vec<u8> {
    let volume = volume.min(100);
    let mut p = Vec::with_capacity(18);
    // The first pair is the old 0-128 scale, which Squeezelite does not use
    let old = volume * 128 / 100;
    p.extend_from_slice(&old.to_be_bytes());
    p.extend_from_slice(&old.to_be_bytes());
    p.push(1); // the player applies the volume
    p.push(255); // no preamp
    let gain = volume_gain(volume);
    p.extend_from_slice(&gain.to_be_bytes());
    p.extend_from_slice(&gain.to_be_bytes());
    message(b"audg", &p)
}

/// Not part of SlimProto: only for the receivers that this program represents as players. It belongs
/// to the next start.
pub fn announce_song(info: &crate::SongInfo) -> Result<Vec<u8>> {
    Ok(message(b"rbnp", &serde_json::to_vec(info)?))
}

/// The same for a live source, whose title changes while it plays.
pub fn show_song(info: &crate::SongInfo) -> Result<Vec<u8>> {
    Ok(message(b"rbnl", &serde_json::to_vec(info)?))
}

/// What can be pressed on such a receiver now: "previous", "play", "pause" and "next".
pub fn controls(actions: &[String]) -> Result<Vec<u8>> {
    Ok(message(b"rbct", &serde_json::to_vec(actions)?))
}

/// Another length of the buffer in such a receiver.
pub fn set_buffer(change: &serde_json::Value) -> Result<Vec<u8>> {
    Ok(message(b"rbbf", &serde_json::to_vec(change)?))
}

pub struct StreamStart<'a> {
    pub format: AudioFormat,
    /// Compressed or raw data to collect before decoding starts.
    pub threshold_kb: u8,
    /// Audio to collect before the output starts, in tenths of a second.
    pub output_threshold: u8,
    pub port: u16,
    pub request: &'a str,
}

pub fn start_stream(s: &StreamStart) -> Result<Vec<u8>> {
    let mut p = strm(b's');
    p[1] = b'1'; // start by itself as soon as enough is buffered
    match s.format {
        AudioFormat::Pcm(f) => {
            let (Some(rate), bits @ (16 | 24 | 32)) = (rate_code(f.rate), f.bits) else {
                bail!("The player cannot take {} Hz / {} bit PCM", f.rate, f.bits);
            };
            p[2] = b'p';
            p[3] = b'0' + (bits / 8 - 1) as u8;
            p[4] = rate;
            p[5] = b'2';
            p[6] = b'1'; // little-endian
        }
        // Everything else is in the header of the file
        AudioFormat::Dsd { .. } => p[2] = b'd',
    }
    p[7] = s.threshold_kb;
    p[12] = s.output_threshold;
    // Bytes 14..18 are the replay gain; zero means the player does not change the level
    p[18..20].copy_from_slice(&s.port.to_be_bytes());
    // Bytes 20..24 are the server address; zero means the address of this connection
    p.extend_from_slice(s.request.as_bytes());
    Ok(message(b"strm", &p))
}

fn strm(command: u8) -> Vec<u8> {
    let mut p = vec![0u8; 24];
    p[0] = command;
    p[1] = b'0';
    p[2] = b'p';
    p[3..7].fill(b'?');
    p[10] = b'0';
    p
}

pub fn pause() -> Vec<u8> {
    message(b"strm", &strm(b'p'))
}

/// Plays silence for this long while the audio that arrives is kept.
pub fn pause_for(ms: u32) -> Vec<u8> {
    let mut p = strm(b'p');
    p[14..18].copy_from_slice(&ms.to_be_bytes());
    message(b"strm", &p)
}

pub fn resume() -> Vec<u8> {
    message(b"strm", &strm(b'u'))
}

/// Stops the playback and drops everything that is buffered.
pub fn stop() -> Vec<u8> {
    message(b"strm", &strm(b'q'))
}

pub fn query_status() -> Vec<u8> {
    message(b"strm", &strm(b't'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(caps: &str, channels: u16) -> Vec<u8> {
        let mut d = vec![12, 0, 0xdc, 0xa6, 0x32, 0x01, 0x02, 0x03];
        d.extend_from_slice(&[0; 16]);
        d.extend_from_slice(&channels.to_be_bytes());
        d.extend_from_slice(&[0; 10]);
        d.extend_from_slice(caps.as_bytes());
        d
    }

    #[test]
    fn hello_gives_address_name_and_highest_rate() {
        let h = Hello::parse(&hello("Model=squeezelite,ModelName=SqueezeLite,MaxSampleRate=192000,flc,pcm", 0x4000)).unwrap();
        assert_eq!(h.mac, "dc:a6:32:01:02:03");
        assert_eq!((h.device_kind, h.model.as_str(), h.max_rate, h.reconnect), (12, "SqueezeLite", 192_000, true));

        let old = Hello::parse(&hello("", 0)[..10]).unwrap();
        assert_eq!((old.max_rate, old.reconnect), (48_000, false));
        assert!(Hello::parse(&[12, 0, 1]).is_err());
    }

    #[test]
    fn start_message_has_the_documented_layout() {
        let m = start_stream(&StreamStart {
            format: AudioFormat::Pcm(PcmFormat { rate: 192_000, bits: 24 }),
            threshold_kb: 128,
            output_threshold: 5,
            port: 39840,
            request: "GET / HTTP/1.0\r\n\r\n",
        })
        .unwrap();
        assert_eq!(u16::from_be_bytes([m[0], m[1]]) as usize, m.len() - 2);
        assert_eq!(&m[2..6], b"strm");
        assert_eq!(&m[6..13], b"s1p2<21");
        assert_eq!((m[13], m[18]), (128, 5));
        assert_eq!(&m[20..24], &[0; 4], "the player must not apply a replay gain");
        assert_eq!(&m[24..26], &39840u16.to_be_bytes());
        assert_eq!(&m[26..30], &[0; 4]);
        assert_eq!(&m[30..], b"GET / HTTP/1.0\r\n\r\n");
    }

    #[test]
    fn dsd_is_announced_and_limited_by_the_player() {
        let start = |format| start_stream(&StreamStart { format, threshold_kb: 1, output_threshold: 1, port: 1, request: "" }).unwrap();
        assert_eq!(&start(AudioFormat::Dsd { rate: 22_579_200 })[6..13], b"s1d????");
        assert!(dsd_fits(22_579_200, 705_600) && dsd_fits(11_289_600, 384_000));
        assert!(!dsd_fits(22_579_200, 384_000) && !dsd_fits(24_576_000, 705_600));
        assert!(Hello::parse(&hello("MaxSampleRate=768000,dsf,dff,pcm", 0)).unwrap().takes_dsd);
        assert!(!Hello::parse(&hello("MaxSampleRate=768000,flc,pcm", 0)).unwrap().takes_dsd);
    }

    #[test]
    fn full_volume_leaves_samples_untouched() {
        assert_eq!(volume_gain(100), 0x1_0000);
        assert_eq!(volume_gain(0), 0);
        assert!((1..100).all(|v| volume_gain(v) > 0 && volume_gain(v) < volume_gain(v + 1)));
        let m = set_volume(250);
        assert_eq!(&m[16..24], &[0, 1, 0, 0, 0, 1, 0, 0]);
    }

    #[test]
    fn rates_stay_in_their_family() {
        assert_eq!(fit_rate(384_000, 192_000), 192_000);
        assert_eq!(fit_rate(352_800, 192_000), 176_400);
        assert_eq!(fit_rate(176_400, 48_000), 44_100);
        assert_eq!(fit_rate(96_000, 96_000), 96_000);
        assert_eq!(fit_rate(64_000, 384_000), 48_000);
        assert_eq!(fit_rate(11_289_600, 768_000), 705_600);
    }

    #[test]
    fn status_and_name_are_read() {
        let mut d = vec![0u8; 53];
        d[..4].copy_from_slice(b"STMt");
        d[11..15].copy_from_slice(&5u32.to_be_bytes());
        d[33..37].copy_from_slice(&77u32.to_be_bytes());
        d[43..47].copy_from_slice(&12_345u32.to_be_bytes());
        assert_eq!(Stat::parse(&d).unwrap(), Stat { event: *b"STMt", stream_fullness: 5, output_fullness: 77, elapsed_ms: 12_345 });
        assert!(Stat::parse(&d[..40]).is_err());

        assert_eq!(parse_name(b"\0Living\x07 room\0").as_deref(), Some("Living room"));
        assert_eq!(parse_name(b"\0\0"), None);
        assert_eq!(parse_name(b"\x04\x01"), None);
        assert_eq!(parse_name(b""), None);
    }
}
