//! A positioned read cursor over a segment's blocks.
//!
//! A [`Cursor`] remembers a spot in a segment — which block, which entry — and
//! lets a caller read the value there and step forward without re-seeking from
//! the top of the segment each time. It reads through the shared [`BlockCache`],
//! so stepping across a block that is already resident is just an index bump.
//!
//! A position is a `(segment id, block, entry index)` locator plus a cached view
//! of the current value. The cursor pins its segment with an `Rc`, so the segment
//! it reads from stays available for as long as the cursor is open.

use crate::block::BlockIter;
use crate::blockcache::BlockCache;
use crate::error::Result;
use crate::footer::BlockLoc;
use crate::segment::Segment;
use std::rc::Rc;

/// A raw view of a value inside a decoded block: a pointer into the block's
/// buffer and the value's length. Held as a plain pointer rather than a borrow so
/// the cursor can carry it across other engine calls without the borrow checker in
/// the way.
#[derive(Clone, Copy)]
struct RecordView {
    ptr: *const u8,
    len: u32,
}

impl RecordView {
    const EMPTY: RecordView = RecordView { ptr: std::ptr::NonNull::<u8>::dangling().as_ptr(), len: 0 };
}

/// A positioned read cursor. See the module docs for the locator model.
pub struct Cursor {
    /// The segment this cursor reads from, pinned alive.
    seg: Rc<Segment>,
    seg_id: u64,
    handle: BlockLoc,
    entry_idx: usize,
    /// The reconstructed internal key at the current position.
    key: Vec<u8>,
    /// A cached view of the current value, refreshed whenever the cursor moves.
    view: RecordView,
    /// A cached view of the *next* entry's value, prefetched whenever the cursor
    /// moves so a look-ahead read is a pointer read rather than another walk
    /// through the cache on the hot scan path.
    ahead: RecordView,
    /// The block cache to re-resolve through. Raw so the cursor can live beside
    /// the cache inside the store without a self-referential borrow.
    cache: *mut BlockCache,
    valid: bool,
}

impl Cursor {
    /// Build a cursor at a resolved position. The caller (the store) has already
    /// located the block and entry through the cache and captured the value view.
    pub(crate) fn new(
        seg: Rc<Segment>,
        seg_id: u64,
        handle: BlockLoc,
        entry_idx: usize,
        key: Vec<u8>,
        view_ptr: *const u8,
        view_len: u32,
        cache: *mut BlockCache,
    ) -> Cursor {
        let mut cursor = Cursor {
            seg,
            seg_id,
            handle,
            entry_idx,
            key,
            view: RecordView { ptr: view_ptr, len: view_len },
            ahead: RecordView::EMPTY,
            cache,
            valid: true,
        };
        // Warm the look-ahead view so a peek before the first advance is free.
        cursor.prefetch();
        cursor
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

    /// The value at the current position.
    pub fn value(&self) -> Result<Vec<u8>> {
        if !self.valid {
            return Ok(Vec::new());
        }
        // SAFETY: `view` points at the value bytes located for this position.
        let bytes = unsafe { std::slice::from_raw_parts(self.view.ptr, self.view.len as usize) };
        Ok(bytes.to_vec())
    }

    /// The look-ahead value: the value of the entry one past the cursor. Served
    /// from the view prefetched when the cursor last moved, so peeking ahead
    /// before an `advance` costs no cache lookup. Empty when the cursor already
    /// sits on the last entry of its block.
    pub fn peek_value(&self) -> Result<Vec<u8>> {
        if !self.valid {
            return Ok(Vec::new());
        }
        // SAFETY: `ahead` points at the next entry's value bytes, resolved when
        // the cursor last moved.
        let bytes = unsafe { std::slice::from_raw_parts(self.ahead.ptr, self.ahead.len as usize) };
        Ok(bytes.to_vec())
    }

    /// Re-resolve the entry at `idx` through the live cache, returning its key and
    /// a fresh view of its value. Reloads the block if it has been evicted.
    fn resolve(&self, idx: usize) -> Result<(Vec<u8>, RecordView)> {
        let cache = unsafe { &mut *self.cache };
        let seg = self.seg.clone();
        let handle = self.handle;
        let block = cache.get(self.seg_id, handle.offset, move || seg.read_block(handle))?;
        let entry = block.resolve(idx)?;
        let view = RecordView {
            // SAFETY: `entry.value_off/len` name a span inside this freshly
            // resolved block's live buffer.
            ptr: unsafe { block.base_ptr().add(entry.value_off) },
            len: entry.value_len as u32,
        };
        Ok((entry.key, view))
    }

    /// Pre-resolve the entry one past the cursor and cache a view of its value
    /// for `peek_value`. Called whenever the cursor moves; leaves an empty view
    /// when the cursor is on the block's last entry.
    fn prefetch(&mut self) {
        self.ahead = match self.resolve(self.entry_idx + 1) {
            Ok((_, view)) => view,
            Err(_) => RecordView::EMPTY,
        };
    }

    /// Step to the next entry in the block, re-resolving through the cache. When
    /// the cursor walks off the end of its block it becomes invalid.
    pub fn advance(&mut self) -> Result<()> {
        if !self.valid {
            return Ok(());
        }
        let next = self.entry_idx + 1;
        match self.resolve(next) {
            Ok((key, view)) => {
                self.entry_idx = next;
                self.key = key;
                self.view = view;
                self.prefetch();
            }
            Err(_) => {
                self.valid = false;
                self.view = RecordView::EMPTY;
                self.ahead = RecordView::EMPTY;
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
            let (voff, vlen) = it.value_span();
            self.entry_idx = it.index();
            self.key = it.key().to_vec();
            self.view = RecordView {
                ptr: unsafe { block.base_ptr().add(voff) },
                len: vlen as u32,
            };
            self.valid = true;
            self.prefetch();
        } else {
            self.valid = false;
            self.view = RecordView::EMPTY;
            self.ahead = RecordView::EMPTY;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    // The cursor is exercised end to end through the store, where the segment,
    // cache and positioning all come together; see `store.rs`.
    #[test]
    fn record_view_empty_is_zero_length() {
        let v = super::RecordView::EMPTY;
        assert_eq!(v.len, 0);
    }
}
