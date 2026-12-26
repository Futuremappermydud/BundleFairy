//! Converts textures between the block formats of PCs and mobile GPUs.
//!
//! All arithmetic is on integers, so output is the same on every platform.

mod bc;
mod etc2;
mod hdr;

use bundle_fairy_core::{Error, Limits, Result};
pub use hdr::{bc6h_to_rgba_half, rgba_half_size};

/// A block-compressed format to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// DXT1.
    Bc1,
    /// DXT1 with the reference PC's fixed-point palette interpolation.
    Bc1Pc,
    /// DXT5.
    Bc3,
    Bc4,
    Bc5,
    /// Byte previews clip highlights. Use [`bc6h_to_rgba_half`] to preserve HDR.
    Bc6h,
    Bc7,
    Etc1,
    Etc2Rgb,
    /// One bit of alpha.
    Etc2Rgba1,
    Etc2Rgba8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// 8 bytes a block.
    Etc2Rgb,
    /// 16 bytes a block, with an EAC alpha channel.
    Etc2Rgba,
    /// DXT1, 8 bytes a block.
    Bc1,
    /// DXT5, 16 bytes a block.
    Bc3,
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
            Self::Bc1 | Self::Bc1Pc | Self::Bc4 | Self::Etc1 | Self::Etc2Rgb | Self::Etc2Rgba1 => 8,
            Self::Bc3 | Self::Bc5 | Self::Bc6h | Self::Bc7 | Self::Etc2Rgba8 => 16,
        }
    }

    /// Decodes to RGBA.
    fn decode(self, data: &[u8], width: usize, height: usize) -> Result<Vec<[u8; TEXEL]>> {
        let mut pixels = vec![0u32; width * height];
        let result = match self {
            Self::Bc1Pc => bc::decode_pc(data, width, height, &mut pixels),
            Self::Bc1 => texture2ddecoder::decode_bc1a(data, width, height, &mut pixels),
            Self::Bc3 => texture2ddecoder::decode_bc3(data, width, height, &mut pixels),
            Self::Bc4 => texture2ddecoder::decode_bc4(data, width, height, &mut pixels),
            Self::Bc5 => texture2ddecoder::decode_bc5(data, width, height, &mut pixels),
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
        };
        result.map_err(|error| Error::Malformed(format!("texture: {error}")))?;
        let pixels = pixels.into_iter().map(|pixel| {
            let [b, g, r, a] = pixel.to_le_bytes();
            // Missing channels sample as zero, except alpha which is one.
            match self {
                Self::Bc4 => [r, 0, 0, 255],
                Self::Bc5 => [r, g, 0, 255],
                _ => [r, g, b, a],
            }
        });
        Ok(pixels.collect())
    }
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

/// Re-encodes a texture as ETC2, with alpha only if a pixel needs it.
pub fn to_etc2(data: &[u8], source: Source, layout: Layout, limits: &Limits) -> Result<Converted> {
    let targets = [Target::Etc2Rgb, Target::Etc2Rgba];
    transcode(data, source, layout, targets, limits)
}

/// Re-encodes a texture as BC1, or BC3 if a pixel needs alpha.
pub fn to_bc(data: &[u8], source: Source, layout: Layout, limits: &Limits) -> Result<Converted> {
    transcode(data, source, layout, [Target::Bc1, Target::Bc3], limits)
}

/// Unpacks every level of a texture.
pub fn to_rgba8(data: &[u8], source: Source, layout: Layout, limits: &Limits) -> Result<Converted> {
    transcode(data, source, layout, [Target::Rgba8; 2], limits)
}

/// Unpack a single-level Unity Crunch DXT1 or DXT5 image in storage order.
/// The underlying decoder only exposes level zero. Reject extra levels so a
/// caller cannot accidentally replace a complete chain with just its top mip.
pub fn unity_crunch_to_rgba8(data: &[u8], limits: &Limits) -> Result<Vec<u8>> {
    let invalid = || Error::Malformed("inconsistent single-level Unity Crunch image".into());
    let header = data.first_chunk::<74>().ok_or_else(invalid)?;
    let [w, h] = [
        u16::from_be_bytes([header[12], header[13]]) as usize,
        u16::from_be_bytes([header[14], header[15]]) as usize,
    ];
    let len = u32::from_be_bytes([header[6], header[7], header[8], header[9]]) as usize;
    let level = u32::from_be_bytes([header[70], header[71], header[72], header[73]]) as usize;
    if !header.starts_with(b"Hx\x00\x4a")
        || data.len() != len
        || w == 0
        || h == 0
        || header[16] != 1
        || header[17] != 1
        || !matches!(header[18], 0 | 2)
        || level >= len
    {
        return Err(invalid());
    }
    limits.check_unpacked(w as u64 * h as u64 * TEXEL as u64)?;
    // The decoder slices at the declared palette and Huffman table offsets.
    // Each active range must fit between the header and the first level.
    let inside =
        |offset: usize, size: usize| offset >= header.len() && size != 0 && offset + size <= level;
    let u24 = |a, b, c| u32::from_be_bytes([0, a, b, c]) as usize;
    let palettes = header.get(33..65).ok_or_else(invalid)?;
    for (i, &[a, b, c, d, e, f, hi, lo]) in palettes.as_chunks::<8>().0.iter().enumerate() {
        let count = u16::from_be_bytes([hi, lo]);
        if i < 2 || header[18] == 2 {
            if count == 0 || !inside(u24(a, b, c), u24(d, e, f)) {
                return Err(invalid());
            }
        } else if count != 0 {
            return Err(invalid());
        }
    }
    let tables = u24(header[67], header[68], header[69]);
    if !inside(
        tables,
        u16::from_be_bytes([header[65], header[66]]) as usize,
    ) {
        return Err(invalid());
    }

    // Bad entropy data can still trigger an internal bounds check. Let the
    // caller decline this conversion without losing the rest of the bundle.
    let pixels = std::panic::catch_unwind(|| {
        let mut pixels = vec![0u32; w * h];
        texture2ddecoder::decode_unity_crunch(data, w, h, &mut pixels)?;
        Ok::<_, &'static str>(pixels)
    })
    .map_err(|_| invalid())?
    .map_err(|_| invalid())?;
    Ok(pixels
        .into_iter()
        .flat_map(|pixel| {
            let [b, g, r, a] = pixel.to_le_bytes();
            [r, g, b, a]
        })
        .collect())
}

/// Unlike an array, the depth of a volume shrinks at every mip.
pub fn volume_texels(dimensions: [u32; 3], mips: u32) -> Result<u64> {
    let invalid = || Error::Malformed("inconsistent packed volume layout".into());
    let largest = dimensions.into_iter().max().unwrap_or_default();
    if dimensions.contains(&0) || mips == 0 || mips > largest.ilog2() + 1 {
        return Err(invalid());
    }
    let mut texels = 0u64;
    for mip in 0..mips {
        let level = dimensions.map(|n| u64::from((n >> mip).max(1)));
        let count = level
            .into_iter()
            .try_fold(1u64, u64::checked_mul)
            .ok_or_else(invalid)?;
        texels = texels.checked_add(count).ok_or_else(invalid)?;
    }
    Ok(texels)
}

/// Unpack a Unity B5G6R5_UNormPack16 volume. The low five bits are red.
pub fn unpack_bgr565_volume(
    data: &[u8],
    dimensions: [u32; 3],
    mips: u32,
    limits: &Limits,
) -> Result<Vec<u8>> {
    let invalid = || Error::Malformed("inconsistent packed volume layout".into());
    let texels = volume_texels(dimensions, mips)?;
    if texels.checked_mul(2) != Some(data.len() as u64) {
        return Err(invalid());
    }
    limits.check_unpacked(texels.saturating_mul(4))?;
    let mut out = Vec::with_capacity(data.len().checked_mul(2).ok_or_else(invalid)?);
    let unorm = |channel: u16, max: u16| ((channel * 255 + max / 2) / max) as u8;
    for bytes in data.as_chunks::<2>().0 {
        let word = u16::from_le_bytes(*bytes);
        out.extend([
            unorm(word & 31, 31),
            unorm((word >> 5) & 63, 63),
            unorm(word >> 11, 31),
            255,
        ]);
    }
    Ok(out)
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
            match target {
                Target::Etc2Rgb | Target::Bc1 | Target::Rgba8 => {}
                Target::Etc2Rgba => output.extend(etc2::encode_alpha(&alpha)),
                Target::Bc3 => output.extend(bc::encode_alpha(&alpha)),
            }
            output.extend(match target {
                Target::Etc2Rgb | Target::Etc2Rgba => etc2::encode_color(&color),
                Target::Bc1 | Target::Bc3 | Target::Rgba8 => bc::encode_color(&color),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bc_channels_match_d3d_sampling() {
        let mut block = [0; 16];
        block[0] = 73;
        block[8] = 211;
        for (format, green) in [(Source::Bc4, 0), (Source::Bc5, 211)] {
            let pixels = to_rgba(&block, format, 4, 4, &Limits::default()).unwrap();
            assert_eq!(pixels, vec![[73, green, 0, 255]; 16]);
        }
    }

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
            Source::Bc3,
            Source::Bc6h,
            Source::Bc7,
            Source::Etc1,
            Source::Etc2Rgb,
            Source::Etc2Rgba1,
            Source::Etc2Rgba8,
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
