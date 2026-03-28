//! An immutable on-format segment: the durable home of flushed writes.
//!
//! A segment is written once, front to back, and never modified. Its body is a
//! sequence of data [`crate::block::Block`]s, then a filter block, then a *props*
//! block (the segment id, entry count and smallest/largest key), then an *index*
//! block mapping the last key of each data block to that block's
//! [`BlockLoc`], and finally the fixed [`Trailer`]. A reader seeks to the
//! footer, follows it to the index, binary-searches the index to the one data
//! block that could hold a key, and reads just that block.
//!
//! [`Segment`] owns the whole segment buffer; [`Segment::read_block`] copies one
//! block's bytes out into an owned [`Block`] — the unit the block cache holds and
//! a read borrows a value from. The reader validates every handle against the
//! buffer bounds, so a corrupt index or footer is an [`Error`], never a panic.

use crate::block::{Block, BlockIter};
use crate::blockbuilder::BlockBuilder;
use crate::codec::{ByteReader, ByteWriter};
use crate::error::{Error, Result};
use crate::filterblock::{FilterBlock, FilterBlockBuilder};
use crate::footer::{BlockLoc, Trailer};
use crate::internalkey::user_key_of;
use crate::value::{RecordKind, Value};

/// Writes a sorted entry stream into a segment buffer, sealing a data block each
/// time one grows past the target block size.
pub struct SegmentBuilder {
    id: u64,
    body: ByteWriter,
    block: BlockBuilder,
    index: BlockBuilder,
    filter: FilterBlockBuilder,
    /// The last user key fed to the filter, to skip the redundant inserts of a
    /// key's many stamped versions.
    last_filter_key: Vec<u8>,
    has_filter_key: bool,
    block_size: usize,
    smallest: Option<Vec<u8>>,
    largest: Vec<u8>,
    entries: u64,
}

/// Bits per key used for a segment's bloom filter. Eleven bits keeps the false
/// positive rate comfortably under 1%, a good trade for the read a filter hit
/// lets us skip.
const FILTER_BITS_PER_KEY: usize = 11;

impl SegmentBuilder {
    pub fn new(id: u64, block_size: usize) -> SegmentBuilder {
        SegmentBuilder {
            id,
            body: ByteWriter::new(),
            block: BlockBuilder::new(),
            index: BlockBuilder::new(),
            filter: FilterBlockBuilder::new(FILTER_BITS_PER_KEY),
            last_filter_key: Vec::new(),
            has_filter_key: false,
            block_size: block_size.max(64),
            smallest: None,
            largest: Vec::new(),
            entries: 0,
        }
    }

    pub fn entry_count(&self) -> u64 {
        self.entries
    }

    /// Add one `(internal key, value bytes)` pair. Entries must be supplied in
    /// non-decreasing internal-key order (the memtable flush and compaction both
    /// do).
    pub fn add(&mut self, ikey: &[u8], value: &[u8]) {
        if self.block.size_estimate() >= self.block_size && !self.block.is_empty() {
            self.seal_block();
        }
        if self.smallest.is_none() {
            self.smallest = Some(ikey.to_vec());
        }
        self.largest.clear();
        self.largest.extend_from_slice(ikey);
        // Feed the user key to the filter once per distinct key. Because entries
        // arrive in internal-key order, a key's versions are adjacent, so a
        // compare against the last-fed key is enough to dedup.
        let user = user_key_of(ikey);
        if !self.has_filter_key || self.last_filter_key != user {
            self.filter.add_key(user);
            self.last_filter_key.clear();
            self.last_filter_key.extend_from_slice(user);
            self.has_filter_key = true;
        }
        self.block.add(ikey, value);
        self.entries += 1;
    }

    /// Seal the current data block: append its bytes to the body and record its
    /// last key → handle in the index.
    fn seal_block(&mut self) {
        let last = self.block.last_key().to_vec();
        let block = std::mem::take(&mut self.block);
        let bytes = block.finish();
        let offset = self.body.len() as u64;
        self.body.raw(&bytes);
        let handle = BlockLoc::new(offset, bytes.len() as u32);
        let mut hw = ByteWriter::with_capacity(12);
        handle.encode_into(&mut hw);
        self.index.add(&last, hw.as_slice());
    }

    /// Finish and return the complete segment bytes.
    pub fn finish(mut self) -> Vec<u8> {
        if !self.block.is_empty() {
            self.seal_block();
        }
        // Filter block: a bloom over the segment's distinct user keys, so a
        // reader can skip a segment that certainly lacks a key.
        let filter_off = self.body.len() as u64;
        let filter_bytes = self.filter.finish();
        self.body.raw(&filter_bytes);
        let filter = BlockLoc::new(filter_off, filter_bytes.len() as u32);

        // Props block: id, entry count, smallest/largest internal key.
        let props_off = self.body.len() as u64;
        let mut pw = ByteWriter::new();
        pw.u64(self.id);
        pw.u64(self.entries);
        pw.blob(self.smallest.as_deref().unwrap_or(&[]));
        pw.blob(&self.largest);
        let props_bytes = pw.into_vec();
        self.body.raw(&props_bytes);
        let props = BlockLoc::new(props_off, props_bytes.len() as u32);

        // Index block.
        let index_off = self.body.len() as u64;
        let index_bytes = self.index.finish();
        self.body.raw(&index_bytes);
        let index = BlockLoc::new(index_off, index_bytes.len() as u32);

        let footer = Trailer::new(index, filter, props);
        self.body.raw(&footer.encode());
        self.body.into_vec()
    }
}

/// A read handle over one immutable segment buffer.
pub struct Segment {
    id: u64,
    data: Vec<u8>,
    index: Block,
    filter: Option<FilterBlock>,
    smallest: Vec<u8>,
    largest: Vec<u8>,
    entries: u64,
}

impl Segment {
    /// Open a segment from its bytes, validating the footer, props and index.
    pub fn from_bytes(fallback_id: u64, data: Vec<u8>) -> Result<Segment> {
        let footer = Trailer::decode(&data)?;
        // Props.
        let props = footer.props.slice(&data)?;
        let mut pr = ByteReader::new(props);
        let stored_id = pr.u64()?;
        let entries = pr.u64()?;
        let smallest = pr.blob()?.to_vec();
        let largest = pr.blob()?.to_vec();
        // Filter (optional): a corrupt or absent filter degrades to "always
        // maybe" rather than failing the whole segment.
        let filter = if footer.filter.is_empty() {
            None
        } else {
            footer.filter.slice(&data).ok().and_then(|b| FilterBlock::from_bytes(b).ok())
        };
        // Index.
        let index_bytes = footer.index.slice(&data)?.to_vec();
        let index = Block::from_bytes(index_bytes)?;
        let id = if stored_id != 0 { stored_id } else { fallback_id };
        Ok(Segment { id, data, index, filter, smallest, largest, entries })
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn entry_count(&self) -> u64 {
        self.entries
    }

    pub fn size_bytes(&self) -> usize {
        self.data.len()
    }

    /// The smallest / largest internal key in the segment.
    pub fn smallest(&self) -> &[u8] {
        &self.smallest
    }

    pub fn largest(&self) -> &[u8] {
        &self.largest
    }

    pub fn smallest_user(&self) -> &[u8] {
        user_key_of(&self.smallest)
    }

    pub fn largest_user(&self) -> &[u8] {
        user_key_of(&self.largest)
    }

    pub fn is_empty(&self) -> bool {
        self.entries == 0
    }

    /// The user-key ranges of two segments overlap (used by compaction to decide
    /// what to merge).
    pub fn overlaps_user(&self, lo: &[u8], hi: &[u8]) -> bool {
        !(self.largest_user() < lo || self.smallest_user() > hi)
    }

    /// Whether the segment might hold `user`, per its bloom filter. A `false` is
    /// definitive and lets the reader skip the segment entirely; a segment with no
    /// filter block conservatively answers `true`.
    pub fn may_contain(&self, user: &[u8]) -> bool {
        match &self.filter {
            Some(f) => f.may_contain(user),
            None => true,
        }
    }

    /// The handles of every data block, in key order.
    pub fn block_handles(&self) -> Result<Vec<BlockLoc>> {
        let mut out = Vec::new();
        let mut it = BlockIter::new(&self.index);
        it.seek_to_first()?;
        while it.valid() {
            let mut r = ByteReader::new(it.value());
            out.push(BlockLoc::decode(&mut r)?);
            it.advance()?;
        }
        Ok(out)
    }

    /// The handle of the one data block that could contain `target` (an encoded
    /// internal key), or `None` if `target` sorts past the last block.
    pub fn find_block_handle(&self, target: &[u8]) -> Result<Option<BlockLoc>> {
        let mut it = BlockIter::new(&self.index);
        it.seek(target)?;
        if !it.valid() {
            return Ok(None);
        }
        let mut r = ByteReader::new(it.value());
        Ok(Some(BlockLoc::decode(&mut r)?))
    }

    /// Copy one data block's bytes out of the segment buffer into an owned
    /// [`Block`]. This owned buffer is what the block cache holds.
    pub fn read_block(&self, handle: BlockLoc) -> Result<Block> {
        let bytes = handle.slice(&self.data)?.to_vec();
        Block::from_bytes(bytes)
    }

    /// A direct (uncached) point read: find the block, read it, seek to the key.
    /// Used by scan and compaction, which do not route through the block cache.
    pub fn get(&self, user: &[u8], snapshot: crate::internalkey::Stamp) -> Result<Option<Value>> {
        let seek = crate::internalkey::encode_seek(user, snapshot);
        let handle = match self.find_block_handle(&seek)? {
            Some(h) => h,
            None => return Ok(None),
        };
        let block = self.read_block(handle)?;
        let mut it = BlockIter::new(&block);
        it.seek(&seek)?;
        if it.valid() && user_key_of(it.key()) == user {
            let (stamp, kind_byte) =
                crate::internalkey::split_trailer(crate::internalkey::trailer_of(it.key()));
            let _ = stamp;
            match RecordKind::from_u8(kind_byte) {
                Some(RecordKind::Delete) => Ok(Some(Value::Delete)),
                Some(kind) => Ok(Some(Value::from_parts(kind, it.value()))),
                None => Err(Error::corrupt("segment entry has an unknown kind")),
            }
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internalkey::StampedKey;
    use crate::key::Key;

    fn build_segment(id: u64, n: usize, block_size: usize) -> Segment {
        let mut b = SegmentBuilder::new(id, block_size);
        for i in 0..n {
            let ik = StampedKey::new(Key::from(format!("key{i:05}").as_str()), 1, RecordKind::Put)
                .encode();
            b.add(&ik, format!("value-{i}").as_bytes());
        }
        Segment::from_bytes(id, b.finish()).unwrap()
    }

    #[test]
    fn get_across_many_blocks() {
        let seg = build_segment(7, 500, 128);
        assert_eq!(seg.id(), 7);
        assert_eq!(seg.entry_count(), 500);
        assert!(seg.block_handles().unwrap().len() > 1);
        for i in [0usize, 1, 199, 250, 499] {
            let v = seg.get(format!("key{i:05}").as_bytes(), 5).unwrap();
            assert_eq!(v, Some(Value::Put(format!("value-{i}").into_bytes())));
        }
        assert_eq!(seg.get(b"key99999", 5).unwrap(), None);
    }

    #[test]
    fn smallest_and_largest() {
        let seg = build_segment(1, 100, 128);
        assert_eq!(seg.smallest_user(), b"key00000");
        assert_eq!(seg.largest_user(), b"key00099");
    }

    #[test]
    fn overlap_detection() {
        let a = build_segment(1, 10, 128); // key00000..key00009
        assert!(a.overlaps_user(b"key00005", b"key10000"));
        assert!(!a.overlaps_user(b"key50000", b"key60000"));
    }

    #[test]
    fn filter_admits_present_and_rejects_most_absent() {
        let seg = build_segment(1, 200, 128);
        // Every key actually in the segment must pass the filter.
        for i in 0..200 {
            assert!(seg.may_contain(format!("key{i:05}").as_bytes()));
        }
        // Keys far outside the set are mostly rejected (a bloom has no false
        // negatives; a few false positives are allowed).
        let mut rejected = 0;
        for i in 0..200 {
            if !seg.may_contain(format!("absent{i:05}").as_bytes()) {
                rejected += 1;
            }
        }
        assert!(rejected > 180, "expected most absent keys rejected, got {rejected}/200");
    }

    #[test]
    fn corrupt_footer_is_error() {
        let seg = build_segment(1, 10, 128);
        let mut bytes = seg.data.clone();
        let n = bytes.len();
        bytes[n - 1] ^= 0xff; // trash the magic
        assert!(Segment::from_bytes(1, bytes).is_err());
    }
}
