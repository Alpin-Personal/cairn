//! A data block: the packed, prefix-compressed unit a segment is built from.
//!
//! A block holds a sorted run of `(internal key, value)` entries. Adjacent keys
//! in a sorted run share long prefixes, so each entry stores only the number of
//! leading bytes it shares with its predecessor plus the fresh suffix:
//!
//! ```text
//!   value_len:uvarint  shared:uvarint  non_shared:uvarint  suffix[non_shared]  value[value_len]
//! ```
//!
//! Every [`ANCHOR_INTERVAL`] entries the encoder drops the compression and writes
//! a whole key (`shared == 0`); those entry offsets are collected into an *anchor
//! list* at the tail of the block so a lookup can binary-search the anchors and
//! then walk forward a bounded number of entries instead of scanning from the
//! front. The block tail is `[anchor:u32]*  [anchor_count:u32]`.
//!
//! [`Block`] owns the decoded bytes; a value read is a zero-copy `&[u8]` straight
//! into that buffer. Everything here is bounds-checked — a truncated or
//! inconsistent block is an [`Error`], never a panic — because these bytes reach
//! the decoder straight off untrusted segment input.

use crate::codec::ByteReader;
use crate::error::{Error, Result};
use crate::internalkey::compare_encoded;
use crate::varint::read_uvarint;
use std::cmp::Ordering;

/// One full key is written (and an anchor recorded) every this many entries.
/// Small enough that a seek walks few entries, large enough that the anchor list
/// stays a small fraction of the block.
pub const ANCHOR_INTERVAL: usize = 14;

/// A decoded, immutable data block. The `data` buffer is the heap allocation a
/// value read borrows into.
pub struct Block {
    data: Vec<u8>,
    /// Offset in `data` where the entry region ends and the anchor list begins.
    entries_end: usize,
    /// Byte offsets (into `data`) of the full-key anchor entries.
    anchors: Vec<u32>,
}

/// A single decoded entry: its reconstructed internal key and the byte span of
/// its value inside the owning block.
pub struct Entry {
    pub key: Vec<u8>,
    pub value_off: usize,
    pub value_len: usize,
}

impl Block {
    /// Parse a block from its owned bytes, validating the anchor trailer.
    pub fn from_bytes(data: Vec<u8>) -> Result<Block> {
        if data.len() < 4 {
            return Err(Error::corrupt("block shorter than its anchor count"));
        }
        let n = data.len();
        let anchor_count = u32::from_le_bytes([data[n - 4], data[n - 3], data[n - 2], data[n - 1]])
            as usize;
        let anchors_bytes = anchor_count
            .checked_mul(4)
            .ok_or_else(|| Error::corrupt("block anchor count overflows"))?;
        let trailer = anchors_bytes
            .checked_add(4)
            .ok_or_else(|| Error::corrupt("block trailer overflows"))?;
        if trailer > n {
            return Err(Error::corrupt("block anchor list runs past the block"));
        }
        let entries_end = n - trailer;
        let mut anchors = Vec::with_capacity(anchor_count);
        let mut off = entries_end;
        for _ in 0..anchor_count {
            let a = u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
            if a as usize > entries_end {
                return Err(Error::corrupt("block anchor points past the entry region"));
            }
            anchors.push(a);
            off += 4;
        }
        Ok(Block { data, entries_end, anchors })
    }

    /// The raw backing buffer, so a caller can form a zero-copy view of a value.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// The base pointer of the backing buffer. A read forms `base + value_off`.
    pub fn base_ptr(&self) -> *const u8 {
        self.data.as_ptr()
    }

    pub fn is_empty(&self) -> bool {
        self.entries_end == 0
    }

    /// Decode the entry beginning at byte offset `off`, given the previous key so
    /// the shared prefix can be restored. Returns the entry and the offset of the
    /// next entry.
    fn decode_entry(&self, off: usize, prev_key: &[u8]) -> Result<(Entry, usize)> {
        let region = &self.data[..self.entries_end];
        let mut r = ByteReader::at(region, off);
        let value_len = read_uvarint(&mut r)? as usize;
        let shared = read_uvarint(&mut r)? as usize;
        let non_shared = read_uvarint(&mut r)? as usize;
        if shared > prev_key.len() {
            return Err(Error::corrupt("block entry shares more than the previous key holds"));
        }
        let suffix = r.take(non_shared)?;
        let mut key = Vec::with_capacity(shared + non_shared);
        key.extend_from_slice(&prev_key[..shared]);
        key.extend_from_slice(suffix);
        let value_off = r.position();
        // The value bytes live at `value_off` inside the entry region; make sure
        // they are present without copying them.
        r.skip(value_len)?;
        let next = r.position();
        Ok((Entry { key, value_off, value_len }, next))
    }

    /// Resolve the `idx`-th entry (0-based) by jumping to the nearest preceding
    /// anchor and walking forward. This is the stable locator a cursor re-reads
    /// through, so it takes only an index — no borrowed state.
    pub fn resolve(&self, idx: usize) -> Result<Entry> {
        let anchor_no = idx / ANCHOR_INTERVAL;
        let anchor_off = *self
            .anchors
            .get(anchor_no)
            .ok_or_else(|| Error::corrupt("entry index past the block's anchors"))? as usize;
        let mut off = anchor_off;
        let mut key: Vec<u8> = Vec::new();
        let start = anchor_no * ANCHOR_INTERVAL;
        let mut entry = None;
        for cur in start..=idx {
            if off >= self.entries_end {
                return Err(Error::corrupt("entry index past the block's entries"));
            }
            let (e, next) = self.decode_entry(off, &key)?;
            key = e.key.clone();
            off = next;
            if cur == idx {
                entry = Some(e);
            }
        }
        entry.ok_or_else(|| Error::internal("resolve fell through"))
    }

    /// The number of entries in the block, counted by a single forward walk.
    pub fn count(&self) -> Result<usize> {
        let mut it = BlockIter::new(self);
        let mut n = 0;
        it.seek_to_first()?;
        while it.valid() {
            n += 1;
            it.advance()?;
        }
        Ok(n)
    }

    /// Find the index of the first entry whose key is `>=` `target` (an encoded
    /// internal key). Returns `None` when every entry sorts before `target`.
    pub fn seek_index(&self, target: &[u8]) -> Result<Option<usize>> {
        let mut it = BlockIter::new(self);
        it.seek(target)?;
        Ok(if it.valid() { Some(it.index()) } else { None })
    }
}

/// A forward cursor over a block's entries, reconstructing each key as it goes.
pub struct BlockIter<'a> {
    block: &'a Block,
    off: usize,
    next_off: usize,
    idx: usize,
    key: Vec<u8>,
    value_off: usize,
    value_len: usize,
    valid: bool,
}

impl<'a> BlockIter<'a> {
    pub fn new(block: &'a Block) -> BlockIter<'a> {
        BlockIter {
            block,
            off: 0,
            next_off: 0,
            idx: 0,
            key: Vec::new(),
            value_off: 0,
            value_len: 0,
            valid: false,
        }
    }

    pub fn valid(&self) -> bool {
        self.valid
    }

    pub fn index(&self) -> usize {
        self.idx
    }

    pub fn key(&self) -> &[u8] {
        &self.key
    }

    /// The current value, zero-copy into the block buffer.
    pub fn value(&self) -> &'a [u8] {
        &self.block.data[self.value_off..self.value_off + self.value_len]
    }

    /// The byte span of the current value inside the block, for a reader that
    /// wants to form its own view.
    pub fn value_span(&self) -> (usize, usize) {
        (self.value_off, self.value_len)
    }

    /// Position at the first entry.
    pub fn seek_to_first(&mut self) -> Result<()> {
        self.off = 0;
        self.idx = 0;
        self.key.clear();
        if self.block.entries_end == 0 {
            self.valid = false;
            return Ok(());
        }
        self.load_current()
    }

    fn load_current(&mut self) -> Result<()> {
        let prev = std::mem::take(&mut self.key);
        let (entry, next) = self.block.decode_entry(self.off, &prev)?;
        self.key = entry.key;
        self.value_off = entry.value_off;
        self.value_len = entry.value_len;
        self.next_off = next;
        self.valid = true;
        Ok(())
    }

    /// Advance to the next entry.
    pub fn advance(&mut self) -> Result<()> {
        if !self.valid {
            return Ok(());
        }
        self.off = self.next_off;
        self.idx += 1;
        if self.off >= self.block.entries_end {
            self.valid = false;
            return Ok(());
        }
        self.load_current()
    }

    /// Position at the first entry with key `>=` `target`.
    pub fn seek(&mut self, target: &[u8]) -> Result<()> {
        // Binary-search the anchors for the last one that is `<= target`, then
        // scan forward from there.
        let anchors = &self.block.anchors;
        let mut lo = 0usize;
        let mut hi = anchors.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            let entry = self.block.resolve(mid * ANCHOR_INTERVAL)?;
            match compare_encoded(&entry.key, target) {
                Ordering::Less => lo = mid + 1,
                _ => hi = mid,
            }
        }
        let start_anchor = lo.saturating_sub(1);
        self.off = anchors.get(start_anchor).copied().unwrap_or(0) as usize;
        self.idx = start_anchor * ANCHOR_INTERVAL;
        self.key.clear();
        if self.block.entries_end == 0 {
            self.valid = false;
            return Ok(());
        }
        self.load_current()?;
        while self.valid && compare_encoded(&self.key, target) == Ordering::Less {
            self.advance()?;
        }
        Ok(())
    }
}

// `next_off` is threaded through the iterator; declared here to keep the struct
// definition above focused on the public cursor state.
impl<'a> BlockIter<'a> {
    // Placeholder for the private cursor bookkeeping field accessor.
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blockbuilder::BlockBuilder;
    use crate::internalkey::StampedKey;
    use crate::key::Key;
    use crate::value::RecordKind;

    fn build(keys: &[(&str, u64, &str)]) -> Block {
        let mut b = BlockBuilder::new();
        for (k, s, v) in keys {
            let ik = StampedKey::new(Key::from(*k), *s, RecordKind::Put).encode();
            b.add(&ik, v.as_bytes());
        }
        Block::from_bytes(b.finish()).unwrap()
    }

    #[test]
    fn iterate_in_order() {
        let blk = build(&[("a", 1, "va"), ("b", 1, "vb"), ("c", 1, "vc")]);
        let mut it = BlockIter::new(&blk);
        it.seek_to_first().unwrap();
        let mut seen = vec![];
        while it.valid() {
            seen.push((it.key().to_vec(), it.value().to_vec()));
            it.advance().unwrap();
        }
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0].1, b"va");
        assert_eq!(seen[2].1, b"vc");
    }

    #[test]
    fn resolve_by_index_matches_iteration() {
        let entries: Vec<(&str, u64, &str)> =
            (0..40).map(|_| ("k", 0, "v")).collect::<Vec<_>>();
        // distinct keys
        let owned: Vec<(String, u64, String)> = (0..40)
            .map(|i| (format!("key{i:03}"), 1u64, format!("val{i}")))
            .collect();
        let refs: Vec<(&str, u64, &str)> =
            owned.iter().map(|(k, s, v)| (k.as_str(), *s, v.as_str())).collect();
        let _ = entries;
        let blk = build(&refs);
        let e = blk.resolve(20).unwrap();
        assert_eq!(e.key, StampedKey::new(Key::from("key020"), 1, RecordKind::Put).encode());
        assert_eq!(&blk.data()[e.value_off..e.value_off + e.value_len], b"val20");
    }

    #[test]
    fn seek_finds_first_ge() {
        let owned: Vec<(String, u64, String)> = (0..30)
            .map(|i| (format!("k{:02}", i * 2), 1u64, format!("v{i}")))
            .collect();
        let refs: Vec<(&str, u64, &str)> =
            owned.iter().map(|(k, s, v)| (k.as_str(), *s, v.as_str())).collect();
        let blk = build(&refs);
        let target = StampedKey::new(Key::from("k10"), 1, RecordKind::Put).encode();
        let idx = blk.seek_index(&target).unwrap().unwrap();
        let e = blk.resolve(idx).unwrap();
        assert_eq!(crate::internalkey::user_key_of(&e.key), b"k10");
    }

    #[test]
    fn short_block_is_error() {
        // A buffer too small even to hold the anchor count is rejected outright.
        assert!(Block::from_bytes(vec![1, 2]).is_err());
        // An anchor count larger than the block can hold is rejected.
        assert!(Block::from_bytes(vec![0xff, 0xff, 0xff, 0xff]).is_err());
    }
}
