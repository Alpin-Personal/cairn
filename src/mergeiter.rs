//! The k-way merge that turns many sorted sources into one ordered stream.
//!
//! A read has to consider several sorted sources at once: the memtable and every
//! live segment. Each is individually sorted by internal key, so merging them is
//! a repeated "pick the smallest current head". [`MergeIter`] does exactly that
//! over a set of [`EntrySource`]s, emitting every version of every key in
//! internal-key order — which, because the comparator sorts a key's newest stamp
//! first, means the authoritative version of each key is the first one seen.
//!
//! The collapse from "all versions" to "the one live value per key visible at a
//! snapshot" lives in [`MergeIter::next_live`]: it remembers the last user key it
//! decided, skips a stamp above the snapshot ceiling, and drops a value that a
//! tombstone shadows.
//!
//! Every source here is materialized into owned [`Entry`] values up front. That
//! is deliberate: a scan copies the entries it will read out of the segment
//! buffers, so it never holds a borrowed view into a cached block and can never
//! be caught by a block eviction — the merge path is structurally decoupled from
//! the block cache.

use crate::error::Result;
use crate::internalkey::{compare_encoded, split_trailer, trailer_of, user_key_of, Stamp};
use crate::memtable::Memtable;
use crate::segment::Segment;
use crate::value::Value;
use std::cmp::Ordering;

/// One decoded record: its encoded internal key and its value.
#[derive(Clone, Debug)]
pub struct Entry {
    pub ikey: Vec<u8>,
    pub value: Value,
}

/// A live value produced by a collapsed scan: the user key and its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveEntry {
    pub user: Vec<u8>,
    pub value: Value,
}

/// A sorted source of entries the merge can draw from.
pub trait EntrySource {
    /// The encoded internal key of the current head, or `None` at the end.
    fn peek(&self) -> Option<&[u8]>;
    /// Consume and return the current head, advancing the source.
    fn take(&mut self) -> Option<Entry>;
}

/// The simplest source: a pre-sorted, owned vector of entries.
pub struct VecSource {
    entries: Vec<Entry>,
    pos: usize,
}

impl VecSource {
    pub fn new(entries: Vec<Entry>) -> VecSource {
        VecSource { entries, pos: 0 }
    }

    /// Materialize a memtable's entries (already newest-first) as a source.
    pub fn from_memtable(mem: &Memtable) -> VecSource {
        let mut entries = Vec::with_capacity(mem.entry_count());
        mem.for_each(|ikey, value| {
            entries.push(Entry { ikey: ikey.to_vec(), value: value.clone() });
        });
        VecSource::new(entries)
    }

    /// Materialize every entry of a segment, block by block, in key order.
    pub fn from_segment(seg: &Segment) -> Result<VecSource> {
        let mut entries = Vec::new();
        for handle in seg.block_handles()? {
            let block = seg.read_block(handle)?;
            let mut it = crate::block::BlockIter::new(&block);
            it.seek_to_first()?;
            while it.valid() {
                let ikey = it.key().to_vec();
                let (_, kind_byte) = split_trailer(trailer_of(&ikey));
                let value = match crate::value::RecordKind::from_u8(kind_byte) {
                    Some(crate::value::RecordKind::Delete) => Value::Delete,
                    Some(kind) => Value::from_parts(kind, it.value()),
                    None => Value::Delete,
                };
                entries.push(Entry { ikey, value });
                it.advance()?;
            }
        }
        Ok(VecSource::new(entries))
    }
}

impl EntrySource for VecSource {
    fn peek(&self) -> Option<&[u8]> {
        self.entries.get(self.pos).map(|e| e.ikey.as_slice())
    }

    fn take(&mut self) -> Option<Entry> {
        let e = self.entries.get(self.pos).cloned();
        if e.is_some() {
            self.pos += 1;
        }
        e
    }
}

/// Merges any number of [`EntrySource`]s into one internal-key-ordered stream.
pub struct MergeIter {
    sources: Vec<Box<dyn EntrySource>>,
    last_user: Option<Vec<u8>>,
}

impl MergeIter {
    pub fn new(sources: Vec<Box<dyn EntrySource>>) -> MergeIter {
        MergeIter { sources, last_user: None }
    }

    /// Emit the next entry in internal-key order across all sources — every
    /// version, no collapsing.
    pub fn next_raw(&mut self) -> Option<Entry> {
        let mut best: Option<usize> = None;
        for i in 0..self.sources.len() {
            let Some(k) = self.sources[i].peek() else { continue };
            match best {
                None => best = Some(i),
                Some(b) => {
                    let bk = self.sources[b].peek().unwrap();
                    if compare_encoded(k, bk) == Ordering::Less {
                        best = Some(i);
                    }
                }
            }
        }
        best.and_then(|i| self.sources[i].take())
    }

    /// Emit the next *live* value visible at `ceiling`: the newest version at or
    /// below the ceiling for a user key, unless a tombstone shadows it. Older
    /// versions of an already-decided key are skipped.
    pub fn next_live(&mut self, ceiling: Stamp) -> Option<LiveEntry> {
        while let Some(entry) = self.next_raw() {
            let user = user_key_of(&entry.ikey);
            if self.last_user.as_deref() == Some(user) {
                // An older, shadowed version of a key we already decided.
                continue;
            }
            let (stamp, _) = split_trailer(trailer_of(&entry.ikey));
            if stamp > ceiling {
                // Not visible at this snapshot; a lower version may still be.
                continue;
            }
            let user_owned = user.to_vec();
            self.last_user = Some(user_owned.clone());
            if entry.value.is_tombstone() {
                continue;
            }
            return Some(LiveEntry { user: user_owned, value: entry.value });
        }
        None
    }
}

/// Build a merge over a memtable and a set of segments (as owned sources).
pub fn merge_over(mem: Option<&Memtable>, segments: &[std::rc::Rc<Segment>]) -> Result<MergeIter> {
    let mut sources: Vec<Box<dyn EntrySource>> = Vec::new();
    if let Some(m) = mem {
        sources.push(Box::new(VecSource::from_memtable(m)));
    }
    for seg in segments {
        sources.push(Box::new(VecSource::from_segment(seg)?));
    }
    Ok(MergeIter::new(sources))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internalkey::StampedKey;
    use crate::key::Key;
    use crate::value::RecordKind;

    fn mem_with(entries: &[(&str, u64, Option<&str>)]) -> Memtable {
        let mut m = Memtable::new();
        for (k, s, v) in entries {
            let kind = if v.is_some() { RecordKind::Put } else { RecordKind::Delete };
            m.add(&Key::from(*k), *s, kind, v.unwrap_or("").as_bytes());
        }
        m
    }

    #[test]
    fn raw_merge_is_internal_key_ordered() {
        let m1 = mem_with(&[("a", 1, Some("1")), ("c", 1, Some("3"))]);
        let m2 = mem_with(&[("b", 1, Some("2")), ("c", 5, Some("3new"))]);
        let mut mi = MergeIter::new(vec![
            Box::new(VecSource::from_memtable(&m1)),
            Box::new(VecSource::from_memtable(&m2)),
        ]);
        let mut users = vec![];
        while let Some(e) = mi.next_raw() {
            users.push((user_key_of(&e.ikey).to_vec(), e.value));
        }
        // a, b, then c@5 (newer) before c@1 (older).
        assert_eq!(user_key_of(&StampedKey::new(Key::from("a"), 1, RecordKind::Put).encode()), b"a");
        assert_eq!(users[0].0, b"a");
        assert_eq!(users[1].0, b"b");
        assert_eq!(users[2].0, b"c");
        assert_eq!(users[2].1, Value::Put(b"3new".to_vec()));
        assert_eq!(users[3].1, Value::Put(b"3".to_vec()));
    }

    #[test]
    fn live_collapses_to_newest_and_honors_tombstone() {
        let m = mem_with(&[
            ("a", 1, Some("old")),
            ("a", 3, Some("new")),
            ("b", 2, None),
            ("c", 1, Some("cee")),
        ]);
        let mut mi = MergeIter::new(vec![Box::new(VecSource::from_memtable(&m))]);
        let mut live = vec![];
        while let Some(e) = mi.next_live(9) {
            live.push((e.user, e.value));
        }
        // "a" resolves to the newest value, "b" is deleted (skipped), "c" lives.
        assert_eq!(live.len(), 2);
        assert_eq!(live[0], (b"a".to_vec(), Value::Put(b"new".to_vec())));
        assert_eq!(live[1], (b"c".to_vec(), Value::Put(b"cee".to_vec())));
    }

    #[test]
    fn snapshot_ceiling_hides_newer_writes() {
        let m = mem_with(&[("k", 1, Some("v1")), ("k", 5, Some("v5"))]);
        let mut mi = MergeIter::new(vec![Box::new(VecSource::from_memtable(&m))]);
        // Ceiling 3 hides the stamp-5 write; the visible value is v1.
        assert_eq!(mi.next_live(3), Some(LiveEntry { user: b"k".to_vec(), value: Value::Put(b"v1".to_vec()) }));
    }
}
