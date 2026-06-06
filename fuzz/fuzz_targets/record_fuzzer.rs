#![no_main]
//! Fuzz the on-format decoders with arbitrary bytes.
//!
//! Every structure a segment is made of — a record frame, a data block, a whole
//! segment — is parsed straight off untrusted input, so the property here is that
//! none of them ever panics, over-allocates or reads out of bounds on garbage.
//! A malformed input must come back as `Err`, never a crash.

use libfuzzer_sys::fuzz_target;

use cairn::block::Block;
use cairn::codec::ByteReader;
use cairn::record::decode_record;
use cairn::segment::Segment;

fuzz_target!(|data: &[u8]| {
    // As a single record frame.
    let mut r = ByteReader::new(data);
    let _ = decode_record(&mut r);

    // As a packed data block.
    let _ = Block::from_bytes(data.to_vec());

    // As a whole segment (footer + index + props).
    let _ = Segment::from_bytes(1, data.to_vec());
});
