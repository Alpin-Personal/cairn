//! A fixed linear-bucket histogram over the telemetry stream.
//!
//! The rolling [`crate::aggregate`] gives a single running summary of the live
//! window, but a summary hides shape: two streams with the same mean can have
//! very different spreads. This module keeps that shape cheaply by binning
//! sample values into a fixed set of equal-width buckets spanning a chosen
//! `[lo, hi)` range. Recording is a constant-time index-and-increment, and the
//! bucket counts are enough to read off an approximate distribution or an
//! approximate quantile without retaining the samples themselves.
//!
//! The range and bucket count are fixed at construction. A value below `lo`
//! folds into the first bucket and a value at or above `hi` folds into the last,
//! so out-of-range samples are clamped rather than dropped and `total` always
//! accounts for every recorded value. The bucket boundaries are derived from the
//! same integer mapping used to place a value, so the reported bounds and the
//! placement stay consistent for any range that `new` accepts.
//!
//! Quantiles here are deliberately coarse: [`Histogram::quantile`] walks the
//! cumulative counts and returns the lower bound of the bucket that holds the
//! requested fraction of the data. That is exact to bucket granularity, which is
//! all the engine's telemetry views need, and it costs nothing beyond the counts
//! already maintained on the ingest path.

/// A fixed linear-bucket histogram over an `[lo, hi)` value range.
pub struct Histogram {
    /// Inclusive lower edge of the covered range.
    lo: i64,
    /// Exclusive upper edge of the covered range; always strictly above `lo`.
    hi: i64,
    /// Number of equal-width buckets, always at least one.
    buckets: usize,
    /// Per-bucket sample counts, length `buckets`.
    counts: Vec<u64>,
    /// Total number of samples recorded, across all buckets.
    total: u64,
}

impl Histogram {
    /// Build a histogram of `buckets` equal-width bins over `[lo, hi)`.
    ///
    /// `buckets` is raised to at least one. If `hi` does not lie strictly above
    /// `lo` the range is repaired to `[lo, lo + buckets)`, which keeps the width
    /// mapping well defined without the caller having to special-case a
    /// degenerate range.
    pub fn new(lo: i64, hi: i64, buckets: usize) -> Histogram {
        let buckets = buckets.max(1);
        let hi = if hi <= lo { lo + buckets as i64 } else { hi };
        Histogram {
            lo,
            hi,
            buckets,
            counts: vec![0; buckets],
            total: 0,
        }
    }

    /// Lower edge of bucket `i`, computed with the same integer mapping used to
    /// place a value. `edge(0)` is `lo` and `edge(buckets)` is `hi`.
    fn edge(&self, i: usize) -> i64 {
        let span = (self.hi - self.lo) as i128;
        self.lo + ((i as i128 * span) / self.buckets as i128) as i64
    }

    /// The bucket index a value maps to, clamped into range.
    fn index_of(&self, value: i64) -> usize {
        if value < self.lo {
            0
        } else if value >= self.hi {
            self.buckets - 1
        } else {
            let span = (self.hi - self.lo) as i128;
            let raw = ((value - self.lo) as i128 * self.buckets as i128) / span;
            (raw as usize).min(self.buckets - 1)
        }
    }

    /// Record one sample. Values below `lo` land in bucket 0 and values at or
    /// above `hi` land in the last bucket; every call increments `total`.
    pub fn record(&mut self, value: i64) {
        let idx = self.index_of(value);
        self.counts[idx] += 1;
        self.total += 1;
    }

    /// Total number of samples recorded.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Number of buckets in the histogram.
    pub fn bucket_count(&self) -> usize {
        self.buckets
    }

    /// Count of samples in a given bucket; `0` for an out-of-range index.
    pub fn count_in(&self, bucket: usize) -> u64 {
        self.counts.get(bucket).copied().unwrap_or(0)
    }

    /// The `[lo, hi)` bounds of a bucket. An out-of-range index is clamped to the
    /// last bucket so the returned interval is always valid.
    pub fn bucket_bounds(&self, bucket: usize) -> (i64, i64) {
        let b = bucket.min(self.buckets - 1);
        (self.edge(b), self.edge(b + 1))
    }

    /// Approximate the `q`-th quantile, `q` in `[0, 1]`.
    ///
    /// Walks the cumulative counts to the bucket that holds the `q`-th item and
    /// returns that bucket's lower bound, so the result is exact to bucket
    /// granularity and always lies within `[lo, hi)`. Returns `lo` when nothing
    /// has been recorded.
    pub fn quantile(&self, q: f64) -> i64 {
        if self.total == 0 {
            return self.lo;
        }
        let q = q.clamp(0.0, 1.0);
        // The rank (1-based) of the item we are looking for.
        let want = ((q * self.total as f64).ceil() as u64).clamp(1, self.total);
        let mut cum = 0u64;
        for i in 0..self.buckets {
            cum += self.counts[i];
            if cum >= want {
                return self.edge(i);
            }
        }
        // All counts summed below `want` only if rounding drifted; fall back to
        // the last bucket's lower bound.
        self.edge(self.buckets - 1)
    }

    /// Index of the fullest bucket, or `None` if nothing has been recorded. On a
    /// tie the lowest such index is returned.
    pub fn max_bucket(&self) -> Option<usize> {
        if self.total == 0 {
            return None;
        }
        let mut best = 0usize;
        for i in 1..self.buckets {
            if self.counts[i] > self.counts[best] {
                best = i;
            }
        }
        Some(best)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_land_in_expected_buckets() {
        let mut h = Histogram::new(0, 100, 10);
        h.record(5); // bucket 0: [0, 10)
        h.record(15); // bucket 1: [10, 20)
        h.record(95); // bucket 9: [90, 100)
        assert_eq!(h.count_in(0), 1);
        assert_eq!(h.count_in(1), 1);
        assert_eq!(h.count_in(9), 1);
        assert_eq!(h.bucket_bounds(1), (10, 20));
    }

    #[test]
    fn out_of_range_values_clamp() {
        let mut h = Histogram::new(0, 100, 10);
        h.record(-50); // below lo -> bucket 0
        h.record(1000); // at/above hi -> last bucket
        assert_eq!(h.count_in(0), 1);
        assert_eq!(h.count_in(9), 1);
        assert_eq!(h.total(), 2);
    }

    #[test]
    fn total_counts_everything() {
        let mut h = Histogram::new(-10, 10, 4);
        for v in [-100, -5, 0, 5, 100] {
            h.record(v);
        }
        assert_eq!(h.total(), 5);
        let summed: u64 = (0..h.bucket_count()).map(|b| h.count_in(b)).sum();
        assert_eq!(summed, 5);
    }

    #[test]
    fn quantile_stays_within_range() {
        let mut h = Histogram::new(0, 100, 10);
        for v in 0..100 {
            h.record(v);
        }
        let mid = h.quantile(0.5);
        assert!(mid >= 0 && mid < 100);
        // Empty histogram reports its low edge.
        let empty = Histogram::new(0, 100, 10);
        assert_eq!(empty.quantile(0.5), 0);
    }

    #[test]
    fn max_bucket_finds_the_mode() {
        let mut h = Histogram::new(0, 100, 10);
        h.record(45);
        h.record(46);
        h.record(47); // three in bucket 4, one elsewhere
        h.record(5);
        assert_eq!(h.max_bucket(), Some(4));
        assert_eq!(Histogram::new(0, 10, 4).max_bucket(), None);
    }
}
