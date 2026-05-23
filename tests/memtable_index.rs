//! Direct tests of the in-memory write path — the arena, the skip list and the
//! memtable that sits on top of them — through their public APIs.
//!
//! The store's integration tests reach these indirectly; here they are pinned on
//! their own so a regression in the ordered index or the arena's span accounting
//! shows up close to its cause.

use cairn::arena::Arena;
use cairn::internalkey::user_key_of;
use cairn::key::Key;
use cairn::memtable::{MemLookup, Memtable};
use cairn::skiplist::SkipList;
use cairn::value::{RecordKind, Value};
use std::cmp::Ordering;

#[test]
fn arena_hands_out_stable_spans() {
    let mut a = Arena::new();
    let mut handles = Vec::new();
    for i in 0..500u32 {
        let payload = format!("payload-{i:04}");
        handles.push((a.alloc(payload.as_bytes()), payload));
    }
    // Every span still reads back after many later allocations forced new chunks.
    for (span, expect) in &handles {
        assert_eq!(a.bytes(*span), expect.as_bytes());
    }
    assert!(a.chunk_count() >= 1);
    assert!(a.used() > 0);
}

#[test]
fn arena_empty_alloc_is_free() {
    let mut a = Arena::new();
    let s = a.alloc(b"");
    assert!(s.is_empty());
    assert_eq!(a.bytes(s), b"");
}

fn bytewise(a: &[u8], b: &[u8]) -> Ordering {
    a.cmp(b)
}

#[test]
fn skiplist_keeps_sorted_order() {
    let mut sl: SkipList<u64> = SkipList::new(bytewise);
    for i in 0..3000u64 {
        let k = format!("k{:08}", (i.wrapping_mul(2_654_435_761)) % 100_000);
        sl.insert(k.into_bytes(), i);
    }
    let mut c = sl.cursor();
    let mut prev: Option<Vec<u8>> = None;
    let mut n = 0;
    while c.valid() {
        let k = c.key().unwrap().to_vec();
        if let Some(p) = &prev {
            assert!(p.as_slice() <= k.as_slice(), "skip list must stay sorted");
        }
        prev = Some(k);
        n += 1;
        c.advance();
    }
    assert_eq!(n, sl.len());
}

#[test]
fn skiplist_overwrite_and_seek() {
    let mut sl: SkipList<u32> = SkipList::new(bytewise);
    assert_eq!(sl.insert(b"key".to_vec(), 1), None);
    assert_eq!(sl.insert(b"key".to_vec(), 2), Some(1));
    assert_eq!(sl.get(b"key"), Some(&2));
    for k in ["b", "d", "f"] {
        sl.insert(k.as_bytes().to_vec(), 0);
    }
    assert_eq!(sl.seek(b"c").key(), Some(&b"d"[..]));
    assert!(!sl.seek(b"zz").valid());
}

#[test]
fn memtable_newest_stamp_wins() {
    let mut m = Memtable::new();
    m.add(&Key::from("k"), 1, RecordKind::Put, b"old");
    m.add(&Key::from("k"), 5, RecordKind::Put, b"new");
    match m.get(b"k", 9) {
        MemLookup::Value(Value::Put(v)) => assert_eq!(v, b"new"),
        _ => panic!("expected the newest value"),
    }
    // A snapshot below the newer write sees the older one.
    match m.get(b"k", 3) {
        MemLookup::Value(Value::Put(v)) => assert_eq!(v, b"old"),
        _ => panic!("expected the snapshot value"),
    }
}

#[test]
fn memtable_tombstone_and_absence() {
    let mut m = Memtable::new();
    m.add(&Key::from("gone"), 2, RecordKind::Delete, b"");
    assert!(matches!(m.get(b"gone", 9), MemLookup::Deleted));
    assert!(matches!(m.get(b"never", 9), MemLookup::Absent));
}

#[test]
fn memtable_drain_is_internal_key_sorted() {
    let mut m = Memtable::new();
    m.add(&Key::from("b"), 1, RecordKind::Put, b"1");
    m.add(&Key::from("a"), 1, RecordKind::Put, b"2");
    m.add(&Key::from("a"), 9, RecordKind::Put, b"3");
    let drained = m.drain_sorted();
    // "a" before "b"; within "a" the newest stamp first.
    assert_eq!(user_key_of(&drained[0].0), b"a");
    assert_eq!(drained[0].1, Value::Put(b"3".to_vec()));
    assert_eq!(drained[1].1, Value::Put(b"2".to_vec()));
    assert_eq!(user_key_of(&drained[2].0), b"b");
    assert_eq!(m.entry_count(), 3);
}

#[test]
fn memtable_size_grows_with_writes() {
    let mut m = Memtable::new();
    let base = m.approximate_size();
    for i in 0..100 {
        m.add(&Key::from(format!("k{i:03}").as_str()), i as u64 + 1, RecordKind::Put, b"value");
    }
    assert!(m.approximate_size() > base);
    assert!(!m.is_empty());
}
