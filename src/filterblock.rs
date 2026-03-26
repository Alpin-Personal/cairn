//! A segment's filter block: one bloom over the keys it holds.
//!
//! A point lookup that misses spends its cost decoding a data block only to find
//! the key is not there. A per-segment [`Bloom`] short-circuits that: if the
//! filter says a key is definitely absent, the reader skips the segment without
//! touching a block. The filter can never produce a false negative — a key that
//! was inserted always tests present — so a "definitely absent" answer is safe to
//! trust; a false positive only costs the read it would have done anyway.
//!
//! The block is a tiny self-describing structure — a magic byte, the key count,
//! and the serialized bloom — so a segment reader can parse it on its own and a
//! corrupt filter degrades to "always maybe" rather than a wrong answer.

use crate::codec::{ByteReader, ByteWriter};
use crate::error::{Error, Result};
use crate::filter::Bloom;

/// The one-byte tag that opens a filter block.
const FILTER_TAG: u8 = 0xb1;

/// Accumulates a segment's keys and builds the filter block over them.
pub struct FilterBlockBuilder {
    keys: Vec<Vec<u8>>,
    bits_per_key: usize,
}

impl FilterBlockBuilder {
    pub fn new(bits_per_key: usize) -> FilterBlockBuilder {
        FilterBlockBuilder { keys: Vec::new(), bits_per_key: bits_per_key.max(1) }
    }

    /// Note a user key that the segment contains.
    pub fn add_key(&mut self, key: &[u8]) {
        self.keys.push(key.to_vec());
    }

    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    /// Build the filter over the accumulated keys and serialize the block.
    pub fn finish(&self) -> Vec<u8> {
        let mut bloom = Bloom::new(self.keys.len().max(1), self.bits_per_key);
        for k in &self.keys {
            bloom.insert(k);
        }
        let body = bloom.to_bytes();
        let mut w = ByteWriter::with_capacity(body.len() + 8);
        w.u8(FILTER_TAG);
        w.u32(self.keys.len() as u32);
        w.blob(&body);
        w.into_vec()
    }
}

/// A parsed segment filter block ready to answer membership probes.
pub struct FilterBlock {
    bloom: Bloom,
    key_count: u32,
}

impl FilterBlock {
    /// Build a filter directly from a set of keys.
    pub fn from_keys(keys: &[&[u8]], bits_per_key: usize) -> FilterBlock {
        let mut b = FilterBlockBuilder::new(bits_per_key);
        for k in keys {
            b.add_key(k);
        }
        FilterBlock::from_bytes(&b.finish()).expect("freshly built filter parses")
    }

    /// Parse a filter block written by [`FilterBlockBuilder::finish`]. An empty
    /// input is treated as "no filter present".
    pub fn from_bytes(bytes: &[u8]) -> Result<FilterBlock> {
        let mut r = ByteReader::new(bytes);
        let tag = r.u8()?;
        if tag != FILTER_TAG {
            return Err(Error::corrupt("filter block has the wrong tag"));
        }
        let key_count = r.u32()?;
        let body = r.blob()?;
        let bloom = Bloom::from_bytes(body)?;
        Ok(FilterBlock { bloom, key_count })
    }

    /// The number of keys the filter was built over.
    pub fn key_count(&self) -> u32 {
        self.key_count
    }

    /// Whether `key` might be in the segment. A `false` is definitive.
    pub fn may_contain(&self, key: &[u8]) -> bool {
        self.bloom.may_contain(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn present_keys_test_positive() {
        let keys: Vec<&[u8]> = vec![b"alpha", b"beta", b"gamma", b"delta"];
        let fb = FilterBlock::from_keys(&keys, 10);
        for k in &keys {
            assert!(fb.may_contain(k), "inserted key must test present");
        }
        assert_eq!(fb.key_count(), 4);
    }

    #[test]
    fn absent_key_usually_negative() {
        let keys: Vec<&[u8]> = vec![b"one", b"two", b"three"];
        let fb = FilterBlock::from_keys(&keys, 12);
        // A key not inserted is very unlikely to test present at 12 bits/key.
        assert!(!fb.may_contain(b"absent-key-xyz"));
    }

    #[test]
    fn roundtrip_through_bytes() {
        let mut b = FilterBlockBuilder::new(10);
        for k in ["k1", "k2", "k3"] {
            b.add_key(k.as_bytes());
        }
        let bytes = b.finish();
        let fb = FilterBlock::from_bytes(&bytes).unwrap();
        assert!(fb.may_contain(b"k2"));
        assert_eq!(fb.key_count(), 3);
    }

    #[test]
    fn bad_tag_is_rejected() {
        assert!(FilterBlock::from_bytes(&[0x00, 0x00, 0x00, 0x00, 0x00]).is_err());
    }
}
