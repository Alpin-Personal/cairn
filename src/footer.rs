//! The fixed-size trailer that closes an immutable segment.
//!
//! A segment is written front to back — data blocks first, then a filter block,
//! then an index block — so none of their offsets are known until the whole body
//! is laid down. The footer is the last thing written and the first thing read:
//! a fixed-width record at a known distance from the end of the file that points
//! back at the index and filter blocks and stamps the format version and magic.
//! Because it is fixed width, a reader can seek to `len - FOOTER_LEN`, validate
//! the magic, and follow the two [`BlockLoc`]s without scanning anything.

use crate::codec::{ByteReader, ByteWriter};
use crate::error::{Error, Result};
use crate::{FORMAT_VERSION, SEGMENT_MAGIC};

/// A pointer to a byte range inside a segment: where a block starts and how long
/// it is. Used by the footer to find the index and filter blocks, and by the
/// index block to find each data block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct BlockLoc {
    pub offset: u64,
    pub len: u32,
}

impl BlockLoc {
    pub fn new(offset: u64, len: u32) -> BlockLoc {
        BlockLoc { offset, len }
    }

    pub fn encode_into(&self, w: &mut ByteWriter) {
        w.u64(self.offset);
        w.u32(self.len);
    }

    pub fn decode(r: &mut ByteReader) -> Result<BlockLoc> {
        let offset = r.u64()?;
        let len = r.u32()?;
        Ok(BlockLoc { offset, len })
    }

    /// The end offset of the range, saturating so a corrupt handle cannot wrap.
    pub fn end(&self) -> u64 {
        self.offset.saturating_add(self.len as u64)
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Borrow the bytes this handle points at within a whole-segment buffer,
    /// checking the range fits.
    pub fn slice<'a>(&self, segment: &'a [u8]) -> Result<&'a [u8]> {
        let start = self.offset as usize;
        let end = self.end() as usize;
        if end > segment.len() || start > end {
            return Err(Error::corrupt("block handle points outside the segment"));
        }
        Ok(&segment[start..end])
    }
}

/// The size a [`BlockLoc`] occupies on disk.
pub const HANDLE_LEN: usize = 12;

/// The fixed footer size: three handles, the format version, and the magic.
pub const FOOTER_LEN: usize = HANDLE_LEN * 3 + 4 + SEGMENT_MAGIC.len();

/// The parsed segment trailer. It points at the index block (key range → data
/// block), the filter block (a bloom over the keys), and the props block (the
/// segment's id, smallest/largest key and entry count).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trailer {
    pub index: BlockLoc,
    pub filter: BlockLoc,
    pub props: BlockLoc,
    pub format_version: u32,
}

impl Trailer {
    pub fn new(index: BlockLoc, filter: BlockLoc, props: BlockLoc) -> Trailer {
        Trailer { index, filter, props, format_version: FORMAT_VERSION }
    }

    /// Serialize the footer to exactly [`FOOTER_LEN`] bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = ByteWriter::with_capacity(FOOTER_LEN);
        self.index.encode_into(&mut w);
        self.filter.encode_into(&mut w);
        self.props.encode_into(&mut w);
        w.u32(self.format_version);
        w.raw(&SEGMENT_MAGIC);
        debug_assert_eq!(w.len(), FOOTER_LEN);
        w.into_vec()
    }

    /// Parse a footer from the tail of a segment buffer.
    pub fn decode(segment: &[u8]) -> Result<Trailer> {
        if segment.len() < FOOTER_LEN {
            return Err(Error::corrupt("segment shorter than its footer"));
        }
        let tail = &segment[segment.len() - FOOTER_LEN..];
        let mut r = ByteReader::new(tail);
        let index = BlockLoc::decode(&mut r)?;
        let filter = BlockLoc::decode(&mut r)?;
        let props = BlockLoc::decode(&mut r)?;
        let format_version = r.u32()?;
        let magic = r.take(SEGMENT_MAGIC.len())?;
        if magic != SEGMENT_MAGIC {
            return Err(Error::BadMagic);
        }
        if format_version != FORMAT_VERSION {
            return Err(Error::corrupt("segment written by an incompatible format version"));
        }
        Ok(Trailer { index, filter, props, format_version })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn footer_roundtrip() {
        let f = Trailer::new(
            BlockLoc::new(1000, 40),
            BlockLoc::new(1040, 16),
            BlockLoc::new(1056, 24),
        );
        let bytes = f.encode();
        assert_eq!(bytes.len(), FOOTER_LEN);
        // Emulate a segment: some body then the footer at the end.
        let mut seg = vec![0u8; 1080];
        seg.extend_from_slice(&bytes);
        assert_eq!(Trailer::decode(&seg).unwrap(), f);
    }

    #[test]
    fn bad_magic_is_rejected() {
        let f = Trailer::new(BlockLoc::new(0, 0), BlockLoc::new(0, 0), BlockLoc::new(0, 0));
        let mut bytes = f.encode();
        let n = bytes.len();
        bytes[n - 1] ^= 0xff;
        assert_eq!(Trailer::decode(&bytes), Err(Error::BadMagic));
    }

    #[test]
    fn handle_slice_bounds() {
        let seg = vec![7u8; 64];
        assert_eq!(BlockLoc::new(0, 8).slice(&seg).unwrap().len(), 8);
        assert!(BlockLoc::new(60, 8).slice(&seg).is_err());
    }
}
