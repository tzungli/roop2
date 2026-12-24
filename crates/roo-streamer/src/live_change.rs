//! Changes the effects of a stream while it plays.
//!
//! The new audio is prepared on another thread while the stream plays on. Then it takes the place of
//! the old audio ahead of the resampler, with a short fade, from the first frame that nothing has
//! looked at yet. Length and position of the stream stay the same.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use roo_decoder::{LongTail, PcmSource, MAX_IN_RAM_SECS};
use roo_dsp::PeqBand;

use crate::seam::{output_format, resampled_rate, RawEnds, Seams};
use crate::session::{
    analog_peq, get_progressive_session, headroom_scale, parse_dsp_extra, process_whole, read_pcm_samples_cached,
    true_peak_headroom_target, without_idle_dac_bits, DspStreamOptions, AnalogCursor, LongTrackFeeder, ProgressiveSession, StageResampler,
};
use crate::track_stream::{spawn_windows, whole_track_true_peak, StereoWindow};

/// Source frames that the stages behind the resampler look ahead, with plenty to spare.
const LOOK_AHEAD: usize = 2048;

/// The settings that can change while a stream plays. `None` keeps the current one where a stream
/// always has one.
#[derive(Debug, Clone, Default)]
pub struct EffectSettings {
    pub dsd_order: Option<u8>,
    pub filter_phase: Option<String>,
    pub dither: Option<String>,
    pub peq_json: Option<String>,
    pub conv_json: Option<String>,
    pub gain_db: Option<f64>,
    pub dsp_extra_json: Option<String>,
}

impl From<&DspStreamOptions> for EffectSettings {
    fn from(o: &DspStreamOptions) -> Self {
        Self {
            dsd_order: Some(o.dsd_order),
            filter_phase: Some(o.filter_phase.clone()),
            dither: o.dither.clone(),
            peq_json: o.peq_json.clone(),
            conv_json: o.conv_json.clone(),
            gain_db: o.gain_db,
            dsp_extra_json: o.dsp_extra_json.clone(),
        }
    }
}

impl EffectSettings {
    fn apply_to(&self, stream: &DspStreamOptions) -> DspStreamOptions {
        DspStreamOptions {
            dsd_order: self.dsd_order.unwrap_or(stream.dsd_order),
            filter_phase: self.filter_phase.clone().unwrap_or_else(|| stream.filter_phase.clone()),
            dither: self.dither.clone().or_else(|| stream.dither.clone()),
            peq_json: self.peq_json.clone(),
            conv_json: self.conv_json.clone(),
            gain_db: self.gain_db,
            dsp_extra_json: self.dsp_extra_json.clone(),
            ..stream.clone()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StreamChange {
    /// The stream goes over to the new settings at this position of the track.
    Changed { at_sec: f64 },
    /// The rest of the track has already been rendered with the old settings.
    TooLate,
    /// Other settings were asked for before these were ready.
    Superseded,
    /// The stream has to be started again.
    Impossible,
}

struct Request {
    opts: DspStreamOptions,
    reply: SyncSender<StreamChange>,
}

#[derive(Default)]
struct SlotState {
    /// The latest settings asked for and the rate of the source, while the stream is being rendered
    running: Option<(DspStreamOptions, u32)>,
    finished: bool,
    request: Option<Request>,
}

/// Part of every stream. Hands requests to the thread that renders it.
#[derive(Default)]
pub(crate) struct ChangeSlot(Mutex<SlotState>);

impl ChangeSlot {
    fn lock(&self) -> std::sync::MutexGuard<'_, SlotState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Go on with other effects in the stream `token` of `file_path` without interrupting it. `format`
/// are the options of a new stream: nothing changes unless it would have the format of this one. Leave
/// it out where that is known. Waits until the new audio is ready.
pub fn change_stream_effects(
    token: &str,
    file_path: &str,
    effects: &EffectSettings,
    format: Option<&DspStreamOptions>,
) -> StreamChange {
    let Some(session) = get_progressive_session(token) else { return StreamChange::Impossible };
    let answer = {
        let mut slot = session.change.lock();
        if slot.finished {
            return StreamChange::TooLate;
        }
        let Some((opts, src_rate)) = slot.running.as_mut() else { return StreamChange::Impossible };
        if opts.file_path != file_path
            || format.is_some_and(|f| output_format(f, *src_rate) != output_format(opts, *src_rate))
        {
            return StreamChange::Impossible;
        }
        *opts = without_idle_dac_bits(&effects.apply_to(opts)).into_owned();
        let (reply, answer) = sync_channel(1);
        let request = Request { opts: opts.clone(), reply };
        if let Some(old) = slot.request.replace(request) {
            let _ = old.reply.send(StreamChange::Superseded);
        }
        answer
    };
    let is_cancelled = session.is_cancelled.clone();
    drop(session);
    match answer.recv() {
        _ if is_cancelled.load(Ordering::Relaxed) => StreamChange::Impossible,
        answer => answer.unwrap_or(StreamChange::TooLate),
    }
}

/// What a stream is made of, for changes to it.
#[derive(Clone)]
pub(crate) struct StreamFacts {
    pub opts: DspStreamOptions,
    pub src_rate: u32,
    pub lead_in: usize,
    pub total_frames: usize,
    pub vu_id: Arc<AtomicU64>,
}

/// The new audio, ahead of the resampler.
struct Prepared {
    opts: DspStreamOptions,
    /// Frame of the stream that `first` begins with
    start: usize,
    first: StereoWindow,
    rest: Receiver<StereoWindow>,
    gain: f64,
    raw_tail: Option<StereoWindow>,
    analog_peq: Option<(f64, Vec<PeqBand>)>,
    /// Set if another filter was chosen
    resampler: Option<StageResampler>,
}

fn prepare(facts: &StreamFacts, opts: DspStreamOptions, done: &AtomicUsize, stop: &AtomicBool) -> Option<Prepared> {
    let rate = facts.src_rate;
    let out_rate = resampled_rate(&opts, rate);
    let resampler = match opts.filter_phase != facts.opts.filter_phase && out_rate != rate {
        true => Some(StageResampler::build(out_rate as f64, rate as f64, &opts.filter_phase)?),
        false => None,
    };
    let analog_peq = analog_peq(&opts, rate);
    let skip_peq = analog_peq.is_some();
    if let Some(src) = PcmSource::open(&opts.file_path).filter(|s| s.frames_from(opts.start_sec) > 0) {
        let gain = match true_peak_headroom_target(&opts, rate).filter(|_| !skip_peq) {
            Some(target) => headroom_scale(target, whole_track_true_peak(&src, &opts, true, stop)?),
            None => 1.0,
        };
        let skip = done.load(Ordering::Relaxed).saturating_sub(facts.lead_in).max(1);
        let (first, rest) = spawn_windows(src, &opts, 0, skip, skip_peq, gain, facts.vu_id.clone()).ok()?;
        return Some(Prepared {
            opts,
            start: facts.lead_in + skip,
            first,
            rest,
            gain,
            raw_tail: None,
            analog_peq,
            resampler,
        });
    }
    let (_, mut left, mut right) = read_pcm_samples_cached(&opts.file_path, opts.start_sec, MAX_IN_RAM_SECS).ok()?;
    if left.is_empty() || LongTail::detect(&opts.file_path, opts.start_sec, rate, &left, &right).is_some() {
        return None;
    }
    let raw = RawEnds::keep(&opts, rate, &left, &right, true);
    let gain = process_whole(&opts, rate, facts.lead_in, skip_peq, &mut left, &mut right, |_, _| {});
    Some(Prepared {
        opts,
        start: 0,
        first: (left, right),
        rest: sync_channel(0).1,
        gain: gain.unwrap_or(1.0),
        raw_tail: raw.and_then(|r| r.tail),
        analog_peq,
        resampler,
    })
}

struct Preparing {
    stop: Arc<AtomicBool>,
    result: Receiver<Option<Prepared>>,
    reply: SyncSender<StreamChange>,
}

impl Drop for Preparing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// The audio ahead of the resampler while a stream is being rendered.
pub(crate) struct Source {
    pub left: Vec<f64>,
    pub right: Vec<f64>,
    pub feeder: Option<LongTrackFeeder>,
    pub analog: AnalogCursor,
    pub seams: Seams,
}

impl Source {
    /// Frame of the stream that the buffers begin with.
    pub fn base(&self) -> usize {
        self.feeder.as_ref().map_or(0, |f| f.base)
    }

    /// Have everything ready for a batch that needs the source up to `need_end`. `done` is the first
    /// frame that still has to be rendered, at the source rate and behind the resampler. Returns
    /// `false` when cancelled.
    pub fn advance(&mut self, session: &ProgressiveSession, done: (usize, usize), need_end: usize) -> bool {
        if let Some(f) = self.feeder.as_mut() {
            if !f.ensure(&mut self.left, &mut self.right, &mut self.analog, done.0, need_end, &session.is_cancelled) {
                return false;
            }
        }
        let base = self.base();
        self.seams.apply(Some(session), &mut self.left, &mut self.right, base, done, need_end);
        self.analog.advance_to(&mut self.left, &mut self.right, need_end - base);
        true
    }
}

/// What the stages behind the resampler have to know about a change.
pub(crate) struct Changed {
    pub opts: DspStreamOptions,
    /// Set if another filter was chosen
    pub resampler: Option<StageResampler>,
    /// Frame of the source from which on only the new audio plays
    pub settled: usize,
}

/// Belongs to the thread that renders a stream.
pub(crate) struct Changer {
    session: Arc<ProgressiveSession>,
    facts: StreamFacts,
    done: Arc<AtomicUsize>,
    preparing: Option<Preparing>,
}

impl Changer {
    /// `possible` is `false` for streams that cannot change.
    pub fn new(session: Arc<ProgressiveSession>, facts: StreamFacts, possible: bool) -> Self {
        if possible {
            session.change.lock().running = Some((facts.opts.clone(), facts.src_rate));
        }
        Self { session, facts, done: Arc::default(), preparing: None }
    }

    /// Call between batches, and while waiting. `done` is the first frame of the source that still has
    /// to be rendered, `reach` how far the resampler looks ahead from there.
    pub fn poll(&mut self, source: &mut Source, done: usize, reach: usize) -> Option<Changed> {
        self.done.store(done, Ordering::Relaxed);
        let request = self.session.change.lock().request.take();
        if let Some(Request { opts, reply }) = request {
            if let Some(old) = self.preparing.take() {
                let _ = old.reply.send(StreamChange::Superseded);
            }
            let stop = Arc::new(AtomicBool::new(false));
            let (tx, result) = sync_channel(1);
            let (facts, done, stop_flag) = (self.facts.clone(), self.done.clone(), stop.clone());
            std::thread::spawn(move || {
                roo_dsp::set_macos_dsp_thread_qos();
                let _ = tx.send(prepare(&facts, opts, &done, &stop_flag));
            });
            self.preparing = Some(Preparing { stop, result, reply });
        }
        let prepared = match self.preparing.as_ref()?.result.try_recv() {
            Err(TryRecvError::Empty) => return None,
            result => result.ok().flatten(),
        };
        let preparing = self.preparing.take()?;
        let Some(prepared) = prepared else {
            let _ = preparing.reply.send(StreamChange::Impossible);
            return None;
        };
        let changed = self.apply(source, prepared, done, reach);
        let answer = changed.as_ref().map_or(StreamChange::TooLate, |c| {
            let from = c.settled - self.fade_frames();
            let sec = from.saturating_sub(self.facts.lead_in) as f64 / self.facts.src_rate as f64;
            StreamChange::Changed { at_sec: self.facts.opts.start_sec.max(0.0) + sec }
        });
        let _ = preparing.reply.send(answer);
        changed
    }

    fn fade_frames(&self) -> usize {
        self.facts.src_rate as usize * 3 / 10
    }

    /// `None` if the stream ends before the change could be heard.
    fn apply(&mut self, source: &mut Source, new: Prepared, done: usize, reach: usize) -> Option<Changed> {
        let fade = self.fade_frames();
        let total = self.facts.total_frames;
        let reach = new.resampler.as_ref().map_or(reach, |r| r.reach().max(reach));
        let at = (done + reach + LOOK_AHEAD).max(source.base() + source.analog.settled_from()).max(new.start);
        let end = at + fade;
        if end >= total {
            return None;
        }

        let Prepared { opts, start, first: (mut l, mut r), rest, gain, raw_tail, analog_peq, resampler } = new;
        while start + l.len() < end {
            match rest.recv_timeout(Duration::from_millis(100)) {
                Ok((a, b)) if !a.is_empty() => {
                    l.extend_from_slice(&a);
                    r.extend_from_slice(&b);
                }
                Err(RecvTimeoutError::Timeout) if self.session.is_cancelled.load(Ordering::Relaxed) => return None,
                Err(RecvTimeoutError::Timeout) => {}
                // The file ends earlier than its headers announced
                _ => {
                    l.resize(end - start, 0.0);
                    r.resize(end - start, 0.0);
                }
            }
        }
        l.truncate(total - start);
        r.truncate(total - start);
        if let Some(f) = source.feeder.as_mut().filter(|f| f.base + source.left.len() < end) {
            let cancelled = &self.session.is_cancelled;
            if !f.ensure(&mut source.left, &mut source.right, &mut source.analog, done, end, cancelled) {
                return None;
            }
        }
        let base = source.base();
        source.seams.apply(None, &mut source.left, &mut source.right, base, (done, 0), 0);

        let ahead = at - start;
        source.seams.change(
            &self.session,
            &opts,
            self.facts.src_rate,
            total,
            gain,
            raw_tail,
            &mut l[ahead..],
            &mut r[ahead..],
            at,
        );
        // What the character of the analog devices needs to run in
        let run_in = ahead.min(self.facts.src_rate as usize);
        l.drain(..ahead - run_in);
        r.drain(..ahead - run_in);
        let extra = parse_dsp_extra(&opts);
        source.analog.change(&mut source.left, &mut source.right, at - base, fade, &extra, analog_peq, (l, r), run_in);
        source.feeder = Some(LongTrackFeeder::going_on(total, base, self.facts.src_rate, rest));
        self.facts.opts = opts.clone();
        Some(Changed { opts, resampler, settled: end })
    }
}

impl Drop for Changer {
    fn drop(&mut self) {
        let mut slot = self.session.change.lock();
        *slot = SlotState { finished: true, ..SlotState::default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seam::tests::{linear_ir, opts, samples, tones, worst, Files};
    use crate::session::{cancel_progressive_stream, start_progressive_stream, start_progressive_stream_after};
    use serde_json::{json, Value};
    use std::time::Instant;

    /// Reads like a player, but faster than real time.
    fn play(opts: &DspStreamOptions, token: &str) -> Arc<ProgressiveSession> {
        play_at(8.0, opts, token)
    }

    fn play_at(speed: f64, opts: &DspStreamOptions, token: &str) -> Arc<ProgressiveSession> {
        let s = start_progressive_stream(opts, token).unwrap();
        read_along(&s, opts.start_sec, speed);
        s
    }

    fn read_along(s: &Arc<ProgressiveSession>, start_sec: f64, speed: f64) {
        let secs = roo_decoder::PcmSource::open(&s.change.lock().running.as_ref().unwrap().0.file_path)
            .map_or(30.0, |f| f.frames_from(start_sec) as f64 / f.sample_rate as f64);
        let (weak, started) = (Arc::downgrade(s), Instant::now());
        std::thread::spawn(move || {
            while let Some(s) = weak.upgrade() {
                let at = started.elapsed().as_secs_f64() * speed / secs * s.total_bytes as f64;
                s.record_external_read((at as u64).min(s.bytes_written.load(Ordering::Acquire)));
                drop(s);
                std::thread::sleep(Duration::from_millis(2));
            }
        });
    }

    fn whole(opts: &DspStreamOptions) -> Vec<f64> {
        let s = play_at(1e4, opts, "chg_whole");
        let out = samples(&s);
        cancel_progressive_stream("chg_whole");
        out
    }

    fn change(token: &str, to: &DspStreamOptions) -> StreamChange {
        change_stream_effects(token, &to.file_path, &to.into(), Some(to))
    }

    fn changed_at(token: &str, to: &DspStreamOptions) -> f64 {
        match change(token, to) {
            StreamChange::Changed { at_sec } => at_sec,
            other => panic!("{other:?}"),
        }
    }

    fn peq(gain: f64, linear: bool) -> Value {
        json!(json!({
            "enabled": true, "preGainDb": -3.0, "linearPhase": linear,
            "bands": [{ "type": "peaking", "f0": 100.0, "gain_db": gain, "q": 1.0 }]
        })
        .to_string())
    }

    fn extra(v: Value) -> Value {
        json!(v.to_string())
    }

    /// Largest step between neighbouring samples
    fn steepest(x: &[f64]) -> f64 {
        x.chunks_exact(2).zip(x.chunks_exact(2).skip(1)).map(|(a, b)| (a[0] - b[0]).abs().max((a[1] - b[1]).abs())).fold(0.0, f64::max)
    }

    #[test]
    fn test_stream_goes_over_to_new_settings() {
        let files = Files::new("change");
        let rate = 44_100u32;
        let n = rate as usize * 30;
        let ir = files.wav("ir.wav", rate, &linear_ir(), &linear_ir());
        let path = files.wav("a.wav", rate, &tones(0, n, rate, 0.3), &tones(9000, n, rate, 0.25));
        let crossfeed = extra(json!({ "crossfeedEnabled": true, "crossfeedPreset": "natural", "crossfeedLevel": 0.6 }));
        let cases = [
            ("eq", rate, json!({ "peq_json": peq(4.0, false) }), json!({ "peq_json": peq(-6.0, false) })),
            ("eq on", rate, json!({}), json!({ "peq_json": peq(6.0, false) })),
            ("eq off", rate, json!({ "peq_json": peq(6.0, false) }), json!({})),
            ("conv", rate, json!({}), json!({ "conv_json": json!({ "enabled": true, "irPath": ir }).to_string() })),
            ("gain", rate, json!({ "gain_db": -2.0 }), json!({ "gain_db": -9.0, "dsp_extra_json": crossfeed })),
            ("up linear eq", 176_400, json!({ "peq_json": peq(4.0, true) }), json!({ "peq_json": peq(9.0, true) })),
            ("up filter", 176_400, json!({}), json!({ "filter_phase": "sinc-m" })),
            ("up off", 176_400, json!({ "peq_json": peq(4.0, false) }), json!({})),
        ];
        for (name, out, from, to) in cases {
            let o = |v: &Value| opts(&path, None, out, v.clone());
            let (from, to) = (o(&from), o(&to));
            let (old, new) = (whole(&from), whole(&to));
            let s = play(&from, "chg");
            std::thread::sleep(Duration::from_millis(1200));
            let at = changed_at("chg", &to);
            let got = samples(&s);
            cancel_progressive_stream("chg");
            assert_eq!(got.len(), old.len(), "{name}");
            // The answer counts from the start of the track, the stream begins with silence
            let frame = |sec: f64| ((sec + 0.8) * out as f64) as usize * 2;
            let edge = if out == rate { 0.0 } else { 0.9 }; // the filters and their own change
            let (a, b) = (frame(at - edge), frame(at + 0.31 + edge));
            assert!(at > 5.0 && at < 26.0, "{name}: {at}");
            let (before, after) = (worst(&got[..a], &old[..a]), worst(&got[b..], &new[b..]));
            assert!(before < 1e-6 && after < 1e-6, "{name}: {before} {after}");
            if name == "eq off" {
                assert!(got[b + frame(0.5)..] == new[b + frame(0.5)..], "{name}: not untouched");
            }
            let calm = steepest(&old).max(steepest(&new)) * 1.1;
            assert!(steepest(&got[a..b]) < calm, "{name}: {} {calm}", steepest(&got[a..b]));
        }
    }

    #[test]
    fn test_analog_character_with_its_own_equalizer_changes_too() {
        let files = Files::new("change_analog");
        let rate = 44_100u32;
        let n = rate as usize * 30;
        let path = files.wav("a.wav", rate, &tones(0, n, rate, 0.3), &tones(9000, n, rate, 0.25));
        let tube = |peq: Option<Value>, mode: &str| {
            opts(&path, None, rate, json!({ "peq_json": peq, "dsp_extra_json": extra(json!({ "analogMode": mode, "analogAmount": 0.6 })) }))
        };
        let cases = [
            ("eq", tube(Some(peq(3.0, false)), "tape"), tube(Some(peq(-9.0, false)), "tape")),
            ("eq joins", tube(Some(peq(3.0, true)), "tape"), tube(Some(peq(3.0, false)), "vinyl")),
            ("off", tube(Some(peq(3.0, false)), "tape"), opts(&path, None, rate, json!({ "peq_json": peq(3.0, false) }))),
        ];
        for (name, from, to) in cases {
            let (old, new) = (whole(&from), whole(&to));
            let s = play(&from, "chg_an");
            std::thread::sleep(Duration::from_millis(1200));
            let at = changed_at("chg_an", &to);
            let got = samples(&s);
            cancel_progressive_stream("chg_an");
            assert_eq!(got.len(), old.len());
            let (a, b) = (((at + 0.8) * rate as f64) as usize * 2, ((at + 2.8) * rate as f64) as usize * 2);
            let (before, after) = (worst(&got[..a], &old[..a]), worst(&got[b..], &new[b..]));
            assert!(before < 1e-6 && after < 1e-3, "{name}: {before} {after}");
            let calm = steepest(&old).max(steepest(&new)) * 1.1;
            assert!(steepest(&got[a..b]) < calm, "{name}");
        }
    }

    #[test]
    fn test_analog_character_of_another_stream_does_not_reach_this_one() {
        let files = Files::new("chg_zones");
        let rate = 44_100u32;
        let n = rate as usize * 20;
        let path = files.wav("a.wav", rate, &tones(0, n, rate, 0.3), &tones(9000, n, rate, 0.25));
        let to = |mode: &str| opts(&path, None, rate, json!({ "dsp_extra_json": extra(json!({ "analogMode": mode, "analogAmount": 0.6 })) }));
        let expected = whole(&to("vinyl"));
        let kitchen = play(&to("vinyl"), "chg_zone1");
        let study = play(&to("cassette"), "chg_zone2");
        std::thread::sleep(Duration::from_millis(300));
        assert!(matches!(change("chg_zone2", &to("tape")), StreamChange::Changed { .. }));
        assert_eq!(samples(&kitchen), expected);
        drop(study);
        cancel_progressive_stream("chg_zone1");
        cancel_progressive_stream("chg_zone2");
    }

    #[test]
    fn test_limiter_begins_without_a_step_on_a_loud_untouched_file() {
        let files = Files::new("chg_loud");
        // Every sample at 0.9, but the wave between the samples reaches 1.27
        let x: Vec<f64> = (0..44_100 * 30).map(|i| if i / 2 % 2 == 0 { 0.9 } else { -0.9 }).collect();
        let path = files.wav("a.wav", 44_100, &x, &x);
        let to = |gain: Option<f64>| opts(&path, None, 0, json!({ "gain_db": gain }));
        let s = play(&to(None), "chg_loud");
        std::thread::sleep(Duration::from_millis(500));
        assert!(matches!(change("chg_loud", &to(Some(-1.0))), StreamChange::Changed { .. }));
        let l: Vec<f64> = samples(&s).into_iter().step_by(2).collect();
        let steps = l[l.len() / 20..l.len() - 1000].windows(2).map(|w| (w[0].abs() - w[1].abs()).abs());
        let worst = steps.fold(0.0, f64::max);
        let (first, last) = (l[l.len() / 20].abs(), l[l.len() - 1000].abs());
        assert!((first - 0.9).abs() < 1e-3 && last < 0.8, "{first} {last}");
        assert!(worst < 0.002, "{worst}");
    }

    #[test]
    fn test_only_the_last_of_quick_changes_is_heard() {
        let files = Files::new("change_quick");
        let rate = 96_000u32;
        let n = rate as usize * 60;
        let x = tones(0, n, rate, 0.3);
        let path = files.wav("a.wav", rate, &x, &x);
        let o = |gain: f64| opts(&path, None, rate, json!({ "peq_json": peq(gain, false) }));
        let s = play(&o(1.0), "chg_q");
        let waiting: Vec<_> = (2..8)
            .map(|i| {
                let to = o(i as f64);
                std::thread::sleep(Duration::from_millis(40));
                std::thread::spawn(move || change("chg_q", &to))
            })
            .collect();
        let answers: Vec<_> = waiting.into_iter().map(|t| t.join().unwrap()).collect();
        assert!(matches!(answers[5], StreamChange::Changed { .. }), "{answers:?}");
        assert!(answers[..5].iter().all(|a| matches!(a, StreamChange::Superseded | StreamChange::Changed { .. })));
        let StreamChange::Changed { at_sec } = answers[5] else { return };
        let (got, new) = (samples(&s), whole(&o(7.0)));
        cancel_progressive_stream("chg_q");
        let b = ((at_sec + 0.8 + 0.31) * rate as f64) as usize * 2;
        assert!(worst(&got[b..], &new[b..]) < 1e-6);
    }

    #[test]
    fn test_changes_that_a_running_stream_cannot_make() {
        let files = Files::new("change_not");
        let rate = 44_100u32;
        let x = tones(0, rate as usize * 6, rate, 0.3);
        let path = files.wav("a.wav", rate, &x, &x);
        let o = |v: Value| opts(&path, None, rate, v);
        let s = play(&o(json!({})), "chg_no");
        assert_eq!(change("chg_no", &o(json!({ "target_rate": 88_200 }))), StreamChange::Impossible);
        assert_eq!(change("chg_no", &o(json!({ "dsd_mode": "dsd64" }))), StreamChange::Impossible);
        assert_eq!(change("chg_no", &o(json!({ "bits": 24 }))), StreamChange::Impossible);
        assert_eq!(change("chg_no", &o(json!({ "file_path": "b.wav" }))), StreamChange::Impossible);
        assert_eq!(change("chg_none", &o(json!({}))), StreamChange::Impossible);
        samples(&s);
        assert_eq!(change("chg_no", &o(json!({ "gain_db": -3.0 }))), StreamChange::TooLate);
        cancel_progressive_stream("chg_no");
    }

    #[test]
    fn test_next_track_follows_the_changed_one() {
        let files = Files::new("change_next");
        let rate = 44_100u32;
        let ir = files.wav("ir.wav", rate, &linear_ir(), &linear_ir());
        let (n, cut) = (rate as usize * 46, rate as usize * 40);
        let x = tones(0, n, rate, 0.2);
        let w = files.wav("w.wav", rate, &x, &x);
        let a = files.wav("a.wav", rate, &x[..cut], &x[..cut]);
        let b = files.wav("b.wav", rate, &x[cut..], &x[cut..]);
        let eq = json!({ "gapless": true, "peq_json": peq(-4.0, false) });
        let to = |p: &str| opts(p, Some(&ir), rate, eq.clone());
        let expected = whole(&to(&w));
        // One stream starts without anything that would continue in the next
        for from in [json!({ "gapless": true }), json!({ "gapless": true, "peq_json": peq(5.0, true) })] {
            let first = play(&opts(&a, None, rate, from), "chg_a");
            std::thread::sleep(Duration::from_millis(500));
            changed_at("chg_a", &to(&a));
            let second = start_progressive_stream_after(&to(&b), "chg_b", Some("chg_a")).unwrap();
            read_along(&second, 0.0, 8.0);
            let mut joined = samples(&first);
            let at = joined.len();
            joined.extend(samples(&second));
            cancel_progressive_stream("chg_a");
            cancel_progressive_stream("chg_b");
            assert_eq!(joined.len(), expected.len());
            let from = at - rate as usize * 4;
            let error = worst(&joined[from..], &expected[from..]);
            assert!(error < 1e-6, "{error}");
        }
    }

    #[test]
    fn test_dsd_goes_over_ahead_of_the_modulator() {
        let files = Files::new("change_dsd");
        let rate = 44_100u32;
        let n = rate as usize * 30;
        let x = tones(0, n, rate, 0.2);
        let path = files.wav("a.wav", rate, &x, &x);
        let o = |v: Value| {
            let mut v = v;
            v["dsd_mode"] = json!("dsd64");
            opts(&path, None, 0, v)
        };
        // Left channel of the DSF blocks, averaged over 1024 bits
        let level = |s: &Arc<ProgressiveSession>| -> Vec<f64> {
            while !s.is_completed.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
            }
            let left: Vec<u8> =
                std::fs::read(&s.temp_file_path).unwrap()[92..].chunks_exact(8192).flat_map(|b| b[..4096].to_vec()).collect();
            left.chunks_exact(128).map(|c| c.iter().map(|b| b.count_ones()).sum::<u32>() as f64 / 512.0 - 1.0).collect()
        };
        let cases = [
            (json!({}), json!({ "peq_json": peq(-9.0, false) })),
            (json!({ "peq_json": peq(-9.0, false) }), json!({ "filter_phase": "minimum", "dsd_order": 7 })),
        ];
        for (from, to) in cases {
            let (from, to) = (o(from), o(to));
            let render = |o: &DspStreamOptions| {
                let y = level(&play_at(1e4, o, "chg_dw"));
                cancel_progressive_stream("chg_dw");
                y
            };
            let (old, new) = (render(&from), render(&to));
            let s = play(&from, "chg_d");
            std::thread::sleep(Duration::from_millis(800));
            let at = changed_at("chg_d", &to);
            let got = level(&s);
            cancel_progressive_stream("chg_d");
            assert_eq!(got.len(), old.len());
            let block = |sec: f64| ((sec + 1.0) * 2_822_400.0 / 1024.0) as usize;
            let (a, b) = (block(at - 0.6), block(at + 1.0));
            let noise = 0.02;
            let (before, after) = (worst(&got[..a], &old[..a]), worst(&got[b..], &new[b..]));
            assert!(before < noise && after < noise, "{before} {after}");
            assert!(worst(&old[..a], &new[..a]) > 3.0 * noise || to.dsd_order == 7);
            // Nothing in between exceeds both
            let peak = |y: &[f64]| y.iter().fold(0.0f64, |m, v| m.max(v.abs()));
            assert!(peak(&got[a..b]) < peak(&old).max(peak(&new)) + 2.0 * noise, "{}", peak(&got[a..b]));
        }
    }
}
