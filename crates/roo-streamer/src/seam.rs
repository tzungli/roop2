//! Convolution across the join of tracks that follow each other without a gap.
//!
//! Every track is processed on its own, as if silence surrounded it. The filters are linear, so the
//! result of processing the joined audio in one go is the sum of both tracks: what the end of one
//! track still rings into the next, and what the next already sounds before its start (linear-phase
//! filters), only has to be added to the other stream. Filters that run at the source rate are joined
//! ahead of the resampler, and the resampler itself at its output.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use roo_decoder::PcmSource;
use roo_dsp::convolution::resample_ir_to_rate;

use crate::live_change::{change_stream_effects, EffectSettings, StreamChange};
use crate::session::{
    apply_declipper_if_enabled, apply_gain_db_stereo, apply_pre_upsample_dsp, cancel_progressive_stream,
    get_progressive_session, has_active_dsp_or_gain, parse_dsp_extra, total_gain_db, DspExtraConfig, DspStreamOptions,
    ProgressiveSession, StageResampler,
};
use crate::track_stream::{context_secs, StereoWindow, SCAN_SETTLE_SECS};

/// Look-ahead of the longest resampling filter.
const LOOKAHEAD_FRAMES: usize = 262_144;
/// Far below the resolution of 24-bit audio.
const NEGLIGIBLE: f64 = 1e-9;

/// Resampled frames before the start of a track that the later stages of DSD output look at.
pub(crate) const DSD_LEAD_FRAMES: usize = 32;
/// Resampled frames after the end of a track that the later stages of DSD output look at.
const DSD_TRAIL_FRAMES: usize = 64;
/// The same for the limiter of PCM output, with plenty to spare.
const PCM_TRAIL_FRAMES: usize = 4096;

/// Audio to add to the output of the resampler, positioned in its frames. Batches may overlap.
#[derive(Debug)]
struct Patch {
    start: i64,
    l: Vec<f64>,
    r: Vec<f64>,
}

impl Patch {
    fn add_to(&self, l: &mut [f64], r: &mut [f64], position: i64) {
        let from = self.start.max(position);
        let to = (self.start + self.l.len() as i64).min(position + l.len().min(r.len()) as i64);
        for at in from..to {
            let (i, o) = ((at - self.start) as usize, (at - position) as usize);
            l[o] += self.l[i];
            r[o] += self.r[i];
        }
    }

    /// Leave out what lies before `frame`, and fade in from there.
    fn skip_to(&mut self, frame: i64, fade_frames: usize) {
        if frame <= self.start {
            return;
        }
        let skip = ((frame - self.start) as usize).min(self.l.len());
        for ch in [&mut self.l, &mut self.r] {
            ch.drain(..skip);
            ch.iter_mut().take(fade_frames).enumerate().for_each(|(i, s)| *s *= i as f64 / fade_frames as f64);
        }
        self.start = frame;
    }
}

/// Audio to add to a stream ahead of the resampler, positioned in source frames.
#[derive(Debug, Default)]
pub(crate) struct Overlay {
    start: usize,
    l: Vec<f64>,
    r: Vec<f64>,
    /// Frames of `l` / `r` already added or skipped
    used: usize,
    /// Set when the overlay came too late for its beginning, and fades in instead
    fade: Option<(usize, usize)>,
}

impl Overlay {
    fn new(start: usize, (mut l, mut r): StereoWindow) -> Self {
        let audible = |i: usize| l[i].abs() > NEGLIGIBLE || r[i].abs() > NEGLIGIBLE;
        let first = (0..l.len()).find(|&i| audible(i)).unwrap_or(l.len());
        let end = (first..l.len()).rev().find(|&i| audible(i)).map_or(first, |i| i + 1);
        for ch in [&mut l, &mut r] {
            ch.truncate(end);
            ch.drain(..first);
        }
        Self { start: start + first, l, r, used: 0, fade: None }
    }

    /// Leave out what lies before `frame`.
    fn skip_to(&mut self, frame: usize, fade_frames: usize) {
        if frame > self.start {
            self.used = (frame - self.start).min(self.l.len());
            self.fade = Some((self.used, fade_frames.max(1)));
        }
    }

    /// Other audio takes the place of the buffers from frame `base` of the stream on.
    fn add_again(&mut self, l: &mut [f64], r: &mut [f64], base: usize) {
        let kept = base.saturating_sub(self.start).max(self.fade.map_or(0, |(from, _)| from));
        self.used = self.used.min(kept);
        self.add_to(l, r, base);
    }

    /// Add everything that falls into the buffers, whose first frame is frame `base` of the stream.
    /// Buffers only grow at the end between calls.
    fn add_to(&mut self, l: &mut [f64], r: &mut [f64], base: usize) {
        let until = (base + l.len().min(r.len())).saturating_sub(self.start).min(self.l.len());
        for i in self.used..until {
            let Some(at) = (self.start + i).checked_sub(base) else { continue };
            let g = self.fade.map_or(1.0, |(from, len)| ((i - from) as f64 / len as f64).min(1.0));
            l[at] += g * self.l[i];
            r[at] += g * self.r[i];
        }
        self.used = self.used.max(until);
    }
}

/// What a stream keeps for the track that may follow it.
struct Ending {
    opts: DspStreamOptions,
    src_rate: u32,
    format: OutputFormat,
    /// Level change applied after the filters
    gain: f64,
    /// Rate behind the resampler
    out_rate: u32,
    total_frames: usize,
    /// Undecoded formats of unknown length keep their last seconds here
    raw_tail: Option<StereoWindow>,
}

#[derive(Default)]
struct State {
    ending: Option<Arc<Ending>>,
    /// Pre-ringing of the queued track, with the token of that track
    from_next: Option<(String, Overlay, Option<Patch>)>,
    taken: bool,
}

/// Part of every stream, used by the stream that follows it.
#[derive(Default)]
pub(crate) struct SeamSlot(Mutex<State>);

impl SeamSlot {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The queued track `token` will not be played.
    pub(crate) fn forget(&self, token: &str) {
        self.lock().from_next.take_if(|(t, ..)| t == token);
    }
}

/// (DSD rate or 0, PCM rate or 0, bits)
pub(crate) type OutputFormat = (u32, u32, u16);

pub(crate) fn output_format(opts: &DspStreamOptions, src_rate: u32) -> OutputFormat {
    let dop = opts.dop.unwrap_or(false);
    match opts.dsd_mode.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        Some(_) if dop => (2_822_400, 176_400, 24),
        Some(mode) => {
            let family_48k = opts.dsd_48k.unwrap_or(false) && src_rate % 48_000 == 0;
            (roo_dsp::get_dsd_rate_for_family(&mode.to_lowercase(), family_48k), 0, 1)
        }
        None => {
            let rate = if opts.target_rate == 0 { src_rate } else { opts.target_rate };
            (0, rate, if opts.pcm_bits == Some(32) { 32 } else { 24 })
        }
    }
}

/// Rate behind the resampler: that of the first stage for DSD output.
pub(crate) fn resampled_rate(opts: &DspStreamOptions, src_rate: u32) -> u32 {
    match output_format(opts, src_rate) {
        (0, rate, _) => rate,
        (dsd_rate, ..) => {
            let base = if dsd_rate % 48_000 == 0 { 48_000 } else { 44_100 };
            if roo_dsp::uses_dual_path_gauss_16x(&opts.filter_phase) {
                base * 16
            } else if dsd_rate == base * 64 && src_rate < base * 4 {
                base * 4
            } else {
                base * 8
            }
        }
    }
}

/// Whether an effect ahead of the resampler still sounds after its input, or already before it.
fn has_filters(opts: &DspStreamOptions) -> bool {
    let extra = parse_dsp_extra(opts);
    let filters = DspExtraConfig {
        delay_l_ms: extra.delay_l_ms,
        delay_r_ms: extra.delay_r_ms,
        loudness_enabled: extra.loudness_enabled,
        loudness_attenuation_db: extra.loudness_attenuation_db,
        crossfeed_enabled: extra.crossfeed_enabled,
        ..DspExtraConfig::default()
    };
    has_active_dsp_or_gain(&DspStreamOptions {
        gain_db: None,
        dsp_extra_json: serde_json::to_string(&filters).ok(),
        ..opts.clone()
    })
}

/// Filters and resampling are continued. Analog modes are not linear, so they start anew.
fn continues(opts: &DspStreamOptions, src_rate: u32) -> bool {
    let extra = parse_dsp_extra(opts);
    let analog = roo_dsp::AnalogMode::from_str_lossy(&extra.analog_mode).is_active();
    let psg_1x = opts.target_rate > 0 && roo_dsp::uses_dual_path_gauss_16x(&opts.filter_phase);
    !analog && (resampled_rate(opts, src_rate) != src_rate || psg_1x || has_filters(opts))
}

/// The stream that `opts` continues without a gap, if both can be joined and leave in one format.
pub(crate) fn continued_stream(
    previous: Option<&str>,
    opts: &DspStreamOptions,
    src_rate: u32,
) -> Option<Arc<ProgressiveSession>> {
    let session = get_progressive_session(previous?)?;
    let same_format = {
        let state = session.seam.lock();
        state.ending.as_ref().is_some_and(|e| e.format == output_format(opts, src_rate))
    };
    (opts.start_sec <= 0.0 && same_format && continues(opts, src_rate)).then_some(session)
}

/// Untouched audio from both ends of a track that was read into RAM.
pub(crate) struct RawEnds {
    head: StereoWindow,
    pub(crate) tail: Option<StereoWindow>,
}

impl RawEnds {
    /// `None` if the stream cannot be joined to others.
    pub(crate) fn keep(opts: &DspStreamOptions, src_rate: u32, l: &[f64], r: &[f64], whole: bool) -> Option<Self> {
        if !continues(opts, src_rate) {
            return None;
        }
        let (tail, head) = raw_frames(opts, src_rate);
        let n = l.len().min(r.len());
        let (head, tail) = (n.min(head), n - n.min(tail));
        Some(Self {
            head: (l[..head].to_vec(), r[..head].to_vec()),
            tail: whole.then(|| (l[tail..n].to_vec(), r[tail..n].to_vec())),
        })
    }
}

/// Source frames needed from the end of a track, and from the start of the one that follows.
fn raw_frames(opts: &DspStreamOptions, src_rate: u32) -> (usize, usize) {
    let (pre, post) = context_secs(opts, src_rate, SCAN_SETTLE_SECS);
    let edge = Resampling::new(opts, src_rate, resampled_rate(opts, src_rate)).map_or(0, |r| r.edge());
    (pre * src_rate as usize + edge, post * src_rate as usize + edge)
}

/// The resampler of a track, for the audio around a join.
struct Resampling {
    resampler: Option<StageResampler>,
    from: u32,
    to: u32,
}

impl Resampling {
    fn new(opts: &DspStreamOptions, from: u32, to: u32) -> Option<Self> {
        let resampler = match from == to {
            true => None,
            false => Some(StageResampler::build(to as f64, from as f64, &opts.filter_phase)?),
        };
        Some(Self { resampler, from, to })
    }

    /// Source frames on one side of the join that matter on the other.
    fn edge(&self) -> usize {
        let Some(resampler) = &self.resampler else { return 0 };
        resampler.reach() + (PCM_TRAIL_FRAMES as u64 * self.from as u64 / self.to as u64) as usize + 1
    }

    fn output_frames(&self, frames: usize) -> i64 {
        (frames as u64 * self.to as u64).div_ceil(self.from as u64) as i64
    }

    /// Frames `from..to` of the output, counted from the join, with silence around both parts.
    fn run(&self, before: &StereoWindow, after: &StereoWindow, from: i64, to: i64) -> StereoWindow {
        // Whole seconds, so that the join falls on a frame of both rates
        let secs = before.0.len().max((-from).max(0) as usize * self.from as usize / self.to as usize)
            .div_ceil(self.from as usize) + 1;
        let join = secs * self.from as usize;
        let line = |b: &[f64], a: &[f64]| {
            let mut line = vec![0.0; join - b.len()];
            line.extend_from_slice(b);
            line.extend_from_slice(a);
            line
        };
        let (l, r) = (line(&before.0, &after.0), line(&before.1, &after.1));
        let offset = (secs * self.to as usize) as i64;
        let (from, to) = ((offset + from) as usize, (offset + to) as usize);
        match &self.resampler {
            Some(res) => res.upsample_range_stereo(&l, &r, self.to as f64 / self.from as f64, from, to),
            None => {
                let part = |x: &[f64]| (from..to).map(|i| x.get(i).copied().unwrap_or(0.0)).collect();
                (part(&l), part(&r))
            }
        }
    }
}

/// The overlays of one stream while it is being rendered.
#[derive(Default)]
pub(crate) struct Seams {
    start: Option<Overlay>,
    end: Option<Overlay>,
    resampled_start: Option<Patch>,
    resampled_end: Option<Patch>,
    total_frames: usize,
    ending: Option<Arc<Ending>>,
}

impl Seams {
    /// `total_frames` and `gain` describe the stream of `opts`, `previous` is the stream it continues.
    pub(crate) fn new(
        opts: &DspStreamOptions,
        src_rate: u32,
        total_frames: usize,
        gain: f64,
        raw: Option<RawEnds>,
        previous: Option<&ProgressiveSession>,
        token: &str,
    ) -> Self {
        if !continues(opts, src_rate) {
            return Self::default();
        }
        let (raw_head, raw_tail) = raw.map_or((None, None), |r| (Some(r.head), r.tail));
        let format = output_format(opts, src_rate);
        let out_rate = resampled_rate(opts, src_rate);
        let this = Ending { opts: opts.clone(), src_rate, format, gain, out_rate, total_frames, raw_tail };
        let (start, resampled_start) = previous.and_then(|p| join(p, &this, raw_head, token)).unzip();
        Self {
            start,
            resampled_start: resampled_start.flatten(),
            total_frames,
            ending: Some(Arc::new(this)),
            ..Self::default()
        }
    }

    /// Whether the output of the resampler goes on from the previous track.
    pub(crate) fn continues_resampling(&self) -> bool {
        self.resampled_start.is_some()
    }

    /// Add what belongs to the neighbouring tracks to resampled audio, whose first frame is frame
    /// `position` of the stream.
    pub(crate) fn add_resampled(&self, l: &mut [f64], r: &mut [f64], position: i64) {
        for patch in [&self.resampled_start, &self.resampled_end].into_iter().flatten() {
            patch.add_to(l, r, position);
        }
    }

    /// Hand over what a following track needs, once the session exists.
    pub(crate) fn publish(&mut self, session: &ProgressiveSession) {
        session.seam.lock().ending = self.ending.take();
    }

    /// The stream goes on with other settings: `l` / `r` take the place of its audio from frame `base` on.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn change(
        &mut self,
        session: &ProgressiveSession,
        opts: &DspStreamOptions,
        src_rate: u32,
        total_frames: usize,
        gain: f64,
        raw_tail: Option<StereoWindow>,
        l: &mut [f64],
        r: &mut [f64],
        base: usize,
    ) {
        for o in [&mut self.start, &mut self.end].into_iter().flatten() {
            o.add_again(l, r, base);
        }
        self.total_frames = total_frames;
        session.seam.lock().ending = continues(opts, src_rate).then(|| {
            let (format, out_rate) = (output_format(opts, src_rate), resampled_rate(opts, src_rate));
            Arc::new(Ending { opts: opts.clone(), src_rate, format, gain, out_rate, total_frames, raw_tail })
        });
    }

    /// Call whenever the buffers have been extended, before they are read. `done` is the first frame
    /// that still has to be rendered, at the source rate and behind the resampler, and `need_end` the
    /// end of the coming batch.
    pub(crate) fn apply(
        &mut self,
        session: Option<&ProgressiveSession>,
        l: &mut [f64],
        r: &mut [f64],
        base: usize,
        done: (usize, usize),
        need_end: usize,
    ) {
        if let Some(o) = self.start.as_mut() {
            o.add_to(l, r, base);
            if done.0 > o.start + o.l.len() {
                self.start = None;
            }
        }
        if let (None, Some(session)) = (&self.end, session) {
            let mut state = session.seam.lock();
            // Wait until it is needed: the queue may still change.
            let due = |o: &Overlay| need_end + LOOKAHEAD_FRAMES >= o.start.min(self.total_frames);
            if let Some((_, mut o, mut patch)) = state.from_next.take_if(|(_, o, _)| due(o)) {
                state.taken = true;
                o.skip_to(done.0, 512);
                if let (Some(p), true) = (patch.as_mut(), done.1 > 0) {
                    // The limiter has already looked ahead
                    p.skip_to((done.1 + PCM_TRAIL_FRAMES / 2) as i64, 512);
                }
                self.end = Some(o);
                self.resampled_end = patch;
            }
        }
        if let Some(o) = self.end.as_mut() {
            o.add_to(l, r, base);
        }
    }
}

/// Work out both sides of the join. Leaves the part before it with `previous` and returns the part
/// after it, ahead of the resampler and behind it.
fn join(
    previous: &ProgressiveSession,
    next: &Ending,
    raw_head: Option<StereoWindow>,
    token: &str,
) -> Option<(Overlay, Option<Patch>)> {
    // Not computed under the lock: the previous track is still being rendered.
    let (ending, wanted) = {
        let state = previous.seam.lock();
        (state.ending.clone()?, !state.taken)
    };
    let tail = match ending.raw_tail.clone() {
        Some(tail) => tail,
        None => read_end(&ending.opts, ending.src_rate)?,
    };
    let head = match raw_head {
        Some(head) => head,
        None => read_start(&next.opts, next.src_rate)?,
    };
    let Edge { inside: mut before, outside: ring_out, cut_off: end_fix } = around_end(&ending, tail);
    let Edge { inside: mut after, outside: ring_in, cut_off: start_fix } = around_start(next, head);
    let ring_out = to_rate(ring_out, ending.src_rate, next.src_rate);
    let ring_in = to_rate(ring_in, next.src_rate, ending.src_rate);
    // What actually reaches the resamplers on both sides
    mix_at_end(&mut before, &ring_in);
    mix_at_start(&mut after, &ring_out);

    let silence = (Vec::new(), Vec::new());
    let old = Resampling::new(&ending.opts, ending.src_rate, next.out_rate);
    let new = Resampling::new(&next.opts, next.src_rate, next.out_rate);
    let start_patch = old.zip(new).filter(|_| next.out_rate != next.src_rate).map(|(old, new)| {
        let lead = -(DSD_LEAD_FRAMES as i64);
        let (mut l, mut r) = old.run(&before, &silence, lead, old.output_frames(old.edge()).max(1));
        let (own_l, own_r) = new.run(&silence, &after, lead, 0);
        l.iter_mut().zip(own_l).chain(r.iter_mut().zip(own_r)).for_each(|(a, b)| *a += b);
        Patch { start: lead, l, r }
    });

    if wanted {
        let new = Resampling::new(&next.opts, next.src_rate, ending.out_rate);
        let end_patch = new.filter(|_| ending.out_rate != ending.src_rate).map(|new| {
            let at = (ending.total_frames as u64 * ending.out_rate as u64 / ending.src_rate as u64) as i64;
            let from = -new.output_frames(new.edge()).min(at);
            let dsd = ending.format.0 != 0;
            let trail = if dsd { 2 * DSD_TRAIL_FRAMES } else { PCM_TRAIL_FRAMES };
            let (mut l, mut r) = new.run(&silence, &after, from, trail as i64);
            if dsd {
                // The last block is padded, and must not already play the next track.
                for ch in [&mut l, &mut r] {
                    let n = ch.len();
                    let fade = ch[n - DSD_TRAIL_FRAMES..].iter_mut().rev().enumerate();
                    fade.for_each(|(i, s)| *s *= i as f64 / DSD_TRAIL_FRAMES as f64);
                }
            }
            Patch { start: at + from, l, r }
        });
        let (mut ring_in, end_fix) = longer_first(ring_in, end_fix);
        mix_at_end(&mut ring_in, &end_fix);
        let start = ending.total_frames.saturating_sub(ring_in.0.len());
        let skip = ring_in.0.len().saturating_sub(ending.total_frames);
        let ring_in = (ring_in.0[skip..].to_vec(), ring_in.1[skip..].to_vec());
        previous.seam.lock().from_next = Some((token.to_string(), Overlay::new(start, ring_in), end_patch));
    }
    let (mut ring_out, start_fix) = longer_first(ring_out, start_fix);
    mix_at_start(&mut ring_out, &start_fix);
    Some((Overlay::new(0, ring_out), start_patch))
}

fn longer_first(a: StereoWindow, b: StereoWindow) -> (StereoWindow, StereoWindow) {
    if a.0.len() >= b.0.len() { (a, b) } else { (b, a) }
}

fn mix_at_start(x: &mut StereoWindow, add: &StereoWindow) {
    x.0.iter_mut().zip(&add.0).chain(x.1.iter_mut().zip(&add.1)).for_each(|(a, b)| *a += b);
}

fn mix_at_end(x: &mut StereoWindow, add: &StereoWindow) {
    let left = x.0.iter_mut().rev().zip(add.0.iter().rev());
    let right = x.1.iter_mut().rev().zip(add.1.iter().rev());
    left.chain(right).for_each(|(a, b)| *a += b);
}

fn read_end(opts: &DspStreamOptions, rate: u32) -> Option<StereoWindow> {
    let n = raw_frames(opts, rate).0;
    let src = PcmSource::open(&opts.file_path)?;
    let from = src.frames_from(0.0).saturating_sub(n) as f64 / rate as f64;
    let (mut l, mut r) = (Vec::new(), Vec::new());
    src.stream_from(from, |a, b| {
        l.extend_from_slice(a);
        r.extend_from_slice(b);
        true
    })
    .ok()?;
    // DSD files are only read from whole blocks on
    let extra = l.len().saturating_sub(n);
    l.drain(..extra);
    r.drain(..extra);
    Some((l, r))
}

fn read_start(opts: &DspStreamOptions, rate: u32) -> Option<StereoWindow> {
    let n = raw_frames(opts, rate).1;
    let (mut l, mut r) = (Vec::new(), Vec::new());
    PcmSource::open(&opts.file_path)?
        .stream_from(0.0, |a, b| {
            l.extend_from_slice(a);
            r.extend_from_slice(b);
            l.len() < n
        })
        .ok()?;
    l.truncate(n);
    r.truncate(n);
    Some((l, r))
}

/// Filtered audio at one end of a track, as if silence surrounded the track.
struct Edge {
    /// Within the track
    inside: StereoWindow,
    /// What the filters sound beyond it
    outside: StereoWindow,
    /// What the stream of the track lacks within it: each filter there only sees the output of the one
    /// before up to the edge, not what that sounds beyond it
    cut_off: StereoWindow,
}

/// The end of `track`, from its last frames.
fn around_end(track: &Ending, (mut l, mut r): StereoWindow) -> Edge {
    let n = l.len();
    let len = n + context_secs(&track.opts, track.src_rate, SCAN_SETTLE_SECS).0 * track.src_rate as usize;
    apply_declipper_if_enabled(&track.opts, &mut l, &mut r);
    let mut alone = (l.clone(), r.clone());
    filter(track, &mut alone.0, &mut alone.1);
    l.resize(len, 0.0);
    r.resize(len, 0.0);
    filter(track, &mut l, &mut r);
    let outside = (l.split_off(n), r.split_off(n));
    Edge { cut_off: difference(&l, &r, alone), inside: (l, r), outside }
}

/// The start of `track`, from its first frames.
fn around_start(track: &Ending, (mut l, mut r): StereoWindow) -> Edge {
    let n = context_secs(&track.opts, track.src_rate, SCAN_SETTLE_SECS).1 * track.src_rate as usize;
    apply_declipper_if_enabled(&track.opts, &mut l, &mut r);
    let mut alone = (l.clone(), r.clone());
    filter(track, &mut alone.0, &mut alone.1);
    for ch in [&mut l, &mut r] {
        ch.splice(..0, std::iter::repeat(0.0).take(n));
    }
    filter(track, &mut l, &mut r);
    let inside = (l.split_off(n), r.split_off(n));
    Edge { cut_off: difference(&inside.0, &inside.1, alone), inside, outside: (l, r) }
}

fn difference(l: &[f64], r: &[f64], mut alone: StereoWindow) -> StereoWindow {
    let left = alone.0.iter_mut().zip(l);
    left.chain(alone.1.iter_mut().zip(r)).for_each(|(own, full)| *own = full - *own);
    alone
}

fn filter(track: &Ending, l: &mut Vec<f64>, r: &mut Vec<f64>) {
    let mut opts = track.opts.clone();
    let mut extra = parse_dsp_extra(&opts);
    if !extra.radio_enhance.is_empty() {
        extra.radio_enhance = String::new(); // adapts to its input, so the sum does not hold for it
        opts.dsp_extra_json = serde_json::to_string(&extra).ok();
    }
    apply_gain_db_stereo(l, r, total_gain_db(&opts));
    apply_pre_upsample_dsp(&opts, track.src_rate, l, r, false, false, false);
    l.iter_mut().chain(r.iter_mut()).for_each(|s| *s *= track.gain);
}

/// Resample whole seconds of audio, so that both ends stay in place.
fn to_rate(x: StereoWindow, from: u32, to: u32) -> StereoWindow {
    let frames = (x.0.len() as u64 * to as u64 / from as u64) as usize;
    let convert = |x: Vec<f64>| {
        if from == to || x.is_empty() {
            return x;
        }
        let (y, before) = resample_ir_to_rate(&x, from as f64, to as f64);
        let level = to as f64 / from as f64; // impulse responses keep their sum, audio keeps its level
        let mut out: Vec<f64> = y[before.min(y.len())..].iter().take(frames).map(|s| s * level).collect();
        out.resize(frames, 0.0);
        out
    };
    (convert(x.0), convert(x.1))
}

/// Streams of the local output: the one playing and the one queued to follow it.
static LOCAL_STREAMS: Mutex<(Option<String>, Option<String>)> = Mutex::new((None, None));

/// Note the new local stream `token` and cancel the ones it replaces. A stream queued to follow without
/// a gap leaves the playing one alone, and gets its token as the result.
pub fn register_local_stream(token: &str, follows_playing: bool) -> Option<String> {
    let mut streams = LOCAL_STREAMS.lock().unwrap_or_else(|e| e.into_inner());
    let (playing, queued) = &mut *streams;
    let mut replaced = Vec::new();
    if follows_playing {
        // The output has moved on to the queued stream once it reads from it.
        if queued.as_deref().is_some_and(is_being_read) {
            replaced.extend(std::mem::replace(playing, queued.take()));
        }
        replaced.extend(queued.replace(token.to_string()));
    } else {
        replaced.extend(playing.replace(token.to_string()));
        replaced.extend(queued.take());
    }
    let previous = follows_playing.then(|| playing.clone()).flatten();
    drop(streams);
    for old in replaced {
        cancel_progressive_stream(&old);
    }
    previous
}

/// [`change_stream_effects`] for the local stream that plays `file_path`.
pub fn change_local_stream_effects(file_path: &str, effects: &EffectSettings) -> StreamChange {
    let (playing, queued) = LOCAL_STREAMS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    // The output has moved on to the queued stream once it reads from it, or is about to
    [queued.filter(|t| is_being_read(t)), playing]
        .into_iter()
        .flatten()
        .map(|token| change_stream_effects(&token, file_path, effects, None))
        .find(|change| *change != StreamChange::Impossible)
        .unwrap_or(StreamChange::Impossible)
}

/// The queued local stream at `url` will not be played. Another one queued since then stays.
pub fn drop_queued_local_stream(url: &str) {
    let mut streams = LOCAL_STREAMS.lock().unwrap_or_else(|e| e.into_inner());
    let dropped = streams.1.take_if(|t| url.contains(t.as_str()) && !is_being_read(t));
    drop(streams);
    if let Some(token) = dropped {
        cancel_progressive_stream(&token);
    }
}

fn is_being_read(token: &str) -> bool {
    get_progressive_session(token).is_some_and(|s| s.reader_active.load(Ordering::Relaxed))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::session::{start_progressive_stream, start_progressive_stream_after};
    use std::f64::consts::PI;

    /// Only a few streams may exist at the same time.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    pub(crate) struct Files(std::path::PathBuf, #[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    impl Files {
        pub(crate) fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("roo_seam_{name}_{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir, ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner()))
        }

        /// 32-bit float stereo WAV
        pub(crate) fn wav(&self, name: &str, rate: u32, l: &[f64], r: &[f64]) -> String {
            let bytes = (l.len() * 8) as u32;
            let mut out = b"RIFF".to_vec();
            out.extend((36 + bytes).to_le_bytes());
            out.extend(b"WAVEfmt \x10\0\0\0\x03\0\x02\0");
            out.extend(rate.to_le_bytes());
            out.extend((rate * 8).to_le_bytes());
            out.extend(b"\x08\0\x20\0data");
            out.extend(bytes.to_le_bytes());
            for (a, b) in l.iter().zip(r) {
                out.extend((*a as f32).to_le_bytes());
                out.extend((*b as f32).to_le_bytes());
            }
            let path = self.0.join(name);
            std::fs::write(&path, out).unwrap();
            path.to_string_lossy().to_string()
        }
    }

    impl Drop for Files {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    pub(crate) fn opts(path: &str, ir: Option<&str>, rate: u32, extra: serde_json::Value) -> DspStreamOptions {
        let mut v = serde_json::json!({
            "file_path": path, "target_rate": rate, "bits": 32, "dither": "none",
            "conv_json": ir.map(|p| serde_json::json!({ "enabled": true, "irPath": p }).to_string()),
        });
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }

    pub(crate) fn samples(s: &Arc<ProgressiveSession>) -> Vec<f64> {
        while !s.is_completed.load(Ordering::Acquire) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let bytes = std::fs::read(&s.temp_file_path).unwrap();
        bytes[44..].chunks_exact(4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64 / 2f64.powi(31)).collect()
    }

    pub(crate) fn tones(from: usize, n: usize, rate: u32, level: f64) -> Vec<f64> {
        (from..from + n)
            .map(|i| i as f64 / rate as f64)
            .map(|t| level * ((2.0 * PI * 97.0 * t).sin() + 0.5 * (2.0 * PI * 1511.0 * t).cos()))
            .collect()
    }

    /// Main impulse in the middle, ringing on both sides. Never amplifies, so no rate attenuates it.
    pub(crate) fn linear_ir() -> Vec<f64> {
        (0..16_384i32)
            .map(|i| i - 8192)
            .map(|i| if i == 0 { 0.3 } else { 0.0004 * (i as f64 * 0.014).cos() * (-(i.abs() as f64) / 1500.0).exp() })
            .collect()
    }

    pub(crate) fn worst(a: &[f64], b: &[f64]) -> f64 {
        a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0, f64::max)
    }

    /// Render `first`, then `second` as its continuation, joined.
    fn pair(name: &str, first: &DspStreamOptions, second: &DspStreamOptions) -> (Vec<f64>, usize) {
        let (a, b) = (format!("{name}_a"), format!("{name}_b"));
        let sa = start_progressive_stream(first, &a).unwrap();
        let sb = start_progressive_stream_after(second, &b, Some(&a)).unwrap();
        let mut joined = samples(&sa);
        let at = joined.len();
        joined.extend(samples(&sb));
        cancel_progressive_stream(&a);
        cancel_progressive_stream(&b);
        (joined, at)
    }

    #[test]
    fn test_joined_tracks_equal_one_convolution() {
        let files = Files::new("join");
        let rate = 44_100;
        let ir = files.wav("ir.wav", rate, &linear_ir(), &linear_ir());
        let (n, cut) = (rate as usize * 10, rate as usize * 6 + 1234);
        let (l, r) = (tones(0, n, rate, 0.2), tones(7000, n, rate, 0.15));
        let whole = files.wav("whole.wav", rate, &l, &r);
        let a = files.wav("a.wav", rate, &l[..cut], &r[..cut]);
        let b = files.wav("b.wav", rate, &l[cut..], &r[cut..]);
        let eq = serde_json::json!({ "gapless": true, "peq_json": serde_json::json!({
            "enabled": true, "preGainDb": -3.0,
            "bands": [{ "type": "peaking", "f0": 80.0, "gain_db": 5.0, "q": 1.5 }]
        }).to_string() });
        for (name, extra) in [("plain", serde_json::json!({ "gapless": true })), ("eq", eq)] {
            let o = |p: &str| opts(p, Some(&ir), rate, extra.clone());
            let expected = samples(&start_progressive_stream(&o(&whole), &format!("{name}_w")).unwrap());
            cancel_progressive_stream(&format!("{name}_w"));
            let (joined, _) = pair(name, &o(&a), &o(&b));
            assert_eq!(joined.len(), expected.len());
            let error = worst(&joined, &expected);
            assert!(error < 1e-6, "{name}: {error}");
        }
    }

    #[test]
    fn test_each_track_keeps_its_own_gain_across_the_join() {
        let files = Files::new("gain");
        let rate = 44_100;
        let ir = files.wav("ir.wav", rate, &linear_ir(), &linear_ir());
        let (n, cut) = (rate as usize * 8, rate as usize * 4);
        let x = tones(0, n, rate, 0.2);
        let scaled: Vec<f64> =
            x.iter().enumerate().map(|(i, s)| s * 10f64.powf(if i < cut { -6.0 } else { -2.0 } / 20.0)).collect();
        let a = files.wav("a.wav", rate, &x[..cut], &x[..cut]);
        let b = files.wav("b.wav", rate, &x[cut..], &x[cut..]);
        let w = files.wav("w.wav", rate, &scaled, &scaled);
        let o = |p: &str, db: f64| opts(p, Some(&ir), rate, serde_json::json!({ "gapless": true, "gain_db": db }));
        let expected = samples(&start_progressive_stream(&o(&w, 0.0), "gain_w").unwrap());
        cancel_progressive_stream("gain_w");
        let (joined, _) = pair("gain", &o(&a, -6.0), &o(&b, -2.0));
        assert!(worst(&joined, &expected) < 1e-6);
    }

    #[test]
    fn test_join_across_sample_rates() {
        let files = Files::new("rates");
        let ir = files.wav("ir.wav", 44_100, &linear_ir(), &linear_ir());
        let a = files.wav("a.wav", 44_100, &tones(0, 44_100 * 4, 44_100, 0.2), &tones(0, 44_100 * 4, 44_100, 0.2));
        let b = files.wav("b.wav", 88_200, &tones(88_200 * 4, 88_200 * 4, 88_200, 0.2), &tones(88_200 * 4, 88_200 * 4, 88_200, 0.2));
        // Both sides of the join, each as if its track went on: what remains is the resampler's own edge.
        let long = files.wav("l.wav", 88_200, &tones(0, 88_200 * 8, 88_200, 0.2), &tones(0, 88_200 * 8, 88_200, 0.2));
        let o = |p: &str| opts(p, Some(&ir), 88_200, serde_json::json!({ "gapless": true }));
        let expected = samples(&start_progressive_stream(&o(&long), "rates_w").unwrap());
        cancel_progressive_stream("rates_w");
        let (joined, at) = pair("rates", &o(&a), &o(&b));
        assert_eq!(joined.len(), expected.len());
        for range in [at - 88_200..at - 1500, at + 1500..at + 88_200] {
            let error = worst(&joined[range.clone()], &expected[range.clone()]);
            assert!(error < 1e-4, "{range:?}: {error}");
        }
    }

    #[test]
    fn test_effects_continue_across_the_join() {
        let files = Files::new("effects");
        let peq = |linear: bool| serde_json::json!({ "peq_json": serde_json::json!({
            "enabled": true, "preGainDb": -3.0, "linearPhase": linear,
            "bands": [
                { "type": "peaking", "f0": 40.0, "gain_db": 6.0, "q": 4.0 },
                { "type": "highshelf", "f0": 6000.0, "gain_db": -4.0, "q": 0.7 },
            ]
        }).to_string() });
        let extra = |v: serde_json::Value| serde_json::json!({ "dsp_extra_json": v.to_string() });
        let cases = [
            ("peq", 44_100, peq(false)),
            ("linear peq", 44_100, peq(true)),
            ("loudness", 44_100, extra(serde_json::json!({ "loudness_enabled": true, "loudness_attenuation_db": -10.0 }))),
            ("crossfeed", 44_100, extra(serde_json::json!({ "crossfeed_enabled": true, "crossfeed_level": 0.8 }))),
            ("delay", 44_100, extra(serde_json::json!({ "delay_l_ms": 3.21 }))),
        ];
        for (name, rate, mut settings) in cases {
            settings["gapless"] = true.into();
            let (n, cut) = (rate as usize * 7, rate as usize * 5 + 77);
            let (l, r) = (tones(0, n, rate, 0.1), tones(7000, n, rate, 0.1));
            let o = |p: &str| opts(p, None, rate, settings.clone());
            let whole = o(&files.wav("whole.wav", rate, &l, &r));
            let a = o(&files.wav("a.wav", rate, &l[..cut], &r[..cut]));
            let b = o(&files.wav("b.wav", rate, &l[cut..], &r[cut..]));
            let render = |o: &DspStreamOptions| {
                let s = samples(&start_progressive_stream(o, "fx_one").unwrap());
                cancel_progressive_stream("fx_one");
                s
            };
            let expected = render(&whole);
            let separate = [render(&a), render(&b)].concat();
            let (joined, _) = pair("fx", &a, &b);
            assert_eq!(joined.len(), expected.len());
            let (before, after) = (worst(&separate, &expected), worst(&joined, &expected));
            assert!(before > 1e-4 && after < 1e-6, "{name}: {before} {after}");
        }
    }

    #[test]
    fn test_effects_without_memory_are_not_joined() {
        let plain = |extra: serde_json::Value| {
            opts("x.wav", None, 44_100, serde_json::json!({ "gain_db": -3.0, "dsp_extra_json": extra.to_string() }))
        };
        assert!(!continues(&plain(serde_json::json!({ "balance_db": 2.0, "invert_l": true, "headroom_db": -3.0 })), 44_100));
        assert!(!continues(&plain(serde_json::json!({ "delay_l_ms": 1.0, "analog_mode": "tape" })), 44_100));
        assert!(continues(&plain(serde_json::json!({ "delay_l_ms": 1.0 })), 44_100));
    }

    #[test]
    fn test_joined_tracks_equal_one_resampling() {
        let files = Files::new("upsample");
        let cases = [
            ("precise-linear", 44_100, 176_400),
            ("precise-min", 44_100, 176_400),
            ("roo-ps-gauss-long", 44_100, 176_400),
            ("roo-ps-gauss-long", 48_000, 176_400),
            ("sinc-m", 44_100, 176_400),
            ("sinc-m", 48_000, 176_400),
            ("precise-linear", 48_000, 176_400),
            ("precise-linear", 96_000, 48_000),
        ];
        for (phase, rate, out) in cases {
            let (n, cut) = (rate as usize * 8, rate as usize * 5);
            let (l, r) = (tones(0, n, rate, 0.3), tones(7000, n, rate, 0.2));
            let o = |p: &str| opts(p, None, out, serde_json::json!({ "gapless": true, "filter_phase": phase }));
            let whole = o(&files.wav("whole.wav", rate, &l, &r));
            let a = o(&files.wav("a.wav", rate, &l[..cut], &r[..cut]));
            let b = o(&files.wav("b.wav", rate, &l[cut..], &r[cut..]));
            let expected = samples(&start_progressive_stream(&whole, "up_w").unwrap());
            cancel_progressive_stream("up_w");
            let (joined, _) = pair("up", &a, &b);
            assert_eq!(joined.len(), expected.len());
            let error = worst(&joined, &expected);
            assert!(error < 1e-6, "{phase} {rate} {out}: {error}");
        }
    }

    #[test]
    fn test_upsampled_track_follows_one_of_another_rate() {
        let files = Files::new("uprates");
        let (ra, rb, out) = (44_100u32, 48_000u32, 176_400u32);
        let tone = |from: u32, secs: u32, rate: u32| tones((from * rate) as usize, (secs * rate) as usize, rate, 0.3);
        let o = |p: &str| opts(p, None, out, serde_json::json!({ "gapless": true, "filter_phase": "precise-linear" }));
        let a = o(&files.wav("a.wav", ra, &tone(0, 5, ra), &tone(0, 5, ra)));
        let b = o(&files.wav("b.wav", rb, &tone(5, 4, rb), &tone(5, 4, rb)));
        let whole = o(&files.wav("w.wav", ra, &tone(0, 9, ra), &tone(0, 9, ra)));
        let expected = samples(&start_progressive_stream(&whole, "ur_w").unwrap());
        cancel_progressive_stream("ur_w");
        let (joined, at) = pair("ur", &a, &b);
        let error = worst(&joined[at - 100_000..at + 100_000], &expected[at - 100_000..at + 100_000]);
        assert!(error < 0.02, "{error}"); // about -8 dBFS without the join
    }

    #[test]
    fn test_join_in_dsd_output() {
        let files = Files::new("dsd");
        let rate = 44_100;
        let ir = files.wav("ir.wav", rate, &linear_ir(), &linear_ir());
        let (n, cut) = (rate as usize * 8, rate as usize * 4);
        let x = tones(0, n, rate, 0.2);
        for ir in [Some(ir.as_str()), None] {
            let o = |p: &str| opts(p, ir, 0, serde_json::json!({ "gapless": true, "dsd_mode": "dsd64" }));
            let whole = o(&files.wav("w.wav", rate, &x, &x));
            let a = o(&files.wav("a.wav", rate, &x[..cut], &x[..cut]));
            let b = o(&files.wav("b.wav", rate, &x[cut..], &x[cut..]));
            // Left channel of the DSF blocks, averaged over 1024 bits
            let level = |s: &Arc<ProgressiveSession>| -> Vec<f64> {
                while !s.is_completed.load(Ordering::Acquire) {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                let left: Vec<u8> = std::fs::read(&s.temp_file_path).unwrap()[92..]
                    .chunks_exact(8192)
                    .flat_map(|block| block[..4096].to_vec())
                    .collect();
                left.chunks_exact(128).map(|c| c.iter().map(|b| b.count_ones()).sum::<u32>() as f64 / 512.0 - 1.0).collect()
            };
            let render = |o: &DspStreamOptions, token: &str| level(&start_progressive_stream(o, token).unwrap());
            let expected = render(&whole, "dsd_w");
            cancel_progressive_stream("dsd_w");
            let alone = render(&a, "dsd_alone");
            cancel_progressive_stream("dsd_alone");
            let first = start_progressive_stream(&a, "dsd_a").unwrap();
            let second = start_progressive_stream_after(&b, "dsd_b", Some("dsd_a")).unwrap();
            let (joined, after) = (level(&first), level(&second));
            let after_alone = render(&b, "dsd_b2");
            let first_path = first.temp_file_path.clone();
            for t in ["dsd_a", "dsd_b", "dsd_b2"] {
                cancel_progressive_stream(t);
            }
            let end = cut * 64 / 1024;
            let before_join = |y: &[f64]| worst(&y[end - 200..end - 8], &expected[end - 200..end - 8]);
            let after_join = |y: &[f64]| worst(&y[8..200], &expected[end + 8..end + 200]);
            if ir.is_some() {
                assert!(before_join(&joined) * 5.0 < before_join(&alone));
                assert!(after_join(&after) * 5.0 < after_join(&after_alone));
            }
            // No padding is played between the tracks
            let header = std::fs::read(&first_path).unwrap();
            assert_eq!(u64::from_le_bytes(header[64..72].try_into().unwrap()), cut as u64 * 64);
        }
    }

    #[test]
    fn test_streams_without_convolution_are_untouched() {
        let files = Files::new("off");
        let x = tones(0, 44_100 * 3, 44_100, 0.2);
        let ir = files.wav("ir.wav", 44_100, &linear_ir(), &linear_ir());
        let a = files.wav("a.wav", 44_100, &x, &x);
        for (first, second) in [(None, None), (Some(&ir), None), (None, Some(&ir))] {
            let o = |ir: Option<&String>| opts(&a, ir.map(String::as_str), 44_100, serde_json::json!({ "gapless": true }));
            let alone = |ir| {
                let s = samples(&start_progressive_stream(&o(ir), "off_alone").unwrap());
                cancel_progressive_stream("off_alone");
                s
            };
            let (joined, at) = pair("off", &o(first), &o(second));
            let (a, b) = (alone(first), alone(second));
            assert_eq!((at, joined.len()), (a.len(), a.len() + b.len()));
            // One step of 32 bits: rounding of these float samples may vary while streams run in parallel
            assert!(worst(&joined[..at], &a).max(worst(&joined[at..], &b)) < 1e-9);
        }
    }

    #[test]
    fn test_changing_the_queued_track_replaces_its_pre_ringing() {
        let files = Files::new("queue");
        let rate = 44_100;
        let ir = files.wav("ir.wav", rate, &linear_ir(), &linear_ir());
        let quiet = vec![0.0; rate as usize * 20];
        let x = tones(0, rate as usize * 3, rate, 0.2);
        let a = files.wav("a.wav", rate, &quiet, &quiet);
        let b = files.wav("b.wav", rate, &x, &x);
        let o = |p: &str| opts(p, Some(&ir), rate, serde_json::json!({ "gapless": true }));
        let first = start_progressive_stream(&o(&a), "queue_a").unwrap();
        start_progressive_stream_after(&o(&b), "queue_b", Some("queue_a")).unwrap();
        assert!(first.seam.lock().from_next.is_some());
        cancel_progressive_stream("queue_b");
        assert!(first.seam.lock().from_next.is_none());
        cancel_progressive_stream("queue_a");
    }

    #[test]
    fn test_ends_kept_from_ram_equal_those_read_from_the_file() {
        let files = Files::new("ends");
        let rate = 44_100;
        let ir = files.wav("ir.wav", rate, &linear_ir(), &linear_ir());
        let (l, r) = (tones(0, rate as usize * 9, rate, 0.2), tones(500, rate as usize * 9, rate, 0.1));
        let o = opts(&files.wav("a.wav", rate, &l, &r), Some(&ir), rate, serde_json::json!({}));
        let (_, l, r) = roo_decoder::read_pcm_samples(&o.file_path, 0.0, 100.0).unwrap();
        let ends = RawEnds::keep(&o, rate, &l, &r, true).unwrap();
        assert!(ends.head == read_start(&o, rate).unwrap());
        assert!(ends.tail.unwrap() == read_end(&o, rate).unwrap());
    }

    #[test]
    fn test_late_overlay_fades_in_and_parts_are_added_once() {
        let mut o = Overlay::new(100, (vec![0.0, 1.0, 1.0, 1.0, 1.0, 0.0], vec![0.0, 1.0, 1.0, 1.0, 1.0, 0.0]));
        assert_eq!((o.start, o.l.len()), (101, 4));
        o.skip_to(102, 2);
        let (mut l, mut r) = (vec![0.0; 13], vec![0.0; 13]);
        o.add_to(&mut l, &mut r, 90);
        l.resize(30, 0.0);
        r.resize(30, 0.0);
        o.add_to(&mut l, &mut r, 90);
        o.add_to(&mut l, &mut r, 90);
        assert_eq!(l[10..16], [0.0, 0.0, 0.0, 0.5, 1.0, 0.0]);
        assert_eq!(l, r);
    }

    #[test]
    fn test_queueing_a_third_track_keeps_the_one_that_plays() {
        let files = Files::new("tokens");
        let x = tones(0, 44_100, 44_100, 0.2);
        let a = files.wav("a.wav", 44_100, &x, &x);
        let start = |token: &str, follows: bool| {
            let previous = register_local_stream(token, follows);
            let s = start_progressive_stream(&opts(&a, None, 44_100, serde_json::json!({})), token).unwrap();
            (s, previous)
        };
        let (first, _) = start("tok_1", false);
        let (unplayed, previous) = start("tok_2", true);
        assert_eq!(previous.as_deref(), Some("tok_1"));
        let (second, _) = start("tok_3", true); // the queue was edited
        assert!(unplayed.is_cancelled.load(Ordering::Relaxed) && !first.is_cancelled.load(Ordering::Relaxed));
        second.try_read_ram_vec(44, 8); // the output moves on
        let (third, previous) = start("tok_4", true);
        assert_eq!(previous.as_deref(), Some("tok_3"));
        assert!(!second.is_cancelled.load(Ordering::Relaxed) && first.is_cancelled.load(Ordering::Relaxed));
        drop_queued_local_stream("http://127.0.0.1/stream/tok_3");
        assert!(!third.is_cancelled.load(Ordering::Relaxed));
        drop_queued_local_stream("http://127.0.0.1/stream/tok_4");
        assert!(third.is_cancelled.load(Ordering::Relaxed) && !second.is_cancelled.load(Ordering::Relaxed));
        cancel_progressive_stream("tok_3");
    }
}
