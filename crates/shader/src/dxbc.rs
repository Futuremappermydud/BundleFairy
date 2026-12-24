//! The DXBC container: a table of four-character-code chunks.

use bundle_fairy_core::{Error, Result};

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
    let count = u32_at(input, 28)? as usize;
    let mut chunks = Vec::new();
    for index in 0..count {
        let entry = index
            .checked_mul(4)
            .and_then(|offset| offset.checked_add(32))
            .ok_or_else(truncated)?;
        let start = u32_at(input, entry)? as usize;
        let size = u32_at(input, start.checked_add(4).ok_or_else(truncated)?)? as usize;
        let tag = u32_at(input, start)?.to_le_bytes();
        let data = input
            .get(start + 8..)
            .and_then(|rest| rest.get(..size))
            .ok_or_else(truncated)?;
        chunks.push(Chunk { tag, data });
    }
    Ok(chunks)
}

fn u32_at(input: &[u8], offset: usize) -> Result<u32> {
    input
        .get(offset..)
        .and_then(|rest| rest.first_chunk::<4>())
        .map(|bytes| u32::from_le_bytes(*bytes))
        .ok_or_else(truncated)
}

fn truncated() -> Error {
    Error::Malformed("truncated DXBC container".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_chunks_and_rejects_truncation() {
        let mut blob = b"DXBC".to_vec();
        blob.extend([0; 16]); // Checksum.
        blob.extend(1u32.to_le_bytes());
        blob.extend(48u32.to_le_bytes());
        blob.extend(1u32.to_le_bytes());
        blob.extend(36u32.to_le_bytes());
        blob.extend(b"SHEX");
        blob.extend(4u32.to_le_bytes());
        blob.extend([1, 2, 3, 4]);
        let parsed = chunks(&blob).unwrap();
        assert_eq!(&parsed[0].tag, b"SHEX");
        assert_eq!(parsed[0].data, [1, 2, 3, 4]);
        for len in 0..blob.len() {
            assert!(chunks(&blob[..len]).is_err());
        }
    }
}
