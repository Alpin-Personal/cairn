//! A larger deterministic workload that pushes the engine through many memtable
//! flushes and compactions, then checks the whole keyspace reads back correctly.
//! This is the closest thing to a soak test the suite has, and it is the case
//! that most exercises the merge-across-levels path.

use std::collections::BTreeMap;

use cairn::keyrange::KeyRange;
use cairn::options::Options;
use cairn::Store;

struct Lcg(u64);
impl Lcg {
    fn new(seed: u64) -> Lcg {
        Lcg(seed)
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(2862933555777941757).wrapping_add(3037000493);
        self.0 >> 16
    }
}

#[test]
fn large_mixed_workload_stays_consistent() {
    let mut store = Store::open(
        Options::small()
            .with_memtable_budget(3072)
            .with_block_size(128)
            .with_cache_capacity(16)
            .with_compaction_trigger(5),
    );
    let mut model: BTreeMap<String, String> = BTreeMap::new();
    let mut rng = Lcg::new(0xfeed_face);

    for step in 0..8000u64 {
        let roll = rng.next() % 100;
        let k = format!("key{:05}", rng.next() % 1000);
        if roll < 65 {
            let v = format!("val{}", rng.next() % 1_000_000);
            store.put(k.clone(), v.clone().into_bytes()).unwrap();
            model.insert(k, v);
        } else if roll < 80 {
            store.delete(k.clone()).unwrap();
            model.remove(&k);
        } else if roll < 97 {
            let got = store.get(k.as_bytes()).unwrap();
            let want = model.get(&k).map(|s| s.clone().into_bytes());
            assert_eq!(got, want, "get mismatch at step {step}");
        } else {
            store.flush().unwrap();
        }
    }

    store.flush().unwrap();

    // Every live key reads its model value.
    for (k, v) in &model {
        assert_eq!(store.get(k.as_bytes()).unwrap(), Some(v.clone().into_bytes()), "final get {k}");
    }

    // A full scan equals the model exactly.
    let rows = store.scan(KeyRange::all()).unwrap();
    let scanned: BTreeMap<String, String> = rows
        .into_iter()
        .map(|(k, v)| {
            (
                String::from_utf8_lossy(k.as_bytes()).into_owned(),
                String::from_utf8_lossy(v.bytes()).into_owned(),
            )
        })
        .collect();
    assert_eq!(scanned, model);

    // The engine did real work.
    let stats = store.stats();
    assert!(stats.flushes > 0);
    assert!(stats.puts > 1000);
}

#[test]
fn wide_key_scan_bounds_hold_at_scale() {
    let mut store = Store::open(Options::small().with_memtable_budget(2048).with_block_size(96));
    for i in 0..2000u32 {
        store.put(format!("k{i:05}"), format!("{i}")).unwrap();
    }
    store.flush().unwrap();
    // A bounded slice of the middle of the keyspace.
    let rows = store.scan(KeyRange::between("k00500", "k00600")).unwrap();
    assert_eq!(rows.len(), 100);
    assert_eq!(rows[0].0.as_bytes(), b"k00500");
    assert_eq!(rows[99].0.as_bytes(), b"k00599");
    // A limit caps the result.
    let capped = store.scan(KeyRange::all().with_limit(10)).unwrap();
    assert_eq!(capped.len(), 10);
    assert_eq!(capped[0].0.as_bytes(), b"k00000");
}
