//! Bounds-checked little-endian reader over one raw block body, shared by the
//! extra-data and Havok decoders. Every `take` is checked against the bytes
//! left, so a damaged count fails at the first missing byte instead of
//! allocating; decoders push one item per successful read, never
//! `Vec::with_capacity(count)`.

/// Failure while decoding the raw body of one block.
#[derive(Debug, thiserror::Error)]
pub enum BlockDecodeError {
    /// The body ended before a field was complete.
    #[error("block {block} ({ty}) truncated: wanted {want} bytes at offset {at}, have {have}")]
    Truncated {
        /// Block index.
        block: usize,
        /// Block type string.
        ty: String,
        /// Bytes wanted.
        want: usize,
        /// Offset into the body.
        at: usize,
        /// Bytes left.
        have: usize,
    },
    /// A field held a value the layout cannot have.
    #[error("block {block} ({ty}): {msg}")]
    Malformed {
        /// Block index.
        block: usize,
        /// Block type string.
        ty: String,
        /// What was wrong.
        msg: String,
    },
}

pub(crate) type Result<T> = std::result::Result<T, BlockDecodeError>;

/// Bounds-checked reader over one block body.
pub(crate) struct Rd<'a> {
    b: &'a [u8],
    pos: usize,
    block: usize,
    ty: &'a str,
}

impl<'a> Rd<'a> {
    pub(crate) fn new(block: usize, ty: &'a str, b: &'a [u8]) -> Self {
        Rd {
            b,
            pos: 0,
            block,
            ty,
        }
    }

    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.b.len());
        match end {
            Some(e) => {
                let s = &self.b[self.pos..e];
                self.pos = e;
                Ok(s)
            }
            None => Err(BlockDecodeError::Truncated {
                block: self.block,
                ty: self.ty.to_string(),
                want: n,
                at: self.pos,
                have: self.b.len().saturating_sub(self.pos),
            }),
        }
    }

    pub(crate) fn malformed<T>(&self, msg: impl Into<String>) -> Result<T> {
        Err(BlockDecodeError::Malformed {
            block: self.block,
            ty: self.ty.to_string(),
            msg: msg.into(),
        })
    }

    pub(crate) fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }

    pub(crate) fn skip_items(&mut self, count: u32, item: usize) -> Result<()> {
        match (count as usize).checked_mul(item) {
            Some(n) => self.skip(n),
            None => self.malformed("item count overflows"),
        }
    }

    pub(crate) fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn u16(&mut self) -> Result<u16> {
        let s = self.take(2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }

    pub(crate) fn u32(&mut self) -> Result<u32> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    pub(crate) fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }

    pub(crate) fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }

    pub(crate) fn v3(&mut self) -> Result<[f32; 3]> {
        Ok([self.f32()?, self.f32()?, self.f32()?])
    }

    pub(crate) fn v4(&mut self) -> Result<[f32; 4]> {
        Ok([self.f32()?, self.f32()?, self.f32()?, self.f32()?])
    }

    pub(crate) fn remaining(&self) -> usize {
        self.b.len().saturating_sub(self.pos)
    }
}
