//! The internal comparator key: a user key stamped with a sequence number.
//!
//! The store keeps *every* live write to a key, newest to oldest, so that a
//! snapshot taken in the past can still read the value that was current then.
//! To make that ordering fall out of a single sort, each record is keyed not by
//! its bare user key but by an **internal key**: the user bytes followed by an
//! eight-byte *trailer* that packs a monotonically increasing [`Stamp`] (56
//! bits) with the [`RecordKind`] byte.
//!
//! The comparator [`compare_encoded`] orders internal keys by user bytes
//! ascending and then by trailer **descending**, so all versions of one key form
//! a contiguous run with the newest first. A read builds a *seek key* for
//! `(user, snapshot)` with [`encode_seek`] and lands on the first version at or
//! below the snapshot — exactly the value that snapshot should see.
//!
//! The trailer is little-endian, the stamp occupies the high 56 bits, and the
//! seek sentinel is `0xff`.

use crate::codec::{ByteReader, ByteWriter};
use crate::error::{Error, Result};
use crate::key::Key;
use crate::value::RecordKind;
use std::cmp::Ordering;

/// A monotonically increasing write stamp. Only the low 56 bits are stored (the
/// top 8 make room for the kind byte in the trailer), so the store can record
/// just over 7.2×10¹⁶ writes before the stamp space is exhausted — far beyond
/// any single-process lifetime.
pub type Stamp = u64;

/// The largest stamp that fits in the 56-bit field.
pub const MAX_STAMP: Stamp = (1u64 << 56) - 1;

/// The sentinel kind byte used only in a seek key, chosen larger than any real
/// [`RecordKind`] so a seek lands before every genuine version at its stamp.
const SEEK_KIND: u8 = 0xff;

/// The trailer width in bytes.
pub const TRAILER_LEN: usize = 8;

/// Pack a stamp and a kind byte into the eight-byte trailer value.
#[inline]
pub fn pack_trailer(stamp: Stamp, kind: u8) -> u64 {
    (stamp << 8) | kind as u64
}

/// Split a trailer back into `(stamp, kind_byte)`.
#[inline]
pub fn split_trailer(trailer: u64) -> (Stamp, u8) {
    (trailer >> 8, (trailer & 0xff) as u8)
}

/// A parsed internal key: the user key plus the stamp and kind it was written
/// with. This is the structured form the memtable and merge iterator reason
/// about; on a segment it lives as the [`encode`]d bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StampedKey {
    pub user: Key,
    pub stamp: Stamp,
    pub kind: RecordKind,
}

impl StampedKey {
    pub fn new(user: Key, stamp: Stamp, kind: RecordKind) -> StampedKey {
        StampedKey { user, stamp, kind }
    }

    /// The packed trailer for this key.
    pub fn trailer(&self) -> u64 {
        pack_trailer(self.stamp, self.kind.as_u8())
    }

    /// Total encoded length: user bytes plus the trailer.
    pub fn encoded_len(&self) -> usize {
        self.user.len() + TRAILER_LEN
    }

    /// Append the encoding (user bytes then little-endian trailer) to a writer.
    pub fn encode_into(&self, w: &mut ByteWriter) {
        w.raw(self.user.as_bytes());
        w.u64(self.trailer());
    }

    /// The encoding as an owned buffer.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = ByteWriter::with_capacity(self.encoded_len());
        self.encode_into(&mut w);
        w.into_vec()
    }

    /// Parse an encoded internal key. The trailing eight bytes are the trailer;
    /// everything before them is the user key. A too-short buffer or an unknown
    /// kind byte is rejected.
    pub fn decode(bytes: &[u8]) -> Result<StampedKey> {
        if bytes.len() < TRAILER_LEN {
            return Err(Error::corrupt("internal key shorter than its trailer"));
        }
        let split = bytes.len() - TRAILER_LEN;
        let user = Key::from_slice(&bytes[..split]);
        let mut r = ByteReader::new(&bytes[split..]);
        let trailer = r.u64()?;
        let (stamp, kind_byte) = split_trailer(trailer);
        let kind = RecordKind::from_u8(kind_byte)
            .ok_or_else(|| Error::corrupt("internal key trailer holds an unknown kind"))?;
        Ok(StampedKey { user, stamp, kind })
    }
}

impl Ord for StampedKey {
    fn cmp(&self, other: &Self) -> Ordering {
        match self.user.cmp(&other.user) {
            // Same user key: the newer stamp (larger trailer) sorts first.
            Ordering::Equal => other.trailer().cmp(&self.trailer()),
            ord => ord,
        }
    }
}

impl PartialOrd for StampedKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The user-key slice of an encoded internal key (everything but the trailer).
/// A buffer too short to hold a trailer is treated as all user key.
#[inline]
pub fn user_key_of(encoded: &[u8]) -> &[u8] {
    if encoded.len() < TRAILER_LEN {
        encoded
    } else {
        &encoded[..encoded.len() - TRAILER_LEN]
    }
}

/// The trailer value of an encoded internal key, or `0` if it is too short.
#[inline]
pub fn trailer_of(encoded: &[u8]) -> u64 {
    let n = encoded.len();
    if n < TRAILER_LEN {
        return 0;
    }
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&encoded[n - TRAILER_LEN..]);
    u64::from_le_bytes(arr)
}

/// Compare two encoded internal keys under the store's ordering: user bytes
/// ascending, then trailer descending. Every ordered structure — the skip list,
/// the block index, the merge iterator — funnels through this one function so
/// they can never disagree on layout.
#[inline]
pub fn compare_encoded(a: &[u8], b: &[u8]) -> Ordering {
    let ua = user_key_of(a);
    let ub = user_key_of(b);
    match ua.cmp(ub) {
        Ordering::Equal => trailer_of(b).cmp(&trailer_of(a)),
        ord => ord,
    }
}

/// Build the seek key for `(user, snapshot)`: the user bytes with a trailer whose
/// stamp is the snapshot and whose kind byte is the `0xff` sentinel. Because the
/// sentinel exceeds every real kind, the first internal key at or after this one
/// is the newest version of `user` with a stamp no greater than `snapshot`.
pub fn encode_seek(user: &[u8], snapshot: Stamp) -> Vec<u8> {
    let mut w = ByteWriter::with_capacity(user.len() + TRAILER_LEN);
    w.raw(user);
    w.u64(pack_trailer(snapshot, SEEK_KIND));
    w.into_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ik(user: &str, stamp: Stamp, kind: RecordKind) -> StampedKey {
        StampedKey::new(Key::from(user), stamp, kind)
    }

    #[test]
    fn trailer_pack_unpack() {
        let t = pack_trailer(0x0123_4567_89ab, RecordKind::Delete.as_u8());
        let (s, k) = split_trailer(t);
        assert_eq!(s, 0x0123_4567_89ab);
        assert_eq!(k, RecordKind::Delete.as_u8());
    }

    #[test]
    fn encode_decode_roundtrip() {
        let key = ik("weather:sf", 42, RecordKind::Put);
        let bytes = key.encode();
        let back = StampedKey::decode(&bytes).unwrap();
        assert_eq!(key, back);
        assert_eq!(user_key_of(&bytes), b"weather:sf");
    }

    #[test]
    fn newer_stamp_sorts_first_for_same_key() {
        let old = ik("k", 1, RecordKind::Put).encode();
        let new = ik("k", 5, RecordKind::Put).encode();
        assert_eq!(compare_encoded(&new, &old), Ordering::Less);
    }

    #[test]
    fn user_key_dominates() {
        let a = ik("a", 100, RecordKind::Put).encode();
        let b = ik("b", 1, RecordKind::Put).encode();
        assert_eq!(compare_encoded(&a, &b), Ordering::Less);
    }

    #[test]
    fn seek_lands_before_the_matching_version() {
        let seek = encode_seek(b"k", 5);
        let v5 = ik("k", 5, RecordKind::Put).encode();
        let v6 = ik("k", 6, RecordKind::Put).encode();
        // The v5 record is at or after the seek key...
        assert_ne!(compare_encoded(&v5, &seek), Ordering::Less);
        // ...but the newer v6 (past the snapshot) sorts before it.
        assert_eq!(compare_encoded(&v6, &seek), Ordering::Less);
    }
}
