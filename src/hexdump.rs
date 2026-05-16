//! A canonical hex/ASCII rendering of raw byte buffers.
//!
//! Most of the engine's durable state is, at some layer, just packed bytes: a
//! segment block, a WAL frame, an encoded internal key, a serialized bloom
//! filter. When one of those payloads fails to decode the way a test or an
//! `inspect` run expects, the most direct thing to look at is the bytes
//! themselves, laid out so that a running offset and a printable-ASCII column
//! line up the way every familiar hex tool prints them.
//!
//! This module is only that renderer. It borrows a slice and returns an owned
//! `String`; it never reaches for stdout, never starts from a shared buffer, and
//! carries no knowledge of what the bytes actually mean. Concentrating the
//! layout in one place keeps the golden dumps byte-stable across the CLI and the
//! tests that pin them, instead of each call site growing its own slightly
//! different loop.
//!
//! Everything is built through [`std::fmt::Write`] into a `String`, so the cost
//! is one allocation that grows as the output does and nothing more.

use std::fmt::Write;

/// Number of bytes shown per row. Sixteen matches the conventional width used by
/// `hexdump -C` and `xxd`, which keeps our output readable next to those tools.
const BYTES_PER_ROW: usize = 16;

/// Rendered width, in characters, of a full row's hex column field: sixteen
/// two-character bytes, fifteen single spaces between them, and one extra space
/// splitting the row into two groups of eight. A short final row is padded out
/// to this width so the trailing ASCII gutter stays aligned.
const HEX_FIELD_WIDTH: usize = 48;

/// Render `bytes` as one continuous string of lowercase hexadecimal, two
/// characters per byte and no separators. The empty slice yields the empty
/// string. Useful for stamping a short digest or key into a log line.
pub fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Render `bytes` as a hex/ASCII dump, sixteen bytes per row, with offsets
/// starting at zero. Each row is an eight-digit hex offset, the hex byte
/// columns, and a `|...|` gutter showing the printable-ASCII view of the row.
pub fn hexdump(bytes: &[u8]) -> String {
    hexdump_from(bytes, 0)
}

/// Like [`hexdump`], but the first row's offset is `base` rather than zero and
/// each subsequent row advances by sixteen. This lets a caller dump a slice cut
/// out of a larger buffer while keeping the offsets meaningful against the whole.
pub fn hexdump_from(bytes: &[u8], base: usize) -> String {
    // Two rendered rows per chunk of input plus a little slack; the exact figure
    // does not matter for correctness, only to avoid a few regrowths.
    let rows = bytes.len() / BYTES_PER_ROW + 1;
    let mut out = String::with_capacity(rows * (HEX_FIELD_WIDTH + BYTES_PER_ROW + 16));

    for (row, chunk) in bytes.chunks(BYTES_PER_ROW).enumerate() {
        let offset = base + row * BYTES_PER_ROW;

        // Hex column field. A single space separates adjacent bytes, with one
        // additional space after the eighth byte to break the row in half.
        let mut hex = String::with_capacity(HEX_FIELD_WIDTH);
        for (i, &b) in chunk.iter().enumerate() {
            if i > 0 {
                hex.push(' ');
            }
            if i == BYTES_PER_ROW / 2 {
                hex.push(' ');
            }
            let _ = write!(hex, "{b:02x}");
        }

        // Printable-ASCII gutter: bytes in 0x20..=0x7e verbatim, all else a dot.
        let mut ascii = String::with_capacity(chunk.len());
        for &b in chunk {
            if (0x20..=0x7e).contains(&b) {
                ascii.push(b as char);
            } else {
                ascii.push('.');
            }
        }

        // Offset, two spaces, the hex field padded to a fixed width so the gutter
        // aligns on a short final row, two spaces, then the ASCII view in pipes.
        let _ = writeln!(out, "{offset:08x}  {hex:<HEX_FIELD_WIDTH$}  |{ascii}|");
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_hex_is_continuous_lowercase() {
        assert_eq!(to_hex(&[0x00, 0x0f, 0xff, 0xa5]), "000fffa5");
        assert_eq!(to_hex(&[]), "");
    }

    #[test]
    fn hexdump_of_twenty_bytes_has_two_rows_with_offsets() {
        let data: Vec<u8> = (0u8..20).collect();
        let dump = hexdump(&data);
        let lines: Vec<&str> = dump.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("00000000"));
        assert!(lines[1].starts_with("00000010"));
    }

    #[test]
    fn full_row_splits_into_two_groups_of_eight() {
        let data: Vec<u8> = (0u8..16).collect();
        let dump = hexdump(&data);
        assert!(dump.contains("00 01 02 03 04 05 06 07  08 09 0a 0b 0c 0d 0e 0f"));
    }

    #[test]
    fn ascii_gutter_shows_printable_and_dots() {
        // 'A', 'B', NUL, 0xff, 'z' -> the two non-printables become dots.
        let dump = hexdump(&[b'A', b'B', 0x00, 0xff, b'z']);
        assert!(dump.contains("|AB..z|"));
    }

    #[test]
    fn short_final_row_keeps_gutter_aligned() {
        let full = hexdump(&[0u8; 16]);
        let short = hexdump(&[0u8; 3]);
        // The gutter opens at the same column regardless of how many bytes the
        // row holds, because the hex field is padded to a fixed width.
        let col_full = full.find("  |").unwrap();
        let col_short = short.find("  |").unwrap();
        assert_eq!(col_full, col_short);
    }

    #[test]
    fn hexdump_from_starts_at_base() {
        let dump = hexdump_from(&[0u8; 4], 0x1000);
        assert!(dump.starts_with("00001000"));
    }
}
