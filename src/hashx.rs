//! FNV-1a hashing and a 64-bit finalizer mix.
//!
//! Two subsystems need to turn a byte string into a well-spread integer: the
//! bloom filter that lets a segment skip a key it certainly does not hold, and
//! the block cache that keys decoded blocks by `(segment, offset)`. Both use the
//! Fowler–Noll–Vo variant 1a here — it is tiny, has no table, and mixes single
//! bytes well enough for a filter. For places that need two independent hashes
//! from one pass (double hashing in the bloom filter) the [`mix64`] finalizer
//! derives a second value from the first without a second walk over the bytes.

/// The 64-bit FNV offset basis.
const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
/// The 64-bit FNV prime.
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a over a byte slice.
#[inline]
pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = FNV_OFFSET;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// Continue an FNV-1a digest with more bytes — for hashing a key and a suffix
/// without joining them.
#[inline]
pub fn fnv1a_cont(seed: u64, bytes: &[u8]) -> u64 {
    let mut h = seed;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// A bit-avalanche finalizer (the SplitMix64 mixing constants). Turns a
/// low-entropy or sequential input into a well-scattered 64-bit value; used to
/// spin a second hash out of the first for double hashing.
#[inline]
pub fn mix64(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// The `(h1, h2)` pair a double-hashing filter needs: the FNV digest and a mixed
/// derivative of it. Guaranteeing `h2` is odd keeps the probe sequence from
/// collapsing onto a subset of buckets.
#[inline]
pub fn double_hash(bytes: &[u8]) -> (u64, u64) {
    let h1 = fnv1a(bytes);
    let h2 = mix64(h1) | 1;
    (h1, h2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv_known_value() {
        // FNV-1a/64 of the empty string is the offset basis.
        assert_eq!(fnv1a(b""), FNV_OFFSET);
        // Distinct inputs almost never collide here.
        assert_ne!(fnv1a(b"a"), fnv1a(b"b"));
    }

    #[test]
    fn cont_matches_whole() {
        let joined = fnv1a(b"abcdef");
        let split = fnv1a_cont(fnv1a(b"abc"), b"def");
        assert_eq!(joined, split);
    }

    #[test]
    fn mix_is_a_bijection_on_samples() {
        // Sequential inputs land far apart after mixing.
        let a = mix64(1);
        let b = mix64(2);
        assert_ne!(a, b);
        assert!(a.count_ones() > 8);
    }

    #[test]
    fn second_hash_is_odd() {
        let (_, h2) = double_hash(b"telemetry");
        assert_eq!(h2 & 1, 1);
    }
}
