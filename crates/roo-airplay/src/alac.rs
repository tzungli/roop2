//! Lossless Uncompressed (Verbatim) ALAC frame encoder for AirPlay / RAOP.
//! Every AirPlay 1 & AirPlay 2 RAOP receiver supports `AppleLossless` (`cn=1`).
//! Encoding stereo 16-bit PCM in ALAC verbatim mode (`isNotCompressed = 1`)
//! produces bit-perfect lossless audio with zero external encoder dependencies.

pub const RAOP_FRAMES_PER_PACKET: usize = 352;
pub const RAOP_SAMPLE_RATE: u32 = 44100;

/// Encode up to 352 stereo `i16` PCM frames into a valid lossless ALAC verbatim packet,
/// writing directly into `out` using byte-shifted packing (zero bit-by-bit loop).
pub fn encode_alac_verbatim_stereo_into(left: &[i16], right: &[i16], out: &mut Vec<u8>) {
    let n = left.len().min(right.len()).min(RAOP_FRAMES_PER_PACKET);
    let has_size = n != RAOP_FRAMES_PER_PACKET;
    out.clear();
    out.reserve(n * 4 + 8);

    // ALAC Channel Pair Element (CPE) 23-bit header:
    //   bits  0..3 : 001 (ID_CPE)
    //   bits  3..7 : 0000 (instance tag)
    //   bits  7..19: 0..0 (unused)
    //   bit  19    : hasSize
    //   bits 20..22: 00 (unusedBytes)
    //   bit  22    : 1 (isNotCompressed = verbatim 16-bit big-endian PCM)
    out.push(0x20);
    out.push(0x00);

    let mut carry: u8 = if has_size {
        let sz = (n as u32).to_be_bytes();
        out.push(0x12 | (sz[0] >> 7));
        out.push((sz[0] << 1) | (sz[1] >> 7));
        out.push((sz[1] << 1) | (sz[2] >> 7));
        out.push((sz[2] << 1) | (sz[3] >> 7));
        sz[3] << 1
    } else {
        0x02
    };

    for i in 0..n {
        let l = (left[i] as u16).to_be_bytes();
        let r = (right[i] as u16).to_be_bytes();
        out.push(carry | (l[0] >> 7));
        out.push((l[0] << 1) | (l[1] >> 7));
        out.push((l[1] << 1) | (r[0] >> 7));
        out.push((r[0] << 1) | (r[1] >> 7));
        carry = r[1] << 1;
    }

    // 3 bits: ID_END = 7 (0b111), remaining 6 bits zero-padded
    out.push(carry | 0x01);
    out.push(0xC0);
}

/// Encode up to 352 stereo `i16` PCM frames into a valid lossless ALAC verbatim packet.
pub fn encode_alac_verbatim_stereo(left: &[i16], right: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(RAOP_FRAMES_PER_PACKET * 4 + 8);
    encode_alac_verbatim_stereo_into(left, right, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_alac_verbatim_full_packet_size_and_header() {
        let l = vec![0i16; RAOP_FRAMES_PER_PACKET];
        let r = vec![0i16; RAOP_FRAMES_PER_PACKET];
        let pkt = encode_alac_verbatim_stereo(&l, &r);
        // Header (23 bits) + 352*32 bits + END (3 bits) = 11290 bits -> 1412 bytes
        assert_eq!(pkt.len(), 1412);
        // First 3 bits = 001 (CPE), next 4 = 0000 -> byte 0 = 0x20
        assert_eq!(pkt[0], 0x20);
        // Byte 1 = 0x00, Byte 2 = 0x02 (bit 22 = isNotCompressed = 1 -> 0b0000_0010)
        assert_eq!(pkt[1], 0x00);
        assert_eq!(pkt[2] & 0xFE, 0x02);
    }

    #[test]
    fn test_alac_verbatim_partial_packet_has_size() {
        let l = vec![100i16; 100];
        let r = vec![-100i16; 100];
        let pkt = encode_alac_verbatim_stereo(&l, &r);
        // Header (23 + 32 = 55 bits) + 100*32 bits + END (3 bits) = 3258 bits -> 408 bytes
        assert_eq!(pkt.len(), 408);
        // hasSize bit (bit 19) is set -> byte 2 = 0b0001_0010 (0x12)
        assert_eq!(pkt[2] & 0xFE, 0x12);
    }
}
