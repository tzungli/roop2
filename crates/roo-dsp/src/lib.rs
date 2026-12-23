pub mod fir;
pub mod phase;
pub mod dsd;
pub mod dither;
pub mod peq;
pub mod convolution;
pub mod sinc_m;
pub mod registry;
pub mod replaygain;
pub mod room_correction;
pub mod room_measure;
pub mod realtime;
pub mod live_bridge;
pub mod acoustics;
pub mod radio_enhancer;
pub mod analog_character;
pub mod vu_meter;
pub mod speech;

pub use fir::*;
pub use phase::*;
pub use dsd::*;
pub use dither::*;
pub use peq::*;
pub use convolution::*;
pub use sinc_m::*;
pub use registry::*;
pub use replaygain::*;
pub use realtime::*;
pub use live_bridge::*;
pub use acoustics::*;
pub use radio_enhancer::*;
pub use analog_character::*;
pub use speech::*;

/// On macOS Apple Silicon, promotes the calling real-time DSP worker thread to
/// `QOS_CLASS_USER_INITIATED` so the OS scheduler places it on Performance cores (P-cores)
/// instead of Efficiency cores (E-cores). No-op on Windows and Linux.
#[cfg(target_os = "macos")]
#[inline]
pub fn set_macos_dsp_thread_qos() {
    const QOS_CLASS_USER_INITIATED: u32 = 0x19;
    extern "C" {
        fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
    }
    unsafe {
        let _ = pthread_set_qos_class_self_np(QOS_CLASS_USER_INITIATED, 0);
    }
}

#[cfg(not(target_os = "macos"))]
#[inline]
pub fn set_macos_dsp_thread_qos() {}

#[cfg(target_os = "windows")]
mod win_priority {
    extern "system" {
        pub fn GetCurrentThread() -> isize;
        pub fn GetThreadPriority(thread: isize) -> i32;
        pub fn SetThreadPriority(thread: isize, priority: i32) -> i32;
    }
}

/// Priority to hand to a helper thread, so that live audio never waits for a lower-priority thread.
/// Always 0 (normal) outside Windows.
pub(crate) fn helper_thread_priority() -> i32 {
    #[cfg(target_os = "windows")]
    {
        // Safety: the pseudo handle of the calling thread is always valid
        let p = unsafe { win_priority::GetThreadPriority(win_priority::GetCurrentThread()) };
        if p == i32::MAX { 0 } else { p.clamp(0, 2) }
    }
    #[cfg(not(target_os = "windows"))]
    0
}

pub(crate) fn set_helper_thread_priority(priority: i32) {
    #[cfg(target_os = "windows")]
    if priority != 0 {
        // Safety: as above
        unsafe { win_priority::SetThreadPriority(win_priority::GetCurrentThread(), priority) };
    }
    #[cfg(not(target_os = "windows"))]
    let _ = priority;
}

/// Lightweight persistent 1-thread companion worker for stereo L/R parallel DSP blocks
/// (DSD modulation, partitioned convolution), eliminating per-block OS thread spawn/join overhead.
pub(crate) struct CompanionWorker {
    state: std::sync::Arc<(std::sync::Mutex<CompanionWorkerState>, std::sync::Condvar)>,
    handle: Option<std::thread::JoinHandle<()>>,
}

struct CompanionWorkerState {
    job: Option<(unsafe fn(*mut ()), usize)>,
    done: bool,
    panic_payload: Option<Box<dyn std::any::Any + Send>>,
    shutdown: bool,
}

impl CompanionWorker {
    pub(crate) fn new(name: &str) -> Self {
        let state = std::sync::Arc::new((
            std::sync::Mutex::new(CompanionWorkerState {
                job: None,
                done: false,
                panic_payload: None,
                shutdown: false,
            }),
            std::sync::Condvar::new(),
        ));
        let st = std::sync::Arc::clone(&state);
        let priority = helper_thread_priority();
        let handle = std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                set_macos_dsp_thread_qos();
                set_helper_thread_priority(priority);
                let (lock, cvar) = &*st;
                loop {
                    let job = {
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if guard.shutdown {
                                return;
                            }
                            if let Some(j) = guard.job.take() {
                                break j;
                            }
                            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                        (job.0)(job.1 as *mut ());
                    }));
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if let Err(payload) = res {
                        guard.panic_payload = Some(payload);
                    }
                    guard.done = true;
                    cvar.notify_all();
                }
            })
            .ok();
        Self { state, handle }
    }

    /// Run `f_worker` on the persistent companion thread in parallel with `f_main` on the
    /// calling thread, blocking until both complete before returning.
    pub(crate) fn join<F1, F2>(&self, f_worker: F1, f_main: F2)
    where
        F1: FnOnce() + Send,
        F2: FnOnce(),
    {
        if self.handle.is_none() {
            f_worker();
            f_main();
            return;
        }
        unsafe fn trampoline<F: FnOnce()>(ptr: *mut ()) {
            let opt = &mut *(ptr as *mut Option<F>);
            if let Some(f) = opt.take() {
                f();
            }
        }
        let mut slot = Some(f_worker);
        let raw_ptr = (&mut slot as *mut Option<F1>) as *mut () as usize;
        let (lock, cvar) = &*self.state;
        {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.done = false;
            guard.panic_payload = None;
            guard.job = Some((trampoline::<F1>, raw_ptr));
            cvar.notify_one();
        }
        let main_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f_main));
        let worker_panic = {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !guard.done {
                guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            guard.panic_payload.take()
        };
        if let Err(p) = main_res {
            std::panic::resume_unwind(p);
        }
        if let Some(p) = worker_panic {
            std::panic::resume_unwind(p);
        }
    }
}

impl Drop for CompanionWorker {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        {
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
            cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bessel_i0() {
        assert!((bessel_i0(0.0) - 1.0).abs() < 1e-6);
        assert!((bessel_i0(1.0) - 1.2660658).abs() < 1e-4);
    }

    #[test]
    fn test_hermite_interpolation() {
        let p0 = 0.0;
        let p1 = 0.2;
        let p2 = 0.4;
        let p3 = 0.6;
        let y = interpolate_linear(p0, p1, p2, p3, 0.5);
        assert!((y - 0.3).abs() < 1e-5);
    }

    #[test]
    fn test_poly_sinc_gauss_long() {
        let f = build_hq_poly_sinc_gauss_long_filter(192000.0, 44100.0);
        assert!(f.taps > 500);
        assert!(f.h.len() > 0);
    }

    #[test]
    fn test_fir_upsample_stereo_parity_and_speed() {
        use std::f64::consts::PI;
        for &(fs_out, src_rate) in &[(176400.0, 44100.0), (192000.0, 44100.0)] {
            let ratio = fs_out / src_rate;
            let gf = REGISTRY.build_filter(fs_out, src_rate, "precise-linear").expect("precise-linear");
            let n_in = 8192usize;
            let left: Vec<f64> = (0..n_in)
                .map(|i| 0.6 * (2.0 * PI * 997.0 * i as f64 / src_rate).sin())
                .collect();
            let right: Vec<f64> = (0..n_in)
                .map(|i| 0.4 * (2.0 * PI * 3100.0 * i as f64 / src_rate).cos())
                .collect();

            let start_idx = 0usize;
            let end_idx = (n_in as f64 * ratio).floor() as usize;
            let t0 = std::time::Instant::now();
            let (out_l, out_r) = fir_upsample_range_stereo(&left, &right, &gf, ratio, start_idx, end_idx);
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            println!(
                "fir_upsample_range_stereo {}->{} ({} out samples): {:.2} ms",
                src_rate, fs_out, end_idx - start_idx, elapsed_ms
            );

            assert_eq!(out_l.len(), end_idx - start_idx);
            assert_eq!(out_r.len(), end_idx - start_idx);

            let mut max_err = 0.0f64;
            for out_idx in (start_idx..end_idx).step_by(7) {
                let ref_l = fir_sample(&left, n_in, out_idx, ratio, &gf);
                let ref_r = fir_sample(&right, n_in, out_idx, ratio, &gf);
                max_err = max_err
                    .max((out_l[out_idx - start_idx] - ref_l).abs())
                    .max((out_r[out_idx - start_idx] - ref_r).abs());
            }
            assert!(
                max_err < 1e-13,
                "fused stereo FIR mismatch for {}->{}: {}",
                src_rate,
                fs_out,
                max_err
            );
        }
    }

    #[test]
    fn test_peq() {
        let chain = PeqChain::new(
            44100.0,
            0.0,
            &[PeqBand {
                filter_type: BiquadType::Peaking,
                f0: 1000.0,
                gain_db: 3.0,
                q: 1.0,
            }],
        );
        let in_l = vec![1.0; 100];
        let in_r = vec![1.0; 100];
        let mut out_l = vec![0.0; 100];
        let mut out_r = vec![0.0; 100];
        chain.apply_arrays(&in_l, &in_r, &mut out_l, &mut out_r);
        assert!(out_l[50] != 0.0);

        // Verify band-outer SIMD apply_in_place & apply_arrays match sample-by-sample process_pair
        let multi = PeqChain::new(
            96000.0,
            -3.5,
            &[
                PeqBand { filter_type: BiquadType::Lowshelf, f0: 90.0, gain_db: 2.5, q: 0.707 },
                PeqBand { filter_type: BiquadType::Peaking, f0: 1200.0, gain_db: -4.0, q: 1.8 },
                PeqBand { filter_type: BiquadType::Notch, f0: 6000.0, gain_db: 0.0, q: 3.0 },
                PeqBand { filter_type: BiquadType::Highshelf, f0: 10000.0, gain_db: 1.5, q: 0.707 },
                PeqBand { filter_type: BiquadType::Lowpass, f0: 24000.0, gain_db: 0.0, q: 0.707 },
            ],
        );
        let n = 4096usize;
        let src_l: Vec<f64> = (0..n).map(|i| 0.5 * (i as f64 * 0.037).sin()).collect();
        let src_r: Vec<f64> = (0..n).map(|i| 0.5 * (i as f64 * 0.071).cos()).collect();
        let mut st = multi.create_state();
        let mut ref_l = vec![0.0; n];
        let mut ref_r = vec![0.0; n];
        for i in 0..n {
            let (ol, or) = multi.process_pair(&mut st, src_l[i], src_r[i]);
            ref_l[i] = ol;
            ref_r[i] = or;
        }
        let mut arr_l = vec![0.0; n];
        let mut arr_r = vec![0.0; n];
        multi.apply_arrays(&src_l, &src_r, &mut arr_l, &mut arr_r);
        let mut inp_l = src_l.clone();
        let mut inp_r = src_r.clone();
        multi.apply_in_place(&mut inp_l, &mut inp_r);

        let mut max_err = 0.0f64;
        for i in 0..n {
            max_err = max_err
                .max((arr_l[i] - ref_l[i]).abs())
                .max((arr_r[i] - ref_r[i]).abs())
                .max((inp_l[i] - ref_l[i]).abs())
                .max((inp_r[i] - ref_r[i]).abs());
        }
        assert!(max_err < 1e-12, "PEQ SIMD/DF2T parity mismatch: {}", max_err);
    }

    #[test]
    fn test_dsd_modulator() {
        let mut mod5 = DsdModulator::new(5, "linear", DitherType::None, None);
        let in_l = vec![0.5; 1024];
        let in_r = vec![-0.5; 1024];
        let mut out = vec![0u8; DSD_BLOCK_SIZE * 2]; // 1 block
        let inv_ratio = 1.0 / 64.0;
        mod5.run_blocks(&in_l, &in_r, 1024, 0, 1, inv_ratio, &mut out);
        assert!(out.iter().any(|&b| b != 0));
    }

    #[test]
    fn test_user_filter_spec_serde_compatibility() {
        let js_json = r#"{
            "id": "uf-1",
            "name": "暖聲自訂濾波",
            "sound": "高頻柔順",
            "window": "blackmanHarris",
            "phase": "minimum",
            "cutoffRel": 1.13,
            "taps": 96,
            "asDb": 100,
            "sigmaRel": 0.3
        }"#;

        let spec: UserFilterSpec = serde_json::from_str(js_json).expect("deserialize JS spec");
        assert_eq!(spec.id, "uf-1");
        assert_eq!(spec.name, "暖聲自訂濾波");
        assert_eq!(spec.cutoff_rel, 1.13);
        assert_eq!(spec.taps, 96);
        assert!(spec.is_minimum_phase());

        let res = REGISTRY.preview_filter(&spec, 44100.0, 176400.0).expect("preview filter");
        assert_eq!(res.xs.len(), 512);
        assert_eq!(res.ys_db.len(), 512);
        assert!(res.fc_hz > 0.0);

        let res_json = serde_json::to_string(&res).expect("serialize preview result");
        assert!(res_json.contains("\"ysDb\":") || res_json.contains("\"ys_db\":"));
        assert!(res_json.contains("\"srcNyq\":") || res_json.contains("\"src_nyq\":"));
        assert!(res_json.contains("\"fcHz\":") || res_json.contains("\"fc_hz\":"));
    }

    #[test]
    fn test_user_filter_windows() {
        let windows = ["blackmanHarris", "hann", "hamming", "blackman", "nuttall", "blackmanNuttall", "gauss", "chebyshev", "kaiser"];
        for win in windows {
            let spec = UserFilterSpec {
                id: "test".to_string(),
                name: "Test".to_string(),
                sound: None,
                window: win.to_string(),
                cutoff_rel: 1.10,
                taps: 64,
                as_db: Some(90.0),
                sigma_rel: Some(0.3),
                phase: Some("linear".to_string()),
                minimum_phase: Some(false),
            };
            let preview = REGISTRY.preview_filter(&spec, 44100.0, 192000.0);
            assert!(preview.is_some(), "window {} failed preview", win);
            let p = preview.unwrap();
            assert_eq!(p.xs.len(), 512);
            assert!(p.ys_db.iter().all(|&y| y.is_finite()));
            // Verify cutoff_rel > 1.0 is safely clamped below source Nyquist
            assert!(p.fc_hz < 44100.0 * 0.5, "fc_hz must be < src Nyquist, got {}", p.fc_hz);
        }

        // Verify Kaiser respects taps and minimum_phase
        let kaiser_min = UserFilterSpec {
            id: "k-min".to_string(),
            name: "Kaiser Min".to_string(),
            sound: None,
            window: "kaiser".to_string(),
            cutoff_rel: 0.95,
            taps: 128,
            as_db: Some(120.0),
            sigma_rel: None,
            phase: Some("minimum".to_string()),
            minimum_phase: Some(true),
        };
        let kf = REGISTRY.build_user_filter(176400.0, 44100.0, &kaiser_min).expect("kaiser min");
        assert!(kf.minimum_phase);
        assert_eq!(kf.lo, 0);
        // 128 input taps at 4x => l = 64 * 4 = 256 => 513 output taps
        assert_eq!(kf.taps, 513);

        // Verify Dolph-Chebyshev window is distinct from Kaiser and symmetric
        let cheb = dolph_chebyshev_window(129, 100.0);
        assert_eq!(cheb.len(), 129);
        assert!((cheb[64] - 1.0).abs() < 1e-12);
        assert!((cheb[0] - cheb[128]).abs() < 1e-12);
        assert!((cheb[10] - cheb[118]).abs() < 1e-12);
        let cheb_f = windowed_sinc_fir_ext(176400.0, 44100.0, 0.95, 128, "chebyshev", 0.25, 100.0);
        let kais_f = windowed_sinc_fir_ext(176400.0, 44100.0, 0.95, 128, "kaiser", 0.25, 100.0);
        let diff: f64 = cheb_f.h.iter().zip(kais_f.h.iter()).map(|(a, b)| (a - b).abs()).sum();
        assert!(diff > 1e-3, "Chebyshev and Kaiser must produce distinct filters, diff={}", diff);
    }

    #[test]
    fn test_ultrasonic_filter_modes() {
        let run = |sr: f64, mode: &str| {
            let mut l: Vec<f64> = (0..2048).map(|i| if i % 2 == 0 { 0.5 } else { -0.5 }).collect();
            let mut r = l.clone();
            apply_ultrasonic_fir_zero_phase(sr, mode, &mut l, &mut r);
            l
        };
        // Retired settings behave as the nearest remaining mode.
        assert_eq!(run(192_000.0, "20k"), run(192_000.0, "30k"));
        assert_eq!(run(192_000.0, "50k"), run(192_000.0, "40k"));
        // Content at Nyquist is removed at hi-res rates and passes untouched at CD rate or when off.
        assert!(run(192_000.0, "30k")[1024].abs() < 1e-4);
        assert_eq!(run(44_100.0, "20k")[1024], 0.5);
        assert_eq!(run(192_000.0, "none")[1024], 0.5);
    }

    #[test]
    fn test_fir_upsample_accuracy() {
        use crate::fir::{build_poly_ext2_filter, fir_sample};
        use std::f64::consts::PI;

        let src_rate = 44100.0;
        let dst_rate = 192000.0;
        let ratio = dst_rate / src_rate;
        let filter = build_poly_ext2_filter(dst_rate, src_rate);

        // Generate 1 kHz sine wave
        let n_src = 4410; // 0.1s
        let freq = 1000.0;
        let input: Vec<f64> = (0..n_src).map(|i| (2.0 * PI * freq * i as f64 / src_rate).sin()).collect();

        let _n_dst = (n_src as f64 * ratio).floor() as usize;
        // Test interior samples
        for i in 2000..3000 {
            let actual = fir_sample(&input, n_src, i, ratio, &filter);
            let expected = (2.0 * PI * freq * i as f64 / dst_rate).sin();
            let err = (actual - expected).abs();
            assert!(err < 0.01, "Sample {}: actual={}, expected={}, err={}", i, actual, expected, err);
        }
    }

    #[test]
    fn test_dsd_modulation_sine() {
        use std::f64::consts::PI;

        let src_rate = 44100.0;
        let dsd_rate = 2822400.0;
        let filter = crate::fir::build_precise_linear_filter(dsd_rate, src_rate);
        let mut modulator = DsdModulator::new(5, "precise-linear", DitherType::Gauss1, Some(filter));

        let n_src = 44100; // 1s
        let freq = 1000.0;
        let left: Vec<f64> = (0..n_src).map(|i| 0.5 * (2.0 * PI * freq * i as f64 / src_rate).sin()).collect();
        let right: Vec<f64> = (0..n_src).map(|i| 0.5 * (2.0 * PI * freq * i as f64 / src_rate).cos()).collect();

        let mut out = vec![0u8; DSD_BLOCK_SIZE * 2 * 4]; // 4 blocks
        let inv_ratio = src_rate / dsd_rate;
        modulator.run_blocks(&left, &right, n_src, 0, 4, inv_ratio, &mut out);

        // Verify integrators didn't diverge/clip to infinity
        assert!(modulator.s1_l.is_finite() && modulator.s1_l.abs() < 6.0);
        assert!(modulator.s5_l.is_finite() && modulator.s5_l.abs() < 6.0);
        // Verify output bytes have bit density reflecting signal
        assert!(out.iter().any(|&b| b != 0x00 && b != 0xFF));
    }

    #[test]
    fn test_dsd_modulation_hermite_speed() {
        use std::f64::consts::PI;

        // Test full DSD512 (22.5792 MHz) from Stage-1 352.8 kHz input!
        let src_rate = 352800.0;
        let dsd_rate = 22579200.0; // DSD512
        let mut modulator = DsdModulator::new(7, "precise-linear", DitherType::Gauss, None);
        modulator.set_dsd_rate(dsd_rate as u32);

        let n_src = 352800; // 1.0s at 352.8 kHz
        let freq = 1000.0;
        let left: Vec<f64> = (0..n_src).map(|i| 0.5 * (2.0 * PI * freq * i as f64 / src_rate).sin()).collect();
        let right: Vec<f64> = (0..n_src).map(|i| 0.5 * (2.0 * PI * freq * i as f64 / src_rate).cos()).collect();

        let num_blocks = 689; // ~1.0 full second of DSD512 stereo!
        let mut out = vec![0u8; DSD_BLOCK_SIZE * 2 * num_blocks];
        let inv_ratio = src_rate / dsd_rate;

        let t0 = std::time::Instant::now();
        modulator.run_blocks(&left, &right, n_src, 0, num_blocks, inv_ratio, &mut out);
        let elapsed = t0.elapsed();
        println!("Modulating 1.0s of DSD512 (parallel Hermite) took: {:?}", elapsed);

        // Also benchmark DSD64, DSD128, DSD256 (1.0s each)
        for (name, rate, s1_rate, blocks) in [
            ("DSD64", 2822400.0_f64, 176400.0_f64, 87usize),
            ("DSD128", 5644800.0_f64, 352800.0_f64, 173usize),
            ("DSD256", 11289600.0_f64, 352800.0_f64, 345usize),
        ] {
            let mut m = DsdModulator::new(7, "precise-linear", DitherType::Gauss, None);
            m.set_dsd_rate(rate as u32);
            let mut buf = vec![0u8; DSD_BLOCK_SIZE * 2 * blocks];
            let ts = std::time::Instant::now();
            m.run_blocks(&left, &right, n_src, 0, blocks, s1_rate / rate, &mut buf);
            println!("Modulating 1.0s of {} (parallel Hermite) took: {:?}", name, ts.elapsed());
        }

        // 1 second of DSD512 must process faster than real-time (1000ms in release, 5000ms in debug)
        let max_ms = if cfg!(debug_assertions) { 5000 } else { 1000 };
        assert!(elapsed.as_millis() < max_ms, "DSD512 modulation took too long: {:?}", elapsed);
        assert!(modulator.s1_l.is_finite());
        assert!(out.iter().any(|&b| b != 0x00 && b != 0xFF));
    }

    #[test]
    fn test_dsd_lsb_first_inband_snr() {
        use std::f64::consts::PI;

        // Verify Sony DSF v1.01 LSB-first bit order and Hermite glitch-free continuity
        // by measuring 20Hz-20kHz SNR of a 1kHz sine wave modulated to DSD64.
        let src_rate = 352800.0;
        let dsd_rate = 2822400.0; // DSD64
        let mut modulator = DsdModulator::new(7, "precise-linear", DitherType::Gauss, None);
        modulator.set_dsd_rate(dsd_rate as u32);

        let num_blocks = 8; // 262144 DSD samples (~92.8 ms)
        let total_dsd = num_blocks * DSD_SAMPLES_PER_BLOCK;
        let n_src = total_dsd / 8 + 16;
        let freq = 1000.0;
        let left: Vec<f64> = (0..n_src).map(|i| 0.5 * (2.0 * PI * freq * i as f64 / src_rate).sin()).collect();
        let right = left.clone();

        let mut out = vec![0u8; DSD_BLOCK_SIZE * 2 * num_blocks];
        modulator.run_blocks(&left, &right, n_src, 0, num_blocks, src_rate / dsd_rate, &mut out);

        // Decode Left channel STRICTLY LSB-first (per Sony DSF bits_per_sample = 1)
        let mut bits = Vec::with_capacity(total_dsd);
        for b in 0..num_blocks {
            let off = b * 2 * DSD_BLOCK_SIZE;
            for i in 0..DSD_BLOCK_SIZE {
                let byte = out[off + i];
                for bit in 0..8 {
                    bits.push(if (byte >> bit) & 1 == 1 { 1.0f64 } else { -1.0f64 });
                }
            }
        }

        // Decimate by 64x using a 2-stage moving average (CIC-2) to 44.1 kHz, then check SNR vs 1kHz sine
        let dec = 64;
        let n_pcm = (bits.len() / dec) - 20;
        let mut pcm = Vec::with_capacity(n_pcm);
        for i in 10..(10 + n_pcm) {
            let center = i * dec;
            let mut sum = 0.0;
            let mut wsum = 0.0;
            // Triangular (CIC-2) kernel of length 2*dec
            for k in 0..(2 * dec) {
                let w = if k < dec { (k + 1) as f64 } else { (2 * dec - k) as f64 };
                sum += bits[center + k] * w;
                wsum += w;
            }
            pcm.push(sum / wsum);
        }

        // Measure 1 kHz signal power vs residual noise power via DFT projection
        let n = pcm.len();
        let mut re = 0.0;
        let mut im = 0.0;
        let mut total_pow = 0.0;
        for (i, &x) in pcm.iter().enumerate() {
            let w = 0.5 - 0.5 * (2.0 * PI * i as f64 / n as f64).cos(); // Hann window
            let xw = x * w;
            let ph = 2.0 * PI * freq * i as f64 / 44100.0;
            re += xw * ph.cos();
            im += xw * ph.sin();
            total_pow += xw * xw;
        }
        // Parseval for Hann window: signal power in single tone = 2*(re^2+im^2)/sum(w^2) ...
        // Simpler: least-squares fit a*cos(ph) + b*sin(ph) + dc over interior samples
        let mut s_cc = 0.0; let mut s_ss = 0.0; let mut s_xc = 0.0; let mut s_xs = 0.0;
        for (i, &x) in pcm.iter().enumerate() {
            let ph = 2.0 * PI * freq * i as f64 / 44100.0;
            let c = ph.cos();
            let s = ph.sin();
            s_cc += c * c;
            s_ss += s * s;
            s_xc += x * c;
            s_xs += x * s;
        }
        let a = s_xc / s_cc;
        let b_coef = s_xs / s_ss;
        let mut sig_p = 0.0;
        let mut err_p = 0.0;
        for (i, &x) in pcm.iter().enumerate() {
            let ph = 2.0 * PI * freq * i as f64 / 44100.0;
            let fit = a * ph.cos() + b_coef * ph.sin();
            sig_p += fit * fit;
            let e = x - fit;
            err_p += e * e;
        }
        let _ = (re, im, total_pow);
        let snr_db = 10.0 * (sig_p / err_p.max(1e-20)).log10();
        println!("DSD64 LSB-first decoded 1kHz SNR (CIC-2): {:.2} dB", snr_db);
        // With LSB-first fixed & Hermite bug fixed, simple CIC-2 decimation achieves ~46 dB
        // (with the old MSB-first bug it collapses to ~18 dB!).
        assert!(snr_db > 42.0, "DSD64 LSB-first SNR too low ({:.2} dB) — bit order or modulator broken!", snr_db);
    }

    #[test]
    fn test_flagship_src_filters() {
        let src_rate = 44100.0;
        let dst_rate = 176400.0; // 4x PCM

        // 1. Precise Linear
        let p_lin = build_precise_linear_filter(dst_rate, src_rate);
        assert!(!p_lin.minimum_phase);
        assert_eq!(p_lin.lo, -p_lin.hi);
        let half = (p_lin.hi * p_lin.s as i32) as usize;
        // Verify symmetry: h[half - k] == h[half + k]
        for k in 1..=10 {
            let diff = (p_lin.h[half - k] - p_lin.h[half + k]).abs();
            assert!(diff < 1e-12, "Precise Linear must be symmetric, diff={}", diff);
        }

        // 2. Precise Minimum
        let p_min = build_precise_min_filter(dst_rate, src_rate);
        assert!(p_min.minimum_phase);
        assert_eq!(p_min.lo, 0);
        assert!(p_min.hi > 0);
        // Energy peak is at the very beginning (no pre-ringing, rise time within ~18 samples)
        let peak_idx = p_min.h.iter().enumerate().max_by(|a, b| a.1.partial_cmp(b.1).unwrap()).unwrap().0;
        assert!(peak_idx < 30, "Minimum phase peak must occur near start (t=0), got idx={}", peak_idx);

        // 3. Smooth Linear
        let s_lin = build_smooth_linear_filter(dst_rate, src_rate);
        assert!(!s_lin.minimum_phase);
        assert_eq!(s_lin.lo, -s_lin.hi);
        assert!(s_lin.taps < p_lin.taps, "Smooth filter should have shorter impulse span than Precise");

        // 4. Smooth Minimum
        let s_min = build_smooth_min_filter(dst_rate, src_rate);
        assert!(s_min.minimum_phase);
        assert_eq!(s_min.lo, 0);

        // 5. Registry checks
        let list = REGISTRY.list();
        assert_eq!(list.len(), 11);
        let ids: Vec<&str> = list.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "precise-linear",
                "precise-min",
                "smooth-linear",
                "smooth-min",
                "gauss-long",
                "gauss-xla",
                "gauss-hires-lp",
                "poly-ext2",
                "poly-ext3",
                "sinc-m",
                "sinc-l"
            ]
        );
    }

    #[test]
    fn test_sinc_m_fft_accuracy_and_speed() {
        let src_rate = 44100.0;
        let fs_out = 176400.0;
        let t0 = std::time::Instant::now();
        let resampler = SincMFftResampler::new(fs_out, src_rate).expect("sinc-m 4x");
        let build_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(resampler.is_single_stage_integer());
        assert_eq!(resampler.total_taps(), 262_137);

        // Verify 16x (705.6k) reaches ~1 Million taps
        let t16 = std::time::Instant::now();
        let r16 = SincMFftResampler::new(705600.0, src_rate).expect("sinc-m 16x");
        let build16_ms = t16.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(r16.total_taps(), 1_048_545);

        // Stereo test: L = 1 kHz, R = 21.95 kHz (only 100 Hz below Nyquist!)
        let in_len = 140_000usize; // > 3 seconds so center window has zero edge effects
        let mut left = vec![0.0f64; in_len];
        let mut right = vec![0.0f64; in_len];
        for i in 0..in_len {
            let t = i as f64 / src_rate;
            left[i] = (2.0 * std::f64::consts::PI * 1000.0 * t).sin();
            right[i] = (2.0 * std::f64::consts::PI * 21950.0 * t).sin();
        }

        // Upsample center 1.0s (176,400 output samples) and time it
        let start_out = 40_000 * 4;
        let end_out = start_out + 176_400;
        let t_run = std::time::Instant::now();
        let (out_l, out_r) = resampler.upsample_range_stereo(&left, &right, start_out, end_out);
        let run_ms = t_run.elapsed().as_secs_f64() * 1000.0;

        // 1. Check 1 kHz L-channel reconstruction accuracy (SNR)
        let mut sig_pow = 0.0;
        let mut err_pow = 0.0;
        for (idx, &y) in out_l.iter().enumerate() {
            let t = (start_out + idx) as f64 / fs_out;
            let expected = (2.0 * std::f64::consts::PI * 1000.0 * t).sin();
            sig_pow += expected * expected;
            let e = y - expected;
            err_pow += e * e;
        }
        let snr_1k_db = 10.0 * (sig_pow / err_pow.max(1e-30)).log10();

        // 2. Check 21.95 kHz R-channel passband gain & 22.15 kHz mirror image suppression
        // Goertzel/DFT projection at 21,950 Hz (passband) and 22,150 Hz (1st mirror image!)
        let measure_tone_db = |sig: &[f64], freq_hz: f64| -> f64 {
            let n = sig.len();
            let mut re = 0.0;
            let mut im = 0.0;
            let mut w_sum = 0.0;
            for (k, &v) in sig.iter().enumerate() {
                // Hann window to eliminate spectral leakage
                let win = 0.5 * (1.0 - (2.0 * std::f64::consts::PI * k as f64 / n as f64).cos());
                let ang = 2.0 * std::f64::consts::PI * freq_hz * (start_out + k) as f64 / fs_out;
                re += v * win * ang.cos();
                im -= v * win * ang.sin();
                w_sum += win;
            }
            let amp = 2.0 * (re * re + im * im).sqrt() / w_sum;
            20.0 * amp.max(1e-12).log10()
        };

        let db_21_95k = measure_tone_db(&out_r, 21950.0);
        let db_image_22_15k = measure_tone_db(&out_r, 22150.0);

        let t_run16 = std::time::Instant::now();
        let (_out16_l, _out16_r) = r16.upsample_range_stereo(&left, &right, 40_000 * 16, 40_000 * 16 + 705_600);
        let run16_ms = t_run16.elapsed().as_secs_f64() * 1000.0;

        println!(
            "sinc-M (multi-core): build4x={:.1}ms, build16x(1.05M taps)={:.1}ms, run4x(1s stereo)={:.1}ms, run16x(1s stereo)={:.1}ms, 1kHz SNR={:.2}dB, 21.95kHz={:.4}dB, 22.15kHz image={:.2}dB",
            build_ms, build16_ms, run_ms, run16_ms, snr_1k_db, db_21_95k, db_image_22_15k
        );

        assert!(snr_1k_db > 150.0, "1kHz SNR should exceed 150 dB, got {:.2}", snr_1k_db);
        assert!(db_21_95k.abs() < 0.01, "21.95kHz passband should be flat (<0.01dB), got {:.4}", db_21_95k);
        assert!(db_image_22_15k < -150.0, "22.15kHz mirror image should be < -150dB, got {:.2}", db_image_22_15k);

        // 3. Verify chunked streaming matches single-shot across block boundaries
        let chunk_start = 65530 * 4;
        let chunk_end = 65545 * 4;
        let (full_l, full_r) = resampler.upsample_range_stereo(&left, &right, chunk_start, chunk_end);
        let (c1_l, c1_r) = resampler.upsample_range_stereo(&left, &right, chunk_start, chunk_start + 31);
        let (c2_l, c2_r) = resampler.upsample_range_stereo(&left, &right, chunk_start + 31, chunk_end);
        for i in 0..full_l.len() {
            let gl = if i < 31 { c1_l[i] } else { c2_l[i - 31] };
            let gr = if i < 31 { c1_r[i] } else { c2_r[i - 31] };
            assert!((full_l[i] - gl).abs() < 1e-13, "L chunk mismatch at {}", i);
            assert!((full_r[i] - gr).abs() < 1e-13, "R chunk mismatch at {}", i);
        }

        // 4. Verify non-integer 2-stage upsampling (48k -> 176.4k)
        let r_nonint = SincMFftResampler::new(176400.0, 48000.0).expect("sinc-m non-int");
        assert!(!r_nonint.is_single_stage_integer());
        let mut s48 = vec![0.0f64; 96_000];
        for i in 0..s48.len() {
            s48[i] = (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 48000.0).sin();
        }
        let (ni_l, _) = r_nonint.upsample_range_stereo(&s48, &s48, 88200, 92200);
        let mut max_err = 0.0f64;
        for (idx, &y) in ni_l.iter().enumerate() {
            let t = (88200 + idx) as f64 / 176400.0;
            let exp = (2.0 * std::f64::consts::PI * 1000.0 * t).sin();
            max_err = max_err.max((y - exp).abs());
        }
        assert!(max_err < 1e-4, "Non-integer sinc-M max error too high: {}", max_err);
    }

    #[test]
    fn test_sinc_m_non_integer_stage2_exact_polyphase_snr() {
        let src_rate = 48_000.0;
        let fs_out = 352_800.0;
        let in_len = 120_000usize;
        let mut left = Vec::with_capacity(in_len);
        let mut right = Vec::with_capacity(in_len);
        for i in 0..in_len {
            let t = i as f64 / src_rate;
            left.push(0.5 * (2.0 * std::f64::consts::PI * 997.0 * t).sin());
            right.push(0.5 * (2.0 * std::f64::consts::PI * 19_000.0 * t).sin());
        }
        let start_out = 294_000usize; // 40,000 input frames (> SINC_M_HALF_IN = 32,767) & exact LCM multiple
        let count = 35_280usize;
        for (name, preset) in [("sinc-M", SincLongPreset::SincM), ("gauss-xla", SincLongPreset::GaussXla)] {
            let resampler = SincMFftResampler::new_with_preset(fs_out, src_rate, preset).expect("non-int");
            let (out_l, out_r) = resampler.upsample_range_stereo(&left, &right, start_out, start_out + count);
            let mut sig_l = 0.0;
            let mut err_l = 0.0;
            let mut sig_r = 0.0;
            let mut err_r = 0.0;
            for idx in 0..count {
                let t = (start_out + idx) as f64 / fs_out;
                let exp_l = 0.5 * (2.0 * std::f64::consts::PI * 997.0 * t).sin();
                let exp_r = 0.5 * (2.0 * std::f64::consts::PI * 19_000.0 * t).sin();
                sig_l += exp_l * exp_l;
                err_l += (out_l[idx] - exp_l).powi(2);
                sig_r += exp_r * exp_r;
                err_r += (out_r[idx] - exp_r).powi(2);
            }
            let snr_l = 10.0 * (sig_l / err_l.max(1e-30)).log10();
            let snr_r = 10.0 * (sig_r / err_r.max(1e-30)).log10();
            println!("{} 48k->352.8k Stage-2 exact polyphase: SNR@997Hz={:.2} dB, SNR@19kHz={:.2} dB", name, snr_l, snr_r);
            assert!(snr_l > 140.0, "{} 997Hz SNR expected > 140 dB, got {:.2}", name, snr_l);
            assert!(snr_r > 140.0, "{} 19kHz SNR expected > 140 dB, got {:.2}", name, snr_r);
        }
    }

    #[test]
    fn test_poly_ext3_apodizing_frequency_response() {
        let src_rate = 44100.0;
        let fs_out = 176400.0;
        let f = REGISTRY.build_filter(fs_out, src_rate, "poly-ext3").expect("poly-ext3 filter");
        assert!(!f.minimum_phase);
        assert_eq!(f.taps, 16_385);

        let eval_db = |freq_hz: f64| -> f64 {
            let n = f.taps;
            let l = n / 2;
            let w = 2.0 * std::f64::consts::PI * freq_hz / fs_out;
            let mut acc = f.h[l];
            for k in 1..=l {
                acc += 2.0 * f.h[l + k] * (w * k as f64).cos();
            }
            let mag = acc.abs() / f.ratio;
            20.0 * mag.max(1e-20).log10()
        };

        let db_10k = eval_db(10_000.0);
        let db_18k = eval_db(18_000.0);
        let db_20k = eval_db(20_000.0);
        let db_21k = eval_db(21_000.0);
        let db_21_6k = eval_db(21_600.0);
        let db_nyq = eval_db(22_050.0);
        let db_24k = eval_db(24_000.0);
        let db_30k = eval_db(30_000.0);

        let t0 = std::time::Instant::now();
        let fft_ext3 = SincMFftResampler::new_with_preset(fs_out, src_rate, SincLongPreset::PolyExt3).expect("poly-ext3 fft");
        let build_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(fft_ext3.total_taps(), 16_385);
        let in_pcm = vec![0.25f64; 44_100];
        let tr = std::time::Instant::now();
        let _ = fft_ext3.upsample_range_stereo(&in_pcm, &in_pcm, 0, 176_400);
        let run_ms = tr.elapsed().as_secs_f64() * 1000.0;

        println!(
            "poly-sinc-ext3 (apod): taps4x={}, build={:.2}ms, run4x(1s stereo)={:.2}ms | 10k={:.4}dB, 18k={:.4}dB, 20k={:.4}dB, 21k={:.4}dB, 21.6k(pre-Nyq apod)={:.2}dB, 22.05k(Nyq)={:.2}dB, 24k={:.2}dB, 30k={:.2}dB",
            f.taps, build_ms, run_ms, db_10k, db_18k, db_20k, db_21k, db_21_6k, db_nyq, db_24k, db_30k
        );

        assert!(db_20k.abs() < 1e-4 && db_21k.abs() < 1e-4, "Passband up to 21kHz must be 0.0000 dB");
        assert!(db_21_6k < -200.0, "Pre-Nyquist 21.6kHz apodizing zone must be < -200 dB, got {}", db_21_6k);
        assert!(db_nyq < -220.0, "Nyquist 22.05kHz must be < -220 dB, got {}", db_nyq);
    }

    #[test]
    fn test_asdm7ec_super512_benchmark() {
        use rustfft::{num_complex::Complex, FftPlanner};

        let src_rate = 352_800.0;
        let in_len = 352_800usize + 64;
        let fft_n = 262_144usize;
        let mut planner = FftPlanner::<f64>::new();
        let fft = planner.plan_fft_forward(fft_n);

        let mut win = vec![0.0f64; fft_n];
        let mut win_sum = 0.0;
        for i in 0..fft_n {
            let p = 2.0 * std::f64::consts::PI * i as f64 / fft_n as f64;
            let w = 0.27105140069342
                - 0.43329793923448 * p.cos()
                + 0.21812299954311 * (2.0 * p).cos()
                - 0.06592544638803 * (3.0 * p).cos()
                + 0.01081174209837 * (4.0 * p).cos()
                - 0.00077658482522 * (5.0 * p).cos()
                + 0.00001388721735 * (6.0 * p).cos();
            win[i] = w;
            win_sum += w;
        }

        let analyze = |bits_l: &[u8], dsd_rate: f64, tone_hz: f64| -> (f64, f64) {
            let skip_bytes = ((dsd_rate * 0.05 / 8.0) as usize).min(bits_l.len().saturating_sub(fft_n / 8 + 1));
            let mut buf = vec![Complex::new(0.0, 0.0); fft_n];
            for k in 0..fft_n {
                let b_idx = skip_bytes + (k >> 3);
                let bit = (bits_l[b_idx] >> (k & 7)) & 1;
                buf[k].re = (if bit == 1 { 1.0 } else { -1.0 }) * win[k];
            }
            fft.process(&mut buf);

            let bin_hz = dsd_rate / fft_n as f64;
            let f1_bin = (tone_hz / bin_hz).round() as usize;
            let bin_20k = (20_000.0 / bin_hz).floor() as usize;
            let bin_50k = (50_000.0 / bin_hz).floor() as usize;
            let scale2 = 4.0 / (win_sum * win_sum);

            let mut sig_pow = 0.0;
            let mut noise_pow = 0.0;
            let mut ultra_pow = 0.0;
            for k in 8..=bin_50k.min(fft_n / 2 - 1) {
                let p = (buf[k].re * buf[k].re + buf[k].im * buf[k].im) * scale2;
                if k >= f1_bin.saturating_sub(8) && k <= f1_bin + 8 {
                    sig_pow += p;
                } else if k <= bin_20k {
                    noise_pow += p;
                } else {
                    ultra_pow += p;
                }
            }
            let snr_db = 10.0 * (sig_pow / noise_pow.max(1e-30)).log10();
            let ultra_db = 10.0 * ultra_pow.max(1e-30).log10();
            (snr_db, ultra_db)
        };

        for &(mode_name, dsd_rate, stage2_ratio) in &[
            ("DSD256", 11_289_600u32, 32usize),
            ("DSD512", 22_579_200u32, 64usize),
        ] {
            let bin_hz = dsd_rate as f64 / fft_n as f64;
            let tone_hz = (1000.0 / bin_hz).round() * bin_hz;
            let pcm: Vec<f64> = (0..in_len)
                .map(|i| 0.5 * (2.0 * std::f64::consts::PI * tone_hz * i as f64 / src_rate).sin())
                .collect();
            let num_blocks = (dsd_rate as usize + DSD_SAMPLES_PER_BLOCK - 1) / DSD_SAMPLES_PER_BLOCK;
            let inv_ratio = 1.0 / stage2_ratio as f64;

            for &(name, ord) in &[("ASDM7EC", 70u8), ("ASDM7EC-super512+fs", 75u8)] {
                let mut m = DsdModulator::new(ord, "precise-linear", DitherType::Gauss, None);
                m.set_dsd_rate(dsd_rate);
                let mut out = vec![0u8; num_blocks * 2 * DSD_BLOCK_SIZE];
                let t0 = std::time::Instant::now();
                m.run_blocks(&pcm, &pcm, in_len, 0, num_blocks, inv_ratio, &mut out);
                let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

                let mut l_bytes = Vec::with_capacity(num_blocks * DSD_BLOCK_SIZE);
                for b in 0..num_blocks {
                    let off = b * 2 * DSD_BLOCK_SIZE;
                    l_bytes.extend_from_slice(&out[off..off + DSD_BLOCK_SIZE]);
                }
                let (snr_db, ultra_db) = analyze(&l_bytes, dsd_rate as f64, tone_hz);
                let max_state = [m.s1_l, m.s2_l, m.s3_l, m.s4_l, m.s5_l, m.s6_l, m.s7_l]
                    .iter()
                    .map(|v| v.abs())
                    .fold(0.0f64, f64::max);
                println!(
                    "{} {}: 1s={:.1}ms, 0-20k SNR={:.2}dB, 20-50k ultra={:.2}dBFS, max_state={:.3}",
                    mode_name, name, elapsed_ms, snr_db, ultra_db, max_state
                );
                assert!(snr_db > 150.0, "{} {} SNR too low: {:.2}", mode_name, name, snr_db);
                assert!(max_state.is_finite() && max_state < 5.5, "{} {} unstable state: {}", mode_name, name, max_state);
            }
        }

        // -3 dBFS PCM (+0.1 dB SACD) and 0 dBFS PCM (0.99 full-scale) stability stress tests at DSD512
        for &(ord_name, ord_id) in &[("ASDM5EC-super512+fs", 55u8), ("ASDM7EC-super512+fs", 75u8)] {
            for &(label, amp_stress) in &[("-3dBFS", 0.707f64), ("0dBFS", 0.99f64)] {
                let pcm_stress: Vec<f64> = (0..in_len)
                    .map(|i| amp_stress * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / src_rate).sin())
                    .collect();
                let mut m_fs = DsdModulator::new(ord_id, "precise-linear", DitherType::Gauss, None);
                m_fs.set_dsd_rate(22_579_200);
                let mut out_fs = vec![0u8; 200 * 2 * DSD_BLOCK_SIZE];
                m_fs.run_blocks(&pcm_stress, &pcm_stress, in_len, 0, 200, 1.0 / 64.0, &mut out_fs);
                let max_fs = [m_fs.s1_l, m_fs.s2_l, m_fs.s3_l, m_fs.s4_l, m_fs.s5_l, m_fs.s6_l, m_fs.s7_l]
                    .iter()
                    .map(|v| v.abs())
                    .fold(0.0f64, f64::max);
                println!("DSD512 {} {} stress max_state={:.3}", ord_name, label, max_fs);
                assert!(max_fs.is_finite() && max_fs < 4.5, "{} {} stress unstable: {}", ord_name, label, max_fs);
            }
        }

        // Verify Stage-1B 4x 16-tap polyphase FIR frequency response & standalone AVX2 throughput
        let db_20k = eval_stage1b_4x_response_db(20_000.0, 352_800.0);
        let db_330k = eval_stage1b_4x_response_db(330_750.0, 352_800.0);
        let db_352k = eval_stage1b_4x_response_db(352_800.0, 352_800.0);
        let db_683k = eval_stage1b_4x_response_db(683_550.0, 352_800.0);
        let s1_dummy = vec![0.25f64; 352_800];
        let t_s1b = std::time::Instant::now();
        let _ = upsample_stage1b_4x_slice(&s1_dummy, s1_dummy.len(), 0, 689 * DSD_BLOCK_SIZE, 64);
        let _ = upsample_stage1b_4x_slice(&s1_dummy, s1_dummy.len(), 0, 689 * DSD_BLOCK_SIZE, 64);
        let s1b_ms = t_s1b.elapsed().as_secs_f64() * 1000.0;
        println!(
            "Stage-1B 4x 16-tap Polyphase FIR (352.8k->1.4112MHz, 1s stereo={:.2}ms): 20kHz={:.5}dB, 330.75kHz={:.2}dB, 352.8kHz={:.2}dB, 683.55kHz={:.2}dB",
            s1b_ms, db_20k, db_330k, db_352k, db_683k
        );
        assert!(db_20k.abs() < 1e-4, "Stage-1B 20kHz should be 0.0000 dB, got {}", db_20k);
        assert!(db_330k < -130.0, "Stage-1B 330.75kHz image should be < -130 dB, got {}", db_330k);
    }

    #[test]
    fn test_sinc_l_fft_accuracy_and_speed() {
        let src_rate = 44100.0;
        let fs_out = 176400.0;
        let t0 = std::time::Instant::now();
        let resampler = SincMFftResampler::new_with_preset(fs_out, src_rate, SincLongPreset::SincL).expect("sinc-l 4x");
        let build_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert!(resampler.is_single_stage_integer());
        assert_eq!(resampler.total_taps(), 524_281);

        // Verify 16x (705.6k) reaches ~2.1 Million taps (131,070 * 16 + 1)
        let r16 = SincMFftResampler::new_with_preset(705600.0, src_rate, SincLongPreset::SincL).expect("sinc-l 16x");
        assert_eq!(r16.total_taps(), 2_097_121);

        // Stereo test: L = 1 kHz, R = 22.00 kHz (only 50 Hz below Nyquist!)
        let in_len = 220_000usize;
        let mut left = vec![0.0f64; in_len];
        let mut right = vec![0.0f64; in_len];
        for i in 0..in_len {
            let t = i as f64 / src_rate;
            left[i] = (2.0 * std::f64::consts::PI * 1000.0 * t).sin();
            right[i] = (2.0 * std::f64::consts::PI * 22000.0 * t).sin();
        }

        let start_out = 75_000 * 4;
        let end_out = start_out + 176_400;
        let t_run = std::time::Instant::now();
        let (out_l, out_r) = resampler.upsample_range_stereo(&left, &right, start_out, end_out);
        let run_ms = t_run.elapsed().as_secs_f64() * 1000.0;

        let mut sig_pow = 0.0;
        let mut err_pow = 0.0;
        for (idx, &y) in out_l.iter().enumerate() {
            let t = (start_out + idx) as f64 / fs_out;
            let expected = (2.0 * std::f64::consts::PI * 1000.0 * t).sin();
            sig_pow += expected * expected;
            let e = y - expected;
            err_pow += e * e;
        }
        let snr_1k_db = 10.0 * (sig_pow / err_pow.max(1e-30)).log10();

        let measure_tone_db = |sig: &[f64], freq_hz: f64| -> f64 {
            let n = sig.len();
            let mut re = 0.0;
            let mut im = 0.0;
            let mut w_sum = 0.0;
            for (k, &v) in sig.iter().enumerate() {
                let win = 0.5 * (1.0 - (2.0 * std::f64::consts::PI * k as f64 / n as f64).cos());
                let ang = 2.0 * std::f64::consts::PI * freq_hz * (start_out + k) as f64 / fs_out;
                re += v * win * ang.cos();
                im -= v * win * ang.sin();
                w_sum += win;
            }
            let amp = 2.0 * (re * re + im * im).sqrt() / w_sum;
            20.0 * amp.max(1e-12).log10()
        };

        let db_22_00k = measure_tone_db(&out_r, 22000.0);
        let db_image_22_10k = measure_tone_db(&out_r, 22100.0);

        println!(
            "sinc-L (multi-core): build4x={:.1}ms, run4x(1s stereo)={:.1}ms, 1kHz SNR={:.2}dB, 22.00kHz={:.4}dB, 22.10kHz image={:.2}dB",
            build_ms, run_ms, snr_1k_db, db_22_00k, db_image_22_10k
        );

        assert!(snr_1k_db > 150.0, "sinc-L 1kHz SNR should exceed 150 dB, got {:.2}", snr_1k_db);
        assert!(db_22_00k.abs() < 0.01, "sinc-L 22.00kHz passband should be flat (<0.01dB), got {:.4}", db_22_00k);
        assert!(db_image_22_10k < -150.0, "sinc-L 22.10kHz mirror image should be < -150dB, got {:.2}", db_image_22_10k);

        // Verify chunked streaming across 131,072-sample block boundary
        let chunk_start = 131066 * 4;
        let chunk_end = 131080 * 4;
        let (full_l, full_r) = resampler.upsample_range_stereo(&left, &right, chunk_start, chunk_end);
        let (c1_l, c1_r) = resampler.upsample_range_stereo(&left, &right, chunk_start, chunk_start + 29);
        let (c2_l, c2_r) = resampler.upsample_range_stereo(&left, &right, chunk_start + 29, chunk_end);
        for i in 0..full_l.len() {
            let gl = if i < 29 { c1_l[i] } else { c2_l[i - 29] };
            let gr = if i < 29 { c1_r[i] } else { c2_r[i - 29] };
            assert!((full_l[i] - gl).abs() < 1e-13, "sinc-L L chunk mismatch at {}", i);
            assert!((full_r[i] - gr).abs() < 1e-13, "sinc-L R chunk mismatch at {}", i);
        }
    }

    #[test]
    fn test_asdm_ec_benchmarks() {
        use rustfft::{num_complex::Complex, FftPlanner};

        // Measure 1 kHz -6 dBFS sine across DSD64, DSD128, DSD256 for orders 5, 7, 50 (ASDM5EC), 70 (ASDM7EC)
        let src_rate = 352_800.0; // Stage-1 upsampled rate (same as production DSD pipeline)
        let amp = 0.5; // -6 dBFS
        let freq = 1000.0;
        let in_len = 352_800usize + 64; // 1.0s
        let mut pcm = vec![0.0f64; in_len];
        for i in 0..in_len {
            pcm[i] = amp * (2.0 * std::f64::consts::PI * freq * i as f64 / src_rate).sin();
        }

        let fft_n = 262_144usize; // 2^18 FFT window on decoded bitstream
        let mut planner = FftPlanner::<f64>::new();
        let fft = planner.plan_fft_forward(fft_n);

        // Periodic 7-term Blackman-Harris window (< -180 dB sidelobes for true 180+ dB SNR measurement)
        let mut win = vec![0.0f64; fft_n];
        let mut win_sum = 0.0;
        for i in 0..fft_n {
            let p = 2.0 * std::f64::consts::PI * i as f64 / fft_n as f64;
            let w = 0.27105140069342
                - 0.43329793923448 * p.cos()
                + 0.21812299954311 * (2.0 * p).cos()
                - 0.06592544638803 * (3.0 * p).cos()
                + 0.01081174209837 * (4.0 * p).cos()
                - 0.00077658482522 * (5.0 * p).cos()
                + 0.00001388721735 * (6.0 * p).cos();
            win[i] = w;
            win_sum += w;
        }

        let analyze_bits = |bits_l: &[u8], dsd_rate: f64, tone_hz: f64| -> (f64, f64, f64) {
            // Skip ~50 ms of startup transient so 7th-order resonators fully settle at DSD64/128/256
            let skip_bytes = ((dsd_rate * 0.05 / 8.0) as usize).min(bits_l.len().saturating_sub(fft_n / 8 + 1));
            let mut buf = vec![Complex::new(0.0, 0.0); fft_n];
            for k in 0..fft_n {
                let b_idx = skip_bytes + (k >> 3);
                let bit = (bits_l[b_idx] >> (k & 7)) & 1;
                let v = if bit == 1 { 1.0 } else { -1.0 };
                buf[k].re = v * win[k];
            }
            fft.process(&mut buf);

            let bin_hz = dsd_rate / fft_n as f64;
            let f1_bin = (tone_hz / bin_hz).round() as usize;
            let bin_20k = (20_000.0 / bin_hz).floor() as usize;
            let bin_50k = (50_000.0 / bin_hz).floor() as usize;

            let mut sig_pow = 0.0;
            let mut noise_pow = 0.0;
            let mut ultra_pow = 0.0;
            let mut harm_pow = 0.0;
            let scale2 = 4.0 / (win_sum * win_sum);

            for k in 8..=bin_50k.min(fft_n / 2 - 1) {
                let p = (buf[k].re * buf[k].re + buf[k].im * buf[k].im) * scale2;
                if k >= f1_bin.saturating_sub(8) && k <= f1_bin + 8 {
                    sig_pow += p;
                } else if k <= bin_20k {
                    noise_pow += p;
                    // Check 2nd..5th harmonics
                    for h in 2..=5 {
                        let hb = f1_bin * h;
                        if k >= hb.saturating_sub(4) && k <= hb + 4 {
                            harm_pow += p;
                        }
                    }
                } else {
                    ultra_pow += p;
                }
            }
            let snr_db = 10.0 * (sig_pow / noise_pow.max(1e-30)).log10();
            let thd_db = 10.0 * (harm_pow / sig_pow.max(1e-30)).log10();
            let ultra_db = 10.0 * ultra_pow.max(1e-30).log10();
            (snr_db, thd_db, ultra_db)
        };

        let modes: [(&str, u32, usize); 4] = [
            ("DSD64", 2_822_400, 8),
            ("DSD128", 5_644_800, 16),
            ("DSD256", 11_289_600, 32),
            ("DSD512", 22_579_200, 64),
        ];
        let orders: [(&str, u8); 6] = [
            ("5th-CRFB", 5),
            ("ASDM5EC", 50),
            ("7th-CLANS", 7),
            ("ASDM7EC", 70),
            ("ASDM5EC-super512+fs", 55),
            ("ASDM7EC-super512+fs", 75),
        ];

        for &(mode_name, dsd_rate, stage2_ratio) in &modes {
            // Coherent bin-aligned ~1 kHz tone for exact zero-leakage FFT measurement
            let bin_hz = dsd_rate as f64 / fft_n as f64;
            let tone_hz = (freq / bin_hz).round() * bin_hz;
            for i in 0..in_len {
                pcm[i] = amp * (2.0 * std::f64::consts::PI * tone_hz * i as f64 / src_rate).sin();
            }

            let num_blocks = (dsd_rate as usize + DSD_SAMPLES_PER_BLOCK - 1) / DSD_SAMPLES_PER_BLOCK;
            let inv_ratio = 1.0 / stage2_ratio as f64;
            let mut prev_bits_5: Vec<u8> = Vec::new();
            let mut prev_bits_7: Vec<u8> = Vec::new();

            for &(ord_name, ord) in &orders {
                let mut m = DsdModulator::new(ord, "precise-linear", DitherType::Gauss, None);
                m.set_dsd_rate(dsd_rate);
                let mut out = vec![0u8; num_blocks * 2 * DSD_BLOCK_SIZE];
                let t0 = std::time::Instant::now();
                m.run_blocks(&pcm, &pcm, in_len, 0, num_blocks, inv_ratio, &mut out);
                let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

                // Extract Left channel contiguous bytes
                let mut l_bytes = Vec::with_capacity(num_blocks * DSD_BLOCK_SIZE);
                for b in 0..num_blocks {
                    let off = b * 2 * DSD_BLOCK_SIZE;
                    l_bytes.extend_from_slice(&out[off..off + DSD_BLOCK_SIZE]);
                }

                let (snr_db, thd_db, ultra_db) = analyze_bits(&l_bytes, dsd_rate as f64, tone_hz);
                let max_state = [m.s1_l, m.s2_l, m.s3_l, m.s4_l, m.s5_l, m.s6_l, m.s7_l]
                    .iter()
                    .map(|v| v.abs())
                    .fold(0.0f64, f64::max);

                let hamming_note = if ord == 5 {
                    prev_bits_5 = l_bytes.clone();
                    String::new()
                } else if ord == 50 || ord == 55 {
                    let diff_bits: usize = l_bytes.iter().zip(prev_bits_5.iter()).map(|(a, b)| (a ^ b).count_ones() as usize).sum();
                    format!(", diff_vs_5th={:.1}%", 100.0 * diff_bits as f64 / (l_bytes.len() * 8) as f64)
                } else if ord == 7 {
                    prev_bits_7 = l_bytes.clone();
                    String::new()
                } else {
                    let diff_bits: usize = l_bytes.iter().zip(prev_bits_7.iter()).map(|(a, b)| (a ^ b).count_ones() as usize).sum();
                    format!(", diff_vs_7th={:.1}%", 100.0 * diff_bits as f64 / (l_bytes.len() * 8) as f64)
                };

                println!(
                    "[{} {:9}] SNR={:6.2} dB | THD={:7.2} dB | Ultra(20-50k)={:7.2} dB | MaxState={:.3} | 1s={:6.1} ms{}",
                    mode_name, ord_name, snr_db, thd_db, ultra_db, max_state, elapsed_ms, hamming_note
                );

                assert!(max_state < 6.0 && max_state.is_finite(), "{} {} unstable: {}", mode_name, ord_name, max_state);
                assert!(snr_db > 75.0, "{} {} SNR too low: {:.2}", mode_name, ord_name, snr_db);
            }
        }
    }

    #[test]
    fn test_poly_ext2_frequency_response() {
        let src_rate = 44100.0;
        let fs_out = 176400.0;
        let f = REGISTRY.build_filter(fs_out, src_rate, "poly-ext2").expect("poly-ext2 filter");
        assert!(!f.minimum_phase);
        assert_eq!(f.lo, -f.hi);
        assert!(f.poly_phases.is_some());

        let n = f.taps;
        for i in 0..(n / 2) {
            assert!(
                (f.h[i] - f.h[n - 1 - i]).abs() < 1e-12,
                "Non-symmetric tap at {}: {} vs {}",
                i,
                f.h[i],
                f.h[n - 1 - i]
            );
        }

        let eval_db = |freq_hz: f64| -> f64 {
            let s_g = f.s as f64;
            let norm = f.ratio * s_g;
            let w = 2.0 * std::f64::consts::PI * freq_hz / (fs_out * s_g);
            let mut re = 0.0;
            let mut im = 0.0;
            for (j, &a) in f.h[..n].iter().enumerate() {
                let ang = w * j as f64;
                re += a * ang.cos();
                im -= a * ang.sin();
            }
            let mag = (re * re + im * im).sqrt() / norm;
            20.0 * mag.max(1e-12).log10()
        };

        let db_1k = eval_db(1000.0);
        let db_20k = eval_db(20000.0);
        let db_20_8k = eval_db(20800.0);
        let db_21_5k = eval_db(21500.0);
        let db_nyq = eval_db(22050.0);
        let db_23k = eval_db(23000.0);
        let db_30k = eval_db(30000.0);
        println!(
            "poly-ext2 (44.1k->176.4k, taps={}): 1kHz={:.4}dB, 20kHz={:.4}dB, 20.8kHz={:.4}dB, 21.5kHz={:.2}dB, 22.05kHz={:.2}dB, 23kHz={:.2}dB, 30kHz={:.2}dB",
            n, db_1k, db_20k, db_20_8k, db_21_5k, db_nyq, db_23k, db_30k
        );

        assert!(db_1k.abs() < 0.005, "1kHz gain should be ~0dB, got {}", db_1k);
        assert!(db_20k.abs() < 0.005, "20kHz passband should be dead flat, got {}", db_20k);
        assert!(db_20_8k.abs() < 0.01, "20.8kHz extended passband should be flat, got {}", db_20_8k);
        assert!(db_nyq < -160.0, "Nyquist (22.05kHz) attenuation should be < -160dB, got {}", db_nyq);
        assert!(db_23k < -165.0, "23kHz stopband should be < -165dB, got {}", db_23k);
        assert!(db_30k < -165.0, "30kHz stopband should be < -165dB, got {}", db_30k);
    }

    #[test]
    fn test_gauss_long_frequency_response() {
        let src_rate = 44100.0;
        let fs_out = 176400.0;
        let f = REGISTRY.build_filter(fs_out, src_rate, "gauss-long").expect("gauss-long filter");
        assert!(!f.minimum_phase);
        assert_eq!(f.lo, -f.hi);
        assert!(f.poly_phases.is_some());

        // Symmetry check (linear phase)
        let n = f.taps;
        for i in 0..(n / 2) {
            assert!(
                (f.h[i] - f.h[n - 1 - i]).abs() < 1e-12,
                "Non-symmetric tap at {}: {} vs {}",
                i,
                f.h[i],
                f.h[n - 1 - i]
            );
        }

        let eval_db = |freq_hz: f64| -> f64 {
            let s_g = f.s as f64;
            let norm = f.ratio * s_g;
            let w = 2.0 * std::f64::consts::PI * freq_hz / (fs_out * s_g);
            let mut re = 0.0;
            let mut im = 0.0;
            for (j, &a) in f.h[..n].iter().enumerate() {
                let ang = w * j as f64;
                re += a * ang.cos();
                im -= a * ang.sin();
            }
            let mag = (re * re + im * im).sqrt() / norm;
            20.0 * mag.max(1e-12).log10()
        };

        let db_1k = eval_db(1000.0);
        let db_20k = eval_db(20000.0);
        let db_nyq = eval_db(22050.0);
        let db_23k = eval_db(23000.0);
        let db_30k = eval_db(30000.0);
        println!(
            "gauss-long (44.1k->176.4k, taps={}): 1kHz={:.4}dB, 20kHz={:.4}dB, 22.05kHz={:.2}dB, 23kHz={:.2}dB, 30kHz={:.2}dB",
            n, db_1k, db_20k, db_nyq, db_23k, db_30k
        );

        assert!(db_1k.abs() < 0.01, "1kHz gain should be ~0dB, got {}", db_1k);
        assert!(db_20k.abs() < 0.1, "20kHz passband should be flat (<0.1dB), got {}", db_20k);
        assert!(db_nyq < -135.0, "Nyquist (22.05kHz) attenuation should be < -135dB, got {}", db_nyq);
        assert!(db_23k < -140.0, "23kHz stopband should be < -140dB, got {}", db_23k);
        assert!(db_30k < -140.0, "30kHz stopband should be < -140dB, got {}", db_30k);
    }

    #[test]
    fn test_gauss_xla_apodizing_frequency_response_and_fft_parity() {
        let src_rate = 44_100.0;
        let fs_out = 176_400.0;
        let f = REGISTRY.build_filter(fs_out, src_rate, "gauss-xla").expect("gauss-xla filter");
        assert!(!f.minimum_phase);
        assert_eq!(f.taps, 16_385);
        assert_eq!(f.lo, -f.hi);
        assert!(f.poly_phases.is_some());

        // Symmetry check (strict linear phase)
        let n = f.taps;
        for i in 0..(n / 2) {
            assert!(
                (f.h[i] - f.h[n - 1 - i]).abs() < 1e-12,
                "Non-symmetric tap at {}: {} vs {}",
                i,
                f.h[i],
                f.h[n - 1 - i]
            );
        }

        let eval_db = |freq_hz: f64| -> f64 {
            let l = n / 2;
            let w = 2.0 * std::f64::consts::PI * freq_hz / fs_out;
            let mut acc = f.h[l];
            for k in 1..=l {
                acc += 2.0 * f.h[l + k] * (w * k as f64).cos();
            }
            let mag = acc.abs() / f.ratio;
            20.0 * mag.max(1e-20).log10()
        };

        let db_1k = eval_db(1_000.0);
        let db_20k = eval_db(20_000.0);
        let db_21k = eval_db(21_000.0);
        let db_21_7k = eval_db(21_700.0);
        let db_nyq = eval_db(22_050.0);
        let db_30k = eval_db(30_000.0);

        // Verify Partitioned FFT engine parity against direct polyphase FIR
        assert_eq!(sinc_long_preset_for_phase("gauss-xla"), Some(SincLongPreset::GaussXla));
        assert_eq!(sinc_long_preset_for_phase("poly-sinc-gauss-xla"), Some(SincLongPreset::GaussXla));
        let t0 = std::time::Instant::now();
        let fft_xla = SincMFftResampler::new_with_preset(fs_out, src_rate, SincLongPreset::GaussXla)
            .expect("gauss-xla fft");
        let build_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(fft_xla.total_taps(), 16_385);

        let in_len = 24_000usize;
        let mut in_l = Vec::with_capacity(in_len);
        let mut in_r = Vec::with_capacity(in_len);
        for i in 0..in_len {
            let t = i as f64 / src_rate;
            in_l.push(0.6 * (2.0 * std::f64::consts::PI * 997.0 * t).sin() + 0.25 * (2.0 * std::f64::consts::PI * 19_000.0 * t).cos());
            in_r.push(-0.5 * (2.0 * std::f64::consts::PI * 3_500.0 * t).sin());
        }
        let start_out = 6_000 * 4;
        let end_out = start_out + 4_000 * 4;
        let tr = std::time::Instant::now();
        let (fft_l, fft_r) = fft_xla.upsample_range_stereo(&in_l, &in_r, start_out, end_out);
        let run_ms = tr.elapsed().as_secs_f64() * 1000.0;
        let (dir_l, dir_r) = fir_upsample_range_stereo(&in_l, &in_r, &f, f.ratio, start_out, end_out);

        let mut max_diff = 0.0f64;
        for i in 0..fft_l.len() {
            max_diff = max_diff
                .max((fft_l[i] - dir_l[i]).abs())
                .max((fft_r[i] - dir_r[i]).abs());
        }

        println!(
            "poly-sinc-gauss-xla (apod): taps4x={}, build={:.2}ms, run={:.2}ms | 1k={:.4}dB, 20k={:.4}dB, 21k={:.4}dB, 21.7k={:.2}dB, 22.05k(Nyq)={:.2}dB, 30k={:.2}dB, fft_parity_max_diff={:.3e}",
            f.taps, build_ms, run_ms, db_1k, db_20k, db_21k, db_21_7k, db_nyq, db_30k, max_diff
        );

        assert!(db_1k.abs() < 0.01, "1kHz flatness < 0.01dB, got {}", db_1k);
        assert!(db_20k.abs() < 0.01, "20kHz flatness < 0.01dB, got {}", db_20k);
        assert!(db_21k.abs() < 0.01, "21kHz flatness < 0.01dB, got {}", db_21k);
        assert!(db_21_7k < -170.0, "21.7kHz apodizing zone must be < -170dB, got {}", db_21_7k);
        assert!(db_nyq < -185.0, "Nyquist 22.05kHz must be < -185dB, got {}", db_nyq);
        assert!(db_30k < -185.0, "30kHz stopband must be < -185dB, got {}", db_30k);
        assert!(max_diff < 1e-11, "FFT vs direct polyphase FIR parity diff too large: {}", max_diff);
    }

    #[test]
    fn test_gauss_hires_lp_response_and_short_ringing() {
        let src_rate = 96_000.0;
        let fs_out = 384_000.0;
        let f = REGISTRY.build_filter(fs_out, src_rate, "gauss-hires-lp").expect("gauss-hires-lp");
        assert!(!f.minimum_phase);
        assert_eq!(f.taps, 769); // 2 * (96 * 4) + 1
        assert!(f.poly_phases.is_some());

        // Symmetry check
        let n = f.taps;
        for i in 0..(n / 2) {
            assert!((f.h[i] - f.h[n - 1 - i]).abs() < 1e-12);
        }

        let eval_db = |freq_hz: f64| -> f64 {
            let l = n / 2;
            let w = 2.0 * std::f64::consts::PI * freq_hz / fs_out;
            let mut acc = f.h[l];
            for k in 1..=l {
                acc += 2.0 * f.h[l + k] * (w * k as f64).cos();
            }
            20.0 * (acc.abs() / f.ratio).max(1e-20).log10()
        };

        let db_1k = eval_db(1_000.0);
        let db_20k = eval_db(20_000.0);
        let db_38k = eval_db(38_000.0);
        let db_nyq = eval_db(48_000.0);
        let db_56k = eval_db(56_000.0);
        println!(
            "gauss-hires-lp (96k->384k, taps={}): 1k={:.4}dB, 20k={:.4}dB, 38k={:.4}dB, 48k(Nyq)={:.2}dB, 56k={:.2}dB",
            n, db_1k, db_20k, db_38k, db_nyq, db_56k
        );

        assert!(db_1k.abs() < 0.005);
        assert!(db_20k.abs() < 0.005);
        assert!(db_38k.abs() < 0.05);
        assert!(db_nyq < -120.0, "96k Nyquist (48kHz) must be < -120dB, got {}", db_nyq);
        assert!(db_56k < -130.0, "56kHz stopband must be < -130dB, got {}", db_56k);
    }

    #[test]
    fn test_convolution_conjugate_symmetry_accuracy() {
        // Multi-partition IR (> CONV_BLOCK_SIZE = 2048): impulse at tap 5 (0.75) and tap 2500 (-0.25)
        let mut ir = vec![0.0f64; 3000];
        ir[5] = 0.75;
        ir[2500] = -0.25;
        let mut eng = ConvolutionEngine::new(48000.0, &ir, &ir).expect("conv engine");

        // Feed unit impulse at sample 0, followed by zeros across 3 blocks (6144 samples)
        let n = 6144;
        let mut in_l = vec![0.0f64; n];
        in_l[0] = 1.0;
        let in_r = in_l.clone();
        let mut out_l = vec![0.0f64; n];
        let mut out_r = vec![0.0f64; n];
        eng.apply_arrays(&in_l, &in_r, &mut out_l, &mut out_r);

        // ConvolutionEngine has 1-block (CONV_BLOCK_SIZE - 1 = 2047) latency before first block drains
        // Find peaks in output matching 0.75 and -0.25 separated by 2495 samples
        let (p1_idx, &p1_val) = out_l
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap())
            .unwrap();
        assert!((p1_val - 0.75).abs() < 1e-10, "Primary IR tap mismatch: {}", p1_val);
        let p2_val = out_l[p1_idx + 2495];
        assert!((p2_val - (-0.25)).abs() < 1e-10, "Second-partition IR tap mismatch: {}", p2_val);
        assert!((out_l[p1_idx + 10]).abs() < 1e-10, "Unexpected ringing: {}", out_l[p1_idx + 10]);
    }

    #[test]
    fn test_dither_gauss_cached_and_highrate_shaping() {
        let mut d44 = StereoPcmDitherer::with_sample_rate(44100.0);
        let mut d192 = StereoPcmDitherer::with_sample_rate(192000.0);
        for i in 0..4096 {
            let s = 0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 44100.0).sin();
            let (gl, gr) = d44.quantize_24bit(s, -s, DitherType::Gauss);
            assert!(gl.abs() <= 8388607 && gr.abs() <= 8388607);
            let (nl, nr) = d192.quantize_24bit(s, -s, DitherType::NoiseShaped);
            assert!(nl.abs() <= 8388607 && nr.abs() <= 8388607);
        }
        assert!(d192.left.err_history[0].is_finite() && d192.left.err_history[0].abs() < 10.0);
    }

    #[test]
    fn test_fir_avx2_fma_and_isp_soft_knee() {
        let f = build_poly_ext2_filter(192000.0, 44100.0);
        let bank = f.poly_phases.as_ref().expect("polyphase bank");
        let entry = &bank.entries[0];
        let x: Vec<f64> = (0..entry.t).map(|i| ((i as f64) * 0.13).sin()).collect();

        let scalar: f64 = x.iter().zip(entry.g.iter()).map(|(a, b)| a * b).sum();
        let simd = polyphase_dot_product(&x, &entry.g);
        assert!(
            (scalar - simd).abs() < 1e-12,
            "AVX2+FMA polyphase mismatch: scalar={}, simd={}",
            scalar,
            simd
        );

        // Verify ISP soft-knee is bit-exact below 0.985 and smoothly saturates overs above 1.0
        assert_eq!(PcmChannelDither::soft_clip_isp(0.95), 0.95);
        assert_eq!(PcmChannelDither::soft_clip_isp(-0.985), -0.985);
        let clipped = PcmChannelDither::soft_clip_isp(1.12);
        assert!(clipped > 0.985 && clipped < 1.0, "ISP over should stay < 1.0, got {}", clipped);
    }

    #[test]
    fn test_asrc_kaiser_sinc_thd_and_flatness() {
        use std::f64::consts::PI;

        let measure_sine_fit = |sig: &[f64], fs_out: f64, freq_hz: f64, step_scale: f64, skip: usize| -> (f64, f64) {
            let end = sig.len().saturating_sub(16);
            let mut s_cc = 0.0;
            let mut s_ss = 0.0;
            let mut s_cs = 0.0;
            let mut s_xc = 0.0;
            let mut s_xs = 0.0;
            for j in skip..end {
                let ph = 2.0 * PI * freq_hz * (j as f64) * step_scale / fs_out;
                let c = ph.cos();
                let s = ph.sin();
                let x = sig[j];
                s_cc += c * c;
                s_ss += s * s;
                s_cs += c * s;
                s_xc += x * c;
                s_xs += x * s;
            }
            let det = s_cc * s_ss - s_cs * s_cs;
            let a = (s_xc * s_ss - s_xs * s_cs) / det;
            let b = (s_xs * s_cc - s_xc * s_cs) / det;
            let amp = (a * a + b * b).sqrt();

            let mut sig_p = 0.0;
            let mut err_p = 0.0;
            for j in skip..end {
                let ph = 2.0 * PI * freq_hz * (j as f64) * step_scale / fs_out;
                let fit = a * ph.cos() + b * ph.sin();
                sig_p += fit * fit;
                let e = sig[j] - fit;
                err_p += e * e;
            }
            let flat_db = 20.0 * (amp / 0.5).log10();
            let snr_db = 10.0 * (sig_p / err_p.max(1e-30)).log10();
            (flat_db, snr_db)
        };

        for freq in [10_000.0_f64, 18_000.0_f64] {
            let mut resampler = StreamingHermiteResampler::new(48_000, 44_100);
            let in_l: Vec<f64> = (0..8192)
                .map(|i| 0.5 * (2.0 * PI * freq * (i as f64) / 48_000.0).sin())
                .collect();
            let mut out_l = Vec::new();
            let mut out_r = Vec::new();
            resampler.process(&in_l, &in_l, &mut out_l, &mut out_r);
            let (flat_db, snr_db) = measure_sine_fit(&out_l, 44_100.0, freq, 1.0, 128);
            println!(
                "Kaiser-Sinc ASRC 48k->44.1k @ {:.0} Hz: flatness={:+.4} dB, SNR/THD+N={:.2} dB",
                freq, flat_db, snr_db
            );
            assert!(
                flat_db.abs() < 0.05,
                "48k->44.1k passband flatness @ {}Hz too large: {} dB",
                freq,
                flat_db
            );
            assert!(
                snr_db > 100.0,
                "48k->44.1k ASRC SNR/THD+N @ {}Hz should be > 100 dB, got {} dB",
                freq,
                snr_db
            );
        }

        // Clock-drift trim (+500 ppm) ASRC @ 10 kHz
        let mut drift = StreamingHermiteResampler::new_drift_compensator(44_100);
        drift.set_step_trim(1.0005);
        let in_l: Vec<f64> = (0..8192)
            .map(|i| 0.5 * (2.0 * PI * 10_000.0 * (i as f64) / 44_100.0).sin())
            .collect();
        let mut out_l = Vec::new();
        let mut out_r = Vec::new();
        drift.process(&in_l, &in_l, &mut out_l, &mut out_r);
        let (flat_db, snr_db) = measure_sine_fit(&out_l, 44_100.0, 10_000.0, 1.0005, 128);
        println!(
            "Kaiser-Sinc Drift ASRC (+500ppm) @ 10 kHz: flatness={:+.4} dB, SNR/THD+N={:.2} dB",
            flat_db, snr_db
        );
        assert!(flat_db.abs() < 0.05, "Drift ASRC flatness mismatch: {} dB", flat_db);
        assert!(snr_db > 105.0, "Drift ASRC SNR should be > 105 dB, got {} dB", snr_db);
    }

    #[test]
    fn test_noise_shaping_audible_band_snr_gain() {
        use rustfft::{num_complex::Complex64, FftPlanner};
        use std::f64::consts::PI;

        let measure_band_noise = |fs: f64, n: usize, dither: DitherType, f_lo: f64, f_hi: f64| -> f64 {
            let k_sig = (1000.0 * (n as f64) / fs).round() as usize;
            let mut ch = PcmChannelDither::with_sample_rate(0x1357_2468_abcd_ef01, 0xfedc_ba98_7654_3211, fs);
            let mut buf = Vec::with_capacity(n);
            for i in 0..n {
                let s = 0.05 * (2.0 * PI * (k_sig as f64) * (i as f64) / (n as f64)).sin();
                let q = ch.quantize_16bit(s, dither) as f64 / 32767.0;
                buf.push(Complex64::new(q, 0.0));
            }
            let mut planner = FftPlanner::new();
            let fft = planner.plan_fft_forward(n);
            fft.process(&mut buf);

            let df = fs / (n as f64);
            let bin_lo = (f_lo / df).ceil() as usize;
            let bin_hi = ((f_hi / df).floor() as usize).min(n / 2 - 1);
            let mut noise_pow = 0.0;
            for k in bin_lo..=bin_hi {
                if k.abs_diff(k_sig) <= 2 {
                    continue;
                }
                noise_pow += buf[k].norm_sqr();
            }
            noise_pow
        };

        let p_tpdf_44 = measure_band_noise(44_100.0, 16_384, DitherType::Tpdf, 1_000.0, 5_000.0);
        let p_ns_44 = measure_band_noise(44_100.0, 16_384, DitherType::NoiseShaped, 1_000.0, 5_000.0);
        let gain_44_db = 10.0 * (p_tpdf_44 / p_ns_44.max(1e-30)).log10();

        let p_tpdf_192 = measure_band_noise(192_000.0, 65_536, DitherType::Tpdf, 20.0, 20_000.0);
        let p_ns_192 = measure_band_noise(192_000.0, 65_536, DitherType::NoiseShaped, 20.0, 20_000.0);
        let gain_192_db = 10.0 * (p_tpdf_192 / p_ns_192.max(1e-30)).log10();

        println!(
            "Noise-shaping SNR gain vs TPDF: 44.1kHz (1-5kHz)={:.2} dB, 192kHz (20Hz-20kHz)={:.2} dB",
            gain_44_db, gain_192_db
        );
        assert!(gain_44_db >= 14.0, "44.1kHz 5th-order NS gain (1-5kHz) should be >= 14 dB, got {:.2} dB", gain_44_db);
        assert!(gain_192_db >= 15.0, "192kHz 3rd-order NS gain (20Hz-20kHz) should be >= 15 dB, got {:.2} dB", gain_192_db);
    }

    #[test]
    fn test_rational_polyphase_exact_48k_to_352k8_stopband() {
        use std::f64::consts::PI;

        let src_rate = 48_000.0_f64;
        let fs_out = 352_800.0_f64;
        let ratio = fs_out / src_rate; // 7.35 = 147 / 20
        let n_in = 8192usize;
        let out_start = (2500.0_f64 * ratio).round() as usize;
        let out_end = (5500.0_f64 * ratio).round() as usize;

        for (name, f) in [
            ("poly-ext2", build_poly_ext2_filter(fs_out, src_rate)),
            ("poly-ext3", build_poly_ext3_filter(fs_out, src_rate)),
        ] {
            for freq in [10_000.0_f64, 20_000.0_f64] {
                let in_sig: Vec<f64> = (0..n_in)
                    .map(|i| 0.5 * (2.0 * PI * freq * (i as f64) / src_rate).sin())
                    .collect();
                let (up_l, _) = fir_upsample_range_stereo(&in_sig, &in_sig, &f, ratio, out_start, out_end);

                let mut s_cc = 0.0;
                let mut s_ss = 0.0;
                let mut s_cs = 0.0;
                let mut s_xc = 0.0;
                let mut s_xs = 0.0;
                for (k, &x) in up_l.iter().enumerate() {
                    let out_idx = out_start + k;
                    let ph = 2.0 * PI * freq * (out_idx as f64) / fs_out;
                    let c = ph.cos();
                    let s = ph.sin();
                    s_cc += c * c;
                    s_ss += s * s;
                    s_cs += c * s;
                    s_xc += x * c;
                    s_xs += x * s;
                }
                let det = s_cc * s_ss - s_cs * s_cs;
                let a = (s_xc * s_ss - s_xs * s_cs) / det;
                let b = (s_xs * s_cc - s_xc * s_cs) / det;
                let amp = (a * a + b * b).sqrt();

                let mut sig_p = 0.0;
                let mut err_p = 0.0;
                for (k, &x) in up_l.iter().enumerate() {
                    let out_idx = out_start + k;
                    let ph = 2.0 * PI * freq * (out_idx as f64) / fs_out;
                    let fit = a * ph.cos() + b * ph.sin();
                    sig_p += fit * fit;
                    let e = x - fit;
                    err_p += e * e;
                }
                let flat_db = 20.0 * (amp / 0.5).log10();
                let snr_db = 10.0 * (sig_p / err_p.max(1e-30)).log10();
                println!(
                    "Exact Rational Polyphase {} 48k->352.8k @ {:.0} Hz: flatness={:+.6} dB, SNR/THD+N={:.2} dB",
                    name, freq, flat_db, snr_db
                );
                assert!(
                    flat_db.abs() < 0.01,
                    "{} 48k->352.8k passband flatness @ {}Hz exceeded 0.01 dB: {}",
                    name,
                    freq,
                    flat_db
                );
                assert!(
                    snr_db > 135.0,
                    "{} 48k->352.8k SNR/THD+N @ {}Hz should be > 135 dB, got {:.2} dB",
                    name,
                    freq,
                    snr_db
                );
            }
        }
    }

    #[test]
    fn test_realtime_hires_96k_192k_to_dsd_and_48k_family() {
        let cfg_44 = RealtimeDspConfig {
            enabled: true,
            target_rate: 352_800,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: "dsd128".to_string(),
            dsd_order: 5,
            dsd_48k: false,
            pcm_bits: 0,
            ..Default::default()
        };
        assert_eq!(RealtimeDspPipeline::compute_rates(96_000, &cfg_44), (352_800, 5_644_800, 4, true));
        assert_eq!(RealtimeDspPipeline::compute_rates(192_000, &cfg_44), (352_800, 5_644_800, 2, true));

        let cfg_48k = RealtimeDspConfig {
            enabled: true,
            target_rate: 384_000,
            filter_name: "gauss".to_string(),
            headroom_db: -3.0,
            dsd_mode: "dsd256".to_string(),
            dsd_order: 5,
            dsd_48k: true,
            pcm_bits: 0,
            ..Default::default()
        };
        assert_eq!(RealtimeDspPipeline::compute_rates(48_000, &cfg_48k), (384_000, 12_288_000, 8, false));
        assert_eq!(RealtimeDspPipeline::compute_rates(96_000, &cfg_48k), (384_000, 12_288_000, 4, false));
        assert_eq!(RealtimeDspPipeline::compute_rates(192_000, &cfg_48k), (384_000, 12_288_000, 2, false));

        let mut dsp = RealtimeDspPipeline::new(96_000, &cfg_48k);
        assert_eq!(dsp.output_rate(), 384_000);
        assert_eq!(dsp.dsd_rate(), 12_288_000);
        let in_l: Vec<f64> = (0..1024)
            .map(|i| 0.4 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 96_000.0).sin())
            .collect();
        let out = dsp.process_to_output(&in_l, &in_l, 1.0);
        assert!(out.len() >= 8192);
        assert_eq!(out.len() % 8192, 0);
    }

    #[test]
    fn test_shibata_psychoacoustic_snr_quantize32_and_true_peak() {
        use rustfft::{num_complex::Complex64, FftPlanner};
        use std::f64::consts::PI;

        let measure_band_noise = |fs: f64, n: usize, dither: DitherType, f_lo: f64, f_hi: f64| -> f64 {
            let k_sig = (1000.0 * (n as f64) / fs).round() as usize;
            let mut ch = PcmChannelDither::with_sample_rate(0x2468_1357_abcd_ef01, 0xfedc_ba98_7654_3211, fs);
            let mut buf = Vec::with_capacity(n);
            for i in 0..n {
                let s = 0.05 * (2.0 * PI * (k_sig as f64) * (i as f64) / (n as f64)).sin();
                let q = ch.quantize_16bit(s, dither) as f64 / 32767.0;
                buf.push(Complex64::new(q, 0.0));
            }
            let mut planner = FftPlanner::new();
            let fft = planner.plan_fft_forward(n);
            fft.process(&mut buf);

            let df = fs / (n as f64);
            let bin_lo = (f_lo / df).ceil() as usize;
            let bin_hi = ((f_hi / df).floor() as usize).min(n / 2 - 1);
            let mut noise_pow = 0.0;
            for k in bin_lo..=bin_hi {
                if k.abs_diff(k_sig) <= 2 {
                    continue;
                }
                noise_pow += buf[k].norm_sqr();
            }
            noise_pow
        };

        let p_tpdf_44 = measure_band_noise(44_100.0, 16_384, DitherType::Tpdf, 1_000.0, 5_000.0);
        let p_shibata_44 = measure_band_noise(44_100.0, 16_384, DitherType::Shibata, 1_000.0, 5_000.0);
        let gain_44_db = 10.0 * (p_tpdf_44 / p_shibata_44.max(1e-30)).log10();
        assert!(
            gain_44_db > 12.0,
            "Shibata 44.1kHz audible-band gain vs TPDF should be > 12 dB, got {:.2} dB",
            gain_44_db
        );

        let p_tpdf_192 = measure_band_noise(192_000.0, 65_536, DitherType::Tpdf, 20.0, 20_000.0);
        let p_shibata_192 = measure_band_noise(192_000.0, 65_536, DitherType::Shibata, 20.0, 20_000.0);
        let gain_192_db = 10.0 * (p_tpdf_192 / p_shibata_192.max(1e-30)).log10();
        assert!(
            gain_192_db > 15.0,
            "Shibata 192kHz audible-band gain vs TPDF should be > 15 dB, got {:.2} dB",
            gain_192_db
        );

        let mut st = StereoPcmDitherer::with_sample_rate(192_000.0);
        let (ql, qr) = st.quantize_32bit(0.5, -0.5, DitherType::Shibata);
        assert!((ql as i64 - 1_073_741_824).abs() <= 4);
        assert!((qr as i64 + 1_073_741_824).abs() <= 4);

        // Inter-sample peak test: [-0.95, 0.95, 0.95, -0.95] peaks above 1.0 between middle samples
        let isp_l = vec![-0.95, 0.95, 0.95, -0.95];
        let isp_r = vec![0.0; 4];
        let tp = estimate_stereo_true_peak_4x(&isp_l, &isp_r);
        assert!(tp > 1.15, "4x True-Peak should catch ISP > 1.15, got {}", tp);
    }
}
