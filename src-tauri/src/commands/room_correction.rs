use roo_dsp::room_correction::{
    analyze_room, parse_response_text, Measurement, MeasurementData, Problem, RoomAnalysis, Side,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const MAX_TEXT_BYTES: u64 = 20 * 1024 * 1024;
/// Longer files are no impulse responses, reading more would not change that.
const MAX_WAV_SECS: f64 = 30.0;

#[derive(Debug, Serialize)]
pub struct PickedMeasurement {
    pub path: String,
    /// 0 for text files
    pub channels: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileSide {
    Left,
    Right,
    /// Stereo file with one side on each channel
    Both,
}

#[derive(Debug, Deserialize)]
pub struct MeasurementFile {
    pub path: String,
    pub side: FileSide,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomCorrectionRequest {
    pub files: Vec<MeasurementFile>,
    pub cal_path: Option<String>,
    /// 0 = flattest response, 1 = fastest decay
    pub decay: f64,
}

fn is_wav(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("wav"))
}

fn read_text(path: &str) -> Option<Vec<(f64, f64)>> {
    if std::fs::metadata(path).ok()?.len() > MAX_TEXT_BYTES {
        return None;
    }
    Some(parse_response_text(&String::from_utf8_lossy(&std::fs::read(path).ok()?)))
}

fn read_file(file: &MeasurementFile) -> Option<Vec<Measurement>> {
    let side = if file.side == FileSide::Right { Side::Right } else { Side::Left };
    if !is_wav(&file.path) {
        return Some(vec![Measurement { side, data: MeasurementData::Response(read_text(&file.path)?) }]);
    }
    let (fs, channels) = roo_decoder::read_wav_pcm_multichannel(&file.path, 0.0, MAX_WAV_SECS).ok()?;
    let mut channels = channels.into_iter();
    let mut out = vec![Measurement { side, data: MeasurementData::Impulse { fs, samples: channels.next()? } }];
    if file.side == FileSide::Both {
        out.push(Measurement { side: Side::Right, data: MeasurementData::Impulse { fs, samples: channels.next()? } });
    }
    Some(out)
}

/// `index` of the returned problems counts files, not channels.
fn analyze(req: &RoomCorrectionRequest) -> RoomAnalysis {
    let mut problems = Vec::new();
    let mut measurements = Vec::new();
    let mut file_of = Vec::new();
    for (i, file) in req.files.iter().enumerate() {
        match read_file(file) {
            Some(m) => {
                file_of.extend(std::iter::repeat_n(i, m.len()));
                measurements.extend(m);
            }
            None => problems.push(Problem { code: "unreadable", fatal: true, index: Some(i), value: None }),
        }
    }
    let mut cal = Vec::new();
    if let Some(path) = req.cal_path.as_deref() {
        cal = read_text(path).unwrap_or_default();
        let note = |code| Problem { code, fatal: false, index: None, value: None };
        if cal.len() < 5 || cal.iter().any(|(_, db)| db.abs() > 60.0) {
            cal.clear();
            problems.push(note("badCal"));
        } else if measurements.iter().any(|m| matches!(m.data, MeasurementData::Response(_))) {
            problems.push(note("calText"));
        }
    }
    let mut analysis = analyze_room(&measurements, &cal, req.decay);
    for p in &mut analysis.problems {
        p.index = p.index.map(|i| file_of[i]);
    }
    if problems.iter().any(|p| p.fatal) {
        analysis.correction = None;
    }
    problems.append(&mut analysis.problems);
    // Both channels of one file can have the same problem
    problems.dedup_by(|a, b| a.index.is_some() && a.index == b.index && a.code == b.code);
    RoomAnalysis { problems, ..analysis }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn room_correction_pick_files() -> Result<Vec<PickedMeasurement>, String> {
    blocking(|| {
        let picked = rfd::FileDialog::new()
            .set_title("選擇 REW 量測檔 (WAV / TXT)")
            .add_filter("REW", &["wav", "txt", "frd", "csv"])
            .pick_files()
            .unwrap_or_default();
        picked
            .iter()
            .map(|p| {
                let path = p.to_string_lossy().to_string();
                let channels = match is_wav(&path) {
                    true => roo_decoder::read_wav_pcm_multichannel(&path, 0.0, 0.01).map_or(1, |(_, c)| c.len()),
                    false => 0,
                };
                PickedMeasurement { path, channels }
            })
            .collect()
    })
    .await
}

#[tauri::command]
pub async fn room_correction_pick_cal() -> Result<Option<String>, String> {
    blocking(|| {
        rfd::FileDialog::new()
            .set_title("選擇麥克風校正檔 (TXT / CAL)")
            .add_filter("Calibration", &["txt", "cal", "frd", "csv"])
            .pick_file()
            .map(|p| p.to_string_lossy().to_string())
    })
    .await
}

#[tauri::command]
pub async fn room_correction_analyze(req: RoomCorrectionRequest) -> Result<RoomAnalysis, String> {
    blocking(move || analyze(&req)).await
}

/// Writes the correction as a new file, so that other devices keep the one they use. `stamp` names it.
#[tauri::command]
pub async fn room_correction_save(req: RoomCorrectionRequest, stamp: String) -> Result<String, String> {
    let dir = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("rooPlayer").join("room-correction");
    blocking(move || save(&req, &stamp, &dir)).await?
}

fn save(req: &RoomCorrectionRequest, stamp: &str, dir: &Path) -> Result<String, String> {
    if stamp.is_empty() || !stamp.chars().all(|c| c.is_ascii_digit() || c == '-') {
        return Err("invalid stamp".to_string());
    }
    let correction = analyze(req).correction.ok_or("無法使用這組量測檔")?;
    let path = dir.join(format!("room-correction-{stamp}.wav"));
    let tmp = path.with_extension("tmp");
    std::fs::create_dir_all(dir)
        .and_then(|_| std::fs::write(&tmp, correction.to_wav()))
        .and_then(|_| std::fs::rename(&tmp, &path))
        .map_err(|e| format!("無法儲存校正檔：{}", e))?;
    Ok(path.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(channels: &[Vec<f32>]) -> Vec<u8> {
        let data = channels.len() * channels[0].len() * 4;
        let mut out = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x03\0".to_vec();
        out.extend((channels.len() as u16).to_le_bytes());
        out.extend(48_000u32.to_le_bytes());
        out.extend((48_000 * 4 * channels.len() as u32).to_le_bytes());
        out.extend((4 * channels.len() as u16).to_le_bytes());
        out.extend(32u16.to_le_bytes());
        out.extend(b"data");
        out.extend((data as u32).to_le_bytes());
        for i in 0..channels[0].len() {
            channels.iter().for_each(|c| out.extend(c[i].to_le_bytes()));
        }
        out
    }

    #[test]
    fn stereo_file_to_correction_file() {
        let dir = std::env::temp_dir().join(format!("roo_room_correction_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mode = |level: f64| -> Vec<f32> {
            (0..96_000)
                .map(|i| {
                    let t = i as f64 / 48_000.0;
                    let ring = level * (-t * 11.5).exp() * (2.0 * std::f64::consts::PI * 60.0 * t).sin();
                    (ring + if i == 0 { 0.5 } else { 0.0 }) as f32
                })
                .collect()
        };
        let stereo = dir.join("both.wav");
        std::fs::write(&stereo, wav(&[mode(6e-4), mode(0.0)])).unwrap();
        let mut req = RoomCorrectionRequest {
            files: vec![MeasurementFile { path: stereo.to_string_lossy().to_string(), side: FileSide::Both }],
            cal_path: None,
            decay: 0.0,
        };
        let a = analyze(&req);
        assert!(a.problems.is_empty(), "{:?}", a.problems);
        let c = a.correction.unwrap();
        assert!(!c.left.bands.is_empty() && c.right.bands.is_empty());

        assert!(save(&req, "../x", &dir).is_err());
        let saved = save(&req, "20261223-203000", &dir).unwrap();
        // The convolution stage reads it as a stereo file that never amplifies.
        let (fs, ir) = roo_decoder::read_wav_pcm_multichannel(&saved, 0.0, 30.0).unwrap();
        assert_eq!((fs, ir.len()), (192_000, 2));
        assert!(roo_dsp::ir_set_response_peak(&ir) < 1.0001);

        req.cal_path = Some(stereo.to_string_lossy().to_string());
        assert_eq!(analyze(&req).problems[0].code, "badCal");
        req.cal_path = None;
        req.files.push(MeasurementFile { path: dir.join("gone.wav").to_string_lossy().to_string(), side: FileSide::Left });
        let a = analyze(&req);
        assert!(a.correction.is_none() && a.problems[0].code == "unreadable" && a.problems[0].index == Some(1));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
