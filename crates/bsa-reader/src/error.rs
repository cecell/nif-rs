//! Public error type for the `bsa-reader` crate.

use thiserror::Error;

/// Errors returned from the public `bsa-reader` API.
#[derive(Debug, Error)]
pub enum BsaError {
    /// Wraps any underlying I/O failure (open, seek, read).
    #[error("I/O error reading archive: {0}")]
    Io(#[from] std::io::Error),

    /// The file does not look like a BSA (bad magic, bad header layout).
    #[error("Not a valid BSA archive: {reason}")]
    InvalidFormat {
        /// Human-readable description of the validation that failed.
        reason: String,
    },

    /// The BSA version field is not 104 or 105 (the only versions we support).
    #[error("Unsupported BSA version: {0}")]
    UnsupportedVersion(u32),

    /// `extract` / `extract_partial` was called with a path that is not in the archive.
    #[error("File not found in archive: {path}")]
    FileNotFound {
        /// The requested (case-insensitive) path.
        path: String,
    },

    /// zlib or LZ4 decompression failed for an entry.
    #[error("Decompression failed for {path}: {source}")]
    DecompressionFailed {
        /// The entry whose decompression failed.
        path: String,
        /// Underlying decompression error.
        #[source]
        source: anyhow::Error,
    },

    /// The archive ended before all required bytes for an entry could be read.
    #[error("Archive is truncated or corrupted at offset {offset}")]
    TruncatedArchive {
        /// The byte offset at which the truncation was detected.
        offset: u64,
    },
}

/// Result alias used by the public API.
pub type Result<T> = std::result::Result<T, BsaError>;
