#!/bin/bash -eu
# ClusterFuzzLite / OSS-Fuzz build script (Rust / cargo-fuzz).
#
# The base-builder-rust image ships the nightly toolchain and injects the
# sanitizer + coverage flags, so all we do here is ask cargo-fuzz to build the
# targets in release mode and copy each resulting binary into $OUT.
#
# Locate the crate root by looking for the directory that actually holds the
# workspace manifest and the fuzz crate, rather than assuming a fixed layout
# relative to this script: depending on how the sources are unpacked this file
# may run from the crate root itself or from a subdirectory.
script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

root=""
for cand in "$script_dir" "$script_dir/.." "${SRC:-/src}/cairn" "${SRC:-/src}/repo" "$PWD"; do
  if [ -f "$cand/Cargo.toml" ] && [ -d "$cand/fuzz" ]; then
    root="$(cd "$cand" && pwd)"
    break
  fi
done
if [ -z "$root" ]; then
  echo "build.sh: could not locate the cairn crate root (Cargo.toml + fuzz/)" >&2
  exit 1
fi
cd "$root"

cargo fuzz build -O

FUZZ_RELEASE="$root/fuzz/target/x86_64-unknown-linux-gnu/release"
for target in record_fuzzer wal_fuzzer store_fuzzer window_fuzzer scan_fuzzer; do
  cp "$FUZZ_RELEASE/$target" "$OUT/"
done
