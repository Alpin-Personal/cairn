//! The human-readable formatters and the hex dumper — the output the CLI's
//! `inspect`, `stats` and `window` commands rely on.

use cairn::hexdump::{hexdump, hexdump_from, to_hex};
use cairn::internalkey::StampedKey;
use cairn::key::Key;
use cairn::manifest::{Edit, ManifestWriter, SegmentMeta};
use cairn::pretty::{bar, manifest_summary, render_key, segment_summary, stats_summary, window_summary};
use cairn::segment::{Segment, SegmentBuilder};
use cairn::value::RecordKind;
use cairn::window::SlidingWindow;
use cairn::Store;

fn a_segment(id: u64) -> Segment {
    let mut b = SegmentBuilder::new(id, 128);
    for i in 0..12 {
        let ik = StampedKey::new(Key::from(format!("row{i:02}").as_str()), 1, RecordKind::Put).encode();
        b.add(&ik, format!("v{i}").as_bytes());
    }
    Segment::from_bytes(id, b.finish()).unwrap()
}

#[test]
fn to_hex_is_lowercase_continuous() {
    assert_eq!(to_hex(&[0x00, 0xff, 0x1a, 0xbc]), "00ff1abc");
    assert_eq!(to_hex(&[]), "");
}

#[test]
fn hexdump_rows_and_offsets() {
    let bytes: Vec<u8> = (0..20u8).collect();
    let dump = hexdump(&bytes);
    let lines: Vec<&str> = dump.lines().collect();
    assert_eq!(lines.len(), 2, "20 bytes span two 16-byte rows");
    assert!(lines[0].starts_with("00000000"));
    assert!(lines[1].starts_with("00000010"));
    // The offset base is honoured.
    let based = hexdump_from(&bytes, 0x100);
    assert!(based.starts_with("00000100"));
}

#[test]
fn hexdump_ascii_gutter() {
    let dump = hexdump(b"Hello\x00\x01world");
    // Printable characters appear in the gutter; control bytes render as dots.
    assert!(dump.contains("Hello"));
    assert!(dump.contains("world"));
    assert!(dump.contains('.'));
}

#[test]
fn render_key_escapes_non_ascii() {
    assert_eq!(render_key(b"plain"), "plain");
    assert_eq!(render_key(&[0x00, b'A', 0xfe]), "\\x00A\\xfe");
}

#[test]
fn segment_and_manifest_summaries() {
    let seg = a_segment(7);
    let s = segment_summary(&seg);
    assert!(s.contains("#7"));
    assert!(s.contains("row00"));
    assert!(s.contains("row11"));

    let mut m = ManifestWriter::new();
    m.append(&Edit::AddSegment(SegmentMeta {
        id: 7,
        size: 999,
        smallest: b"a".to_vec(),
        largest: b"z".to_vec(),
    }));
    let state = cairn::manifest::replay(&m.into_bytes()).unwrap();
    let dump = manifest_summary(&state);
    assert!(dump.contains("1 live segment"));
    assert!(dump.contains("#7"));
}

#[test]
fn stats_summary_renders_counters() {
    let mut s = Store::open(cairn::options::Options::small().with_memtable_budget(1 << 20));
    for i in 0..10 {
        s.put(format!("k{i}"), "v").unwrap();
    }
    s.flush().unwrap();
    let out = stats_summary(&s.stats());
    assert!(out.contains("puts"));
    assert!(out.contains("flushes"));
    assert!(out.contains("cache hit rate"));
}

#[test]
fn bar_and_window_summary() {
    assert_eq!(bar(0, 8, 4), "....");
    assert_eq!(bar(8, 8, 4), "####");
    assert_eq!(bar(4, 8, 4), "##..");

    let mut w = SlidingWindow::new(64, 1000);
    for (t, v) in [(0u64, 10i64), (1, 20), (2, 30)] {
        w.admit(t, v);
    }
    let dump = window_summary(&w);
    assert!(dump.contains("3 live"));
    assert!(dump.contains("mean 20.00"));
}
