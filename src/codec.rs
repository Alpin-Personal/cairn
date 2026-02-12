//! Little-endian byte cursors with bounds-checked reads.
//!
//! Everything `cairn` writes to a segment, a log frame or the manifest goes
//! through a [`ByteWriter`], and everything it reads back through a
//! [`ByteReader`]. Centralizing the raw integer encoding here means exactly one
//! place decides byte order and length framing, and — importantly for the fuzz
//! targets — exactly one place enforces that a declared length never runs past
//! the end of the input. A [`ByteReader`] never panics on malformed bytes; it
//! returns [`Error::ShortRead`] and lets the caller decide whether that is a
//! torn tail or hard corruption.
//!
//! Fixed-width integers are little-endian. Length-prefixed byte strings use a
//! `u32` length so a single blob is capped at 4 GiB, which is far above any key
//! or value the framing above allows.

use crate::error::{Error, Result};

/// Appends encoded values to an owned byte buffer.
#[derive(Default)]
pub struct ByteWriter {
    buf: Vec<u8>,
}

impl ByteWriter {
    pub fn new() -> ByteWriter {
        ByteWriter { buf: Vec::new() }
    }

    pub fn with_capacity(cap: usize) -> ByteWriter {
        ByteWriter { buf: Vec::with_capacity(cap) }
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    /// Write raw bytes with no length prefix (the caller frames them).
    pub fn raw(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Write a length-prefixed byte string: a `u32` length then the bytes.
    pub fn blob(&mut self, bytes: &[u8]) {
        self.u32(bytes.len() as u32);
        self.buf.extend_from_slice(bytes);
    }

    /// Overwrite four bytes at `at` with `v` — used to back-patch a length or a
    /// block pointer once the region it refers to has been written.
    pub fn patch_u32(&mut self, at: usize, v: u32) {
        self.buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// The current end offset, so a caller can remember where to `patch_u32`.
    pub fn mark(&self) -> usize {
        self.buf.len()
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.buf
    }
}

/// A forward-only cursor over a borrowed byte slice.
pub struct ByteReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    pub fn new(buf: &'a [u8]) -> ByteReader<'a> {
        ByteReader { buf, pos: 0 }
    }

    /// A reader positioned partway into a buffer, for callers that framed a
    /// header themselves and want to hand the body off.
    pub fn at(buf: &'a [u8], pos: usize) -> ByteReader<'a> {
        ByteReader { buf, pos: pos.min(buf.len()) }
    }

    pub fn position(&self) -> usize {
        self.pos
    }

    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    pub fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }

    /// Borrow the next `n` bytes without copying, advancing the cursor.
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).ok_or(Error::ShortRead)?;
        if end > self.buf.len() {
            return Err(Error::ShortRead);
        }
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    pub fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn u64(&mut self) -> Result<u64> {
        let b = self.take(8)?;
        let mut arr = [0u8; 8];
        arr.copy_from_slice(b);
        Ok(u64::from_le_bytes(arr))
    }

    pub fn i64(&mut self) -> Result<i64> {
        Ok(self.u64()? as i64)
    }

    /// Read a length-prefixed byte string written by [`ByteWriter::blob`].
    pub fn blob(&mut self) -> Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }

    /// Skip `n` bytes; errors if that would run off the end.
    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_scalars() {
        let mut w = ByteWriter::new();
        w.u8(0x1f);
        w.u16(0x2233);
        w.u32(0xdead_beef);
        w.u64(0x0102_0304_0506_0708);
        w.i64(-5);
        let bytes = w.into_vec();
        let mut r = ByteReader::new(&bytes);
        assert_eq!(r.u8().unwrap(), 0x1f);
        assert_eq!(r.u16().unwrap(), 0x2233);
        assert_eq!(r.u32().unwrap(), 0xdead_beef);
        assert_eq!(r.u64().unwrap(), 0x0102_0304_0506_0708);
        assert_eq!(r.i64().unwrap(), -5);
        assert!(r.is_empty());
    }

    #[test]
    fn blob_roundtrip() {
        let mut w = ByteWriter::new();
        w.blob(b"hello");
        w.blob(b"");
        let bytes = w.into_vec();
        let mut r = ByteReader::new(&bytes);
        assert_eq!(r.blob().unwrap(), b"hello");
        assert_eq!(r.blob().unwrap(), b"");
    }

    #[test]
    fn short_read_never_panics() {
        let bytes = [1u8, 2, 3];
        let mut r = ByteReader::new(&bytes);
        assert_eq!(r.u32(), Err(Error::ShortRead));
        // A blob whose length claims more than is present is a clean error.
        let mut r2 = ByteReader::new(&[0xff, 0xff, 0xff, 0xff, 0x00]);
        assert_eq!(r2.blob(), Err(Error::ShortRead));
    }

    #[test]
    fn patch_back_reference() {
        let mut w = ByteWriter::new();
        let at = w.mark();
        w.u32(0); // placeholder
        w.raw(b"body");
        w.patch_u32(at, 4);
        let bytes = w.into_vec();
        let mut r = ByteReader::new(&bytes);
        assert_eq!(r.u32().unwrap(), 4);
        assert_eq!(r.take(4).unwrap(), b"body");
    }
}
