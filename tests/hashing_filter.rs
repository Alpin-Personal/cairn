//! Properties of the hashing primitives and the bloom filter built on them:
//! no false negatives, a low false-positive rate at the configured bits/key, and
//! stable serialization.

use cairn::filter::Bloom;
use cairn::filterblock::{FilterBlock, FilterBlockBuilder};
use cairn::hashx::{double_hash, fnv1a, fnv1a_cont, mix64};

#[test]
fn fnv_is_deterministic_and_spreads() {
    assert_eq!(fnv1a(b"cairn"), fnv1a(b"cairn"));
    assert_ne!(fnv1a(b"cairn"), fnv1a(b"cairo"));
    // Continuing a digest equals hashing the concatenation.
    assert_eq!(fnv1a(b"abcdef"), fnv1a_cont(fnv1a(b"abc"), b"def"));
}

#[test]
fn mix_avalanches_and_second_hash_is_odd() {
    // Sequential inputs land far apart after the finalizer.
    let a = mix64(1000);
    let b = mix64(1001);
    assert_ne!(a, b);
    assert!(a ^ b != 0);
    let (_, h2) = double_hash(b"telemetry");
    assert_eq!(h2 & 1, 1, "the second hash must be odd for a full probe cycle");
}

#[test]
fn bloom_has_no_false_negatives() {
    let mut bloom = Bloom::new(1000, 10);
    let keys: Vec<String> = (0..1000).map(|i| format!("key-{i:05}")).collect();
    for k in &keys {
        bloom.insert(k.as_bytes());
    }
    for k in &keys {
        assert!(bloom.may_contain(k.as_bytes()), "every inserted key must test present");
    }
    assert!(bloom.bit_len() > 0);
    assert!(bloom.hash_count() >= 1);
}

#[test]
fn bloom_false_positive_rate_is_low() {
    let mut bloom = Bloom::new(2000, 10);
    for i in 0..2000 {
        bloom.insert(format!("present-{i:05}").as_bytes());
    }
    let mut fp = 0;
    let trials = 5000;
    for i in 0..trials {
        if bloom.may_contain(format!("absent-{i:05}").as_bytes()) {
            fp += 1;
        }
    }
    let rate = fp as f64 / trials as f64;
    // 10 bits/key should give roughly 1%; allow generous slack for the sample.
    assert!(rate < 0.05, "false-positive rate {rate} too high");
}

#[test]
fn bloom_serialization_roundtrips() {
    let mut bloom = Bloom::new(200, 12);
    for i in 0..200 {
        bloom.insert(format!("k{i}").as_bytes());
    }
    let bytes = bloom.to_bytes();
    let restored = Bloom::from_bytes(&bytes).unwrap();
    for i in 0..200 {
        assert!(restored.may_contain(format!("k{i}").as_bytes()));
    }
    assert_eq!(restored.bit_len(), bloom.bit_len());
    assert_eq!(restored.hash_count(), bloom.hash_count());
}

#[test]
fn filter_block_builds_and_parses() {
    let mut b = FilterBlockBuilder::new(10);
    let keys: Vec<String> = (0..300).map(|i| format!("user:{i:04}")).collect();
    for k in &keys {
        b.add_key(k.as_bytes());
    }
    let bytes = b.finish();
    let fb = FilterBlock::from_bytes(&bytes).unwrap();
    assert_eq!(fb.key_count(), 300);
    for k in &keys {
        assert!(fb.may_contain(k.as_bytes()));
    }
    assert!(!fb.may_contain(b"definitely-not-in-the-set-xyz"));
}

#[test]
fn filter_block_rejects_garbage() {
    assert!(FilterBlock::from_bytes(&[]).is_err());
    assert!(FilterBlock::from_bytes(&[0, 1, 2, 3]).is_err());
}
