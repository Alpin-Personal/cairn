//! Human-readable dumps of the engine's structures.
//!
//! The CLI's `inspect`, `stats` and `window` commands, and a handful of golden
//! tests, want a stable textual rendering of a segment, the manifest, the engine
//! counters and the telemetry window. Centralizing that formatting here keeps the
//! layout consistent and means the rest of the engine never grows ad-hoc
//! `println!`s. Everything returns a `String` built with [`std::fmt::Write`]; no
//! function here reaches for stdout itself.

use crate::manifest::ManifestState;
use crate::segment::Segment;
use crate::stats::StatsSnapshot;
use crate::window::SlidingWindow;
use std::fmt::Write;

/// Render a printable rendering of raw key bytes: ASCII graphic bytes verbatim,
/// everything else as `\xNN`. Used wherever a key appears in a dump.
pub fn render_key(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii_graphic() || b == b' ' {
            out.push(b as char);
        } else {
            let _ = write!(out, "\\x{b:02x}");
        }
    }
    out
}

/// A one-line summary of a segment: id, entry count, byte size and key range.
pub fn segment_summary(seg: &Segment) -> String {
    format!(
        "segment #{:<4} {:>6} entries  {:>8} bytes  [{} .. {}]",
        seg.id(),
        seg.entry_count(),
        seg.size_bytes(),
        render_key(seg.smallest_user()),
        render_key(seg.largest_user()),
    )
}

/// A multi-line dump of the live segment set recorded in the manifest.
pub fn manifest_summary(state: &ManifestState) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "manifest: {} live segment(s), next stamp {}, next segment id {}",
        state.segments.len(),
        state.next_stamp,
        state.next_segment_id
    );
    for (id, meta) in &state.segments {
        let _ = writeln!(
            out,
            "  seg #{:<4} {:>8} bytes  [{} .. {}]",
            id,
            meta.size,
            render_key(&meta.smallest),
            render_key(&meta.largest)
        );
    }
    out
}

/// A block of the engine counters, one per line, aligned.
pub fn stats_summary(s: &StatsSnapshot) -> String {
    let rows: [(&str, u64); 11] = [
        ("puts", s.puts),
        ("deletes", s.deletes),
        ("gets", s.gets),
        ("get hits", s.get_hits),
        ("flushes", s.flushes),
        ("compactions", s.compactions),
        ("segments", s.segments_created),
        ("bytes written", s.bytes_written),
        ("cache hits", s.cache_hits),
        ("cache misses", s.cache_misses),
        ("cache evictions", s.cache_evictions),
    ];
    let mut out = String::new();
    for (label, value) in rows {
        let _ = writeln!(out, "{label:<16} {value:>12}");
    }
    let _ = writeln!(out, "{:<16} {:>11.1}%", "cache hit rate", s.cache_hit_rate * 100.0);
    out
}

/// A textual bar of `width` cells filled proportionally to `value / max`.
pub fn bar(value: u64, max: u64, width: usize) -> String {
    if max == 0 || width == 0 {
        return String::new();
    }
    let filled = ((value as u128 * width as u128) / max as u128) as usize;
    let filled = filled.min(width);
    let mut out = String::with_capacity(width);
    for _ in 0..filled {
        out.push('#');
    }
    for _ in filled..width {
        out.push('.');
    }
    out
}

/// A dump of the telemetry window: how many samples are live, the sum and mean,
/// and a compact sparkline-ish bar per sample scaled to the window's peak.
pub fn window_summary(win: &SlidingWindow) -> String {
    let entries = win.entries();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "window: {} live sample(s), span {}, sum {}, mean {:.2}",
        win.len(),
        win.span(),
        win.sum(),
        win.mean()
    );
    let peak = entries.iter().map(|(_, v)| *v).max().unwrap_or(0).max(1) as u64;
    for (ts, v) in entries.iter().take(24) {
        let mag = if *v < 0 { 0 } else { *v as u64 };
        let _ = writeln!(out, "  t={ts:<8} {v:>8}  {}", bar(mag, peak, 20));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internalkey::StampedKey;
    use crate::key::Key;
    use crate::segment::SegmentBuilder;
    use crate::value::RecordKind;

    fn a_segment() -> Segment {
        let mut b = SegmentBuilder::new(3, 128);
        for i in 0..10 {
            let ik = StampedKey::new(Key::from(format!("k{i:02}").as_str()), 1, RecordKind::Put)
                .encode();
            b.add(&ik, b"v");
        }
        Segment::from_bytes(3, b.finish()).unwrap()
    }

    #[test]
    fn render_key_escapes_binary() {
        assert_eq!(render_key(b"abc"), "abc");
        assert_eq!(render_key(&[0x00, 0x41, 0xff]), "\\x00A\\xff");
    }

    #[test]
    fn segment_summary_names_id_and_range() {
        let s = segment_summary(&a_segment());
        assert!(s.contains("#3"));
        assert!(s.contains("k00"));
        assert!(s.contains("k09"));
    }

    #[test]
    fn bar_scales() {
        assert_eq!(bar(0, 10, 4), "....");
        assert_eq!(bar(10, 10, 4), "####");
        assert_eq!(bar(5, 10, 4), "##..");
        assert_eq!(bar(1, 0, 4), "");
    }

    #[test]
    fn window_summary_reports_samples() {
        let mut w = SlidingWindow::new(64, 1000);
        w.admit(0, 10);
        w.admit(1, 20);
        let dump = window_summary(&w);
        assert!(dump.contains("2 live"));
        assert!(dump.contains("mean 15.00"));
    }
}
