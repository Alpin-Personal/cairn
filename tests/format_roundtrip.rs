//! End-to-end round-trips and malformed-input robustness for the on-format
//! codec: varints, checksums, record frames, data blocks, and whole segments.
//!
//! These drive the same decoders the fuzz targets hit, but with structured,
//! asserted inputs — so they pin the happy path while the fuzzers cover the
//! adversarial one. The property throughout: a value written round-trips exactly,
//! and a corrupted or truncated buffer is a clean `Err`, never a panic.

use cairn::block::{Block, BlockIter};
use cairn::blockbuilder::BlockBuilder;
use cairn::checksum::{crc32, crc32_pair, Crc32};
use cairn::codec::{ByteReader, ByteWriter};
use cairn::error::Error;
use cairn::footer::{BlockLoc, Trailer};
use cairn::internalkey::{compare_encoded, user_key_of, StampedKey};
use cairn::key::Key;
use cairn::record::{decode_record, encode_to_vec, Record};
use cairn::segment::{Segment, SegmentBuilder};
use cairn::value::{RecordKind, Value};
use cairn::varint::{encode_uvarint, read_uvarint};

fn ikey(k: &str, stamp: u64, kind: RecordKind) -> Vec<u8> {
    StampedKey::new(Key::from(k), stamp, kind).encode()
}

#[test]
fn varint_boundaries_roundtrip() {
    for v in [0u64, 1, 127, 128, 300, 16_383, 16_384, 1 << 32, u64::MAX] {
        let bytes = encode_uvarint(v);
        let mut r = ByteReader::new(&bytes);
        assert_eq!(read_uvarint(&mut r).unwrap(), v);
        assert!(r.is_empty());
    }
}

#[test]
fn checksum_detects_single_bit_flips() {
    let data = b"the storage engine checksums every frame";
    let base = crc32(data);
    for i in 0..data.len() {
        let mut m = data.to_vec();
        m[i] ^= 1;
        assert_ne!(crc32(&m), base, "a flip at byte {i} must change the crc");
    }
    // Incremental and split matches one-shot.
    let mut c = Crc32::new();
    c.update(&data[..10]);
    c.update(&data[10..]);
    assert_eq!(c.finish(), base);
    assert_eq!(crc32_pair(&data[..10], &data[10..]), base);
}

#[test]
fn record_frames_roundtrip_and_chain() {
    let mut w = ByteWriter::new();
    let recs = vec![
        Record::new(1, Key::from("alpha"), Value::put("one")),
        Record::new(2, Key::from("beta"), Value::Delete),
        Record::new(3, Key::from("gamma"), Value::merge("+7")),
    ];
    for r in &recs {
        cairn::record::encode_record(&mut w, r).unwrap();
    }
    let bytes = w.into_vec();
    let mut r = ByteReader::new(&bytes);
    for expect in &recs {
        assert_eq!(&decode_record(&mut r).unwrap(), expect);
    }
    assert!(r.is_empty());
}

#[test]
fn record_checksum_failure_is_reported() {
    let mut bytes = encode_to_vec(&Record::new(9, Key::from("k"), Value::put("v"))).unwrap();
    let n = bytes.len();
    bytes[n - 1] ^= 0xff;
    let mut r = ByteReader::new(&bytes);
    assert_eq!(decode_record(&mut r), Err(Error::BadChecksum { kind: "record" }));
}

#[test]
fn block_roundtrip_across_anchors() {
    let mut b = BlockBuilder::new();
    let mut expect = vec![];
    for i in 0..80 {
        let ik = ikey(&format!("row{i:04}"), 1, RecordKind::Put);
        let v = format!("value-{i}");
        b.add(&ik, v.as_bytes());
        expect.push((ik, v));
    }
    let blk = Block::from_bytes(b.finish()).unwrap();
    assert_eq!(blk.count().unwrap(), 80);
    // Forward iteration matches, and resolve-by-index matches the walk.
    let mut it = BlockIter::new(&blk);
    it.seek_to_first().unwrap();
    let mut idx = 0;
    while it.valid() {
        assert_eq!(it.key(), expect[idx].0.as_slice());
        assert_eq!(it.value(), expect[idx].1.as_bytes());
        let e = blk.resolve(idx).unwrap();
        assert_eq!(e.key, expect[idx].0);
        it.advance().unwrap();
        idx += 1;
    }
    assert_eq!(idx, 80);
}

#[test]
fn block_seek_finds_lower_bound() {
    let mut b = BlockBuilder::new();
    for i in (0..60).step_by(2) {
        b.add(&ikey(&format!("k{i:03}"), 1, RecordKind::Put), b"v");
    }
    let blk = Block::from_bytes(b.finish()).unwrap();
    // Seeking an absent key lands on the next present key.
    let target = ikey("k011", 1, RecordKind::Put);
    let idx = blk.seek_index(&target).unwrap().unwrap();
    assert_eq!(user_key_of(&blk.resolve(idx).unwrap().key), b"k012");
}

#[test]
fn segment_reads_across_many_blocks() {
    let mut b = SegmentBuilder::new(42, 96);
    for i in 0..400 {
        b.add(&ikey(&format!("key{i:05}"), 1, RecordKind::Put), format!("v{i}").as_bytes());
    }
    let seg = Segment::from_bytes(42, b.finish()).unwrap();
    assert_eq!(seg.id(), 42);
    assert_eq!(seg.entry_count(), 400);
    assert!(seg.block_handles().unwrap().len() > 4);
    for i in [0usize, 1, 199, 200, 399] {
        assert_eq!(
            seg.get(format!("key{i:05}").as_bytes(), 9).unwrap(),
            Some(Value::Put(format!("v{i}").into_bytes()))
        );
    }
    assert_eq!(seg.get(b"key99999", 9).unwrap(), None);
}

#[test]
fn footer_and_handle_bounds() {
    let f = Trailer::new(BlockLoc::new(10, 4), BlockLoc::new(14, 0), BlockLoc::new(14, 8));
    let mut seg = vec![0u8; 64];
    seg.extend_from_slice(&f.encode());
    assert_eq!(Trailer::decode(&seg).unwrap(), f);
    // A handle that runs past the buffer is rejected rather than panicking.
    assert!(BlockLoc::new(60, 100).slice(&seg).is_err());
}

#[test]
fn malformed_inputs_never_panic() {
    // A spread of adversarial byte strings through every decoder.
    for len in 0..64usize {
        let junk: Vec<u8> = (0..len as u8).map(|i| i.wrapping_mul(53).wrapping_add(17)).collect();
        let _ = decode_record(&mut ByteReader::new(&junk));
        let _ = Block::from_bytes(junk.clone());
        let _ = Segment::from_bytes(1, junk.clone());
        let mut r = ByteReader::new(&junk);
        let _ = read_uvarint(&mut r);
    }
}

#[test]
fn internal_key_ordering_is_newest_first() {
    let older = ikey("k", 3, RecordKind::Put);
    let newer = ikey("k", 8, RecordKind::Put);
    assert_eq!(compare_encoded(&newer, &older), std::cmp::Ordering::Less);
    // Different user keys order by user bytes.
    let a = ikey("a", 100, RecordKind::Put);
    let b = ikey("b", 1, RecordKind::Put);
    assert_eq!(compare_encoded(&a, &b), std::cmp::Ordering::Less);
}
