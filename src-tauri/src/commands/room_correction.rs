use roo_dsp::room_correction::{
    analyze_room, parse_response_text, Measurement, MeasurementData, Problem, RoomAnalysis, RoomCorrection, Side,
    CORRECTION_RATE,
};
use roo_dsp::treble_eq::{suggest_treble_eq, TrebleEq};
use super::file_dialog::file_dialog;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tauri::AppHandle;

/// Roon takes the file that matches the music and converts only when there is none.
const ROON_RATES: [u32; 8] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000];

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

struct Loaded {
    measurements: Vec<Measurement>,
    /// Index of the file of each measurement
    file_of: Vec<usize>,
    cal: Vec<(f64, f64)>,
    problems: Vec<Problem>,
}

fn load(req: &RoomCorrectionRequest) -> Loaded {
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
    Loaded { measurements, file_of, cal, problems }
}

/// `index` of the returned problems counts files, not channels.
fn analyze(req: &RoomCorrectionRequest) -> RoomAnalysis {
    let Loaded { measurements, file_of, cal, mut problems } = load(req);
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

/// `None` when a file cannot be used or holds no treble.
fn treble(req: &RoomCorrectionRequest, slope: f64) -> Option<TrebleEq> {
    let loaded = load(req);
    if loaded.problems.iter().any(|p| p.fatal) {
        return None;
    }
    suggest_treble_eq(&loaded.measurements, &loaded.cal, slope.clamp(-2.0, 0.0))
}

pub(super) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn room_correction_pick_files(app: AppHandle) -> Result<Vec<PickedMeasurement>, String> {
    file_dialog(&app, |dialog| {
        let picked = dialog
            .set_title(crate::ui_language::pick("選擇 REW 量測檔 (WAV / TXT)", "Choose REW measurement files (WAV / TXT)"))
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
pub async fn room_correction_pick_cal(app: AppHandle) -> Result<Option<String>, String> {
    file_dialog(&app, |dialog| {
        dialog
            .set_title(crate::ui_language::pick("選擇麥克風校正檔 (TXT / CAL)", "Choose a microphone calibration file (TXT / CAL)"))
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

/// Bands for the equalizer above the range of the convolution. `slope` is in dB per octave.
#[tauri::command]
pub async fn room_correction_treble(req: RoomCorrectionRequest, slope: f64) -> Result<Option<TrebleEq>, String> {
    blocking(move || treble(&req, slope)).await
}

/// Writes the correction as a new file, so that other devices keep the one they use. `stamp` names it.
#[tauri::command]
pub async fn room_correction_save(req: RoomCorrectionRequest, stamp: String) -> Result<String, String> {
    let dir = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("rooPlayer").join("room-correction");
    blocking(move || save(&req, &stamp, &dir)).await?
}

/// Asks where to put a zip with the correction for Roon's convolution filter. `None` when cancelled.
#[tauri::command]
pub async fn room_correction_export_roon(
    app: AppHandle,
    req: RoomCorrectionRequest,
    stamp: String,
) -> Result<Option<String>, String> {
    check_stamp(&stamp)?;
    file_dialog(&app, move |dialog| {
        let correction = correct(&req)?;
        let Some(path) = dialog
            .set_title(crate::ui_language::pick("輸出成 Roon 校正檔", "Export the correction for Roon"))
            .set_file_name(format!("Roon-RoomCorrection-{stamp}.zip"))
            .add_filter("ZIP", &["zip"])
            .save_file()
        else {
            return Ok(None);
        };
        write_file(&path, &roon_zip(&correction))?;
        Ok(Some(path.to_string_lossy().to_string()))
    })
    .await?
}

pub(super) fn check_stamp(stamp: &str) -> Result<(), String> {
    let ok = !stamp.is_empty() && stamp.chars().all(|c| c.is_ascii_digit() || c == '-');
    ok.then_some(()).ok_or_else(|| "invalid stamp".to_string())
}

fn correct(req: &RoomCorrectionRequest) -> Result<RoomCorrection, String> {
    analyze(req).correction.ok_or_else(|| "無法使用這組量測檔".to_string())
}

pub(super) fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)
        .and_then(|_| std::fs::rename(&tmp, path))
        .map_err(|e| format!("無法儲存校正檔：{}", e))
}

fn save(req: &RoomCorrectionRequest, stamp: &str, dir: &Path) -> Result<String, String> {
    check_stamp(stamp)?;
    let correction = correct(req)?;
    std::fs::create_dir_all(dir).map_err(|e| format!("無法儲存校正檔：{}", e))?;
    let path = dir.join(format!("room-correction-{stamp}.wav"));
    write_file(&path, &correction.to_wav(CORRECTION_RATE))?;
    Ok(path.to_string_lossy().to_string())
}

fn roon_zip(correction: &RoomCorrection) -> Vec<u8> {
    let files: Vec<_> =
        ROON_RATES.iter().map(|rate| (format!("RoomCorrection_{rate}.wav"), correction.to_wav(*rate))).collect();
    zip(&files)
}

/// Zip archive without compression.
fn zip(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    const DATE: u16 = (1 << 5) | 1; // 1 January 1980, the zero of the format
    let mut out = Vec::new();
    let mut directory = Vec::new();
    for (name, data) in files {
        let offset = out.len() as u32;
        let mut common = Vec::new();
        for v in [20u16, 0, 0, 0, DATE] {
            common.extend(v.to_le_bytes());
        }
        for v in [crc32fast::hash(data), data.len() as u32, data.len() as u32] {
            common.extend(v.to_le_bytes());
        }
        common.extend((name.len() as u16).to_le_bytes());
        common.extend(0u16.to_le_bytes());

        out.extend(b"PK\x03\x04");
        out.extend(&common);
        out.extend(name.as_bytes());
        out.extend(data);

        directory.extend(b"PK\x01\x02\x14\0");
        directory.extend(&common);
        directory.extend([0; 10]); // comment, disk, attributes
        directory.extend(offset.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let start = out.len() as u32;
    let count = (files.len() as u16).to_le_bytes();
    out.extend(&directory);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(count);
    out.extend(count);
    out.extend((directory.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend([0; 2]);
    out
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
        let t = treble(&req, 0.0).unwrap();
        assert!(t.bands.is_empty() && t.positions == 1 && t.cautious, "{:?}", t.bands);

        assert!(save(&req, "../x", &dir).is_err());
        let saved = save(&req, "20261223-203000", &dir).unwrap();
        // The convolution stage reads it as a stereo file that never amplifies.
        let (fs, ir) = roo_decoder::read_wav_pcm_multichannel(&saved, 0.0, 30.0).unwrap();
        assert_eq!((fs, ir.len()), (192_000, 2));
        assert!(roo_dsp::ir_set_response_peak(&ir) < 1.0001);

        // Kept when asked for, so that other programs can check it
        let archive = roon_zip(&correct(&req).unwrap());
        assert_eq!(archive.windows(4).filter(|w| w == b"PK\x01\x02").count(), ROON_RATES.len());
        if let Ok(path) = std::env::var("ROO_TEST_ROON_ZIP") {
            std::fs::write(path, &archive).unwrap();
        }

        req.cal_path = Some(stereo.to_string_lossy().to_string());
        assert_eq!(analyze(&req).problems[0].code, "badCal");
        req.cal_path = None;
        req.files.push(MeasurementFile { path: dir.join("gone.wav").to_string_lossy().to_string(), side: FileSide::Left });
        let a = analyze(&req);
        assert!(treble(&req, 0.0).is_none());
        assert!(a.correction.is_none() && a.problems[0].code == "unreadable" && a.problems[0].index == Some(1));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
