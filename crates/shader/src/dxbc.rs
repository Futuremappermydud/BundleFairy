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
    let table_end = count
        .checked_mul(4)
        .and_then(|bytes| bytes.checked_add(HEADER))
        .ok_or_else(truncated)?;
    if table_end > input.len() {
        return Err(truncated());
    }
    let mut chunks = Vec::with_capacity(count);
    let mut ranges = Vec::with_capacity(count);
    for index in 0..count {
        let entry = index
            .checked_mul(4)
            .and_then(|offset| offset.checked_add(HEADER))
            .ok_or_else(truncated)?;
        let start = field(input, entry)? as usize;
        if start < table_end {
            return Err(Error::Malformed("DXBC chunk overlaps header table".into()));
        }
        let size = field(input, start.checked_add(4).ok_or_else(truncated)?)? as usize;
        let tag = field(input, start)?.to_le_bytes();
        let data_start = start.checked_add(8).ok_or_else(truncated)?;
        let end = data_start.checked_add(size).ok_or_else(truncated)?;
        let data = input.get(data_start..end).ok_or_else(truncated)?;
        ranges.push((start, end));
        chunks.push(Chunk { tag, data });
    }
    ranges.sort_unstable();
    for pair in ranges.windows(2) {
        if let [prev, next] = pair
            && next.0 < prev.1
        {
            return Err(Error::Malformed("overlapping DXBC chunks".into()));
        }
    }
    Ok(chunks)
}

/// Writes a DXBC blob holding `chunks` in order, with a correct checksum.
pub fn build(chunks: &[Chunk]) -> Result<Vec<u8>> {
    let mut start = chunks
        .len()
        .checked_mul(4)
        .and_then(|bytes| bytes.checked_add(HEADER))
        .ok_or_else(too_large)?;
    let mut offsets = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        offsets.push(size(start)?);
        let entry = chunk.data.len().checked_add(8).ok_or_else(too_large)?;
        start = start.checked_add(entry).ok_or_else(too_large)?;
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
    u32::try_from(value).map_err(|_| too_large())
}

fn too_large() -> Error {
    Error::LimitExceeded("DXBC container over 4 GiB".into())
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

    #[test]
    fn rejects_overlapping_chunks() {
        let count: u32 = 32;
        let payload = vec![0u8; 64];
        let table_end = HEADER + count as usize * 4;
        let mut blob = Vec::with_capacity(table_end + 8 + payload.len());
        blob.extend(b"DXBC");
        blob.extend([0; 16]);
        blob.extend(VERSION.to_le_bytes());
        blob.extend(((table_end + 8 + payload.len()) as u32).to_le_bytes());
        blob.extend(count.to_le_bytes());
        for _ in 0..count {
            blob.extend((table_end as u32).to_le_bytes());
        }
        blob.extend(b"SHEX");
        blob.extend((payload.len() as u32).to_le_bytes());
        blob.extend(&payload);
        assert!(matches!(chunks(&blob), Err(Error::Malformed(_))));

        // Partial overlap between two distinct chunks.
        let count: u32 = 2;
        let table_end = HEADER + count as usize * 4;
        let mut partial = Vec::new();
        partial.extend(b"DXBC");
        partial.extend([0; 16]);
        partial.extend(VERSION.to_le_bytes());
        partial.extend((table_end as u32 + 24).to_le_bytes());
        partial.extend(count.to_le_bytes());
        partial.extend((table_end as u32).to_le_bytes());
        partial.extend((table_end as u32 + 12).to_le_bytes());
        partial.extend(b"SHEX");
        partial.extend(8u32.to_le_bytes());
        partial.extend([0u8; 8]);
        partial.extend(b"STAT");
        partial.extend(0u32.to_le_bytes());
        assert!(matches!(chunks(&partial), Err(Error::Malformed(_))));
    }

    #[test]
    fn rejects_header_overlap_and_huge_chunk_count() {
        let mut header_overlap = Vec::new();
        header_overlap.extend(b"DXBC");
        header_overlap.extend([0; 16]);
        header_overlap.extend(VERSION.to_le_bytes());
        header_overlap.extend(36u32.to_le_bytes());
        header_overlap.extend(1u32.to_le_bytes());
        header_overlap.extend(0u32.to_le_bytes());
        assert!(matches!(chunks(&header_overlap), Err(Error::Malformed(_))));

        let mut huge_count = Vec::new();
        huge_count.extend(b"DXBC");
        huge_count.extend([0; 16]);
        huge_count.extend(VERSION.to_le_bytes());
        huge_count.extend(32u32.to_le_bytes());
        huge_count.extend(u32::MAX.to_le_bytes());
        assert!(matches!(chunks(&huge_count), Err(Error::Malformed(_))));
    }
}
