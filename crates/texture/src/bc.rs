//! BC1 colour and BC4-style alpha, which together make BC3.
//!
//! Integer arithmetic only, so output is the same on every platform.

type Color = [i32; 3];

/// Encodes opaque colours in BC1's four-colour mode, which BC3 always uses.
pub fn encode_color(pixels: &[[u8; 3]; 16]) -> [u8; 8] {
    let pixels = pixels.map(|pixel| pixel.map(i32::from));
    let mut best = Block::fit(&pixels, extremes(&pixels));
    let (low, high) = bounds(&pixels);
    best = best.better(Block::fit(&pixels, (high, low)));
    // Moving the ends to suit the chosen indices usually converges in a few steps.
    for _ in 0..4 {
        let Some(ends) = refine(&pixels, &best.indices) else {
            break;
        };
        let next = Block::fit(&pixels, ends);
        if next.error >= best.error {
            break;
        }
        best = next;
    }
    best.bytes()
}

/// Encodes one channel with eight levels between two ends.
pub fn encode_alpha(pixels: &[u8; 16]) -> [u8; 8] {
    let low = pixels.iter().copied().min().unwrap_or(0);
    let high = pixels.iter().copied().max().unwrap_or(0);
    let mut bits = 0u64;
    if high > low {
        let (a, b) = (i32::from(high), i32::from(low));
        // Index 0 is `a`, 1 is `b`, and 2 to 7 go from `a` to `b`.
        let level = |index: i32| match index {
            0 => a,
            1 => b,
            step => ((8 - step) * a + (step - 1) * b) / 7,
        };
        for (position, pixel) in pixels.iter().enumerate() {
            let distance = |index: &i32| (level(*index) - i32::from(*pixel)).abs();
            let index = (0..8).min_by_key(distance).unwrap_or(0);
            bits |= (index as u64) << (3 * position);
        }
    }
    let [b0, b1, b2, b3, b4, b5, ..] = bits.to_le_bytes();
    [high, low, b0, b1, b2, b3, b4, b5]
}

struct Block {
    ends: [u16; 2],
    indices: [u8; 16],
    error: i32,
}

impl Block {
    fn fit(pixels: &[Color; 16], (first, second): (Color, Color)) -> Self {
        let (a, b) = (pack(first), pack(second));
        // The larger number first selects the mode with four colours.
        let ends = [a.max(b), a.min(b)];
        let [c0, c1] = ends.map(unpack);
        let mix = |x: Color, y: Color| -> Color {
            let [r, g, b] = x;
            let [s, h, c] = y;
            [(2 * r + s) / 3, (2 * g + h) / 3, (2 * b + c) / 3]
        };
        // With equal ends the mode has a transparent colour, so use only the first.
        let palette = [c0, c1, mix(c0, c1), mix(c1, c0)];
        let usable = if ends[0] == ends[1] { 1 } else { 4 };
        let mut error = 0;
        let indices = pixels.map(|pixel| {
            let choices = palette.iter().take(usable).zip(0u8..);
            let best = choices
                .map(|(color, index)| (distance(*color, pixel), index))
                .min()
                .unwrap_or_default();
            error += best.0;
            best.1
        });
        Self {
            ends,
            indices,
            error,
        }
    }

    fn better(self, other: Self) -> Self {
        if other.error < self.error {
            other
        } else {
            self
        }
    }

    fn bytes(&self) -> [u8; 8] {
        let mut bits = 0u32;
        for (position, index) in self.indices.iter().enumerate() {
            bits |= u32::from(*index) << (2 * position);
        }
        let [a, b] = self.ends.map(u16::to_le_bytes);
        let [w, x, y, z] = bits.to_le_bytes();
        [a[0], a[1], b[0], b[1], w, x, y, z]
    }
}

fn distance([r, g, b]: Color, [s, h, c]: Color) -> i32 {
    (r - s).pow(2) + (g - h).pow(2) + (b - c).pow(2)
}

fn bounds(pixels: &[Color; 16]) -> (Color, Color) {
    let (mut low, mut high) = ([255; 3], [0; 3]);
    for pixel in pixels {
        for ((low, high), value) in low.iter_mut().zip(&mut high).zip(pixel) {
            *low = (*low).min(*value);
            *high = (*high).max(*value);
        }
    }
    (low, high)
}

/// The two pixels furthest apart, which gives the direction colours vary in.
fn extremes(pixels: &[Color; 16]) -> (Color, Color) {
    let mut best = (-1, ([0; 3], [0; 3]));
    for (index, a) in pixels.iter().enumerate() {
        for b in pixels.iter().skip(index) {
            let far = distance(*a, *b);
            if far > best.0 {
                best = (far, (*a, *b));
            }
        }
    }
    best.1
}

/// Least squares for the ends, given how far each pixel is between them.
fn refine(pixels: &[Color; 16], indices: &[u8; 16]) -> Option<(Color, Color)> {
    // Weights of the first and second end, in thirds.
    let weight = |index: u8| match index {
        0 => (3, 0),
        1 => (0, 3),
        2 => (2, 1),
        _ => (1, 2),
    };
    let (mut aa, mut ab, mut bb) = (0, 0, 0);
    let (mut sum_a, mut sum_b) = ([0; 3], [0; 3]);
    for (pixel, index) in pixels.iter().zip(indices) {
        let (a, b) = weight(*index);
        aa += a * a;
        ab += a * b;
        bb += b * b;
        for ((x, y), value) in sum_a.iter_mut().zip(&mut sum_b).zip(pixel) {
            *x += a * value;
            *y += b * value;
        }
    }
    let determinant = aa * bb - ab * ab;
    if determinant == 0 {
        return None;
    }
    let solve = |x: i32| {
        let end = (3 * x + determinant / 2).div_euclid(determinant);
        end.clamp(0, 255)
    };
    let ([a0, a1, a2], [b0, b1, b2]) = (sum_a, sum_b);
    let sums = [(a0, b0), (a1, b1), (a2, b2)];
    let first = sums.map(|(a, b)| solve(bb * a - ab * b));
    let second = sums.map(|(a, b)| solve(aa * b - ab * a));
    Some((first, second))
}

fn pack([r, g, b]: Color) -> u16 {
    let round = |value: i32, top: i32| ((value * top + 127) / 255) as u16;
    round(r, 31) << 11 | round(g, 63) << 5 | round(b, 31)
}

fn unpack(color: u16) -> Color {
    let color = i32::from(color);
    let (r, g, b) = (color >> 11, color >> 5 & 63, color & 31);
    [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]
}

/// BC1 interpolation is implementation dependent. These integer weights
/// reproduce D3D11 Texture2D.Load on the reference RTX 3070 Ti, including
/// the asymmetric rounding of green. Interpolate before sRGB conversion.
fn pc_palette(a: u16, b: u16) -> [u32; 4] {
    let pack = |[r, g, b]: Color| u32::from_le_bytes([b as u8, g as u8, r as u8, 255]);
    let mixed = |[r, g, b]: Color, [x, y, z]: Color, half: bool| {
        let rb = |i: i32, j: i32| {
            let (i, j) = (i >> 3, j >> 3);
            if half {
                ((i + j) * 33) >> 3
            } else {
                ((2 * i + j) * 22) >> 3
            }
        };
        let weight = if half { 513 } else { 321 };
        pack([rb(r, x), g + ((weight * (y - g) + 512) >> 10), rb(b, z)])
    };
    let (first, second) = (unpack(a), unpack(b));
    let last = if a > b {
        mixed(second, first, false)
    } else {
        0
    };
    [
        pack(first),
        pack(second),
        mixed(first, second, a <= b),
        last,
    ]
}

/// Write the same BGRA layout as the other block decoders, clipping partial
/// blocks at the edge of each mip.
pub fn decode_pc(
    data: &[u8],
    width: usize,
    height: usize,
    pixels: &mut [u32],
) -> Result<(), &'static str> {
    let mut blocks = data.as_chunks::<8>().0.iter();
    for top in (0..height).step_by(4) {
        for left in (0..width).step_by(4) {
            let &[a, b, c, d, rows @ ..] = blocks.next().ok_or("truncated BC1 block")?;
            let colors = pc_palette(u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d]));
            for (y, row) in rows.into_iter().take(height - top).enumerate() {
                let offset = (top + y) * width + left;
                let dst = pixels
                    .get_mut(offset..offset + 4.min(width - left))
                    .ok_or("truncated BC1 output")?;
                for (x, pixel) in dst.iter_mut().enumerate() {
                    let index = usize::from((row >> (2 * x)) & 3);
                    *pixel = *colors.get(index).ok_or("invalid BC1 index")?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pc_palette_handles_both_orders_transparency_and_clipped_blocks() {
        let mut pixels = [0u32; 5];
        let black_first = [0, 0, 255, 255, 0b11100100, 0, 0, 0];
        let white_first = [255, 255, 0, 0, 0b1110, 0, 0, 0];
        decode_pc(&[black_first, white_first].concat(), 5, 1, &mut pixels).unwrap();
        assert_eq!(pixels, [0xff000000, 0xffffffff, 0xff7f807f, 0, 0xffaaafaa]);
        decode_pc(&white_first, 2, 1, &mut pixels).unwrap();
        assert_eq!(&pixels[..2], &[0xffaaafaa, 0xff555055]);
        assert!(decode_pc(&white_first, 5, 1, &mut pixels).is_err());
    }

    fn decode(block: [u8; 8]) -> [[u8; 3]; 16] {
        let mut out = [0u32; 16];
        texture2ddecoder::decode_bc1(&block, 4, 4, &mut out).unwrap();
        out.map(|pixel| {
            let [b, g, r, _] = pixel.to_le_bytes();
            [r, g, b]
        })
    }

    #[test]
    fn flat_and_two_colour_blocks_survive() {
        for color in [[0, 0, 0], [255, 255, 255], [255, 0, 0], [0, 255, 255]] {
            assert_eq!(decode(encode_color(&[color; 16])), [color; 16]);
        }
        let mixed = std::array::from_fn(|i| if i % 3 == 0 { [255, 0, 0] } else { [0, 0, 255] });
        assert_eq!(decode(encode_color(&mixed)), mixed);
    }

    #[test]
    fn a_ramp_stays_close() {
        let ramp: [[u8; 3]; 16] = std::array::from_fn(|i| [i as u8 * 8, 60 + i as u8 * 4, 90]);
        for (a, b) in decode(encode_color(&ramp)).iter().zip(&ramp) {
            for (a, b) in a.iter().zip(b) {
                assert!(a.abs_diff(*b) <= 24, "{a} {b}");
            }
        }
    }

    #[test]
    fn alpha_keeps_its_ends_and_order() {
        let alpha: [u8; 16] = std::array::from_fn(|i| i as u8 * 17);
        let block = [&encode_alpha(&alpha)[..], &encode_color(&[[9; 3]; 16])].concat();
        let mut out = [0u32; 16];
        texture2ddecoder::decode_bc3(&block, 4, 4, &mut out).unwrap();
        let out = out.map(|pixel| (pixel >> 24) as u8);
        assert_eq!((out[0], out[15]), (0, 255));
        for (a, b) in out.iter().zip(&alpha) {
            assert!(a.abs_diff(*b) <= 19, "{a} {b}");
        }
    }
}
