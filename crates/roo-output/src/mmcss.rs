use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// 64-byte cache-line padded wrapper to prevent L1 False Sharing between
/// concurrent SPSC producer (`write_pos`) and consumer (`read_pos`) threads.
#[repr(align(64))]
struct CachePadded<T>(T);

/// Windows MMCSS ("Pro Audio") real-time thread scheduler guard.
/// Enters high-priority multimedia scheduling, enables 1 ms OS timer resolution,
/// and disables Windows EcoQoS power throttling so ASIO/WASAPI audio threads resist
/// preemption and CPU-frequency/E-core jitter.
pub struct MmcssGuard {
    #[cfg(target_os = "windows")]
    handle: *mut core::ffi::c_void,
    #[cfg(target_os = "windows")]
    timer_acquired: bool,
}

#[cfg(target_os = "windows")]
unsafe impl Send for MmcssGuard {}

#[cfg(target_os = "windows")]
mod win_avrt {
    use core::ffi::c_void;

    #[repr(C)]
    pub struct ProcessPowerThrottlingState {
        pub version: u32,
        pub control_mask: u32,
        pub state_mask: u32,
    }

    #[link(name = "avrt")]
    extern "system" {
        pub fn AvSetMmThreadCharacteristicsW(
            task_name: *const u16,
            task_index: *mut u32,
        ) -> *mut c_void;
        pub fn AvSetMmThreadPriority(avrt_handle: *mut c_void, priority: i32) -> i32;
        pub fn AvRevertMmThreadCharacteristics(avrt_handle: *mut c_void) -> i32;
    }

    #[link(name = "winmm")]
    extern "system" {
        pub fn timeBeginPeriod(u_period: u32) -> u32;
        pub fn timeEndPeriod(u_period: u32) -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn VirtualLock(lp_address: *const c_void, dw_size: usize) -> i32;
        pub fn VirtualUnlock(lp_address: *const c_void, dw_size: usize) -> i32;
        pub fn GetCurrentProcess() -> *mut c_void;
        pub fn GetCurrentThread() -> *mut c_void;
        pub fn GetProcessAffinityMask(
            h_process: *mut c_void,
            lp_process_affinity_mask: *mut usize,
            lp_system_affinity_mask: *mut usize,
        ) -> i32;
        pub fn SetThreadAffinityMask(
            h_thread: *mut c_void,
            dw_thread_affinity_mask: usize,
        ) -> usize;
        pub fn SetProcessInformation(
            h_process: *mut c_void,
            process_information_class: i32,
            process_information: *const c_void,
            process_information_size: u32,
        ) -> i32;
    }
}

#[cfg(target_os = "windows")]
static ACTIVE_TIMER_REFS: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_os = "windows")]
static DISABLE_ECO_QOS_ONCE: std::sync::Once = std::sync::Once::new();

#[cfg(target_os = "windows")]
fn disable_process_eco_qos_once() {
    DISABLE_ECO_QOS_ONCE.call_once(|| {
        const PROCESS_POWER_THROTTLING: i32 = 4;
        const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
        const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;
        let state = win_avrt::ProcessPowerThrottlingState {
            version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            state_mask: 0,
        };
        unsafe {
            let _ = win_avrt::SetProcessInformation(
                win_avrt::GetCurrentProcess(),
                PROCESS_POWER_THROTTLING,
                &state as *const _ as *const core::ffi::c_void,
                core::mem::size_of::<win_avrt::ProcessPowerThrottlingState>() as u32,
            );
        }
    });
}

impl MmcssGuard {
    /// Promote the current OS thread to Windows MMCSS "Pro Audio" with critical priority,
    /// request 1 ms timer resolution, and disable process EcoQoS throttling.
    /// Automatically reverts on Drop. No-op on non-Windows targets.
    pub fn enter_pro_audio() -> Self {
        #[cfg(target_os = "windows")]
        {
            disable_process_eco_qos_once();
            let prev = ACTIVE_TIMER_REFS.fetch_add(1, Ordering::AcqRel);
            if prev == 0 {
                unsafe {
                    let _ = win_avrt::timeBeginPeriod(1);
                }
            }
            const TASK_NAME: [u16; 10] = [
                b'P' as u16,
                b'r' as u16,
                b'o' as u16,
                b' ' as u16,
                b'A' as u16,
                b'u' as u16,
                b'd' as u16,
                b'i' as u16,
                b'o' as u16,
                0,
            ];
            const AVRT_PRIORITY_CRITICAL: i32 = 2;
            let mut task_index: u32 = 0;
            let handle = unsafe {
                let h = win_avrt::AvSetMmThreadCharacteristicsW(TASK_NAME.as_ptr(), &mut task_index);
                if !h.is_null() {
                    let _ = win_avrt::AvSetMmThreadPriority(h, AVRT_PRIORITY_CRITICAL);
                }
                h
            };
            Self {
                handle,
                timer_acquired: true,
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            Self {}
        }
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        {
            if !self.handle.is_null() {
                unsafe {
                    let _ = win_avrt::AvRevertMmThreadCharacteristics(self.handle);
                }
                self.handle = core::ptr::null_mut();
            }
            if self.timer_acquired {
                self.timer_acquired = false;
                if ACTIVE_TIMER_REFS.fetch_sub(1, Ordering::AcqRel) == 1 {
                    unsafe {
                        let _ = win_avrt::timeEndPeriod(1);
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "windows")]
std::thread_local! {
    static TLS_PRO_AUDIO_MMCSS: std::cell::RefCell<Option<MmcssGuard>> = const { std::cell::RefCell::new(None) };
}

/// Pin the calling real-time audio/reader thread off Core 0 (which handles OS DPCs and
/// hardware interrupts) onto a distinct non-Core-0 even-indexed physical core when ≥ 4 logical
/// cores are present in the process affinity mask. `prefer_slot` separates concurrent threads
/// (`0` = audio callback/render, `1` = stream reader). No-op returning `false` on non-Windows.
pub fn pin_current_thread_off_core0(prefer_slot: usize) -> bool {
    #[cfg(target_os = "windows")]
    {
        unsafe {
            let mut proc_mask: usize = 0;
            let mut sys_mask: usize = 0;
            if win_avrt::GetProcessAffinityMask(
                win_avrt::GetCurrentProcess(),
                &mut proc_mask,
                &mut sys_mask,
            ) == 0
            {
                return false;
            }
            let total_cores = proc_mask.count_ones() as usize;
            if total_cores < 4 {
                return false;
            }
            let mut even_cores: Vec<usize> = Vec::with_capacity(total_cores);
            let mut fallback_cores: Vec<usize> = Vec::with_capacity(total_cores);
            for bit in 1..(usize::BITS as usize) {
                if (proc_mask & (1usize << bit)) != 0 {
                    if bit % 2 == 0 {
                        even_cores.push(bit);
                    }
                    fallback_cores.push(bit);
                }
            }
            let chosen = if !even_cores.is_empty() {
                even_cores[prefer_slot % even_cores.len()]
            } else if !fallback_cores.is_empty() {
                fallback_cores[prefer_slot % fallback_cores.len()]
            } else {
                return false;
            };
            win_avrt::SetThreadAffinityMask(win_avrt::GetCurrentThread(), 1usize << chosen) != 0
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = prefer_slot;
        false
    }
}

/// Idempotently promote an external OS thread (such as a driver-owned ASIO callback thread)
/// to Windows MMCSS "Pro Audio" once and retain the guard for that thread's lifetime.
#[inline]
pub fn ensure_current_thread_pro_audio() {
    #[cfg(target_os = "windows")]
    {
        TLS_PRO_AUDIO_MMCSS.with(|slot| {
            if let Ok(mut guard_opt) = slot.try_borrow_mut() {
                if guard_opt.is_none() {
                    *guard_opt = Some(MmcssGuard::enter_pro_audio());
                }
            }
        });
    }
}

/// Wait-free Single-Producer Single-Consumer (SPSC) byte ring buffer for real-time audio callbacks.
///
/// Safety invariants:
/// - Only the producer thread calls `push_slice`, `request_flush`, and `set_eof`.
/// - Only the consumer thread calls `pop_aligned` (and handles pending flushes inside it).
/// - Zero locks, zero condvars, zero allocations on the hot callback path.
pub struct LockFreeByteRing {
    buf: UnsafeCell<Box<[u8]>>,
    cap: usize,
    mask: usize,
    #[cfg(target_os = "windows")]
    locked: bool,
    write_pos: CachePadded<AtomicUsize>,
    read_pos: CachePadded<AtomicUsize>,
    eof: AtomicBool,
    flush_requested: AtomicBool,
}

unsafe impl Sync for LockFreeByteRing {}
unsafe impl Send for LockFreeByteRing {}

impl Drop for LockFreeByteRing {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        if self.locked {
            unsafe {
                let ptr = (*self.buf.get()).as_ptr() as *const core::ffi::c_void;
                let _ = win_avrt::VirtualUnlock(ptr, self.cap);
            }
        }
    }
}

impl LockFreeByteRing {
    /// Allocate a ring buffer whose byte capacity is rounded up to a power of two (minimum 64 KiB)
    /// and best-effort lock its backing pages in physical RAM (`VirtualLock`) on Windows.
    pub fn new(min_capacity: usize) -> Self {
        let cap = min_capacity.max(64 * 1024).next_power_of_two();
        let slice = vec![0u8; cap].into_boxed_slice();
        #[cfg(target_os = "windows")]
        let locked = unsafe {
            win_avrt::VirtualLock(slice.as_ptr() as *const core::ffi::c_void, cap) != 0
        };
        Self {
            buf: UnsafeCell::new(slice),
            cap,
            mask: cap - 1,
            #[cfg(target_os = "windows")]
            locked,
            write_pos: CachePadded(AtomicUsize::new(0)),
            read_pos: CachePadded(AtomicUsize::new(0)),
            eof: AtomicBool::new(false),
            flush_requested: AtomicBool::new(false),
        }
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.cap
    }

    #[inline]
    pub fn available_read(&self) -> usize {
        let w = self.write_pos.0.load(Ordering::Acquire);
        let r = self.read_pos.0.load(Ordering::Acquire);
        w.wrapping_sub(r)
    }

    #[inline]
    pub fn available_write(&self) -> usize {
        self.cap.saturating_sub(self.available_read())
    }

    #[inline]
    pub fn is_eof(&self) -> bool {
        self.eof.load(Ordering::Acquire)
    }

    /// Called by the producer thread when switching or starting EOF.
    #[inline]
    pub fn set_eof(&self, eof: bool) {
        self.eof.store(eof, Ordering::Release);
    }

    /// Producer asks the consumer callback to discard buffered bytes on its next tick.
    #[inline]
    pub fn request_flush(&self) {
        self.eof.store(false, Ordering::Release);
        self.flush_requested.store(true, Ordering::Release);
    }

    #[inline]
    pub fn is_flush_pending(&self) -> bool {
        self.flush_requested.load(Ordering::Acquire)
    }

    /// Producer-only push; returns number of bytes written (`<= src.len()`).
    pub fn push_slice(&self, src: &[u8]) -> usize {
        if src.is_empty() || self.flush_requested.load(Ordering::Acquire) {
            return 0;
        }
        let w = self.write_pos.0.load(Ordering::Relaxed);
        let r = self.read_pos.0.load(Ordering::Acquire);
        let free = self.cap.saturating_sub(w.wrapping_sub(r));
        let count = src.len().min(free);
        if count == 0 {
            return 0;
        }

        let start = w & self.mask;
        let first = count.min(self.cap - start);
        let second = count - first;

        unsafe {
            let ptr = (*self.buf.get()).as_mut_ptr();
            std::ptr::copy_nonoverlapping(src.as_ptr(), ptr.add(start), first);
            if second > 0 {
                std::ptr::copy_nonoverlapping(src.as_ptr().add(first), ptr, second);
            }
        }

        self.write_pos.0.store(w.wrapping_add(count), Ordering::Release);
        count
    }

    /// Zero-copy consumer-only lock-free aligned read passing wrap-around ring slices `(s1, s2)`
    /// directly to `f` (`s1.len() + s2.len()` is always a multiple of `align` and `<= max_bytes`).
    /// Returns `(bytes_read, is_eof_drained)`.
    pub fn pop_slices_aligned<F>(&self, align: usize, max_bytes: usize, f: F) -> (usize, bool)
    where
        F: FnOnce(&[u8], &[u8]),
    {
        if self.flush_requested.load(Ordering::Acquire) {
            let w = self.write_pos.0.load(Ordering::Acquire);
            self.read_pos.0.store(w, Ordering::Release);
            self.flush_requested.store(false, Ordering::Release);
            f(&[], &[]);
            return (0, false);
        }

        let w = self.write_pos.0.load(Ordering::Acquire);
        let r = self.read_pos.0.load(Ordering::Relaxed);
        let avail = w.wrapping_sub(r);
        let aligned_avail = if align > 1 {
            (avail / align) * align
        } else {
            avail
        };
        let aligned_want = if align > 1 {
            (max_bytes / align) * align
        } else {
            max_bytes
        };
        let to_read = aligned_avail.min(aligned_want);

        if to_read > 0 {
            let start = r & self.mask;
            let first = to_read.min(self.cap - start);
            let second = to_read - first;

            unsafe {
                let slice = &*self.buf.get();
                let s1 = &slice[start..start + first];
                let s2 = if second > 0 { &slice[..second] } else { &[] };
                f(s1, s2);
            }

            self.read_pos.0.store(r.wrapping_add(to_read), Ordering::Release);
        } else {
            f(&[], &[]);
        }

        let remaining = avail - to_read;
        let eof_drained = self.eof.load(Ordering::Acquire) && remaining < align.max(1);
        (to_read, eof_drained)
    }

    /// Consumer-only lock-free aligned read into `dst`.
    /// Returns `(bytes_read, is_eof_drained)` where `bytes_read` is always a multiple of `align`.
    pub fn pop_aligned(&self, align: usize, dst: &mut [u8]) -> (usize, bool) {
        self.pop_slices_aligned(align, dst.len(), |s1, s2| {
            if !s1.is_empty() {
                dst[..s1.len()].copy_from_slice(s1);
            }
            if !s2.is_empty() {
                dst[s1.len()..s1.len() + s2.len()].copy_from_slice(s2);
            }
        })
    }

    /// Consumer acknowledges flush without consuming audio (e.g. while paused/stopped).
    #[inline]
    pub fn ack_flush_if_pending(&self) {
        if self.flush_requested.load(Ordering::Acquire) {
            let w = self.write_pos.0.load(Ordering::Acquire);
            self.read_pos.0.store(w, Ordering::Release);
            self.flush_requested.store(false, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn test_lock_free_ring_wrap_and_alignment() {
        let ring = LockFreeByteRing::new(64 * 1024);
        assert_eq!(ring.capacity(), 65536);

        let chunk: Vec<u8> = (0..10_003).map(|i| (i & 0xFF) as u8).collect();
        assert_eq!(ring.push_slice(&chunk), chunk.len());

        let mut out = vec![0u8; 6000];
        let (n1, eof1) = ring.pop_aligned(6, &mut out);
        assert_eq!(n1, 6000);
        assert!(!eof1);
        assert_eq!(&out[..n1], &chunk[..6000]);

        let (n2, _) = ring.pop_aligned(6, &mut out);
        assert_eq!(n2, 4002); // 10003 - 6000 = 4003 -> aligned to 6 = 4002 (1 byte left)
        assert_eq!(&out[..n2], &chunk[6000..10002]);
        assert_eq!(ring.available_read(), 1);
    }

    #[test]
    fn test_lock_free_ring_concurrent_spsc_integrity() {
        let ring = Arc::new(LockFreeByteRing::new(64 * 1024));
        let p_ring = Arc::clone(&ring);
        const TOTAL_WORDS: usize = 250_000;

        let producer = thread::spawn(move || {
            let mut idx = 0usize;
            let mut batch = [0u8; 4096];
            while idx < TOTAL_WORDS {
                let words = (TOTAL_WORDS - idx).min(1024);
                for i in 0..words {
                    let bytes = ((idx + i) as u32).to_le_bytes();
                    batch[i * 4..i * 4 + 4].copy_from_slice(&bytes);
                }
                let slice = &batch[..words * 4];
                let mut off = 0;
                while off < slice.len() {
                    let pushed = p_ring.push_slice(&slice[off..]);
                    if pushed == 0 {
                        thread::yield_now();
                    } else {
                        off += pushed;
                    }
                }
                idx += words;
            }
            p_ring.set_eof(true);
        });

        let mut expected = 0usize;
        let mut rbuf = [0u8; 2048];
        loop {
            let (n, eof_done) = ring.pop_aligned(4, &mut rbuf);
            for chunk in rbuf[..n].chunks_exact(4) {
                let val = u32::from_le_bytes(chunk.try_into().unwrap()) as usize;
                assert_eq!(val, expected);
                expected += 1;
            }
            if n == 0 && eof_done {
                break;
            }
            if n == 0 {
                thread::yield_now();
            }
        }
        producer.join().unwrap();
        assert_eq!(expected, TOTAL_WORDS);
    }

    #[test]
    fn test_cache_padded_alignment_and_zero_copy_pop_slices_wraparound() {
        assert!(std::mem::align_of::<CachePadded<AtomicUsize>>() >= 64);

        let ring = LockFreeByteRing::new(64 * 1024);
        let cap = ring.capacity();
        // Advance write/read cursor close to wrap-around boundary
        let pre = vec![0x11u8; cap - 9];
        assert_eq!(ring.push_slice(&pre), pre.len());
        let mut sink = vec![0u8; cap - 9];
        let (drained, _) = ring.pop_aligned(1, &mut sink);
        assert_eq!(drained, pre.len());

        // Now push 24 bytes (4 frames of 6 bytes), spanning 9 bytes at tail + 15 bytes at head
        let payload: Vec<u8> = (1..=24).collect();
        assert_eq!(ring.push_slice(&payload), 24);

        let mut got = Vec::new();
        let mut saw_split = false;
        let (n, eof) = ring.pop_slices_aligned(6, 24, |s1, s2| {
            assert_eq!(s1.len(), 9);
            assert_eq!(s2.len(), 15);
            saw_split = true;
            got.extend_from_slice(s1);
            got.extend_from_slice(s2);
        });
        assert!(saw_split);
        assert_eq!(n, 24);
        assert!(!eof);
        assert_eq!(got, payload);
    }
}
