//! A consistent read view: a pinned [`Version`] plus a stamp ceiling.
//!
//! A [`Snapshot`] is what makes repeatable reads possible. It captures two
//! things at the instant it is taken: the current [`Version`] (so the set of
//! segments it can see is frozen and pinned alive), and a *ceiling* stamp (so it
//! only observes writes made at or before that point). Every `get` and `scan`
//! against the snapshot uses the same ceiling, so a long scan sees a stable
//! keyspace even while new writes and compactions proceed against the store.
//!
//! Because the pinned `Version` holds `Rc`s to its segments, a snapshot also
//! guarantees the block a scan is reading cannot be compacted away underneath
//! it — which is precisely why a scan is structurally safe from the cursor
//! caching hazard that the point-read path has to manage.

use crate::internalkey::Stamp;
use crate::version::Version;
use std::rc::Rc;

/// A pinned, point-in-time read view of the store.
#[derive(Clone)]
pub struct Snapshot {
    version: Rc<Version>,
    ceiling: Stamp,
}

impl Snapshot {
    pub fn new(version: Rc<Version>, ceiling: Stamp) -> Snapshot {
        Snapshot { version, ceiling }
    }

    /// The largest stamp this snapshot can observe.
    pub fn ceiling(&self) -> Stamp {
        self.ceiling
    }

    /// The pinned segment-set version.
    pub fn version(&self) -> &Rc<Version> {
        &self.version
    }

    /// How many segments this snapshot pins.
    pub fn segment_count(&self) -> usize {
        self.version.segment_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_its_version() {
        let v = Version::empty();
        let snap = Snapshot::new(v.clone(), 42);
        assert_eq!(snap.ceiling(), 42);
        // The snapshot holds an independent strong reference to the version.
        assert_eq!(Rc::strong_count(&v), 2);
        drop(snap);
        assert_eq!(Rc::strong_count(&v), 1);
    }
}
