#![no_main]
//! Drive the store with an operation stream.
//!
//! The input is decoded into a sequence of store operations — put, get, delete,
//! flush, and the positioned-cursor group (open, read, look-ahead read). Each length prefix is
//! clamped to what is left in the input and bounded in size, so no operation can
//! be coaxed into an unbounded allocation. The store is opened with small blocks
//! and a tight block cache so a handful of keys spread across several on-disk
//! blocks, exercising the cache eviction path. The property is memory safety
//! across arbitrary interleavings of the operations.

use libfuzzer_sys::fuzz_target;

use cairn::options::Options;
use cairn::Store;

/// Read a length-prefixed byte string: one length byte (bounded), then the bytes.
fn take_bytes(data: &[u8], i: usize) -> (Vec<u8>, usize) {
    if i >= data.len() {
        return (Vec::new(), i);
    }
    let want = data[i] as usize;
    let start = i + 1;
    let n = want.min(32).min(data.len().saturating_sub(start));
    let end = start + n;
    (data[start..end].to_vec(), end)
}

fuzz_target!(|data: &[u8]| {
    let mut store = Store::open(
        Options::small()
            .with_memtable_budget(1 << 20)
            .with_block_size(64)
            .with_cache_capacity(4),
    );

    let mut i = 0;
    while i < data.len() {
        let tag = data[i] % 8;
        i += 1;
        match tag {
            0 | 1 => {
                let (key, ni) = take_bytes(data, i);
                let (val, ni2) = take_bytes(data, ni);
                i = ni2;
                let _ = store.put(key, val);
            }
            2 => {
                let (key, ni) = take_bytes(data, i);
                i = ni;
                let _ = std::hint::black_box(store.get(&key));
            }
            3 => {
                let (key, ni) = take_bytes(data, i);
                i = ni;
                let _ = store.delete(key);
            }
            4 => {
                let _ = store.flush();
            }
            5 => {
                let (key, ni) = take_bytes(data, i);
                i = ni;
                let _ = store.open_cursor(&key);
            }
            6 => {
                let _ = std::hint::black_box(store.cursor_value());
            }
            _ => {
                let _ = std::hint::black_box(store.cursor_peek_value());
            }
        }
    }
});
