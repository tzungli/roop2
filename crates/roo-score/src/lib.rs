//! Built-in music note recognition & Piano Jianpu (簡譜) generator powered by
//! Spotify's open-source Basic Pitch (`nmp.onnx`, Apache-2.0) running on pure-Rust `tract-onnx`.

use std::fs::File;
use std::io::Cursor;
use std::path::Path;
use std::sync::OnceLock;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymphError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use tract_onnx::prelude::*;

/// Official Spotify Basic Pitch ICASSP 2022 ONNX model (Apache-2.0, ~225 KB).
const BASIC_PITCH_ONNX: &[u8] = include_bytes!("../../../src-tauri/assets/basic_pitch_nmp.onnx");

const TARGET_SR: usize = 22_050;
const FFT_HOP: usize = 256;
/// Exact Basic Pitch model input length: 43,844 samples (~1.988 s at 22,050 Hz).
const AUDIO_N_SAMPLES: usize = 43_844;
/// 30 frames overlap between adjacent windows (15 frames trimmed from each side).
const OVERLAP_FRAMES: usize = 30;
const HALF_OVERLAP: usize = OVERLAP_FRAMES / 2;
const HOP_SAMPLES: usize = AUDIO_N_SAMPLES - OVERLAP_FRAMES * FFT_HOP; // 36,164 samples
const FRAMES_PER_SEC: f32 = TARGET_SR as f32 / FFT_HOP as f32; // ~86.1328 fps
const MAX_DURATION_S: usize = 12 * 60; // Cap analysis at 12 minutes
const MIDI_OFFSET: u8 = 21; // A0
const NUM_PITCHES: usize = 88; // A0..C8

type OnnxPlan = SimplePlan<TypedFact, Box<dyn TypedOp>, Graph<TypedFact, Box<dyn TypedOp>>>;

struct LoadedModel {
    plan: OnnxPlan,
    note_out_idx: usize,
    onset_out_idx: usize,
}

static MODEL: OnceLock<Result<LoadedModel, String>> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteEvent {
    pub start_s: f32,
    pub end_s: f32,
    /// MIDI note number (21 = A0 .. 108 = C8; 60 = C4 Middle C).
    pub midi: u8,
    /// 0.0..=1.0 confidence / velocity.
    pub velocity: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoreResult {
    /// Tonic pitch class (0 = C, 1 = C#/Db, ..., 11 = B).
    pub tonic: u8,
    pub is_minor: bool,
    /// Human-readable Jianpu key signature, e.g. "1 = C", "1 = G", "1 = E♭ (Cm)".
    pub key_label: String,
    pub duration_s: f32,
    /// Melody-focused note events sorted by `start_s`.
    pub notes: Vec<NoteEvent>,
}

fn load_model() -> Result<&'static LoadedModel> {
    let res = MODEL.get_or_init(|| {
        let mut cursor = Cursor::new(BASIC_PITCH_ONNX);
        let raw = tract_onnx::onnx()
            .model_for_read(&mut cursor)
            .map_err(|e| format!("onnx parse failed: {e}"))?;

        let typed = raw
            .with_input_fact(0, InferenceFact::dt_shape(f32::datum_type(), tvec![1, AUDIO_N_SAMPLES, 1]))
            .map_err(|e| format!("onnx input fact failed: {e}"))?
            .into_optimized()
            .map_err(|e| format!("onnx optimize failed: {e}"))?;

        let mut note_idx = None;
        let mut onset_idx = None;
        let mut shape88 = Vec::new();
        for (i, outlet) in typed.outputs.iter().enumerate() {
            let name = typed.node(outlet.node).name.to_ascii_lowercase();
            let shape = typed.outlet_fact(*outlet).map(|f| f.shape.to_vec()).unwrap_or_default();
            #[cfg(test)]
            eprintln!("ONNX output[{i}]: name={name} shape={shape:?}");
            let is_88 = shape.last().and_then(|d| d.to_i64().ok()) == Some(88);
            if name.contains("onset") {
                onset_idx = Some(i);
            } else if name.contains("note") {
                note_idx = Some(i);
            }
            if is_88 {
                shape88.push(i);
            }
        }
        // In Spotify Basic Pitch icassp_2022/nmp.onnx:
        // output[0] = onset [1, 172, 88] (StatefulPartitionedCall:2)
        // output[1] = note  [1, 172, 88] (StatefulPartitionedCall:1)
        // output[2] = contour [1, 172, 264] (StatefulPartitionedCall:0)
        let (note_out_idx, onset_out_idx) = match (note_idx, onset_idx) {
            (Some(n), Some(o)) => (n, o),
            _ if shape88.len() >= 2 => (shape88[1], shape88[0]),
            _ => (1, 0),
        };

        let plan = typed
            .into_runnable()
            .map_err(|e| format!("onnx runnable failed: {e}"))?;

        Ok(LoadedModel {
            plan,
            note_out_idx,
            onset_out_idx,
        })
    });
    res.as_ref().map_err(|e| anyhow!("{e}"))
}

/// Decodes any local audio file supported by Symphonia into mono 22,050 Hz f32 samples.
pub fn decode_to_mono_22k(path: &Path) -> Result<(Vec<f32>, f32)> {
    let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe().format(
        &hint,
        mss,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    )?;
    let mut format = probed.format;
    let track = format
        .default_track()
        .ok_or_else(|| anyhow!("no audio track found"))?;
    let track_id = track.id;
    let sr = track.codec_params.sample_rate.ok_or_else(|| anyhow!("unknown sample rate"))? as usize;
    let mut decoder = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;

    let max_in_frames = sr.saturating_mul(MAX_DURATION_S);
    let mut mono = Vec::with_capacity((sr * 60).min(max_in_frames));
    let mut sample_buf: Option<SampleBuffer<f32>> = None;

    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymphError::ResetRequired) => break,
            Err(_) => break,
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(SymphError::DecodeError(_)) => continue,
            Err(_) => break,
        };
        let spec = *decoded.spec();
        let ch = spec.channels.count().max(1);
        let frames = decoded.frames();
        if sample_buf.as_ref().is_none_or(|b| b.capacity() < frames * ch) {
            sample_buf = Some(SampleBuffer::<f32>::new((frames * ch) as u64, spec));
        }
        let buf = sample_buf.as_mut().unwrap();
        buf.copy_interleaved_ref(decoded);
        let samples = buf.samples();
        let inv_ch = 1.0 / ch as f32;
        for frame in samples.chunks_exact(ch) {
            let sum: f32 = frame.iter().copied().sum();
            mono.push(sum * inv_ch);
        }
        if mono.len() >= max_in_frames {
            mono.truncate(max_in_frames);
            break;
        }
    }

    let duration_s = mono.len() as f32 / sr as f32;
    let resampled = resample_mono(&mono, sr, TARGET_SR);
    Ok((resampled, duration_s))
}

/// Fast anti-aliased decimation + linear resampling to 22,050 Hz.
fn resample_mono(input: &[f32], from_sr: usize, to_sr: usize) -> Vec<f32> {
    if input.is_empty() || from_sr == to_sr {
        return input.to_vec();
    }
    let ratio = from_sr as f64 / to_sr as f64;
    let out_len = ((input.len() as f64) / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_len);
    if ratio > 1.5 {
        // Simple boxcar anti-aliasing filter before downsampling
        let win = ratio.ceil() as usize;
        for i in 0..out_len {
            let center = i as f64 * ratio;
            let start = (center as usize).saturating_sub(win / 2);
            let end = (start + win).min(input.len());
            let sum: f32 = input[start..end].iter().copied().sum();
            out.push(sum / (end - start).max(1) as f32);
        }
    } else {
        for i in 0..out_len {
            let pos = i as f64 * ratio;
            let idx = pos as usize;
            let frac = (pos - idx as f64) as f32;
            let a = input[idx];
            let b = input.get(idx + 1).copied().unwrap_or(a);
            out.push(a + (b - a) * frac);
        }
    }
    out
}

fn run_basic_pitch_matrices(
    samples_22k: &[f32],
) -> Result<(Vec<[f32; NUM_PITCHES]>, Vec<[f32; NUM_PITCHES]>)> {
    let model = load_model()?;
    // Pad front by HALF_OVERLAP * FFT_HOP so frame 0 aligns with t = 0.0s
    let pad_front = HALF_OVERLAP * FFT_HOP;
    let mut padded = Vec::with_capacity(pad_front + samples_22k.len() + AUDIO_N_SAMPLES);
    padded.resize(pad_front, 0.0f32);
    padded.extend_from_slice(samples_22k);

    let mut all_notes: Vec<[f32; NUM_PITCHES]> = Vec::new();
    let mut all_onsets: Vec<[f32; NUM_PITCHES]> = Vec::new();

    let mut offset = 0usize;
    let mut window = vec![0.0f32; AUDIO_N_SAMPLES];
    while offset < padded.len() {
        let avail = (padded.len() - offset).min(AUDIO_N_SAMPLES);
        window[..avail].copy_from_slice(&padded[offset..offset + avail]);
        if avail < AUDIO_N_SAMPLES {
            window[avail..].fill(0.0);
        }
        let tensor = Tensor::from_shape(&[1, AUDIO_N_SAMPLES, 1], &window)?;
        let outputs = model.plan.run(tvec!(tensor.into()))?;
        let note_t = outputs[model.note_out_idx].to_array_view::<f32>()?;
        let onset_t = outputs[model.onset_out_idx].to_array_view::<f32>()?;
        let n_frames = note_t.shape()[1];
        let trim_start = HALF_OVERLAP.min(n_frames);
        let trim_end = n_frames.saturating_sub(HALF_OVERLAP).max(trim_start);
        for f in trim_start..trim_end {
            let mut nr = [0.0f32; NUM_PITCHES];
            let mut or = [0.0f32; NUM_PITCHES];
            for p in 0..NUM_PITCHES {
                nr[p] = note_t[[0, f, p]];
                or[p] = onset_t[[0, f, p]];
            }
            all_notes.push(nr);
            all_onsets.push(or);
        }
        offset += HOP_SAMPLES;
        if offset >= samples_22k.len() + pad_front {
            break;
        }
    }
    Ok((all_notes, all_onsets))
}

/// Runs Spotify Basic Pitch ONNX inference on mono 22,050 Hz audio and extracts a Piano Jianpu score.
pub fn transcribe_samples(samples_22k: &[f32], duration_s: f32) -> Result<ScoreResult> {
    if samples_22k.is_empty() {
        return Ok(ScoreResult {
            tonic: 0,
            is_minor: false,
            key_label: "1 = C".into(),
            duration_s: 0.0,
            notes: Vec::new(),
        });
    }

    let (all_notes, all_onsets) = run_basic_pitch_matrices(samples_22k)?;
    let raw_notes = extract_notes(&all_notes, &all_onsets, duration_s);
    let (tonic, is_minor, key_label) = detect_key(&raw_notes);
    let melody = filter_melody_for_jianpu(raw_notes);

    Ok(ScoreResult {
        tonic,
        is_minor,
        key_label,
        duration_s,
        notes: melody,
    })
}

/// Runs Spotify Basic Pitch ONNX inference on an **isolated mono 44.1 kHz vocal stem**
/// (e.g. from UVR MDX-Net `mix - instrumental`) and extracts a strictly monophonic,
/// studio-clean lead vocal melody for Jianpu & Staff display.
pub fn transcribe_vocal_samples_44k(vocal_44k: &[f32], duration_s: f32) -> Result<ScoreResult> {
    if vocal_44k.is_empty() {
        return Ok(ScoreResult {
            tonic: 0,
            is_minor: false,
            key_label: "1 = C".into(),
            duration_s: 0.0,
            notes: Vec::new(),
        });
    }
    let samples_22k = resample_mono(vocal_44k, 44_100, TARGET_SR);
    let (all_notes, all_onsets) = run_basic_pitch_matrices(&samples_22k)?;
    let melody = extract_monophonic_vocal_melody(&all_notes, &all_onsets, duration_s);
    let (tonic, is_minor, key_label) = detect_key(&melody);

    Ok(ScoreResult {
        tonic,
        is_minor,
        key_label,
        duration_s,
        notes: melody,
    })
}

/// Strictly monophonic lead vocal melody decoder for isolated vocal stems:
/// 1. Restricts pitch to human singing range (A2=45 .. E6=88) and suppresses octave harmonics.
/// 2. Smooths 1-3 frame vibrato/consonant dropouts and brief pitch-slide glitches.
/// 3. Segments continuous vocal contours into clean notes while preserving repeated-note onsets.
fn extract_monophonic_vocal_melody(
    frames: &[[f32; NUM_PITCHES]],
    onsets: &[[f32; NUM_PITCHES]],
    duration_s: f32,
) -> Vec<NoteEvent> {
    const MIN_P: usize = (45 - MIDI_OFFSET) as usize; // A2 (110 Hz)
    const MAX_P: usize = (88 - MIDI_OFFSET) as usize; // E6 (1318 Hz)
    const FRAME_THRESH: f32 = 0.36;
    const REARTIC_ONSET: f32 = 0.52;
    const MIN_LEN_FRAMES: usize = 11; // ~128 ms (filters consonant/slide glitches)

    let n = frames.len();
    if n < MIN_LEN_FRAMES {
        return Vec::new();
    }

    // Step 1: Pick the single dominant fundamental pitch per frame (with octave-overtone suppression)
    let mut track: Vec<Option<u8>> = Vec::with_capacity(n);
    let mut conf: Vec<f32> = Vec::with_capacity(n);
    let mut prev_p: Option<usize> = None;

    for f in 0..n {
        let mut best_p: Option<usize> = None;
        let mut best_score = FRAME_THRESH;
        for p in MIN_P..=MAX_P {
            let mut s = frames[f][p];
            if s < FRAME_THRESH {
                continue;
            }
            // Suppress 2nd harmonic (1 octave above a strong fundamental)
            if p >= MIN_P + 12 && frames[f][p - 12] >= s * 0.45 {
                s *= 0.42;
            }
            // Suppress 3rd harmonic (octave + fifth = 19 semitones above fundamental)
            if p >= MIN_P + 19 && frames[f][p - 19] >= s * 0.55 {
                s *= 0.55;
            }
            // Gentle melodic continuity bonus (prevents jitter between adjacent semitones during vibrato)
            if let Some(pp) = prev_p {
                let d = p.abs_diff(pp);
                if d == 0 {
                    s += 0.09;
                } else if d <= 2 {
                    s += 0.03;
                } else if d >= 12 {
                    s -= 0.06;
                }
            }
            if s > best_score {
                best_score = s;
                best_p = Some(p);
            }
        }
        if let Some(p) = best_p {
            track.push(Some(MIDI_OFFSET + p as u8));
            conf.push(frames[f][p].clamp(0.0, 1.0));
            prev_p = Some(p);
        } else {
            track.push(None);
            conf.push(0.0);
            // Keep prev_p across short breaths; reset after ~0.35s silence
            if f >= 30 && track[f.saturating_sub(30)..f].iter().all(|x| x.is_none()) {
                prev_p = None;
            }
        }
    }

    // Step 2: Fill short 1..=3 frame silence gaps between identical pitches (vibrato dips)
    let mut f = 1usize;
    while f + 3 < n {
        if track[f].is_none() {
            if let Some(left_m) = track[f - 1] {
                for gap in 1..=3 {
                    if f + gap < n && track[f + gap] == Some(left_m) {
                        for k in f..(f + gap) {
                            track[k] = Some(left_m);
                            conf[k] = conf[f - 1].min(conf[f + gap]);
                        }
                        break;
                    }
                }
            }
        }
        f += 1;
    }

    // Step 3: Suppress tiny 1..=4 frame pitch-slide glitches between identical neighbors
    for idx in 1..n.saturating_sub(4) {
        if let Some(left_m) = track[idx - 1] {
            if track[idx] != Some(left_m) {
                for span in 1..=4 {
                    if idx + span < n && track[idx + span] == Some(left_m) {
                        for k in idx..(idx + span) {
                            track[k] = Some(left_m);
                        }
                        break;
                    }
                }
            }
        }
    }

    // Step 4: Segment into NoteEvents, splitting repeated same-pitch syllables on clear onset peaks
    let mut notes: Vec<NoteEvent> = Vec::new();
    let mut i = 0usize;
    while i < n {
        let Some(midi) = track[i] else {
            i += 1;
            continue;
        };
        let p = (midi - MIDI_OFFSET) as usize;
        let start = i;
        let mut end = i + 1;
        let mut peak_v = conf[i];
        while end < n && track[end] == Some(midi) {
            // Re-articulation split when singer repeats the exact same pitch
            if end >= start + MIN_LEN_FRAMES
                && end + 1 < n
                && onsets[end][p] >= REARTIC_ONSET
                && onsets[end][p] >= onsets[end - 1][p]
                && onsets[end][p] >= onsets[end + 1][p]
            {
                break;
            }
            peak_v = peak_v.max(conf[end]);
            end += 1;
        }
        if end.saturating_sub(start) >= MIN_LEN_FRAMES {
            let start_s = (start as f32 / FRAMES_PER_SEC).min(duration_s);
            let end_s = (end as f32 / FRAMES_PER_SEC).min(duration_s);
            if end_s > start_s + 0.08 {
                notes.push(NoteEvent {
                    start_s,
                    end_s,
                    midi,
                    velocity: peak_v.clamp(0.0, 1.0),
                });
            }
        }
        i = end;
    }

    // Step 5: Suppress any remaining isolated octave/accompaniment spike (>= 11 semitones from both neighbors)
    if notes.len() >= 3 {
        let mut cleaned = Vec::with_capacity(notes.len());
        for k in 0..notes.len() {
            if k > 0 && k + 1 < notes.len() {
                let d1 = (notes[k].midi as i16 - notes[k - 1].midi as i16).abs();
                let d2 = (notes[k].midi as i16 - notes[k + 1].midi as i16).abs();
                let short = (notes[k].end_s - notes[k].start_s) < 0.25;
                if d1 >= 11 && d2 >= 11 && short && notes[k].velocity < 0.80 {
                    continue;
                }
            }
            cleaned.push(notes[k].clone());
        }
        notes = cleaned;
    }

    notes
}

/// High-level entry point: decode an audio file and run Basic Pitch ONNX transcription.
pub fn transcribe_file(path: &Path) -> Result<ScoreResult> {
    let (samples, duration_s) = decode_to_mono_22k(path)?;
    transcribe_samples(&samples, duration_s)
}

/// Extracts polyphonic note events from Basic Pitch frame + onset probability matrices.
fn extract_notes(
    frames: &[[f32; NUM_PITCHES]],
    onsets: &[[f32; NUM_PITCHES]],
    duration_s: f32,
) -> Vec<NoteEvent> {
    const ONSET_THRESH: f32 = 0.50;
    const FRAME_THRESH: f32 = 0.30;
    const MIN_LEN_FRAMES: usize = 10; // ~116 ms
    const MAX_GAP_FRAMES: usize = 6;  // ~70 ms tolerance

    let n = frames.len();
    if n < 3 {
        return Vec::new();
    }
    let mut events = Vec::new();

    for p in 0..NUM_PITCHES {
        let mut f = 1usize;
        while f + 1 < n {
            // Local peak in onset probability (or strong sustained frame start)
            let is_onset = onsets[f][p] >= ONSET_THRESH
                && onsets[f][p] >= onsets[f - 1][p]
                && onsets[f][p] >= onsets[f + 1][p];
            if !is_onset {
                f += 1;
                continue;
            }
            let start = f;
            let mut end = f + 1;
            let mut gap = 0usize;
            let mut peak_vel = onsets[f][p].max(frames[f][p]);
            while end < n {
                // Stop if a new onset occurs for the same pitch
                if end > start + 4
                    && end + 1 < n
                    && onsets[end][p] >= ONSET_THRESH
                    && onsets[end][p] >= onsets[end - 1][p]
                    && onsets[end][p] >= onsets[end + 1][p]
                {
                    break;
                }
                if frames[end][p] >= FRAME_THRESH {
                    gap = 0;
                    peak_vel = peak_vel.max(frames[end][p]);
                } else {
                    gap += 1;
                    if gap > MAX_GAP_FRAMES {
                        end = end.saturating_sub(gap);
                        break;
                    }
                }
                end += 1;
            }
            if end.saturating_sub(start) >= MIN_LEN_FRAMES {
                let start_s = (start as f32 / FRAMES_PER_SEC).min(duration_s);
                let end_s = (end as f32 / FRAMES_PER_SEC).min(duration_s);
                if end_s > start_s + 0.05 {
                    events.push(NoteEvent {
                        start_s,
                        end_s,
                        midi: MIDI_OFFSET + p as u8,
                        velocity: peak_vel.clamp(0.0, 1.0),
                    });
                }
            }
            f = end.max(start + 1);
        }
    }

    events.sort_by(|a, b| {
        a.start_s
            .total_cmp(&b.start_s)
            .then_with(|| b.midi.cmp(&a.midi))
    });
    events
}

/// Pure Lead Melody extractor for crisp, singable Piano Jianpu:
/// 1. Drops sub-bass (< C3) and weak/short accompaniment ghosts.
/// 2. Estimates the song's lead-melody register (weighted 70th percentile) and strips bass accompaniment
///    leaking through vocal/melody breaths.
/// 3. Picks the top prominent lead voice per simultaneous onset cluster (90 ms window) with continuity bias.
/// 4. Removes isolated downward accompaniment dips (>= 9 semitones below both neighbors).
fn filter_melody_for_jianpu(notes: Vec<NoteEvent>) -> Vec<NoteEvent> {
    if notes.is_empty() {
        return notes;
    }

    // Stage 1: Drop sub-bass (< C3 = MIDI 48) and weak accompaniment fragments
    let mut cand: Vec<NoteEvent> = notes
        .into_iter()
        .filter(|n| n.midi >= 48 && n.velocity >= 0.50 && (n.end_s - n.start_s) >= 0.13)
        .collect();
    if cand.is_empty() {
        return cand;
    }

    // Stage 2: Estimate lead melody pitch register (weighted 70th percentile of pitch)
    let mut weighted: Vec<(u8, f32)> = cand
        .iter()
        .map(|n| (n.midi, n.velocity * (n.end_s - n.start_s).clamp(0.1, 2.5)))
        .collect();
    weighted.sort_by_key(|(m, _)| *m);
    let total_w: f32 = weighted.iter().map(|(_, w)| *w).sum();
    let mut acc = 0.0f32;
    let mut p70_midi = 67u8;
    for (m, w) in &weighted {
        acc += *w;
        if acc >= total_w * 0.70 {
            p70_midi = *m;
            break;
        }
    }
    let lead_center = p70_midi.clamp(58, 82);
    let melody_floor = lead_center.saturating_sub(10).max(50);

    // Keep notes in the lead melody register (allow slightly lower only if very strong & sustained)
    cand.retain(|n| {
        n.midi >= melody_floor
            || (n.midi + 3 >= melody_floor && n.velocity >= 0.72 && (n.end_s - n.start_s) >= 0.25)
    });
    if cand.is_empty() {
        return cand;
    }

    // Stage 3: Skyline top-voice selection with smooth melodic continuity
    let mut skyline: Vec<NoteEvent> = Vec::new();
    let mut i = 0;
    while i < cand.len() {
        let t0 = cand[i].start_s;
        let mut j = i + 1;
        while j < cand.len() && cand[j].start_s - t0 <= 0.09 {
            j += 1;
        }
        let prev_midi = skyline.last().map(|p| p.midi);
        let best = cand[i..j]
            .iter()
            .max_by(|a, b| {
                let score = |n: &NoteEvent| -> f32 {
                    let upper_bias = (n.midi as f32 - melody_floor as f32).max(0.0) * 0.028;
                    let cont = match prev_midi {
                        Some(pm) => {
                            let jump = (n.midi as i16 - pm as i16).abs() as f32;
                            if jump <= 5.0 { 0.20 } else if jump <= 9.0 { 0.05 } else { -0.04 * (jump - 9.0) }
                        }
                        None => 0.0,
                    };
                    n.velocity + upper_bias + cont
                };
                score(a).total_cmp(&score(b))
            })
            .cloned()
            .unwrap();
        if let Some(prev) = skyline.last_mut() {
            if prev.end_s > best.start_s {
                prev.end_s = best.start_s;
            }
        }
        skyline.push(best);
        i = j;
    }

    // Stage 4: Suppress isolated low accompaniment dips (>= 9 semitones below both neighbors)
    if skyline.len() >= 3 {
        let mut cleaned = Vec::with_capacity(skyline.len());
        for k in 0..skyline.len() {
            if k > 0 && k + 1 < skyline.len() {
                let prev_m = skyline[k - 1].midi as i16;
                let cur_m = skyline[k].midi as i16;
                let next_m = skyline[k + 1].midi as i16;
                let drop_prev = prev_m - cur_m;
                let drop_next = next_m - cur_m;
                if drop_prev >= 9 && drop_next >= 9 && skyline[k].velocity < 0.85 {
                    continue;
                }
            }
            cleaned.push(skyline[k].clone());
        }
        skyline = cleaned;
    }

    skyline
}

/// Krumhansl–Schmuckler key-finding algorithm returning `(tonic_0_to_11, is_minor, label)`.
fn detect_key(notes: &[NoteEvent]) -> (u8, bool, String) {
    const MAJOR: [f32; 12] = [6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88];
    const MINOR: [f32; 12] = [6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17];
    const NAMES: [&str; 12] = ["C", "D♭", "D", "E♭", "E", "F", "F♯", "G", "A♭", "A", "B♭", "B"];

    if notes.is_empty() {
        return (0, false, "1 = C".into());
    }
    let mut hist = [0.0f32; 12];
    for n in notes {
        let dur = (n.end_s - n.start_s).clamp(0.05, 4.0);
        hist[(n.midi % 12) as usize] += dur * n.velocity;
    }
    let mean_h: f32 = hist.iter().sum::<f32>() / 12.0;
    let corr = |profile: &[f32; 12], shift: usize| -> f32 {
        let mean_p: f32 = profile.iter().sum::<f32>() / 12.0;
        let (mut num, mut dh, mut dp) = (0.0f32, 0.0f32, 0.0f32);
        for i in 0..12 {
            let a = hist[(i + shift) % 12] - mean_h;
            let b = profile[i] - mean_p;
            num += a * b;
            dh += a * a;
            dp += b * b;
        }
        if dh * dp <= 1e-9 { 0.0 } else { num / (dh * dp).sqrt() }
    };

    let mut best_score = f32::NEG_INFINITY;
    let mut best_tonic = 0u8;
    let mut best_minor = false;
    for t in 0..12 {
        let maj = corr(&MAJOR, t);
        if maj > best_score {
            best_score = maj;
            best_tonic = t as u8;
            best_minor = false;
        }
        let min = corr(&MINOR, t);
        if min > best_score {
            best_score = min;
            best_tonic = t as u8;
            best_minor = true;
        }
    }
    // In Jianpu, minor keys are written using their relative major tonic (e.g. A minor -> "1 = C (Am)")
    let (jianpu_tonic, label) = if best_minor {
        let rel_major = (best_tonic + 3) % 12;
        (rel_major, format!("1 = {} ({}m)", NAMES[rel_major as usize], NAMES[best_tonic as usize]))
    } else {
        (best_tonic, format!("1 = {}", NAMES[best_tonic as usize]))
    };
    (jianpu_tonic, best_minor, label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_pitch_onnx_recognizes_a4_and_c5() {
        // Synthesize 1.0s of A4 (440 Hz, MIDI 69) + 1.0s of C5 (523.25 Hz, MIDI 72) at 22,050 Hz
        let mut audio = Vec::with_capacity(TARGET_SR * 3);
        let add_tone = |buf: &mut Vec<f32>, freq: f32, dur_s: f32| {
            let n = (TARGET_SR as f32 * dur_s) as usize;
            for i in 0..n {
                let t = i as f32 / TARGET_SR as f32;
                let env = (t / 0.03).min(1.0) * ((dur_s - t) / 0.05).clamp(0.0, 1.0);
                // Add slight 2nd harmonic like a piano tone
                let s = 0.7 * (2.0 * std::f32::consts::PI * freq * t).sin()
                    + 0.25 * (4.0 * std::f32::consts::PI * freq * t).sin();
                buf.push(s * env * 0.6);
            }
        };
        audio.resize(TARGET_SR / 4, 0.0);
        add_tone(&mut audio, 440.0, 0.9);
        audio.resize(audio.len() + TARGET_SR / 8, 0.0);
        add_tone(&mut audio, 523.251, 0.9);
        audio.resize(audio.len() + TARGET_SR / 4, 0.0);

        let dur = audio.len() as f32 / TARGET_SR as f32;
        let score = transcribe_samples(&audio, dur).expect("Basic Pitch ONNX inference failed");
        println!("Detected key: {}, notes: {:?}", score.key_label, score.notes);
        assert!(score.notes.iter().any(|n| n.midi == 69), "Expected A4 (MIDI 69) in {:?}", score.notes);
        assert!(score.notes.iter().any(|n| n.midi == 72), "Expected C5 (MIDI 72) in {:?}", score.notes);
    }

    #[test]
    fn lead_melody_filter_strips_bass_accompaniment_leaks() {
        let raw = vec![
            NoteEvent { start_s: 0.0, end_s: 0.5, midi: 72, velocity: 0.85 }, // C5 melody
            NoteEvent { start_s: 0.5, end_s: 0.8, midi: 45, velocity: 0.70 }, // A2 bass leak -> drop
            NoteEvent { start_s: 0.8, end_s: 1.3, midi: 74, velocity: 0.82 }, // D5 melody
            NoteEvent { start_s: 1.3, end_s: 1.6, midi: 57, velocity: 0.65 }, // A3 low dip between D5 & E5 -> drop
            NoteEvent { start_s: 1.6, end_s: 2.1, midi: 76, velocity: 0.88 }, // E5 melody
        ];
        let mel = filter_melody_for_jianpu(raw);
        let midis: Vec<u8> = mel.iter().map(|n| n.midi).collect();
        assert_eq!(midis, vec![72, 74, 76]);
    }
}
