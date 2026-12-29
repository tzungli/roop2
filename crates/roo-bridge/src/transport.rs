//! How to send, as set on the web page of the receiver.

use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pacing {
    /// One full packet at a time, evenly spread.
    Auto,
    /// A group of packets every `interval_us`.
    Fixed,
    /// Like `Fixed`, with a different interval each time.
    Random,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Timing {
    Precise,
    Light,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Transport {
    pub pacing: Pacing,
    /// When true (with `Pacing::Fixed`), caps each cycle to at most one micro-packet sized to
    /// `interval_us` (Diretta-style Cycle Time noise-frequency tuning).
    pub single_packet: bool,
    pub interval_us: u32,
    pub interval_min_us: u32,
    pub limit_us: u32,
    pub mtu: u16,
    pub buffer_ms: u32,
    pub info_us: u32,
    pub start_delay_ms: u32,
    pub timing: Timing,
    pub sender_cpu: i32,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            pacing: Pacing::Auto,
            single_packet: false,
            interval_us: 1000,
            interval_min_us: 300,
            limit_us: 200,
            mtu: 1500,
            buffer_ms: 500,
            info_us: 20_000,
            start_delay_ms: 0,
            timing: Timing::Precise,
            sender_cpu: -1,
        }
    }
}

impl Transport {
    /// The receiver is another device, so nothing it says is taken without a limit.
    pub fn checked(mut self) -> Self {
        self.interval_us = self.interval_us.clamp(50, 100_000);
        self.interval_min_us = self.interval_min_us.clamp(50, self.interval_us);
        self.limit_us = self.limit_us.clamp(50, 10_000);
        self.mtu = self.mtu.clamp(128, 9000);
        self.buffer_ms = self.buffer_ms.clamp(50, 4000);
        self.info_us = self.info_us.clamp(2000, 500_000);
        self.start_delay_ms = self.start_delay_ms.min(5000);
        self
    }

    pub fn payload(&self) -> usize {
        self.mtu as usize - crate::wire::IP_OVERHEAD - crate::wire::HEADER - crate::wire::TRAILER
    }
}
