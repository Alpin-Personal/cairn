//! A Bloom filter over a segment's keys.
//!
//! A point lookup that misses is pure overhead: the reader decodes a data block
//! only to learn the key was never there. Each immutable segment therefore
//! carries a small Bloom filter over the keys it holds, and the reader consults
//! it before it opens a block. The filter answers "definitely absent" or
//! "possibly present"; only the first answer is acted on, and it lets the reader
//! skip the whole segment without touching its data.
//!
//! The filter never produces a false negative: a key that was inserted always
//! tests present, so skipping on a negative is always safe. A false positive
//! only costs the block read the reader would otherwise have done. Bits live in
//! a `Vec<u64>` word array, and membership is probed by double hashing — `k` bit
//! positions are derived from the `(h1, h2)` pair that
//! [`crate::hashx::double_hash`] returns, which spreads the probes without a
//! second walk over the key.
//!
//! [`Bloom::to_bytes`] and [`Bloom::from_bytes`] frame the filter so a segment
//! can persist it beside its data and reload it on open. Decoding validates the
//! declared word count against the actual byte length instead of trusting the
//! header, so a truncated or overlong body is reported rather than misread.

use crate::codec::{ByteReader, ByteWriter};
use crate::error::{Error, Result};

/// Fill ratio for the number of hash functions: `ln(2)`, the value that
/// minimizes the false-positive rate for a given bits-per-key budget.
const LN2: f64 = 0.693;

/// A Bloom filter: a bit array plus the number of hash probes per key.
pub struct Bloom {
    /// Backing bit storage, packed 64 bits to a word.
    words: Vec<u64>,
    /// Number of addressable bits; always a positive multiple of 64.
    bit_len: usize,
    /// Number of independent bit positions each key sets and tests.
    hash_count: u32,
}

impl Bloom {
    /// Build an empty filter sized for `expected_items` at `bits_per_key` bits
    /// apiece. The bit count is floored at 64 and rounded up to a whole word,
    /// and the probe count follows the `ln(2) * bits_per_key` optimum, clamped
    /// to a sensible range.
    pub fn new(expected_items: usize, bits_per_key: usize) -> Bloom {
        let raw_bits = expected_items.saturating_mul(bits_per_key).max(64);
        let bit_len = round_up_to_word(raw_bits);
        let hash_count = ((bits_per_key as f64 * LN2).round() as u32).clamp(1, 12);
        Bloom {
            words: vec![0u64; bit_len / 64],
            bit_len,
            hash_count,
        }
    }

    /// Set the bits for `key` so that later [`Bloom::may_contain`] probes for the
    /// same key report present.
    pub fn insert(&mut self, key: &[u8]) {
        let (h1, h2) = crate::hashx::double_hash(key);
        for i in 0..self.hash_count {
            let bit = self.bit_index(h1, h2, i);
            self.words[bit / 64] |= 1u64 << (bit % 64);
        }
    }

    /// Whether `key` might have been inserted. A `false` return is definitive —
    /// the key was certainly never inserted. A `true` return may be a false
    /// positive.
    pub fn may_contain(&self, key: &[u8]) -> bool {
        let (h1, h2) = crate::hashx::double_hash(key);
        for i in 0..self.hash_count {
            let bit = self.bit_index(h1, h2, i);
            if self.words[bit / 64] & (1u64 << (bit % 64)) == 0 {
                return false;
            }
        }
        true
    }

    /// The number of addressable bits in the filter.
    pub fn bit_len(&self) -> usize {
        self.bit_len
    }

    /// The number of hash probes performed per key.
    pub fn hash_count(&self) -> u32 {
        self.hash_count
    }

    /// Serialize to a self-describing byte string: the probe count, the bit
    /// length, then the words as a blob of little-endian `u64`s.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut body = Vec::with_capacity(self.words.len() * 8);
        for &word in &self.words {
            body.extend_from_slice(&word.to_le_bytes());
        }
        let mut w = ByteWriter::with_capacity(body.len() + 16);
        w.u32(self.hash_count);
        w.u64(self.bit_len as u64);
        w.blob(&body);
        w.into_vec()
    }

    /// Parse a filter written by [`Bloom::to_bytes`]. The declared bit length
    /// must be a positive multiple of 64 whose word count matches the trailing
    /// blob exactly; anything else is [`Error::Corrupt`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Bloom> {
        let mut r = ByteReader::new(bytes);
        let hash_count = r.u32()?;
        let bit_len = r.u64()? as usize;
        let body = r.blob()?;

        if bit_len == 0 || bit_len % 64 != 0 {
            return Err(Error::corrupt("bloom bit length is not a positive multiple of 64"));
        }
        if hash_count < 1 || hash_count > 64 {
            return Err(Error::corrupt("bloom probe count out of range"));
        }
        let word_count = bit_len / 64;
        if body.len() != word_count * 8 {
            return Err(Error::corrupt("bloom word blob length does not match bit length"));
        }

        let mut words = Vec::with_capacity(word_count);
        for chunk in body.chunks_exact(8) {
            let mut arr = [0u8; 8];
            arr.copy_from_slice(chunk);
            words.push(u64::from_le_bytes(arr));
        }
        Ok(Bloom { words, bit_len, hash_count })
    }

    /// The bit index for probe `i` of a key, folded into the filter's range by
    /// the double-hashing recurrence `h1 + i * h2`.
    fn bit_index(&self, h1: u64, h2: u64, i: u32) -> usize {
        (h1.wrapping_add((i as u64).wrapping_mul(h2)) % (self.bit_len as u64)) as usize
    }
}

/// Round `bits` up to the next whole 64-bit word boundary.
fn round_up_to_word(bits: usize) -> usize {
    bits.saturating_add(63) & !63
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_false_negatives() {
        let keys = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot"];
        let mut b = Bloom::new(keys.len(), 12);
        for k in &keys {
            b.insert(k.as_bytes());
        }
        for k in &keys {
            assert!(b.may_contain(k.as_bytes()), "an inserted key must never test absent");
        }
    }

    #[test]
    fn fresh_key_is_very_likely_absent() {
        let mut b = Bloom::new(32, 14);
        for k in ["one", "two", "three", "four"] {
            b.insert(k.as_bytes());
        }
        // Far below the fill ratio, a never-inserted key is overwhelmingly negative.
        assert!(!b.may_contain(b"a-key-that-was-never-inserted"));
    }

    #[test]
    fn sizing_is_word_aligned() {
        let b = Bloom::new(100, 10);
        assert_eq!(b.bit_len() % 64, 0);
        assert!(b.bit_len() >= 64);
        assert!(b.hash_count() >= 1 && b.hash_count() <= 12);
    }

    #[test]
    fn tiny_request_gets_the_floor() {
        let b = Bloom::new(0, 1);
        assert_eq!(b.bit_len(), 64);
        assert_eq!(b.hash_count(), 1);
    }

    #[test]
    fn bytes_roundtrip_preserves_membership() {
        let mut b = Bloom::new(16, 10);
        for k in ["red", "green", "blue"] {
            b.insert(k.as_bytes());
        }
        let restored = Bloom::from_bytes(&b.to_bytes()).unwrap();
        assert_eq!(restored.bit_len(), b.bit_len());
        assert_eq!(restored.hash_count(), b.hash_count());
        for k in ["red", "green", "blue"] {
            assert!(restored.may_contain(k.as_bytes()));
        }
    }

    #[test]
    fn truncated_bytes_are_rejected() {
        let mut b = Bloom::new(16, 10);
        b.insert(b"solo");
        let mut bytes = b.to_bytes();
        bytes.truncate(bytes.len() - 4);
        assert!(Bloom::from_bytes(&bytes).is_err());
    }
}
