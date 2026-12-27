use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
    ops::Range,
};

use std::io::Write as _;

use bundle_fairy_core::{Error, Limits, Result};
use lzma_rust2::{LzmaOptions, LzmaWriter};

use crate::{lzma, reader::Reader};

mod dense;

// The LZ4 encoder picks different matches on 32-bit targets, which would break
// the promise that output is the same everywhere.
#[cfg(not(target_pointer_width = "64"))]
compile_error!("bundle output is only deterministic on 64-bit targets");

const COMPRESSION_MASK: u32 = 0x3f;
const LZMA: u32 = 1;
const LZ4: u32 = 2;

// Header flags.
const INFO_HAS_DIRECTORY: u32 = 0x40;
const INFO_AT_END: u32 = 0x80;
const PADDED_BLOCKS: u32 = 0x200;

/// Block flag: the block is one stream rather than a randomly accessible chunk.
const STREAMED: u32 = 0x40;

/// Chunk size Unity uses for LZ4.
const LZ4_BLOCK: usize = 128 << 10;
/// Unity stores uncompressed data as one block unless its size needs 64 bits.
const STREAMED_BLOCK: usize = u32::MAX as usize;

const LZMA_DICTIONARY: u32 = 512 << 10;

/// How [`Bundle::write`] stores a bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    None,
    Lz4,
    /// The same UnityFS block format, with an extra search for shorter encodings.
    Lz4Dense,
    /// One stream over everything, as Unity's default. Much smaller, but slow to
    /// write and for the game to load.
    Lzma,
}

/// The pieces of a replacement file in order. Unchanged payloads can
/// point into the source bundle until the writer has compressed them.
#[derive(Default)]
pub struct FileParts<'a> {
    parts: Vec<Cow<'a, [u8]>>,
    len: usize,
}

impl<'a> FileParts<'a> {
    pub fn push(&mut self, bytes: Cow<'a, [u8]>) {
        if !bytes.is_empty() {
            self.len += bytes.len();
            self.parts.push(bytes);
        }
    }

    pub fn chunks(&self) -> impl Iterator<Item = &[u8]> {
        self.parts.iter().map(AsRef::as_ref)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }
}

/// A decompressed `UnityFS` bundle.
#[derive(Debug)]
pub struct Bundle {
    pub format: u32,
    /// Oldest player that can load the bundle. In practice always `5.x.x`.
    pub player_version: String,
    /// Editor version in the bundle header, such as `2019.3.15f1`.
    pub unity_version: String,
    /// Layout flags from the header, without the compression type.
    pub flags: u32,
    pub files: Vec<BundleFile>,
    data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct BundleFile {
    pub path: String,
    pub flags: u32,
    data: FileData,
}

#[derive(Debug, Clone)]
enum FileData {
    /// Bytes of [`Bundle::data`].
    Original(Range<usize>),
    Replaced(Vec<u8>),
}

struct Block {
    unpacked: u32,
    packed: u32,
    flags: u32,
}

impl Bundle {
    pub const MAGIC: &'static [u8] = b"UnityFS\0";

    pub fn parse(input: &[u8], limits: &Limits) -> Result<Self> {
        Self::parse_into(input, limits, Vec::new())
    }

    fn parse_into(input: &[u8], limits: &Limits, mut data: Vec<u8>) -> Result<Self> {
        limits.check_input(input.len())?;
        if !input.starts_with(Self::MAGIC) {
            return Err(Error::Malformed("not a UnityFS bundle".into()));
        }
        let mut reader = Reader::new(input);
        reader.take(Self::MAGIC.len())?;
        let format = reader.u32_be()?;
        check_format(format)?;
        let player_version = text(&mut reader)?;
        let unity_version = text(&mut reader)?;
        let file_size = reader.u64_be()?;
        let packed_info = reader.u32_be()?;
        let unpacked_info = reader.u32_be()?;
        let header_flags = reader.u32_be()?;
        let flags = header_flags & !COMPRESSION_MASK;
        check_flags(format, flags)?;
        if format >= 7 {
            reader.align(16)?;
        }

        // The header's size, not the input's, locates block info at the end.
        let file = usize::try_from(file_size)
            .ok()
            .and_then(|size| input.get(..size))
            .ok_or_else(|| {
                Error::Malformed(format!(
                    "bundle is cut short: {} of {file_size} bytes",
                    input.len()
                ))
            })?;
        let info = if flags & INFO_AT_END != 0 {
            file.len()
                .checked_sub(packed_info as usize)
                .and_then(|start| file.get(start..))
                .ok_or_else(|| Error::Malformed("block info is out of bounds".into()))?
        } else {
            reader.take(packed_info as usize)?
        };
        limits.check_unpacked(u64::from(unpacked_info))?;
        let mut info_bytes = Vec::new();
        unpack(info, unpacked_info, header_flags, &mut info_bytes)?;
        if flags & PADDED_BLOCKS != 0 {
            reader.align(16)?;
        }

        let mut info = Reader::new(&info_bytes);
        info.take(16)?; // Data hash. Unity leaves it zero and does not use it.
        let mut blocks = Vec::new();
        let mut total = 0u64;
        for _ in 0..info.u32_be()? {
            let block = Block {
                unpacked: info.u32_be()?,
                packed: info.u32_be()?,
                flags: u32::from(info.u16_be()?),
            };
            // Unknown flags include vendor-specific encryption.
            if block.flags & !(COMPRESSION_MASK | STREAMED) != 0 {
                return Err(Error::Unsupported(format!(
                    "block flags {:#x}",
                    block.flags
                )));
            }
            total += u64::from(block.unpacked);
            limits.check_unpacked(total)?;
            blocks.push(block);
        }

        data.clear();
        data.try_reserve_exact(total as usize)
            .map_err(|_| Error::LimitExceeded("bundle data".into()))?;
        for block in blocks {
            let packed = reader.take(block.packed as usize)?;
            unpack(packed, block.unpacked, block.flags, &mut data)?;
        }

        let mut files = Vec::new();
        let mut previous_end = 0;
        for _ in 0..info.u32_be()? {
            let offset = info.u64_be()?;
            let size = info.u64_be()?;
            let flags = info.u32_be()?;
            let path = text(&mut info)?;
            let end = offset
                .checked_add(size)
                .filter(|end| *end <= data.len() as u64)
                .ok_or_else(|| Error::Malformed(format!("{path} is out of bounds")))?;
            // Overlaps would also let a small bundle grow without limit when written.
            if offset < previous_end {
                return Err(Error::Malformed(format!("{path} overlaps another file")));
            }
            previous_end = end;
            files.push(BundleFile {
                path,
                flags,
                data: FileData::Original(offset as usize..end as usize),
            });
        }
        check_paths(&files)?;
        Ok(Self {
            format,
            player_version,
            unity_version,
            flags,
            files,
            data,
        })
    }

    /// Bytes of one of this bundle's own files.
    pub fn contents<'a>(&'a self, file: &'a BundleFile) -> &'a [u8] {
        self.stored(file).unwrap_or_default()
    }

    fn stored<'a>(&'a self, file: &'a BundleFile) -> Option<&'a [u8]> {
        match &file.data {
            FileData::Original(range) => self.data.get(range.clone()),
            FileData::Replaced(bytes) => Some(bytes),
        }
    }

    /// Replaces the contents of the file at `path`. The length may change.
    pub fn replace(&mut self, path: &str, contents: Vec<u8>) -> Result<()> {
        let file = self
            .files
            .iter_mut()
            .find(|file| file.path == path)
            .ok_or_else(|| Error::Malformed(format!("bundle has no file {path}")))?;
        file.data = FileData::Replaced(contents);
        Ok(())
    }

    /// Release the bundle and return its empty data buffer for reuse.
    pub fn into_buffer(mut self) -> Vec<u8> {
        self.data.clear();
        self.data
    }

    /// Parse another bundle, reusing this one's decompressed storage.
    /// Used to read back the result and to process successive ZIP members.
    pub fn reparse(self, input: &[u8], limits: &Limits) -> Result<Self> {
        drop(self.files);
        Self::parse_into(input, limits, self.data)
    }

    /// Serializes the bundle. Everything but the compression is kept.
    pub fn write(&self, compression: Compression) -> Result<Vec<u8>> {
        self.write_replacing(compression, BTreeMap::new())
    }

    /// Like [`Bundle::write`], with files supplied in pieces. A block can
    /// cross any number of file or piece boundaries.
    pub fn write_replacing(
        &self,
        compression: Compression,
        replacements: BTreeMap<String, FileParts<'_>>,
    ) -> Result<Vec<u8>> {
        check_format(self.format)?;
        check_flags(self.format, self.flags)?;
        check_paths(&self.files)?;
        let mut contents = Vec::new();
        let mut sizes = Vec::with_capacity(self.files.len());
        let mut replaced = 0;
        for file in &self.files {
            if let Some(parts) = replacements.get(&file.path) {
                replaced += 1;
                sizes.push(parts.len() as u64);
                contents.extend(parts.chunks());
            } else {
                let bytes = self.stored(file).ok_or_else(|| {
                    Error::Malformed(format!("{} belongs to another bundle", file.path))
                })?;
                sizes.push(bytes.len() as u64);
                contents.push(bytes);
            }
        }
        if replaced != replacements.len() {
            return Err(Error::Malformed(
                "replacement for unknown bundle file".into(),
            ));
        }

        let (blocks, mut data) = match compression {
            Compression::None => store(&contents)?,
            Compression::Lz4 | Compression::Lz4Dense => compress(&contents, compression)?,
            Compression::Lzma => compress_lzma(&contents)?,
        };

        let mut info = vec![0; 16]; // Data hash, zero as in Unity's own output.
        info.extend(size_u32("block count", blocks.len())?.to_be_bytes());
        for block in &blocks {
            info.extend(block.unpacked.to_be_bytes());
            info.extend(block.packed.to_be_bytes());
            info.extend((block.flags as u16).to_be_bytes());
        }
        info.extend(size_u32("file count", self.files.len())?.to_be_bytes());
        let mut offset = 0u64;
        for (file, size) in self.files.iter().zip(sizes) {
            info.extend(offset.to_be_bytes());
            info.extend(size.to_be_bytes());
            info.extend(file.flags.to_be_bytes());
            push_text(&mut info, &file.path)?;
            offset += size;
        }
        let unpacked_info = size_u32("block info", info.len())?;
        let (info, info_compression) = match compression {
            Compression::None => (info, 0),
            Compression::Lz4 | Compression::Lz4Dense | Compression::Lzma => pack_lz4(info),
        };

        let mut out = Vec::new();
        out.extend(Self::MAGIC);
        out.extend(self.format.to_be_bytes());
        push_text(&mut out, &self.player_version)?;
        push_text(&mut out, &self.unity_version)?;
        let size_at = out.len();
        out.extend([0; 8]); // File size, filled in below.
        out.extend(size_u32("block info", info.len())?.to_be_bytes());
        out.extend(unpacked_info.to_be_bytes());
        out.extend((self.flags | info_compression).to_be_bytes());
        if self.format >= 7 {
            pad(&mut out);
        }
        let info_at_end = self.flags & INFO_AT_END != 0;
        if !info_at_end {
            out.extend(&info);
        }
        if self.flags & PADDED_BLOCKS != 0 {
            pad(&mut out);
        }
        // Insert the small header into the payload buffer. Allocating a
        // second bundle here would double the memory used by the writer.
        data.reserve_exact(out.len() + if info_at_end { info.len() } else { 0 });
        data.splice(..0, out);
        if info_at_end {
            data.extend_from_slice(&info);
        }
        let size = (data.len() as u64).to_be_bytes();
        if let Some(field) = data.get_mut(size_at..size_at + size.len()) {
            field.copy_from_slice(&size);
        }
        data.shrink_to_fit();
        Ok(data)
    }
}

fn check_format(format: u32) -> Result<()> {
    if !(6..=8).contains(&format) {
        return Err(Error::Unsupported(format!("UnityFS format {format}")));
    }
    Ok(())
}

/// Accepts only flags whose effect on the layout is known.
fn check_flags(format: u32, flags: u32) -> Result<()> {
    let mut known = INFO_HAS_DIRECTORY | INFO_AT_END;
    if format >= 7 {
        known |= PADDED_BLOCKS;
    }
    if flags & INFO_HAS_DIRECTORY == 0 || flags & !known != 0 {
        return Err(Error::Unsupported(format!(
            "UnityFS format {format} with flags {flags:#x}"
        )));
    }
    Ok(())
}

fn check_paths(files: &[BundleFile]) -> Result<()> {
    let mut seen = HashSet::new();
    match files.iter().find(|file| !seen.insert(&file.path)) {
        Some(file) => Err(Error::Malformed(format!("two files named {}", file.path))),
        None => Ok(()),
    }
}

/// Reads a string that must survive being written back.
fn text(reader: &mut Reader) -> Result<String> {
    let text = reader.cstr()?;
    if text.contains(char::REPLACEMENT_CHARACTER) {
        return Err(Error::Malformed(format!("{text:?} is not UTF-8")));
    }
    Ok(text)
}

fn push_text(out: &mut Vec<u8>, text: &str) -> Result<()> {
    if text.contains('\0') {
        return Err(Error::Malformed(format!("{text:?} contains a null byte")));
    }
    out.extend(text.as_bytes());
    out.push(0);
    Ok(())
}

fn pad(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(16), 0);
}

fn size_u32(what: &str, size: usize) -> Result<u32> {
    u32::try_from(size)
        .map_err(|_| Error::LimitExceeded(format!("{what} {size} does not fit UnityFS")))
}

fn store(contents: &[&[u8]]) -> Result<(Vec<Block>, Vec<u8>)> {
    let data = contents.concat();
    let blocks = data
        .chunks(STREAMED_BLOCK)
        .map(|chunk| {
            let size = size_u32("block", chunk.len())?;
            Ok(Block {
                unpacked: size,
                packed: size,
                flags: STREAMED,
            })
        })
        .collect::<Result<_>>()?;
    Ok((blocks, data))
}

/// Packs the joined files as one LZMA block: properties, dictionary size, then
/// the stream, with Unity's settings.
fn compress_lzma(contents: &[&[u8]]) -> Result<(Vec<Block>, Vec<u8>)> {
    let failed = |error: std::io::Error| Error::Malformed(format!("LZMA block: {error}"));
    let total: usize = contents.iter().map(|file| file.len()).sum();
    let unpacked = size_u32("LZMA block", total)?;
    let mut options = LzmaOptions::with_preset(6);
    (options.lc, options.lp, options.pb) = (3, 0, 2);
    options.dict_size = LZMA_DICTIONARY;
    let mut data = vec![0x5d]; // lc, lp and pb in one byte.
    data.extend(LZMA_DICTIONARY.to_le_bytes());
    let mut writer = LzmaWriter::new_no_header(data, &options, false).map_err(failed)?;
    for part in contents {
        writer.write_all(part).map_err(failed)?;
    }
    let data = writer.finish().map_err(failed)?;
    let block = Block {
        unpacked,
        packed: size_u32("LZMA block", data.len())?,
        flags: STREAMED | LZMA,
    };
    Ok((vec![block], data))
}

/// Compresses fixed-size chunks of the joined files, which chunks may span.
fn compress(contents: &[&[u8]], compression: Compression) -> Result<(Vec<Block>, Vec<u8>)> {
    let mut blocks = Vec::new();
    // No block can grow. Reserve the maximum once to avoid reallocating
    // (and briefly holding two copies of) a large compressed payload.
    let total: usize = contents.iter().map(|file| file.len()).sum();
    let mut data = Vec::with_capacity(total);
    let mut scratch = vec![0; lz4_flex::block::get_maximum_output_size(total.min(LZ4_BLOCK))];
    let mut search = (compression == Compression::Lz4Dense).then(dense::Search::new);
    let mut flush = |chunk: &[u8]| -> Result<()> {
        let len = lz4_flex::block::compress_into(chunk, &mut scratch)
            .map_err(|error| Error::Malformed(format!("LZ4 block: {error}")))?;
        let mut packed = scratch.get(..len).filter(|bytes| bytes.len() < chunk.len());
        // Skip tiny, incompressible and already highly compressed chunks.
        if let Some(search) = &mut search
            && chunk.len() >= 4096
            && len < chunk.len()
            && len > chunk.len() / 16
            && let Some(smaller) = search.smaller(chunk, len)
        {
            packed = Some(smaller);
        }
        let flags = if packed.is_some() { LZ4 } else { 0 };
        let packed = packed.unwrap_or(chunk);
        blocks.push(Block {
            unpacked: size_u32("block", chunk.len())?,
            packed: size_u32("block", packed.len())?,
            flags,
        });
        data.extend_from_slice(packed);
        Ok(())
    };
    let mut chunk = Vec::new();
    for mut rest in contents.iter().copied() {
        while !rest.is_empty() {
            if chunk.is_empty()
                && let Some((whole, tail)) = rest.split_at_checked(LZ4_BLOCK)
            {
                flush(whole)?;
                rest = tail;
                continue;
            }
            let (head, tail) = rest.split_at(rest.len().min(LZ4_BLOCK - chunk.len()));
            chunk.extend_from_slice(head);
            rest = tail;
            if chunk.len() == LZ4_BLOCK {
                flush(&chunk)?;
                chunk.clear();
            }
        }
    }
    if !chunk.is_empty() {
        flush(&chunk)?;
    }
    Ok((blocks, data))
}

/// Returns LZ4 data, or the input when LZ4 does not shrink it, and its type.
fn pack_lz4(bytes: Vec<u8>) -> (Vec<u8>, u32) {
    let packed = lz4_flex::block::compress(&bytes);
    if packed.len() < bytes.len() {
        (packed, LZ4)
    } else {
        (bytes, 0)
    }
}

/// Appends exactly `unpacked` bytes to `out`, or fails.
fn unpack(packed: &[u8], unpacked: u32, flags: u32, out: &mut Vec<u8>) -> Result<()> {
    let expected = unpacked as usize;
    let start = out.len();
    let actual = match flags & COMPRESSION_MASK {
        0 => {
            if packed.len() == expected {
                out.extend_from_slice(packed);
            }
            packed.len()
        }
        1 => {
            out.resize(start + expected, 0);
            lzma::unpack(packed, out.get_mut(start..).unwrap_or_default())?;
            expected
        }
        2 | 3 => {
            out.resize(start + expected, 0);
            let dest = out
                .get_mut(start..)
                .ok_or_else(|| Error::Malformed("LZ4 block".into()))?;
            lz4_flex::block::decompress_into(packed, dest)
                .map_err(|error| Error::Malformed(format!("LZ4 block: {error}")))?
        }
        other => return Err(Error::Unsupported(format!("block compression {other}"))),
    };
    if actual != expected {
        return Err(Error::Malformed(format!(
            "block unpacked to {actual} bytes, expected {expected}",
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PADDED: u32 = INFO_HAS_DIRECTORY | PADDED_BLOCKS;
    /// Every supported format with every layout it allows.
    const LAYOUTS: &[(u32, u32)] = &[
        (6, INFO_HAS_DIRECTORY),
        (6, INFO_HAS_DIRECTORY | INFO_AT_END),
        (7, INFO_HAS_DIRECTORY),
        (7, INFO_HAS_DIRECTORY | INFO_AT_END),
        (7, PADDED),
        (7, PADDED | INFO_AT_END),
        (8, INFO_HAS_DIRECTORY),
        (8, INFO_HAS_DIRECTORY | INFO_AT_END),
        (8, PADDED),
        (8, PADDED | INFO_AT_END),
    ];

    /// Hand-built input, independent of the writer.
    struct Input<'a> {
        format: u32,
        flags: u32,
        blocks: &'a [(u32, &'a [u8], u16)],
        files: &'a [(u64, u64, &'a [u8])],
        trailing: &'a [u8],
    }

    impl Default for Input<'_> {
        fn default() -> Self {
            Self {
                format: 6,
                flags: INFO_HAS_DIRECTORY,
                blocks: &[(5, b"hello", 0)],
                files: &[(0, 5, b"CAB-test")],
                trailing: b"",
            }
        }
    }

    impl Input<'_> {
        fn bytes(&self) -> Vec<u8> {
            let mut info = vec![0; 16];
            info.extend((self.blocks.len() as u32).to_be_bytes());
            for (unpacked, packed, flags) in self.blocks {
                info.extend(unpacked.to_be_bytes());
                info.extend((packed.len() as u32).to_be_bytes());
                info.extend(flags.to_be_bytes());
            }
            info.extend((self.files.len() as u32).to_be_bytes());
            for (offset, size, path) in self.files {
                info.extend(offset.to_be_bytes());
                info.extend(size.to_be_bytes());
                info.extend(4u32.to_be_bytes());
                info.extend(*path);
                info.push(0);
            }

            let mut out = Bundle::MAGIC.to_vec();
            out.extend(self.format.to_be_bytes());
            out.extend(b"5.x.x\x002019.4.28f1\0");
            let size_at = out.len();
            out.extend(0u64.to_be_bytes());
            out.extend((info.len() as u32).to_be_bytes());
            out.extend((info.len() as u32).to_be_bytes());
            out.extend(self.flags.to_be_bytes());
            let pad = |out: &mut Vec<u8>| {
                while !out.len().is_multiple_of(16) {
                    out.push(0);
                }
            };
            if self.format >= 7 {
                pad(&mut out);
            }
            if self.flags & 0x80 == 0 {
                out.extend(&info);
            }
            if self.flags & 0x200 != 0 {
                pad(&mut out);
            }
            for (_, packed, _) in self.blocks {
                out.extend(*packed);
            }
            if self.flags & 0x80 != 0 {
                out.extend(&info);
            }
            let size = out.len() as u64;
            out[size_at..size_at + 8].copy_from_slice(&size.to_be_bytes());
            out.extend(self.trailing);
            out
        }

        fn parse(&self) -> Result<Bundle> {
            parse(&self.bytes())
        }
    }

    fn parse(input: &[u8]) -> Result<Bundle> {
        Bundle::parse(input, &Limits::default())
    }

    fn sample(format: u32, flags: u32, contents: &[&[u8]]) -> Bundle {
        let files = contents
            .iter()
            .enumerate()
            .map(|(index, contents)| BundleFile {
                path: format!("CAB-{index}"),
                flags: index as u32 * 4,
                data: FileData::Replaced(contents.to_vec()),
            });
        Bundle {
            format,
            player_version: "5.x.x".into(),
            unity_version: "2021.3.16f1".into(),
            flags,
            files: files.collect(),
            data: Vec::new(),
        }
    }

    /// Bytes LZ4 cannot shrink.
    fn noise(len: usize) -> Vec<u8> {
        let mut state = 1u32;
        std::iter::repeat_with(|| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .take(len)
        .collect()
    }

    /// `(unpacked, packed, flags)` of each block, for bundles with info first.
    fn blocks(bundle: &[u8], compression: Compression) -> Vec<(u32, u32, u16)> {
        let mut reader = Reader::new(bundle);
        reader.take(12).unwrap();
        reader.cstr().unwrap();
        reader.cstr().unwrap();
        assert_eq!(reader.u64_be().unwrap(), bundle.len() as u64);
        let packed = reader.u32_be().unwrap();
        let unpacked = reader.u32_be().unwrap();
        assert!(packed <= unpacked);
        let flags = reader.u32_be().unwrap();
        if compression == Compression::None {
            assert_eq!(flags & COMPRESSION_MASK, 0);
        }
        reader.align(16).unwrap();
        let mut info = Vec::new();
        let packed = reader.take(packed as usize).unwrap();
        unpack(packed, unpacked, flags, &mut info).unwrap();
        let mut info = Reader::new(&info);
        assert_eq!(info.array::<16>().unwrap(), [0; 16]);
        (0..info.u32_be().unwrap())
            .map(|_| {
                (
                    info.u32_be().unwrap(),
                    info.u32_be().unwrap(),
                    info.u16_be().unwrap(),
                )
            })
            .collect()
    }

    fn assert_round_trip(bundle: &Bundle) {
        for compression in [
            Compression::None,
            Compression::Lz4,
            Compression::Lz4Dense,
            Compression::Lzma,
        ] {
            let written = bundle.write(compression).unwrap();
            assert_eq!(written, bundle.write(compression).unwrap());
            let parsed = parse(&written).unwrap();
            assert_eq!(parsed.format, bundle.format);
            assert_eq!(parsed.player_version, bundle.player_version);
            assert_eq!(parsed.unity_version, bundle.unity_version);
            assert_eq!(parsed.flags, bundle.flags);
            assert_eq!(parsed.files.len(), bundle.files.len());
            for (new, old) in parsed.files.iter().zip(&bundle.files) {
                assert_eq!((&new.path, new.flags), (&old.path, old.flags));
                assert!(parsed.contents(new) == bundle.contents(old));
            }
            // A second generation, now backed by parsed data, is identical.
            assert!(parsed.write(compression).unwrap() == written);
        }
    }

    #[test]
    fn joins_blocks_with_different_compression() {
        let lz4 = lz4_flex::block::compress(b"world world world");
        let lzma = [
            0x5d, 0x0, 0x0, 0x80, 0x0, 0x0, 0x10, 0xe8, 0x3d, 0xff, 0xff, 0xff, 0xff, 0xe0, 0x0,
            0x0, 0x0,
        ];
        let parsed = Input {
            blocks: &[(6, b"hello ", 0), (17, &lz4, 3), (3, &lzma, 0x41)],
            files: &[(0, 26, b"CAB-test")],
            ..Default::default()
        }
        .parse()
        .unwrap();
        assert_eq!(parsed.unity_version, "2019.4.28f1");
        assert_eq!(parsed.player_version, "5.x.x");
        assert_eq!(parsed.files[0].path, "CAB-test");
        assert_eq!(
            parsed.contents(&parsed.files[0]),
            b"hello world world world!!!"
        );
    }

    #[test]
    fn refuses_short_and_overlong_blocks() {
        let lzma = [
            0x5d, 0x0, 0x0, 0x80, 0x0, 0x0, 0x10, 0xe8, 0x3d, 0xff, 0xff, 0xff, 0xff, 0xe0, 0x0,
            0x0, 0x0,
        ];
        let lz4 = lz4_flex::block::compress(b"!!!");
        for (kind, data) in [(0, b"!!!".as_slice()), (1, &lzma), (2, &lz4), (3, &lz4)] {
            for wrong in [2, 4] {
                assert!(unpack(data, wrong, kind, &mut vec![42; 7]).is_err());
            }
            assert!(unpack(&data[..2], 3, kind, &mut Vec::new()).is_err());
        }
    }

    #[test]
    fn dense_blocks_survive_long_distances_and_file_boundaries() {
        let mut bytes = noise(65536);
        bytes.extend_from_within(1..32769);
        bytes.extend_from_within(0..32768);
        bytes.extend_from_within(..);
        let bundle = sample(7, PADDED, &[&bytes[..99], &bytes[99..]]);
        let fast = bundle.write(Compression::Lz4).unwrap();
        let dense = bundle.write(Compression::Lz4Dense).unwrap();
        assert!(dense.len() <= fast.len());
        assert_round_trip(&bundle);
    }

    #[test]
    fn dense_lz4_finds_short_repeats_in_otherwise_unrelated_records() {
        let mut bytes = noise(LZ4_BLOCK);
        for (index, record) in bytes.as_chunks_mut::<16>().0.iter_mut().enumerate() {
            record[..8].copy_from_slice(&(index as u64 % 137).to_le_bytes());
        }
        let bundle = sample(8, PADDED, &[&bytes]);
        let fast = bundle.write(Compression::Lz4).unwrap();
        let dense = bundle.write(Compression::Lz4Dense).unwrap();
        assert!(dense.len() < fast.len());
        assert_round_trip(&bundle);
    }

    #[test]
    fn reads_and_writes_every_layout() {
        for &(format, flags) in LAYOUTS {
            let input = Input {
                format,
                flags,
                ..Default::default()
            };
            let parsed = input.parse().unwrap();
            assert_eq!(parsed.contents(&parsed.files[0]), b"hello");
            // The hand-built input uses block flags 0; ours marks it streamed.
            let expected = Input {
                blocks: &[(5, b"hello", 0x40)],
                ..input
            };
            assert_eq!(parsed.write(Compression::None).unwrap(), expected.bytes());

            let big = b"Unity ".repeat(50_000);
            assert_round_trip(&sample(format, flags, &[&big, b"", &noise(300_000), b"x"]));
        }
    }

    #[test]
    fn writes_uncompressed_data_as_one_streamed_block() {
        let bundle = sample(8, PADDED, &[&[7; 300_000], b"tail"]);
        let written = bundle.write(Compression::None).unwrap();
        assert_eq!(
            blocks(&written, Compression::None),
            [(300_004, 300_004, 0x40)]
        );
    }

    #[test]
    fn writes_lz4_chunks_and_stores_incompressible_ones() {
        let mut contents = vec![7; LZ4_BLOCK];
        contents.extend(noise(LZ4_BLOCK));
        let bundle = sample(8, PADDED, &[&contents, &[7; 1000]]);
        let written = bundle.write(Compression::Lz4).unwrap();
        let chunk = LZ4_BLOCK as u32;
        let [first, second, third] = blocks(&written, Compression::Lz4)[..] else {
            panic!("expected three blocks")
        };
        assert!(first.0 == chunk && first.1 < chunk && first.2 == 2);
        assert_eq!(second, (chunk, chunk, 0));
        assert!(third.0 == 1000 && third.1 < 1000 && third.2 == 2);
    }

    #[test]
    fn handles_sizes_around_the_chunk_size() {
        for len in [0, 1, LZ4_BLOCK - 1, LZ4_BLOCK, LZ4_BLOCK + 1, 2 * LZ4_BLOCK] {
            assert_round_trip(&sample(6, INFO_HAS_DIRECTORY, &[&vec![1; len]]));
            assert_round_trip(&sample(8, PADDED, &[b"abc", &noise(len)]));
        }
        assert_round_trip(&sample(7, PADDED, &[]));
        assert_round_trip(&sample(7, PADDED, &[b"", b""]));
    }

    #[test]
    fn pieces_and_contiguous_files_produce_identical_bundles() {
        let data = noise(2 * LZ4_BLOCK + 17);
        for compression in [
            Compression::None,
            Compression::Lz4,
            Compression::Lz4Dense,
            Compression::Lzma,
        ] {
            let original = sample(8, PADDED | INFO_AT_END, &[b"prefix", &data, b"old", b"end"]);
            let input = original.write(compression).unwrap();
            let bundle = parse(&input).unwrap();
            let source = bundle.contents(&bundle.files[1]);
            let mut parts = FileParts::default();
            parts.push(Cow::Borrowed(&source[..LZ4_BLOCK - 7]));
            parts.push(Cow::Owned(vec![12, 31, 44]));
            parts.push(Cow::Borrowed(&source[LZ4_BLOCK - 4..]));
            let mut flat = data.clone();
            flat[LZ4_BLOCK - 7..LZ4_BLOCK - 4].copy_from_slice(&[12, 31, 44]);
            let mut expected = parse(&input).unwrap();
            expected.replace("CAB-1", flat).unwrap();
            expected.replace("CAB-2", Vec::new()).unwrap();
            let replacements = BTreeMap::from([
                ("CAB-1".into(), parts),
                ("CAB-2".into(), FileParts::default()),
            ]);
            let bytes = bundle.write_replacing(compression, replacements).unwrap();
            assert_eq!(bytes, expected.write(compression).unwrap());
            let storage = bundle.data.as_ptr();
            let checked = bundle.reparse(&bytes, &Limits::default()).unwrap();
            assert_eq!(checked.data.as_ptr(), storage);
            assert_eq!(checked.contents(&checked.files[3]), b"end");
            assert!(checked.into_buffer().is_empty());
        }
    }

    #[test]
    fn reused_storage_does_not_override_limits_or_file_names() {
        let input = sample(8, PADDED, &[b"large enough"])
            .write(Compression::None)
            .unwrap();
        let bundle = parse(&input).unwrap();
        let unknown = BTreeMap::from([("missing".into(), FileParts::default())]);
        assert!(bundle.write_replacing(Compression::None, unknown).is_err());
        let limits = Limits {
            max_input_bytes: 1,
            ..Limits::default()
        };
        assert!(matches!(
            bundle.reparse(&input, &limits),
            Err(Error::LimitExceeded(_))
        ));
    }

    #[test]
    fn replaces_a_file_with_another_length() {
        let original = sample(8, PADDED, &[b"first", b"second", b"third"]);
        let written = original.write(Compression::Lz4).unwrap();
        for new in [Vec::new(), b"2".to_vec(), noise(200_000)] {
            let mut bundle = parse(&written).unwrap();
            bundle.replace("CAB-1", new.clone()).unwrap();
            assert_round_trip(&bundle);
            let bundle = parse(&bundle.write(Compression::Lz4).unwrap()).unwrap();
            let contents: Vec<_> = bundle.files.iter().map(|f| bundle.contents(f)).collect();
            assert!(contents == [b"first", &new[..], b"third"]);
        }
        let mut bundle = parse(&written).unwrap();
        assert!(bundle.replace("CAB-9", Vec::new()).is_err());
    }

    #[test]
    fn refuses_to_write_what_it_could_not_read() {
        let valid = || sample(6, INFO_HAS_DIRECTORY, &[b"a", b"b"]);
        let mut format = valid();
        format.format = 9;
        let mut flags = valid();
        flags.flags |= PADDED_BLOCKS;
        let mut null = valid();
        null.unity_version = "2019\0".into();
        let mut duplicate = valid();
        duplicate.files[1].path = "CAB-0".into();
        let mut foreign = valid();
        foreign.files[0].data = FileData::Original(0..1);
        for bundle in [format, flags, null, duplicate, foreign] {
            assert!(bundle.write(Compression::None).is_err());
        }
        assert!(size_u32("x", u32::MAX as usize).is_ok());
        assert!(matches!(
            size_u32("x", u32::MAX as usize + 1),
            Err(Error::LimitExceeded(_))
        ));
    }

    #[test]
    fn every_truncation_is_an_error() {
        for &(format, flags) in LAYOUTS {
            let input = Input {
                format,
                flags,
                ..Default::default()
            }
            .bytes();
            for len in 0..input.len() {
                assert!(parse(&input[..len]).is_err());
            }
        }
    }

    #[test]
    fn finds_info_at_the_end_despite_trailing_bytes() {
        let parsed = Input {
            flags: INFO_HAS_DIRECTORY | INFO_AT_END,
            trailing: b"junk",
            ..Default::default()
        }
        .parse()
        .unwrap();
        assert_eq!(parsed.contents(&parsed.files[0]), b"hello");
    }

    #[test]
    fn rejects_bad_file_lists() {
        let lists: &[&[(u64, u64, &[u8])]] = &[
            &[(0, 6, b"past the end")],
            &[(u64::MAX, 2, b"overflow")],
            &[(0, 5, b"a"), (0, 5, b"overlap")],
            &[(0, 2, b"same"), (2, 2, b"same")],
            &[(0, 5, b"not utf-8 \xff")],
        ];
        for files in lists {
            let input = Input {
                files,
                ..Default::default()
            };
            assert!(matches!(input.parse(), Err(Error::Malformed(_))));
        }
    }

    #[test]
    fn rejects_flags_it_does_not_understand() {
        for (format, flags) in [(6, 0), (6, 0x240), (8, 0x140), (8, 0x440), (9, 0x40)] {
            let input = Input {
                format,
                flags,
                ..Default::default()
            };
            assert!(matches!(input.parse(), Err(Error::Unsupported(_))));
        }
        let encrypted = Input {
            blocks: &[(5, b"hello", 0x100)],
            ..Default::default()
        };
        assert!(matches!(encrypted.parse(), Err(Error::Unsupported(_))));
    }

    #[test]
    fn rejects_bombs_before_unpacking() {
        let input = Input {
            blocks: &[(u32::MAX, &[0], 3)],
            ..Default::default()
        };
        assert!(matches!(input.parse(), Err(Error::LimitExceeded(_))));
    }
}
