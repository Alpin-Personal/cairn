//! Exhaustive coverage of the scan bound, direction and limit semantics, both
//! from the memtable and after a flush, so the `KeyRange` lowering is pinned in
//! every combination the DSL can express.

use cairn::keyrange::{Bound, KeyRange};
use cairn::options::Options;
use cairn::Store;

fn loaded(flush: bool) -> Store {
    let mut s = Store::open(Options::small().with_memtable_budget(1 << 20).with_block_size(64));
    for k in ["a", "b", "c", "d", "e", "f", "g", "h"] {
        s.put(k, format!("val-{k}")).unwrap();
    }
    if flush {
        s.flush().unwrap();
    }
    s
}

fn keys(s: &Store, r: KeyRange) -> Vec<String> {
    s.scan(r)
        .unwrap()
        .into_iter()
        .map(|(k, _)| String::from_utf8_lossy(k.as_bytes()).into_owned())
        .collect()
}

#[test]
fn all_forward_from_memtable_and_segment() {
    for flush in [false, true] {
        let s = loaded(flush);
        assert_eq!(keys(&s, KeyRange::all()), vec!["a", "b", "c", "d", "e", "f", "g", "h"]);
    }
}

#[test]
fn half_open_between() {
    let s = loaded(true);
    assert_eq!(keys(&s, KeyRange::between("c", "f")), vec!["c", "d", "e"]);
    // Empty range.
    assert!(keys(&s, KeyRange::between("x", "z")).is_empty());
    // Start before the first key, end past the last.
    assert_eq!(keys(&s, KeyRange::between("", "zzz")).len(), 8);
}

#[test]
fn inclusive_and_exclusive_bounds() {
    let s = loaded(true);
    let inclusive = KeyRange {
        start: Bound::inclusive("c"),
        end: Bound::inclusive("e"),
        reverse: false,
        limit: None,
    };
    assert_eq!(keys(&s, inclusive), vec!["c", "d", "e"]);
    let exclusive = KeyRange {
        start: Bound::exclusive("c"),
        end: Bound::exclusive("e"),
        reverse: false,
        limit: None,
    };
    assert_eq!(keys(&s, exclusive), vec!["d"]);
}

#[test]
fn reversed_and_limited() {
    let s = loaded(true);
    assert_eq!(keys(&s, KeyRange::all().reversed()), vec!["h", "g", "f", "e", "d", "c", "b", "a"]);
    assert_eq!(keys(&s, KeyRange::all().with_limit(3)), vec!["a", "b", "c"]);
    assert_eq!(keys(&s, KeyRange::all().reversed().with_limit(3)), vec!["h", "g", "f"]);
    // A reversed, bounded, limited scan takes the tail of the in-range set.
    assert_eq!(
        keys(&s, KeyRange::between("b", "g").reversed().with_limit(2)),
        vec!["f", "e"]
    );
}

#[test]
fn prefix_ranges() {
    let mut s = Store::open(Options::small().with_memtable_budget(1 << 20).with_block_size(64));
    for k in ["ab", "abc", "abd", "ac", "b", "ba"] {
        s.put(k, "v").unwrap();
    }
    s.flush().unwrap();
    assert_eq!(keys(&s, KeyRange::prefix("ab")), vec!["ab", "abc", "abd"]);
    assert_eq!(keys(&s, KeyRange::prefix("a")), vec!["ab", "abc", "abd", "ac"]);
    assert_eq!(keys(&s, KeyRange::prefix("b")), vec!["b", "ba"]);
    assert!(keys(&s, KeyRange::prefix("z")).is_empty());
}

#[test]
fn scan_reflects_deletes() {
    let mut s = loaded(true);
    s.delete("c").unwrap();
    s.delete("f").unwrap();
    assert_eq!(keys(&s, KeyRange::all()), vec!["a", "b", "d", "e", "g", "h"]);
    // A delete then re-put reappears in the scan.
    s.put("c", "again").unwrap();
    assert!(keys(&s, KeyRange::all()).contains(&"c".to_string()));
}

#[test]
fn scan_merges_memtable_and_segments() {
    let mut s = loaded(true); // a..h on a segment
    s.put("c", "newer").unwrap(); // overwrite in the memtable
    s.put("z", "fresh").unwrap(); // memtable-only key
    let rows = s.scan(KeyRange::all()).unwrap();
    let map: std::collections::BTreeMap<String, String> = rows
        .into_iter()
        .map(|(k, v)| {
            (
                String::from_utf8_lossy(k.as_bytes()).into_owned(),
                String::from_utf8_lossy(v.bytes()).into_owned(),
            )
        })
        .collect();
    assert_eq!(map.get("c").unwrap(), "newer");
    assert_eq!(map.get("z").unwrap(), "fresh");
    assert_eq!(map.len(), 9);
}
