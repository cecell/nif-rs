//! Public error type for the `nif-header` crate.

use thiserror::Error;

/// Errors returned from the public `nif-header` API.
#[derive(Debug, Error)]
pub enum NifError {
    /// Wraps any underlying I/O failure (open, seek, read).
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// The file does not look like a NIF (bad export string, bad header layout).
    #[error("Not a valid NIF file: {reason}")]
    InvalidFormat {
        /// Human-readable description of the validation that failed.
        reason: String,
    },

    /// The NIF version triple is outside the supported Skyrim LE/SSE range.
    #[error(
        "Unsupported NIF version: {version:#x} user_version={user_version} user_version_2={user_version_2}"
    )]
    UnsupportedVersion {
        /// Raw 32-bit version word (e.g. `0x14020007` for Skyrim).
        version: u32,
        /// `user_version` field (typically `12` for Skyrim).
        user_version: u32,
        /// `user_version_2` / `bs_version` (`83` for Skyrim LE, `100` for Skyrim SE).
        user_version_2: u32,
    },

    /// The NIF ran out of bytes while reading a block's body.
    #[error("NIF file truncated reading block {block_idx} ({block_type})")]
    Truncated {
        /// Index of the block that could not be fully read.
        block_idx: usize,
        /// Type name of the block that could not be fully read.
        block_type: String,
    },

    /// A block-type index referenced a slot outside the block-type table.
    #[error("Block index {idx} out of range (max {max})")]
    BlockOutOfRange {
        /// The offending index.
        idx: usize,
        /// One past the last valid index.
        max: usize,
    },

    /// Propagated from the shared binary-io helpers.
    #[error("Binary read error: {0}")]
    BinaryRead(#[from] binary_io::BinaryReadError),
}

/// Result alias used by the public API.
pub type Result<T> = std::result::Result<T, NifError>;
