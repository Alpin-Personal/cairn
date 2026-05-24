//! Write batches: building a [`Batch`] and applying it atomically to the store.

use cairn::batch::{Batch, Op};
use cairn::key::Key;
use cairn::keyrange::KeyRange;
use cairn::options::Options;
use cairn::Store;

#[test]
fn batch_builds_in_order() {
    let mut b = Batch::new();
    b.put("a", "1").delete("b").merge("c", "+2");
    assert_eq!(b.len(), 3);
    assert_eq!(b.ops()[0], Op::Put(Key::from("a"), b"1".to_vec()));
    assert_eq!(b.ops()[1], Op::Delete(Key::from("b")));
    assert!(matches!(&b.ops()[2], Op::Merge(_, _)));
    assert!(b.estimated_size() > 0);
}

#[test]
fn apply_lands_every_op() {
    let mut s = Store::open(Options::small().with_memtable_budget(1 << 20).with_block_size(64));
    // Seed a key that the batch will delete.
    s.put("b", "stale").unwrap();

    let mut batch = Batch::new();
    for i in 0..20 {
        batch.put(format!("row{i:02}"), format!("v{i}"));
    }
    batch.delete("b");
    s.apply(&batch).unwrap();

    assert_eq!(s.get(b"row00").unwrap(), Some(b"v0".to_vec()));
    assert_eq!(s.get(b"row19").unwrap(), Some(b"v19".to_vec()));
    assert_eq!(s.get(b"b").unwrap(), None);
}

#[test]
fn apply_survives_a_flush() {
    let mut s = Store::open(Options::small().with_memtable_budget(512).with_block_size(64));
    let mut batch = Batch::new();
    for i in 0..60 {
        batch.put(format!("k{i:03}"), format!("value-number-{i}"));
    }
    s.apply(&batch).unwrap();
    s.flush().unwrap();
    // Everything is still readable off the segment(s).
    let rows = s.scan(KeyRange::all()).unwrap();
    assert_eq!(rows.len(), 60);
    assert_eq!(s.get(b"k042").unwrap(), Some(b"value-number-42".to_vec()));
}

#[test]
fn empty_batch_is_a_noop() {
    let mut s = Store::open(Options::default());
    let batch = Batch::new();
    assert!(batch.is_empty());
    s.apply(&batch).unwrap();
    assert_eq!(s.stats().puts, 0);
}

#[test]
fn contains_reports_liveness() {
    let mut s = Store::open(Options::small().with_memtable_budget(1 << 20).with_block_size(64));
    s.put("here", "yes").unwrap();
    s.flush().unwrap();
    assert!(s.contains(b"here").unwrap());
    assert!(!s.contains(b"absent").unwrap());
    s.delete("here").unwrap();
    assert!(!s.contains(b"here").unwrap());
}
