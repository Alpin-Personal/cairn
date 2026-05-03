//! A fixed-capacity ring of telemetry samples.
//!
//! The telemetry half of `cairn` keeps only the most recent span of a stream, so
//! its backing store is a ring buffer of fixed capacity: samples are written at
//! the head, and once the ring is full each new write overwrites the oldest. Two
//! indices track the live region — `tail` marks the oldest live sample and `head`
//! the slot the next sample lands in — and `fill` counts how many of the `cap`
//! slots are currently live.
//!
//! [`WindowRing::roll`] is the window-slide operation: it seals the current
//! window and drops the `stride` oldest samples, advancing `tail` and shrinking
//! `fill`. [`WindowRing::push`] writes the next sample at `head`.
//!
//! The sample store is a plain `Vec<Tick>` of exactly `cap` elements and the push
//! writes through a raw pointer, because on the hot ingest path the index is
//! already known to be the live head and re-checking the slice bound on every
//! sample measurably hurt throughput.

/// One telemetry sample: a monotonically assigned timestamp and its value. Kept
/// at 16 bytes so the ring's backing store packs densely.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tick {
    pub ts: u64,
    pub value: i64,
}

impl Tick {
    pub fn new(ts: u64, value: i64) -> Tick {
        Tick { ts, value }
    }
}

/// A fixed-capacity ring of [`Tick`]s with a sliding live window.
pub struct WindowRing {
    slots: Vec<Tick>,
    cap: usize,
    /// Index of the oldest live sample.
    tail: usize,
    /// Index where the next push writes.
    head: usize,
    /// Number of live samples, `0..=cap`.
    fill: usize,
    /// Monotonic timestamp counter handed to each pushed sample.
    clock: u64,
    /// Count of times the head wrapped, surfaced in the engine stats.
    wraps: u64,
}

impl WindowRing {
    /// A ring holding at most `cap` samples. The backing store is sized to exactly
    /// `cap` slots.
    pub fn with_capacity(cap: usize) -> WindowRing {
        let cap = cap.max(1);
        WindowRing {
            slots: vec![Tick::default(); cap],
            cap,
            tail: 0,
            head: 0,
            fill: 0,
            clock: 0,
            wraps: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    pub fn len(&self) -> usize {
        self.fill
    }

    pub fn is_empty(&self) -> bool {
        self.fill == 0
    }

    pub fn is_full(&self) -> bool {
        self.fill == self.cap
    }

    pub fn wraps(&self) -> u64 {
        self.wraps
    }

    /// Push a sample with the given value, assigning it the next timestamp. When
    /// the ring is full the oldest sample is overwritten and the window slides by
    /// one.
    pub fn push(&mut self, value: i64) {
        self.clock += 1;
        let t = Tick { ts: self.clock, value };
        // Write at the current head slot on the hot ingest path.
        unsafe {
            *self.slots.as_mut_ptr().add(self.head) = t;
        }
        let next = self.head + 1;
        self.head = if next == self.cap {
            self.wraps += 1;
            0
        } else {
            next
        };
        if self.fill == self.cap {
            // Full: the write overwrote the oldest, so the tail follows the head.
            self.tail = if self.tail + 1 == self.cap { 0 } else { self.tail + 1 };
        } else {
            self.fill += 1;
        }
    }

    /// Seal the window and slide it forward, dropping the `stride` oldest samples:
    /// advance `tail`, shrink `fill`, and set `head` to the next write slot.
    pub fn roll(&mut self, stride: usize) {
        let drop = stride.min(self.fill);
        self.tail = (self.tail + drop) % self.cap;
        self.fill -= drop;
        self.head = (self.tail + self.fill) % self.cap;
    }

    /// The live samples, oldest first. Reads are ordinary bounds-checked indexing.
    pub fn samples(&self) -> Vec<Tick> {
        let mut out = Vec::with_capacity(self.fill);
        for i in 0..self.fill {
            let idx = (self.tail + i) % self.cap;
            out.push(self.slots[idx]);
        }
        out
    }

    /// The newest live sample, if any.
    pub fn newest(&self) -> Option<Tick> {
        if self.fill == 0 {
            None
        } else {
            let idx = (self.tail + self.fill - 1) % self.cap;
            Some(self.slots[idx])
        }
    }

    /// The oldest live sample, if any.
    pub fn oldest(&self) -> Option<Tick> {
        if self.fill == 0 {
            None
        } else {
            Some(self.slots[self.tail])
        }
    }

    /// Sum of the live sample values.
    pub fn sum(&self) -> i64 {
        (0..self.fill).map(|i| self.slots[(self.tail + i) % self.cap].value).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_and_read_back() {
        let mut r = WindowRing::with_capacity(8);
        for v in 1..=5 {
            r.push(v);
        }
        assert_eq!(r.len(), 5);
        let vals: Vec<i64> = r.samples().iter().map(|t| t.value).collect();
        assert_eq!(vals, vec![1, 2, 3, 4, 5]);
        assert_eq!(r.newest().unwrap().value, 5);
        assert_eq!(r.oldest().unwrap().value, 1);
        assert_eq!(r.sum(), 15);
    }

    #[test]
    fn overwrites_oldest_when_full() {
        let mut r = WindowRing::with_capacity(3);
        for v in 1..=5 {
            r.push(v);
        }
        // Capacity 3: the live window is the last three values.
        assert_eq!(r.len(), 3);
        let vals: Vec<i64> = r.samples().iter().map(|t| t.value).collect();
        assert_eq!(vals, vec![3, 4, 5]);
        assert!(r.wraps() >= 1);
    }

    #[test]
    fn roll_trims_the_front() {
        // A partial, non-wrapped window: push 5 into capacity 16, then trim two.
        let mut r = WindowRing::with_capacity(16);
        for v in 1..=5 {
            r.push(v);
        }
        r.roll(2);
        assert_eq!(r.len(), 3);
        let vals: Vec<i64> = r.samples().iter().map(|t| t.value).collect();
        assert_eq!(vals, vec![3, 4, 5]);
        // Pushing after the trim continues cleanly.
        r.push(6);
        let vals: Vec<i64> = r.samples().iter().map(|t| t.value).collect();
        assert_eq!(vals, vec![3, 4, 5, 6]);
    }

    #[test]
    fn roll_more_than_present_empties() {
        let mut r = WindowRing::with_capacity(16);
        for v in 1..=4 {
            r.push(v);
        }
        r.roll(10);
        assert_eq!(r.len(), 0);
        assert!(r.is_empty());
        r.push(9);
        assert_eq!(r.newest().unwrap().value, 9);
    }
}
