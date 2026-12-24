use bundle_fairy_core::{Error, Limits, Result};

use crate::reader::Reader;

const COMPRESSION_MASK: u32 = 0x3f;
const INFO_AT_END: u32 = 0x80;
const PADDED_BLOCKS: u32 = 0x200;

/// A decompressed `UnityFS` bundle.
#[derive(Debug)]
pub struct Bundle {
    pub format: u32,
    /// Editor version in the bundle header, such as `2019.3.15f1`.
    pub unity_version: String,
    pub files: Vec<BundleFile>,
    data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct BundleFile {
    pub path: String,
    pub flags: u32,
    offset: usize,
    size: usize,
}

struct Block {
    unpacked: u32,
    packed: u32,
    flags: u32,
}

impl Bundle {
    pub const MAGIC: &'static [u8] = b"UnityFS\0";

    pub fn parse(input: &[u8], limits: &Limits) -> Result<Self> {
        limits.check_input(input.len())?;
        if !input.starts_with(Self::MAGIC) {
            return Err(Error::Malformed("not a UnityFS bundle".into()));
        }
        let mut reader = Reader::new(input);
        reader.take(Self::MAGIC.len())?;
        let format = reader.u32_be()?;
        if !(6..=8).contains(&format) {
            return Err(Error::Unsupported(format!("UnityFS format {format}")));
        }
        reader.cstr()?; // Minimum player version.
        let unity_version = reader.cstr()?;
        reader.u64_be()?; // File size.
        let packed_info = reader.u32_be()?;
        let unpacked_info = reader.u32_be()?;
        let flags = reader.u32_be()?;
        if format >= 7 {
            reader.align(16)?;
        }

        let info = if flags & INFO_AT_END != 0 {
            input
                .len()
                .checked_sub(packed_info as usize)
                .and_then(|start| input.get(start..))
                .ok_or_else(|| Error::Malformed("block info is out of bounds".into()))?
        } else {
            reader.take(packed_info as usize)?
        };
        limits.check_unpacked(u64::from(unpacked_info))?;
        let mut info_bytes = Vec::new();
        unpack(info, unpacked_info, flags, &mut info_bytes)?;
        if flags & PADDED_BLOCKS != 0 {
            reader.align(16)?;
        }

        let mut info = Reader::new(&info_bytes);
        info.take(16)?; // Content hash.
        let mut blocks = Vec::new();
        let mut total = 0u64;
        for _ in 0..info.u32_be()? {
            let block = Block {
                unpacked: info.u32_be()?,
                packed: info.u32_be()?,
                flags: u32::from(info.u16_be()?),
            };
            total += u64::from(block.unpacked);
            limits.check_unpacked(total)?;
            blocks.push(block);
        }

        let mut data = Vec::new();
        for block in blocks {
            let packed = reader.take(block.packed as usize)?;
            unpack(packed, block.unpacked, block.flags, &mut data)?;
        }

        let mut files = Vec::new();
        for _ in 0..info.u32_be()? {
            let offset = info.u64_be()?;
            let size = info.u64_be()?;
            let flags = info.u32_be()?;
            let path = info.cstr()?;
            if offset
                .checked_add(size)
                .is_none_or(|end| end > data.len() as u64)
            {
                return Err(Error::Malformed(format!("{path} is out of bounds")));
            }
            files.push(BundleFile {
                path,
                flags,
                offset: offset as usize,
                size: size as usize,
            });
        }
        Ok(Self {
            format,
            unity_version,
            files,
            data,
        })
    }

    pub fn contents(&self, file: &BundleFile) -> &[u8] {
        self.data
            .get(file.offset..)
            .and_then(|rest| rest.get(..file.size))
            .unwrap_or_default()
    }
}

/// Appends exactly `unpacked` bytes to `out`, or fails.
fn unpack(packed: &[u8], unpacked: u32, flags: u32, out: &mut Vec<u8>) -> Result<()> {
    let expected = unpacked as usize;
    let bytes = match flags & COMPRESSION_MASK {
        0 => packed.to_vec(),
        1 => {
            let mut bytes = Vec::new();
            let options = lzma_rs::decompress::Options {
                unpacked_size: lzma_rs::decompress::UnpackedSize::UseProvided(Some(u64::from(
                    unpacked,
                ))),
                ..Default::default()
            };
            lzma_rs::lzma_decompress_with_options(&mut &*packed, &mut bytes, &options)
                .map_err(|error| Error::Malformed(format!("LZMA block: {error:?}")))?;
            bytes
        }
        2 | 3 => lz4_flex::block::decompress(packed, expected)
            .map_err(|error| Error::Malformed(format!("LZ4 block: {error}")))?,
        other => return Err(Error::Unsupported(format!("block compression {other}"))),
    };
    if bytes.len() != expected {
        return Err(Error::Malformed(format!(
            "block unpacked to {} bytes, expected {expected}",
            bytes.len()
        )));
    }
    out.extend_from_slice(&bytes);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundle(blocks: &[(u32, Vec<u8>, u16)], file_size: u64) -> Vec<u8> {
        let mut info = vec![0; 16];
        info.extend((blocks.len() as u32).to_be_bytes());
        for (unpacked, packed, flags) in blocks {
            info.extend(unpacked.to_be_bytes());
            info.extend((packed.len() as u32).to_be_bytes());
            info.extend(flags.to_be_bytes());
        }
        info.extend(1u32.to_be_bytes());
        info.extend(0u64.to_be_bytes());
        info.extend(file_size.to_be_bytes());
        info.extend(4u32.to_be_bytes());
        info.extend(b"CAB-test\0");

        let mut out = Bundle::MAGIC.to_vec();
        out.extend(6u32.to_be_bytes());
        out.extend(b"5.x.x\x002019.4.28f1\0");
        out.extend(0u64.to_be_bytes());
        out.extend((info.len() as u32).to_be_bytes());
        out.extend((info.len() as u32).to_be_bytes());
        out.extend(0x40u32.to_be_bytes());
        out.extend(info);
        for (_, packed, _) in blocks {
            out.extend(packed);
        }
        out
    }

    #[test]
    fn joins_blocks_with_different_compression() {
        let lz4 = lz4_flex::block::compress(b"world world world");
        let input = bundle(&[(6, b"hello ".to_vec(), 0), (17, lz4, 3)], 23);
        let parsed = Bundle::parse(&input, &Limits::default()).unwrap();
        assert_eq!(parsed.unity_version, "2019.4.28f1");
        assert_eq!(parsed.files[0].path, "CAB-test");
        assert_eq!(
            parsed.contents(&parsed.files[0]),
            b"hello world world world"
        );
    }

    #[test]
    fn every_truncation_is_an_error() {
        let input = bundle(&[(5, b"hello".to_vec(), 0)], 5);
        for len in 0..input.len() {
            assert!(Bundle::parse(&input[..len], &Limits::default()).is_err());
        }
    }

    #[test]
    fn rejects_out_of_bounds_files() {
        let input = bundle(&[(5, b"hello".to_vec(), 0)], 6);
        let error = Bundle::parse(&input, &Limits::default()).unwrap_err();
        assert!(matches!(error, Error::Malformed(_)));
    }

    #[test]
    fn rejects_bombs_before_unpacking() {
        let input = bundle(&[(u32::MAX, vec![0], 3)], 0);
        let error = Bundle::parse(&input, &Limits::default()).unwrap_err();
        assert!(matches!(error, Error::LimitExceeded(_)));
    }
}
