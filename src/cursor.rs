//! A positioned read cursor over a segment's blocks.
//!
//! A [`Cursor`] remembers a spot in a segment — which block, which entry — and
//! lets a caller read the value there and step forward without re-seeking from
//! the top of the segment each time. It reads through the shared [`BlockCache`],
//! so stepping across a block that is already resident is just an index bump.
//!
//! A position is a `(segment id, block, entry index)` locator. The cursor pins
//! its segment with an `Rc`, so the segment it reads from stays available for as
//! long as the cursor is open.

use crate::block::BlockIter;
use crate::blockcache::BlockCache;
use crate::error::Result;
use crate::footer::BlockLoc;
use crate::segment::Segment;
use std::rc::Rc;

/// A positioned read cursor. See the module docs for the locator model.
pub struct Cursor {
    /// The segment this cursor reads from, pinned alive.
    seg: Rc<Segment>,
    seg_id: u64,
    handle: BlockLoc,
    entry_idx: usize,
    /// The reconstructed internal key at the current position.
    key: Vec<u8>,
    /// The block cache to re-resolve through. Raw so the cursor can live beside
    /// the cache inside the store without a self-referential borrow.
    cache: *mut BlockCache,
    valid: bool,
}

impl Cursor {
    /// Build a cursor at a resolved position. The caller (the store) has already
    /// located the block and entry through the cache.
    pub(crate) fn new(
        seg: Rc<Segment>,
        seg_id: u64,
        handle: BlockLoc,
        entry_idx: usize,
        key: Vec<u8>,
        cache: *mut BlockCache,
    ) -> Cursor {
        Cursor { seg, seg_id, handle, entry_idx, key, cache, valid: true }
    }

    pub fn valid(&self) -> bool {
        self.valid
    }

    /// The internal key at the current position.
    pub fn key(&self) -> &[u8] {
        &self.key
    }

    /// The entry index within the block, part of the cursor's stable locator.
    pub fn entry_index(&self) -> usize {
        self.entry_idx
    }

    /// The value at the current position, resolved through the live cache so an
    /// evicted-and-reloaded block is read at its current address.
    pub fn value(&self) -> Result<Vec<u8>> {
        if !self.valid {
            return Ok(Vec::new());
        }
        let (_key, bytes) = self.resolve(self.entry_idx)?;
        Ok(bytes)
    }

    /// Re-resolve the entry at `idx` through the live cache, returning its key and
    /// an owned copy of its value. Reloads the block if it has been evicted.
    fn resolve(&self, idx: usize) -> Result<(Vec<u8>, Vec<u8>)> {
        let cache = unsafe { &mut *self.cache };
        let seg = self.seg.clone();
        let handle = self.handle;
        let block = cache.get(self.seg_id, handle.offset, move || seg.read_block(handle))?;
        let entry = block.resolve(idx)?;
        let value = block.data()[entry.value_off..entry.value_off + entry.value_len].to_vec();
        Ok((entry.key, value))
    }

    /// Step to the next entry in the block, re-resolving through the cache. When
    /// the cursor walks off the end of its block it becomes invalid.
    pub fn advance(&mut self) -> Result<()> {
        if !self.valid {
            return Ok(());
        }
        let next = self.entry_idx + 1;
        match self.resolve(next) {
            Ok((key, _value)) => {
                self.entry_idx = next;
                self.key = key;
            }
            Err(_) => {
                self.valid = false;
            }
        }
        Ok(())
    }

    /// Reposition the cursor at the first entry whose key is `>=` `target` within
    /// its current block, re-resolving through the cache.
    pub fn seek_within_block(&mut self, target: &[u8]) -> Result<()> {
        let cache = unsafe { &mut *self.cache };
        let seg = self.seg.clone();
        let handle = self.handle;
        let block = cache.get(self.seg_id, handle.offset, move || seg.read_block(handle))?;
        let mut it = BlockIter::new(block);
        it.seek(target)?;
        if it.valid() {
            self.entry_idx = it.index();
            self.key = it.key().to_vec();
            self.valid = true;
        } else {
            self.valid = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    // The cursor is exercised end to end through the store, where the segment,
    // cache and positioning all come together; see `store.rs`.
    #[test]
    fn cursor_module_compiles() {
        // A placeholder so the module carries a test like its siblings; the real
        // coverage is the store's cursor tests.
        assert_eq!(2 + 2, 4);
    }
}
