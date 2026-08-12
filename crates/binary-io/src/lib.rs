//! Shared little-endian binary read helpers for Skyrim file-format crates.
//!
//! Every Skyrim binary format (BSA, NIF, DDS, TRI, FUZ, ESM/ESP/ESL records,
//! NIF chunks, etc.) reads little-endian primitives plus a small set of
//! string conventions. Without a shared helper, every crate reinvents the
//! same `read_uXX_le` and `read_zero_terminated_string` helpers inline,
//! producing N divergent copies with subtly different error handling.
//!
//! This crate exposes a single trait, [`BinaryReadExt`], that adds the
//! standard helpers to any `Read` (and a few extras to any `Read + Seek`).
//! There is no separate wrapper struct; you just call `reader.read_u32_le()?`
//! on whatever `&mut R: Read` you already have.
//!
//! # Example
//! ```
//! use std::io::Cursor;
//! use binary_io::BinaryReadExt;
//!
//! let mut r = Cursor::new(vec![0x01, 0x00, 0x00, 0x00, b'h', b'i', 0]);
//! assert_eq!(r.read_u32_le().unwrap(), 1);
//! assert_eq!(r.read_zero_terminated_string().unwrap(), "hi");
//! ```

use std::io::{self, Read, Seek, SeekFrom};

use thiserror::Error;

/// Errors produced by [`BinaryReadExt`] when reading malformed data.
///
/// I/O errors flow through `std::io::Result` directly via `From<std::io::Error>`.
#[derive(Debug, Error)]
pub enum BinaryReadError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    #[error("string is not valid UTF-8 at offset {offset}: {source}")]
    InvalidUtf8 {
        offset: u64,
        #[source]
        source: std::str::Utf8Error,
    },

    #[error("length-prefixed string declares {declared} bytes but only {available} bytes remain")]
    StringTooLong { declared: usize, available: usize },

    #[error("read_bytes requested {requested} bytes but reader returned {got}")]
    ShortRead { requested: usize, got: usize },
}

pub type Result<T> = std::result::Result<T, BinaryReadError>;

/// Little-endian binary read helpers automatically available on any `Read`.
///
/// All multi-byte integers are read as little-endian. String helpers are
/// provided in three flavors:
///
/// - **Zero-terminated** (`read_zero_terminated_string`) — read bytes until
///   a `0` byte; the terminator is consumed but not included in the result.
///   Used by NIF block names, BSA filenames in the embedded-name format,
///   C-style strings throughout Bethesda formats.
///
/// - **Length-prefixed with `u8` length** (`read_length_prefixed_string_u8`) —
///   one byte specifies length, then `length` bytes of UTF-8. Used by short
///   strings in NIF and ESM/ESP record subfields.
///
/// - **Length-prefixed with `u32` length** (`read_length_prefixed_string_u32_le`)
///   — four LE bytes specify length, then `length` bytes of UTF-8. Used by
///   NIF block-type strings and some ESM lstring fields.
///
/// All string helpers reject invalid UTF-8 with `BinaryReadError::InvalidUtf8`.
/// If you need to handle Bethesda's loose Windows-1252 strings (which are
/// almost-but-not-quite-UTF-8 in real-world files), call `read_bytes` and
/// decode separately with `String::from_utf8_lossy` or a windows-1252 crate.
pub trait BinaryReadExt: Read {
    fn read_u8(&mut self) -> Result<u8> {
        let mut buf = [0u8; 1];
        self.read_exact(&mut buf)?;
        Ok(buf[0])
    }

    fn read_u16_le(&mut self) -> Result<u16> {
        let mut buf = [0u8; 2];
        self.read_exact(&mut buf)?;
        Ok(u16::from_le_bytes(buf))
    }

    fn read_u32_le(&mut self) -> Result<u32> {
        let mut buf = [0u8; 4];
        self.read_exact(&mut buf)?;
        Ok(u32::from_le_bytes(buf))
    }

    fn read_u64_le(&mut self) -> Result<u64> {
        let mut buf = [0u8; 8];
        self.read_exact(&mut buf)?;
        Ok(u64::from_le_bytes(buf))
    }

    fn read_i8(&mut self) -> Result<i8> {
        Ok(self.read_u8()? as i8)
    }

    fn read_i16_le(&mut self) -> Result<i16> {
        let mut buf = [0u8; 2];
        self.read_exact(&mut buf)?;
        Ok(i16::from_le_bytes(buf))
    }

    fn read_i32_le(&mut self) -> Result<i32> {
        let mut buf = [0u8; 4];
        self.read_exact(&mut buf)?;
        Ok(i32::from_le_bytes(buf))
    }

    fn read_i64_le(&mut self) -> Result<i64> {
        let mut buf = [0u8; 8];
        self.read_exact(&mut buf)?;
        Ok(i64::from_le_bytes(buf))
    }

    fn read_f32_le(&mut self) -> Result<f32> {
        let mut buf = [0u8; 4];
        self.read_exact(&mut buf)?;
        Ok(f32::from_le_bytes(buf))
    }

    fn read_f64_le(&mut self) -> Result<f64> {
        let mut buf = [0u8; 8];
        self.read_exact(&mut buf)?;
        Ok(f64::from_le_bytes(buf))
    }

    /// Read exactly `n` bytes into a freshly-allocated `Vec`.
    fn read_bytes(&mut self, n: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; n];
        self.read_exact(&mut buf).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                BinaryReadError::ShortRead {
                    requested: n,
                    got: 0, // we don't know exactly how many we got from read_exact
                }
            } else {
                BinaryReadError::Io(e)
            }
        })?;
        Ok(buf)
    }

    /// Read bytes until (and including) a `0` byte; return the bytes before
    /// the terminator as a UTF-8 string.
    ///
    /// The terminator is consumed from the stream but not included in the
    /// returned string. Reading EOF before finding a `0` is an I/O error.
    fn read_zero_terminated_string(&mut self) -> Result<String> {
        let mut bytes = Vec::with_capacity(32);
        loop {
            let b = self.read_u8()?;
            if b == 0 {
                break;
            }
            bytes.push(b);
        }
        String::from_utf8(bytes).map_err(|e| BinaryReadError::InvalidUtf8 {
            offset: 0, // unknown without Seek; consider read_zero_terminated_string_at for Seek
            source: e.utf8_error(),
        })
    }

    /// Read a `u8` length, then `length` bytes of UTF-8.
    fn read_length_prefixed_string_u8(&mut self) -> Result<String> {
        let len = self.read_u8()? as usize;
        let bytes = self.read_bytes(len)?;
        String::from_utf8(bytes).map_err(|e| BinaryReadError::InvalidUtf8 {
            offset: 0,
            source: e.utf8_error(),
        })
    }

    /// Read a `u16` LE length, then `length` bytes of UTF-8.
    fn read_length_prefixed_string_u16_le(&mut self) -> Result<String> {
        let len = self.read_u16_le()? as usize;
        let bytes = self.read_bytes(len)?;
        String::from_utf8(bytes).map_err(|e| BinaryReadError::InvalidUtf8 {
            offset: 0,
            source: e.utf8_error(),
        })
    }

    /// Read a `u32` LE length, then `length` bytes of UTF-8.
    fn read_length_prefixed_string_u32_le(&mut self) -> Result<String> {
        let len = self.read_u32_le()? as usize;
        let bytes = self.read_bytes(len)?;
        String::from_utf8(bytes).map_err(|e| BinaryReadError::InvalidUtf8 {
            offset: 0,
            source: e.utf8_error(),
        })
    }

    /// Read `n` bytes and discard them. Works on any `Read`.
    /// For seekable readers, prefer [`BinaryReadSeekExt::skip_bytes`] which
    /// uses `seek` and avoids the buffer allocation.
    fn discard_bytes(&mut self, n: u64) -> Result<()> {
        // io::copy with a Take and a sink avoids allocating a buffer
        let mut sink = io::sink();
        let copied = io::copy(&mut self.take(n), &mut sink)?;
        if copied != n {
            return Err(BinaryReadError::ShortRead {
                requested: n as usize,
                got: copied as usize,
            });
        }
        Ok(())
    }
}

impl<R: Read + ?Sized> BinaryReadExt for R {}

/// Additional helpers that require `Seek` (efficient skipping, position queries).
pub trait BinaryReadSeekExt: Read + Seek {
    /// Skip `n` bytes by seeking forward. Faster than `discard_bytes` for
    /// seekable streams because it doesn't allocate or read the bytes.
    fn skip_bytes(&mut self, n: u64) -> Result<()> {
        self.seek(SeekFrom::Current(n as i64))?;
        Ok(())
    }

    /// Return the current absolute position in the stream.
    ///
    /// This is a thin wrapper around `Seek::stream_position` that exists
    /// only for naming symmetry with the other helpers. Note that some
    /// types (e.g. `std::io::Cursor`) already expose an inherent
    /// `position()` method that returns `u64` directly without an error;
    /// when calling on those types you can use either form.
    fn current_position(&mut self) -> Result<u64> {
        Ok(self.stream_position()?)
    }
}

impl<R: Read + Seek + ?Sized> BinaryReadSeekExt for R {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn test_read_u8() {
        let mut r = Cursor::new(vec![0x42]);
        assert_eq!(r.read_u8().unwrap(), 0x42);
    }

    #[test]
    fn test_read_u16_le() {
        let mut r = Cursor::new(vec![0x34, 0x12]);
        assert_eq!(r.read_u16_le().unwrap(), 0x1234);
    }

    #[test]
    fn test_read_u32_le() {
        let mut r = Cursor::new(vec![0x78, 0x56, 0x34, 0x12]);
        assert_eq!(r.read_u32_le().unwrap(), 0x1234_5678);
    }

    #[test]
    fn test_read_u64_le() {
        let mut r = Cursor::new(vec![0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);
        assert_eq!(r.read_u64_le().unwrap(), 1);
    }

    #[test]
    fn test_read_f32_le() {
        let mut r = Cursor::new(1.5f32.to_le_bytes().to_vec());
        assert_eq!(r.read_f32_le().unwrap(), 1.5);
    }

    #[test]
    fn test_read_zero_terminated_string() {
        let mut r = Cursor::new(b"hello\0world".to_vec());
        assert_eq!(r.read_zero_terminated_string().unwrap(), "hello");
    }

    #[test]
    fn test_read_zero_terminated_empty() {
        let mut r = Cursor::new(b"\0rest".to_vec());
        assert_eq!(r.read_zero_terminated_string().unwrap(), "");
    }

    #[test]
    fn test_read_length_prefixed_u8() {
        let mut r = Cursor::new(b"\x05hello world".to_vec());
        assert_eq!(r.read_length_prefixed_string_u8().unwrap(), "hello");
    }

    #[test]
    fn test_read_length_prefixed_u32_le() {
        let mut data = 5u32.to_le_bytes().to_vec();
        data.extend_from_slice(b"hello");
        let mut r = Cursor::new(data);
        assert_eq!(r.read_length_prefixed_string_u32_le().unwrap(), "hello");
    }

    #[test]
    fn test_read_bytes() {
        let mut r = Cursor::new(vec![1u8, 2, 3, 4, 5]);
        assert_eq!(r.read_bytes(3).unwrap(), vec![1, 2, 3]);
    }

    #[test]
    fn test_skip_bytes_seekable() {
        let mut r = Cursor::new(vec![1u8, 2, 3, 4, 5]);
        r.skip_bytes(2).unwrap();
        assert_eq!(r.read_u8().unwrap(), 3);
    }

    #[test]
    fn test_position_query() {
        let mut r = Cursor::new(vec![1u8, 2, 3, 4]);
        assert_eq!(r.current_position().unwrap(), 0);
        let _ = r.read_u16_le().unwrap();
        assert_eq!(r.current_position().unwrap(), 2);
    }

    #[test]
    fn test_invalid_utf8_string() {
        let mut r = Cursor::new(vec![0xFF, 0xFE, 0]);
        let err = r.read_zero_terminated_string().unwrap_err();
        assert!(matches!(err, BinaryReadError::InvalidUtf8 { .. }));
    }
}
