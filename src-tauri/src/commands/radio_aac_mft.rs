//! Native Windows Media Foundation AAC / HE-AAC v1 (SBR) / HE-AAC v2 (PS) ADTS Decoder.
//!
//! Zero external binaries or DLLs: uses Windows' built-in `CLSID_CMSAACDecMFT` to decode
//! ADTS AAC / HE-AAC v1 (Spectral Band Replication) / HE-AAC v2 (Parametric Stereo)
//! directly to 32-bit float stereo PCM at full native 44.1 / 48 kHz.
//! On non-Windows platforms, exposes a no-op stub so callers fall back cleanly to Symphonia.

/// Parsed ADTS frame header fields.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AdtsHeader {
    pub profile_obj_type: u8, // 1=Main, 2=LC, 3=SSR, 4=LTP
    pub sample_rate_idx: u8,
    pub sample_rate: u32,
    pub channels: u32,
    pub frame_len: usize,
}

const ADTS_SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

/// Parse a 7-byte ADTS header starting at `hdr[0..7]`.
pub(crate) fn parse_adts_header(hdr: &[u8]) -> Option<AdtsHeader> {
    if hdr.len() < 7 {
        return None;
    }
    if hdr[0] != 0xFF || (hdr[1] & 0xF6) != 0xF0 {
        return None;
    }
    let profile_obj_type = ((hdr[2] >> 6) & 0x03) + 1;
    let sr_idx = (hdr[2] >> 2) & 0x0F;
    let sample_rate = *ADTS_SAMPLE_RATES.get(sr_idx as usize)?;
    let ch_cfg = ((hdr[2] & 0x01) << 2) | ((hdr[3] >> 6) & 0x03);
    let channels = match ch_cfg {
        1..=6 => ch_cfg as u32,
        7 => 8,
        _ => 2,
    };
    let frame_len = (((hdr[3] & 0x03) as usize) << 11)
        | ((hdr[4] as usize) << 3)
        | (((hdr[5] >> 5) & 0x07) as usize);
    if !(7..=16_384).contains(&frame_len) {
        return None;
    }
    Some(AdtsHeader {
        profile_obj_type,
        sample_rate_idx: sr_idx,
        sample_rate,
        channels,
        frame_len,
    })
}

#[cfg(target_os = "windows")]
mod imp {
    use super::*;
    use std::io::Read;
    use windows::core::GUID;
    use windows::Win32::Media::MediaFoundation::{
        IMFMediaType, IMFTransform, MFAudioFormat_AAC, MFAudioFormat_Float, MFCreateMediaType,
        MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Audio, MFShutdown, MFStartup,
        MFSTARTUP_LITE, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
        MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
        MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
        MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_USER_DATA, MF_VERSION,
        MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
        MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };

    // Microsoft AAC Audio Decoder MFT (`CLSID_CMSAACDecMFT`)
    const CLSID_CMS_AAC_DEC_MFT: GUID = GUID::from_u128(0x32d186a7_218f_4c75_8876_dd77273a8999);

    pub(crate) struct AacMftDecoder {
        mft: IMFTransform,
        mf_started: bool,
        pub sample_rate: u32,
        pub channels: u32,
        out_buf_size: u32,
        mft_provides_samples: bool,
        buf: Vec<u8>,
        frame_scratch: Vec<u8>,
    }

    impl AacMftDecoder {
        /// Create and configure the Windows Media Foundation HE-AAC v1/v2 ADTS decoder.
        pub(crate) fn new(first_hdr: AdtsHeader) -> Result<Self, String> {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                MFStartup(MF_VERSION, MFSTARTUP_LITE)
                    .map_err(|e| format!("MFStartup failed: {}", e))?;

                let mft: IMFTransform =
                    match CoCreateInstance(&CLSID_CMS_AAC_DEC_MFT, None, CLSCTX_INPROC_SERVER) {
                        Ok(m) => m,
                        Err(e) => {
                            let _ = MFShutdown();
                            return Err(format!("CoCreateInstance(CMSAACDecMFT) failed: {}", e));
                        }
                    };

                // Configure ADTS AAC input media type
                let in_type: IMFMediaType = MFCreateMediaType()
                    .map_err(|e| {
                        let _ = MFShutdown();
                        format!("MFCreateMediaType failed: {}", e)
                    })?;
                let _ = in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio);
                let _ = in_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC);
                let _ = in_type.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 1); // 1 = ADTS
                let _ = in_type.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29);
                let _ = in_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, first_hdr.sample_rate);
                let _ = in_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, first_hdr.channels);
                let _ = in_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16);

                // 12-byte HEAACWAVEINFO prefix + 2-byte AudioSpecificConfig
                let asc0 = (first_hdr.profile_obj_type << 3) | (first_hdr.sample_rate_idx >> 1);
                let asc1 = ((first_hdr.sample_rate_idx & 0x01) << 7)
                    | (((first_hdr.channels as u8) & 0x0F) << 3);
                let user_data: [u8; 14] = [
                    1, 0, // wPayloadType = 1 (ADTS)
                    0x29, 0, // wAudioProfileLevelIndication
                    0, 0, // wStructType = 0
                    0, 0, 0, 0, 0, 0, // reserved
                    asc0, asc1,
                ];
                let _ = in_type.SetBlob(&MF_MT_USER_DATA, &user_data);

                if let Err(e) = mft.SetInputType(0, &in_type, 0) {
                    let _ = MFShutdown();
                    return Err(format!("MFT SetInputType failed: {}", e));
                }

                let mut dec = Self {
                    mft,
                    mf_started: true,
                    sample_rate: first_hdr.sample_rate,
                    channels: first_hdr.channels,
                    out_buf_size: 65_536,
                    mft_provides_samples: false,
                    buf: Vec::with_capacity(32_768),
                    frame_scratch: Vec::with_capacity(4096),
                };

                dec.select_float_output_type()?;
                let _ = dec.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
                let _ = dec.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
                Ok(dec)
            }
        }

        unsafe fn select_float_output_type(&mut self) -> Result<(), String> {
            let mut chosen: Option<IMFMediaType> = None;
            for idx in 0..32u32 {
                match self.mft.GetOutputAvailableType(0, idx) {
                    Ok(mt) => {
                        if let Ok(sub) = mt.GetGUID(&MF_MT_SUBTYPE) {
                            if sub == MFAudioFormat_Float {
                                chosen = Some(mt);
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            let out_mt = chosen.ok_or_else(|| "AAC MFT has no IEEE float output type".to_string())?;
            self.mft
                .SetOutputType(0, &out_mt, 0)
                .map_err(|e| format!("MFT SetOutputType failed: {}", e))?;

            if let Ok(sr) = out_mt.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) {
                if sr >= 8_000 {
                    self.sample_rate = sr;
                }
            }
            if let Ok(ch) = out_mt.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) {
                if ch >= 1 {
                    self.channels = ch;
                }
            }
            if let Ok(info) = self.mft.GetOutputStreamInfo(0) {
                self.mft_provides_samples =
                    (info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
                self.out_buf_size = info.cbSize.max(65_536);
            }
            Ok(())
        }

        /// Feed raw bytes from `reader`, extract complete ADTS frames, and decode into `out_f32`.
        /// Returns `Ok(true)` if stream continues, `Ok(false)` on clean EOF.
        pub(crate) fn decode_next_chunk<R: Read>(
            &mut self,
            reader: &mut R,
            out_f32: &mut Vec<f32>,
        ) -> Result<bool, String> {
            out_f32.clear();
            let mut tmp = [0u8; 4096];
            while self.buf.len() < 4096 {
                match reader.read(&mut tmp) {
                    Ok(0) => {
                        if self.buf.len() < 7 {
                            return Ok(false);
                        }
                        break;
                    }
                    Ok(n) => self.buf.extend_from_slice(&tmp[..n]),
                    Err(e) => return Err(format!("ADTS read error: {}", e)),
                }
            }

            // Locate ADTS syncword and extract complete frames
            let mut consumed = 0usize;
            let mut fed_any = false;
            while consumed + 7 <= self.buf.len() {
                if let Some(hdr) = parse_adts_header(&self.buf[consumed..]) {
                    if consumed + hdr.frame_len > self.buf.len() {
                        break;
                    }
                    let mut frame = std::mem::take(&mut self.frame_scratch);
                    frame.clear();
                    frame.extend_from_slice(&self.buf[consumed..consumed + hdr.frame_len]);
                    let res = self.feed_and_drain(&frame, out_f32);
                    self.frame_scratch = frame;
                    res?;
                    consumed += hdr.frame_len;
                    fed_any = true;
                    if !out_f32.is_empty() {
                        break;
                    }
                } else {
                    consumed += 1;
                }
            }
            if consumed > 0 {
                self.buf.drain(..consumed);
            }
            if !fed_any && self.buf.len() > 16_384 {
                self.buf.clear();
            }
            Ok(true)
        }

        fn feed_and_drain(&mut self, frame: &[u8], out_f32: &mut Vec<f32>) -> Result<(), String> {
            unsafe {
                let sample = MFCreateSample().map_err(|e| e.to_string())?;
                let mem_buf = MFCreateMemoryBuffer(frame.len() as u32).map_err(|e| e.to_string())?;
                let mut ptr: *mut u8 = std::ptr::null_mut();
                mem_buf
                    .Lock(&mut ptr, None, None)
                    .map_err(|e| e.to_string())?;
                std::ptr::copy_nonoverlapping(frame.as_ptr(), ptr, frame.len());
                mem_buf.Unlock().map_err(|e| e.to_string())?;
                mem_buf
                    .SetCurrentLength(frame.len() as u32)
                    .map_err(|e| e.to_string())?;
                sample.AddBuffer(&mem_buf).map_err(|e| e.to_string())?;

                // ProcessInput (if MFT refuses because output is full, drain first then retry)
                if self.mft.ProcessInput(0, &sample, 0).is_err() {
                    self.drain_output(out_f32)?;
                    let _ = self.mft.ProcessInput(0, &sample, 0);
                }
                self.drain_output(out_f32)?;
            }
            Ok(())
        }

        unsafe fn drain_output(&mut self, out_f32: &mut Vec<f32>) -> Result<(), String> {
            loop {
                let mut out_sample_holder = if self.mft_provides_samples {
                    None
                } else {
                    let s = MFCreateSample().map_err(|e| e.to_string())?;
                    let b = MFCreateMemoryBuffer(self.out_buf_size).map_err(|e| e.to_string())?;
                    s.AddBuffer(&b).map_err(|e| e.to_string())?;
                    Some(s)
                };

                let mut out_desc = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(out_sample_holder.clone()),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let res = self.mft.ProcessOutput(0, &mut out_desc, &mut status);

                // Take ownership back from ManuallyDrop so COM refs are released cleanly
                let produced_sample = std::mem::ManuallyDrop::into_inner(
                    std::ptr::read(&out_desc[0].pSample),
                );
                let _events = std::mem::ManuallyDrop::into_inner(
                    std::ptr::read(&out_desc[0].pEvents),
                );
                let _ = out_sample_holder.take();

                match res {
                    Ok(()) => {
                        if let Some(sample) = produced_sample {
                            if let Ok(contig) = sample.ConvertToContiguousBuffer() {
                                let mut ptr: *mut u8 = std::ptr::null_mut();
                                let mut cur_len: u32 = 0;
                                if contig.Lock(&mut ptr, None, Some(&mut cur_len)).is_ok() {
                                    let n_floats = (cur_len as usize) / 4;
                                    if n_floats > 0 && !ptr.is_null() {
                                        let slice = std::slice::from_raw_parts(
                                            ptr as *const f32,
                                            n_floats,
                                        );
                                        out_f32.extend_from_slice(slice);
                                    }
                                    let _ = contig.Unlock();
                                }
                            }
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                        break;
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        // Crucial for HE-AAC v1/v2: MFT detected SBR/PS and upgraded
                        // sample rate (e.g. 22050 -> 44100, 24000 -> 48000) & stereo!
                        self.select_float_output_type()?;
                        continue;
                    }
                    Err(_) => {
                        break;
                    }
                }
            }
            Ok(())
        }

        pub(crate) fn seed_bytes(&mut self, initial: &[u8]) {
            self.buf.extend_from_slice(initial);
        }
    }

    impl Drop for AacMftDecoder {
        fn drop(&mut self) {
            if self.mf_started {
                unsafe {
                    let _ = MFShutdown();
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) use imp::AacMftDecoder;
