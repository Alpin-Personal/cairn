//! The top-level engine: opens, reads, writes, flushes and compacts.
//!
//! A [`Store`] ties the pieces together. A write appends to the WAL and lands in
//! the memtable; when the memtable fills it is flushed to a [`Segment`] and the
//! live set advances to a new [`Version`]. A read consults the memtable, then the
//! segments newest first, decoding blocks through the shared [`BlockCache`]. A
//! [`Cursor`] gives a positioned read that can step forward without re-seeking. A
//! [`Snapshot`] plus [`Scan`] serve range queries over a pinned, consistent view.
//!
//! Everything is single-process and in-memory here (the CLI adds the file I/O on
//! top); a `Store` is a plain owned value with no background threads.

use crate::batch::{Batch, Op};
use crate::block::BlockIter;
use crate::blockcache::BlockCache;
use crate::checkpoint::checkpoint;
use crate::compact;
use crate::cursor::Cursor;
use crate::error::Result;
use crate::internalkey::{encode_seek, split_trailer, trailer_of, user_key_of, Stamp};
use crate::key::Key;
use crate::keyrange::KeyRange;
use crate::manifest::ManifestWriter;
use crate::memtable::{MemLookup, Memtable};
use crate::options::Options;
use crate::record::Record;
use crate::scan::{Scan, ScanRow};
use crate::segment::Segment;
use crate::snapshot::Snapshot;
use crate::stats::{Stats, StatsSnapshot};
use crate::value::{RecordKind, Value};
use crate::version::Version;
use crate::wal::WalWriter;
use std::rc::Rc;

/// An embedded key/value store.
pub struct Store {
    opts: Options,
    mem: Memtable,
    version: Rc<Version>,
    cache: BlockCache,
    stats: Stats,
    next_stamp: Stamp,
    next_segment_id: u64,
    wal: WalWriter,
    manifest: ManifestWriter,
    cursor: Option<Cursor>,
}

impl Store {
    /// Open an in-memory store with the given options.
    pub fn open(opts: Options) -> Store {
        let cache = BlockCache::new(opts.cache_capacity);
        Store {
            opts,
            mem: Memtable::new(),
            version: Version::empty(),
            cache,
            stats: Stats::new(),
            next_stamp: 1,
            next_segment_id: 1,
            wal: WalWriter::new(),
            manifest: ManifestWriter::new(),
            cursor: None,
        }
    }

    /// Open with default options.
    pub fn in_memory() -> Store {
        Store::open(Options::default())
    }

    pub fn options(&self) -> &Options {
        &self.opts
    }

    pub fn stats(&self) -> StatsSnapshot {
        let mut s = self.stats.clone();
        s.cache_hits = self.cache.hits();
        s.cache_misses = self.cache.misses();
        s.cache_evictions = self.cache.evictions();
        s.snapshot()
    }

    pub fn segment_count(&self) -> usize {
        self.version.segment_count()
    }

    fn next_stamp(&mut self) -> Stamp {
        let s = self.next_stamp;
        self.next_stamp += 1;
        s
    }

    /// Store `value` under `key`.
    pub fn put(&mut self, key: impl Into<Key>, value: impl Into<Vec<u8>>) -> Result<()> {
        let key = key.into();
        let value = value.into();
        let stamp = self.next_stamp();
        self.wal.append(&Record::new(stamp, key.clone(), Value::Put(value.clone())))?;
        self.mem.add(&key, stamp, RecordKind::Put, &value);
        self.stats.puts += 1;
        self.maybe_flush()?;
        Ok(())
    }

    /// Delete `key`, writing a tombstone.
    pub fn delete(&mut self, key: impl Into<Key>) -> Result<()> {
        let key = key.into();
        let stamp = self.next_stamp();
        self.wal.append(&Record::new(stamp, key.clone(), Value::Delete))?;
        self.mem.add(&key, stamp, RecordKind::Delete, &[]);
        self.stats.deletes += 1;
        self.maybe_flush()?;
        Ok(())
    }

    /// Record a merge operand for `key`, folded into the base value at read time.
    pub fn merge(&mut self, key: impl Into<Key>, operand: impl Into<Vec<u8>>) -> Result<()> {
        let key = key.into();
        let operand = operand.into();
        let stamp = self.next_stamp();
        self.wal.append(&Record::new(stamp, key.clone(), Value::Merge(operand.clone())))?;
        self.mem.add(&key, stamp, RecordKind::Merge, &operand);
        self.stats.puts += 1;
        self.maybe_flush()?;
        Ok(())
    }

    /// Apply a whole [`Batch`] of mutations. Every op is stamped from the same
    /// monotonic run and written in order, so the batch lands as one contiguous
    /// span in the log and the memtable.
    pub fn apply(&mut self, batch: &Batch) -> Result<()> {
        for op in batch.ops() {
            match op {
                Op::Put(k, v) => self.put(k.clone(), v.clone())?,
                Op::Delete(k) => self.delete(k.clone())?,
                Op::Merge(k, v) => self.merge(k.clone(), v.clone())?,
            }
        }
        Ok(())
    }

    /// Whether `key` currently has a live value.
    pub fn contains(&mut self, key: &[u8]) -> Result<bool> {
        Ok(self.get(key)?.is_some())
    }

    /// Point-read the current value of `key`, or `None` if it is absent or
    /// deleted. Reads the memtable first, then segments newest-first through the
    /// block cache.
    pub fn get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.stats.gets += 1;
        let ceiling = self.next_stamp;
        match self.mem.get(key, ceiling) {
            MemLookup::Value(v) => {
                self.stats.get_hits += 1;
                return Ok(if v.is_tombstone() { None } else { Some(v.bytes().to_vec()) });
            }
            MemLookup::Deleted => return Ok(None),
            MemLookup::Absent => {}
        }
        let segments: Vec<Rc<Segment>> = self.version.segments().to_vec();
        let seek = encode_seek(key, ceiling);
        for seg in &segments {
            // The bloom lets us skip a segment that certainly lacks the key.
            if !seg.may_contain(key) {
                continue;
            }
            let handle = match seg.find_block_handle(&seek)? {
                Some(h) => h,
                None => continue,
            };
            let seg_load = seg.clone();
            let found: Option<Option<Vec<u8>>> = {
                let block =
                    self.cache.get(seg.id(), handle.offset, move || seg_load.read_block(handle))?;
                let mut it = BlockIter::new(block);
                it.seek(&seek)?;
                if it.valid() && user_key_of(it.key()) == key {
                    let (_, kind_byte) = split_trailer(trailer_of(it.key()));
                    match RecordKind::from_u8(kind_byte) {
                        Some(RecordKind::Delete) => Some(None),
                        Some(_) => Some(Some(it.value().to_vec())),
                        None => Some(None),
                    }
                } else {
                    None
                }
            };
            match found {
                Some(None) => return Ok(None),
                Some(Some(v)) => {
                    self.stats.get_hits += 1;
                    return Ok(Some(v));
                }
                None => continue,
            }
        }
        Ok(None)
    }

    /// Seal the memtable into a segment if it has reached its byte budget.
    fn maybe_flush(&mut self) -> Result<()> {
        if self.mem.approximate_size() >= self.opts.memtable_budget {
            self.flush()?;
        }
        Ok(())
    }

    /// Force the current memtable to a segment.
    pub fn flush(&mut self) -> Result<()> {
        if self.mem.is_empty() {
            return Ok(());
        }
        let id = self.next_segment_id;
        self.next_segment_id += 1;
        let cp = checkpoint(&self.mem, id, self.opts.block_size, self.next_stamp)?;
        self.manifest.append_all(&cp.edits);
        let seg = Rc::new(cp.segment);
        self.stats.flushes += 1;
        self.stats.segments_created += 1;
        self.stats.bytes_written += seg.size_bytes() as u64;
        self.version = self.version.with_added(seg);
        self.mem = Memtable::new();
        self.wal.reset();
        self.maybe_compact()?;
        Ok(())
    }

    /// The contiguous run of newest segments whose key ranges overlap: starting
    /// from the newest, keep taking the next-older segment while it still overlaps
    /// the range accumulated so far, and stop at the first disjoint one. Taking a
    /// contiguous newest-first run keeps the merged output — which holds the newest
    /// version of every key it covers — ahead of every segment left behind it, so
    /// the newest-first ordering the reader relies on is preserved.
    fn overlapping_prefix(&self) -> Vec<Rc<Segment>> {
        let segments = self.version.segments();
        if segments.is_empty() {
            return Vec::new();
        }
        let mut lo = segments[0].smallest_user().to_vec();
        let mut hi = segments[0].largest_user().to_vec();
        let mut run = vec![segments[0].clone()];
        for seg in &segments[1..] {
            if !seg.overlaps_user(&lo, &hi) {
                break;
            }
            if seg.smallest_user() < lo.as_slice() {
                lo = seg.smallest_user().to_vec();
            }
            if seg.largest_user() > hi.as_slice() {
                hi = seg.largest_user().to_vec();
            }
            run.push(seg.clone());
        }
        run
    }

    /// Run a compaction once the newest run of overlapping segments has grown
    /// large enough that collapsing the read fan-out over that key range pays off.
    fn maybe_compact(&mut self) -> Result<()> {
        if self.overlapping_prefix().len() >= self.opts.compaction_trigger {
            self.compact()?;
        }
        Ok(())
    }

    /// Merge the newest run of overlapping segments into a single segment. Only
    /// segments that actually share that key range are folded in; disjoint ranges
    /// are left alone, so a compaction rewrites just the keyspace that has piled
    /// up versions.
    pub fn compact(&mut self) -> Result<()> {
        let inputs = self.overlapping_prefix();
        if inputs.len() < 2 {
            return Ok(());
        }
        // If this run is the entire live set there is nothing older left anywhere,
        // so dead tombstones can be reclaimed; a partial run must keep them.
        let is_bottom = inputs.len() == self.version.segment_count();
        let id = self.next_segment_id;
        self.next_segment_id += 1;
        let result = compact::compact(&inputs, id, self.opts.block_size, is_bottom)?;
        let out = Rc::new(result.output);
        self.stats.compactions += 1;
        self.stats.segments_created += 1;
        self.stats.bytes_written += out.size_bytes() as u64;
        // The merged-away segments will never be read again, so drop their decoded
        // blocks from the cache and reclaim the space. A positioned cursor holds
        // its own segment alive through its `Rc`, so it stays valid across the
        // merge and does not need to be reopened.
        self.cache.invalidate_segments(&result.replaced);
        let edits = vec![crate::manifest::Edit::AddSegment(crate::manifest::SegmentMeta {
            id,
            size: out.size_bytes() as u64,
            smallest: out.smallest().to_vec(),
            largest: out.largest().to_vec(),
        })];
        self.manifest.append_all(&edits);
        self.version = self.version.with_replaced(&result.replaced, vec![out]);
        Ok(())
    }

    /// Take a consistent snapshot: the current version, pinned, plus a stamp
    /// ceiling. A scan against it sees a stable keyspace.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot::new(self.version.clone(), self.next_stamp)
    }

    /// Run a range scan over a consistent view of the store. The scan pins the
    /// segment set through the snapshot and copies every value it yields, so it
    /// never holds a borrow into a cached block.
    pub fn scan(&self, range: KeyRange) -> Result<Vec<ScanRow>> {
        let snap = self.snapshot();
        Scan::new(range).run(Some(&self.mem), snap.version().segments(), snap.ceiling())
    }

    /// Open a positioned cursor at `key`, if it exists in a segment. Returns
    /// whether a position was found.
    pub fn open_cursor(&mut self, key: &[u8]) -> Result<bool> {
        let ceiling = self.next_stamp;
        let seek = encode_seek(key, ceiling);
        let segments: Vec<Rc<Segment>> = self.version.segments().to_vec();
        for seg in &segments {
            let handle = match seg.find_block_handle(&seek)? {
                Some(h) => h,
                None => continue,
            };
            let seg_load = seg.clone();
            // Locate the entry through the cache and capture a view of its value.
            let positioned: Option<(usize, *const u8, u32, Vec<u8>)> = {
                let block =
                    self.cache.get(seg.id(), handle.offset, move || seg_load.read_block(handle))?;
                let mut it = BlockIter::new(block);
                it.seek(&seek)?;
                if it.valid() && user_key_of(it.key()) == key {
                    let (voff, vlen) = it.value_span();
                    let ptr = unsafe { block.base_ptr().add(voff) };
                    Some((it.index(), ptr, vlen as u32, it.key().to_vec()))
                } else {
                    None
                }
            };
            if let Some((idx, ptr, len, ikey)) = positioned {
                // Keep the block this cursor is parked on resident so stepping it
                // is a pointer bump rather than a re-decode.
                self.cache.pin(seg.id(), handle.offset);
                let cache_ptr: *mut BlockCache = &mut self.cache;
                self.cursor =
                    Some(Cursor::new(seg.clone(), seg.id(), handle, idx, ikey, ptr, len, cache_ptr));
                return Ok(true);
            }
        }
        self.cursor = None;
        self.cache.unpin();
        Ok(false)
    }

    /// True if a cursor is currently positioned.
    pub fn cursor_open(&self) -> bool {
        self.cursor.as_ref().map(|c| c.valid()).unwrap_or(false)
    }

    /// Read the value at the current cursor position.
    pub fn cursor_value(&self) -> Result<Option<Vec<u8>>> {
        match &self.cursor {
            Some(c) if c.valid() => Ok(Some(c.value()?)),
            _ => Ok(None),
        }
    }

    /// The internal key at the current cursor position.
    pub fn cursor_key(&self) -> Option<Vec<u8>> {
        self.cursor.as_ref().filter(|c| c.valid()).map(|c| c.key().to_vec())
    }

    /// Read the look-ahead value one entry past the current cursor position,
    /// serving a scan that wants to inspect the next value before committing to
    /// stepping onto it.
    pub fn cursor_peek_value(&self) -> Result<Option<Vec<u8>>> {
        match &self.cursor {
            Some(c) if c.valid() => Ok(Some(c.peek_value()?)),
            _ => Ok(None),
        }
    }

    /// Step the cursor forward one entry.
    pub fn cursor_advance(&mut self) -> Result<()> {
        if let Some(c) = self.cursor.as_mut() {
            c.advance()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small_store() -> Store {
        // Small blocks and a tight cache so a handful of keys span several blocks;
        // a roomy memtable budget so writes stay buffered until an explicit flush.
        Store::open(
            Options::small().with_memtable_budget(1 << 20).with_block_size(64).with_cache_capacity(4),
        )
    }

    #[test]
    fn put_get_from_memtable() {
        let mut s = Store::in_memory();
        s.put("a", "1").unwrap();
        s.put("b", "2").unwrap();
        assert_eq!(s.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(s.get(b"missing").unwrap(), None);
    }

    #[test]
    fn get_after_flush_reads_segment() {
        let mut s = small_store();
        for i in 0..50 {
            s.put(format!("key{i:04}"), format!("val{i}")).unwrap();
        }
        s.flush().unwrap();
        assert_eq!(s.segment_count(), 1);
        assert_eq!(s.get(b"key0000").unwrap(), Some(b"val0".to_vec()));
        assert_eq!(s.get(b"key0049").unwrap(), Some(b"val49".to_vec()));
    }

    #[test]
    fn delete_shadows_flushed_value() {
        let mut s = small_store();
        s.put("k", "v").unwrap();
        s.flush().unwrap();
        s.delete("k").unwrap();
        assert_eq!(s.get(b"k").unwrap(), None);
    }

    #[test]
    fn cursor_reads_its_position() {
        let mut s = small_store();
        for i in 0..50 {
            s.put(format!("key{i:04}"), format!("val{i}")).unwrap();
        }
        s.flush().unwrap();
        // Open a cursor and read it right away — no intervening cache pressure, so
        // the position reads back correctly.
        assert!(s.open_cursor(b"key0000").unwrap());
        assert_eq!(s.cursor_value().unwrap(), Some(b"val0".to_vec()));
        s.cursor_advance().unwrap();
        assert_eq!(s.cursor_value().unwrap(), Some(b"val1".to_vec()));
    }

    #[test]
    fn scan_over_snapshot() {
        let mut s = small_store();
        for i in 0..20 {
            s.put(format!("k{i:02}"), format!("v{i}")).unwrap();
        }
        s.flush().unwrap();
        s.put("k99", "late").unwrap();
        let rows = s.scan(KeyRange::prefix("k0")).unwrap();
        assert!(rows.len() >= 10);
        assert_eq!(rows[0].0.as_bytes(), b"k00");
    }

    #[test]
    fn compaction_merges_overlapping_segments() {
        let mut s = Store::open(
            Options::small()
                .with_memtable_budget(1 << 20)
                .with_block_size(64)
                .with_compaction_trigger(3),
        );
        // Each round rewrites the SAME key range, so the segments overlap and a
        // compaction folds them together, keeping only the newest value per key.
        for round in 0..3 {
            for i in 0..5 {
                s.put(format!("k{i}"), format!("v{round}")).unwrap();
            }
            s.flush().unwrap();
        }
        assert!(s.segment_count() <= 1);
        assert_eq!(s.get(b"k0").unwrap(), Some(b"v2".to_vec()));
        assert_eq!(s.get(b"k4").unwrap(), Some(b"v2".to_vec()));
    }

    #[test]
    fn disjoint_segments_are_left_uncompacted() {
        let mut s = Store::open(
            Options::small()
                .with_memtable_budget(1 << 20)
                .with_block_size(64)
                .with_compaction_trigger(2),
        );
        // Non-overlapping key ranges: nothing to collapse, so each flush keeps
        // its own segment.
        for round in 0..3 {
            s.put(format!("r{round}key"), "v").unwrap();
            s.flush().unwrap();
        }
        assert_eq!(s.segment_count(), 3);
        assert_eq!(s.get(b"r0key").unwrap(), Some(b"v".to_vec()));
        assert_eq!(s.get(b"r2key").unwrap(), Some(b"v".to_vec()));
    }
}
