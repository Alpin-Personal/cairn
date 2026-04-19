//! The bound descriptor a range scan is configured with.
//!
//! A scan is described by a start bound, an end bound, a direction and an
//! optional limit. Bounds are either unbounded, inclusive, or exclusive, which
//! is enough to express "everything", "from `k` onward", "up to but not
//! including `k`", and a prefix scan (via [`KeyRange::prefix`], which lowers to a
//! `[prefix, prefix_end)` half-open range over the ordered keyspace). The scan
//! executor consults [`KeyRange::contains_user`] to know when it has walked past
//! the end.

use crate::key::Key;

/// One end of a range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bound {
    Unbounded,
    Inclusive(Key),
    Exclusive(Key),
}

impl Bound {
    pub fn inclusive(k: impl Into<Key>) -> Bound {
        Bound::Inclusive(k.into())
    }

    pub fn exclusive(k: impl Into<Key>) -> Bound {
        Bound::Exclusive(k.into())
    }
}

/// A fully specified scan range.
#[derive(Clone, Debug)]
pub struct KeyRange {
    pub start: Bound,
    pub end: Bound,
    pub reverse: bool,
    pub limit: Option<usize>,
}

impl Default for KeyRange {
    fn default() -> KeyRange {
        KeyRange::all()
    }
}

impl KeyRange {
    /// Every key, forward, unlimited.
    pub fn all() -> KeyRange {
        KeyRange { start: Bound::Unbounded, end: Bound::Unbounded, reverse: false, limit: None }
    }

    /// The half-open range `[from, to)`.
    pub fn between(from: impl Into<Key>, to: impl Into<Key>) -> KeyRange {
        KeyRange {
            start: Bound::Inclusive(from.into()),
            end: Bound::Exclusive(to.into()),
            reverse: false,
            limit: None,
        }
    }

    /// Every key beginning with `prefix`, lowered to a `[prefix, prefix_end)`
    /// range. A prefix that is all `0xff` bytes has no finite upper bound and
    /// scans to the end.
    pub fn prefix(prefix: impl Into<Key>) -> KeyRange {
        let p = prefix.into();
        let end = match p.prefix_end() {
            Some(e) => Bound::Exclusive(e),
            None => Bound::Unbounded,
        };
        KeyRange { start: Bound::Inclusive(p), end, reverse: false, limit: None }
    }

    pub fn reversed(mut self) -> KeyRange {
        self.reverse = true;
        self
    }

    pub fn with_limit(mut self, n: usize) -> KeyRange {
        self.limit = Some(n);
        self
    }

    /// The lower user-key bound to begin a forward seek at, or `None` for
    /// unbounded. For an exclusive start the seek begins at the successor.
    pub fn seek_start(&self) -> Option<Key> {
        match &self.start {
            Bound::Unbounded => None,
            Bound::Inclusive(k) => Some(k.clone()),
            Bound::Exclusive(k) => Some(k.successor()),
        }
    }

    /// Whether `user` lies within `[start, end]` per the bound kinds.
    pub fn contains_user(&self, user: &[u8]) -> bool {
        let after_start = match &self.start {
            Bound::Unbounded => true,
            Bound::Inclusive(k) => user >= k.as_bytes(),
            Bound::Exclusive(k) => user > k.as_bytes(),
        };
        let before_end = match &self.end {
            Bound::Unbounded => true,
            Bound::Inclusive(k) => user <= k.as_bytes(),
            Bound::Exclusive(k) => user < k.as_bytes(),
        };
        after_start && before_end
    }

    /// True once `user` has passed the end bound, so a forward scan can stop.
    pub fn past_end(&self, user: &[u8]) -> bool {
        match &self.end {
            Bound::Unbounded => false,
            Bound::Inclusive(k) => user > k.as_bytes(),
            Bound::Exclusive(k) => user >= k.as_bytes(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn between_is_half_open() {
        let r = KeyRange::between("b", "d");
        assert!(!r.contains_user(b"a"));
        assert!(r.contains_user(b"b"));
        assert!(r.contains_user(b"c"));
        assert!(!r.contains_user(b"d"));
        assert!(r.past_end(b"d"));
    }

    #[test]
    fn prefix_lowers_to_range() {
        let r = KeyRange::prefix("user:");
        assert!(r.contains_user(b"user:1"));
        assert!(r.contains_user(b"user:zzz"));
        assert!(!r.contains_user(b"uses"));
        assert!(!r.contains_user(b"usea"));
    }

    #[test]
    fn exclusive_start_seeks_successor() {
        let r = KeyRange {
            start: Bound::exclusive("k"),
            end: Bound::Unbounded,
            reverse: false,
            limit: None,
        };
        assert_eq!(r.seek_start().unwrap().as_bytes(), b"k\x00");
        assert!(!r.contains_user(b"k"));
        assert!(r.contains_user(b"k\x00"));
    }

    #[test]
    fn all_contains_everything() {
        let r = KeyRange::all();
        assert!(r.contains_user(b""));
        assert!(!r.past_end(b"anything"));
    }
}
