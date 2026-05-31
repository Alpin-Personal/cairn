//! A worked example: driving a `cairn` store from open to teardown.
//!
//! This program exists so the crate ships something you can actually run. It is
//! a single `main` that opens a store, writes a batch of records, seals them
//! into an immutable segment with an explicit flush, then reads them back
//! through point lookups and two range scans. It is the shortest honest
//! demonstration that the write path, the flush and the read path agree.
//!
//! The store is opened with a deliberately small block size and a roomy
//! memtable budget. Small blocks make a few dozen keys span several packed
//! blocks, so a scan genuinely exercises the block index and cache; the large
//! budget keeps every write buffered in the memtable until the explicit
//! `flush`, so the example decides exactly when a segment is born.
//!
//! Nothing here touches the filesystem or starts a thread — a store is a plain
//! owned value — and the file is meant to be read top to bottom as a tour of
//! the public API. Run it with `cargo run --example keyvalue`.

use cairn::keyrange::KeyRange;
use cairn::options::Options;
use cairn::{Key, Result, Store, Value};

/// The canonical key for record `i`: a zero-padded `user:NNN` so the ids sort
/// numerically under plain lexicographic byte comparison.
fn user_key(i: usize) -> String {
    format!("user:{i:03}")
}

/// The value stored under [`user_key`] for record `i`. Just enough structure to
/// be recognizable when it is printed back out.
fn value_for(i: usize) -> String {
    format!("name=u{i} region=r{}", i % 4)
}

/// Write `count` records into `store`, one put per key. Kept separate from
/// `main` so a test can seed a store exactly the way the demo does.
fn seed(store: &mut Store, count: usize) -> Result<()> {
    for i in 0..count {
        store.put(user_key(i), value_for(i))?;
    }
    Ok(())
}

/// Render one scanned row as `key = value`, decoding both sides as UTF-8 for
/// display. The store itself treats keys and values as opaque bytes.
fn render_row(row: &(Key, Value)) -> String {
    let key = String::from_utf8_lossy(row.0.as_bytes());
    let val = String::from_utf8_lossy(row.1.bytes());
    format!("{key} = {val}")
}

/// Open a store, populate it, and exercise reads, a delete and two scans,
/// printing what the engine returns at each step.
fn main() -> Result<()> {
    let mut store = Store::open(Options::small().with_memtable_budget(1 << 20).with_block_size(64));

    // Buffer a batch of records, then seal them into one immutable segment.
    let count = 30;
    seed(&mut store, count)?;
    store.flush()?;
    println!("wrote {count} records; live segments = {}", store.segment_count());

    // A handful of point reads served straight out of the flushed segment.
    println!("\npoint reads:");
    for i in [0usize, 7, 15, 29] {
        let key = user_key(i);
        match store.get(key.as_bytes())? {
            Some(bytes) => println!("  {key} -> {}", String::from_utf8_lossy(&bytes)),
            None => println!("  {key} -> <absent>"),
        }
    }

    // Delete one key; the tombstone shadows the value already in the segment.
    let gone = user_key(7);
    store.delete(gone.clone())?;
    println!("\ndeleted {gone}; get now -> {:?}", store.get(gone.as_bytes())?);

    // A prefix scan. Every id 000..029 begins with "user:0", so this covers the
    // whole set, less the key we just deleted.
    println!("\nprefix scan of \"user:0\":");
    let prefixed = store.scan(KeyRange::prefix("user:0"))?;
    for row in prefixed.iter().take(4) {
        println!("  {}", render_row(row));
    }
    println!("  ... ({} rows total)", prefixed.len());

    // A bounded, half-open scan over [user:010, user:015).
    println!("\nbounded scan [user:010, user:015):");
    let bounded = store.scan(KeyRange::between("user:010", "user:015"))?;
    for row in &bounded {
        println!("  {}", render_row(row));
    }
    println!("  ({} rows total)", bounded.len());

    // Engine counters for the whole session.
    let stats = store.stats();
    println!("\nstats:");
    println!("  puts={} deletes={} gets={} flushes={}", stats.puts, stats.deletes, stats.gets, stats.flushes);
    println!("  segments_created={} bytes_written={}", stats.segments_created, stats.bytes_written);
    println!("  cache hit rate = {:.2}", stats.cache_hit_rate);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store seeded with 30 records and flushed to a single segment, matching
    /// the demo's starting state.
    fn built() -> Store {
        let mut s =
            Store::open(Options::small().with_memtable_budget(1 << 20).with_block_size(64));
        seed(&mut s, 30).unwrap();
        s.flush().unwrap();
        s
    }

    #[test]
    fn keys_are_zero_padded_and_sort_numerically() {
        assert_eq!(user_key(7), "user:007");
        assert!(user_key(9) < user_key(10));
    }

    #[test]
    fn seeded_values_read_back() {
        let mut s = built();
        assert_eq!(s.get(user_key(3).as_bytes()).unwrap(), Some(value_for(3).into_bytes()));
        assert_eq!(s.get(b"user:999").unwrap(), None);
    }

    #[test]
    fn delete_removes_from_point_read_and_scan() {
        let mut s = built();
        s.delete(user_key(7)).unwrap();
        assert_eq!(s.get(user_key(7).as_bytes()).unwrap(), None);
        let rows = s.scan(KeyRange::prefix("user:0")).unwrap();
        // All 30 ids begin with "user:0"; the deleted 007 drops out, leaving 29.
        assert_eq!(rows.len(), 29);
        assert!(!rows.iter().any(|(k, _)| k.as_bytes() == b"user:007"));
    }

    #[test]
    fn bounded_scan_is_half_open() {
        let s = built();
        let rows = s.scan(KeyRange::between("user:010", "user:015")).unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows.first().unwrap().0.as_bytes(), b"user:010");
        assert_eq!(rows.last().unwrap().0.as_bytes(), b"user:014");
    }

    #[test]
    fn render_row_formats_key_and_value() {
        let row = (Key::from("user:001"), Value::put("hello"));
        assert_eq!(render_row(&row), "user:001 = hello");
    }
}
