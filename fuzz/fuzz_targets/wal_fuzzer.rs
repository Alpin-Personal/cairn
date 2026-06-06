#![no_main]
//! Fuzz write-ahead-log recovery with arbitrary bytes.
//!
//! Open-time recovery replays a WAL byte log that may have been torn by a crash
//! or, here, is outright hostile. Replay must validate the header, checksum every
//! frame, stop cleanly at the first undecodable frame (the torn tail), and never
//! panic or over-allocate. The reconstructed memtable is exercised with a read to
//! make sure a recovered structure is well-formed.

use libfuzzer_sys::fuzz_target;

use cairn::recover::recover_wal;

fuzz_target!(|data: &[u8]| {
    if let Ok(rec) = recover_wal(data) {
        // Touch the rebuilt memtable so recovery output is actually used.
        let _ = std::hint::black_box(rec.records);
        let _ = std::hint::black_box(rec.mem.get(b"probe", rec.next_stamp));
    }
});
