//! End-to-end behaviour of the telemetry read path: sliding-window admission
//! and time-based eviction, the summary folds over a window, the fixed-bucket
//! histogram, and the downsample grid.
//!
//! The per-module unit tests pin each stage in isolation; these drive the same
//! stages the way a telemetry consumer actually does — admit a stream into a
//! [`SlidingWindow`], then read its live `entries()` back out through
//! [`summarize`], a [`Histogram`], and [`downsample`]. The property the file
//! leans on throughout is agreement: the window's own `sum`/`len`, the folded
//! [`WindowStats`], the histogram's `total`, and the downsampled bucket counts
//! all have to describe the very same set of live samples.
//!
//! Every window here is built with capacity well above the number of samples it
//! is fed, so the underlying ring never wraps. That is deliberate: the eviction
//! these tests assert is the window's *time* boundary sliding forward, not the
//! ring overwriting its oldest slot. Keeping the two concerns apart makes an
//! `entries()` assertion a statement about the span, not about capacity.

use cairn::aggregate::{summarize, RollingAggregate, WindowStats};
use cairn::downsample::downsample;
use cairn::histogram::Histogram;
use cairn::window::SlidingWindow;

/// Build a window of a fixed, comfortably large capacity and admit `samples` in
/// order. Capacity is 256 and every caller feeds far fewer samples, so the ring
/// stays partial and only the time span ever evicts.
fn window_of(samples: &[(u64, i64)], span: u64) -> SlidingWindow {
    let mut w = SlidingWindow::new(256, span);
    for &(ts, value) in samples {
        w.admit(ts, value);
    }
    w
}

/// The live values of a window in oldest-first order.
fn values_of(w: &SlidingWindow) -> Vec<i64> {
    w.entries().iter().map(|&(_, v)| v).collect()
}

#[test]
fn window_admits_time_ordered_samples() {
    // Span far wider than the stream, so nothing ages out: the window holds
    // every admitted sample, oldest first.
    let samples = [(0u64, 10i64), (10, 20), (20, 30), (30, 40), (40, 50)];
    let w = window_of(&samples, 10_000);
    assert_eq!(w.len(), 5);
    assert_eq!(w.entries(), samples.to_vec());
    assert_eq!(w.sum(), 150);
}

#[test]
fn window_evicts_samples_older_than_span() {
    // Span 50. As the newest timestamp advances the trailing edge follows it,
    // dropping only the samples that have fallen outside the span.
    let w = window_of(&[(0, 1), (40, 2), (60, 3), (90, 4)], 50);
    // Newest is 90, cutoff 40: the ts=0 sample aged out, the rest are live.
    assert_eq!(w.len(), 3);
    assert_eq!(w.entries(), vec![(40, 2), (60, 3), (90, 4)]);
    assert_eq!(w.evicted(), 1);
}

#[test]
fn window_stats_and_summarize_agree() {
    let w = window_of(&[(0, 3), (1, 1), (2, 4), (3, 1), (4, 5), (5, 9), (6, 2), (7, 6)], 10_000);
    let folded = WindowStats::of(&values_of(&w));
    assert_eq!(folded.count, 8);
    assert_eq!(folded.sum, 31);
    assert_eq!(folded.min, 1);
    assert_eq!(folded.max, 9);
    assert!((folded.mean - 3.875).abs() < 1e-9);
    // summarize() folds the raw ticks; it must land on the same summary.
    assert_eq!(summarize(&w.ticks()), folded);
}

#[test]
fn rolling_aggregate_matches_batch_fold() {
    let w = window_of(&[(0, 7), (5, -3), (10, 7), (15, 10), (20, 1)], 10_000);
    let mut agg = RollingAggregate::new();
    for &v in &values_of(&w) {
        agg.admit(v);
    }
    // The incremental accumulator and the one-pass fold describe one window.
    assert_eq!(agg.stats(), WindowStats::of(&values_of(&w)));
    assert_eq!(agg.count(), 5);
    assert_eq!(agg.min(), Some(-3));
    assert_eq!(agg.max(), Some(10));
}

#[test]
fn histogram_buckets_window_values() {
    // Ten samples, one per decile of [0, 100): each lands in its own bucket.
    let samples: Vec<(u64, i64)> = (0..10).map(|i| (i as u64, i * 10)).collect();
    let w = window_of(&samples, 10_000);
    let mut h = Histogram::new(0, 100, 10);
    for &v in &values_of(&w) {
        h.record(v);
    }
    assert_eq!(h.total(), w.len() as u64);
    assert_eq!(h.bucket_count(), 10);
    for b in 0..10 {
        assert_eq!(h.count_in(b), 1);
    }
}

#[test]
fn histogram_quantile_stays_within_range() {
    let samples: Vec<(u64, i64)> = (0..10).map(|i| (i as u64, i * 10)).collect();
    let w = window_of(&samples, 10_000);
    let mut h = Histogram::new(0, 100, 10);
    for &v in &values_of(&w) {
        h.record(v);
    }
    let median = h.quantile(0.5);
    assert!(median >= 0 && median < 100, "quantile {median} escaped the range");
    // With a flat distribution every bucket ties, so the mode is the first.
    assert_eq!(h.max_bucket(), Some(0));
}

#[test]
fn downsample_groups_window_entries() {
    // Seven live samples that fall into three span-20 intervals.
    let samples = [(2u64, 10i64), (8, 20), (20, 30), (35, 50), (41, 5), (55, 15), (58, 25)];
    let w = window_of(&samples, 1_000_000);
    let buckets = downsample(&w.entries(), 20);
    assert_eq!(buckets.len(), 3);
    assert_eq!(buckets.iter().map(|b| b.start).collect::<Vec<_>>(), vec![0, 20, 40]);
    assert_eq!(buckets.iter().map(|b| b.count).collect::<Vec<_>>(), vec![2, 2, 3]);
    // The [40, 60) interval holds 5, 15, 25.
    assert_eq!(buckets[2].min, 5);
    assert_eq!(buckets[2].max, 25);
    assert!((buckets[2].mean - 15.0).abs() < 1e-9);
}

#[test]
fn telemetry_views_describe_one_window() {
    // A single stream fed through every view; the totals must reconcile.
    let samples = [(0u64, 7i64), (5, 3), (10, 7), (15, 10), (20, 1), (25, 9), (30, 4), (35, 7)];
    let w = window_of(&samples, 1_000_000);
    let values = values_of(&w);

    let stats = WindowStats::of(&values);
    assert_eq!(stats.count, w.len());
    assert_eq!(stats.sum, w.sum());
    assert_eq!(summarize(&w.ticks()), stats);

    let mut h = Histogram::new(0, 16, 4);
    for &v in &values {
        h.record(v);
    }
    assert_eq!(h.total(), w.len() as u64);

    // Span-10 downsample: the eight timestamps tile four intervals evenly.
    let buckets = downsample(&w.entries(), 10);
    let counted: usize = buckets.iter().map(|b| b.count).sum();
    assert_eq!(counted, w.len());
    assert_eq!(buckets.len(), 4);
}
