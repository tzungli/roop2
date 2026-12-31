//! Waiting for an exact moment and low-jitter UDP socket tuning.

use std::cell::Cell;
use std::time::{Duration, Instant};

/// Adaptive spin bounds: keeps microsecond pacing accuracy without burning a full CPU core
/// when `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` wakes cleanly on Windows.
#[cfg(windows)]
const SPIN_MIN_US: u64 = 250;
#[cfg(windows)]
const SPIN_INIT_US: u64 = 450;
#[cfg(windows)]
const SPIN_MAX_US: u64 = 1200;

#[cfg(not(windows))]
const SPIN_MIN_US: u64 = 120;
#[cfg(not(windows))]
const SPIN_INIT_US: u64 = 200;
#[cfg(not(windows))]
const SPIN_MAX_US: u64 = 400;

pub struct Waiter {
    #[cfg(windows)]
    timer: Option<windows::Win32::Foundation::HANDLE>,
    spin_us: Cell<u64>,
}

impl Waiter {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            use windows::Win32::System::Threading::{CreateWaitableTimerExW, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS};
            // Windows 10 1803 and later. Without it `sleep` is used, which is coarser.
            let timer = unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) }.ok();
            let init = if timer.is_some() { SPIN_INIT_US } else { SPIN_MAX_US };
            Self { timer, spin_us: Cell::new(init) }
        }
        #[cfg(not(windows))]
        Self { spin_us: Cell::new(SPIN_INIT_US) }
    }

    pub fn sleep(&self, time: Duration) {
        #[cfg(windows)]
        if let Some(timer) = self.timer {
            use windows::Win32::System::Threading::{SetWaitableTimer, WaitForSingleObject, INFINITE};
            let due = -((time.as_nanos() / 100).max(1) as i64);
            unsafe {
                if SetWaitableTimer(timer, &due, 0, None, None, false).is_ok() {
                    WaitForSingleObject(timer, INFINITE);
                    return;
                }
            }
        }
        std::thread::sleep(time);
    }

    /// `precise` keeps the processor busy only for the adaptive residual margin.
    pub fn wait_until(&self, moment: Instant, precise: bool) {
        let now = Instant::now();
        let left = moment.saturating_duration_since(now);
        if left.is_zero() {
            return;
        }
        if !precise {
            self.sleep(left);
            return;
        }
        let spin = Duration::from_micros(self.spin_us.get());
        if left > spin {
            let ask = left - spin;
            let before = Instant::now();
            self.sleep(ask);
            let actual = before.elapsed();
            let cur = self.spin_us.get();
            if actual > ask {
                let over_us = (actual - ask).as_micros() as u64;
                if over_us + 80 > cur {
                    self.spin_us.set((over_us + 120).min(SPIN_MAX_US));
                } else if cur > SPIN_MIN_US {
                    self.spin_us.set(cur.saturating_sub(2).max(SPIN_MIN_US));
                }
            } else if cur > SPIN_MIN_US {
                self.spin_us.set(cur.saturating_sub(2).max(SPIN_MIN_US));
            }
        }
        while Instant::now() < moment {
            std::hint::spin_loop();
        }
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(t) = self.timer.take() {
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(t) };
        }
    }
}

/// A packet that is too large shall get lost instead of being cut into pieces.
pub fn forbid_fragments(socket: &std::net::UdpSocket) {
    #[cfg(windows)]
    unsafe {
        use std::os::windows::io::AsRawSocket;
        use windows::Win32::Networking::WinSock::{setsockopt, IPPROTO_IP, IP_DONTFRAGMENT, SOCKET};
        setsockopt(SOCKET(socket.as_raw_socket() as usize), IPPROTO_IP.0, IP_DONTFRAGMENT, Some(&1u32.to_ne_bytes()));
    }
    #[cfg(not(windows))]
    let _ = socket;
}

/// Tune UDP audio socket for low-jitter LAN/Wi-Fi delivery:
/// - `IP_DONTFRAGMENT`: prevent silent IP fragmentation
/// - `IP_TOS` = `0xB8` (DSCP EF 46): switch & Wi-Fi WMM Voice priority queueing
/// - `SO_SNDBUF` = 2 MiB: prevent kernel TX queue drops during DSD512 bursts or resends
pub fn tune_udp_socket(socket: &std::net::UdpSocket) {
    forbid_fragments(socket);
    #[cfg(windows)]
    unsafe {
        use std::os::windows::io::AsRawSocket;
        use windows::Win32::Networking::WinSock::{
            setsockopt, IPPROTO_IP, IP_TOS, SOCKET, SOL_SOCKET, SO_SNDBUF,
        };
        let raw = SOCKET(socket.as_raw_socket() as usize);
        let dscp_ef: u32 = 0xB8; // DSCP EF (46 << 2)
        let _ = setsockopt(raw, IPPROTO_IP.0, IP_TOS, Some(&dscp_ef.to_ne_bytes()));
        let sndbuf: i32 = 2 << 20;
        let _ = setsockopt(raw, SOL_SOCKET, SO_SNDBUF, Some(&sndbuf.to_ne_bytes()));
    }
}

/// For the sending thread. `cpu` below zero lets the system choose.
pub fn raise_priority() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadInformation, SetThreadPriority, ThreadPowerThrottling, THREAD_POWER_THROTTLING_CURRENT_VERSION,
            THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_TIME_CRITICAL,
        };
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
        // Windows slows programs down to save power, for example when their window is minimized
        let full_speed = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let _ = SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            (&full_speed as *const THREAD_POWER_THROTTLING_STATE).cast(),
            std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

pub fn use_cpu(cpu: i32) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, GetProcessAffinityMask, SetThreadAffinityMask};
        let (mut allowed, mut system) = (0usize, 0usize);
        if GetProcessAffinityMask(GetCurrentProcess(), &mut allowed, &mut system).is_err() || allowed == 0 {
            return;
        }
        let one = if (0..usize::BITS as i32).contains(&cpu) { 1usize << cpu } else { 0 };
        SetThreadAffinityMask(GetCurrentThread(), if one & allowed != 0 { one } else { allowed });
    }
    #[cfg(not(windows))]
    let _ = cpu;
}
