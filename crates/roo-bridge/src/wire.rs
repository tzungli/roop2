//! UDP packets of the Roo Bridge protocol, version 1. The byte layout is written down in PROTOCOL.md.

pub const PORT: u16 = 39850;
pub const VERSION: u8 = 1;
pub const HEADER: usize = 24;
pub const TRAILER: usize = 4;
/// IP and UDP headers.
pub const IP_OVERHEAD: usize = 28;

pub const DISCOVER: u8 = 0x01;
pub const ANNOUNCE: u8 = 0x02;
/// Asks whether a packet of this size arrives in one piece.
pub const PROBE: u8 = 0x03;
pub const PROBE_ANSWER: u8 = 0x04;
pub const AUDIO: u8 = 0x10;
pub const STATUS: u8 = 0x11;
/// Optional v1 backward-compatible XOR Forward Error Correction parity packet (`features: ["fec"]`).
pub const FEC: u8 = 0x12;
pub const FEC_GROUP_DEFAULT: u8 = 8;

/// The packet was sent before.
pub const FLAG_RESENT: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub kind: u8,
    pub stream: u32,
    /// Audio: the frame the payload begins with.
    pub offset: u64,
    pub seq: u32,
    pub flags: u16,
}

/// CRC-32 (IEEE 802.3, same as Ethernet and zip), hardware-accelerated via `crc32fast`
/// (PCLMULQDQ on x86_64, ARMv8 CRC instructions on aarch64) for lower CPU & cache jitter.
#[inline]
pub fn crc32(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

pub fn encode(h: &Header, payload: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.extend_from_slice(b"RB");
    out.push(VERSION);
    out.push(h.kind);
    out.extend_from_slice(&h.stream.to_be_bytes());
    out.extend_from_slice(&h.offset.to_be_bytes());
    out.extend_from_slice(&h.seq.to_be_bytes());
    out.extend_from_slice(&h.flags.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    out.extend_from_slice(payload);
    out.extend_from_slice(&crc32(out).to_be_bytes());
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// `None` for anything that is not an intact packet of a version this program knows.
pub fn decode(p: &[u8]) -> Option<(Header, &[u8])> {
    if p.len() < HEADER + TRAILER || &p[..2] != b"RB" || p[2] != VERSION {
        return None;
    }
    let len = u16::from_be_bytes([p[22], p[23]]) as usize;
    let end = HEADER + len;
    // Ethernet fills short frames up, so more may follow
    if p.len() < end + TRAILER || crc32(&p[..end]) != be32(&p[end..]) {
        return None;
    }
    let h = Header {
        kind: p[3],
        stream: be32(&p[4..]),
        offset: (be32(&p[8..]) as u64) << 32 | be32(&p[12..]) as u64,
        seq: be32(&p[16..]),
        flags: u16::from_be_bytes([p[20], p[21]]),
    };
    Some((h, &p[HEADER..end]))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum State {
    #[default]
    Idle = 0,
    Buffering = 1,
    Playing = 2,
    Paused = 3,
    Ended = 4,
}

/// The payload of a STATUS packet. All positions are frames of the stream.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Status {
    pub state: State,
    /// Heard by now, as far as the DAC driver knows.
    pub played: u64,
    /// Clock of the receiver when `played` was read, in microseconds.
    pub played_at_us: u64,
    /// Clock of the receiver when the packet was sent.
    pub now_us: u64,
    /// Everything before this frame has arrived.
    pub contiguous: u64,
    pub underruns: u32,
    /// First frame and number of frames of what is missing.
    pub missing: Vec<(u64, u32)>,
}

impl Status {
    /// Later versions may append to the payload.
    pub fn decode(p: &[u8]) -> Option<Self> {
        let count = *p.get(1)? as usize;
        if p.len() < 40 + count * 12 {
            return None;
        }
        let u64_at = |i: usize| (be32(&p[i..]) as u64) << 32 | be32(&p[i + 4..]) as u64;
        Some(Self {
            state: match p[0] {
                1 => State::Buffering,
                2 => State::Playing,
                3 => State::Paused,
                4 => State::Ended,
                _ => State::Idle,
            },
            underruns: be32(&p[4..]),
            played: u64_at(8),
            played_at_us: u64_at(16),
            now_us: u64_at(24),
            contiguous: u64_at(32),
            missing: (0..count).map(|i| (u64_at(40 + i * 12), be32(&p[48 + i * 12..]))).collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_survive_and_damage_is_noticed() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        let h = Header { kind: AUDIO, stream: 7, offset: 0x1_0000_0002, seq: 9, flags: FLAG_RESENT };
        let mut p = Vec::new();
        encode(&h, &[1, 2, 3, 4, 5], &mut p);
        assert_eq!(decode(&p), Some((h, &[1u8, 2, 3, 4, 5][..])));
        for i in 0..p.len() {
            let mut bad = p.clone();
            bad[i] ^= 0x10;
            assert_eq!(decode(&bad), None, "byte {i}");
        }
        assert_eq!(decode(&p[..p.len() - 1]), None);
    }
}
