//! Range scans over a consistent snapshot.
//!
//! A scan pulls the live value of every key in a [`KeyRange`] as of a snapshot,
//! merging the memtable with the pinned segments. It is built on the same
//! [`MergeIter`] the store uses internally, driven by [`MergeIter::next_live`] so
//! shadowed versions and tombstones are already resolved away; the scan layer
//! adds the range bounds, the optional limit and the direction.
//!
//! Every entry a scan yields is an owned key/value copied out of the merge, so a
//! scan holds no borrow into a segment's block buffers. Combined with the
//! snapshot pinning the segments alive, that is why a scan cannot be disturbed by
//! a concurrent flush or compaction — and why it is immune to the cached-view
//! hazard the point-read path has to guard against.

use crate::error::Result;
use crate::internalkey::Stamp;
use crate::key::Key;
use crate::keyrange::KeyRange;
use crate::memtable::Memtable;
use crate::mergeiter::merge_over;
use crate::segment::Segment;
use crate::value::Value;
use std::rc::Rc;

/// One key/value pair produced by a scan.
pub type ScanRow = (Key, Value);

/// A configured scan, ready to run against a set of sources.
pub struct Scan {
    range: KeyRange,
}

impl Scan {
    pub fn new(range: KeyRange) -> Scan {
        Scan { range }
    }

    /// Run the scan over `mem` (optional) and `segments`, observing writes at or
    /// below `ceiling`. Results come back in key order (ascending, or descending
    /// when the range is reversed), truncated to the range's limit.
    pub fn run(
        &self,
        mem: Option<&Memtable>,
        segments: &[Rc<Segment>],
        ceiling: Stamp,
    ) -> Result<Vec<ScanRow>> {
        let mut mi = merge_over(mem, segments)?;
        let mut rows: Vec<ScanRow> = Vec::new();
        let limit = self.range.limit.unwrap_or(usize::MAX);
        while let Some(live) = mi.next_live(ceiling) {
            if self.range.past_end(&live.user) {
                break;
            }
            if !self.range.contains_user(&live.user) {
                // Before the start bound; keep walking toward it.
                continue;
            }
            rows.push((Key::from_slice(&live.user), live.value));
            // A forward, bounded scan can stop as soon as it has its quota; a
            // reverse scan needs the whole in-range set before it can take the
            // tail, so only short-circuit in the forward case.
            if !self.range.reverse && rows.len() >= limit {
                break;
            }
        }
        if self.range.reverse {
            rows.reverse();
        }
        if rows.len() > limit {
            rows.truncate(limit);
        }
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyrange::KeyRange;
    use crate::value::RecordKind;

    fn mem(entries: &[(&str, u64, Option<&str>)]) -> Memtable {
        let mut m = Memtable::new();
        for (k, s, v) in entries {
            let kind = if v.is_some() { RecordKind::Put } else { RecordKind::Delete };
            m.add(&Key::from(*k), *s, kind, v.unwrap_or("").as_bytes());
        }
        m
    }

    fn users(rows: &[ScanRow]) -> Vec<String> {
        rows.iter().map(|(k, _)| String::from_utf8_lossy(k.as_bytes()).into_owned()).collect()
    }

    #[test]
    fn full_forward_scan() {
        let m = mem(&[("b", 1, Some("2")), ("a", 1, Some("1")), ("c", 1, Some("3"))]);
        let rows = Scan::new(KeyRange::all()).run(Some(&m), &[], 9).unwrap();
        assert_eq!(users(&rows), vec!["a", "b", "c"]);
    }

    #[test]
    fn bounded_range() {
        let m = mem(&[("a", 1, Some("1")), ("b", 1, Some("2")), ("c", 1, Some("3")), ("d", 1, Some("4"))]);
        let rows = Scan::new(KeyRange::between("b", "d")).run(Some(&m), &[], 9).unwrap();
        assert_eq!(users(&rows), vec!["b", "c"]);
    }

    #[test]
    fn prefix_scan() {
        let m = mem(&[("u:1", 1, Some("x")), ("u:2", 1, Some("y")), ("v:1", 1, Some("z"))]);
        let rows = Scan::new(KeyRange::prefix("u:")).run(Some(&m), &[], 9).unwrap();
        assert_eq!(users(&rows), vec!["u:1", "u:2"]);
    }

    #[test]
    fn limit_and_reverse() {
        let m = mem(&[("a", 1, Some("1")), ("b", 1, Some("2")), ("c", 1, Some("3"))]);
        let fwd = Scan::new(KeyRange::all().with_limit(2)).run(Some(&m), &[], 9).unwrap();
        assert_eq!(users(&fwd), vec!["a", "b"]);
        let rev = Scan::new(KeyRange::all().reversed().with_limit(2)).run(Some(&m), &[], 9).unwrap();
        assert_eq!(users(&rev), vec!["c", "b"]);
    }

    #[test]
    fn tombstones_are_absent() {
        let m = mem(&[("a", 1, Some("1")), ("b", 2, None), ("c", 1, Some("3"))]);
        let rows = Scan::new(KeyRange::all()).run(Some(&m), &[], 9).unwrap();
        assert_eq!(users(&rows), vec!["a", "c"]);
    }
}
