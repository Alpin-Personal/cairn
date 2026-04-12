//! An immutable snapshot of the live segment set.
//!
//! The store's durable state at any instant is "these segments are live". That
//! set changes only at flush (a segment is added) and compaction (some segments
//! are replaced by a merged one). Rather than mutate a shared list under those
//! events — which a scan reading the list would race — each change produces a new
//! [`Version`]: an immutable, reference-counted vector of [`Rc<Segment>`]. A
//! reader clones the current `Rc<Version>` and is thereby *pinned*: the segments
//! it can see stay alive for as long as it holds the version, even as compaction
//! swaps the store's current version out from under it and drops the old
//! segments. The `Rc` refcount is the whole pinning mechanism.
//!
//! Segments are ordered newest first, so a lookup that walks them front to back
//! sees the most recent write to a key before any older one and can stop at the
//! first hit.

use crate::error::Result;
use crate::internalkey::Stamp;
use crate::segment::Segment;
use crate::value::Value;
use std::rc::Rc;

/// One immutable epoch of the live segment set.
pub struct Version {
    /// Live segments, newest first.
    segments: Vec<Rc<Segment>>,
    /// A monotonically increasing epoch number, for logging and the stats dump.
    epoch: u64,
}

impl Version {
    /// The empty starting version.
    pub fn empty() -> Rc<Version> {
        Rc::new(Version { segments: Vec::new(), epoch: 0 })
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn segments(&self) -> &[Rc<Segment>] {
        &self.segments
    }

    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// Total on-format bytes across all live segments.
    pub fn total_bytes(&self) -> usize {
        self.segments.iter().map(|s| s.size_bytes()).sum()
    }

    /// A new version with `seg` added as the newest segment.
    pub fn with_added(&self, seg: Rc<Segment>) -> Rc<Version> {
        let mut segments = Vec::with_capacity(self.segments.len() + 1);
        segments.push(seg);
        segments.extend(self.segments.iter().cloned());
        Rc::new(Version { segments, epoch: self.epoch + 1 })
    }

    /// A new version in which every segment whose id is in `removed` is dropped
    /// and `added` (already in newest-first order) takes their place at the front.
    /// Compaction uses this to swap a run of overlapping segments for their merge.
    pub fn with_replaced(&self, removed: &[u64], added: Vec<Rc<Segment>>) -> Rc<Version> {
        let mut segments = added;
        for s in &self.segments {
            if !removed.contains(&s.id()) {
                segments.push(s.clone());
            }
        }
        Rc::new(Version { segments, epoch: self.epoch + 1 })
    }

    /// Point-read `user` as of `snapshot`, walking segments newest first. Returns
    /// the first version found: `Some(Value::Delete)` for a tombstone (the key is
    /// gone), `Some(Put/Merge)` for a live value, `None` if no segment holds it.
    /// This is the uncached reference path used by tests and compaction; the
    /// store's hot path reads through the block cache instead.
    pub fn get(&self, user: &[u8], snapshot: Stamp) -> Result<Option<Value>> {
        for seg in &self.segments {
            if !seg.may_contain(user) {
                continue;
            }
            if let Some(v) = seg.get(user, snapshot)? {
                return Ok(Some(v));
            }
        }
        Ok(None)
    }

    /// The ids of segments that overlap the user-key range `[lo, hi]`, the input
    /// to a compaction pick.
    pub fn overlapping(&self, lo: &[u8], hi: &[u8]) -> Vec<Rc<Segment>> {
        self.segments
            .iter()
            .filter(|s| s.overlaps_user(lo, hi))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internalkey::StampedKey;
    use crate::key::Key;
    use crate::segment::SegmentBuilder;
    use crate::value::RecordKind;

    fn seg(id: u64, keys: &[(&str, u64, Option<&str>)]) -> Rc<Segment> {
        let mut b = SegmentBuilder::new(id, 128);
        for (k, s, v) in keys {
            let kind = if v.is_some() { RecordKind::Put } else { RecordKind::Delete };
            let ik = StampedKey::new(Key::from(*k), *s, kind).encode();
            b.add(&ik, v.unwrap_or("").as_bytes());
        }
        Rc::new(Segment::from_bytes(id, b.finish()).unwrap())
    }

    #[test]
    fn newer_segment_shadows_older() {
        let v0 = Version::empty();
        let v1 = v0.with_added(seg(1, &[("k", 1, Some("old"))]));
        let v2 = v1.with_added(seg(2, &[("k", 5, Some("new"))]));
        assert_eq!(v2.get(b"k", 9).unwrap(), Some(Value::Put(b"new".to_vec())));
        // The pinned older version still reads its own value.
        assert_eq!(v1.get(b"k", 9).unwrap(), Some(Value::Put(b"old".to_vec())));
    }

    #[test]
    fn tombstone_hides_older_value() {
        let v = Version::empty()
            .with_added(seg(1, &[("k", 1, Some("v"))]))
            .with_added(seg(2, &[("k", 5, None)]));
        assert_eq!(v.get(b"k", 9).unwrap(), Some(Value::Delete));
    }

    #[test]
    fn replace_drops_removed_segments() {
        let v = Version::empty()
            .with_added(seg(1, &[("a", 1, Some("1"))]))
            .with_added(seg(2, &[("b", 1, Some("2"))]));
        let merged = seg(3, &[("a", 1, Some("1")), ("b", 1, Some("2"))]);
        let v2 = v.with_replaced(&[1, 2], vec![merged]);
        assert_eq!(v2.segment_count(), 1);
        assert_eq!(v2.get(b"a", 9).unwrap(), Some(Value::Put(b"1".to_vec())));
        assert_eq!(v2.get(b"b", 9).unwrap(), Some(Value::Put(b"2".to_vec())));
    }

    #[test]
    fn epoch_advances() {
        let v = Version::empty();
        assert_eq!(v.epoch(), 0);
        assert_eq!(v.with_added(seg(1, &[("x", 1, Some("y"))])).epoch(), 1);
    }
}
