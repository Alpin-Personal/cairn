//! End-to-end walk through cairn's telemetry side.
//!
//! The store half of `cairn` is a key/value engine, but riding on the same crate
//! is a small telemetry pipeline: a fixed-capacity ring of samples viewed through
//! a sliding time window, with rolling summaries, a distribution histogram, and a
//! coarse downsampled long view. This example wires those pieces together on one
//! synthetic stream so the shape of the pipeline is visible in a single run.
//!
//! The input is a deterministic latency stream: values come from a fixed-seed
//! linear congruential generator and timestamps advance by a constant step, so
//! the program consults neither a clock nor a random source and prints the same
//! numbers on every machine. That determinism is what lets the tests at the foot
//! of the file assert on concrete totals rather than ranges alone.
//!
//! Run it with `cargo run --example telemetry`.

use cairn::aggregate::summarize;
use cairn::downsample::downsample;
use cairn::histogram::Histogram;
use cairn::window::SlidingWindow;

/// Number of synthetic samples fed through the pipeline.
const SAMPLE_COUNT: usize = 100;
/// Time span the sliding window retains, in timestamp units.
const SPAN: u64 = 400;
/// Constant gap between successive sample timestamps.
const TS_STEP: u64 = 4;
/// Inclusive lower / exclusive upper edge of the histogram's value range.
const HIST_LO: i64 = 50;
const HIST_HI: i64 = 250;
/// Number of equal-width histogram buckets.
const HIST_BUCKETS: usize = 10;
/// Fixed LCG seed; any constant works, this one just avoids a zero state.
const LCG_SEED: u64 = 0x2545_F491_4F6C_DD1D;

/// Generate `count` deterministic `(timestamp, latency)` samples.
///
/// Values are drawn from a fixed-seed LCG and mapped into `[50, 250)`, while
/// timestamps advance by [`TS_STEP`], modelling a steady sample rate. No clock or
/// RNG is consulted, so the stream is byte-for-byte reproducible.
fn latency_stream(count: usize) -> Vec<(u64, i64)> {
    let mut state = LCG_SEED;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let value = (state >> 33) as i64 % 200 + 50;
        out.push((i as u64 * TS_STEP, value));
    }
    out
}

/// Feed the synthetic stream through the window, histogram, and downsampler,
/// printing each view in turn.
fn main() {
    let stream = latency_stream(SAMPLE_COUNT);

    let mut window = SlidingWindow::new(256, SPAN);
    let mut hist = Histogram::new(HIST_LO, HIST_HI, HIST_BUCKETS);
    for &(ts, value) in &stream {
        window.admit(ts, value);
        hist.record(value);
    }

    // Rolling aggregate over the live window.
    let stats = summarize(&window.ticks());
    println!("window: {} live samples over span {}", stats.count, window.span());
    println!("  sum {}  min {}  max {}  mean {:.1}", stats.sum, stats.min, stats.max, stats.mean);

    // Distribution shape and a few approximate quantiles.
    println!("histogram: {} samples in {} buckets", hist.total(), hist.bucket_count());
    for &q in &[0.50_f64, 0.90, 0.99] {
        println!("  p{:<2} ~= {}", (q * 100.0) as u32, hist.quantile(q));
    }
    if let Some(mode) = hist.max_bucket() {
        let (lo, hi) = hist.bucket_bounds(mode);
        println!("  mode [{}, {}) holds {} samples", lo, hi, hist.count_in(mode));
    }

    // Coarse downsample onto a quarter-span time grid.
    let width = SPAN / 4;
    let buckets = downsample(&window.entries(), width);
    println!("downsample: {} bucket(s) at width {}", buckets.len(), width);
    for b in &buckets {
        println!("  t={:>4}  n={:>2}  min {}  max {}  mean {:.1}", b.start, b.count, b.min, b.max, b.mean);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_is_deterministic_and_bounded() {
        let a = latency_stream(SAMPLE_COUNT);
        let b = latency_stream(SAMPLE_COUNT);
        assert_eq!(a, b);
        assert_eq!(a.len(), SAMPLE_COUNT);
        assert!(a.iter().all(|&(_, v)| (HIST_LO..HIST_HI).contains(&v)));
        assert_eq!(a[1].0 - a[0].0, TS_STEP);
    }

    #[test]
    fn summary_matches_window() {
        let mut window = SlidingWindow::new(256, SPAN);
        for &(ts, v) in &latency_stream(SAMPLE_COUNT) {
            window.admit(ts, v);
        }
        let stats = summarize(&window.ticks());
        assert_eq!(stats.count, window.len());
        assert_eq!(stats.sum, window.sum());
        assert!(stats.min >= HIST_LO && stats.max < HIST_HI);
    }

    #[test]
    fn downsample_partitions_the_window() {
        let mut window = SlidingWindow::new(256, SPAN);
        for &(ts, v) in &latency_stream(SAMPLE_COUNT) {
            window.admit(ts, v);
        }
        let buckets = downsample(&window.entries(), SPAN / 4);
        let total: usize = buckets.iter().map(|b| b.count).sum();
        assert_eq!(total, window.len());
        assert!(buckets.windows(2).all(|w| w[0].start < w[1].start));
    }

    #[test]
    fn histogram_covers_every_sample() {
        let mut hist = Histogram::new(HIST_LO, HIST_HI, HIST_BUCKETS);
        for &(_, v) in &latency_stream(SAMPLE_COUNT) {
            hist.record(v);
        }
        assert_eq!(hist.total(), SAMPLE_COUNT as u64);
        let p50 = hist.quantile(0.5);
        assert!(p50 >= HIST_LO && p50 < HIST_HI);
    }
}
