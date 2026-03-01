//! One log record and its framing.
//!
//! A record is the atom the write-ahead log and the recovery path move around:
//! a stamped key/value triple. On the wire it is a self-checking frame —
//!
//! ```text
//!   [ body_len : u32 ][ crc32 : u32 ][ ---------- body ---------- ]
//!                                     stamp:u64  kind:u8  key:blob  payload:blob
//! ```
//!
//! — where the CRC covers the body and the length lets a reader find the next
//! frame without parsing this one. [`decode_record`] validates the length, the
//! checksum, the kind byte and every inner length before it hands back a
//! [`Record`]; anything malformed is an [`Error`], never a panic. That property
//! is what the `record_fuzzer` target leans on: it throws arbitrary bytes at
//! this decoder and asserts only that it never crashes.

use crate::codec::{ByteReader, ByteWriter};
use crate::error::{Error, Result};
use crate::internalkey::Stamp;
use crate::key::Key;
use crate::value::{RecordKind, Value};

/// The largest key the framing accepts, so a corrupt or hostile length cannot
/// coax the store into a giant copy. One mebibyte is already absurd for a key.
pub const MAX_KEY_LEN: usize = 1 << 20;
/// The largest value payload a single record may carry (64 MiB).
pub const MAX_VALUE_LEN: usize = 1 << 26;

/// The fixed frame prefix: a `u32` body length and a `u32` CRC.
pub const FRAME_HEADER_LEN: usize = 8;

/// A stamped key/value triple as it lives in the log and flows into recovery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub stamp: Stamp,
    pub key: Key,
    pub value: Value,
}

impl Record {
    pub fn new(stamp: Stamp, key: Key, value: Value) -> Record {
        Record { stamp, key, value }
    }

    pub fn kind(&self) -> RecordKind {
        self.value.kind()
    }

    /// A rough heap footprint, used by the memtable size accounting.
    pub fn heap_size(&self) -> usize {
        self.key.len() + self.value.heap_size() + FRAME_HEADER_LEN + 9
    }
}

/// Serialize the body (everything the CRC covers) into `w`.
fn encode_body(w: &mut ByteWriter, rec: &Record) {
    w.u64(rec.stamp);
    w.u8(rec.value.kind().as_u8());
    w.blob(rec.key.as_bytes());
    w.blob(rec.value.bytes());
}

/// Append a full self-checking frame for `rec` to `w`.
pub fn encode_record(w: &mut ByteWriter, rec: &Record) -> Result<()> {
    if rec.key.len() > MAX_KEY_LEN {
        return Err(Error::TooLarge { what: "key", len: rec.key.len(), max: MAX_KEY_LEN });
    }
    if rec.value.bytes().len() > MAX_VALUE_LEN {
        return Err(Error::TooLarge {
            what: "value",
            len: rec.value.bytes().len(),
            max: MAX_VALUE_LEN,
        });
    }
    // Build the body in a scratch buffer so we can length-prefix and checksum it.
    let mut body = ByteWriter::with_capacity(rec.heap_size());
    encode_body(&mut body, rec);
    let body = body.into_vec();
    w.u32(body.len() as u32);
    w.u32(crate::checksum::crc32(&body));
    w.raw(&body);
    Ok(())
}

/// Encode a single record to a fresh buffer.
pub fn encode_to_vec(rec: &Record) -> Result<Vec<u8>> {
    let mut w = ByteWriter::new();
    encode_record(&mut w, rec)?;
    Ok(w.into_vec())
}

/// Read one frame from `r`, validating the checksum and every inner field. On
/// return the reader is positioned at the byte after this frame, so a caller can
/// loop to read the next one.
pub fn decode_record(r: &mut ByteReader) -> Result<Record> {
    let body_len = r.u32()? as usize;
    let crc = r.u32()?;
    let body = r.take(body_len)?;
    if crate::checksum::crc32(body) != crc {
        return Err(Error::BadChecksum { kind: "record" });
    }
    parse_body(body)
}

/// Parse the checksum-verified body into a [`Record`].
fn parse_body(body: &[u8]) -> Result<Record> {
    let mut br = ByteReader::new(body);
    let stamp = br.u64()?;
    let kind_byte = br.u8()?;
    let kind = RecordKind::from_u8(kind_byte)
        .ok_or_else(|| Error::corrupt("record body carries an unknown kind"))?;
    let key = br.blob()?;
    let payload = br.blob()?;
    if key.len() > MAX_KEY_LEN {
        return Err(Error::corrupt("record key length exceeds limit"));
    }
    if kind.has_payload() && payload.len() > MAX_VALUE_LEN {
        return Err(Error::corrupt("record value length exceeds limit"));
    }
    let value = Value::from_parts(kind, payload);
    Ok(Record::new(stamp, Key::from_slice(key), value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Record {
        Record::new(7, Key::from("temp:kitchen"), Value::put("21.5"))
    }

    #[test]
    fn record_roundtrip() {
        let rec = sample();
        let bytes = encode_to_vec(&rec).unwrap();
        let mut r = ByteReader::new(&bytes);
        assert_eq!(decode_record(&mut r).unwrap(), rec);
        assert!(r.is_empty());
    }

    #[test]
    fn tombstone_roundtrip() {
        let rec = Record::new(9, Key::from("temp:kitchen"), Value::Delete);
        let bytes = encode_to_vec(&rec).unwrap();
        let back = decode_record(&mut ByteReader::new(&bytes)).unwrap();
        assert_eq!(back, rec);
        assert!(back.value.is_tombstone());
    }

    #[test]
    fn two_frames_back_to_back() {
        let mut w = ByteWriter::new();
        encode_record(&mut w, &sample()).unwrap();
        encode_record(&mut w, &Record::new(8, Key::from("z"), Value::Delete)).unwrap();
        let bytes = w.into_vec();
        let mut r = ByteReader::new(&bytes);
        assert_eq!(decode_record(&mut r).unwrap().stamp, 7);
        assert_eq!(decode_record(&mut r).unwrap().stamp, 8);
        assert!(r.is_empty());
    }

    #[test]
    fn a_flipped_byte_fails_the_checksum() {
        let mut bytes = encode_to_vec(&sample()).unwrap();
        let n = bytes.len();
        bytes[n - 1] ^= 0xff;
        let mut r = ByteReader::new(&bytes);
        assert_eq!(decode_record(&mut r), Err(Error::BadChecksum { kind: "record" }));
    }

    #[test]
    fn truncated_frame_is_short_read() {
        let bytes = encode_to_vec(&sample()).unwrap();
        let mut r = ByteReader::new(&bytes[..bytes.len() - 3]);
        assert_eq!(decode_record(&mut r), Err(Error::ShortRead));
    }

    #[test]
    fn garbage_never_panics() {
        for seed in 0u8..64 {
            let junk: Vec<u8> = (0..seed).map(|i| i.wrapping_mul(seed).wrapping_add(3)).collect();
            let mut r = ByteReader::new(&junk);
            let _ = decode_record(&mut r);
        }
    }
}
