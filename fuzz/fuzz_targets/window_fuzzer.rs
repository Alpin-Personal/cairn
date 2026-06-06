#![no_main]
//! Drive the telemetry ring with a push/roll stream.
//!
//! Each input byte is one operation on a fixed-capacity `WindowRing`: a high bit
//! clear pushes a sample, a high bit set rolls (slides) the window by the low
//! seven bits. The capacity is fixed and nothing here recurses, so there is no
//! allocation growth or stack depth tied to the input — the property is pure
//! memory safety of the ring's index arithmetic under arbitrary push/roll
//! interleavings.

use libfuzzer_sys::fuzz_target;

use cairn::ring::WindowRing;

fuzz_target!(|data: &[u8]| {
    let mut ring = WindowRing::with_capacity(16);
    for &b in data {
        if b & 0x80 == 0 {
            ring.push((b & 0x7f) as i64);
        } else {
            std::hint::black_box(ring.roll((b & 0x7f) as usize));
        }
    }
    let _ = std::hint::black_box(ring.sum());
});
