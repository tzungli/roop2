//! Waiting for an exact moment.

use std::time::{Duration, Instant};

/// Waits shorter than this are spent spinning, because the system may wake a thread late.
#[cfg(windows)]
const SPIN: Duration = Duration::from_micros(1200);
#[cfg(not(windows))]
const SPIN: Duration = Duration::from_micros(200);

pub struct Waiter {
    #[cfg(windows)]
    timer: Option<windows::Win32::Foundation::HANDLE>,
}

impl Waiter {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            use windows::Win32::System::Threading::{CreateWaitableTimerExW, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS};
            // Windows 10 1803 and later. Without it `sleep` is used, which is coarser.
            let timer = unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) }.ok();
            Self { timer }
        }
        #[cfg(not(windows))]
        Self {}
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

    /// `precise` keeps the processor busy for the last part.
    pub fn wait_until(&self, moment: Instant, precise: bool) {
        let left = moment.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        if !precise {
            self.sleep(left);
            return;
        }
        if left > SPIN {
            self.sleep(left - SPIN);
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
