//! Fixed-width time bucketing for telemetry sample streams.
//!
//! The engine records telemetry as `(timestamp, value)` samples arriving at
//! whatever rate the source produces them. For display and for cheap long-term
//! retention, consumers rarely want that raw resolution — they want the stream
//! folded onto a coarse, regular grid: one summary per fixed span of time. This
//! module performs that fold, turning an irregular run of samples into a compact
//! series of [`Bucket`]s, each covering one aligned interval of the timeline.
//!
//! Alignment is by truncation. [`bucket_of`] snaps a timestamp down to the start
//! of the span-wide interval that contains it, so every sample in `[start, start
//! + span)` shares a bucket start and neighbouring buckets tile the timeline
//! without gaps or overlap. A span of zero is treated as one, which degenerates
//! to a per-timestamp grouping rather than an error, keeping the caller free of a
//! guard it would otherwise have to write.
//!
//! The grouping itself is an ordered fold over a [`BTreeMap`] keyed by bucket
//! start, so the produced vector comes out ascending by time with no separate
//! sort step. Each bucket carries its sample count, the extremes, and an integer
//! mean (sum divided by count, truncated toward zero), which is all the reduced
//! resolution a telemetry view needs.

use std::collections::BTreeMap;

/// One aligned time interval's worth of folded samples.
///
/// A bucket spans `[start, start + span)` for the `span` passed to
/// [`downsample`]. Only non-empty buckets are ever produced, so `count` is
/// always at least one and `min`/`max`/`mean` are always meaningful.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bucket {
    /// Aligned start timestamp of the interval, as returned by [`bucket_of`].
    pub start: u64,
    /// Number of samples that fell into this interval.
    pub count: usize,
    /// Smallest value seen in the interval.
    pub min: i64,
    /// Largest value seen in the interval.
    pub max: i64,
    /// Integer mean of the interval's values (sum / count, truncated).
    pub mean: f64,
}

/// Snap a timestamp down to the start of its `span`-wide interval.
///
/// The interval containing `ts` is `[start, start + span)`, and this returns
/// that `start`. A `span` of zero is treated as one, so every timestamp maps to
/// itself and the result is always well defined.
pub fn bucket_of(ts: u64, span: u64) -> u64 {
    let s = span.max(1);
    (ts / s) * s
}

/// Running accumulator for a single bucket while the fold is in progress.
///
/// Held in the [`BTreeMap`] during [`downsample`] and finalized into a
/// [`Bucket`] once every sample has been placed.
struct Acc {
    count: usize,
    sum: i64,
    min: i64,
    max: i64,
}

/// Fold `(timestamp, value)` samples onto a fixed-width time grid.
///
/// Samples are grouped by [`bucket_of(ts, bucket_span)`](bucket_of); each group
/// becomes one [`Bucket`] carrying its count, extremes, and truncated integer
/// mean. The returned vector is ascending by `start` and contains only non-empty
/// buckets. An empty input yields an empty vector, and a `bucket_span` of zero is
/// treated as one (grouping by exact timestamp).
pub fn downsample(samples: &[(u64, i64)], bucket_span: u64) -> Vec<Bucket> {
    let mut groups: BTreeMap<u64, Acc> = BTreeMap::new();
    for &(ts, value) in samples {
        let start = bucket_of(ts, bucket_span);
        groups
            .entry(start)
            .and_modify(|a| {
                a.count += 1;
                a.sum += value;
                if value < a.min {
                    a.min = value;
                }
                if value > a.max {
                    a.max = value;
                }
            })
            .or_insert(Acc {
                count: 1,
                sum: value,
                min: value,
                max: value,
            });
    }

    groups
        .into_iter()
        .map(|(start, a)| Bucket {
            start,
            count: a.count,
            min: a.min,
            max: a.max,
            mean: a.sum as f64 / a.count as f64,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_of_truncates_and_guards_zero() {
        assert_eq!(bucket_of(0, 10), 0);
        assert_eq!(bucket_of(9, 10), 0);
        assert_eq!(bucket_of(10, 10), 10);
        assert_eq!(bucket_of(27, 10), 20);
        // A zero span degenerates to per-timestamp grouping.
        assert_eq!(bucket_of(42, 0), 42);
    }

    #[test]
    fn single_bucket_collapses() {
        let samples = [(0u64, 5i64), (3, 15), (7, 10)];
        let out = downsample(&samples, 10);
        assert_eq!(out.len(), 1);
        let b = out[0];
        assert_eq!(b.start, 0);
        assert_eq!(b.count, 3);
        assert_eq!(b.min, 5);
        assert_eq!(b.max, 15);
        assert!((b.mean - 10.0).abs() < 1e-9);
    }

    #[test]
    fn samples_split_across_buckets() {
        let samples = [(2u64, 4i64), (8, 6), (11, 20), (19, 30), (25, 1)];
        let out = downsample(&samples, 10);
        assert_eq!(out.len(), 3);
        // Ascending by start with no gaps introduced.
        assert_eq!(out[0].start, 0);
        assert_eq!(out[1].start, 10);
        assert_eq!(out[2].start, 20);
        assert_eq!(out[0].count, 2);
        assert_eq!(out[1].count, 2);
        assert_eq!(out[2].count, 1);
        assert_eq!(out[1].min, 20);
        assert_eq!(out[1].max, 30);
        assert!((out[1].mean - 25.0).abs() < 1e-9);
    }

    #[test]
    fn empty_input_yields_empty_vec() {
        let out = downsample(&[], 10);
        assert!(out.is_empty());
    }

    #[test]
    fn zero_span_groups_by_exact_timestamp() {
        let samples = [(5u64, 1i64), (5, 3), (6, 100)];
        let out = downsample(&samples, 0);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].start, 5);
        assert_eq!(out[0].count, 2);
        assert!((out[0].mean - 2.0).abs() < 1e-9);
        assert_eq!(out[1].start, 6);
        assert_eq!(out[1].count, 1);
    }
}
