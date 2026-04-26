//! Open-time recovery: rebuild in-memory state from the durable log.
//!
//! When a store opens it must reconstruct exactly the writes that were durable
//! when it last closed or crashed. That is a two-part replay: the [`manifest`]
//! tells which segments are live and where numbering resumes, and the tail of
//! the [`wal`] holds the writes that had not yet been flushed into a segment.
//! [`recover_wal`] walks that log tail into a fresh memtable and reports the
//! highest stamp it saw so the store can resume stamping above it.
//!
//! Recovery is defined over untrusted bytes — the `wal_fuzzer` target drives this
//! path directly — so it never trusts a length or a checksum: [`wal::replay`]
//! stops at the first frame it cannot decode, and a bad header is a clean error,
//! never a panic.
//!
//! [`manifest`]: crate::manifest
//! [`wal`]: crate::wal

use crate::error::Result;
use crate::internalkey::Stamp;
use crate::manifest::{self, ManifestState};
use crate::memtable::Memtable;
use crate::wal;

/// The state recovered from a WAL tail.
pub struct Recovered {
    /// The memtable rebuilt from the durable writes.
    pub mem: Memtable,
    /// One past the highest stamp seen, where the store resumes stamping.
    pub next_stamp: Stamp,
    /// Number of records replayed.
    pub records: usize,
    /// Whether the log ended on a clean frame boundary.
    pub clean: bool,
}

/// Replay a WAL byte log into a fresh memtable.
pub fn recover_wal(wal_bytes: &[u8]) -> Result<Recovered> {
    let mut mem = Memtable::new();
    let mut max_stamp: Stamp = 0;
    let summary = wal::replay(wal_bytes, |rec| {
        if rec.stamp > max_stamp {
            max_stamp = rec.stamp;
        }
        mem.add(&rec.key, rec.stamp, rec.value.kind(), rec.value.bytes());
    })?;
    Ok(Recovered { mem, next_stamp: max_stamp.saturating_add(1), records: summary.records, clean: summary.clean })
}

/// Replay a manifest byte log into the live-set state.
pub fn recover_manifest(manifest_bytes: &[u8]) -> Result<ManifestState> {
    manifest::replay(manifest_bytes)
}

/// Reconcile a WAL recovery against a manifest: the store resumes stamping above
/// whichever of the two recorded a higher stamp, so a flushed-but-unlogged write
/// and a logged-but-unflushed write both stay ordered.
pub fn resume_stamp(wal: &Recovered, manifest: &ManifestState) -> Stamp {
    wal.next_stamp.max(manifest.next_stamp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::Key;
    use crate::memtable::MemLookup;
    use crate::record::Record;
    use crate::value::Value;
    use crate::wal::WalWriter;

    #[test]
    fn recover_rebuilds_memtable() {
        let mut w = WalWriter::new();
        w.append(&Record::new(1, Key::from("a"), Value::put("1"))).unwrap();
        w.append(&Record::new(2, Key::from("b"), Value::put("2"))).unwrap();
        w.append(&Record::new(3, Key::from("a"), Value::Delete)).unwrap();
        let rec = recover_wal(&w.into_bytes()).unwrap();
        assert_eq!(rec.records, 3);
        assert_eq!(rec.next_stamp, 4);
        assert!(rec.clean);
        assert!(matches!(rec.mem.get(b"a", 9), MemLookup::Deleted));
        assert!(matches!(rec.mem.get(b"b", 9), MemLookup::Value(Value::Put(_))));
    }

    #[test]
    fn recover_from_torn_log() {
        let mut w = WalWriter::new();
        w.append(&Record::new(1, Key::from("a"), Value::put("1"))).unwrap();
        w.append(&Record::new(2, Key::from("b"), Value::put("2"))).unwrap();
        let mut bytes = w.into_bytes();
        bytes.truncate(bytes.len() - 5);
        let rec = recover_wal(&bytes).unwrap();
        assert_eq!(rec.records, 1);
        assert!(!rec.clean);
    }

    #[test]
    fn arbitrary_bytes_recover_without_panic() {
        for n in 0..48u8 {
            let junk: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
            let _ = recover_wal(&junk);
        }
    }
}
