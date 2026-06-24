//! End-to-end exercises of the [`Store`] surface a caller actually touches.
//!
//! The unit tests inside the crate check each layer in isolation — the memtable,
//! a single segment, the merge iterator, the scan bounds. This file sits one step
//! back and drives the whole engine through its public entry points only: `put`,
//! `get`, `delete`, `merge`, `flush`, `compact` and `scan`. Nothing here reaches
//! into an internal module, so these cases double as a description of the
//! contract the store promises regardless of how the pieces underneath are wired.
//!
//! Two behaviours matter most and are easy to get wrong when writes straddle the
//! boundary between the in-memory buffer and the flushed segments. The first is
//! recency: the newest stamped write for a key must win, whether the older
//! version is still buffered or already sitting in a segment, and a delete has to
//! keep shadowing a flushed value until compaction can finally drop both. The
//! second is ordering: a range scan returns keys in lexicographic order (reversed
//! on request), honours a half-open bound, and stops the moment it steps past a
//! prefix — the property the on-segment index and the memtable skip list are both
//! built to preserve.
//!
//! The stores here are deliberately tuned small: a tiny block size so a few dozen
//! keys span many blocks, a roomy memtable budget so writes stay buffered until an
//! explicit `flush`, and a low compaction trigger so folding segments together is
//! reachable in a handful of flushes. That keeps every case cheap while still
//! pushing reads down the segment path rather than answering everything from
//! memory. Cursors and the telemetry ring are intentionally out of scope; this
//! module is only about the key/value store proper.

use cairn::keyrange::KeyRange;
use cairn::options::Options;
use cairn::{Key, Store, Value};

/// A store that keeps writes buffered (a large memtable budget) yet uses tiny
/// blocks, so an explicit `flush` still spreads a few dozen keys across many
/// blocks. This is the workhorse configuration for the read and scan cases.
fn buffered_store() -> Store {
    Store::open(Options::small().with_memtable_budget(1 << 20).with_block_size(64))
}

/// Pull just the user keys out of a scan result, as owned byte vectors, so a case
/// can assert on ordering without threading the value payloads through.
fn user_keys(rows: &[(Key, Value)]) -> Vec<Vec<u8>> {
    rows.iter().map(|(k, _)| k.as_bytes().to_vec()).collect()
}

/// A freshly stored value reads straight back out of the memtable, and a key that
/// was never written reads as absent rather than as an error.
#[test]
fn put_then_get_returns_value() {
    let mut s = buffered_store();
    s.put("alpha", "one").unwrap();
    s.put("beta", "two").unwrap();
    assert_eq!(s.get(b"alpha").unwrap(), Some(b"one".to_vec()));
    assert_eq!(s.get(b"beta").unwrap(), Some(b"two".to_vec()));
    assert_eq!(s.get(b"absent").unwrap(), None);
}

/// A second write to the same key carries a higher stamp, so the newer value
/// wins — both while the older version is still buffered and after the older
/// version has been flushed into a segment.
#[test]
fn overwrite_latest_wins() {
    let mut s = buffered_store();
    s.put("k", "first").unwrap();
    s.put("k", "second").unwrap();
    assert_eq!(s.get(b"k").unwrap(), Some(b"second".to_vec()));

    // Flush the current value down to a segment, then overwrite from the memtable.
    s.flush().unwrap();
    s.put("k", "third").unwrap();
    assert_eq!(s.get(b"k").unwrap(), Some(b"third".to_vec()));
}

/// A delete after a flush leaves the flushed value in a lower segment, but the
/// tombstone in the memtable must shadow it so the key reads as gone.
#[test]
fn delete_tombstone_hides_flushed_value() {
    let mut s = buffered_store();
    s.put("doomed", "payload").unwrap();
    s.flush().unwrap();
    assert_eq!(s.get(b"doomed").unwrap(), Some(b"payload".to_vec()));

    s.delete("doomed").unwrap();
    assert_eq!(s.get(b"doomed").unwrap(), None);
}

/// With a 64-byte block size, sixty keys pack into a segment that is many blocks
/// wide. Every one of them must still be findable after the flush, including the
/// first, the last, and several in the interior that land in different blocks.
#[test]
fn get_spans_multiple_blocks_after_flush() {
    let mut s = buffered_store();
    for i in 0..60 {
        s.put(format!("key{i:04}"), format!("val{i}")).unwrap();
    }
    s.flush().unwrap();
    assert_eq!(s.segment_count(), 1);

    for i in [0usize, 1, 17, 33, 58, 59] {
        let want = format!("val{i}").into_bytes();
        assert_eq!(s.get(format!("key{i:04}").as_bytes()).unwrap(), Some(want));
    }
    assert_eq!(s.get(b"key9999").unwrap(), None);
}

/// A prefix scan returns exactly the contiguous run under that prefix, in key
/// order, and a half-open `between` range includes its lower bound but stops
/// before its upper bound.
#[test]
fn scan_prefix_and_between_are_ordered() {
    let mut s = buffered_store();
    for k in ["u:1", "u:2", "u:3", "v:1", "t:9"] {
        s.put(k, "x").unwrap();
    }

    let by_prefix = s.scan(KeyRange::prefix("u:")).unwrap();
    assert_eq!(user_keys(&by_prefix), vec![b"u:1".to_vec(), b"u:2".to_vec(), b"u:3".to_vec()]);

    let ranged = s.scan(KeyRange::between("u:1", "u:3")).unwrap();
    assert_eq!(user_keys(&ranged), vec![b"u:1".to_vec(), b"u:2".to_vec()]);
}

/// A full scan walks every live key ascending; adding `reversed` flips the order,
/// and a limit on the reversed scan takes the largest keys first.
#[test]
fn scan_all_and_reversed_limit() {
    let mut s = buffered_store();
    for k in ["a", "b", "c", "d", "e"] {
        s.put(k, "x").unwrap();
    }

    let all = s.scan(KeyRange::all()).unwrap();
    assert_eq!(
        user_keys(&all),
        vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec(), b"d".to_vec(), b"e".to_vec()],
    );

    let tail = s.scan(KeyRange::all().reversed().with_limit(2)).unwrap();
    assert_eq!(user_keys(&tail), vec![b"e".to_vec(), b"d".to_vec()]);
}

/// Flushing three overlapping rounds reaches the compaction trigger, which folds
/// the live segments back into one. The read path must be untouched by the fold:
/// the newest value of every key stays readable afterward.
#[test]
fn compaction_collapses_segment_count() {
    let mut s = Store::open(
        Options::small()
            .with_memtable_budget(1 << 20)
            .with_block_size(64)
            .with_compaction_trigger(3),
    );
    // The three rounds cover the same keys, so the segments overlap and fold.
    for round in 0..3 {
        for i in 0..5 {
            s.put(format!("k{i}"), format!("v{round}{i}")).unwrap();
        }
        s.flush().unwrap();
    }

    // Three overlapping flushes hit the trigger, so the live set collapses to a
    // single segment rather than lingering at three.
    assert!(s.segment_count() <= 1);
    assert_eq!(s.get(b"k0").unwrap(), Some(b"v20".to_vec()));
    assert_eq!(s.get(b"k3").unwrap(), Some(b"v23".to_vec()));
    assert_eq!(s.get(b"k4").unwrap(), Some(b"v24".to_vec()));
}

/// A bare `merge` with no prior write records the operand as the key's current
/// value, so a point read returns exactly the operand bytes.
#[test]
fn merge_returns_operand() {
    let mut s = buffered_store();
    s.merge("counter", "delta-3").unwrap();
    assert_eq!(s.get(b"counter").unwrap(), Some(b"delta-3".to_vec()));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store with nothing written has no segments, answers every read as
    /// absent, and yields an empty scan.
    #[test]
    fn empty_store_reads_nothing() {
        let mut s = buffered_store();
        assert_eq!(s.segment_count(), 0);
        assert_eq!(s.get(b"anything").unwrap(), None);
        assert!(s.scan(KeyRange::all()).unwrap().is_empty());
    }

    /// A scan sees writes that are still buffered in the memtable, without any
    /// intervening flush, and returns them in key order.
    #[test]
    fn scan_reads_unflushed_memtable() {
        let mut s = buffered_store();
        s.put("m", "1").unwrap();
        s.put("g", "2").unwrap();
        let rows = s.scan(KeyRange::all()).unwrap();
        assert_eq!(user_keys(&rows), vec![b"g".to_vec(), b"m".to_vec()]);
    }
}
