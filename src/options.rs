//! Tunable knobs for a store, with defaults sized for a small embedded workload.
//!
//! Everything the engine sizes itself against lives here: how large the memtable
//! may grow before it flushes, how big a data block should be, how many decoded
//! blocks the cache holds, and the telemetry window span. The defaults are
//! deliberately modest — this is an in-process store meant to be read and
//! understood, not a server — but each is exposed so a test or the CLI can push
//! the engine into the regimes (many small blocks, a tight cache) that only show
//! up under pressure.

/// Configuration for opening a [`crate::store::Store`].
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Bytes a memtable may accumulate before it is sealed and flushed.
    pub memtable_budget: usize,
    /// Target size of a data block; the segment writer seals a block once it
    /// grows past this.
    pub block_size: usize,
    /// Number of decoded data blocks the block cache keeps resident.
    pub cache_capacity: usize,
    /// Compaction fires once the live segment count reaches this many.
    pub compaction_trigger: usize,
    /// Bits per key budget for a segment's bloom filter.
    pub filter_bits_per_key: usize,
    /// Default span (in timestamp units) of the telemetry window.
    pub window_span: u64,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            memtable_budget: 1 << 20, // 1 MiB
            block_size: 4096,
            cache_capacity: 64,
            compaction_trigger: 4,
            filter_bits_per_key: 11,
            window_span: 60_000,
        }
    }
}

impl Options {
    /// The default options.
    pub fn new() -> Options {
        Options::default()
    }

    /// A builder-style override for the memtable budget.
    pub fn with_memtable_budget(mut self, bytes: usize) -> Options {
        self.memtable_budget = bytes.max(64);
        self
    }

    pub fn with_block_size(mut self, bytes: usize) -> Options {
        self.block_size = bytes.max(64);
        self
    }

    pub fn with_cache_capacity(mut self, blocks: usize) -> Options {
        self.cache_capacity = blocks.max(1);
        self
    }

    pub fn with_compaction_trigger(mut self, segments: usize) -> Options {
        self.compaction_trigger = segments.max(2);
        self
    }

    pub fn with_window_span(mut self, span: u64) -> Options {
        self.window_span = span.max(1);
        self
    }

    /// A configuration tuned for tests: tiny budgets so a handful of writes flush
    /// and span multiple blocks without needing megabytes of data.
    pub fn small() -> Options {
        Options {
            memtable_budget: 512,
            block_size: 128,
            cache_capacity: 4,
            compaction_trigger: 3,
            filter_bits_per_key: 11,
            window_span: 1_000,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_sane() {
        let o = Options::default();
        assert!(o.memtable_budget >= o.block_size);
        assert!(o.cache_capacity >= 1);
    }

    #[test]
    fn builder_overrides_and_clamps() {
        let o = Options::new().with_block_size(0).with_cache_capacity(0);
        assert_eq!(o.block_size, 64);
        assert_eq!(o.cache_capacity, 1);
    }

    #[test]
    fn small_profile_is_tiny() {
        let o = Options::small();
        assert!(o.block_size <= 128);
        assert!(o.cache_capacity <= 8);
    }
}
