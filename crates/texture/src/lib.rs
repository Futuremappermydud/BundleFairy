//! Converts textures between the block formats of PCs and mobile GPUs.
//!
//! All arithmetic is on integers, so output is the same on every platform.

mod astc;
mod bc;
mod crunch;
mod etc2;

use std::cmp::Ordering;

use bundle_fairy_core::{Error, Limits, Result};

pub use astc::Astc;
pub use crunch::unpack as uncrunch;

/// A block-compressed format to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// DXT1.
    Bc1,
    /// DXT3.
    Bc2,
    /// DXT5.
    Bc3,
    /// Only red.
    Bc4,
    /// Red and green, each as in BC4.
    Bc5,
    /// Colours above one are cut off, as they are read into bytes.
    Bc6h,
    Bc7,
    Etc1,
    Etc2Rgb,
    /// One bit of alpha.
    Etc2Rgba1,
    Etc2Rgba8,
    /// Only red.
    EacR,
    /// Red and green, each as in `EacR`.
    EacRg,
    /// Without a high dynamic range.
    Astc(Astc),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// 8 bytes a block.
    Etc2Rgb,
    /// 16 bytes a block, with an EAC alpha channel.
    Etc2Rgba,
    /// 8 bytes a block, only red.
    EacR,
    /// 16 bytes a block, red and green.
    EacRg,
    /// DXT1, 8 bytes a block.
    Bc1,
    /// DXT5, 16 bytes a block.
    Bc3,
    /// 8 bytes a block, only red.
    Bc4,
    /// 16 bytes a block, red and green.
    Bc5,
    /// Not compressed, and so exact.
    Rgba8,
}

/// A texture's pixels as Unity lays them out: every image in turn, each with
/// all its mip levels.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    pub width: u32,
    pub height: u32,
    pub mips: u32,
    /// Six for a cube map, otherwise usually one.
    pub images: u32,
}

const TEXEL: usize = 4;

impl Source {
    fn block_bytes(self) -> usize {
        match self {
            Self::Bc1 | Self::Bc4 | Self::Etc1 | Self::Etc2Rgb | Self::Etc2Rgba1 | Self::EacR => 8,
            Self::Bc2
            | Self::Bc3
            | Self::Bc5
            | Self::Bc6h
            | Self::Bc7
            | Self::Etc2Rgba8
            | Self::EacRg
            | Self::Astc(_) => 16,
        }
    }

    /// The width and height of a block.
    fn side(self) -> usize {
        match self {
            Self::Astc(size) => size as usize,
            _ => 4,
        }
    }

    /// Decodes one whole block, including any pixels outside the image.
    /// Only called on exact chunks of `block_bytes()`, and not for ASTC.
    fn decode(self, data: &[u8]) -> Block {
        use texture2ddecoder as decoder;
        let mut pixels = [0xff00_0000; 16];
        match self {
            Self::Bc1 => decoder::decode_bc1a_block(data, &mut pixels),
            Self::Bc2 => decoder::decode_bc2_block(&four_colors(data), &mut pixels),
            Self::Bc3 => decoder::decode_bc3_block(&four_colors(data), &mut pixels),
            Self::Bc4 => decoder::decode_bc4_block(data, &mut pixels),
            Self::Bc5 => decoder::decode_bc5_block(data, &mut pixels),
            Self::Bc6h => decoder::decode_bc6_block_unsigned(data, &mut pixels),
            Self::Bc7 => decoder::decode_bc7_block(data, &mut pixels),
            Self::Etc1 => decoder::decode_etc1_block(data, &mut pixels),
            Self::Etc2Rgb => decoder::decode_etc2_rgb_block(data, &mut pixels),
            Self::Etc2Rgba1 => decoder::decode_etc2_rgba1_block(data, &mut pixels),
            Self::Etc2Rgba8 => decoder::decode_etc2_rgba8_block(data, &mut pixels),
            Self::Astc(_) => {}
            Self::EacR | Self::EacRg => {
                // The EAC decoder reads the indices in the wrong byte order.
                // The ETC2 alpha decoder uses the same blocks and gets it right.
                let mut green = [0; 16];
                decoder::decode_etc2_a8_block(data, &mut pixels);
                if self == Self::EacRg
                    && let Some(second) = data.get(8..)
                {
                    decoder::decode_etc2_a8_block(second, &mut green);
                }
                for (pixel, g) in pixels.iter_mut().zip(green) {
                    *pixel = 0xff00_0000 | (*pixel >> 24) << 16 | (g >> 24) << 8;
                }
            }
        }
        pixels.map(|pixel| {
            let [b, g, r, a] = pixel.to_le_bytes();
            [r, g, b, a]
        })
    }
}

type Block = [[u8; TEXEL]; 16];

/// DXT3 and DXT5 always have four colours. The decoder also selects
/// DXT1's three-colour mode for these, so reorder the ends first.
fn four_colors(data: &[u8]) -> [u8; 16] {
    let mut block = [0; 16];
    block.copy_from_slice(data);
    let [.., a, b, c, d, i, j, k, l] = &mut block;
    let (first, second) = ([*a, *b], [*c, *d]);
    match u16::from_le_bytes(first).cmp(&u16::from_le_bytes(second)) {
        Ordering::Greater => {}
        Ordering::Equal => [*i, *j, *k, *l] = [0; 4],
        Ordering::Less => {
            ([*a, *b], [*c, *d]) = (second, first);
            for indices in [i, j, k, l] {
                *indices ^= 0b0101_0101;
            }
        }
    }
    block
}

struct Level<'a> {
    data: &'a [u8],
    source: Source,
    width: usize,
    height: usize,
}

impl<'a> Level<'a> {
    fn take(rest: &mut &'a [u8], source: Source, width: usize, height: usize) -> Result<Self> {
        let side = source.side();
        let blocks = width.div_ceil(side).checked_mul(height.div_ceil(side));
        let (data, tail) = blocks
            .and_then(|count| count.checked_mul(source.block_bytes()))
            .and_then(|bytes| rest.split_at_checked(bytes))
            .ok_or_else(|| Error::Malformed("truncated texture".into()))?;
        *rest = tail;
        Ok(Self {
            data,
            source,
            width,
            height,
        })
    }

    fn blocks(&self) -> impl Iterator<Item = (&'a [u8], usize, usize)> {
        let side = self.source.side();
        let across = self.width.div_ceil(side);
        self.data
            .chunks_exact(self.source.block_bytes())
            .enumerate()
            .map(move |(i, block)| (block, side * (i % across), side * (i / across)))
    }

    /// The encoder repeats the last row and column past an edge. Never
    /// let padding pixels determine the format for the whole texture.
    fn padded(&self, data: &[u8], x: usize, y: usize) -> Block {
        let block = self.source.decode(data);
        let (w, h) = (self.width - x, self.height - y);
        if w >= 4 && h >= 4 {
            return block;
        }
        std::array::from_fn(|i| {
            let index = (i / 4).min(h - 1) * 4 + (i % 4).min(w - 1);
            block.get(index).copied().unwrap_or_default()
        })
    }

    fn has_alpha(&self) -> bool {
        match self.source {
            Source::Bc4
            | Source::Bc5
            | Source::EacR
            | Source::EacRg
            | Source::Etc1
            | Source::Etc2Rgb => return false,
            _ => {}
        }
        self.blocks().any(|(data, x, y)| {
            if let Source::Astc(size) = self.source {
                // An error comes up again when the block is used.
                let block = astc_block(data, size).unwrap_or([[255; TEXEL]; astc::MOST_PIXELS]);
                let side = self.source.side();
                let rows = block.chunks_exact(side).take(self.height - y);
                return rows
                    .flat_map(|row| row.iter().take(self.width - x))
                    .any(|pixel| pixel[3] != 255);
            }
            if self.source == Source::Bc1
                && let &[a, b, c, d, i, j, k, l] = data
            {
                let indices = u32::from_le_bytes([i, j, k, l]);
                if u16::from_le_bytes([a, b]) > u16::from_le_bytes([c, d])
                    || (indices & (indices >> 1) & 0x5555_5555) == 0
                {
                    return false;
                }
            }
            self.padded(data, x, y).iter().any(|pixel| pixel[3] != 255)
        })
    }

    fn decode_into(&self, output: &mut [[u8; TEXEL]]) -> Result<()> {
        for (data, x, y) in self.blocks() {
            if let Source::Astc(size) = self.source {
                self.place(&astc_block(data, size)?, x, y, output);
            } else {
                self.place(&self.source.decode(data), x, y, output);
            }
        }
        Ok(())
    }

    /// Copies the pixels of a block that are inside the image.
    fn place(&self, block: &[[u8; TEXEL]], x: usize, y: usize, output: &mut [[u8; TEXEL]]) {
        let side = self.source.side();
        let count = (self.width - x).min(side);
        let rows = block.chunks_exact(side).take((self.height - y).min(side));
        for (dy, row) in rows.enumerate() {
            let start = (y + dy) * self.width + x;
            if let (Some(dest), Some(src)) =
                (output.get_mut(start..start + count), row.get(..count))
            {
                dest.copy_from_slice(src);
            }
        }
    }
}

fn astc_block(data: &[u8], size: Astc) -> Result<[[u8; TEXEL]; astc::MOST_PIXELS]> {
    let block = data
        .first_chunk()
        .ok_or_else(|| Error::Malformed("truncated texture".into()))?;
    astc::decode(block, size)
        .ok_or_else(|| Error::Unsupported("an ASTC texture with a high dynamic range".into()))
}

/// Decodes one image to RGBA, in the order it is stored.
pub fn to_rgba(
    mut data: &[u8],
    source: Source,
    width: u32,
    height: u32,
    limits: &Limits,
) -> Result<Vec<[u8; TEXEL]>> {
    let count = u64::from(width) * u64::from(height);
    limits.check_unpacked(count.saturating_mul(TEXEL as u64))?;
    let level = Level::take(&mut data, source, width as usize, height as usize)?;
    let mut pixels = vec![[0; TEXEL]; count as usize];
    level.decode_into(&mut pixels)?;
    Ok(pixels)
}

/// The result of [`to_etc2`] and [`to_bc`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Converted {
    pub target: Target,
    pub data: Vec<u8>,
}

/// Re-encodes a texture as ETC2, with alpha only if a pixel needs it, or as EAC
/// if it only has red, or red and green.
pub fn to_etc2(data: &[u8], source: Source, layout: Layout, limits: &Limits) -> Result<Converted> {
    let targets = match source {
        Source::Bc4 => [Target::EacR; 2],
        Source::Bc5 => [Target::EacRg; 2],
        _ => [Target::Etc2Rgb, Target::Etc2Rgba],
    };
    transcode(data, source, layout, targets, limits)
}

/// Re-encodes a texture as BC1, or as BC3 if a pixel needs alpha. One that only
/// has red becomes BC4, and one with red and green BC5.
pub fn to_bc(data: &[u8], source: Source, layout: Layout, limits: &Limits) -> Result<Converted> {
    let targets = match source {
        Source::EacR => [Target::Bc4; 2],
        Source::EacRg => [Target::Bc5; 2],
        _ => [Target::Bc1, Target::Bc3],
    };
    transcode(data, source, layout, targets, limits)
}

/// Unpacks every level of a texture.
pub fn to_rgba8(data: &[u8], source: Source, layout: Layout, limits: &Limits) -> Result<Converted> {
    transcode(data, source, layout, [Target::Rgba8; 2], limits)
}

/// `targets` are the formats without and with alpha.
fn transcode(
    data: &[u8],
    source: Source,
    layout: Layout,
    [opaque, transparent]: [Target; 2],
    limits: &Limits,
) -> Result<Converted> {
    if layout.mips == 0 || layout.images == 0 {
        return Err(Error::Malformed("texture has no levels".into()));
    }
    // Decide the format across all faces and mips before encoding any.
    // A second walk over the compressed input avoids holding decoded levels.
    let levels = || {
        let mut rest = data;
        (0..layout.images)
            .flat_map(|_| 0..layout.mips)
            .map(move |mip| {
                let size = |full: u32| full.checked_shr(mip).unwrap_or(0).max(1) as usize;
                Level::take(&mut rest, source, size(layout.width), size(layout.height))
            })
    };
    let mut target = opaque;
    let mut unpacked = 0u64;
    let mut used = 0;
    let mut blocks = 0;
    for level in levels() {
        let level = level?;
        let pixels = (level.width as u64) * (level.height as u64);
        unpacked = unpacked.saturating_add(pixels.saturating_mul(TEXEL as u64));
        limits.check_unpacked(unpacked)?;
        used += level.data.len();
        blocks += level.width.div_ceil(4) * level.height.div_ceil(4);
        if target != transparent && level.has_alpha() {
            target = transparent;
        }
    }
    if used != data.len() {
        return Err(Error::Malformed(format!(
            "{} bytes left after a texture",
            data.len() - used
        )));
    }
    let block_bytes = match target {
        Target::Etc2Rgb | Target::EacR | Target::Bc1 | Target::Bc4 => 8,
        Target::Etc2Rgba | Target::EacRg | Target::Bc3 | Target::Bc5 => 16,
        Target::Rgba8 => 0,
    };
    let size = if target == Target::Rgba8 {
        unpacked as usize
    } else {
        blocks * block_bytes
    };
    limits.check_unpacked(size as u64)?;
    let mut output = Vec::with_capacity(size);
    if matches!(source, Source::Astc(_)) && target != Target::Rgba8 {
        for level in levels() {
            encode_in_strips(&level?, target, &mut output)?;
        }
        return Ok(Converted {
            target,
            data: output,
        });
    }
    // DXT3/5 and ETC2 RGBA store independent alpha and colour blocks.
    // Reuse either half even when the other one changes.
    let split = matches!(source, Source::Bc2 | Source::Bc3) && target == Target::Etc2Rgba;
    let stride = source.block_bytes();
    let count = data.len() / stride;
    let slots = if split { 16384 } else { 32768 };
    let slots = count.min(slots).next_power_of_two();
    let mut known = BlockCache::new(data, stride, if block_bytes == 0 { 0 } else { slots });
    let mut colors =
        split.then(|| BlockCache::new(data.get(8..).unwrap_or_default(), stride, slots));
    for level in levels() {
        let level = level?;
        if target == Target::Rgba8 {
            let start = output.len();
            output.resize(start + level.width * level.height * TEXEL, 0);
            if let Some(dest) = output.get_mut(start..) {
                level.decode_into(dest.as_chunks_mut::<TEXEL>().0)?;
            }
            continue;
        }
        for (data, x, y) in level.blocks() {
            // Edge padding depends on the dimensions of this mip.
            if level.width - x < 4 || level.height - y < 4 {
                encode(&level.padded(data, x, y), target, &mut output);
                continue;
            }
            let index = output.len() / block_bytes;
            if let Some(colors) = &mut colors
                && let Some((alpha, color)) = data.split_at_checked(8)
            {
                let alpha = known.previous(alpha, index);
                let color = colors.previous(color, index);
                // Decode only once, and only if we need either half.
                let pixels = if alpha.is_none() || color.is_none() {
                    source.decode(data)
                } else {
                    [[0; 4]; 16]
                };
                if let Some(i) = alpha {
                    output.extend_from_within(i * 16..i * 16 + 8);
                } else {
                    output.extend(etc2::encode_alpha(&pixels.map(|pixel| pixel[3])));
                }
                if let Some(i) = color {
                    output.extend_from_within(i * 16 + 8..i * 16 + 16);
                } else {
                    output.extend(etc2::encode_color(&pixels.map(|[r, g, b, _]| [r, g, b])));
                }
            } else if let Some(i) = known.previous(data, index) {
                let offset = i * block_bytes;
                output.extend_from_within(offset..offset + block_bytes);
            } else {
                encode(&source.decode(data), target, &mut output);
            }
        }
    }
    Ok(Converted {
        target,
        data: output,
    })
}

/// Encodes a level whose blocks are not 4 by 4, a few rows of them at a time.
fn encode_in_strips(level: &Level, target: Target, output: &mut Vec<u8>) -> Result<()> {
    let side = level.source.side();
    // As many pixel rows as both kinds of blocks fill.
    let mut rows = (1..4).map(|count| count * side);
    let rows = rows.find(|rows| rows.is_multiple_of(4));
    let most = rows.unwrap_or(4 * side).min(level.height);
    let width = level.width;
    let mut pixels = vec![[0; TEXEL]; width * most];
    let mut rest = level.data;
    for top in (0..level.height).step_by(most) {
        let height = most.min(level.height - top);
        let strip = Level::take(&mut rest, level.source, width, height)?;
        strip.decode_into(&mut pixels)?;
        for y in (0..height).step_by(4) {
            for x in (0..width).step_by(4) {
                // Past an edge the last row and column repeat.
                let block = std::array::from_fn(|i| {
                    let place = (y + i / 4).min(height - 1) * width + (x + i % 4).min(width - 1);
                    pixels.get(place).copied().unwrap_or_default()
                });
                encode(&block, target, output);
            }
        }
    }
    Ok(())
}

/// A direct-mapped cache of earlier blocks in the same texture. Keep
/// only the index. A hash collision simply replaces the previous block.
struct BlockCache<'a> {
    data: &'a [u8],
    stride: usize,
    slots: Vec<u32>,
}

impl<'a> BlockCache<'a> {
    fn new(data: &'a [u8], stride: usize, slots: usize) -> Self {
        Self {
            data,
            stride,
            slots: vec![u32::MAX; slots],
        }
    }

    fn previous(&mut self, block: &[u8], index: usize) -> Option<usize> {
        let mut key = u64::from_le_bytes(*block.first_chunk()?);
        if block.len() == 16 {
            key ^= u64::from_le_bytes(*block.last_chunk()?).rotate_left(33);
        }
        let hash = key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 48;
        let mask = self.slots.len().checked_sub(1)?;
        let slot = self.slots.get_mut(hash as usize & mask)?;
        let previous = std::mem::replace(slot, u32::try_from(index).ok()?) as usize;
        if previous >= index {
            return None;
        }
        let offset = previous * self.stride;
        (self.data.get(offset..offset + block.len())? == block).then_some(previous)
    }
}

fn encode(block: &Block, target: Target, output: &mut Vec<u8>) {
    let alpha = block.map(|pixel| pixel[3]);
    let color = block.map(|[r, g, b, _]| [r, g, b]);
    let red = block.map(|[r, ..]| r);
    let green = block.map(|[_, g, ..]| g);
    match target {
        Target::Etc2Rgb | Target::EacR | Target::Bc1 | Target::Bc4 | Target::Rgba8 => {}
        Target::Etc2Rgba => output.extend(etc2::encode_alpha(&alpha)),
        Target::EacRg => output.extend(etc2::encode_alpha(&red)),
        Target::Bc5 => output.extend(bc::encode_alpha(&red)),
        Target::Bc3 => output.extend(bc::encode_alpha(&alpha)),
    }
    output.extend(match target {
        Target::Etc2Rgb | Target::Etc2Rgba => etc2::encode_color(&color),
        // The same block as for alpha. EAC adds three bits of precision,
        // which moves each level by less than half a step.
        Target::EacR => etc2::encode_alpha(&red),
        Target::Bc4 => bc::encode_alpha(&red),
        Target::EacRg => etc2::encode_alpha(&green),
        Target::Bc5 => bc::encode_alpha(&green),
        Target::Bc1 | Target::Bc3 | Target::Rgba8 => bc::encode_color(&color),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// BC1 blocks with a colour ramp that differs from block to block.
    fn bc1(blocks: usize) -> Vec<u8> {
        let block = |index: usize| {
            let high = 0xf800u16 | (index as u16 & 0x1f) << 5;
            let low = 0x001f;
            let mut bytes = Vec::from(high.to_le_bytes());
            bytes.extend(u16::to_le_bytes(low));
            bytes.extend([0b1110_0100; 4]);
            bytes
        };
        (0..blocks).flat_map(block).collect()
    }

    fn layout(width: u32, height: u32, mips: u32, images: u32) -> Layout {
        Layout {
            width,
            height,
            mips,
            images,
        }
    }

    #[test]
    fn keeps_the_size_of_every_level() {
        // 10x6 has levels of 3x2, 2x1, 1x1 and 1x1 blocks.
        let data = bc1(2 * (6 + 2 + 1 + 1));
        let limits = Limits::default();
        let layout = layout(10, 6, 4, 2);
        let output = to_etc2(&data, Source::Bc1, layout, &limits).unwrap();
        assert_eq!(output.target, Target::Etc2Rgb);
        assert_eq!(output.data.len(), data.len());
        for bad in [&data[1..], &[&data[..], &[0]].concat()] {
            assert!(to_etc2(bad, Source::Bc1, layout, &limits).is_err());
        }
    }

    #[test]
    fn cache_checks_the_entire_block_even_on_a_collision() {
        let data = [[1; 8], [2; 8], [2; 8], [1; 8]].concat();
        let mut cache = BlockCache::new(&data, 8, 1);
        let hits: Vec<_> = data
            .as_chunks::<8>()
            .0
            .iter()
            .enumerate()
            .map(|(i, block)| cache.previous(block, i))
            .collect();
        assert_eq!(hits, [None, None, Some(1), None]);
    }

    #[test]
    fn reuses_color_and_alpha_independently_across_faces() {
        let a = [0, 255, 3, 8, 1, 44, 255, 4];
        let b = [45; 8];
        let colors = bc1(2);
        let (x, y) = colors.split_at(8);
        let data = [a.as_slice(), x, &b, x, &b, y, &a, y, &a, x, &b, y].concat();
        for source in [Source::Bc2, Source::Bc3] {
            let result = to_etc2(&data, source, layout(12, 4, 1, 2), &Limits::default()).unwrap();
            assert_eq!(result.target, Target::Etc2Rgba);
            let mut expected = Vec::new();
            for block in data.as_chunks::<16>().0 {
                encode(&source.decode(block), result.target, &mut expected);
            }
            assert_eq!(result.data, expected);
        }
    }

    #[test]
    fn keeps_alpha_that_is_used() {
        // Equal colours select the mode where index 3 is transparent.
        let data = [0, 0, 0, 0, 0xff, 0, 0, 0];
        let output = to_etc2(&data, Source::Bc1, layout(4, 4, 1, 1), &Limits::default()).unwrap();
        assert_eq!(output.target, Target::Etc2Rgba);
        let mut pixels = [0u32; 16];
        texture2ddecoder::decode_etc2_rgba8(&output.data, 4, 4, &mut pixels).unwrap();
        let alpha = pixels.map(|pixel| pixel >> 24);
        assert_eq!(alpha[..4], [0; 4]);
        assert_eq!(alpha[4..], [255; 12]);
    }

    #[test]
    fn alpha_depends_on_all_faces_and_mips_but_never_padding() {
        let limits = Limits::default();
        // Two faces, 4x4 and 2x2. Pixel 15 of the last block is padding.
        let mut data = [0u8; 32];
        data[31] = 0xc0;
        let convert =
            |bytes: &[u8]| to_etc2(bytes, Source::Bc1, layout(4, 4, 2, 2), &limits).unwrap();
        assert_eq!(convert(&data).target, Target::Etc2Rgb);
        data[28] = 3; // Pixel 0 of the final mip is transparent.
        let result = convert(&data);
        assert_eq!(result.target, Target::Etc2Rgba);
        assert_eq!(result.data.len(), 4 * 16);
        let last = to_rgba(&result.data[48..], Source::Etc2Rgba8, 2, 2, &limits).unwrap();
        assert_eq!(last[0][3], 0);
    }

    #[test]
    fn identical_blocks_at_an_edge_repeat_only_visible_pixels() {
        let limits = Limits::default();
        let data = bc1(1).repeat(3);
        let result = to_etc2(&data, Source::Bc1, layout(9, 4, 1, 1), &limits).unwrap();
        assert_eq!(&result.data[..8], &result.data[8..16]);
        let edge = to_etc2(&data[..8], Source::Bc1, layout(1, 4, 1, 1), &limits).unwrap();
        assert_eq!(&result.data[16..], edge.data);
        assert_ne!(&result.data[..8], edge.data);
        let first = to_rgba(&data, Source::Bc1, 9, 4, &limits).unwrap();
        let raw = to_rgba8(&data, Source::Bc1, layout(9, 4, 1, 1), &limits).unwrap();
        assert_eq!(raw.data, first.as_flattened());
        for row in first.as_chunks::<9>().0 {
            assert_eq!(row[..4], row[4..8]);
            assert_eq!(row[0], row[8]);
        }
    }

    #[test]
    fn rejects_oversized_or_empty_layouts_without_allocating_pixels() {
        let limits = Limits::default();
        assert!(to_rgba(&[], Source::Bc1, u32::MAX, u32::MAX, &limits).is_err());
        for layout in [layout(4, 4, 0, u32::MAX), layout(u32::MAX, u32::MAX, 1, 1)] {
            assert!(to_etc2(&[], Source::Bc3, layout, &limits).is_err());
        }
    }

    #[test]
    fn dxt5_always_has_four_colors() {
        // The first end is smaller, which would mean three colours and black in
        // DXT1. The four rows use one index each.
        let color = |first: u16, second: u16| {
            let mut block = vec![255, 255, 0, 0, 0, 0, 0, 0];
            block.extend([first.to_le_bytes(), second.to_le_bytes()].concat());
            block.extend([0x00, 0x55, 0xaa, 0xff]);
            let pixels = to_rgba(&block, Source::Bc3, 4, 4, &Limits::default()).unwrap();
            [pixels[0], pixels[4], pixels[8], pixels[12]].map(|[r, ..]| r)
        };
        assert_eq!(color(0, 0xf800), [0, 255, 85, 170]);
        assert_eq!(color(0xf800, 0), [255, 0, 170, 85]);
        assert_eq!(color(0xf800, 0xf800), [255; 4]);
    }

    #[test]
    fn red_goes_there_and_back() {
        let limits = Limits::default();
        let one = layout(4, 4, 1, 1);
        // Two ends and all eight levels, twice.
        let mut block = vec![140, 100];
        block.extend(&0o7654_3210_7654_3210u64.to_le_bytes()[..6]);
        let before = to_rgba(&block, Source::Bc4, 4, 4, &limits).unwrap();
        assert!(before.iter().all(|pixel| pixel[1..] == [0, 0, 255]));
        let eac = to_etc2(&block, Source::Bc4, one, &limits).unwrap();
        assert_eq!((eac.target, eac.data.len()), (Target::EacR, 8));
        let bc = to_bc(&eac.data, Source::EacR, one, &limits).unwrap();
        assert_eq!((bc.target, bc.data.len()), (Target::Bc4, 8));
        for (data, source) in [(&eac.data, Source::EacR), (&bc.data, Source::Bc4)] {
            let after = to_rgba(data, source, 4, 4, &limits).unwrap();
            for (a, b) in before.iter().zip(&after) {
                assert!(a[0].abs_diff(b[0]) <= 6, "{a:?} {b:?}");
                assert_eq!(b[1..], [0, 0, 255]);
            }
        }
    }

    #[test]
    fn red_and_green_go_there_and_back() {
        let limits = Limits::default();
        let one = layout(4, 4, 1, 1);
        let mut block = Vec::new();
        for ends in [[140, 100], [60, 20]] {
            block.extend(ends);
            block.extend(&0o7654_3210_7654_3210u64.to_le_bytes()[..6]);
        }
        let before = to_rgba(&block, Source::Bc5, 4, 4, &limits).unwrap();
        assert_eq!(before[0], [140, 60, 0, 255]);
        let eac = to_etc2(&block, Source::Bc5, one, &limits).unwrap();
        assert_eq!((eac.target, eac.data.len()), (Target::EacRg, 16));
        let bc = to_bc(&eac.data, Source::EacRg, one, &limits).unwrap();
        assert_eq!((bc.target, bc.data.len()), (Target::Bc5, 16));
        for (data, source) in [(&eac.data, Source::EacRg), (&bc.data, Source::Bc5)] {
            let after = to_rgba(data, source, 4, 4, &limits).unwrap();
            for (a, b) in before.iter().zip(&after) {
                assert!(a[0].abs_diff(b[0]) <= 6, "{a:?} {b:?}");
                assert!(a[1].abs_diff(b[1]) <= 6, "{a:?} {b:?}");
                assert_eq!(b[2..], [0, 255]);
            }
        }
    }

    #[test]
    fn goes_back_to_pc_formats() {
        let limits = Limits::default();
        let level = layout(10, 6, 4, 2);
        let etc = to_etc2(&bc1(20), Source::Bc1, level, &limits).unwrap();
        let bc = to_bc(&etc.data, Source::Etc2Rgb, level, &limits).unwrap();
        assert_eq!((bc.target, bc.data.len()), (Target::Bc1, 160));
        let raw = to_rgba8(&etc.data, Source::Etc2Rgb, level, &limits).unwrap();
        assert_eq!(raw.target, Target::Rgba8);
        assert_eq!(raw.data.len(), 2 * 4 * (60 + 15 + 2 + 1));
    }

    /// The decoders come from another crate, so make sure that they take
    /// anything.
    #[test]
    fn any_blocks_decode() {
        let mut state = 1u32;
        let data: Vec<u8> = std::iter::repeat_with(|| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .take(16 * 64 * 64)
        .collect();
        for source in [
            Source::Bc1,
            Source::Bc2,
            Source::Bc3,
            Source::Bc4,
            Source::Bc5,
            Source::Bc6h,
            Source::Bc7,
            Source::Etc1,
            Source::Etc2Rgb,
            Source::Etc2Rgba1,
            Source::Etc2Rgba8,
            Source::EacR,
            Source::EacRg,
        ] {
            let pixels = to_rgba(&data, source, 256, 256, &Limits::default()).unwrap();
            assert_eq!(pixels.len(), 256 * 256, "{source:?}");
        }
    }

    #[test]
    fn bounds_memory() {
        let limits = Limits {
            max_unpacked_bytes: 63,
            ..Limits::default()
        };
        let result = to_etc2(&bc1(1), Source::Bc1, layout(4, 4, 1, 1), &limits);
        assert!(matches!(result, Err(Error::LimitExceeded(_))));
    }

    /// An ASTC block of one colour.
    fn astc([r, g, b, a]: [u8; 4]) -> [u8; 16] {
        let start = [0xfc, 0xfd, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];
        let mut block = [0; 16];
        block[..8].copy_from_slice(&start);
        block[8..].copy_from_slice(&[r, r, g, g, b, b, a, a]);
        block
    }

    #[test]
    fn astc_blocks_need_not_line_up_with_others() {
        // 14x8 has 3x2 blocks of 6x6, and then 7x4 has 2x1.
        let color = |index: usize| [255 * (index as u8 % 2), 255 * (index as u8 / 3), 0, 255];
        let data: Vec<u8> = (0..8).flat_map(|index| astc(color(index % 6))).collect();
        let limits = Limits::default();
        let source = Source::Astc(Astc::X6);
        let pixels = to_rgba(&data[..96], source, 14, 8, &limits).unwrap();
        let expected: Vec<_> = (0..8 * 14)
            .map(|at| color(at / 14 / 6 * 3 + at % 14 / 6))
            .collect();
        assert_eq!(pixels, expected);
        let layout = layout(14, 8, 2, 1);
        let raw = to_rgba8(&data, source, layout, &limits).unwrap();
        assert_eq!(raw.data.len(), (14 * 8 + 7 * 4) * 4);
        assert_eq!(raw.data[..14 * 8 * 4], *expected.as_flattened());

        // 4x2 and 2x1 blocks of 4x4.
        let output = to_bc(&data, source, layout, &limits).unwrap();
        assert_eq!(output.target, Target::Bc1);
        assert_eq!(output.data.len(), (4 * 2 + 2) * 8);
        let again = to_rgba(&output.data[..64], Source::Bc1, 14, 8, &limits).unwrap();
        // Blocks with only two colours keep them, but for the ones that BC1
        // cannot have between.
        for (at, (found, expected)) in again.iter().zip(&expected).enumerate() {
            let is_mixed = (4..8).contains(&(at / 14)) && (4..8).contains(&(at % 14));
            assert!(
                is_mixed || found == expected,
                "{at}: {found:?} {expected:?}"
            );
        }
        for bad in [&data[1..], &[&data[..], &[0; 16]].concat()] {
            assert!(to_bc(bad, source, layout, &limits).is_err());
        }
    }

    #[test]
    fn astc_keeps_alpha_that_can_be_seen() {
        let limits = Limits::default();
        let source = Source::Astc(Astc::X4);
        let data = [astc([9, 9, 9, 255]), astc([9, 9, 9, 77])].concat();
        let output = to_bc(&data, source, layout(8, 4, 1, 1), &limits).unwrap();
        assert_eq!(output.target, Target::Bc3);
        let pixels = to_rgba(&output.data, Source::Bc3, 8, 4, &limits).unwrap();
        assert_eq!([pixels[0][3], pixels[7][3]], [255, 77]);
    }

    #[test]
    fn refuses_astc_with_a_high_dynamic_range() {
        let mut data = astc([0; 4]);
        data[1] |= 2;
        let limits = Limits::default();
        for size in [4, 5] {
            let layout = layout(size, size, 1, 1);
            for convert in [to_bc, to_rgba8] {
                let result = convert(&data, Source::Astc(Astc::X6), layout, &limits);
                assert!(matches!(result, Err(Error::Unsupported(_))), "{result:?}");
            }
        }
    }
}
