//! Deeper coverage of the telemetry analytics — rolling aggregates, the
//! histogram and the down-sampler — beyond the basic smoke tests, including the
//! interaction with a sliding window.
//!
//! Every `SlidingWindow` here is built with a capacity far larger than the number
//! of samples it is fed, so the ring never wraps and the tests exercise only the
//! analytics, not the ring's boundary arithmetic.

use cairn::aggregate::{summarize, RollingAggregate, WindowStats};
use cairn::downsample::{bucket_of, downsample};
use cairn::histogram::Histogram;
use cairn::window::SlidingWindow;

#[test]
fn window_stats_of_a_known_set() {
    let s = WindowStats::of(&[10, 20, 30, 40]);
    assert_eq!(s.count, 4);
    assert_eq!(s.sum, 100);
    assert_eq!(s.min, 10);
    assert_eq!(s.max, 40);
    assert!((s.mean - 25.0).abs() < 1e-9);
    // Empty input is all-zero.
    let e = WindowStats::of(&[]);
    assert_eq!(e.count, 0);
    assert_eq!(e.mean, 0.0);
}

#[test]
fn rolling_aggregate_matches_one_pass() {
    let values = [5i64, 1, 9, 3, 7, -2, 8];
    let mut agg = RollingAggregate::new();
    for &v in &values {
        agg.admit(v);
    }
    let one_pass = WindowStats::of(&values);
    assert_eq!(agg.count(), one_pass.count);
    assert_eq!(agg.sum(), one_pass.sum);
    assert_eq!(agg.min(), Some(one_pass.min));
    assert_eq!(agg.max(), Some(one_pass.max));
    assert!((agg.mean() - one_pass.mean).abs() < 1e-9);
    agg.reset();
    assert_eq!(agg.count(), 0);
    assert_eq!(agg.min(), None);
}

#[test]
fn summarize_over_a_window() {
    let mut w = SlidingWindow::new(256, 10_000);
    for (ts, v) in [(0u64, 4i64), (1, 8), (2, 2), (3, 6)] {
        w.admit(ts, v);
    }
    let s = summarize(&w.ticks());
    assert_eq!(s.count, 4);
    assert_eq!(s.min, 2);
    assert_eq!(s.max, 8);
    assert_eq!(s.sum, 20);
}

#[test]
fn histogram_buckets_and_quantiles() {
    let mut h = Histogram::new(0, 100, 10);
    // 10 values in each of the low buckets.
    for _ in 0..10 {
        h.record(5); // bucket 0 [0,10)
        h.record(15); // bucket 1
        h.record(95); // bucket 9
    }
    assert_eq!(h.total(), 30);
    assert_eq!(h.count_in(0), 10);
    assert_eq!(h.count_in(1), 10);
    assert_eq!(h.count_in(9), 10);
    // Out-of-range clamps.
    h.record(-50);
    h.record(1000);
    assert_eq!(h.count_in(0), 11);
    assert_eq!(h.count_in(9), 11);
    let q = h.quantile(0.5);
    assert!((0..100).contains(&q), "median {q} in range");
    assert!(h.max_bucket().is_some());
}

#[test]
fn downsample_groups_by_time_bucket() {
    // bucket_of floors a timestamp to its bucket start.
    assert_eq!(bucket_of(0, 10), 0);
    assert_eq!(bucket_of(9, 10), 0);
    assert_eq!(bucket_of(10, 10), 10);
    assert_eq!(bucket_of(27, 10), 20);

    let samples = vec![(0u64, 10i64), (3, 20), (7, 30), (11, 5), (19, 15), (100, 1)];
    let buckets = downsample(&samples, 10);
    // Buckets at 0, 10, 100.
    assert_eq!(buckets.len(), 3);
    assert_eq!(buckets[0].start, 0);
    assert_eq!(buckets[0].count, 3);
    assert_eq!(buckets[0].min, 10);
    assert_eq!(buckets[0].max, 30);
    assert!((buckets[0].mean - 20.0).abs() < 1e-9);
    assert_eq!(buckets[1].start, 10);
    assert_eq!(buckets[1].count, 2);
    assert_eq!(buckets[2].start, 100);
}

#[test]
fn downsample_empty_and_single_span() {
    assert!(downsample(&[], 10).is_empty());
    let one = downsample(&[(5, 42)], 100);
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].count, 1);
    assert_eq!(one[0].mean, 42.0);
}

#[test]
fn window_evicts_and_analytics_follow() {
    let mut w = SlidingWindow::new(256, 50);
    w.admit(0, 100);
    w.admit(10, 200);
    w.admit(100, 300); // cutoff 50 evicts the first two
    assert_eq!(w.len(), 1);
    let s = summarize(&w.ticks());
    assert_eq!(s.count, 1);
    assert_eq!(s.sum, 300);
}
