use super::{Error, Layout, Limits, Result, volume_texels};

const PIXEL: usize = 8;

fn invalid() -> Error {
    Error::Malformed("inconsistent HDR texture layout".into())
}

/// Byte size of all RGBAHalf faces and their full mip chains.
pub fn rgba_half_size(layout: Layout, limits: &Limits) -> Result<usize> {
    if layout.images == 0 {
        return Err(invalid());
    }
    let texels = volume_texels([layout.width, layout.height, 1], layout.mips)?;
    let bytes = texels
        .checked_mul(u64::from(layout.images))
        .and_then(|n| n.checked_mul(PIXEL as u64))
        .ok_or_else(invalid)?;
    limits.check_unpacked(bytes)?;
    usize::try_from(bytes).map_err(|_| invalid())
}

/// Decode unsigned BC6H directly to little-endian binary16 RGBA. Each face
/// contains all its mips. Padding texels at block boundaries are discarded.
pub fn bc6h_to_rgba_half(data: &[u8], layout: Layout, limits: &Limits) -> Result<Vec<u8>> {
    let bytes = rgba_half_size(layout, limits)?;
    let levels = (0..layout.mips).map(|mip| {
        let width = (layout.width >> mip).max(1) as usize;
        let height = (layout.height >> mip).max(1) as usize;
        (width, height)
    });
    // Every block covers at most 16 pixels. Validate the entire input before
    // allocating the larger uncompressed output.
    let blocks = levels.clone().try_fold(0usize, |sum, (w, h)| {
        sum.checked_add(w.div_ceil(4) * h.div_ceil(4))
    });
    if blocks
        .and_then(|n| n.checked_mul(layout.images as usize))
        .and_then(|n| n.checked_mul(16))
        != Some(data.len())
    {
        return Err(invalid());
    }
    let mut output = Vec::new();
    output
        .try_reserve_exact(bytes)
        .map_err(|_| Error::LimitExceeded("HDR texture size".into()))?;
    output.resize(bytes, 0);
    let mut remaining = output.as_mut_slice();
    let mut blocks = data.as_chunks::<16>().0.iter();
    for _ in 0..layout.images {
        for (width, height) in levels.clone() {
            let (level, tail) = remaining
                .split_at_mut_checked(width * height * PIXEL)
                .ok_or_else(invalid)?;
            remaining = tail;
            for rows in level.chunks_mut(height.min(4) * width * PIXEL) {
                for left in (0..width).step_by(4) {
                    let mut rgb = [0u16; 48];
                    bcdec_rs::bc6h_half(blocks.next().ok_or_else(invalid)?, &mut rgb, 12, false);
                    for (row, colors) in rows
                        .chunks_exact_mut(width * PIXEL)
                        .zip(rgb.as_chunks::<12>().0)
                    {
                        let dst = row.get_mut(left * PIXEL..).ok_or_else(invalid)?;
                        for (pixel, &[r, g, b]) in
                            dst.chunks_exact_mut(PIXEL).zip(colors.as_chunks::<3>().0)
                        {
                            pixel.copy_from_slice(
                                [r, g, b, 0x3c00].map(u16::to_le_bytes).as_flattened(),
                            );
                        }
                    }
                }
            }
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    // BC6H mode 11, independent 10-bit endpoints. All texels select endpoint
    // zero, with maximum red (65504), zero green and a distinct blue per block.
    fn block(index: u128) -> [u8; 16] {
        (0b00011 | (1023 << 5) | (index << 25)).to_le_bytes()
    }

    #[test]
    fn preserves_hdr_and_crops_edge_blocks_in_each_face_and_mip() {
        let layout = Layout {
            width: 5,
            height: 5,
            mips: 3,
            images: 6,
        };
        let data: Vec<_> = (1..=36).flat_map(block).collect();
        let output = bc6h_to_rgba_half(&data, layout, &Limits::default()).unwrap();
        assert_eq!(output.len(), 6 * (25 + 4 + 1) * PIXEL);
        for (face, image) in output.chunks_exact(30 * PIXEL).enumerate() {
            for (i, pixel) in image.chunks_exact(PIXEL).enumerate() {
                let block = match i {
                    0..25 => (i / 5 / 4) * 2 + (i % 5 / 4),
                    25..29 => 4,
                    _ => 5,
                };
                let blue = 31 * (face * 6 + block + 1) as u16 + 15;
                let [lo, hi] = blue.to_le_bytes();
                assert_eq!(pixel, [0xff, 0x7b, 0, 0, lo, hi, 0, 0x3c]);
            }
        }
    }

    #[test]
    fn rejects_invalid_hdr_layouts_and_limits_before_decoding() {
        let layout = Layout {
            width: 4,
            height: 3,
            mips: 2,
            images: 1,
        };
        let limits = Limits {
            max_unpacked_bytes: (12 + 2) * 8 - 1,
            ..Limits::default()
        };
        assert!(matches!(
            bc6h_to_rgba_half(&[0; 32], layout, &limits),
            Err(Error::LimitExceeded(_))
        ));
        let limits = Limits::default();
        for len in [0, 31, 33] {
            assert!(bc6h_to_rgba_half(&vec![0; len], layout, &limits).is_err());
        }
        for invalid in [
            Layout { width: 0, ..layout },
            Layout {
                images: 0,
                ..layout
            },
            Layout { mips: 0, ..layout },
            Layout { mips: 4, ..layout },
            Layout {
                width: u32::MAX,
                height: u32::MAX,
                ..layout
            },
        ] {
            assert!(bc6h_to_rgba_half(&[0; 32], invalid, &limits).is_err());
        }
    }
}
