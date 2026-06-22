//! The single error type shared across the engine.
//!
//! Every fallible path — decoding a record off a segment, replaying a log,
//! looking up a missing key, validating a footer — funnels into one [`Error`]
//! enum. A single error type (rather than one per module) means the CLI, the
//! test harness and the fuzz targets can render any failure identically, and a
//! caller can match the one variant it cares about without a tower of `From`
//! conversions.
//!
//! Note there is no `Io` variant: `cairn` operates over in-memory byte buffers
//! and slices, and the CLI is the only place that touches a real file, so I/O
//! failures are turned into an [`Error::Corrupt`] with a message at that single
//! boundary instead of leaking `std::io::Error` through the whole crate.

use std::fmt;

/// What went wrong. The discriminant order is not meaningful; it exists only for
/// `Display`, equality in tests, and the stable [`Error::tag`] string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// A stored structure was malformed: a length ran past the end of its
    /// buffer, a tag was unknown, a nesting invariant broke. The string is a
    /// human hint, never matched on.
    Corrupt(String),
    /// A read wanted more bytes than the buffer had left. Kept distinct from
    /// [`Error::Corrupt`] because a truncated tail (a torn final WAL write) is a
    /// recoverable, expected condition during replay, not corruption.
    ShortRead,
    /// A CRC did not match the bytes it covers. Carries the frame kind so a log
    /// replay can report which structure failed.
    BadChecksum { kind: &'static str },
    /// The magic prefix of a segment, footer or log frame was not what this
    /// build writes. Usually means "not a cairn file" or a version skew.
    BadMagic,
    /// A `get` (or a `delete` that must observe the prior value) found no live
    /// record for the key.
    NoSuchKey,
    /// A user key or value exceeded the hard size ceiling the framing allows.
    TooLarge { what: &'static str, len: usize, max: usize },
    /// The caller asked for behaviour the engine understands but has not wired
    /// up on this build. Kept so the CLI and the format can grow without a
    /// panic on an older binary.
    Unsupported(&'static str),
    /// An invariant that should be unreachable from outside the crate broke.
    /// Reaching one points at a defect in `cairn` itself, not the caller's input.
    Internal(String),
}

impl Error {
    pub fn corrupt(msg: impl Into<String>) -> Error {
        Error::Corrupt(msg.into())
    }

    pub fn internal(msg: impl Into<String>) -> Error {
        Error::Internal(msg.into())
    }

    /// A short, stable machine tag for the variant. The human message inside a
    /// variant may drift between builds; this tag is what tests assert on.
    pub fn tag(&self) -> &'static str {
        match self {
            Error::Corrupt(_) => "corrupt",
            Error::ShortRead => "short-read",
            Error::BadChecksum { .. } => "bad-checksum",
            Error::BadMagic => "bad-magic",
            Error::NoSuchKey => "no-such-key",
            Error::TooLarge { .. } => "too-large",
            Error::Unsupported(_) => "unsupported",
            Error::Internal(_) => "internal",
        }
    }

    /// True for the class of errors that a log replay treats as "stop here, keep
    /// what we have" rather than "the store is broken". A torn tail record is
    /// short or checksum-bad, not structurally corrupt.
    pub fn is_torn_tail(&self) -> bool {
        matches!(self, Error::ShortRead | Error::BadChecksum { .. })
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Corrupt(msg) => write!(f, "corrupt: {msg}"),
            Error::ShortRead => write!(f, "short read: buffer ended early"),
            Error::BadChecksum { kind } => write!(f, "checksum mismatch in {kind}"),
            Error::BadMagic => write!(f, "bad magic: not a cairn structure"),
            Error::NoSuchKey => write!(f, "no such key"),
            Error::TooLarge { what, len, max } => {
                write!(f, "{what} of {len} bytes exceeds the {max}-byte limit")
            }
            Error::Unsupported(what) => write!(f, "unsupported: {what}"),
            Error::Internal(msg) => write!(f, "internal error: {msg}"),
        }
    }
}

impl std::error::Error for Error {}

/// The crate-wide result alias; every fallible public function returns it.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_stable() {
        assert_eq!(Error::corrupt("x").tag(), "corrupt");
        assert_eq!(Error::ShortRead.tag(), "short-read");
        assert_eq!(Error::BadMagic.tag(), "bad-magic");
        assert_eq!(Error::NoSuchKey.tag(), "no-such-key");
    }

    #[test]
    fn torn_tail_classification() {
        assert!(Error::ShortRead.is_torn_tail());
        assert!(Error::BadChecksum { kind: "record" }.is_torn_tail());
        assert!(!Error::corrupt("nope").is_torn_tail());
    }

    #[test]
    fn display_is_human() {
        let e = Error::TooLarge { what: "key", len: 99, max: 10 };
        assert!(format!("{e}").contains("99"));
    }
}
