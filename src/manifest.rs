//! The manifest: an append-only edit log describing the live segment set.
//!
//! The store's durable metadata is not "here is the current segment list" but
//! "here is the sequence of changes that produced it". Each flush appends an
//! *add-segment* edit, each compaction appends *remove* edits for its inputs and
//! an *add* for its output, and the next stamp and segment id are recorded so an
//! open can resume numbering without scanning the data. Replaying the log from
//! the start reconstructs the live set. This is `cairn`'s own layout — a tagged
//! edit stream over the shared codec — not any other engine's version format.
//!
//! Like the WAL, replay tolerates a torn tail: a half-written final edit is the
//! boundary of what was durable, not corruption, so [`replay`] stops there and
//! returns the state it rebuilt.

use crate::codec::{ByteReader, ByteWriter};
use crate::error::{Error, Result};
use crate::internalkey::Stamp;
use crate::{FORMAT_VERSION, MANIFEST_MAGIC};
use std::collections::BTreeMap;

/// The metadata the manifest keeps about one live segment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentMeta {
    pub id: u64,
    pub size: u64,
    pub smallest: Vec<u8>,
    pub largest: Vec<u8>,
}

/// One change to the live set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    AddSegment(SegmentMeta),
    RemoveSegment(u64),
    SetNextStamp(Stamp),
    SetNextSegmentId(u64),
}

const TAG_ADD: u8 = 1;
const TAG_REMOVE: u8 = 2;
const TAG_NEXT_STAMP: u8 = 3;
const TAG_NEXT_SEGMENT: u8 = 4;

/// The reconstructed state after replaying a manifest.
#[derive(Clone, Debug, Default)]
pub struct ManifestState {
    /// Live segments by id (ordered for a stable dump).
    pub segments: BTreeMap<u64, SegmentMeta>,
    pub next_stamp: Stamp,
    pub next_segment_id: u64,
    /// Number of edits applied before any torn tail.
    pub edits_applied: usize,
}

impl ManifestState {
    pub fn apply(&mut self, edit: &Edit) {
        match edit {
            Edit::AddSegment(m) => {
                self.segments.insert(m.id, m.clone());
            }
            Edit::RemoveSegment(id) => {
                self.segments.remove(id);
            }
            Edit::SetNextStamp(s) => self.next_stamp = self.next_stamp.max(*s),
            Edit::SetNextSegmentId(id) => self.next_segment_id = self.next_segment_id.max(*id),
        }
        self.edits_applied += 1;
    }

    pub fn live_ids(&self) -> Vec<u64> {
        self.segments.keys().copied().collect()
    }
}

/// Accumulates manifest edits into a byte log with a header.
pub struct ManifestWriter {
    buf: ByteWriter,
    edits: usize,
}

impl Default for ManifestWriter {
    fn default() -> ManifestWriter {
        ManifestWriter::new()
    }
}

impl ManifestWriter {
    pub fn new() -> ManifestWriter {
        let mut buf = ByteWriter::new();
        buf.raw(&MANIFEST_MAGIC);
        buf.u32(FORMAT_VERSION);
        ManifestWriter { buf, edits: 0 }
    }

    pub fn append(&mut self, edit: &Edit) {
        match edit {
            Edit::AddSegment(m) => {
                self.buf.u8(TAG_ADD);
                self.buf.u64(m.id);
                self.buf.u64(m.size);
                self.buf.blob(&m.smallest);
                self.buf.blob(&m.largest);
            }
            Edit::RemoveSegment(id) => {
                self.buf.u8(TAG_REMOVE);
                self.buf.u64(*id);
            }
            Edit::SetNextStamp(s) => {
                self.buf.u8(TAG_NEXT_STAMP);
                self.buf.u64(*s);
            }
            Edit::SetNextSegmentId(id) => {
                self.buf.u8(TAG_NEXT_SEGMENT);
                self.buf.u64(*id);
            }
        }
        self.edits += 1;
    }

    pub fn append_all(&mut self, edits: &[Edit]) {
        for e in edits {
            self.append(e);
        }
    }

    pub fn edit_count(&self) -> usize {
        self.edits
    }

    pub fn bytes(&self) -> &[u8] {
        self.buf.as_slice()
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf.into_vec()
    }
}

/// Read one edit from a reader, or an error at a torn/invalid boundary.
fn decode_edit(r: &mut ByteReader) -> Result<Edit> {
    let tag = r.u8()?;
    match tag {
        TAG_ADD => {
            let id = r.u64()?;
            let size = r.u64()?;
            let smallest = r.blob()?.to_vec();
            let largest = r.blob()?.to_vec();
            Ok(Edit::AddSegment(SegmentMeta { id, size, smallest, largest }))
        }
        TAG_REMOVE => Ok(Edit::RemoveSegment(r.u64()?)),
        TAG_NEXT_STAMP => Ok(Edit::SetNextStamp(r.u64()?)),
        TAG_NEXT_SEGMENT => Ok(Edit::SetNextSegmentId(r.u64()?)),
        other => Err(Error::corrupt(format!("unknown manifest edit tag {other}"))),
    }
}

/// Replay a manifest, rebuilding the live set. A bad header is a hard error; an
/// undecodable trailing edit ends the replay cleanly.
pub fn replay(bytes: &[u8]) -> Result<ManifestState> {
    let mut r = ByteReader::new(bytes);
    let magic = r.take(MANIFEST_MAGIC.len())?;
    if magic != MANIFEST_MAGIC {
        return Err(Error::BadMagic);
    }
    let version = r.u32()?;
    if version != FORMAT_VERSION {
        return Err(Error::corrupt("manifest written by an incompatible format version"));
    }
    let mut state = ManifestState::default();
    while !r.is_empty() {
        match decode_edit(&mut r) {
            Ok(edit) => state.apply(&edit),
            Err(_) => break, // torn or invalid tail
        }
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(id: u64) -> SegmentMeta {
        SegmentMeta { id, size: id * 100, smallest: format!("s{id}").into_bytes(), largest: format!("l{id}").into_bytes() }
    }

    #[test]
    fn replay_rebuilds_live_set() {
        let mut w = ManifestWriter::new();
        w.append(&Edit::AddSegment(meta(1)));
        w.append(&Edit::AddSegment(meta(2)));
        w.append(&Edit::AddSegment(meta(3)));
        w.append(&Edit::RemoveSegment(2));
        w.append(&Edit::SetNextStamp(50));
        w.append(&Edit::SetNextSegmentId(4));
        let state = replay(&w.into_bytes()).unwrap();
        assert_eq!(state.live_ids(), vec![1, 3]);
        assert_eq!(state.next_stamp, 50);
        assert_eq!(state.next_segment_id, 4);
        assert_eq!(state.segments[&1], meta(1));
    }

    #[test]
    fn torn_tail_keeps_earlier_edits() {
        let mut w = ManifestWriter::new();
        w.append(&Edit::AddSegment(meta(1)));
        w.append(&Edit::AddSegment(meta(2)));
        let mut bytes = w.into_bytes();
        bytes.truncate(bytes.len() - 3);
        let state = replay(&bytes).unwrap();
        assert!(state.segments.contains_key(&1));
    }

    #[test]
    fn bad_magic_is_error() {
        assert_eq!(replay(&[0u8; 12]).unwrap_err(), Error::BadMagic);
    }

    #[test]
    fn arbitrary_bytes_after_header_do_not_panic() {
        let mut w = ManifestWriter::new();
        let mut bytes = w.bytes().to_vec();
        bytes.extend_from_slice(&[0xff; 20]);
        let _ = replay(&bytes);
        w.append(&Edit::AddSegment(meta(9)));
        let _ = w;
    }
}
