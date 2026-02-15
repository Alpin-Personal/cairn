//! A table-driven CRC-32 (IEEE 802.3 polynomial), hand-rolled and zero-dep.
//!
//! Three structures carry a checksum: every WAL frame, every data block, and
//! the segment footer. They all use this one implementation so a mismatch is
//! reported the same way wherever it happens. The polynomial is the standard
//! reversed `0xEDB88320`; the 256-entry lookup table is built once at first use
//! and cached, so the per-byte cost is a load, an xor and a shift.
//!
//! This is the ordinary "CRC-32/ISO-HDLC" used by gzip and PNG, so an external
//! tool can verify a `cairn` frame if it ever needs to — but nothing here
//! depends on that, the value is only ever compared against a freshly computed
//! one.

use std::sync::OnceLock;

/// The reversed IEEE polynomial.
const POLY: u32 = 0xEDB8_8320;

fn table() -> &'static [u32; 256] {
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        let mut i = 0usize;
        while i < 256 {
            let mut crc = i as u32;
            let mut bit = 0;
            while bit < 8 {
                if crc & 1 != 0 {
                    crc = (crc >> 1) ^ POLY;
                } else {
                    crc >>= 1;
                }
                bit += 1;
            }
            t[i] = crc;
            i += 1;
        }
        t
    })
}

/// An incremental CRC-32 accumulator, so a caller can checksum several slices
/// (a header then a body) without concatenating them first.
#[derive(Clone, Copy)]
pub struct Crc32 {
    state: u32,
}

impl Default for Crc32 {
    fn default() -> Crc32 {
        Crc32::new()
    }
}

impl Crc32 {
    pub fn new() -> Crc32 {
        Crc32 { state: 0xFFFF_FFFF }
    }

    /// Fold `bytes` into the running checksum.
    pub fn update(&mut self, bytes: &[u8]) {
        let t = table();
        let mut crc = self.state;
        for &b in bytes {
            let idx = ((crc ^ b as u32) & 0xff) as usize;
            crc = (crc >> 8) ^ t[idx];
        }
        self.state = crc;
    }

    /// The final checksum value (post-conditioned by the standard xor-out).
    pub fn finish(&self) -> u32 {
        self.state ^ 0xFFFF_FFFF
    }
}

/// The CRC-32 of a single contiguous slice.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut c = Crc32::new();
    c.update(bytes);
    c.finish()
}

/// The CRC-32 of two slices as if concatenated (a header plus its body), without
/// allocating the join.
pub fn crc32_pair(a: &[u8], b: &[u8]) -> u32 {
    let mut c = Crc32::new();
    c.update(a);
    c.update(b);
    c.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_vectors() {
        // "123456789" has the canonical CRC-32 check value 0xCBF43926.
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0x0000_0000);
    }

    #[test]
    fn incremental_matches_oneshot() {
        let whole = b"the quick brown fox";
        let one = crc32(whole);
        let mut c = Crc32::new();
        c.update(&whole[..4]);
        c.update(&whole[4..]);
        assert_eq!(c.finish(), one);
    }

    #[test]
    fn pair_matches_concat() {
        let a = b"header";
        let b = b"payload";
        let mut joined = a.to_vec();
        joined.extend_from_slice(b);
        assert_eq!(crc32_pair(a, b), crc32(&joined));
    }

    #[test]
    fn a_flip_changes_the_sum() {
        let mut data = b"stable bytes".to_vec();
        let before = crc32(&data);
        data[3] ^= 0x20;
        assert_ne!(before, crc32(&data));
    }
}
