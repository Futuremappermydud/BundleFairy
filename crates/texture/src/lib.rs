//! Converts textures between the block formats of PCs and mobile GPUs.
//!
//! All arithmetic is on integers, so output is the same on every platform.

mod bc;
mod crunch;
mod etc2;

use std::cmp::Ordering;

use bundle_fairy_core::{Error, Limits, Result};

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
            | Self::EacRg => 16,
        }
    }

    /// Decodes to RGBA.
    fn decode(self, data: &[u8], width: usize, height: usize) -> Result<Vec<[u8; TEXEL]>> {
        let two_channels = |channel: Self| {
            let blocks = data.as_chunks::<16>().0.iter();
            let (red, green): (Vec<_>, Vec<_>) = blocks
                .map(|block| {
                    let [a, b, c, d, e, f, g, h, i, j, k, l, m, n, o, p] = *block;
                    ([a, b, c, d, e, f, g, h], [i, j, k, l, m, n, o, p])
                })
                .unzip();
            let red = channel.decode(red.as_flattened(), width, height)?;
            let green = channel.decode(green.as_flattened(), width, height)?;
            let pixels = red.into_iter().zip(green);
            Ok(pixels.map(|([r, ..], [g, ..])| [r, g, 0, 255]).collect())
        };
        let mut pixels = vec![0u32; width * height];
        let result = match self {
            Self::Bc5 => return two_channels(Self::Bc4),
            Self::EacRg => return two_channels(Self::EacR),
            Self::Bc1 => texture2ddecoder::decode_bc1a(data, width, height, &mut pixels),
            Self::Bc2 => {
                let data = four_colors(data);
                texture2ddecoder::decode_bc2(&data, width, height, &mut pixels)
            }
            Self::Bc3 => {
                let data = four_colors(data);
                texture2ddecoder::decode_bc3(&data, width, height, &mut pixels)
            }
            Self::Bc4 => texture2ddecoder::decode_bc4(data, width, height, &mut pixels),
            Self::Bc6h => texture2ddecoder::decode_bc6(data, width, height, &mut pixels, false),
            Self::Bc7 => texture2ddecoder::decode_bc7(data, width, height, &mut pixels),
            Self::Etc1 => texture2ddecoder::decode_etc1(data, width, height, &mut pixels),
            Self::Etc2Rgb => texture2ddecoder::decode_etc2_rgb(data, width, height, &mut pixels),
            Self::Etc2Rgba1 => {
                texture2ddecoder::decode_etc2_rgba1(data, width, height, &mut pixels)
            }
            Self::Etc2Rgba8 => {
                texture2ddecoder::decode_etc2_rgba8(data, width, height, &mut pixels)
            }
            Self::EacR => {
                // The decoder's own function for this reads the indices in the
                // wrong byte order, so take the block for alpha.
                let blocks = data.as_chunks::<8>().0.iter();
                let blocks: Vec<u8> = blocks.flat_map(|red| [*red, [0; 8]]).flatten().collect();
                let result =
                    texture2ddecoder::decode_etc2_rgba8(&blocks, width, height, &mut pixels);
                for pixel in &mut pixels {
                    let [.., red] = pixel.to_le_bytes();
                    *pixel = u32::from_le_bytes([0, 0, red, 255]);
                }
                result
            }
        };
        result.map_err(|error| Error::Malformed(format!("texture: {error}")))?;
        let pixels = pixels.into_iter().map(|pixel| {
            let [b, g, r, a] = pixel.to_le_bytes();
            [r, g, b, a]
        });
        Ok(pixels.collect())
    }
}

/// Reorders the colour ends of DXT3 and DXT5 blocks.
///
/// In DXT1 their order selects a mode with only three colours. DXT3 and DXT5 do
/// not have that mode, but the decoder uses it for them too.
fn four_colors(data: &[u8]) -> Vec<u8> {
    let mut data = data.to_vec();
    for block in data.as_chunks_mut::<16>().0 {
        let [.., a, b, c, d, i, j, k, l] = block;
        let (first, second) = ([*a, *b], [*c, *d]);
        match u16::from_le_bytes(first).cmp(&u16::from_le_bytes(second)) {
            Ordering::Greater => {}
            // All colours are the same.
            Ordering::Equal => [*i, *j, *k, *l] = [0; 4],
            Ordering::Less => {
                ([*a, *b], [*c, *d]) = (second, first);
                for indices in [i, j, k, l] {
                    *indices ^= 0b0101_0101;
                }
            }
        }
    }
    data
}

/// Decodes one image to RGBA, in the order it is stored.
pub fn to_rgba(
    data: &[u8],
    source: Source,
    width: u32,
    height: u32,
    limits: &Limits,
) -> Result<Vec<[u8; TEXEL]>> {
    limits.check_unpacked(u64::from(width) * u64::from(height) * TEXEL as u64)?;
    let (width, height) = (width as usize, height as usize);
    let bytes = width.div_ceil(4) * height.div_ceil(4) * source.block_bytes();
    let data = data
        .get(..bytes)
        .ok_or_else(|| Error::Malformed("truncated texture".into()))?;
    source.decode(data, width, height)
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
    let mut levels = Vec::new();
    let mut rest = data;
    let mut has_alpha = false;
    let mut unpacked = 0u64;
    for _ in 0..layout.images {
        for mip in 0..layout.mips {
            let size = |full: u32| full.checked_shr(mip).unwrap_or(0).max(1) as usize;
            let (width, height) = (size(layout.width), size(layout.height));
            let blocks = width.div_ceil(4).checked_mul(height.div_ceil(4));
            let bytes = blocks.and_then(|blocks| blocks.checked_mul(source.block_bytes()));
            let (level, left) = bytes
                .and_then(|bytes| rest.split_at_checked(bytes))
                .ok_or_else(|| Error::Malformed("truncated texture".into()))?;
            rest = left;
            // The input bounds the output, but by a factor worth checking.
            unpacked = unpacked.saturating_add((width * height * TEXEL) as u64);
            limits.check_unpacked(unpacked)?;
            let pixels = source.decode(level, width, height)?;
            has_alpha |= pixels.iter().any(|pixel| pixel[3] != 255);
            levels.push((pixels, width, height));
        }
    }
    if !rest.is_empty() {
        return Err(Error::Malformed(format!(
            "{} bytes left after a texture",
            rest.len()
        )));
    }
    let target = if has_alpha { transparent } else { opaque };
    let mut output = Vec::new();
    for (pixels, width, height) in levels {
        encode(&pixels, width, height, target, &mut output);
    }
    Ok(Converted {
        target,
        data: output,
    })
}

fn encode(
    pixels: &[[u8; TEXEL]],
    width: usize,
    height: usize,
    target: Target,
    output: &mut Vec<u8>,
) {
    if target == Target::Rgba8 {
        output.extend(pixels.as_flattened());
        return;
    }
    for top in (0..height).step_by(4) {
        for left in (0..width).step_by(4) {
            // Blocks past the edge repeat the last row and column.
            let block: [[u8; TEXEL]; 16] = std::array::from_fn(|index| {
                let x = (left + index % 4).min(width - 1);
                let y = (top + index / 4).min(height - 1);
                pixels.get(y * width + x).copied().unwrap_or_default()
            });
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
    }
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
}
