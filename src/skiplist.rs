//! A probabilistic sorted index — the ordered structure behind the memtable.
//!
//! A skip list keeps a sorted sequence of entries in expected `O(log n)` search
//! and insert time without the rebalancing bookkeeping of a tree. Each node
//! carries a random *height*; a node of height `h` participates in the first `h`
//! of a fixed number of forward-link levels, so the top levels form a sparse
//! express lane over the dense bottom level. A search drops down a level each
//! time the next node on the current level would overshoot the target.
//!
//! This implementation is hand-rolled and index-linked: nodes live in a `Vec`
//! and their forward links are `u32` node indices rather than raw pointers, so
//! the whole structure is memory-safe and the `Vec` may reallocate freely as it
//! grows. Keys are opaque byte strings ordered by a caller-supplied comparator;
//! the memtable passes the internal-key comparator so newest-stamp-first
//! ordering falls out here. The height PRNG is a small deterministic xorshift so
//! test runs are reproducible.

use std::cmp::Ordering;

/// The maximum node height. `1 << MAX_HEIGHT` nodes fit comfortably below the
/// point where the top express lane stops helping.
const MAX_HEIGHT: usize = 12;

/// The sentinel index meaning "no next node".
const NIL: u32 = u32::MAX;

struct Node<V> {
    key: Vec<u8>,
    value: V,
    /// One forward link per level this node participates in.
    next: Vec<u32>,
}

/// A sorted map from byte-string keys to `V`, ordered by a stored comparator.
pub struct SkipList<V> {
    nodes: Vec<Node<V>>,
    /// Forward links of the synthetic head node, one per level.
    head: [u32; MAX_HEIGHT],
    /// The number of levels currently in use (`1..=MAX_HEIGHT`).
    height: usize,
    len: usize,
    cmp: fn(&[u8], &[u8]) -> Ordering,
    rng: u64,
}

impl<V> SkipList<V> {
    /// A new list ordering keys by `cmp`.
    pub fn new(cmp: fn(&[u8], &[u8]) -> Ordering) -> SkipList<V> {
        SkipList {
            nodes: Vec::new(),
            head: [NIL; MAX_HEIGHT],
            height: 1,
            len: 0,
            cmp,
            // A fixed non-zero seed keeps height assignment deterministic.
            rng: 0x9e37_79b9_7f4a_7c15,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// A xorshift step, used to pick node heights with a geometric distribution.
    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    /// Draw a height: 1, plus one for each of a run of coin-flips that come up
    /// "grow", capped at [`MAX_HEIGHT`].
    fn random_height(&mut self) -> usize {
        let mut h = 1;
        while h < MAX_HEIGHT && (self.next_rand() & 3) == 0 {
            h += 1;
        }
        h
    }

    #[inline]
    fn link(&self, node: u32, level: usize) -> u32 {
        if node == NIL {
            self.head[level]
        } else {
            self.nodes[node as usize].next[level]
        }
    }

    /// Fill `update[level]` with the last node (or the head sentinel, encoded as
    /// `NIL`) on each level whose successor is `>= key`. That is the classic skip
    /// list "predecessor at every level" walk that both search and insert use.
    fn find_predecessors(&self, key: &[u8], update: &mut [u32; MAX_HEIGHT]) {
        let mut node = NIL; // NIL denotes the head sentinel while walking
        for level in (0..self.height).rev() {
            loop {
                let nxt = self.link(node, level);
                if nxt == NIL {
                    break;
                }
                match (self.cmp)(&self.nodes[nxt as usize].key, key) {
                    Ordering::Less => node = nxt,
                    _ => break,
                }
            }
            update[level] = node;
        }
    }

    /// Insert or overwrite `key`. If the key already exists its value is replaced
    /// and the old value returned.
    pub fn insert(&mut self, key: Vec<u8>, value: V) -> Option<V> {
        let mut update = [NIL; MAX_HEIGHT];
        self.find_predecessors(&key, &mut update);
        // Check whether the node right after the level-0 predecessor is an exact
        // match; if so, overwrite in place.
        let after = self.link(update[0], 0);
        if after != NIL && (self.cmp)(&self.nodes[after as usize].key, &key) == Ordering::Equal {
            let old = std::mem::replace(&mut self.nodes[after as usize].value, value);
            return Some(old);
        }
        let h = self.random_height();
        if h > self.height {
            for level in self.height..h {
                update[level] = NIL;
            }
            self.height = h;
        }
        let new_idx = self.nodes.len() as u32;
        let mut next = vec![NIL; h];
        for (level, slot) in next.iter_mut().enumerate() {
            let pred = update[level];
            *slot = self.link(pred, level);
        }
        self.nodes.push(Node { key, value, next });
        for level in 0..h {
            let pred = update[level];
            if pred == NIL {
                self.head[level] = new_idx;
            } else {
                self.nodes[pred as usize].next[level] = new_idx;
            }
        }
        self.len += 1;
        None
    }

    /// The value stored under exactly `key`, if any.
    pub fn get(&self, key: &[u8]) -> Option<&V> {
        let after = self.first_ge_index(key)?;
        let node = &self.nodes[after as usize];
        if (self.cmp)(&node.key, key) == Ordering::Equal {
            Some(&node.value)
        } else {
            None
        }
    }

    /// The index of the first node whose key is `>= key`, or `None` past the end.
    fn first_ge_index(&self, key: &[u8]) -> Option<u32> {
        let mut node = NIL;
        for level in (0..self.height).rev() {
            loop {
                let nxt = self.link(node, level);
                if nxt == NIL {
                    break;
                }
                match (self.cmp)(&self.nodes[nxt as usize].key, key) {
                    Ordering::Less => node = nxt,
                    _ => break,
                }
            }
        }
        let after = self.link(node, 0);
        if after == NIL {
            None
        } else {
            Some(after)
        }
    }

    /// A forward cursor positioned at the first entry `>= key`.
    pub fn seek(&self, key: &[u8]) -> SkipCursor<'_, V> {
        let at = self.first_ge_index(key).unwrap_or(NIL);
        SkipCursor { list: self, at }
    }

    /// A forward cursor at the very first entry.
    pub fn cursor(&self) -> SkipCursor<'_, V> {
        SkipCursor { list: self, at: self.head[0] }
    }
}

/// A read cursor walking a [`SkipList`] in key order along the bottom level.
pub struct SkipCursor<'a, V> {
    list: &'a SkipList<V>,
    at: u32,
}

impl<'a, V> SkipCursor<'a, V> {
    pub fn valid(&self) -> bool {
        self.at != NIL
    }

    pub fn key(&self) -> Option<&'a [u8]> {
        if self.at == NIL {
            None
        } else {
            Some(&self.list.nodes[self.at as usize].key)
        }
    }

    pub fn value(&self) -> Option<&'a V> {
        if self.at == NIL {
            None
        } else {
            Some(&self.list.nodes[self.at as usize].value)
        }
    }

    pub fn advance(&mut self) {
        if self.at != NIL {
            self.at = self.list.nodes[self.at as usize].next[0];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytewise(a: &[u8], b: &[u8]) -> Ordering {
        a.cmp(b)
    }

    #[test]
    fn insert_get_ordered() {
        let mut sl: SkipList<u32> = SkipList::new(bytewise);
        for (i, k) in ["m", "a", "z", "f", "q"].iter().enumerate() {
            sl.insert(k.as_bytes().to_vec(), i as u32);
        }
        assert_eq!(sl.len(), 5);
        assert_eq!(sl.get(b"f"), Some(&3));
        assert_eq!(sl.get(b"x"), None);
        let mut c = sl.cursor();
        let mut order = vec![];
        while c.valid() {
            order.push(c.key().unwrap().to_vec());
            c.advance();
        }
        let expect: Vec<Vec<u8>> = ["a", "f", "m", "q", "z"].iter().map(|s| s.as_bytes().to_vec()).collect();
        assert_eq!(order, expect);
    }

    #[test]
    fn overwrite_returns_old() {
        let mut sl: SkipList<u32> = SkipList::new(bytewise);
        assert_eq!(sl.insert(b"k".to_vec(), 1), None);
        assert_eq!(sl.insert(b"k".to_vec(), 2), Some(1));
        assert_eq!(sl.get(b"k"), Some(&2));
        assert_eq!(sl.len(), 1);
    }

    #[test]
    fn seek_positions_at_first_ge() {
        let mut sl: SkipList<u32> = SkipList::new(bytewise);
        for k in ["b", "d", "f"] {
            sl.insert(k.as_bytes().to_vec(), 0);
        }
        let c = sl.seek(b"c");
        assert_eq!(c.key(), Some(&b"d"[..]));
        let c2 = sl.seek(b"g");
        assert!(!c2.valid());
    }

    #[test]
    fn stress_many_keys_stay_sorted() {
        let mut sl: SkipList<u32> = SkipList::new(bytewise);
        for i in 0..2000u32 {
            let k = format!("k{:08}", (i.wrapping_mul(2654435761)) % 100000);
            sl.insert(k.into_bytes(), i);
        }
        let mut c = sl.cursor();
        let mut prev: Option<Vec<u8>> = None;
        while c.valid() {
            let k = c.key().unwrap().to_vec();
            if let Some(p) = &prev {
                assert!(p.as_slice() <= k.as_slice());
            }
            prev = Some(k);
            c.advance();
        }
    }
}
