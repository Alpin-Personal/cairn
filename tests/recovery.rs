//! Recovery and durability-metadata behaviour: WAL replay (including torn
//! tails), manifest edit-log replay, and the checkpoint that ties a flushed
//! segment to the manifest.
//!
//! These exercise the exact path `wal_fuzzer` drives, but with known logs, so the
//! recovered state can be asserted rather than merely "did not crash".

use cairn::checkpoint::{checkpoint, flush_to_segment};
use cairn::key::Key;
use cairn::manifest::{replay, Edit, ManifestWriter, SegmentMeta};
use cairn::memtable::{MemLookup, Memtable};
use cairn::record::Record;
use cairn::recover::{recover_manifest, recover_wal, resume_stamp};
use cairn::segment::Segment;
use cairn::value::{RecordKind, Value};
use cairn::wal::{read_all, WalWriter};

fn put(w: &mut WalWriter, stamp: u64, k: &str, v: &str) {
    w.append(&Record::new(stamp, Key::from(k), Value::put(v))).unwrap();
}

#[test]
fn wal_replay_rebuilds_exact_state() {
    let mut w = WalWriter::new();
    put(&mut w, 1, "a", "1");
    put(&mut w, 2, "b", "2");
    w.append(&Record::new(3, Key::from("a"), Value::Delete)).unwrap();
    put(&mut w, 4, "c", "3");
    let bytes = w.into_bytes();

    let rec = recover_wal(&bytes).unwrap();
    assert_eq!(rec.records, 4);
    assert_eq!(rec.next_stamp, 5);
    assert!(rec.clean);
    assert!(matches!(rec.mem.get(b"a", 9), MemLookup::Deleted));
    assert!(matches!(rec.mem.get(b"b", 9), MemLookup::Value(Value::Put(_))));
    assert!(matches!(rec.mem.get(b"c", 9), MemLookup::Value(Value::Put(_))));
}

#[test]
fn wal_torn_tail_recovers_the_durable_prefix() {
    let mut w = WalWriter::new();
    put(&mut w, 1, "a", "1");
    put(&mut w, 2, "b", "2");
    let mut bytes = w.into_bytes();
    // A half-written final frame: chop some bytes off the end.
    bytes.truncate(bytes.len() - 6);
    let rec = recover_wal(&bytes).unwrap();
    assert_eq!(rec.records, 1);
    assert!(!rec.clean);
    // Trailing garbage after a valid frame is treated the same way.
    let mut w2 = WalWriter::new();
    put(&mut w2, 1, "x", "y");
    let mut b2 = w2.into_bytes();
    b2.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
    let (records, summary) = read_all(&b2).unwrap();
    assert_eq!(records.len(), 1);
    assert!(!summary.clean);
}

#[test]
fn manifest_replay_tracks_the_live_set() {
    let mut m = ManifestWriter::new();
    let meta = |id: u64| SegmentMeta {
        id,
        size: id * 10,
        smallest: format!("s{id}").into_bytes(),
        largest: format!("l{id}").into_bytes(),
    };
    m.append(&Edit::AddSegment(meta(1)));
    m.append(&Edit::AddSegment(meta(2)));
    m.append(&Edit::AddSegment(meta(3)));
    m.append(&Edit::RemoveSegment(2));
    m.append(&Edit::SetNextStamp(77));
    m.append(&Edit::SetNextSegmentId(4));
    let state = replay(&m.into_bytes()).unwrap();
    assert_eq!(state.live_ids(), vec![1, 3]);
    assert_eq!(state.next_stamp, 77);
    assert_eq!(state.next_segment_id, 4);
}

#[test]
fn manifest_torn_tail_keeps_earlier_edits() {
    let mut m = ManifestWriter::new();
    m.append(&Edit::SetNextStamp(5));
    m.append(&Edit::AddSegment(SegmentMeta {
        id: 1,
        size: 100,
        smallest: b"a".to_vec(),
        largest: b"z".to_vec(),
    }));
    let mut bytes = m.into_bytes();
    bytes.truncate(bytes.len() - 2);
    let state = recover_manifest(&bytes).unwrap();
    assert_eq!(state.next_stamp, 5);
}

#[test]
fn flush_to_segment_preserves_values_and_tombstones() {
    let mut mem = Memtable::new();
    mem.add(&Key::from("a"), 1, RecordKind::Put, b"one");
    mem.add(&Key::from("b"), 2, RecordKind::Put, b"two");
    mem.add(&Key::from("c"), 3, RecordKind::Delete, b"");
    let bytes = flush_to_segment(&mem, 5, 128).unwrap();
    let seg = Segment::from_bytes(5, bytes).unwrap();
    assert_eq!(seg.get(b"a", 9).unwrap(), Some(Value::Put(b"one".to_vec())));
    assert_eq!(seg.get(b"b", 9).unwrap(), Some(Value::Put(b"two".to_vec())));
    assert_eq!(seg.get(b"c", 9).unwrap(), Some(Value::Delete));
}

#[test]
fn checkpoint_stages_matching_edits() {
    let mut mem = Memtable::new();
    for i in 0..20 {
        mem.add(&Key::from(format!("k{i:02}").as_str()), i as u64 + 1, RecordKind::Put, b"v");
    }
    let cp = checkpoint(&mem, 9, 128, 100).unwrap();
    assert_eq!(cp.segment.id(), 9);
    assert!(cp.edits.contains(&Edit::SetNextStamp(100)));
    assert!(cp.edits.contains(&Edit::SetNextSegmentId(10)));
    assert!(cp.edits.iter().any(|e| matches!(e, Edit::AddSegment(m) if m.id == 9)));
}

#[test]
fn resume_stamp_takes_the_higher_of_wal_and_manifest() {
    let mut w = WalWriter::new();
    put(&mut w, 40, "k", "v");
    let rec = recover_wal(&w.into_bytes()).unwrap();
    let mut m = ManifestWriter::new();
    m.append(&Edit::SetNextStamp(100));
    let state = replay(&m.into_bytes()).unwrap();
    // WAL saw stamp 40 (resumes at 41); the manifest recorded 100 — take 100.
    assert_eq!(resume_stamp(&rec, &state), 100);
}

#[test]
fn arbitrary_wal_bytes_recover_without_panic() {
    for n in 0..80u16 {
        let junk: Vec<u8> = (0..n).map(|i| (i.wrapping_mul(37).wrapping_add(3)) as u8).collect();
        let _ = recover_wal(&junk);
    }
}
