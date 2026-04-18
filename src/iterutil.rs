//! Small, generic iterator adapters used by the scan and compaction paths.
//!
//! These are the handful of shaping operations a scan applies on top of the raw
//! merge: cap the number of results, drop consecutive duplicates by a derived
//! key, and buffer-then-reverse for a descending scan. They are deliberately
//! generic over any [`Iterator`] rather than tied to the record types, so the
//! same `Limited`/`DedupByKey` show up in both the query executor and the tests
//! without a second implementation.

/// Yields at most `remaining` items of the wrapped iterator, then stops. Like
/// the standard `take`, but as a named type the scan can store in a field.
pub struct Limited<I> {
    inner: I,
    remaining: usize,
}

impl<I: Iterator> Iterator for Limited<I> {
    type Item = I::Item;

    fn next(&mut self) -> Option<I::Item> {
        if self.remaining == 0 {
            return None;
        }
        let item = self.inner.next();
        if item.is_some() {
            self.remaining -= 1;
        }
        item
    }
}

/// Cap `it` to `n` items.
pub fn limited<I: Iterator>(it: I, n: usize) -> Limited<I> {
    Limited { inner: it, remaining: n }
}

/// Drops each item whose key equals the previous emitted item's key. Assumes the
/// input is already grouped by key (as a merged, sorted stream is).
pub struct DedupByKey<I, K, F>
where
    I: Iterator,
    K: PartialEq,
    F: FnMut(&I::Item) -> K,
{
    inner: I,
    key_of: F,
    last: Option<K>,
}

impl<I, K, F> Iterator for DedupByKey<I, K, F>
where
    I: Iterator,
    K: PartialEq,
    F: FnMut(&I::Item) -> K,
{
    type Item = I::Item;

    fn next(&mut self) -> Option<I::Item> {
        loop {
            let item = self.inner.next()?;
            let k = (self.key_of)(&item);
            if self.last.as_ref() == Some(&k) {
                continue;
            }
            self.last = Some(k);
            return Some(item);
        }
    }
}

/// Drop adjacent duplicates of `it` by the key `key_of` derives.
pub fn dedup_by_key<I, K, F>(it: I, key_of: F) -> DedupByKey<I, K, F>
where
    I: Iterator,
    K: PartialEq,
    F: FnMut(&I::Item) -> K,
{
    DedupByKey { inner: it, key_of, last: None }
}

/// Fully drain `it`, returning its items in reverse order. Used to serve a
/// descending scan from the naturally ascending merge without a second sorted
/// structure.
pub fn reverse_collect<I: Iterator>(it: I) -> std::vec::IntoIter<I::Item> {
    let mut items: Vec<I::Item> = it.collect();
    items.reverse();
    items.into_iter()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limited_caps() {
        let got: Vec<i32> = limited(0..100, 3).collect();
        assert_eq!(got, vec![0, 1, 2]);
        // A limit larger than the input yields the whole input.
        let all: Vec<i32> = limited(0..2, 10).collect();
        assert_eq!(all, vec![0, 1]);
    }

    #[test]
    fn dedup_drops_adjacent() {
        let input = vec![(1, "a"), (1, "b"), (2, "c"), (2, "d"), (3, "e")];
        let got: Vec<_> = dedup_by_key(input.into_iter(), |(k, _)| *k).collect();
        assert_eq!(got, vec![(1, "a"), (2, "c"), (3, "e")]);
    }

    #[test]
    fn reverse_collect_reverses() {
        let got: Vec<i32> = reverse_collect(0..4).collect();
        assert_eq!(got, vec![3, 2, 1, 0]);
    }
}
