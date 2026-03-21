//! The write-ahead log: the durable record of writes not yet in a segment.
//!
//! Before a write is acknowledged it is appended here as a self-checking record
//! frame (see [`crate::record`]). If the process stops before the memtable is
//! flushed, [`replay`] walks the log at the next open and rebuilds exactly the
//! writes that were durable. A WAL file is a small fixed header — magic plus a
//! format version — followed by back-to-back frames.
//!
//! Replay is deliberately forgiving of a **torn tail**: the last frame may be
//! half-written if the process died mid-append, so a short read or a checksum
//! failure at the end is not corruption, it is the boundary of what was durable.
//! [`replay`] stops there and reports how far it got. Because `wal_fuzzer` feeds
//! this arbitrary bytes, replay treats *any* frame it cannot decode as that
//! boundary rather than trusting the rest of the buffer.

use crate::codec::{ByteReader, ByteWriter};
use crate::error::{Error, Result};
use crate::record::{decode_record, encode_record, Record};
use crate::{FORMAT_VERSION, WAL_MAGIC};

/// The fixed WAL header length: magic plus format version.
pub const WAL_HEADER_LEN: usize = WAL_MAGIC.len() + 4;

/// Accumulates WAL bytes in memory; the CLI is what flushes them to a file.
pub struct WalWriter {
    buf: ByteWriter,
    frames: usize,
}

impl Default for WalWriter {
    fn default() -> WalWriter {
        WalWriter::new()
    }
}

impl WalWriter {
    /// A fresh log with its header written.
    pub fn new() -> WalWriter {
        let mut buf = ByteWriter::new();
        buf.raw(&WAL_MAGIC);
        buf.u32(FORMAT_VERSION);
        WalWriter { buf, frames: 0 }
    }

    /// Append one record frame.
    pub fn append(&mut self, rec: &Record) -> Result<()> {
        encode_record(&mut self.buf, rec)?;
        self.frames += 1;
        Ok(())
    }

    /// The current byte length, which doubles as a durable offset a checkpoint
    /// can remember and truncate back to.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames == 0
    }

    pub fn frame_count(&self) -> usize {
        self.frames
    }

    pub fn bytes(&self) -> &[u8] {
        self.buf.as_slice()
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf.into_vec()
    }

    /// Start over with an empty log after the memtable it recorded has been
    /// flushed and a checkpoint written.
    pub fn reset(&mut self) {
        *self = WalWriter::new();
    }
}

/// What a replay found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplaySummary {
    /// Number of records handed to the callback.
    pub records: usize,
    /// True if the log ended exactly on a frame boundary; false if a torn or
    /// undecodable tail was skipped.
    pub clean: bool,
}

/// Validate a WAL header, returning a reader positioned at the first frame.
fn open<'a>(bytes: &'a [u8]) -> Result<ByteReader<'a>> {
    let mut r = ByteReader::new(bytes);
    let magic = r.take(WAL_MAGIC.len())?;
    if magic != WAL_MAGIC {
        return Err(Error::BadMagic);
    }
    let version = r.u32()?;
    if version != FORMAT_VERSION {
        return Err(Error::corrupt("wal written by an incompatible format version"));
    }
    Ok(r)
}

/// Replay every intact frame in `bytes`, calling `f` with each decoded record in
/// log order. Stops at the first frame that will not decode, treating it as the
/// torn tail. A bad header is a hard error; a bad frame is just the end.
pub fn replay<F: FnMut(Record)>(bytes: &[u8], mut f: F) -> Result<ReplaySummary> {
    let mut r = open(bytes)?;
    let mut records = 0;
    loop {
        if r.is_empty() {
            return Ok(ReplaySummary { records, clean: true });
        }
        match decode_record(&mut r) {
            Ok(rec) => {
                f(rec);
                records += 1;
            }
            Err(_) => {
                // A short, checksum-bad, or otherwise undecodable frame marks the
                // durable boundary; everything up to here stands.
                return Ok(ReplaySummary { records, clean: false });
            }
        }
    }
}

/// Collect a WAL's intact records into a vector, for the tests and the CLI's
/// `inspect` command.
pub fn read_all(bytes: &[u8]) -> Result<(Vec<Record>, ReplaySummary)> {
    let mut out = Vec::new();
    let summary = replay(bytes, |rec| out.push(rec))?;
    Ok((out, summary))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::Key;
    use crate::value::Value;

    fn rec(stamp: u64, k: &str, v: &str) -> Record {
        Record::new(stamp, Key::from(k), Value::put(v))
    }

    #[test]
    fn append_and_replay() {
        let mut w = WalWriter::new();
        w.append(&rec(1, "a", "1")).unwrap();
        w.append(&rec(2, "b", "2")).unwrap();
        w.append(&Record::new(3, Key::from("a"), Value::Delete)).unwrap();
        let bytes = w.into_bytes();
        let (records, summary) = read_all(&bytes).unwrap();
        assert_eq!(records.len(), 3);
        assert!(summary.clean);
        assert_eq!(records[0].stamp, 1);
        assert!(records[2].value.is_tombstone());
    }

    #[test]
    fn torn_tail_is_recovered_cleanly() {
        let mut w = WalWriter::new();
        w.append(&rec(1, "a", "1")).unwrap();
        w.append(&rec(2, "b", "2")).unwrap();
        let mut bytes = w.into_bytes();
        // Chop the last few bytes to simulate a half-written final frame.
        bytes.truncate(bytes.len() - 4);
        let (records, summary) = read_all(&bytes).unwrap();
        assert_eq!(records.len(), 1);
        assert!(!summary.clean);
    }

    #[test]
    fn bad_header_is_hard_error() {
        let junk = vec![0u8; 20];
        assert_eq!(replay(&junk, |_| {}), Err(Error::BadMagic));
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        for n in 0..40usize {
            let junk: Vec<u8> = (0..n as u8).map(|i| i.wrapping_mul(31).wrapping_add(7)).collect();
            let _ = read_all(&junk);
        }
        // Valid header, then garbage body: replay stops at the garbage.
        let mut w = WalWriter::new();
        w.append(&rec(1, "k", "v")).unwrap();
        let mut bytes = w.into_bytes();
        bytes.extend_from_slice(&[0xff; 16]);
        let (records, summary) = read_all(&bytes).unwrap();
        assert_eq!(records.len(), 1);
        assert!(!summary.clean);
    }
}
