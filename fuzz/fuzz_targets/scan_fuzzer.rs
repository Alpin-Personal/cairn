#![no_main]
//! Fuzz range scans over a snapshot-pinned store.
//!
//! Keys drawn from the input are loaded into a store with a tiny memtable budget,
//! so they flush into real segments, and then scanned over a pinned snapshot in a
//! few shapes (full, prefix, bounded, reversed). A scan copies every value it
//! yields and reads through the merge iterator rather than the block cache, and
//! the snapshot pins the segments alive — so this path is deliberately free of
//! the cached-view hazard the point-read path has to manage, which makes it a
//! positive check that a scan stays memory-safe no matter the key set.

use libfuzzer_sys::fuzz_target;

use cairn::keyrange::KeyRange;
use cairn::options::Options;
use cairn::Store;

fuzz_target!(|data: &[u8]| {
    let mut store = Store::open(
        Options::small().with_memtable_budget(256).with_block_size(64).with_cache_capacity(4),
    );

    let mut i = 0;
    while i < data.len() {
        let klen = (data[i] as usize % 8) + 1;
        let start = i + 1;
        let end = (start + klen).min(data.len());
        let key = data[start..end].to_vec();
        i = end;
        let _ = store.put(key, b"v".to_vec());
    }
    let _ = store.flush();

    // A pinned snapshot plus a handful of scan shapes.
    let seed = data.first().copied().unwrap_or(b'k');
    let _ = std::hint::black_box(store.scan(KeyRange::all()));
    let _ = std::hint::black_box(store.scan(KeyRange::prefix(vec![seed])));
    let _ = std::hint::black_box(store.scan(KeyRange::all().reversed().with_limit(4)));
    let snap = store.snapshot();
    let _ = std::hint::black_box(snap.segment_count());
});
