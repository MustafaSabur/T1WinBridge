//! USB CDC NCM 1.0, NTH16/NDP16 no-CRC framing for the T1 private link.
//! Pure codec. No TAP adapter, permanent routes or system network listeners.
use std::ops::Range;

type Result<T> = std::result::Result<T, &'static str>;
const MAX_ETHERNET: usize = 1514;
const MAX_DATAGRAMS: usize = 128;
const MAX_BLOCK: usize = 65535;
const HEADER: usize = 12;
const SINGLE_NDP: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Limits {
    pub receive: usize,
    send: usize,
    divisor: usize,
    remainder: usize,
    alignment: usize,
    pub can_choose_format: bool,
}

fn word(bytes: &[u8], off: usize) -> usize {
    u16::from_le_bytes([bytes[off], bytes[off + 1]]) as usize
}
fn number(bytes: &[u8], off: usize) -> usize {
    u32::from_le_bytes(
        bytes[off..off + 4]
            .try_into()
            .expect("fixed parameter field"),
    ) as usize
}
fn put(bytes: &mut [u8], off: usize, value: usize) {
    bytes[off..off + 2].copy_from_slice(&(value as u16).to_le_bytes());
}
impl Limits {
    /// USB CDC GET_NTB_PARAMETERS has a fixed 28-byte v1 header.
    pub fn parse(b: &[u8]) -> Result<Self> {
        if b.len() != 28 || word(b, 0) != 28 || word(b, 2) & 1 == 0 {
            return Err("NCM16 unavailable");
        }
        let receive = number(b, 4).min(MAX_BLOCK);
        let send = number(b, 16).min(MAX_BLOCK);
        let divisor = word(b, 20);
        let remainder = word(b, 22);
        let alignment = word(b, 24);
        if receive < 2048
            || send < 2048
            || !divisor.is_power_of_two()
            || divisor > 256
            || !(4..=256).contains(&alignment)
            || !alignment.is_power_of_two()
            || remainder >= divisor
        {
            return Err("unsupported NCM block geometry");
        }
        Ok(Self {
            receive,
            send,
            divisor,
            remainder,
            alignment,
            can_choose_format: word(b, 2) & 2 != 0,
        })
    }
    pub fn encode(&self, sequence: u16, frame: &[u8]) -> Result<Vec<u8>> {
        if !(14..=MAX_ETHERNET).contains(&frame.len()) {
            return Err("invalid Ethernet frame size");
        }
        let ndp = HEADER.next_multiple_of(self.alignment);
        // The divisor applies to the Ethernet payload after its 14-byte header.
        let min = ndp + SINGLE_NDP;
        let start =
            min + (self.remainder + self.divisor - (min + 14) % self.divisor) % self.divisor;
        let total = start + frame.len();
        if total > self.send {
            return Err("NCM datagram too large");
        }
        let mut b = vec![0u8; total];
        b[0..4].copy_from_slice(b"NCMH");
        put(&mut b, 4, HEADER);
        put(&mut b, 6, sequence as usize);
        put(&mut b, 8, total);
        put(&mut b, 10, ndp);
        b[ndp..ndp + 4].copy_from_slice(b"NCM0");
        put(&mut b, ndp + 4, SINGLE_NDP);
        put(&mut b, ndp + 8, start);
        put(&mut b, ndp + 10, frame.len());
        b[start..].copy_from_slice(frame);
        Ok(b)
    }
}

/// Validate the entire transfer before releasing any frame, including the
/// terminal DPE. Reject CRC mode, cyclic chains, and overlapping payloads.
pub fn decode(block: &[u8]) -> Result<Vec<&[u8]>> {
    if !(HEADER..=MAX_BLOCK).contains(&block.len())
        || &block[..4] != b"NCMH"
        || word(block, 4) != HEADER
    {
        return Err("invalid NCM header");
    }
    let declared = word(block, 8);
    let len = if declared == 0 { block.len() } else { declared };
    if len < HEADER || len > block.len() {
        return Err("truncated block");
    }
    let mut next = word(block, 10);
    let mut used = Vec::<Range<usize>>::with_capacity(8);
    let mut frames = Vec::new();
    let mut tables = 0;
    let mut reserve = |bytes: Range<usize>| -> Result<()> {
        if bytes.start < HEADER
            || bytes.end > len
            || used
                .iter()
                .any(|r| r.start < bytes.end && bytes.start < r.end)
        {
            return Err("overlapping or truncated NCM data");
        }
        used.push(bytes);
        Ok(())
    };
    while next != 0 {
        tables += 1;
        if tables > 8
            || !next.is_multiple_of(4)
            || next + 8 > len
            || &block[next..next + 4] != b"NCM0"
        {
            return Err("invalid NCM pointer table");
        }
        let size = word(block, next + 4);
        if size < 12 || !size.is_multiple_of(4) {
            return Err("invalid NCM table size");
        }
        reserve(next..next + size)?;
        let mut terminal = false;
        for i in (next + 8..next + size).step_by(4) {
            let start = word(block, i);
            let count = word(block, i + 2);
            if start == 0 && count == 0 {
                terminal = true;
                break;
            }
            if !(14..=MAX_ETHERNET).contains(&count) || frames.len() >= MAX_DATAGRAMS {
                return Err("invalid NCM datagram");
            }
            reserve(start..start + count)?;
            frames.push(&block[start..start + count]);
        }
        if !terminal {
            return Err("missing NCM terminator");
        }
        next = word(block, next + 6);
    }
    if tables == 0 {
        return Err("missing NCM pointer table");
    }
    Ok(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(crate) fn parameters() -> [u8; 28] {
        let mut b = [0; 28];
        for (off, v) in [
            (0, 28),
            (2, 3),
            (4, 32764),
            (8, 4),
            (12, 4),
            (16, 32764),
            (20, 4),
            (24, 4),
            (26, 16),
        ] {
            put(&mut b, off, v);
        }
        b
    }
    #[test]
    fn rejects_unsupported_sizes_and_misalignment() {
        for (off, v) in [
            (0, 9),
            (2, 2),
            (4, 512),
            (16, 1024),
            (20, 0),
            (20, 3),
            (22, 4),
            (24, 0),
            (24, 257),
        ] {
            let mut input = parameters();
            put(&mut input, off, v);
            assert!(Limits::parse(&input).is_err());
        }
    }
    #[test]
    fn roundtrip_for_all_divisors_and_frame_sizes() {
        for divisor in [1, 2, 4, 8, 16, 32, 64, 128, 256] {
            for rem in [0, divisor - 1] {
                let mut p = parameters();
                put(&mut p, 20, divisor);
                put(&mut p, 22, rem);
                let limits = Limits::parse(&p).unwrap();
                for len in [14, 60, 512, 1234, 1514] {
                    let frame = vec![0x42; len];
                    let block = limits.encode(u16::MAX, &frame).unwrap();
                    assert_eq!((word(&block, 20) + 14) % divisor, rem);
                    assert_eq!(decode(&block).unwrap(), [&frame[..]]);
                }
            }
        }
    }
    #[test]
    fn malformed_blocks_never_release_a_partial_frame() {
        let block = Limits::parse(&parameters())
            .unwrap()
            .encode(11, &[1; 64])
            .unwrap();
        for end in 0..block.len() {
            assert!(decode(&block[..end]).is_err());
        }
        for (off, v) in [
            (4, 10),
            (10, 0),
            (10, 2),
            (10, 65535),
            (16, 12),
            (18, 12),
            (20, 12),
            (22, 0),
            (22, 1600),
            (24, 32),
        ] {
            let mut bad = block.clone();
            put(&mut bad, off, v);
            assert!(decode(&bad).is_err());
        }
    }
    #[test]
    fn two_datagrams_one_block_with_ndp_at_end() {
        let mut b = [0u8; 160];
        b[..4].copy_from_slice(b"NCMH");
        b[140..144].copy_from_slice(b"NCM0");
        for (off, v) in [
            (4, 12),
            (8, 160),
            (10, 140),
            (144, 20),
            (148, 12),
            (150, 60),
            (152, 76),
            (154, 60),
        ] {
            put(&mut b, off, v);
        }
        assert_eq!(decode(&b).unwrap().len(), 2);
        put(&mut b, 152, 70);
        assert!(decode(&b).is_err());
    }
}
