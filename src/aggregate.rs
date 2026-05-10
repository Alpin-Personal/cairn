//! One-pass and incremental summaries over telemetry samples.
//!
//! The telemetry half of `cairn` produces streams of integer-valued samples,
//! and most consumers of those streams do not want the raw ticks — they want a
//! compact description of a window: how many samples it held, their total, the
//! extremes, and the mean. This module is the small, allocation-free arithmetic
//! layer that turns a run of values into that description.
//!
//! Two shapes are offered. [`WindowStats::of`] folds a finished slice of values
//! in a single pass; it is what [`crate::window::SlidingWindow`] and the sample
//! [`crate::ring::WindowRing`] reach for when a caller asks for a snapshot.
//! [`RollingAggregate`] instead carries the same summary forward one sample at a
//! time, so an ingest loop can keep a live count/sum/min/max without rescanning
//! the window on every admit.
//!
//! Everything here is deliberately simple integer folding with an `f64` mean at
//! the edges. The empty window is a real case — a freshly reset aggregate or a
//! window that has aged everything out — and it is defined to report zeros with
//! a `0.0` mean rather than an error, so callers can format a summary
//! unconditionally.

use crate::ring::Tick;

/// A finished summary of a run of sample values.
///
/// The `min`/`max` fields are plain `i64` for cheap formatting; on an empty run
/// they are reported as `0` (see [`WindowStats::of`]). Use
/// [`RollingAggregate::min`]/[`RollingAggregate::max`] when you need to
/// distinguish "empty" from "the extreme happens to be zero".
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowStats {
    /// Number of values folded.
    pub count: usize,
    /// Sum of the values.
    pub sum: i64,
    /// Smallest value, or `0` when empty.
    pub min: i64,
    /// Largest value, or `0` when empty.
    pub max: i64,
    /// Arithmetic mean, or `0.0` when empty.
    pub mean: f64,
}

impl WindowStats {
    /// Fold a slice of values in a single pass. An empty slice yields a count of
    /// zero, zero sum, zero min/max, and a `0.0` mean.
    pub fn of(values: &[i64]) -> WindowStats {
        if values.is_empty() {
            return WindowStats { count: 0, sum: 0, min: 0, max: 0, mean: 0.0 };
        }
        let mut sum: i64 = 0;
        let mut min = values[0];
        let mut max = values[0];
        for &v in values {
            sum += v;
            if v < min {
                min = v;
            }
            if v > max {
                max = v;
            }
        }
        let count = values.len();
        let mean = sum as f64 / count as f64;
        WindowStats { count, sum, min, max, mean }
    }
}

/// An incremental accumulator carrying count/sum/min/max across admitted values.
///
/// Each [`admit`](RollingAggregate::admit) updates the running totals in `O(1)`;
/// [`stats`](RollingAggregate::stats) materializes a [`WindowStats`] snapshot at
/// any point, and [`reset`](RollingAggregate::reset) returns the accumulator to
/// its empty state for reuse over the next window.
pub struct RollingAggregate {
    count: usize,
    sum: i64,
    /// Running extremes, `None` until the first value is admitted.
    min: Option<i64>,
    max: Option<i64>,
}

impl RollingAggregate {
    /// A fresh, empty accumulator.
    pub fn new() -> RollingAggregate {
        RollingAggregate { count: 0, sum: 0, min: None, max: None }
    }

    /// Fold one more value into the running totals.
    pub fn admit(&mut self, value: i64) {
        self.count += 1;
        self.sum += value;
        self.min = Some(match self.min {
            Some(m) if m <= value => m,
            _ => value,
        });
        self.max = Some(match self.max {
            Some(m) if m >= value => m,
            _ => value,
        });
    }

    /// Clear back to the empty state.
    pub fn reset(&mut self) {
        self.count = 0;
        self.sum = 0;
        self.min = None;
        self.max = None;
    }

    /// Number of values admitted since the last reset.
    pub fn count(&self) -> usize {
        self.count
    }

    /// Sum of the admitted values.
    pub fn sum(&self) -> i64 {
        self.sum
    }

    /// Mean of the admitted values, or `0.0` when empty.
    pub fn mean(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.sum as f64 / self.count as f64
        }
    }

    /// The smallest admitted value, or `None` when empty.
    pub fn min(&self) -> Option<i64> {
        self.min
    }

    /// The largest admitted value, or `None` when empty.
    pub fn max(&self) -> Option<i64> {
        self.max
    }

    /// A [`WindowStats`] snapshot of the current totals. The `min`/`max` fields
    /// collapse to `0` when no value has been admitted.
    pub fn stats(&self) -> WindowStats {
        WindowStats {
            count: self.count,
            sum: self.sum,
            min: self.min.unwrap_or(0),
            max: self.max.unwrap_or(0),
            mean: self.mean(),
        }
    }
}

impl Default for RollingAggregate {
    fn default() -> RollingAggregate {
        RollingAggregate::new()
    }
}

/// Summarize a slice of telemetry [`Tick`]s by folding their values.
///
/// This is the bridge from raw ring samples to a [`WindowStats`]: it projects
/// each tick down to its `value` and defers to [`WindowStats::of`].
pub fn summarize(ticks: &[Tick]) -> WindowStats {
    let values: Vec<i64> = ticks.iter().map(|t| t.value).collect();
    WindowStats::of(&values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn of_known_slice() {
        let s = WindowStats::of(&[3, 1, 4, 1, 5, 9, 2, 6]);
        assert_eq!(s.count, 8);
        assert_eq!(s.sum, 31);
        assert_eq!(s.min, 1);
        assert_eq!(s.max, 9);
        assert!((s.mean - 3.875).abs() < 1e-9);
    }

    #[test]
    fn of_empty_is_all_zero() {
        let s = WindowStats::of(&[]);
        assert_eq!(s, WindowStats { count: 0, sum: 0, min: 0, max: 0, mean: 0.0 });
    }

    #[test]
    fn rolling_tracks_running_totals() {
        let mut agg = RollingAggregate::new();
        for v in [10, -4, 7, 3] {
            agg.admit(v);
        }
        assert_eq!(agg.count(), 4);
        assert_eq!(agg.sum(), 16);
        assert_eq!(agg.min(), Some(-4));
        assert_eq!(agg.max(), Some(10));
        assert!((agg.mean() - 4.0).abs() < 1e-9);
    }

    #[test]
    fn rolling_empty_and_reset() {
        let mut agg = RollingAggregate::new();
        assert_eq!(agg.count(), 0);
        assert_eq!(agg.mean(), 0.0);
        assert_eq!(agg.min(), None);
        assert_eq!(agg.stats(), WindowStats { count: 0, sum: 0, min: 0, max: 0, mean: 0.0 });

        agg.admit(42);
        agg.reset();
        assert_eq!(agg.count(), 0);
        assert_eq!(agg.max(), None);
    }

    #[test]
    fn summarize_over_ticks() {
        let ticks = [Tick::new(1, 5), Tick::new(2, 15), Tick::new(3, 10)];
        let s = summarize(&ticks);
        assert_eq!(s.count, 3);
        assert_eq!(s.sum, 30);
        assert_eq!(s.min, 5);
        assert_eq!(s.max, 15);
        assert!((s.mean - 10.0).abs() < 1e-9);
    }
}
