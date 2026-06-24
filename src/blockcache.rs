//! A fixed-capacity LRU cache of decoded data blocks.
//!
//! Decoding a block — walking its prefix-compressed entries — is work worth
//! doing once. The cache keeps the most recently used decoded [`Block`]s
//! resident, keyed by `(segment id, block offset)`, so a repeated read of the
//! same block skips the decode. It owns each block as a `Box<Block>`; when a miss
//! arrives and the cache is already at capacity, the least-recently-used block is
//! evicted and its owned buffer dropped to make room.
//!
//! Capacity is small by design — a handful of blocks — so hot blocks stay while
//! a scan over cold data does not blow the working set away. Recency is tracked
//! with a monotonic clock rather than a linked list: each access stamps the
//! block with the current tick, and eviction drops the block with the smallest
//! tick.

use crate::block::Block;
use crate::error::Result;

/// One resident block plus its cache key and last-use tick.
struct CacheSlot {
    seg_id: u64,
    off: u64,
    block: Box<Block>,
    tick: u64,
}

/// A bounded LRU over decoded blocks.
pub struct BlockCache {
    slots: Vec<CacheSlot>,
    cap: usize,
    clock: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    /// The block a positioned cursor is currently parked on, kept resident so
    /// stepping it stays a pointer bump instead of a fresh decode. Held out of
    /// the LRU victim choice while it is set.
    pinned: Option<(u64, u64)>,
}

impl BlockCache {
    /// A cache holding at most `cap` decoded blocks (at least one).
    pub fn new(cap: usize) -> BlockCache {
        BlockCache {
            slots: Vec::new(),
            cap: cap.max(1),
            clock: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            pinned: None,
        }
    }

    /// Keep the block at `(seg_id, off)` resident: it is the one a live cursor is
    /// parked on, so it should not be evicted out from under the cursor's hot
    /// stepping path.
    pub fn pin(&mut self, seg_id: u64, off: u64) {
        self.pinned = Some((seg_id, off));
    }

    /// Release the pin (the cursor moved off this block or closed).
    pub fn unpin(&mut self) {
        self.pinned = None;
    }

    /// Drop every cached block belonging to any of `seg_ids`. Compaction calls
    /// this for the segments it has merged away: those segments will never be
    /// read again, so their decoded blocks are dead weight and are reclaimed.
    pub fn invalidate_segments(&mut self, seg_ids: &[u64]) {
        self.slots.retain(|s| !seg_ids.contains(&s.seg_id));
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn hits(&self) -> u64 {
        self.hits
    }

    pub fn misses(&self) -> u64 {
        self.misses
    }

    pub fn evictions(&self) -> u64 {
        self.evictions
    }

    pub fn contains(&self, seg_id: u64, off: u64) -> bool {
        self.index_of(seg_id, off).is_some()
    }

    fn index_of(&self, seg_id: u64, off: u64) -> Option<usize> {
        self.slots.iter().position(|s| s.seg_id == seg_id && s.off == off)
    }

    /// Fetch the decoded block for `(seg_id, off)`, decoding it with `loader` on a
    /// miss. On a hit the block's recency is refreshed; on a miss, if the cache is
    /// full, the least-recently-used block is evicted (and its buffer freed)
    /// before the freshly decoded one is inserted.
    pub fn get(
        &mut self,
        seg_id: u64,
        off: u64,
        loader: impl FnOnce() -> Result<Block>,
    ) -> Result<&Block> {
        self.clock += 1;
        if let Some(i) = self.index_of(seg_id, off) {
            self.slots[i].tick = self.clock;
            self.hits += 1;
            return Ok(&self.slots[i].block);
        }
        self.misses += 1;
        let block = loader()?;
        if self.slots.len() >= self.cap {
            self.evict_lru();
        }
        self.slots.push(CacheSlot { seg_id, off, block: Box::new(block), tick: self.clock });
        Ok(&self.slots.last().unwrap().block)
    }

    /// Drop the least-recently-used slot, freeing its block buffer. The pinned
    /// block (the one a cursor is parked on) is held out of the victim choice.
    fn evict_lru(&mut self) {
        let mut victim: Option<usize> = None;
        let mut oldest = u64::MAX;
        for (i, s) in self.slots.iter().enumerate() {
            if self.pinned == Some((s.seg_id, s.off)) {
                continue;
            }
            if s.tick < oldest {
                oldest = s.tick;
                victim = Some(i);
            }
        }
        // Removing the slot drops its `Box<Block>`, releasing the decoded buffer.
        if let Some(v) = victim {
            self.slots.swap_remove(v);
            self.evictions += 1;
        }
    }

    /// Drop every resident block, e.g. when a store closes.
    pub fn clear(&mut self) {
        self.slots.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blockbuilder::BlockBuilder;
    use crate::internalkey::StampedKey;
    use crate::key::Key;
    use crate::value::RecordKind;

    fn make_block(tag: &str) -> Block {
        let mut b = BlockBuilder::new();
        for i in 0..4 {
            let ik = StampedKey::new(Key::from(format!("{tag}{i}").as_str()), 1, RecordKind::Put)
                .encode();
            b.add(&ik, b"v");
        }
        Block::from_bytes(b.finish()).unwrap()
    }

    #[test]
    fn hit_then_miss_accounting() {
        let mut c = BlockCache::new(4);
        // First access to (1,0) is a miss.
        let _ = c.get(1, 0, || Ok(make_block("a"))).unwrap();
        assert_eq!(c.misses(), 1);
        // Second is a hit.
        let _ = c.get(1, 0, || panic!("should not reload")).unwrap();
        assert_eq!(c.hits(), 1);
        assert_eq!(c.len(), 1);
    }

    #[test]
    fn lru_evicts_the_oldest() {
        let mut c = BlockCache::new(2);
        let _ = c.get(1, 0, || Ok(make_block("a"))).unwrap(); // tick 1
        let _ = c.get(1, 1, || Ok(make_block("b"))).unwrap(); // tick 2
        // Touch (1,0) so it becomes the most recent.
        let _ = c.get(1, 0, || panic!()).unwrap(); // tick 3
        // Inserting a third block evicts the LRU, which is now (1,1).
        let _ = c.get(1, 2, || Ok(make_block("c"))).unwrap(); // tick 4, evict (1,1)
        assert_eq!(c.evictions(), 1);
        assert!(c.contains(1, 0));
        assert!(!c.contains(1, 1));
        assert!(c.contains(1, 2));
    }

    #[test]
    fn capacity_is_respected() {
        let mut c = BlockCache::new(3);
        for off in 0..10 {
            let _ = c.get(1, off, || Ok(make_block("x"))).unwrap();
        }
        assert!(c.len() <= 3);
        assert_eq!(c.evictions(), 7);
    }
}
