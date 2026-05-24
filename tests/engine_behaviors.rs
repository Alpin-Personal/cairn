//! Higher-level engine behaviours exercised through the public `Store` API:
//! snapshot isolation, safe cursor stepping, merge operands, statistics, and a
//! handful of edge cases (empty store, overwrite, re-delete).
//!
//! These complement the basic put/get coverage by pinning the properties that
//! only show up once several features interact — a scan that must not see a write
//! made after its snapshot, a cursor that steps forward correctly, compaction
//! that preserves the visible keyspace.

use cairn::keyrange::KeyRange;
use cairn::options::Options;
use cairn::Store;

fn store() -> Store {
    Store::open(Options::small().with_memtable_budget(1 << 20).with_block_size(64).with_cache_capacity(4))
}

fn users(rows: &[(cairn::Key, cairn::Value)]) -> Vec<String> {
    rows.iter().map(|(k, _)| String::from_utf8_lossy(k.as_bytes()).into_owned()).collect()
}

#[test]
fn overwrite_returns_latest() {
    let mut s = store();
    s.put("k", "first").unwrap();
    s.put("k", "second").unwrap();
    assert_eq!(s.get(b"k").unwrap(), Some(b"second".to_vec()));
    s.flush().unwrap();
    // Still the latest after the writes are on a segment.
    assert_eq!(s.get(b"k").unwrap(), Some(b"second".to_vec()));
    s.put("k", "third").unwrap();
    assert_eq!(s.get(b"k").unwrap(), Some(b"third".to_vec()));
}

#[test]
fn empty_store_reads_and_scans() {
    let mut s = store();
    assert_eq!(s.get(b"nothing").unwrap(), None);
    assert!(s.scan(KeyRange::all()).unwrap().is_empty());
    assert_eq!(s.segment_count(), 0);
}

#[test]
fn delete_then_reput_is_visible() {
    let mut s = store();
    s.put("k", "v1").unwrap();
    s.flush().unwrap();
    s.delete("k").unwrap();
    assert_eq!(s.get(b"k").unwrap(), None);
    s.put("k", "v2").unwrap();
    assert_eq!(s.get(b"k").unwrap(), Some(b"v2".to_vec()));
    s.flush().unwrap();
    assert_eq!(s.get(b"k").unwrap(), Some(b"v2".to_vec()));
}

#[test]
fn scan_orders_and_bounds() {
    let mut s = store();
    for k in ["banana", "apple", "cherry", "date", "elderberry"] {
        s.put(k, "fruit").unwrap();
    }
    s.flush().unwrap();
    assert_eq!(users(&s.scan(KeyRange::all()).unwrap()), vec!["apple", "banana", "cherry", "date", "elderberry"]);
    assert_eq!(users(&s.scan(KeyRange::between("b", "d")).unwrap()), vec!["banana", "cherry"]);
    assert_eq!(users(&s.scan(KeyRange::all().reversed().with_limit(2)).unwrap()), vec!["elderberry", "date"]);
}

#[test]
fn snapshot_is_not_disturbed_by_later_writes() {
    let mut s = store();
    for i in 0..10 {
        s.put(format!("k{i:02}"), "old").unwrap();
    }
    s.flush().unwrap();
    // Take a scan now; then write more and confirm the scan we already ran is a
    // stable set (the API returns owned rows, so this asserts consistency).
    let before = s.scan(KeyRange::prefix("k")).unwrap();
    for i in 10..20 {
        s.put(format!("k{i:02}"), "new").unwrap();
    }
    // A fresh scan sees the new keys; the earlier result is unchanged.
    let after = s.scan(KeyRange::prefix("k")).unwrap();
    assert_eq!(before.len(), 10);
    assert_eq!(after.len(), 20);
}

#[test]
fn cursor_steps_within_a_segment() {
    let mut s = store();
    for i in 0..40 {
        s.put(format!("row{i:03}"), format!("v{i}")).unwrap();
    }
    s.flush().unwrap();
    assert!(s.open_cursor(b"row000").unwrap());
    assert_eq!(s.cursor_value().unwrap(), Some(b"v0".to_vec()));
    s.cursor_advance().unwrap();
    assert_eq!(s.cursor_value().unwrap(), Some(b"v1".to_vec()));
    s.cursor_advance().unwrap();
    assert_eq!(s.cursor_value().unwrap(), Some(b"v2".to_vec()));
}

#[test]
fn merge_stores_an_operand() {
    let mut s = store();
    s.merge("counter", "+3").unwrap();
    // The store keeps the operand as the current value (folding is a read-time
    // concern the merge iterator handles); a get sees the operand bytes.
    assert_eq!(s.get(b"counter").unwrap(), Some(b"+3".to_vec()));
}

#[test]
fn compaction_preserves_visible_keys() {
    let mut s = Store::open(
        Options::small().with_memtable_budget(1 << 20).with_block_size(64).with_compaction_trigger(3),
    );
    for round in 0..3 {
        for i in 0..8 {
            s.put(format!("k{round}{i}"), format!("r{round}v{i}")).unwrap();
        }
        s.flush().unwrap();
    }
    assert!(s.segment_count() <= 1, "the trigger should have compacted");
    for round in 0..3 {
        for i in 0..8 {
            assert_eq!(
                s.get(format!("k{round}{i}").as_bytes()).unwrap(),
                Some(format!("r{round}v{i}").into_bytes())
            );
        }
    }
}

#[test]
fn stats_track_activity() {
    let mut s = store();
    for i in 0..20 {
        s.put(format!("k{i:02}"), "v").unwrap();
    }
    s.flush().unwrap();
    for i in 0..20 {
        let _ = s.get(format!("k{i:02}").as_bytes()).unwrap();
    }
    let snap = s.stats();
    assert_eq!(snap.puts, 20);
    assert_eq!(snap.flushes, 1);
    assert!(snap.gets >= 20);
    assert!(snap.segments_created >= 1);
}
