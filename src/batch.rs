//! A write batch: several mutations applied as one atomic unit.
//!
//! Grouping writes into a [`Batch`] gives two things. First, atomicity: the store
//! appends the whole batch to the WAL and applies it to the memtable in one step,
//! so a crash either has all of it or none of it. Second, a shared stamp base:
//! every mutation in a batch is stamped from one monotonic run, so their relative
//! order is fixed. A batch is just an ordered list of [`Op`]s here; the store is
//! what assigns stamps and drives it into the log.

use crate::key::Key;

/// One mutation inside a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Put(Key, Vec<u8>),
    Delete(Key),
    Merge(Key, Vec<u8>),
}

impl Op {
    pub fn key(&self) -> &Key {
        match self {
            Op::Put(k, _) | Op::Delete(k) | Op::Merge(k, _) => k,
        }
    }
}

/// An ordered group of mutations.
#[derive(Clone, Debug, Default)]
pub struct Batch {
    ops: Vec<Op>,
}

impl Batch {
    pub fn new() -> Batch {
        Batch { ops: Vec::new() }
    }

    pub fn put(&mut self, key: impl Into<Key>, value: impl Into<Vec<u8>>) -> &mut Batch {
        self.ops.push(Op::Put(key.into(), value.into()));
        self
    }

    pub fn delete(&mut self, key: impl Into<Key>) -> &mut Batch {
        self.ops.push(Op::Delete(key.into()));
        self
    }

    pub fn merge(&mut self, key: impl Into<Key>, operand: impl Into<Vec<u8>>) -> &mut Batch {
        self.ops.push(Op::Merge(key.into(), operand.into()));
        self
    }

    pub fn len(&self) -> usize {
        self.ops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    pub fn ops(&self) -> &[Op] {
        &self.ops
    }

    pub fn clear(&mut self) {
        self.ops.clear();
    }

    /// A crude byte estimate of the batch payload, for the WAL to reserve.
    pub fn estimated_size(&self) -> usize {
        self.ops
            .iter()
            .map(|op| match op {
                Op::Put(k, v) | Op::Merge(k, v) => k.len() + v.len() + 16,
                Op::Delete(k) => k.len() + 16,
            })
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_in_order() {
        let mut b = Batch::new();
        b.put("a", "1").delete("b").merge("c", "+1");
        assert_eq!(b.len(), 3);
        assert_eq!(b.ops()[0], Op::Put(Key::from("a"), b"1".to_vec()));
        assert_eq!(b.ops()[1], Op::Delete(Key::from("b")));
        assert!(matches!(b.ops()[2], Op::Merge(_, _)));
    }

    #[test]
    fn size_estimate_grows() {
        let mut b = Batch::new();
        let base = b.estimated_size();
        b.put("key", "value");
        assert!(b.estimated_size() > base);
    }
}
