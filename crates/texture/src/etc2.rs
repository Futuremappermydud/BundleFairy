//! Encodes 4x4 blocks as ETC2.
//!
//! Follows the format in the Khronos Data Format Specification, chapters on
//! ETC1, ETC2 and EAC. Of the colour modes this uses individual, differential
//! and planar.

type Color = [i32; 3];

/// What each index adds to the base colour, by table. Negative ones mirror
/// them.
const MODIFIERS: [[i32; 2]; 8] = [
    [2, 8],
    [5, 17],
    [9, 29],
    [13, 42],
    [18, 60],
    [24, 80],
    [33, 106],
    [47, 183],
];

const ALPHA_MODIFIERS: [[i32; 8]; 16] = [
    [-3, -6, -9, -15, 2, 5, 8, 14],
    [-3, -7, -10, -13, 2, 6, 9, 12],
    [-2, -5, -8, -13, 1, 4, 7, 12],
    [-2, -4, -6, -13, 1, 3, 5, 12],
    [-3, -6, -8, -12, 2, 5, 7, 11],
    [-3, -7, -9, -11, 2, 6, 8, 10],
    [-4, -7, -8, -11, 3, 6, 7, 10],
    [-3, -5, -8, -11, 2, 4, 7, 10],
    [-2, -6, -8, -10, 1, 5, 7, 9],
    [-2, -5, -8, -10, 1, 4, 7, 9],
    [-2, -4, -8, -10, 1, 3, 7, 9],
    [-2, -5, -7, -10, 1, 4, 6, 9],
    [-3, -4, -7, -10, 2, 3, 6, 9],
    [-1, -2, -3, -10, 0, 1, 2, 9],
    [-4, -6, -8, -9, 3, 5, 7, 8],
    [-3, -5, -7, -9, 2, 4, 6, 8],
];

/// A finished block and its squared error.
#[derive(Clone, Copy)]
struct Candidate {
    error: i32,
    bits: u64,
}

impl Candidate {
    fn better(self, other: Self) -> Self {
        if other.error < self.error {
            other
        } else {
            self
        }
    }
}

/// Encodes colours given row by row.
pub fn encode_color(pixels: &[[u8; 3]; 16]) -> [u8; 8] {
    let pixels = pixels.map(|pixel| pixel.map(i32::from));
    let mut best = planar(&pixels);
    for flip in [false, true] {
        if best.error == 0 {
            break;
        }
        best = best.better(halves(&pixels, flip));
    }
    best.bits.to_be_bytes()
}

// Individual and differential modes: two halves, each a base colour and a
// table of brightness changes.

/// The best table and pixel indices for one half.
#[derive(Clone, Copy)]
struct Half {
    error: i32,
    table: u64,
    /// Two bit planes, as in the block.
    indices: u64,
}

/// Pixels are numbered down the columns in the block's index bits.
fn index_bit(pixel: usize) -> usize {
    pixel % 4 * 4 + pixel / 4
}

fn fit(pixels: &[(usize, Color); 8], base: Color) -> Half {
    let mut best = Half {
        error: i32::MAX,
        table: 0,
        indices: 0,
    };
    // The direction of the brightness change is independent of the
    // modifier table. Compute it once, along with the index bit positions.
    let brightness = base.iter().sum::<i32>();
    let samples = pixels.map(|(position, pixel)| {
        let difference = pixel.iter().sum::<i32>() - brightness;
        (pixel, difference, 1u64 << index_bit(position))
    });
    for (table, [small, large]) in (0..).zip(MODIFIERS) {
        let (mut error, mut indices) = (0, 0u64);
        let threshold = 3 * (small + large);
        for &(pixel, difference, bit) in &samples {
            let is_large = 2 * difference.abs() > threshold;
            let step = if is_large { large } else { small };
            let step = if difference < 0 { -step } else { step };
            error += distance(pixel, base.map(|channel| clamp(channel + step)));
            if error >= best.error {
                break;
            }
            if is_large {
                indices |= bit;
            }
            if difference < 0 {
                indices |= bit << 16;
            }
        }
        if error < best.error {
            best = Half {
                error,
                table,
                indices,
            };
            if error == 0 {
                break;
            }
        }
    }
    best
}

fn halves(pixels: &[Color; 16], flip: bool) -> Candidate {
    // Flipped halves are above each other, others are side by side.
    let is_second = |index: usize| {
        let position = if flip { index / 4 } else { index % 4 };
        position >= 2
    };
    let mut parts = [[(0, [0; 3]); 8]; 2];
    let mut counts = [0; 2];
    for (index, pixel) in pixels.iter().enumerate() {
        let half = usize::from(is_second(index));
        if let (Some(part), Some(count)) = (parts.get_mut(half), counts.get_mut(half)) {
            if let Some(slot) = part.get_mut(*count) {
                *slot = (index, *pixel);
            }
            *count += 1;
        }
    }
    let averages = parts.map(|part| {
        let mut sum = [0; 3];
        for (_, pixel) in part {
            for (total, channel) in sum.iter_mut().zip(pixel) {
                *total += channel;
            }
        }
        sum
    });

    // Eight pixels, so a sum of 8 * 255 is full scale.
    let quantize = |sum: Color, levels: i32| sum.map(|sum| (sum * levels + 1020) / 2040);
    let individual = {
        let [a, b] = averages.map(|sum| refine(sum, quantize(sum, 15), 15, expand4));
        let [first, second] = [(0, a), (1, b)].map(|(half, base)| {
            let part = parts.get(half).copied().unwrap_or_default();
            fit(&part, base.map(expand4))
        });
        let mut bits = 0u64;
        for (channel, (a, b)) in a.into_iter().zip(b).enumerate() {
            bits |= (a as u64) << (60 - 8 * channel) | (b as u64) << (56 - 8 * channel);
        }
        finish(bits, first, second, flip)
    };

    let differential = {
        let [a, b] = averages.map(|sum| refine(sum, quantize(sum, 31), 31, expand5));
        // The second base is stored as a small step from the first.
        let mut second_base = b;
        for (second, first) in second_base.iter_mut().zip(a) {
            *second = (*second).clamp(first - 4, first + 3).clamp(0, 31);
        }
        let [first, second] = [(0, a), (1, second_base)].map(|(half, base)| {
            let part = parts.get(half).copied().unwrap_or_default();
            fit(&part, base.map(expand5))
        });
        let mut bits = 1u64 << 33;
        for (channel, (a, b)) in a.into_iter().zip(second_base).enumerate() {
            let step = (b - a) as u64 & 7;
            bits |= (a as u64) << (59 - 8 * channel) | step << (56 - 8 * channel);
        }
        finish(bits, first, second, flip)
    };
    differential.better(individual)
}

/// Rounding channels separately can shift the hue. Tries the neighbours that
/// keep all channels off by a similar amount, since the tables can only fix
/// brightness.
fn refine(sum: Color, start: Color, levels: i32, expand: impl Fn(i32) -> i32) -> Color {
    // The 27 neighbours use just three possible offsets per channel.
    let [r, g, b] = start;
    let [sr, sg, sb] = sum;
    let [reds, greens, blues] = [(r, sr), (g, sg), (b, sb)].map(|(channel, total)| {
        [-1, 0, 1].map(|step| {
            let base = (channel + step).clamp(0, levels);
            (base, total - 8 * expand(base))
        })
    });
    let spread = |r: i32, g: i32, b: i32| {
        let mean = (r + g + b) / 3;
        // Mostly hue, with a little weight on brightness.
        let hue = (r - mean).pow(2) + (g - mean).pow(2) + (b - mean).pow(2);
        hue + mean * mean / 8
    };
    let mut best = start;
    let mut least = spread(reds[1].1, greens[1].1, blues[1].1);
    // Keep the original order for ties, with the rounded colour first.
    for (b, db) in blues {
        for (g, dg) in greens {
            for (r, dr) in reds {
                let error = spread(dr, dg, db);
                if error < least {
                    (best, least) = ([r, g, b], error);
                }
            }
        }
    }
    best
}

fn finish(bits: u64, first: Half, second: Half, flip: bool) -> Candidate {
    Candidate {
        error: first.error.saturating_add(second.error),
        bits: bits
            | first.table << 37
            | second.table << 34
            | u64::from(flip) << 32
            | first.indices
            | second.indices,
    }
}

// Planar mode: a colour at three corners, blended across the block.

fn planar(pixels: &[Color; 16]) -> Candidate {
    // Least squares for c + x * dx + y * dy. With x and y from 0 to 3 the sums
    // work out to these weights, scaled by 80.
    let mut corners = [[0; 3]; 3];
    for channel in 0..3 {
        let (mut sum, mut across, mut down) = (0, 0, 0);
        for (index, pixel) in (0i32..).zip(pixels) {
            let value = pixel.get(channel).copied().unwrap_or(0);
            sum += value;
            across += value * (2 * (index % 4) - 3);
            down += value * (2 * (index / 4) - 3);
        }
        // Slopes are across / 40 and down / 40, and the mean is at 1.5, 1.5.
        let origin = 10 * sum - 6 * across - 6 * down;
        let values = [origin, origin + 16 * across, origin + 16 * down];
        for (corner, value) in corners.iter_mut().zip(values) {
            if let Some(slot) = corner.get_mut(channel) {
                *slot = value;
            }
        }
    }
    // Values are 160 times too large. Green has seven bits, the others six.
    let quantized = corners.map(|[r, g, b]| {
        let round = |value: i32, levels: i32| {
            let value = value.clamp(0, 255 * 160);
            (value * levels + 255 * 80) / (255 * 160)
        };
        [round(r, 63), round(g, 127), round(b, 63)]
    });
    let [origin, right, below] = quantized.map(|[r, g, b]| {
        let six = |value: i32| value << 2 | value >> 4;
        [six(r), g << 1 | g >> 6, six(b)]
    });
    let mut error = 0;
    for (index, pixel) in (0i32..).zip(pixels) {
        let (x, y) = (index % 4, index / 4);
        let mut color = [0; 3];
        for (((out, o), h), v) in color.iter_mut().zip(origin).zip(right).zip(below) {
            *out = clamp((x * (h - o) + y * (v - o) + 4 * o + 2) >> 2);
        }
        error += distance(*pixel, color);
    }
    Candidate {
        error,
        bits: planar_bits(quantized),
    }
}

/// The mode is chosen by making the blue channel of differential mode
/// overflow, so some bits are spent on forcing that.
fn planar_bits(corners: [Color; 3]) -> u64 {
    let [[ro, go, bo], [rh, gh, bh], [rv, gv, bv]] =
        corners.map(|corner| corner.map(|value| value as u64));
    let mut bits = 0u64;
    let mut put = |value: u64, low: u32, count: u32, at: u32| {
        bits |= (value >> low & ((1 << count) - 1)) << at;
    };
    put(ro, 0, 6, 57);
    put(go, 6, 1, 56);
    put(go, 0, 6, 49);
    put(bo, 5, 1, 48);
    put(bo, 3, 2, 43);
    put(bo, 0, 3, 39);
    put(rh, 1, 5, 34);
    put(1, 0, 1, 33);
    put(rh, 0, 1, 32);
    put(gh, 0, 7, 25);
    put(bh, 0, 6, 19);
    put(rv, 0, 6, 13);
    put(gv, 0, 7, 6);
    put(bv, 0, 6, 0);
    // Red and green must not overflow. Their top bits are free, and copying the
    // sign of the step there keeps the sum in range.
    for at in [56, 48] {
        let base = bits >> (at + 3) & 0xf;
        let step = bits >> at & 7;
        let step = if step >= 4 {
            step as i64 - 8
        } else {
            step as i64
        };
        if base as i64 + step < 0 {
            bits |= 1 << (at + 7);
        }
    }
    // Blue has to overflow.
    let low = bits >> 43 & 3;
    let step = bits >> 40 & 3;
    if low + step >= 4 {
        bits |= 0b111 << 45;
    } else {
        bits |= 1 << 42;
    }
    bits
}

// Alpha

pub fn encode_alpha(pixels: &[u8; 16]) -> [u8; 8] {
    let pixels = pixels.map(i32::from);
    let low = pixels.iter().copied().min().unwrap_or(0);
    let high = pixels.iter().copied().max().unwrap_or(0);
    if low == high {
        // A multiplier of zero ignores the indices. Table 13 has an exact zero
        // for decoders that do not allow that.
        return alpha_block(low, 1, 13, [4; 16]).to_be_bytes();
    }
    // DXT5 and BC4 blocks have at most eight distinct levels. Score
    // each level once and choose pixel indices only for the winning table.
    let mut counts = [(0, 0); 16];
    for pixel in pixels {
        for (value, count) in &mut counts {
            if *count == 0 || pixel == *value {
                *value = pixel;
                *count += 1;
                break;
            }
        }
    }
    let mut best = i32::MAX;
    let mut winner = (0, 0, 0, [0; 8]);
    for (table, modifiers) in (0u64..).zip(&ALPHA_MODIFIERS) {
        let least = modifiers[3];
        let most = modifiers[7];
        let nearest = (high - low + (most - least) / 2) / (most - least);
        for multiplier in (nearest - 1).max(1)..=(nearest + 1).clamp(1, 15) {
            let center = (low + high - (most + least) * multiplier) / 2;
            for base in [center, center - 1, center + 1] {
                let base = clamp(base);
                let levels = modifiers.map(|step| clamp(base + step * multiplier));
                let mut error = 0;
                for &(pixel, count) in &counts {
                    if count == 0 || error >= best {
                        break;
                    }
                    let distances = levels.map(|value| (value - pixel).abs());
                    let nearest = distances.into_iter().min().unwrap_or_default();
                    error += count * nearest * nearest;
                }
                if error < best {
                    best = error;
                    winner = (base, multiplier, table, levels);
                }
            }
        }
        if best == 0 {
            break;
        }
    }
    let (base, multiplier, table, levels) = winner;
    let indices = pixels.map(|pixel| {
        let choices = levels.into_iter().zip(0u64..);
        choices
            .min_by_key(|(value, _)| (value - pixel).abs())
            .unwrap_or_default()
            .1
    });
    alpha_block(base, multiplier, table, indices).to_be_bytes()
}

fn alpha_block(base: i32, multiplier: i32, table: u64, indices: [u64; 16]) -> u64 {
    let mut bits = (base as u64) << 56 | (multiplier as u64) << 52 | table << 48;
    for (pixel, index) in indices.into_iter().enumerate() {
        bits |= index << (45 - 3 * index_bit(pixel));
    }
    bits
}

fn expand4(value: i32) -> i32 {
    value << 4 | value
}

fn expand5(value: i32) -> i32 {
    value << 3 | value >> 2
}

fn clamp(value: i32) -> i32 {
    value.clamp(0, 255)
}

fn distance(a: Color, b: Color) -> i32 {
    a.iter().zip(b).map(|(a, b)| (a - b) * (a - b)).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(block: [u8; 8]) -> [[u8; 3]; 16] {
        let mut pixels = [0u32; 16];
        texture2ddecoder::decode_etc2_rgb(&block, 4, 4, &mut pixels).unwrap();
        pixels.map(|pixel| {
            let [b, g, r, _] = pixel.to_le_bytes();
            [r, g, b]
        })
    }

    fn decode_alpha(block: [u8; 8]) -> [u8; 16] {
        let data = [block, [0; 8]].concat();
        let mut pixels = [0u32; 16];
        texture2ddecoder::decode_etc2_rgba8(&data, 4, 4, &mut pixels).unwrap();
        pixels.map(|pixel| (pixel >> 24) as u8)
    }

    fn worst(pixels: &[[u8; 3]; 16]) -> u8 {
        let decoded = decode(encode_color(pixels));
        let pairs = pixels.as_flattened().iter().zip(decoded.as_flattened());
        pairs.map(|(a, b)| a.abs_diff(*b)).max().unwrap()
    }

    /// The encoder's own idea of its error must be what a decoder sees, which
    /// checks every bit position of every mode.
    #[test]
    fn predicts_what_a_decoder_reads() {
        let mut state = 1u32;
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        for round in 0..4000 {
            let base = random().to_le_bytes();
            let range = 1 + random() % (1 << (round % 9));
            let pixels: [Color; 16] = std::array::from_fn(|index| {
                std::array::from_fn(|channel| {
                    let slope = i32::from(base[3] % 32) - 16;
                    let ramp = slope * (index as i32 % 4 + index as i32 / 4 * 2);
                    clamp(i32::from(base[channel]) + ramp + (random() % range) as i32)
                })
            });
            for candidate in [
                planar(&pixels),
                halves(&pixels, false),
                halves(&pixels, true),
            ] {
                let decoded = decode(candidate.bits.to_be_bytes());
                let decoded = decoded.map(|pixel| pixel.map(i32::from));
                let pairs = pixels.into_iter().zip(decoded);
                let actual: i32 = pairs.map(|(a, b)| distance(a, b)).sum();
                assert_eq!(actual, candidate.error, "round {round}");
            }
        }
    }

    #[test]
    fn flat_and_smooth_blocks_stay_close() {
        for color in [[0; 3], [255; 3], [12, 200, 77], [255, 0, 128]] {
            assert!(worst(&[color; 16]) <= 4, "{color:?}");
        }
        let ramp = std::array::from_fn(|index| {
            let (x, y) = (index as u8 % 4, index as u8 / 4);
            [40 + 10 * x, 90 + 6 * y, 200 - 5 * x - 5 * y]
        });
        assert!(worst(&ramp) <= 3);
    }

    #[test]
    fn alpha_is_exact_when_flat_and_close_otherwise() {
        for value in 0..=255 {
            assert_eq!(decode_alpha(encode_alpha(&[value; 16])), [value; 16]);
        }
        let ramp: [u8; 16] = std::array::from_fn(|index| index as u8 * 17);
        let pairs = ramp.into_iter().zip(decode_alpha(encode_alpha(&ramp)));
        assert!(pairs.map(|(a, b)| a.abs_diff(b)).max().unwrap() <= 20);
    }
}
