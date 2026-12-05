//! Structured error type shared by every FlashRaw crate.

use crate::integrity::{CorruptReason, Truncation};
use std::fmt;

/// Result alias used throughout FlashRaw.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// All errors produced while parsing or decoding a RAW file.
///
/// Errors carry enough context (format, offset, what was being parsed) to make a
/// failure on a corpus file actionable without a debugger.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The bytes do not look like any RAW format FlashRaw understands.
    #[error("unsupported or unrecognised file format{}", fmt_ctx(.0))]
    UnsupportedFormat(String),

    /// The container was understood but the payload uses an unsupported compression scheme.
    #[error("unsupported compression in {format}: {compression}")]
    UnsupportedCompression {
        /// Container format name (e.g. `"NEF"`).
        format: &'static str,
        /// Description of the compression scheme.
        compression: String,
    },

    /// The file is structurally invalid (truncated, bad offsets, corrupt entropy data...).
    ///
    /// Truncated sensor data carries a structured [`CorruptReason`] (see
    /// [`Error::corrupt_reason`] and [`Error::truncation`]).
    #[error("corrupt file: {what}{}", fmt_offset(.offset, .reason))]
    #[non_exhaustive]
    CorruptFile {
        /// What was being parsed or what was wrong.
        what: String,
        /// Byte offset in the input where the problem was found, when known.
        offset: Option<u64>,
        /// Structured cause, when known (e.g. which strip is truncated and by how much).
        reason: Option<Box<CorruptReason>>,
    },

    /// Metadata required for decoding is missing or nonsensical.
    #[error("invalid metadata: {0}")]
    InvalidMetadata(String),

    /// The file format is supported but this camera or mode is not (yet).
    #[error("unsupported camera: {make} {model}{}", fmt_ctx(.reason))]
    CameraUnsupported {
        /// Camera make.
        make: String,
        /// Camera model.
        model: String,
        /// Why the camera or mode is unsupported (may be empty).
        reason: String,
    },

    /// A GPU backend was requested but is not available.
    #[error("GPU unavailable: {0}")]
    GpuUnavailable(String),

    /// The GPU device was lost, or stopped making progress, while it was working. Nothing is
    /// wrong with the file: the same decode can run on the CPU (`Backend::Auto` does so by
    /// itself), or on a new device.
    #[error("GPU device lost: {0}")]
    GpuDeviceLost(String),

    /// An allocation would exceed configured limits or failed.
    #[error("out of memory: {0}")]
    OutOfMemory(String),

    /// Image dimensions or other values exceed configured safety limits.
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),

    /// The requested operation is not possible for this file (e.g. no preview, no tiles).
    #[error("not available: {0}")]
    NotAvailable(String),

    /// Invalid caller-provided arguments (bad region, incompatible options...).
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// I/O failure while reading input.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// The decode was stopped on request: its [`CancelToken`](crate::CancelToken) was cancelled
    /// before it finished. Nothing is wrong with the file, and no partial result is returned.
    #[error("cancelled")]
    Cancelled,
}

fn fmt_offset(offset: &Option<u64>, reason: &Option<Box<CorruptReason>>) -> String {
    match (offset, reason) {
        // Structured reasons state their offsets themselves.
        (Some(o), None) => format!(" (at offset {o:#x})"),
        _ => String::new(),
    }
}

fn fmt_ctx(s: &str) -> String {
    if s.is_empty() { String::new() } else { format!(": {s}") }
}

impl Error {
    /// Shorthand for a [`Error::CorruptFile`] without an offset.
    #[cold]
    pub fn corrupt(what: impl fmt::Display) -> Self {
        Error::CorruptFile { what: what.to_string(), offset: None, reason: None }
    }

    /// Shorthand for a [`Error::CorruptFile`] with an offset.
    #[cold]
    pub fn corrupt_at(what: impl fmt::Display, offset: u64) -> Self {
        Error::CorruptFile { what: what.to_string(), offset: Some(offset), reason: None }
    }

    /// A [`Error::CorruptFile`] for sensor data that extends past the end of the input.
    #[cold]
    pub fn truncated(t: Truncation) -> Self {
        Error::CorruptFile {
            what: t.to_string(),
            offset: Some(t.offset),
            reason: Some(Box::new(CorruptReason::Truncated(t))),
        }
    }

    /// A [`Error::CorruptFile`] with a structured reason.
    #[cold]
    pub fn corrupt_with(reason: CorruptReason) -> Self {
        let offset = reason.truncation().map(|t| t.offset);
        Error::CorruptFile { what: reason.to_string(), offset, reason: Some(Box::new(reason)) }
    }

    /// Attribute a failure to decode a compressed range to truncation when that range
    /// (`declared` bytes at `offset`) runs past the end of a `file_len`-byte input: the
    /// error becomes a structured [`CorruptReason::Truncated`] report. Other errors, and
    /// ranges inside the file, are returned unchanged. (Compressed streams are only
    /// known to be short when the decoder runs out of data, so the range is not checked
    /// up front.)
    pub fn or_truncated(self, file_len: usize, unit: crate::DataUnit, offset: usize, declared: usize) -> Self {
        match self {
            Error::CorruptFile { reason: None, .. } => {
                match crate::integrity::check_range(file_len, unit, offset, declared) {
                    Ok(()) => self,
                    Err(t) => Error::truncated(t),
                }
            }
            e => e,
        }
    }

    /// The structured cause of a [`Error::CorruptFile`], when known.
    pub fn corrupt_reason(&self) -> Option<&CorruptReason> {
        match self {
            Error::CorruptFile { reason, .. } => reason.as_deref(),
            _ => None,
        }
    }

    /// Details of truncated sensor data (a [`CorruptReason::Truncated`] corruption).
    pub fn truncation(&self) -> Option<&Truncation> {
        self.corrupt_reason().and_then(CorruptReason::truncation)
    }

    /// Shorthand for an [`Error::InvalidMetadata`].
    #[cold]
    pub fn invalid_metadata(what: impl fmt::Display) -> Self {
        Error::InvalidMetadata(what.to_string())
    }

    /// Shorthand for an [`Error::UnsupportedCompression`].
    #[cold]
    pub fn unsupported_compression(format: &'static str, compression: impl fmt::Display) -> Self {
        Error::UnsupportedCompression { format, compression: compression.to_string() }
    }

    /// Whether this is [`Error::Cancelled`] (the decode was stopped on request, not a failure).
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Error::Cancelled)
    }

    /// Short machine-friendly classification, used by the CLI's JSON output and the JS bindings.
    pub fn kind(&self) -> &'static str {
        match self {
            Error::UnsupportedFormat(_) => "UnsupportedFormat",
            Error::UnsupportedCompression { .. } => "UnsupportedCompression",
            Error::CorruptFile { .. } => "CorruptFile",
            Error::InvalidMetadata(_) => "InvalidMetadata",
            Error::CameraUnsupported { .. } => "CameraUnsupported",
            Error::GpuUnavailable(_) => "GpuUnavailable",
            Error::GpuDeviceLost(_) => "GpuDeviceLost",
            Error::OutOfMemory(_) => "OutOfMemory",
            Error::LimitExceeded(_) => "LimitExceeded",
            Error::NotAvailable(_) => "NotAvailable",
            Error::InvalidArgument(_) => "InvalidArgument",
            Error::Io(_) => "Io",
            Error::Cancelled => "Cancelled",
        }
    }
}

/// Return early with a [`Error::CorruptFile`].
#[macro_export]
macro_rules! bail_corrupt {
    ($($arg:tt)*) => { return Err($crate::Error::corrupt(format!($($arg)*))) };
}

/// Ensure a condition holds, otherwise return a [`Error::CorruptFile`].
#[macro_export]
macro_rules! ensure_corrupt {
    ($cond:expr, $($arg:tt)*) => {
        if !$cond { return Err($crate::Error::corrupt(format!($($arg)*))); }
    };
}
