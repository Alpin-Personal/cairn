//! Cheap engine counters, snapshotted for the CLI and the tests.
//!
//! Nothing here affects correctness — these are the numbers that let you see
//! what the engine actually did: how many writes landed, how many flushes and
//! compactions ran, how the block cache is faring, and how often the telemetry
//! ring wrapped. They are plain `u64`s bumped on the relevant paths and read out
//! as an immutable [`StatsSnapshot`].

/// The live, mutable counter set held inside a store.
#[derive(Clone, Debug, Default)]
pub struct Stats {
    pub puts: u64,
    pub deletes: u64,
    pub gets: u64,
    pub get_hits: u64,
    pub flushes: u64,
    pub compactions: u64,
    pub bytes_written: u64,
    pub segments_created: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_evictions: u64,
    pub ring_wraps: u64,
}

impl Stats {
    pub fn new() -> Stats {
        Stats::default()
    }

    /// The block cache hit rate in `[0, 1]`, or `0` before any lookup.
    pub fn cache_hit_rate(&self) -> f64 {
        let total = self.cache_hits + self.cache_misses;
        if total == 0 {
            0.0
        } else {
            self.cache_hits as f64 / total as f64
        }
    }

    /// Freeze the current counters for reporting.
    pub fn snapshot(&self) -> StatsSnapshot {
        StatsSnapshot {
            puts: self.puts,
            deletes: self.deletes,
            gets: self.gets,
            get_hits: self.get_hits,
            flushes: self.flushes,
            compactions: self.compactions,
            bytes_written: self.bytes_written,
            segments_created: self.segments_created,
            cache_hits: self.cache_hits,
            cache_misses: self.cache_misses,
            cache_evictions: self.cache_evictions,
            ring_wraps: self.ring_wraps,
            cache_hit_rate: self.cache_hit_rate(),
        }
    }
}

/// An immutable copy of the counters at one instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StatsSnapshot {
    pub puts: u64,
    pub deletes: u64,
    pub gets: u64,
    pub get_hits: u64,
    pub flushes: u64,
    pub compactions: u64,
    pub bytes_written: u64,
    pub segments_created: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_evictions: u64,
    pub ring_wraps: u64,
    pub cache_hit_rate: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_rate_math() {
        let mut s = Stats::new();
        assert_eq!(s.cache_hit_rate(), 0.0);
        s.cache_hits = 3;
        s.cache_misses = 1;
        assert!((s.cache_hit_rate() - 0.75).abs() < 1e-9);
    }

    #[test]
    fn snapshot_copies_counters() {
        let mut s = Stats::new();
        s.puts = 10;
        s.flushes = 2;
        let snap = s.snapshot();
        assert_eq!(snap.puts, 10);
        assert_eq!(snap.flushes, 2);
        s.puts = 99;
        // The snapshot is a frozen copy: the live counter moved on, the snapshot
        // did not.
        assert_eq!(s.puts, 99);
        assert_eq!(snap.puts, 10);
    }
}
