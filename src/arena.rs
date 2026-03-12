//! A bump/chunk allocator for the memtable's value bytes.
//!
//! While a memtable is open it accumulates the payloads of every buffered write.
//! Handing each one to the global allocator would scatter thousands of tiny
//! heap blocks; instead the memtable copies them into an [`Arena`], which bumps a
//! cursor through a fixed-size chunk and only asks the allocator for a whole new
//! chunk when the current one fills. A value larger than a chunk gets a chunk of
//! its own.
//!
//! An allocation is identified by a [`Span`] — a `(chunk, offset, len)` triple —
//! not a pointer, so the arena is free to keep its chunks in a `Vec` that may
//! reallocate as it grows: the spans stay valid because they name a chunk index,
//! and the chunk buffers themselves are never moved once allocated. That keeps
//! the whole structure safe while still giving allocation-free bulk storage.

/// The size of a fresh chunk. A value bigger than this is given its own
/// exactly-sized chunk.
const CHUNK_SIZE: usize = 4096;

/// A handle to bytes stored in an [`Arena`]: which chunk, where in it, how long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    chunk: u32,
    offset: u32,
    len: u32,
}

impl Span {
    /// The empty span, used for a tombstone's absent payload.
    pub const EMPTY: Span = Span { chunk: 0, offset: 0, len: 0 };

    pub fn len(&self) -> usize {
        self.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// A growing collection of byte chunks that hands out [`Span`]s.
pub struct Arena {
    chunks: Vec<Vec<u8>>,
    /// The write cursor within the last chunk.
    cursor: usize,
    /// Running total of bytes actually stored, for size accounting.
    used: usize,
}

impl Default for Arena {
    fn default() -> Arena {
        Arena::new()
    }
}

impl Arena {
    pub fn new() -> Arena {
        Arena { chunks: Vec::new(), cursor: 0, used: 0 }
    }

    /// Total payload bytes copied in so far (not counting chunk slack).
    pub fn used(&self) -> usize {
        self.used
    }

    /// Bytes actually allocated across all chunks, slack included.
    pub fn reserved(&self) -> usize {
        self.chunks.iter().map(|c| c.len()).sum()
    }

    /// Copy `bytes` into the arena and return a span naming the copy. An empty
    /// input returns [`Span::EMPTY`] without touching a chunk.
    pub fn alloc(&mut self, bytes: &[u8]) -> Span {
        let len = bytes.len();
        if len == 0 {
            return Span::EMPTY;
        }
        self.used += len;
        // Start a new chunk when the value would not fit the current one. A value
        // larger than a whole chunk gets a bespoke chunk sized to it.
        let need_new = match self.chunks.last() {
            None => true,
            Some(last) => self.cursor + len > last.len(),
        };
        if need_new {
            let size = len.max(CHUNK_SIZE);
            self.chunks.push(vec![0u8; size]);
            self.cursor = 0;
        }
        let chunk_idx = self.chunks.len() - 1;
        let chunk = self.chunks.last_mut().unwrap();
        let off = self.cursor;
        chunk[off..off + len].copy_from_slice(bytes);
        self.cursor += len;
        Span { chunk: chunk_idx as u32, offset: off as u32, len: len as u32 }
    }

    /// Borrow the bytes a span names.
    pub fn bytes(&self, span: Span) -> &[u8] {
        if span.is_empty() {
            return &[];
        }
        let chunk = &self.chunks[span.chunk as usize];
        let off = span.offset as usize;
        &chunk[off..off + span.len as usize]
    }

    /// Number of chunks allocated, exposed for the stats dump.
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_small() {
        let mut a = Arena::new();
        let s1 = a.alloc(b"hello");
        let s2 = a.alloc(b"world!");
        assert_eq!(a.bytes(s1), b"hello");
        assert_eq!(a.bytes(s2), b"world!");
        assert_eq!(a.used(), 11);
    }

    #[test]
    fn empty_is_free() {
        let mut a = Arena::new();
        let s = a.alloc(b"");
        assert!(s.is_empty());
        assert_eq!(a.bytes(s), b"");
        assert_eq!(a.chunk_count(), 0);
    }

    #[test]
    fn spans_survive_many_chunks() {
        let mut a = Arena::new();
        let mut spans = Vec::new();
        for i in 0..1000u32 {
            let payload = format!("value-{i:06}");
            spans.push((a.alloc(payload.as_bytes()), payload));
        }
        // Every earlier span still reads back correctly after many new chunks.
        for (s, expect) in &spans {
            assert_eq!(a.bytes(*s), expect.as_bytes());
        }
        assert!(a.chunk_count() > 1);
    }

    #[test]
    fn oversize_value_gets_its_own_chunk() {
        let mut a = Arena::new();
        let big = vec![7u8; CHUNK_SIZE * 2 + 5];
        let s = a.alloc(&big);
        assert_eq!(a.bytes(s).len(), big.len());
        assert_eq!(a.bytes(s), &big[..]);
    }
}
