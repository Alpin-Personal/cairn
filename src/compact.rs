//! Compaction: fold a set of segments into one, dropping what is no longer live.
//!
//! Over time flushes pile up many small segments that overlap in key space, so a
//! read has to consult all of them. Compaction merges a chosen set into a single
//! new segment: it runs the same k-way [`MergeIter`] over the inputs, and for
//! each user key keeps only the newest version. Because the inputs are the
//! complete set of segments overlapping their key range, a key whose newest
//! version is a tombstone has nothing older left to hide once the merge is done —
//! so the tombstone itself is dropped, reclaiming its space.
//!
//! The output preserves each surviving record's original stamp, so ordering
//! against future writes stays correct. A snapshot taken before the compaction is
//! unaffected: it pins the old segments, which stay alive through their `Rc`s
//! until the snapshot is done, even though the store's current version has moved
//! on.

use crate::error::Result;
use crate::internalkey::user_key_of;
use crate::mergeiter::{MergeIter, VecSource};
use crate::segment::{Segment, SegmentBuilder};
use std::rc::Rc;

/// The result of a compaction: the merged segment plus the ids it replaces.
pub struct Compaction {
    pub output: Segment,
    pub replaced: Vec<u64>,
    pub dropped_records: usize,
}

/// Merge `inputs` into one new segment with id `new_id`, keeping only the newest
/// version of each key. When `is_bottom` is set — the inputs are the whole live
/// set, so nothing older survives anywhere — a key whose newest version is a
/// tombstone is dropped entirely, reclaiming its space. When the inputs are only
/// a partial run, older segments may still hold the key, so a tombstone must be
/// carried forward to keep shadowing them.
pub fn compact(
    inputs: &[Rc<Segment>],
    new_id: u64,
    block_size: usize,
    is_bottom: bool,
) -> Result<Compaction> {
    let mut sources: Vec<Box<dyn crate::mergeiter::EntrySource>> = Vec::with_capacity(inputs.len());
    for seg in inputs {
        sources.push(Box::new(VecSource::from_segment(seg)?));
    }
    let mut mi = MergeIter::new(sources);
    let mut builder = SegmentBuilder::new(new_id, block_size);
    let mut last_user: Option<Vec<u8>> = None;
    let mut dropped = 0usize;
    while let Some(entry) = mi.next_raw() {
        let user = user_key_of(&entry.ikey);
        if last_user.as_deref() == Some(user) {
            // An older version of a key we already emitted; discard it.
            dropped += 1;
            continue;
        }
        last_user = Some(user.to_vec());
        if entry.value.is_tombstone() && is_bottom {
            // Newest version is a delete and nothing older survives the merge, so
            // the tombstone has done its job and can go.
            dropped += 1;
            continue;
        }
        builder.add(&entry.ikey, entry.value.bytes());
    }
    let replaced = inputs.iter().map(|s| s.id()).collect();
    let output = Segment::from_bytes(new_id, builder.finish())?;
    Ok(Compaction { output, replaced, dropped_records: dropped })
}

/// Decide whether the live set warrants a compaction and, if so, which segments
/// to merge. The simple policy here is "merge everything once there are at least
/// `trigger` segments", which keeps the read fan-out bounded for a small store.
pub fn pick(segments: &[Rc<Segment>], trigger: usize) -> Option<Vec<Rc<Segment>>> {
    if segments.len() >= trigger && segments.len() >= 2 {
        Some(segments.to_vec())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internalkey::StampedKey;
    use crate::key::Key;
    use crate::value::{RecordKind, Value};

    fn seg(id: u64, entries: &[(&str, u64, Option<&str>)]) -> Rc<Segment> {
        let mut b = SegmentBuilder::new(id, 128);
        // entries must be supplied already in internal-key order.
        let mut encoded: Vec<(Vec<u8>, Vec<u8>)> = entries
            .iter()
            .map(|(k, s, v)| {
                let kind = if v.is_some() { RecordKind::Put } else { RecordKind::Delete };
                (
                    StampedKey::new(Key::from(*k), *s, kind).encode(),
                    v.unwrap_or("").as_bytes().to_vec(),
                )
            })
            .collect();
        encoded.sort_by(|a, b| crate::internalkey::compare_encoded(&a.0, &b.0));
        for (ik, v) in &encoded {
            b.add(ik, v);
        }
        Rc::new(Segment::from_bytes(id, b.finish()).unwrap())
    }

    #[test]
    fn compaction_keeps_newest_and_drops_tombstone() {
        let s1 = seg(1, &[("a", 1, Some("old")), ("b", 1, Some("bee"))]);
        let s2 = seg(2, &[("a", 5, Some("new")), ("c", 3, None)]);
        let c = compact(&[s2, s1], 3, 128, true).unwrap();
        assert_eq!(c.replaced, vec![2, 1]);
        // "a" survives as the newest, "b" survives, "c" (tombstone) is gone.
        assert_eq!(c.output.get(b"a", 9).unwrap(), Some(Value::Put(b"new".to_vec())));
        assert_eq!(c.output.get(b"b", 9).unwrap(), Some(Value::Put(b"bee".to_vec())));
        assert_eq!(c.output.get(b"c", 9).unwrap(), None);
        assert!(c.dropped_records >= 1);
    }

    #[test]
    fn pick_respects_trigger() {
        let s = seg(1, &[("a", 1, Some("x"))]);
        assert!(pick(&[s.clone()], 3).is_none());
        assert!(pick(&[s.clone(), s.clone(), s.clone()], 3).is_some());
    }
}
