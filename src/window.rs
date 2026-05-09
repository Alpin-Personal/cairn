//! A sliding time-window over the sample ring.
//!
//! Where [`WindowRing`] is a fixed-capacity ring, a [`SlidingWindow`] gives it a
//! *time* meaning: it admits `(timestamp, value)` samples and keeps only those
//! within a fixed span of the newest timestamp. Admitting a sample first evicts
//! everything that has aged out of the span — sliding the ring's tail forward via
//! [`WindowRing::roll`] — and then pushes the new sample at the head. So the ring
//! always holds exactly the live window, and rolling aggregates over it (in
//! [`crate::aggregate`]) stay `O(1)` to update.
//!
//! The window keeps its own queue of real timestamps alongside the ring, because
//! the ring stamps samples with an internal ingest clock for ordering; the two
//! are kept in lock-step as samples are admitted and evicted.

use crate::ring::{Tick, WindowRing};
use std::collections::VecDeque;

/// A time-bounded view over a stream of samples.
pub struct SlidingWindow {
    ring: WindowRing,
    span: u64,
    /// Real timestamps of the live samples, oldest at the front.
    times: VecDeque<u64>,
    newest_ts: u64,
    admitted: u64,
    evicted: u64,
}

impl SlidingWindow {
    /// A window of capacity `cap` samples spanning `span` timestamp units.
    pub fn new(cap: usize, span: u64) -> SlidingWindow {
        SlidingWindow {
            ring: WindowRing::with_capacity(cap),
            span: span.max(1),
            times: VecDeque::new(),
            newest_ts: 0,
            admitted: 0,
            evicted: 0,
        }
    }

    pub fn span(&self) -> u64 {
        self.span
    }

    pub fn len(&self) -> usize {
        self.ring.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.ring.capacity()
    }

    pub fn newest_ts(&self) -> u64 {
        self.newest_ts
    }

    pub fn admitted(&self) -> u64 {
        self.admitted
    }

    pub fn evicted(&self) -> u64 {
        self.evicted
    }

    /// Admit a sample. Everything older than `ts - span` is evicted first, then
    /// the new value is pushed. Timestamps are expected non-decreasing (a stream
    /// in time order); an out-of-order older sample simply is not treated as the
    /// new window edge.
    pub fn admit(&mut self, ts: u64, value: i64) {
        self.admitted += 1;
        if ts > self.newest_ts {
            self.newest_ts = ts;
        }
        let cutoff = self.newest_ts.saturating_sub(self.span);
        // Count and drop everything that has aged out of the span.
        let mut aged = 0usize;
        while let Some(&front) = self.times.front() {
            if front < cutoff {
                self.times.pop_front();
                aged += 1;
            } else {
                break;
            }
        }
        if aged > 0 {
            self.ring.roll(aged);
            self.evicted += aged as u64;
        }
        // If the ring is at capacity the push overwrites the oldest, so drop its
        // timestamp too to stay aligned.
        if self.ring.is_full() {
            self.times.pop_front();
            self.evicted += 1;
        }
        self.ring.push(value);
        self.times.push_back(ts);
    }

    /// The live samples as `(timestamp, value)`, oldest first.
    pub fn entries(&self) -> Vec<(u64, i64)> {
        let vals = self.ring.samples();
        self.times.iter().copied().zip(vals.iter().map(|t| t.value)).collect()
    }

    /// The live raw ticks (with the ring's internal ordering clock).
    pub fn ticks(&self) -> Vec<Tick> {
        self.ring.samples()
    }

    /// Sum of the live values.
    pub fn sum(&self) -> i64 {
        self.ring.sum()
    }

    /// Mean of the live values, or `0.0` when empty.
    pub fn mean(&self) -> f64 {
        let n = self.ring.len();
        if n == 0 {
            0.0
        } else {
            self.ring.sum() as f64 / n as f64
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admits_within_span() {
        // Capacity comfortably larger than the number of samples, so the ring
        // never wraps in this test.
        let mut w = SlidingWindow::new(64, 100);
        for (ts, v) in [(0u64, 1i64), (10, 2), (20, 3)] {
            w.admit(ts, v);
        }
        assert_eq!(w.len(), 3);
        assert_eq!(w.sum(), 6);
        assert_eq!(w.entries(), vec![(0, 1), (10, 2), (20, 3)]);
    }

    #[test]
    fn evicts_samples_older_than_span() {
        let mut w = SlidingWindow::new(64, 50);
        w.admit(0, 1);
        w.admit(10, 2);
        w.admit(100, 3); // now cutoff is 50; the ts=0 and ts=10 samples age out
        assert_eq!(w.len(), 1);
        assert_eq!(w.entries(), vec![(100, 3)]);
        assert_eq!(w.evicted(), 2);
    }

    #[test]
    fn mean_over_window() {
        let mut w = SlidingWindow::new(64, 1000);
        for v in [2, 4, 6] {
            w.admit(v as u64, v);
        }
        assert!((w.mean() - 4.0).abs() < 1e-9);
    }

    #[test]
    fn partial_eviction_keeps_recent() {
        let mut w = SlidingWindow::new(64, 30);
        w.admit(0, 10);
        w.admit(20, 20);
        w.admit(40, 30); // cutoff 10: drops ts=0, keeps ts=20 and ts=40
        assert_eq!(w.entries(), vec![(20, 20), (40, 30)]);
    }
}
