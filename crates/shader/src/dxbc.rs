//! The DXBC container: a checksum and a table of four-character-code chunks.

mod checksum;
mod names;
mod reflection;
mod signature;

use bundle_fairy_core::{Error, Result};

use crate::token::u32_at;
pub use checksum::checksum;
pub use reflection::{
    Binding, BindingKind, BufferKind, ConstantBuffer, Member, Reflection, Type, TypeClass,
    Variable, VariableType, ViewDimension,
};
pub use signature::{
    ComponentType, Signature, SignatureElement, SignatureLayout, SignatureSemantic,
};

/// Magic, checksum, container version, total size and chunk count.
const HEADER: usize = 32;
const VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk<'a> {
    pub tag: [u8; 4],
    pub data: &'a [u8],
}

/// Splits a DXBC blob into chunks. The checksum is not verified.
pub fn chunks(input: &[u8]) -> Result<Vec<Chunk<'_>>> {
    if !input.starts_with(b"DXBC") {
        return Err(Error::Malformed("not a DXBC container".into()));
    }
    let count = field(input, 28)? as usize;
    let mut chunks = Vec::new();
    for index in 0..count {
        let entry = index
            .checked_mul(4)
            .and_then(|offset| offset.checked_add(HEADER))
            .ok_or_else(truncated)?;
        let start = field(input, entry)? as usize;
        let size = field(input, start.checked_add(4).ok_or_else(truncated)?)? as usize;
        let tag = field(input, start)?.to_le_bytes();
        let data = input
            .get(start + 8..)
            .and_then(|rest| rest.get(..size))
            .ok_or_else(truncated)?;
        chunks.push(Chunk { tag, data });
    }
    Ok(chunks)
}

/// Writes a DXBC blob holding `chunks` in order, with a correct checksum.
pub fn build(chunks: &[Chunk]) -> Result<Vec<u8>> {
    let mut start = HEADER + chunks.len() * 4;
    let mut offsets = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        offsets.push(size(start)?);
        start += 8 + chunk.data.len();
    }
    let mut out = Vec::with_capacity(start);
    out.extend(b"DXBC");
    out.extend([0; 16]);
    for value in [VERSION, size(start)?, size(chunks.len())?] {
        out.extend(value.to_le_bytes());
    }
    for offset in offsets {
        out.extend(offset.to_le_bytes());
    }
    for chunk in chunks {
        out.extend(chunk.tag);
        out.extend(size(chunk.data.len())?.to_le_bytes());
        out.extend(chunk.data);
    }
    let sum = checksum(&out)?;
    if let Some(slot) = out.get_mut(4..20) {
        slot.copy_from_slice(&sum);
    }
    Ok(out)
}

/// The checksum stored in a DXBC blob.
pub fn stored_checksum(input: &[u8]) -> Result<[u8; 16]> {
    input
        .get(4..)
        .and_then(|rest| rest.first_chunk())
        .copied()
        .ok_or_else(truncated)
}

fn size(value: usize) -> Result<u32> {
    u32::try_from(value).map_err(|_| Error::LimitExceeded("DXBC container over 4 GiB".into()))
}

fn field(input: &[u8], offset: usize) -> Result<u32> {
    u32_at(input, offset).ok_or_else(truncated)
}

fn truncated() -> Error {
    Error::Malformed("truncated DXBC container".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_chunks_and_rejects_truncation() {
        let built = [
            Chunk {
                tag: *b"SHEX",
                data: &[1, 2, 3, 4],
            },
            Chunk {
                tag: *b"STAT",
                data: &[5; 8],
            },
        ];
        let blob = build(&built).unwrap();
        assert_eq!(chunks(&blob).unwrap(), built);
        assert_eq!(stored_checksum(&blob).unwrap(), checksum(&blob).unwrap());
        for len in 0..blob.len() {
            assert!(chunks(&blob[..len]).is_err());
        }
    }
}
