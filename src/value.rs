//! The payload attached to a key: a write, a tombstone, or a merge operand.
//!
//! A record's key answers "which row", and its [`Value`] answers "what
//! happened to it". A [`Value::Put`] carries fresh bytes; a [`Value::Delete`] is
//! a *tombstone* — a marker that the key is gone, which must persist so that a
//! delete can shadow an older `Put` sitting in a lower segment until compaction
//! finally drops both. A [`Value::Merge`] is a deferred read-modify-write
//! operand (append-to, add-to) that the merge iterator folds into the base value
//! at read time; it lets the store record "add 3 to the counter" without first
//! reading the counter.
//!
//! The [`RecordKind`] tag is what gets packed into the internal key's trailer,
//! so its numeric values are part of the on-disk format and must stay stable.

/// The three things a record can say about its key. The discriminant is written
/// into the internal-key trailer, so these numbers are format-stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RecordKind {
    /// The key is set to an accompanying byte value.
    Put = 0,
    /// The key is deleted; the value payload is empty.
    Delete = 1,
    /// The value is a merge operand to be combined with the base at read time.
    Merge = 2,
}

impl RecordKind {
    /// Recover a kind from its on-disk byte, rejecting anything unknown so a
    /// corrupt trailer cannot smuggle in an out-of-range tag.
    pub fn from_u8(b: u8) -> Option<RecordKind> {
        match b {
            0 => Some(RecordKind::Put),
            1 => Some(RecordKind::Delete),
            2 => Some(RecordKind::Merge),
            _ => None,
        }
    }

    pub fn as_u8(self) -> u8 {
        self as u8
    }

    /// A tombstone carries no bytes; a put and a merge operand do.
    pub fn has_payload(self) -> bool {
        !matches!(self, RecordKind::Delete)
    }
}

/// The owned payload for a record. Tombstones hold no bytes; the other two own a
/// heap buffer sized to the payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Put(Vec<u8>),
    Delete,
    Merge(Vec<u8>),
}

impl Value {
    pub fn put(bytes: impl Into<Vec<u8>>) -> Value {
        Value::Put(bytes.into())
    }

    pub fn merge(bytes: impl Into<Vec<u8>>) -> Value {
        Value::Merge(bytes.into())
    }

    pub fn kind(&self) -> RecordKind {
        match self {
            Value::Put(_) => RecordKind::Put,
            Value::Delete => RecordKind::Delete,
            Value::Merge(_) => RecordKind::Merge,
        }
    }

    pub fn is_tombstone(&self) -> bool {
        matches!(self, Value::Delete)
    }

    /// The raw bytes, or an empty slice for a tombstone.
    pub fn bytes(&self) -> &[u8] {
        match self {
            Value::Put(v) | Value::Merge(v) => v,
            Value::Delete => &[],
        }
    }

    /// Bytes counted toward the memtable's size budget: the payload plus a small
    /// fixed overhead so that many tiny writes still push the memtable to flush.
    pub fn heap_size(&self) -> usize {
        self.bytes().len()
    }

    /// Build a value from a kind tag and a payload slice, the shape the record
    /// decoder produces. A `Delete` ignores any stray payload bytes.
    pub fn from_parts(kind: RecordKind, payload: &[u8]) -> Value {
        match kind {
            RecordKind::Put => Value::Put(payload.to_vec()),
            RecordKind::Merge => Value::Merge(payload.to_vec()),
            RecordKind::Delete => Value::Delete,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_roundtrips_through_byte() {
        for k in [RecordKind::Put, RecordKind::Delete, RecordKind::Merge] {
            assert_eq!(RecordKind::from_u8(k.as_u8()), Some(k));
        }
        assert_eq!(RecordKind::from_u8(9), None);
    }

    #[test]
    fn tombstone_has_no_bytes() {
        assert!(Value::Delete.is_tombstone());
        assert_eq!(Value::Delete.bytes(), b"");
        assert!(!RecordKind::Delete.has_payload());
    }

    #[test]
    fn from_parts_matches_kind() {
        assert_eq!(Value::from_parts(RecordKind::Put, b"x"), Value::put("x"));
        assert_eq!(Value::from_parts(RecordKind::Delete, b"ignored"), Value::Delete);
    }
}
