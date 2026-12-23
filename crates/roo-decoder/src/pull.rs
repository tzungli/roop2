//! Decodes piece by piece whenever the caller wants more, from a file or from anything else that can be read.

use anyhow::{bail, Context, Result};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::{Time, TimeBase};

pub use symphonia::core::io::MediaSource;

/// Broken packets in a row after which this is not audio that can be decoded.
const MAX_BROKEN: u32 = 50;

pub struct PullDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    rate: u32,
    start_sec: f64,
    duration: Option<f64>,
    /// Frames to drop before the audio starts; `None` until the first packet is decoded.
    skip: Option<u64>,
    first: Option<(Vec<f64>, Vec<f64>)>,
    samples: Option<SampleBuffer<f64>>,
}

impl PullDecoder {
    /// With `exact` MP3 files are read from the beginning to find `start_sec`. Otherwise the position
    /// is estimated from the size, which is right for a constant bit rate and needs little data.
    pub fn open(source: Box<dyn MediaSource>, start_sec: f64, exact: bool) -> Result<Self> {
        let mss = MediaSourceStream::new(source, MediaSourceStreamOptions { buffer_len: 262_144 });
        let mut format = symphonia::default::get_probe()
            .format(&Hint::new(), mss, &FormatOptions::default(), &MetadataOptions::default())
            .context("Failed to probe audio format")?
            .format;
        let track = format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL).context("No supported audio tracks found")?;
        let params = &track.codec_params;
        let (track_id, time_base) = (track.id, params.time_base);
        let duration = match (params.n_frames, time_base) {
            (Some(n), Some(tb)) if n > 0 => Some(seconds(tb, n)),
            _ => None,
        };
        let mut decoder = symphonia::default::get_codecs().make(params, &DecoderOptions::default()).context("Failed to create codec decoder")?;

        let mut start_sec = start_sec.max(0.0);
        if let Some(d) = duration {
            start_sec = start_sec.min((d - 1.0).max(0.0));
        }
        if start_sec > 0.0 {
            let mode = if exact { SeekMode::Accurate } else { SeekMode::Coarse };
            let to = SeekTo::Time { time: Time::from(start_sec), track_id: Some(track_id) };
            // Without a jump everything before the position is read and dropped
            if let Err(e) = format.seek(mode, to) {
                match e {
                    Error::SeekError(_) => {}
                    e => return Err(e).context("Failed to find the position"),
                }
            }
            decoder.reset();
        }

        let mut d = Self { format, decoder, track_id, time_base, rate: 0, start_sec, duration, skip: None, first: None, samples: None };
        let (mut l, mut r) = (Vec::new(), Vec::new());
        if !d.next(&mut l, &mut r)? {
            bail!("No audio after {start_sec} s");
        }
        d.first = Some((l, r));
        Ok(d)
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn start_sec(&self) -> f64 {
        self.start_sec
    }

    /// Estimated for files that do not state it.
    pub fn duration(&self) -> Option<f64> {
        self.duration
    }

    /// Appends the next piece. `false` at the end of the audio.
    pub fn next(&mut self, left: &mut Vec<f64>, right: &mut Vec<f64>) -> Result<bool> {
        if let Some((l, r)) = self.first.take() {
            left.extend(l);
            right.extend(r);
            return Ok(true);
        }
        let mut broken = 0;
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
                Err(Error::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(e).context("Failed to read the audio"),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let at = self.time_base.map(|tb| seconds(tb, packet.ts()));
            if self.skip.is_none() && at.is_some_and(|t| t + 1.0 < self.start_sec) {
                continue;
            }
            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                Err(Error::DecodeError(e)) => {
                    broken += 1;
                    if broken > MAX_BROKEN {
                        bail!("Decoder error: {e}");
                    }
                    continue;
                }
                Err(e) => return Err(e).context("Decoder error"),
            };
            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }
            let spec = *decoded.spec();
            if self.rate == 0 {
                self.rate = spec.rate;
            } else if self.rate != spec.rate {
                bail!("The sample rate changes within the audio");
            }
            let start = self.start_sec;
            let skip = self.skip.get_or_insert_with(|| at.map_or(0, |t| ((start - t).max(0.0) * spec.rate as f64).round() as u64));
            let from = (*skip).min(frames as u64) as usize;
            *skip -= from as u64;
            if from == frames {
                continue;
            }
            let capacity = decoded.capacity() as u64;
            if self.samples.as_ref().is_none_or(|b| (b.capacity() as u64) < capacity * spec.channels.count() as u64) {
                self.samples = Some(SampleBuffer::new(capacity, spec));
            }
            let Some(buf) = self.samples.as_mut() else { continue };
            buf.copy_interleaved_ref(decoded);
            let channels = spec.channels.count().max(1);
            for frame in buf.samples().chunks_exact(channels).skip(from) {
                left.push(frame[0]);
                right.push(if channels >= 2 { frame[1] } else { frame[0] });
            }
            return Ok(true);
        }
    }
}

fn seconds(tb: TimeBase, ts: u64) -> f64 {
    let t = tb.calc_time(ts);
    t.seconds as f64 + t.frac
}
