#!/bin/bash -eu
# ClusterFuzzLite / OSS-Fuzz build script (Rust / cargo-fuzz).
#
# The base-builder-rust image ships the nightly toolchain and injects the
# sanitizer + coverage flags, so all we do here is ask cargo-fuzz to build the
# targets in release mode and copy each resulting binary into $OUT. Resolve the
# crate root from this script's own location so the build works wherever the
# sources are unpacked.
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

cargo fuzz build -O

FUZZ_RELEASE="$root/fuzz/target/x86_64-unknown-linux-gnu/release"
for target in record_fuzzer wal_fuzzer store_fuzzer window_fuzzer scan_fuzzer; do
  cp "$FUZZ_RELEASE/$target" "$OUT/"
done
