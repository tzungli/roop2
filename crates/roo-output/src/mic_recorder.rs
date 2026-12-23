//! Records a measurement microphone as it is: no enhancements, no gain control, no conversion where
//! Windows allows it, and lost samples are counted.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

/// Why a recording cannot start or go on. The window holds the wording for each code.
pub type MicError = &'static str;

#[derive(Debug, Clone, Default)]
pub struct MicRecording {
    pub rate: u32,
    pub channels: [Vec<f64>; 2],
    /// How often samples were lost
    pub gaps: u32,
    /// Windows may have changed the sound, because the device offers no direct access.
    pub processed: bool,
    pub error: Option<MicError>,
}

impl MicRecording {
    pub fn secs(&self) -> f64 {
        self.channels[0].len() as f64 / self.rate.max(1) as f64
    }

    /// Highest sample of the last `secs`
    pub fn peak(&self, secs: f64) -> f64 {
        let count = (secs * self.rate as f64) as usize;
        let last = |c: &Vec<f64>| c[c.len().saturating_sub(count)..].iter().fold(0.0f64, |m, v| m.max(v.abs()));
        self.channels.iter().map(last).fold(0.0, f64::max)
    }
}

pub struct MicRecorder {
    stop: Arc<AtomicBool>,
    recording: Arc<Mutex<MicRecording>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl MicRecorder {
    /// Returns once the microphone runs.
    pub fn start(device_id: &str) -> Result<Self, MicError> {
        let stop = Arc::new(AtomicBool::new(false));
        let recording = Arc::new(Mutex::new(MicRecording::default()));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (id, stop_flag, shared) = (device_id.to_string(), stop.clone(), recording.clone());
        let worker = thread::spawn(move || record(&id, &stop_flag, &shared, &ready_tx));
        let recorder = Self { stop, recording, worker: Some(worker) };
        // Dropping the recorder ends the worker.
        ready_rx.recv().unwrap_or(Err("micFailed"))?;
        Ok(recorder)
    }

    pub fn with<T>(&self, f: impl FnOnce(&MicRecording) -> T) -> T {
        f(&self.recording.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn snapshot(&self) -> MicRecording {
        self.with(MicRecording::clone)
    }
}

impl Drop for MicRecorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// How well a microphone suits a measurement, going by its name.
pub fn microphone_kind(name: &str) -> &'static str {
    let name = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
    if has(&["umik", "minidsp", "umm-6", "dayton", "omnimic", "imm-6", "emm-6", "xtz", "measurement", "量測"]) {
        "measurement"
    } else if has(&["virtual", "虛擬", "cable output", "voicemeeter", "steam streaming", "stereo mix", "立體聲混音"]) {
        // Sound of programs, not of the room
        "virtual"
    } else if has(&[
        "array", "陣列", "realtek", "webcam", "camera", "headset", "耳機", "hands-free", "bluetooth", "internal", "內建",
    ]) {
        "poor"
    } else {
        "unknown"
    }
}

#[cfg(not(target_os = "windows"))]
fn record(
    _device_id: &str,
    _stop: &AtomicBool,
    _shared: &Mutex<MicRecording>,
    ready: &std::sync::mpsc::Sender<Result<(), MicError>>,
) {
    let _ = ready.send(Err("unsupported"));
}

#[cfg(target_os = "windows")]
fn record(
    device_id: &str,
    stop: &AtomicBool,
    shared: &Mutex<MicRecording>,
    ready: &std::sync::mpsc::Sender<Result<(), MicError>>,
) {
    let _mmcss = crate::mmcss::MmcssGuard::enter_pro_audio();
    if let Err(e) = unsafe { windows_loop(device_id, stop, shared, ready) } {
        tracing::warn!("[microphone] {device_id}: {e}");
        let code = error_code(&e);
        shared.lock().unwrap_or_else(|e| e.into_inner()).error = Some(code);
        // Nobody listens any more when the recording had already started.
        let _ = ready.send(Err(code));
    }
}

#[cfg(target_os = "windows")]
fn error_code(e: &windows::core::Error) -> MicError {
    match e.code().0 as u32 {
        0x8007_0005 => "micDenied",
        0x8889_000A | 0x8889_0017 => "micBusy", // device in use, already opened exclusively
        0x8889_0004 | 0x8007_0490 | 0x8007_0002 => "micGone",
        _ => "micFailed",
    }
}

#[cfg(target_os = "windows")]
unsafe fn windows_loop(
    device_id: &str,
    stop: &AtomicBool,
    shared: &Mutex<MicRecording>,
    ready: &std::sync::mpsc::Sender<Result<(), MicError>>,
) -> windows::core::Result<()> {
    use crate::wasapi_capture::decode_wasapi_packet_to_stereo_f64;
    use windows::Win32::Media::Audio::{
        IAudioCaptureClient, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY,
        AUDCLNT_BUFFERFLAGS_SILENT,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    // Another microphone must not take the place of the chosen one.
    let device = enumerator.GetDevice(&windows::core::HSTRING::from(device_id))?;
    let input = open(&device)?;
    let capture: IAudioCaptureClient = input.client.GetService()?;
    {
        let mut r = shared.lock().unwrap_or_else(|e| e.into_inner());
        r.rate = input.rate;
        r.processed = input.processed;
    }
    input.client.Start()?;
    let _ = ready.send(Ok(()));

    let (mut left, mut right) = (Vec::new(), Vec::new());
    let result = loop {
        if stop.load(Ordering::Acquire) {
            break Ok(());
        }
        let mut gaps = 0;
        let read = loop {
            match capture.GetNextPacketSize() {
                Ok(0) => break Ok(()),
                Ok(_) => {}
                Err(e) => break Err(e),
            }
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
            if let Err(e) = capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None) {
                break Err(e);
            }
            let is = |flag: i32| flags & flag as u32 != 0;
            decode_wasapi_packet_to_stereo_f64(
                data,
                frames,
                input.channels,
                input.block_align,
                input.format,
                is(AUDCLNT_BUFFERFLAGS_SILENT.0),
                &mut left,
                &mut right,
            );
            gaps += is(AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0) as u32;
            if let Err(e) = capture.ReleaseBuffer(frames) {
                break Err(e);
            }
        };
        {
            let mut r = shared.lock().unwrap_or_else(|e| e.into_inner());
            // The first packets after the start always count as a gap.
            if r.secs() > 0.3 {
                r.gaps += gaps;
            }
            r.channels[0].append(&mut left);
            r.channels[1].append(&mut right);
        }
        if let Err(e) = read {
            break Err(e);
        }
        thread::sleep(std::time::Duration::from_millis(10));
    };
    let _ = input.client.Stop();
    result
}

#[cfg(target_os = "windows")]
struct Input {
    client: windows::Win32::Media::Audio::IAudioClient,
    rate: u32,
    channels: usize,
    block_align: usize,
    format: crate::wasapi_capture::WasapiSampleFormat,
    processed: bool,
}

/// Shared without effects, else exclusive, else the way every other program records.
#[cfg(target_os = "windows")]
unsafe fn open(device: &windows::Win32::Media::Audio::IMMDevice) -> windows::core::Result<Input> {
    use crate::wasapi_capture::{detect_wasapi_sample_format, WasapiSampleFormat};
    use windows::core::Interface;
    use windows::Win32::Foundation::BOOL;
    use windows::Win32::Media::Audio::{
        AudioCategory_Other, AudioClientProperties, IAudioClient, IAudioClient2, AUDCLNT_SHAREMODE_EXCLUSIVE,
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMOPTIONS_RAW, WAVEFORMATEXTENSIBLE,
    };
    use windows::Win32::System::Com::{CoTaskMemFree, CLSCTX_ALL};

    const BUFFER: i64 = 2_000_000; // 200 ms
    let share = |raw: bool| -> windows::core::Result<Input> {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        if raw {
            client.cast::<IAudioClient2>()?.SetClientProperties(&AudioClientProperties {
                cbSize: std::mem::size_of::<AudioClientProperties>() as u32,
                bIsOffload: BOOL(0),
                eCategory: AudioCategory_Other,
                Options: AUDCLNT_STREAMOPTIONS_RAW,
            })?;
        }
        let mix = client.GetMixFormat()?;
        let (rate, channels, block_align) =
            ((*mix).nSamplesPerSec, (*mix).nChannels as usize, (*mix).nBlockAlign as usize);
        let format = detect_wasapi_sample_format(mix);
        let opened = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, BUFFER, 0, mix, None);
        CoTaskMemFree(Some(mix as *const _));
        opened?;
        Ok(Input { client, rate, channels, block_align, format, processed: !raw })
    };
    let raw_error = match share(true) {
        Ok(input) => return Ok(input),
        Err(e) => e,
    };
    if error_code(&raw_error) != "micFailed" {
        return Err(raw_error);
    }
    tracing::info!("[microphone] no raw access: {raw_error}");

    for rate in [48_000u32, 44_100, 96_000] {
        for (bytes, bits, format) in [
            (3u16, 24u16, WasapiSampleFormat::Pcm24Packed),
            (4, 24, WasapiSampleFormat::Pcm24In32),
            (2, 16, WasapiSampleFormat::Pcm16),
        ] {
            for channels in [2u16, 1] {
                let mut wf = WAVEFORMATEXTENSIBLE::default();
                wf.Format.wFormatTag = 0xFFFE;
                wf.Format.nChannels = channels;
                wf.Format.nSamplesPerSec = rate;
                wf.Format.wBitsPerSample = 8 * bytes;
                wf.Format.nBlockAlign = channels * bytes;
                wf.Format.nAvgBytesPerSec = rate * (channels * bytes) as u32;
                wf.Format.cbSize = 22;
                wf.Samples.wValidBitsPerSample = bits;
                wf.dwChannelMask = if channels == 2 { 0x3 } else { 0x4 };
                wf.SubFormat = crate::probe::KSDATAFORMAT_SUBTYPE_PCM;
                let format_ptr = &wf as *const _ as *const _;
                let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                if client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, format_ptr, None).is_ok()
                    && client.Initialize(AUDCLNT_SHAREMODE_EXCLUSIVE, 0, BUFFER, 0, format_ptr, None).is_ok()
                {
                    let block_align = (channels * bytes) as usize;
                    return Ok(Input { client, rate, channels: channels as usize, block_align, format, processed: false });
                }
            }
        }
    }
    share(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microphones_by_name() {
        for (name, kind) in [
            ("麥克風 (Umik-1  Gain: 18dB  )", "measurement"),
            ("Microphone (UMM-6 Dayton Audio)", "measurement"),
            ("麥克風排列 (Realtek(R) Audio)", "poor"),
            ("Microphone Array (Intel Smart Sound)", "poor"),
            ("Line 1 (Virtual Audio Cable)", "virtual"),
            ("CABLE Output (VB-Audio Virtual Cable)", "virtual"),
            ("麥克風 (Steam Streaming Microphone)", "virtual"),
            ("Analogue 1 + 2 (Focusrite USB Audio)", "unknown"),
        ] {
            assert_eq!(microphone_kind(name), kind, "{name}");
        }
    }

    #[test]
    fn peak_looks_at_the_end_only() {
        let r = MicRecording { rate: 10, channels: [vec![0.9, 0.1, -0.2], vec![0.0; 3]], ..Default::default() };
        assert_eq!((r.peak(0.2), r.peak(9.0), r.secs()), (0.2, 0.9, 0.3));
    }

    #[test]
    fn a_missing_microphone_is_an_error() {
        assert!(MicRecorder::start("no such device").is_err());
    }
}
