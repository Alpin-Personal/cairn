//! LEB128 variable-length integers.
//!
//! Block entries and the manifest edit log are dense with small integers —
//! shared-prefix lengths, value sizes, segment ids — where a fixed `u32` would
//! waste three bytes on almost every field. A base-128 varint stores a `u64` in
//! one byte for values under 128, two for values under 16384, and so on: seven
//! payload bits per byte, the high bit set on every byte but the last.
//!
//! Decoding is bounded: a `u64` needs at most ten 7-bit groups, so a stream of
//! continuation bytes cannot spin forever or shift past the width of the
//! integer. A truncated or over-long varint is a clean [`Error`], never a panic.

use crate::codec::{ByteReader, ByteWriter};
use crate::error::{Error, Result};

/// The largest number of bytes a `u64` LEB128 encoding can occupy.
pub const MAX_LEN: usize = 10;

/// Append `v` to `w` as an unsigned LEB128 varint.
pub fn write_uvarint(w: &mut ByteWriter, mut v: u64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            w.u8(byte);
            break;
        }
        w.u8(byte | 0x80);
    }
}

/// Encode `v` into a fresh `Vec`, for callers not already holding a writer.
pub fn encode_uvarint(v: u64) -> Vec<u8> {
    let mut w = ByteWriter::with_capacity(MAX_LEN);
    write_uvarint(&mut w, v);
    w.into_vec()
}

/// Read one unsigned LEB128 varint from `r`.
pub fn read_uvarint(r: &mut ByteReader) -> Result<u64> {
    let mut result: u64 = 0;
    let mut shift: u32 = 0;
    loop {
        let byte = r.u8()?;
        if shift >= 64 {
            return Err(Error::corrupt("varint too long for u64"));
        }
        // The final group of a 10-byte encoding contributes only one bit; a
        // larger value there would not round-trip, so reject it.
        if shift == 63 && byte > 1 {
            return Err(Error::corrupt("varint overflows u64"));
        }
        result |= ((byte & 0x7f) as u64) << shift;
        if byte & 0x80 == 0 {
            return Ok(result);
        }
        shift += 7;
    }
}

/// The number of bytes `v` will occupy, without encoding it — handy when sizing
/// a buffer before writing.
pub fn encoded_len(mut v: u64) -> usize {
    let mut n = 1;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(v: u64) {
        let bytes = encode_uvarint(v);
        assert_eq!(bytes.len(), encoded_len(v));
        let mut r = ByteReader::new(&bytes);
        assert_eq!(read_uvarint(&mut r).unwrap(), v);
        assert!(r.is_empty());
    }

    #[test]
    fn boundary_values() {
        for v in [0u64, 1, 127, 128, 16383, 16384, u32::MAX as u64, u64::MAX] {
            roundtrip(v);
        }
    }

    #[test]
    fn lengths_are_as_expected() {
        assert_eq!(encoded_len(0), 1);
        assert_eq!(encoded_len(127), 1);
        assert_eq!(encoded_len(128), 2);
        assert_eq!(encoded_len(u64::MAX), 10);
    }

    #[test]
    fn truncated_is_error() {
        // A lone continuation byte with nothing after it.
        let mut r = ByteReader::new(&[0x80]);
        assert!(read_uvarint(&mut r).is_err());
    }

    #[test]
    fn overlong_is_rejected() {
        // Eleven continuation bytes: past the width of a u64.
        let bytes = [0x80u8, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01];
        let mut r = ByteReader::new(&bytes);
        assert!(read_uvarint(&mut r).is_err());
    }
}
