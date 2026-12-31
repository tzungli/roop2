//! Studio-grade Karaoke vocal removal powered by UVR MDX-Net (`UVR-MDX-NET-Inst_HQ_3.onnx`)
//! running via ONNX Runtime (`ort` dynamic loader) with Windows DirectML GPU acceleration
//! and automatic CPU fallback.

use std::f32::consts::PI;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use ort::environment::Environment;
use ort::ep;
use ort::session::Session;
use ort::value::TensorRef;
use rustfft::num_complex::Complex;
use rustfft::FftPlanner;
use serde::{Deserialize, Serialize};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymphError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// Official UVR-MDX-NET-Inst_HQ_3.onnx STFT parameters.
const TARGET_SR: usize = 44_100;
const N_FFT: usize = 6144;
const HOP_LENGTH: usize = 1024;
const DIM_F: usize = 3072; // N_FFT / 2 (Nyquist bin dropped)
const DIM_T: usize = 256;  // frames per ONNX chunk (~5.94 s)
const COMPENSATION: f32 = 1.035;
const MAX_DURATION_S: usize = 15 * 60;

struct CachedSession {
    session: Session,
    provider: String,
    model_path: String,
}

static ORT_ENV: OnceLock<Result<Environment, String>> = OnceLock::new();
static SESSION_CACHE: OnceLock<Mutex<Option<CachedSession>>> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeparationReport {
    pub provider: String,
    pub duration_s: f32,
    pub elapsed_s: f32,
}

/// Isolated mono 44.1 kHz vocal stem (`mix - instrumental`) for clean lead-melody transcription.
pub struct VocalStem {
    pub mono_44k: Vec<f32>,
    pub duration_s: f32,
    /// Ratio of isolated vocal RMS to original mix RMS (< 0.08 indicates pure instrumental).
    pub vocal_ratio: f32,
    pub provider: String,
}

/// Ensures ONNX Runtime is dynamically initialized from `dll_path` (`%APPDATA%/rooPlayer/runtime/onnxruntime.dll`).
fn ensure_ort(dll_path: &Path) -> Result<&'static Environment> {
    let res = ORT_ENV.get_or_init(|| {
        // Ensure Windows can find sibling DirectML.dll in the same directory
        if let Some(dir) = dll_path.parent() {
            if let Ok(cur_path) = std::env::var("PATH") {
                let d = dir.to_string_lossy();
                if !cur_path.contains(d.as_ref()) {
                    std::env::set_var("PATH", format!("{d};{cur_path}"));
                }
            }
        }
        ort::init_from(dll_path)
            .map_err(|e| format!("ort init_from failed: {e}"))?
            .with_name("rooplayer_mdx")
            .build()
            .map_err(|e| format!("ort env build failed: {e}"))
    });
    res.as_ref().map_err(|e| anyhow!("{e}"))
}

fn with_session<T>(
    dll_path: &Path,
    model_path: &Path,
    f: impl FnOnce(&mut Session, &str) -> Result<T>,
) -> Result<T> {
    let env = ensure_ort(dll_path)?;
    let lock = SESSION_CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = lock.lock().map_err(|_| anyhow!("session lock poisoned"))?;
    let mpath_str = model_path.to_string_lossy().into_owned();
    let needs_load = guard.as_ref().is_none_or(|c| c.model_path != mpath_str);
    if needs_load {
        // Try DirectML GPU first (DirectML requires memory_pattern=false & parallel_execution=false
        // and error_on_failure() so silent CPU fallback cannot masquerade as DirectML GPU).
        let try_dml = || -> Result<Session> {
            let b = Session::builder(env).map_err(|e| anyhow!("{e}"))?;
            let mut b = b
                .with_memory_pattern(false)
                .map_err(|e| anyhow!("{e}"))?
                .with_parallel_execution(false)
                .map_err(|e| anyhow!("{e}"))?
                .with_execution_providers([
                    ep::DirectML::default()
                        .with_device_id(0)
                        .build()
                        .error_on_failure(),
                ])
                .map_err(|e| anyhow!("{e}"))?;
            b.commit_from_file(model_path).map_err(|e| anyhow!("{e}"))
        };
        let (session, provider) = match try_dml() {
            Ok(s) => (s, "DirectML GPU".to_string()),
            Err(dml_err) => {
                eprintln!("[roo-karaoke] DirectML GPU unavailable, falling back to CPU: {dml_err}");
                let b = Session::builder(env).map_err(|e| anyhow!("{e}"))?;
                let mut b = b
                    .with_execution_providers([ep::CPU::default().build()])
                    .map_err(|e| anyhow!("{e}"))?;
                let s = b.commit_from_file(model_path).map_err(|e| anyhow!("{e}"))?;
                (s, "CPU".to_string())
            }
        };
        *guard = Some(CachedSession {
            session,
            provider,
            model_path: mpath_str,
        });
    }
    let cached = guard.as_mut().unwrap();
    f(&mut cached.session, &cached.provider)
}

/// Decodes any Symphonia-supported audio file to stereo 44.1 kHz planar f32 `(left, right)`.
fn decode_to_stereo_44k(path: &Path) -> Result<(Vec<f32>, Vec<f32>, f32)> {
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
    let track = format.default_track().ok_or_else(|| anyhow!("no audio track"))?;
    let track_id = track.id;
    let sr = track.codec_params.sample_rate.ok_or_else(|| anyhow!("unknown sample rate"))? as usize;
    let mut decoder = symphonia::default::get_codecs().make(&track.codec_params, &DecoderOptions::default())?;

    let max_frames = sr.saturating_mul(MAX_DURATION_S);
    let mut left = Vec::with_capacity((sr * 60).min(max_frames));
    let mut right = Vec::with_capacity((sr * 60).min(max_frames));
    let mut sample_buf: Option<SampleBuffer<f32>> = None;

    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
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
        for frame in samples.chunks_exact(ch) {
            let l = frame[0];
            let r = if ch >= 2 { frame[1] } else { frame[0] };
            left.push(l);
            right.push(r);
        }
        if left.len() >= max_frames {
            left.truncate(max_frames);
            right.truncate(max_frames);
            break;
        }
    }

    let duration_s = left.len() as f32 / sr as f32;
    if sr == TARGET_SR {
        return Ok((left, right, duration_s));
    }
    Ok((resample_channel(&left, sr, TARGET_SR), resample_channel(&right, sr, TARGET_SR), duration_s))
}

fn resample_channel(input: &[f32], from_sr: usize, to_sr: usize) -> Vec<f32> {
    if input.is_empty() || from_sr == to_sr {
        return input.to_vec();
    }
    let ratio = from_sr as f64 / to_sr as f64;
    let out_len = ((input.len() as f64) / ratio).floor() as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos as usize;
        let frac = (pos - idx as f64) as f32;
        let a = input[idx];
        let b = input.get(idx + 1).copied().unwrap_or(a);
        out.push(a + (b - a) * frac);
    }
    out
}

fn hann_window(n: usize) -> Vec<f32> {
    (0..n).map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / n as f32).cos())).collect()
}

/// Core UVR MDX-Net separation returning `(mix_l, mix_r, inst_l, inst_r, duration_s, provider)`.
fn run_mdx_separation<F>(
    dll_path: &Path,
    model_path: &Path,
    input_path: &Path,
    mut on_progress: F,
) -> Result<(Vec<f32>, Vec<f32>, Vec<f32>, Vec<f32>, f32, String)>
where
    F: FnMut(f32),
{
    let (left, right, duration_s) = decode_to_stereo_44k(input_path)?;
    let n_samples = left.len();
    if n_samples == 0 {
        return Err(anyhow!("empty audio file"));
    }
    on_progress(0.05);

    let chunk_size = HOP_LENGTH * (DIM_T - 1); // 261,120 samples (~5.92 s)
    let trim = N_FFT / 2;                      // 3,072 samples reflect margin
    let gen_size = chunk_size - 2 * trim;      // valid center region per chunk (~5.78 s)
    let win = hann_window(N_FFT);

    let mut planner = FftPlanner::<f32>::new();
    let fft_fwd = planner.plan_fft_forward(N_FFT);
    let fft_inv = planner.plan_fft_inverse(N_FFT);
    let inv_scale = 1.0 / N_FFT as f32;

    // Pad audio by `trim` on both ends + tail so every chunk is full `chunk_size`
    let pad_right = trim + gen_size - (n_samples % gen_size);
    let total_padded = trim + n_samples + pad_right;
    let mut pad_l = vec![0.0f32; total_padded];
    let mut pad_r = vec![0.0f32; total_padded];
    pad_l[trim..trim + n_samples].copy_from_slice(&left);
    pad_r[trim..trim + n_samples].copy_from_slice(&right);

    let mut out_l = vec![0.0f32; n_samples];
    let mut out_r = vec![0.0f32; n_samples];

    let num_chunks = n_samples.div_ceil(gen_size);
    let mut fft_buf = vec![Complex::new(0.0f32, 0.0f32); N_FFT];
    let mut spec = vec![0.0f32; 4 * DIM_F * DIM_T];
    let mut chunk_l_out = vec![0.0f32; chunk_size + N_FFT];
    let mut chunk_r_out = vec![0.0f32; chunk_size + N_FFT];
    let mut norm_buf = vec![0.0f32; chunk_size + N_FFT];
    let stride_c = DIM_F * DIM_T;
    let stride_f = DIM_T;

    let provider = with_session(dll_path, model_path, |session, prov| {
        for ci in 0..num_chunks {
            let start = ci * gen_size;
            let seg_l = &pad_l[start..start + chunk_size];
            let seg_r = &pad_r[start..start + chunk_size];

            // 1. Forward STFT with center=True reflect padding -> [1, 4, DIM_F, DIM_T]
            spec.fill(0.0);
            let half = N_FFT / 2;
            for ch in 0..2 {
                let seg = if ch == 0 { seg_l } else { seg_r };
                for t in 0..DIM_T {
                    let center = (t * HOP_LENGTH) as isize;
                    for k in 0..N_FFT {
                        let idx = center + k as isize - half as isize;
                        let r_idx = reflect_index(idx, chunk_size);
                        fft_buf[k] = Complex::new(seg[r_idx] * win[k], 0.0);
                    }
                    fft_fwd.process(&mut fft_buf);
                    let c_re = ch * 2;
                    let c_im = ch * 2 + 1;
                    for f in 0..DIM_F {
                        spec[c_re * stride_c + f * stride_f + t] = fft_buf[f].re;
                        spec[c_im * stride_c + f * stride_f + t] = fft_buf[f].im;
                    }
                }
            }

            // 2. ONNX Runtime (DirectML GPU / CPU) inference
            let input_val = TensorRef::from_array_view(([1usize, 4, DIM_F, DIM_T], spec.as_slice()))
                .map_err(|e| anyhow!("{e}"))?;
            let outputs = session.run(ort::inputs![input_val]).map_err(|e| anyhow!("{e}"))?;
            let (_, out_slice) = outputs[0].try_extract_tensor::<f32>().map_err(|e| anyhow!("{e}"))?;

            // 3. Inverse STFT overlap-add
            chunk_l_out.fill(0.0);
            chunk_r_out.fill(0.0);
            norm_buf.fill(0.0);

            for t in 0..DIM_T {
                let pos = t * HOP_LENGTH;
                for k in 0..N_FFT {
                    norm_buf[pos + k] += win[k] * win[k];
                }
                for ch in 0..2 {
                    let c_re = ch * 2;
                    let c_im = ch * 2 + 1;
                    // Reconstruct Hermitian-symmetric full N_FFT spectrum
                    for f in 0..DIM_F {
                        let re = out_slice[c_re * stride_c + f * stride_f + t];
                        let im = out_slice[c_im * stride_c + f * stride_f + t];
                        fft_buf[f] = Complex::new(re, im);
                    }
                    fft_buf[DIM_F] = Complex::new(0.0, 0.0); // Nyquist = 0
                    for f in 1..DIM_F {
                        fft_buf[N_FFT - f] = fft_buf[f].conj();
                    }
                    fft_inv.process(&mut fft_buf);
                    let dst = if ch == 0 { &mut chunk_l_out } else { &mut chunk_r_out };
                    for k in 0..N_FFT {
                        dst[pos + k] += fft_buf[k].re * inv_scale * win[k];
                    }
                }
            }

            // Extract valid center [trim .. trim + gen_size] (offset by `half` from center=True)
            let copy_len = gen_size.min(n_samples - start);
            for i in 0..copy_len {
                let idx = half + trim + i;
                let denom = norm_buf[idx].max(1e-6);
                out_l[start + i] = (chunk_l_out[idx] / denom) * COMPENSATION;
                out_r[start + i] = (chunk_r_out[idx] / denom) * COMPENSATION;
            }

            on_progress(0.05 + 0.90 * ((ci + 1) as f32 / num_chunks as f32));
        }
        Ok(prov.to_string())
    })?;

    Ok((left, right, out_l, out_r, duration_s, provider))
}

/// Runs UVR MDX-Net separation on `input_path` and writes a clean 24-bit 44.1 kHz stereo
/// instrumental WAV to `output_wav_path`.
pub fn separate_to_wav<F>(
    dll_path: &Path,
    model_path: &Path,
    input_path: &Path,
    output_wav_path: &Path,
    mut on_progress: F,
) -> Result<SeparationReport>
where
    F: FnMut(f32),
{
    let t0 = Instant::now();
    let (_mix_l, _mix_r, out_l, out_r, duration_s, provider) =
        run_mdx_separation(dll_path, model_path, input_path, |p| on_progress(p))?;

    write_wav_24bit(output_wav_path, TARGET_SR as u32, &out_l, &out_r)?;
    on_progress(1.0);

    Ok(SeparationReport {
        provider,
        duration_s,
        elapsed_s: t0.elapsed().as_secs_f32(),
    })
}

/// Extracts the isolated mono 44.1 kHz lead vocal stem (`mix - instrumental`) in memory
/// using UVR MDX-Net on DirectML GPU (typically ~2–3 seconds per song).
pub fn extract_vocals_mono_44k(
    dll_path: &Path,
    model_path: &Path,
    input_path: &Path,
) -> Result<VocalStem> {
    let (mix_l, mix_r, inst_l, inst_r, duration_s, provider) =
        run_mdx_separation(dll_path, model_path, input_path, |_| {})?;
    let n = mix_l.len().min(inst_l.len());
    let mut mono = Vec::with_capacity(n);
    let mut mix_sq = 0.0f64;
    let mut voc_sq = 0.0f64;
    for i in 0..n {
        let m = 0.5 * (mix_l[i] + mix_r[i]);
        let v = 0.5 * ((mix_l[i] - inst_l[i]) + (mix_r[i] - inst_r[i]));
        mix_sq += (m as f64) * (m as f64);
        voc_sq += (v as f64) * (v as f64);
        mono.push(v);
    }
    let mix_rms = (mix_sq / n.max(1) as f64).sqrt();
    let voc_rms = (voc_sq / n.max(1) as f64).sqrt();
    let vocal_ratio = if mix_rms > 1e-6 { (voc_rms / mix_rms) as f32 } else { 0.0 };

    Ok(VocalStem {
        mono_44k: mono,
        duration_s,
        vocal_ratio,
        provider,
    })
}

#[inline]
fn reflect_index(idx: isize, len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let mut i = idx;
    let max = (len - 1) as isize;
    while i < 0 || i > max {
        if i < 0 {
            i = -i;
        }
        if i > max {
            i = 2 * max - i;
        }
    }
    i as usize
}

/// Writes a clean 24-bit PCM stereo WAV file atomically via a `.tmp` sibling.
fn write_wav_24bit(path: &Path, sample_rate: u32, left: &[f32], right: &[f32]) -> Result<()> {
    let n = left.len().min(right.len());
    let data_bytes = (n * 2 * 3) as u32;
    let tmp = path.with_extension("wav.tmp");
    let file = File::create(&tmp)?;
    let mut w = BufWriter::with_capacity(256 * 1024, file);

    w.write_all(b"RIFF")?;
    w.write_all(&(36 + data_bytes).to_le_bytes())?;
    w.write_all(b"WAVE")?;
    w.write_all(b"fmt ")?;
    w.write_all(&16u32.to_le_bytes())?;
    w.write_all(&1u16.to_le_bytes())?; // PCM
    w.write_all(&2u16.to_le_bytes())?; // Stereo
    w.write_all(&sample_rate.to_le_bytes())?;
    w.write_all(&(sample_rate * 6).to_le_bytes())?; // Byte rate
    w.write_all(&6u16.to_le_bytes())?; // Block align (2 ch * 3 bytes)
    w.write_all(&24u16.to_le_bytes())?; // 24-bit
    w.write_all(b"data")?;
    w.write_all(&data_bytes.to_le_bytes())?;

    for i in 0..n {
        for s in [left[i], right[i]] {
            let v = (s.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
            let b = v.to_le_bytes();
            w.write_all(&b[0..3])?;
        }
    }
    w.flush()?;
    drop(w);
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn verify_directml_session_and_chunk_speed() {
        let appdata = std::env::var("APPDATA").expect("APPDATA not set");
        let base = std::path::PathBuf::from(appdata).join("rooPlayer");
        let dll = base.join("runtime").join("onnxruntime.dll");
        let model = base.join("models").join("UVR-MDX-NET-Inst_HQ_3.onnx");
        assert!(dll.exists(), "missing {}", dll.display());
        assert!(model.exists(), "missing {}", model.display());

        let t_load = Instant::now();
        let (prov, ms_first, ms_second) = with_session(&dll, &model, |session, prov| {
            let load_ms = t_load.elapsed().as_millis();
            println!("[test] loaded session with provider={prov} in {load_ms}ms");
            let spec = vec![0.01f32; 4 * DIM_F * DIM_T];
            let t1 = Instant::now();
            let input_val = TensorRef::from_array_view(([1usize, 4, DIM_F, DIM_T], spec.as_slice()))
                .map_err(|e| anyhow!("{e}"))?;
            let _ = session.run(ort::inputs![input_val]).map_err(|e| anyhow!("{e}"))?;
            let ms1 = t1.elapsed().as_millis();

            let t2 = Instant::now();
            let input_val2 = TensorRef::from_array_view(([1usize, 4, DIM_F, DIM_T], spec.as_slice()))
                .map_err(|e| anyhow!("{e}"))?;
            let _ = session.run(ort::inputs![input_val2]).map_err(|e| anyhow!("{e}"))?;
            let ms2 = t2.elapsed().as_millis();
            Ok((prov.to_string(), ms1, ms2))
        })
        .expect("with_session failed");

        println!("[test] provider={prov}, chunk1={ms_first}ms, chunk2={ms_second}ms");
        assert_eq!(prov, "DirectML GPU", "expected DirectML GPU but got {prov}");
    }
}
