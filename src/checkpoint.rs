//! The durability barrier: turn the memtable into a segment and advance the log.
//!
//! A checkpoint is the moment buffered writes become a durable segment. It flushes
//! the current memtable into an immutable [`Segment`], records the corresponding
//! [`Edit`]s in the manifest, and lets the WAL prefix those writes occupied be
//! truncated — the segment now holds them, so the log no longer needs to. This is
//! the one place all three durable structures move together, so keeping the order
//! right (segment first, then manifest, then WAL truncation) is what makes a
//! crash at any point recoverable.
//!
//! The flush itself is a single in-order walk of the memtable into a
//! [`SegmentBuilder`]; because the memtable is already sorted by internal key,
//! the segment's blocks come out sorted for free.

use crate::error::Result;
use crate::manifest::{Edit, SegmentMeta};
use crate::memtable::Memtable;
use crate::segment::{Segment, SegmentBuilder};

/// Flush a memtable into a fresh segment's bytes.
pub fn flush_to_segment(mem: &Memtable, id: u64, block_size: usize) -> Result<Vec<u8>> {
    let mut b = SegmentBuilder::new(id, block_size);
    // The memtable yields entries in internal-key order — exactly what the
    // segment builder needs. Tombstones carry an empty payload; their kind lives
    // in the internal-key trailer, so the segment records the delete correctly.
    mem.for_each(|ikey, value| {
        b.add(ikey, value.bytes());
    });
    Ok(b.finish())
}

/// What a checkpoint produced: the new segment and the manifest edits describing
/// it, for the store to apply and persist.
pub struct Checkpoint {
    pub segment: Segment,
    pub edits: Vec<Edit>,
}

/// Build a checkpoint from a memtable: flush it to a segment and stage the
/// manifest edit that adds it plus the advanced stamp.
pub fn checkpoint(mem: &Memtable, id: u64, block_size: usize, next_stamp: u64) -> Result<Checkpoint> {
    let bytes = flush_to_segment(mem, id, block_size)?;
    let segment = Segment::from_bytes(id, bytes)?;
    let meta = SegmentMeta {
        id,
        size: segment.size_bytes() as u64,
        smallest: segment.smallest().to_vec(),
        largest: segment.largest().to_vec(),
    };
    let edits = vec![Edit::AddSegment(meta), Edit::SetNextStamp(next_stamp), Edit::SetNextSegmentId(id + 1)];
    Ok(Checkpoint { segment, edits })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::Key;
    use crate::value::{RecordKind, Value};

    fn mem(entries: &[(&str, u64, Option<&str>)]) -> Memtable {
        let mut m = Memtable::new();
        for (k, s, v) in entries {
            let kind = if v.is_some() { RecordKind::Put } else { RecordKind::Delete };
            m.add(&Key::from(*k), *s, kind, v.unwrap_or("").as_bytes());
        }
        m
    }

    #[test]
    fn flush_produces_readable_segment() {
        let m = mem(&[("a", 1, Some("1")), ("b", 2, Some("2")), ("c", 3, None)]);
        let bytes = flush_to_segment(&m, 5, 128).unwrap();
        let seg = Segment::from_bytes(5, bytes).unwrap();
        assert_eq!(seg.get(b"a", 9).unwrap(), Some(Value::Put(b"1".to_vec())));
        assert_eq!(seg.get(b"c", 9).unwrap(), Some(Value::Delete));
    }

    #[test]
    fn checkpoint_stages_edits() {
        let m = mem(&[("k", 1, Some("v"))]);
        let cp = checkpoint(&m, 7, 128, 42).unwrap();
        assert_eq!(cp.segment.id(), 7);
        assert!(cp.edits.iter().any(|e| matches!(e, Edit::AddSegment(_))));
        assert!(cp.edits.contains(&Edit::SetNextStamp(42)));
        assert!(cp.edits.contains(&Edit::SetNextSegmentId(8)));
    }
}
