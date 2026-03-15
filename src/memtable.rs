//! The in-memory write buffer.
//!
//! Every write first appends to the WAL (for durability) and then lands here, in
//! a [`Memtable`]: a [`SkipList`] keyed by encoded internal key over an [`Arena`]
//! that holds the value payloads. Because the skip list is ordered by the
//! internal-key comparator, the newest version of a key sits first in its run,
//! so a point read is a single seek and a flush is a single in-order walk that
//! drops straight into a segment.
//!
//! When the accumulated byte budget is reached the memtable is *sealed* — made
//! immutable — and a fresh one takes over writes while the sealed one is flushed
//! in the background of a `flush()` call. Sealing is why the size accounting
//! here has to be honest: it is the trigger for turning memory into a segment.

use crate::arena::{Arena, Span};
use crate::internalkey::{compare_encoded, encode_seek, user_key_of, StampedKey, Stamp};
use crate::key::Key;
use crate::skiplist::SkipList;
use crate::value::{RecordKind, Value};

/// The per-key payload the skip list stores: the record kind plus a span into
/// the arena holding the value bytes (empty for a tombstone).
#[derive(Clone, Copy)]
struct Slot {
    kind: RecordKind,
    value: Span,
}

/// The outcome of a point lookup in one memtable.
pub enum MemLookup {
    /// A live value (or a merge operand) for the key.
    Value(Value),
    /// A tombstone: the key is deleted at or below the snapshot. The caller must
    /// stop looking in older levels.
    Deleted,
    /// No version of the key is buffered here; keep searching lower levels.
    Absent,
}

/// A sorted, in-memory buffer of stamped writes.
pub struct Memtable {
    list: SkipList<Slot>,
    arena: Arena,
    /// Approximate bytes held, counting keys, values and per-entry overhead.
    mem_used: usize,
    entries: usize,
}

impl Default for Memtable {
    fn default() -> Memtable {
        Memtable::new()
    }
}

impl Memtable {
    pub fn new() -> Memtable {
        Memtable { list: SkipList::new(compare_encoded), arena: Arena::new(), mem_used: 0, entries: 0 }
    }

    /// The approximate heap footprint, the quantity compared against the flush
    /// budget.
    pub fn approximate_size(&self) -> usize {
        self.mem_used
    }

    pub fn entry_count(&self) -> usize {
        self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries == 0
    }

    /// Buffer one stamped write. A later write to the same key with a higher
    /// stamp simply inserts ahead of the older one in the ordered list; the old
    /// version stays until the memtable is flushed and compaction drops it.
    pub fn add(&mut self, key: &Key, stamp: Stamp, kind: RecordKind, value: &[u8]) {
        let ikey = StampedKey::new(key.clone(), stamp, kind).encode();
        let span = if kind.has_payload() { self.arena.alloc(value) } else { Span::EMPTY };
        // A distinct (key, stamp) is always a new node; overwriting only happens
        // if the exact same internal key is written twice, which the store's
        // monotonic stamp prevents. Count either way.
        self.mem_used += ikey.len() + span.len() + SLOT_OVERHEAD;
        self.list.insert(ikey, Slot { kind, value: span });
        self.entries += 1;
    }

    /// Look up `user` as of `snapshot`: the newest version with a stamp no
    /// greater than the snapshot.
    pub fn get(&self, user: &[u8], snapshot: Stamp) -> MemLookup {
        let seek = encode_seek(user, snapshot);
        let cur = self.list.seek(&seek);
        match (cur.key(), cur.value()) {
            (Some(k), Some(slot)) if user_key_of(k) == user => match slot.kind {
                RecordKind::Delete => MemLookup::Deleted,
                kind => MemLookup::Value(Value::from_parts(kind, self.arena.bytes(slot.value))),
            },
            _ => MemLookup::Absent,
        }
    }

    /// Walk every buffered entry in internal-key order, newest version of each
    /// key first, yielding `(encoded internal key, value)`. The segment flush and
    /// the merge iterator both consume this.
    pub fn for_each<F: FnMut(&[u8], &Value)>(&self, mut f: F) {
        let mut cur = self.list.cursor();
        while cur.valid() {
            let k = cur.key().unwrap();
            let slot = cur.value().unwrap();
            let value = Value::from_parts(slot.kind, self.arena.bytes(slot.value));
            f(k, &value);
            cur.advance();
        }
    }

    /// Collect the entries into an owned, sorted vector. Used by the flush path,
    /// which needs to hand a stable slice to the segment builder.
    pub fn drain_sorted(&self) -> Vec<(Vec<u8>, Value)> {
        let mut out = Vec::with_capacity(self.entries);
        self.for_each(|k, v| out.push((k.to_vec(), v.clone())));
        out
    }
}

/// Bytes charged per entry on top of the key and value, standing in for the
/// skip-list node and arena bookkeeping.
const SLOT_OVERHEAD: usize = 24;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_stamp_wins_on_get() {
        let mut m = Memtable::new();
        m.add(&Key::from("k"), 1, RecordKind::Put, b"old");
        m.add(&Key::from("k"), 3, RecordKind::Put, b"new");
        match m.get(b"k", 5) {
            MemLookup::Value(Value::Put(v)) => assert_eq!(v, b"new"),
            _ => panic!("expected the newest value"),
        }
    }

    #[test]
    fn snapshot_reads_the_old_value() {
        let mut m = Memtable::new();
        m.add(&Key::from("k"), 1, RecordKind::Put, b"old");
        m.add(&Key::from("k"), 3, RecordKind::Put, b"new");
        // As of stamp 2 only the stamp-1 write is visible.
        match m.get(b"k", 2) {
            MemLookup::Value(Value::Put(v)) => assert_eq!(v, b"old"),
            _ => panic!("expected the snapshot value"),
        }
    }

    #[test]
    fn tombstone_reads_as_deleted() {
        let mut m = Memtable::new();
        m.add(&Key::from("k"), 1, RecordKind::Put, b"v");
        m.add(&Key::from("k"), 2, RecordKind::Delete, b"");
        assert!(matches!(m.get(b"k", 5), MemLookup::Deleted));
    }

    #[test]
    fn absent_key() {
        let m = Memtable::new();
        assert!(matches!(m.get(b"missing", 9), MemLookup::Absent));
    }

    #[test]
    fn drain_is_sorted_newest_first() {
        let mut m = Memtable::new();
        m.add(&Key::from("b"), 1, RecordKind::Put, b"1");
        m.add(&Key::from("a"), 1, RecordKind::Put, b"2");
        m.add(&Key::from("a"), 5, RecordKind::Put, b"3");
        let drained = m.drain_sorted();
        // "a" entries come before "b", and within "a" the stamp-5 version first.
        assert_eq!(user_key_of(&drained[0].0), b"a");
        assert_eq!(drained[0].1, Value::Put(b"3".to_vec()));
        assert_eq!(drained[1].1, Value::Put(b"2".to_vec()));
        assert_eq!(user_key_of(&drained[2].0), b"b");
    }
}
