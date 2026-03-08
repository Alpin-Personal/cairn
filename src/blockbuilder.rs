//! Builds the packed byte layout that [`crate::block::Block`] reads back.
//!
//! Entries arrive already sorted (the memtable flush and compaction both feed a
//! sorted stream). For each one the builder writes the number of leading bytes
//! shared with the previous key, the fresh suffix, and the value. Every
//! [`ANCHOR_INTERVAL`] entries it forces a full key (`shared = 0`) and records
//! that entry's offset in the anchor list, so a reader can binary-search the
//! anchors instead of walking from the front. The finished block is
//! `entries  ‖  anchor_offsets(u32*)  ‖  anchor_count(u32)`.
//!
//! The builder also tracks a running byte size so the segment writer knows when
//! a block has grown big enough to seal and start the next one.

use crate::block::ANCHOR_INTERVAL;
use crate::codec::ByteWriter;
use crate::varint::write_uvarint;

/// Accumulates sorted `(internal key, value)` entries into one block.
pub struct BlockBuilder {
    entries: ByteWriter,
    anchors: Vec<u32>,
    last_key: Vec<u8>,
    count: usize,
}

impl Default for BlockBuilder {
    fn default() -> BlockBuilder {
        BlockBuilder::new()
    }
}

impl BlockBuilder {
    pub fn new() -> BlockBuilder {
        BlockBuilder { entries: ByteWriter::new(), anchors: Vec::new(), last_key: Vec::new(), count: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn entry_count(&self) -> usize {
        self.count
    }

    /// The last internal key added, which the segment index records as the block's
    /// upper bound.
    pub fn last_key(&self) -> &[u8] {
        &self.last_key
    }

    /// An estimate of the finished block size, so the caller can decide to seal.
    pub fn size_estimate(&self) -> usize {
        self.entries.len() + self.anchors.len() * 4 + 4
    }

    fn shared_prefix(a: &[u8], b: &[u8]) -> usize {
        let n = a.len().min(b.len());
        let mut i = 0;
        while i < n && a[i] == b[i] {
            i += 1;
        }
        i
    }

    /// Append one entry. `key` is an encoded internal key; entries must arrive in
    /// non-decreasing internal-key order.
    pub fn add(&mut self, key: &[u8], value: &[u8]) {
        // Force a full key at every anchor boundary (including the first entry).
        let at_anchor = self.count % ANCHOR_INTERVAL == 0;
        let shared = if at_anchor { 0 } else { Self::shared_prefix(&self.last_key, key) };
        if shared == 0 {
            self.anchors.push(self.entries.len() as u32);
        }
        let non_shared = key.len() - shared;
        write_uvarint(&mut self.entries, value.len() as u64);
        write_uvarint(&mut self.entries, shared as u64);
        write_uvarint(&mut self.entries, non_shared as u64);
        self.entries.raw(&key[shared..]);
        self.entries.raw(value);
        self.last_key.clear();
        self.last_key.extend_from_slice(key);
        self.count += 1;
    }

    /// Finish the block, appending the anchor list and its count.
    pub fn finish(self) -> Vec<u8> {
        let mut out = self.entries;
        for &a in &self.anchors {
            out.u32(a);
        }
        out.u32(self.anchors.len() as u32);
        out.into_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::Block;
    use crate::internalkey::{user_key_of, StampedKey};
    use crate::key::Key;
    use crate::value::RecordKind;

    #[test]
    fn shared_prefix_is_computed() {
        assert_eq!(BlockBuilder::shared_prefix(b"apple", b"apply"), 4);
        assert_eq!(BlockBuilder::shared_prefix(b"", b"x"), 0);
    }

    #[test]
    fn build_then_read_back() {
        let mut b = BlockBuilder::new();
        let mut expect = vec![];
        for i in 0..50 {
            let ik = StampedKey::new(Key::from(format!("row{i:04}").as_str()), 1, RecordKind::Put)
                .encode();
            let v = format!("v{i}");
            b.add(&ik, v.as_bytes());
            expect.push((ik, v));
        }
        assert!(!b.is_empty());
        let blk = Block::from_bytes(b.finish()).unwrap();
        assert_eq!(blk.count().unwrap(), 50);
        for (i, (ik, v)) in expect.iter().enumerate() {
            let e = blk.resolve(i).unwrap();
            assert_eq!(&e.key, ik);
            assert_eq!(user_key_of(&e.key), format!("row{i:04}").as_bytes());
            assert_eq!(&blk.data()[e.value_off..e.value_off + e.value_len], v.as_bytes());
        }
    }
}
