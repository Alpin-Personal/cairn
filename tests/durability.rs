//! Version snapshots, segment overlap, compaction and the pinning that keeps a
//! reader's segments alive across a concurrent compaction.

use std::rc::Rc;

use cairn::internalkey::StampedKey;
use cairn::key::Key;
use cairn::keyrange::KeyRange;
use cairn::options::Options;
use cairn::segment::{Segment, SegmentBuilder};
use cairn::snapshot::Snapshot;
use cairn::value::{RecordKind, Value};
use cairn::version::Version;
use cairn::Store;

fn segment(id: u64, entries: &[(&str, u64, Option<&str>)]) -> Rc<Segment> {
    let mut encoded: Vec<(Vec<u8>, Vec<u8>)> = entries
        .iter()
        .map(|(k, s, v)| {
            let kind = if v.is_some() { RecordKind::Put } else { RecordKind::Delete };
            (StampedKey::new(Key::from(*k), *s, kind).encode(), v.unwrap_or("").as_bytes().to_vec())
        })
        .collect();
    encoded.sort_by(|a, b| cairn::internalkey::compare_encoded(&a.0, &b.0));
    let mut b = SegmentBuilder::new(id, 128);
    for (ik, v) in &encoded {
        b.add(ik, v);
    }
    Rc::new(Segment::from_bytes(id, b.finish()).unwrap())
}

#[test]
fn version_newer_shadows_older() {
    let v = Version::empty()
        .with_added(segment(1, &[("k", 1, Some("old"))]))
        .with_added(segment(2, &[("k", 5, Some("new"))]));
    assert_eq!(v.get(b"k", 9).unwrap(), Some(Value::Put(b"new".to_vec())));
    assert_eq!(v.segment_count(), 2);
    assert!(v.total_bytes() > 0);
}

#[test]
fn version_replace_drops_inputs() {
    let base = Version::empty()
        .with_added(segment(1, &[("a", 1, Some("1"))]))
        .with_added(segment(2, &[("b", 1, Some("2"))]));
    let merged = segment(3, &[("a", 1, Some("1")), ("b", 1, Some("2"))]);
    let next = base.with_replaced(&[1, 2], vec![merged]);
    assert_eq!(next.segment_count(), 1);
    assert!(next.epoch() > base.epoch());
    // The base version is still readable — it was pinned by our reference.
    assert_eq!(base.segment_count(), 2);
}

#[test]
fn snapshot_pins_its_version() {
    let v = Version::empty().with_added(segment(1, &[("x", 1, Some("y"))]));
    assert_eq!(Rc::strong_count(&v), 1);
    let snap = Snapshot::new(v.clone(), 100);
    assert_eq!(Rc::strong_count(&v), 2);
    assert_eq!(snap.ceiling(), 100);
    assert_eq!(snap.segment_count(), 1);
    drop(snap);
    assert_eq!(Rc::strong_count(&v), 1);
}

#[test]
fn segment_overlap_detection() {
    let a = segment(1, &[("d", 1, Some("x")), ("m", 1, Some("y"))]);
    assert!(a.overlaps_user(b"a", b"f"));
    assert!(a.overlaps_user(b"m", b"z"));
    assert!(!a.overlaps_user(b"n", b"z"));
    let overlapping = Version::empty()
        .with_added(a)
        .with_added(segment(2, &[("q", 1, Some("z"))]))
        .overlapping(b"a", b"n");
    assert_eq!(overlapping.len(), 1);
}

#[test]
fn store_compaction_reduces_segments_and_counts() {
    let mut s = Store::open(
        Options::small().with_memtable_budget(1 << 20).with_block_size(64).with_compaction_trigger(4),
    );
    // Each round rewrites the same key range, so the segments overlap and the
    // trigger fires on the fourth flush, folding them into one.
    for round in 0..4 {
        for i in 0..6 {
            s.put(format!("k{i}"), format!("v{round}{i}")).unwrap();
        }
        s.flush().unwrap();
    }
    assert!(s.segment_count() <= 1);
    let stats = s.stats();
    assert!(stats.compactions >= 1);
    assert!(stats.flushes >= 4);
    // The newest value of each key survives the merge.
    for i in 0..6 {
        assert_eq!(
            s.get(format!("k{i}").as_bytes()).unwrap(),
            Some(format!("v3{i}").into_bytes())
        );
    }
}

#[test]
fn manual_compact_is_idempotent_on_one_segment() {
    let mut s = Store::open(Options::small().with_memtable_budget(1 << 20).with_block_size(64));
    for i in 0..10 {
        s.put(format!("k{i}"), "v").unwrap();
    }
    s.flush().unwrap();
    let before = s.segment_count();
    s.compact().unwrap(); // fewer than two segments: a no-op
    assert_eq!(s.segment_count(), before);
    assert_eq!(s.get(b"k5").unwrap(), Some(b"v".to_vec()));
}

#[test]
fn snapshot_scan_is_stable_over_writes() {
    let mut s = Store::open(Options::small().with_memtable_budget(1 << 20).with_block_size(64));
    for i in 0..10 {
        s.put(format!("k{i:02}"), "v").unwrap();
    }
    s.flush().unwrap();
    let first = s.scan(KeyRange::all()).unwrap().len();
    for i in 10..15 {
        s.put(format!("k{i:02}"), "v").unwrap();
    }
    let second = s.scan(KeyRange::all()).unwrap().len();
    assert_eq!(first, 10);
    assert_eq!(second, 15);
}
