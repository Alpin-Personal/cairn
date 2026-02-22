//! User keys and their total byte ordering.
//!
//! A [`Key`] is an owned, arbitrary byte string — `cairn` does not interpret a
//! key's contents, it only orders keys against each other. Ordering is plain
//! unsigned lexicographic byte comparison, the same order the on-segment index
//! and the memtable skip list keep their entries in, so a prefix range like
//! `"user:"` maps to a contiguous run and a scan can stop the moment it steps
//! past the prefix.
//!
//! [`Key`] owns its bytes; [`KeyRef`] is the borrowed counterpart handed around
//! inside a read so a lookup does not copy the probe key. Both compare the same
//! way, and the helpers here ([`Key::successor`], [`Key::prefix_end`]) are the
//! ones the scan bounds and the bloom filter lean on.

use std::cmp::Ordering;
use std::fmt;

/// An owned user key. Cheap to clone only in proportion to its length; the store
/// keeps one copy per live record, not per read.
#[derive(Clone, PartialEq, Eq, Hash, Default)]
pub struct Key(Vec<u8>);

impl Key {
    pub fn new(bytes: impl Into<Vec<u8>>) -> Key {
        Key(bytes.into())
    }

    pub fn from_slice(bytes: &[u8]) -> Key {
        Key(bytes.to_vec())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn as_ref(&self) -> KeyRef<'_> {
        KeyRef(&self.0)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }

    pub fn starts_with(&self, prefix: &[u8]) -> bool {
        self.0.starts_with(prefix)
    }

    /// The shortest key strictly greater than this one: append a zero byte. Used
    /// as the exclusive upper bound of an inclusive point.
    pub fn successor(&self) -> Key {
        let mut v = self.0.clone();
        v.push(0);
        Key(v)
    }

    /// The exclusive upper bound of the range of all keys having `self` as a
    /// prefix: increment the last byte that is not `0xff`, dropping the tail. If
    /// every byte is `0xff` there is no finite bound, so `None` means "to the
    /// end". This is what turns a prefix scan into a `[prefix, prefix_end)`
    /// half-open range over the ordered keyspace.
    pub fn prefix_end(&self) -> Option<Key> {
        let mut v = self.0.clone();
        while let Some(last) = v.last().copied() {
            if last != 0xff {
                *v.last_mut().unwrap() = last + 1;
                return Some(Key(v));
            }
            v.pop();
        }
        None
    }

    /// The length of the shared leading run of `self` and `other`, the quantity
    /// the block builder uses to prefix-compress adjacent keys.
    pub fn common_prefix_len(&self, other: &[u8]) -> usize {
        let n = self.0.len().min(other.len());
        let mut i = 0;
        while i < n && self.0[i] == other[i] {
            i += 1;
        }
        i
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.cmp(&other.0)
    }
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl From<&[u8]> for Key {
    fn from(b: &[u8]) -> Key {
        Key::from_slice(b)
    }
}

impl From<&str> for Key {
    fn from(s: &str) -> Key {
        Key::from_slice(s.as_bytes())
    }
}

impl From<String> for Key {
    fn from(s: String) -> Key {
        Key(s.into_bytes())
    }
}

impl From<Vec<u8>> for Key {
    fn from(v: Vec<u8>) -> Key {
        Key(v)
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Render printable ASCII directly and escape the rest, so a debug dump of
        // a text key is readable but a binary key is unambiguous.
        write!(f, "Key(\"")?;
        for &b in &self.0 {
            if b.is_ascii_graphic() || b == b' ' {
                write!(f, "{}", b as char)?;
            } else {
                write!(f, "\\x{b:02x}")?;
            }
        }
        write!(f, "\")")
    }
}

/// A borrowed key, ordered identically to [`Key`]. Lets a lookup pass the probe
/// key by reference through the comparator without an allocation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct KeyRef<'a>(&'a [u8]);

impl<'a> KeyRef<'a> {
    pub fn new(bytes: &'a [u8]) -> KeyRef<'a> {
        KeyRef(bytes)
    }

    pub fn as_bytes(&self) -> &'a [u8] {
        self.0
    }

    pub fn to_owned_key(&self) -> Key {
        Key::from_slice(self.0)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<'a> Ord for KeyRef<'a> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.cmp(other.0)
    }
}

impl<'a> PartialOrd for KeyRef<'a> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<'a> fmt::Debug for KeyRef<'a> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Key::from_slice(self.0).fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexicographic_order() {
        let mut ks: Vec<Key> = ["b", "aa", "a", "ab", ""]
            .iter()
            .map(|s| Key::from(*s))
            .collect();
        ks.sort();
        let got: Vec<&[u8]> = ks.iter().map(|k| k.as_bytes()).collect();
        assert_eq!(got, vec![&b""[..], b"a", b"aa", b"ab", b"b"]);
    }

    #[test]
    fn successor_is_next() {
        let k = Key::from("dog");
        let s = k.successor();
        assert!(s > k);
        assert_eq!(s.as_bytes(), b"dog\x00");
    }

    #[test]
    fn prefix_end_bounds_the_range() {
        assert_eq!(Key::from("ab").prefix_end().unwrap().as_bytes(), b"ac");
        let k = Key::new(vec![0x61, 0xff, 0xff]);
        assert_eq!(k.prefix_end().unwrap().as_bytes(), &[0x62]);
        assert!(Key::new(vec![0xff, 0xff]).prefix_end().is_none());
    }

    #[test]
    fn common_prefix() {
        assert_eq!(Key::from("application").common_prefix_len(b"apply"), 4);
        assert_eq!(Key::from("x").common_prefix_len(b"y"), 0);
    }
}
