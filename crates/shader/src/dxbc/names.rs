//! Bounded reading of the string offsets used by signature and RDEF chunks.

use bundle_fairy_core::{Error, Result};

use crate::token::u32_at;

/// Bounds what one chunk may expand to. Many records can point at the same
/// long string or type, so the chunk size alone is not a bound.
const MAX_DECODED: usize = 16 << 20;

/// Reads little-endian fields and strings at offsets from the chunk start.
pub(super) struct Reader<'a> {
    data: &'a [u8],
    left: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            left: MAX_DECODED,
        }
    }

    /// Reads `N` consecutive 32-bit fields.
    pub fn fields<const N: usize>(&mut self, start: usize) -> Result<[u32; N]> {
        self.charge(N * 4)?;
        let mut fields = [0; N];
        for (index, field) in fields.iter_mut().enumerate() {
            *field = start
                .checked_add(index * 4)
                .and_then(|offset| u32_at(self.data, offset))
                .ok_or_else(truncated)?;
        }
        Ok(fields)
    }

    pub fn bytes(&mut self, start: u32, len: u32) -> Result<Vec<u8>> {
        self.charge(len as usize)?;
        let bytes = self
            .data
            .get(start as usize..)
            .and_then(|rest| rest.get(..len as usize))
            .ok_or_else(truncated)?;
        Ok(bytes.to_vec())
    }

    pub fn string(&mut self, start: u32) -> Result<String> {
        let rest = self.data.get(start as usize..).ok_or_else(truncated)?;
        let len = rest.iter().position(|byte| *byte == 0);
        let bytes = len.and_then(|len| rest.get(..len)).ok_or_else(truncated)?;
        self.charge(bytes.len())?;
        String::from_utf8(bytes.to_vec())
            .map_err(|_| Error::Malformed("shader name is not UTF-8".into()))
    }

    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.left = self
            .left
            .checked_sub(bytes)
            .ok_or_else(|| Error::LimitExceeded("shader metadata expands too far".into()))?;
        Ok(())
    }
}

/// The offset of record `index` in a table of `stride`-byte records.
pub(super) fn record(table: usize, index: u32, stride: usize) -> Result<usize> {
    (index as usize)
        .checked_mul(stride)
        .and_then(|offset| offset.checked_add(table))
        .ok_or_else(truncated)
}

fn truncated() -> Error {
    Error::Malformed("truncated shader metadata".into())
}
