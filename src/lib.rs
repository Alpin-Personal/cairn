//! # cairn
//!
//! `cairn` is a small embedded key/value store with a rolling time-window
//! aggregator riding on the same append stream. It has no external
//! dependencies: the checksum, the hash, the skip list, the bloom filter and the
//! LRU block cache are all in this crate.
//!
//! ## Shape
//!
//! Writes land in a write-ahead log ([`wal`]) and an in-memory sorted buffer
//! ([`memtable`], over a bump [`arena`] and a [`skiplist`]). When the memtable
//! fills it is sealed and flushed to an immutable [`segment`] of packed
//! [`block`]s. A read merges the memtable with the live segments — the set of
//! which is tracked as an append-only [`manifest`] and snapshotted by a
//! [`version`] — youngest [`internalkey`] stamp winning, via a k-way
//! [`mergeiter`]. [`compact`] folds overlapping segments together.
//!
//! The telemetry half is independent: a fixed-capacity [`ring`] of samples with
//! a sliding [`window`], maintaining rolling [`aggregate`]s, a [`histogram`] and
//! a [`downsample`]d long view.
//!
//! Nothing here starts a thread or touches the filesystem except where the CLI
//! explicitly reads or writes a directory; a store is a plain owned value.

pub mod aggregate;
pub mod arena;
pub mod batch;
pub mod block;
pub mod blockbuilder;
pub mod blockcache;
pub mod checkpoint;
pub mod checksum;
pub mod codec;
pub mod compact;
pub mod cursor;
pub mod downsample;
pub mod error;
pub mod filter;
pub mod filterblock;
pub mod footer;
pub mod hashx;
pub mod hexdump;
pub mod histogram;
pub mod internalkey;
pub mod iterutil;
pub mod key;
pub mod keyrange;
pub mod manifest;
pub mod memtable;
pub mod mergeiter;
pub mod options;
pub mod pretty;
pub mod record;
pub mod recover;
pub mod ring;
pub mod scan;
pub mod segment;
pub mod skiplist;
pub mod snapshot;
pub mod stats;
pub mod store;
pub mod value;
pub mod varint;
pub mod version;
pub mod wal;
pub mod window;

pub use error::{Error, Result};
pub use key::{Key, KeyRef};
pub use store::Store;
pub use value::{RecordKind, Value};

/// The library version, surfaced by the CLI `version` command and stamped into
/// the segment footer so an older reader rejects a newer segment.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The format revision written into segment footers and the manifest header.
/// Bumped when the on-format layout changes incompatibly.
pub const FORMAT_VERSION: u32 = 1;

/// Magic prefix on an immutable segment's footer: "cairnSEG" tag, chosen so a
/// stray text file is never mistaken for one.
pub const SEGMENT_MAGIC: [u8; 8] = *b"crnSEG\x01\xa7";

/// Magic prefix on a write-ahead log file header.
pub const WAL_MAGIC: [u8; 8] = *b"crnWAL\x01\xa7";

/// Magic prefix on the manifest (segment edit log).
pub const MANIFEST_MAGIC: [u8; 8] = *b"crnMAN\x01\xa7";
