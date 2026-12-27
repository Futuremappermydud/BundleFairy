//! Encodes 4x4 blocks as ETC2.
//!
//! Follows the format in the Khronos Data Format Specification, chapters on
//! ETC1, ETC2 and EAC. Of the colour modes this uses individual, differential
//! and planar.

use wide::{i16x8, i32x4, u8x16};

/// Fills a vector. LLVM turns `i16x8::splat` into a function call on macOS.
#[inline(always)]
fn all(value: i16) -> i16x8 {
    let lanes = u64::from(value as u16) * 0x0001_0001_0001_0001;
    i16x8::from_ne_bytes((u128::from(lanes) << 64 | u128::from(lanes)).to_ne_bytes())
}

type Color = [i32; 3];

/// What each index adds to the base colour, by table. Negative ones mirror
/// them.
const MODIFIERS: [[i16; 2]; 8] = [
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

/// Encodes colours given row by row.
pub fn encode_color(pixels: &[[u8; 3]; 16]) -> [u8; 8] {
    let pixels = pixels.map(|pixel| pixel.map(i32::from));
    let mut best = planar(&pixels);
    for flip in [false, true] {
        if best.error == 0 {
            break;
        }
        if let Some(better) = halves(&pixels, flip, best.error) {
            best = better;
        }
    }
    best.bits.to_be_bytes()
}

// Individual and differential modes: two halves, each a base colour and a
// table of brightness changes.

/// Eight pixels: their channels, and the sum of those.
#[derive(Clone, Copy, Default)]
struct Part {
    channels: [i16x8; 3],
    brightness: i16x8,
}

impl Part {
    fn new(pixels: &[Color; 8]) -> Self {
        let channels = [
            i16x8::from_array(pixels.map(|[r, _, _]| r as i16)),
            i16x8::from_array(pixels.map(|[_, g, _]| g as i16)),
            i16x8::from_array(pixels.map(|[_, _, b]| b as i16)),
        ];
        let [r, g, b] = channels;
        Self {
            channels,
            brightness: r + g + b,
        }
    }
}

/// The best table for one half.
#[derive(Clone, Copy, Default)]
struct Half {
    error: i32,
    table: usize,
}

/// Pixels are numbered down the columns in the block's index bits.
fn index_bit(pixel: usize) -> usize {
    pixel % 4 * 4 + pixel / 4
}

/// Whether a pixel takes the larger of a table's two changes.
fn is_large(difference: i16, [small, large]: [i16; 2]) -> bool {
    2 * difference.abs() > 3 * (small + large)
}

fn fit(part: &Part, base: Color) -> Half {
    let base = base.map(|channel| channel as i16);
    let brightness = base.iter().sum::<i16>();
    let differences = part.brightness - all(brightness);
    let signs = differences.is_negative();
    let sizes = differences.abs();
    let doubled = sizes + sizes;
    let largest = doubled.reduce_max();
    // The error without any change of brightness.
    let mut flat = i32x4::ZERO;
    for (pixels, base) in part.channels.iter().zip(base) {
        let off = *pixels - all(base);
        flat += off.dot(off);
    }
    // How far every channel can move without being cut off.
    let [r, g, b] = base.map(|channel| channel.min(255 - channel));
    let room = r.min(g).min(b);

    let mut best = Half {
        error: i32::MAX,
        table: 0,
    };
    for (table, [small, large]) in MODIFIERS.into_iter().enumerate() {
        let limit = 3 * (small + large);
        let steps = doubled.simd_gt(all(limit)).select(all(large), all(small));
        let error = if room >= if largest > limit { large } else { small } {
            // Moving all three channels by `step` changes the squared error by
            // 3 * step^2 - 2 * step * size.
            flat + steps.dot(steps + steps + steps - doubled)
        } else {
            // Negates the steps of darker pixels.
            let steps = (steps ^ signs) - signs;
            let mut error = i32x4::ZERO;
            for (pixels, base) in part.channels.iter().zip(base) {
                let color = (all(base) + steps).max(i16x8::ZERO).min(all(255));
                let off = *pixels - color;
                error += off.dot(off);
            }
            error
        };
        let error = error.reduce_add();
        if error < best.error {
            best = Half { error, table };
        }
    }
    best
}

/// The pixels of each half, in rows if they are above each other.
const fn positions(flip: bool) -> [[usize; 8]; 2] {
    if flip {
        [[0, 1, 2, 3, 4, 5, 6, 7], [8, 9, 10, 11, 12, 13, 14, 15]]
    } else {
        [[0, 1, 4, 5, 8, 9, 12, 13], [2, 3, 6, 7, 10, 11, 14, 15]]
    }
}

/// Returns the best candidate if its error is below `limit`.
fn halves(pixels: &[Color; 16], flip: bool, limit: i32) -> Option<Candidate> {
    let positions = positions(flip);
    let parts = positions.map(|positions| {
        Part::new(&positions.map(|position| pixels.get(position).copied().unwrap_or_default()))
    });
    let sums = parts.map(|part| part.channels.map(|channel| i32::from(channel.reduce_add())));
    // Eight pixels, so a sum of 8 * 255 is full scale.
    let quantize = |sum: Color, levels: i32| sum.map(|sum| (sum * levels + 1020) / 2040);
    let [first, second] = &parts;
    let [first_sum, second_sum] = sums;
    let mut limit = limit;
    let mut best = None;

    let a = refine(first_sum, quantize(first_sum, 31), 31, expand5);
    let start = fit(first, a.map(expand5));
    if start.error < limit {
        // The second base is stored as a small step from the first.
        let mut b = refine(second_sum, quantize(second_sum, 31), 31, expand5);
        for (second, first) in b.iter_mut().zip(a) {
            *second = (*second).clamp(first - 4, first + 3).clamp(0, 31);
        }
        let end = fit(second, b.map(expand5));
        if start.error + end.error < limit {
            limit = start.error + end.error;
            let mut bits = 1u64 << 33;
            for (channel, (a, b)) in a.into_iter().zip(b).enumerate() {
                let step = (b - a) as u64 & 7;
                bits |= (a as u64) << (59 - 8 * channel) | step << (56 - 8 * channel);
            }
            best = Some((bits, [a, b].map(|base| base.map(expand5)), [start, end]));
        }
    }

    let a = refine(first_sum, quantize(first_sum, 15), 15, expand4);
    let start = fit(first, a.map(expand4));
    if start.error < limit {
        let b = refine(second_sum, quantize(second_sum, 15), 15, expand4);
        let end = fit(second, b.map(expand4));
        if start.error + end.error < limit {
            limit = start.error + end.error;
            let mut bits = 0u64;
            for (channel, (a, b)) in a.into_iter().zip(b).enumerate() {
                bits |= (a as u64) << (60 - 8 * channel) | (b as u64) << (56 - 8 * channel);
            }
            best = Some((bits, [a, b].map(|base| base.map(expand4)), [start, end]));
        }
    }

    let (mut bits, bases, tables) = best?;
    bits |= u64::from(flip) << 32;
    for (half, (part, base)) in parts.iter().zip(bases).enumerate() {
        let table = tables.get(half).map_or(0, |half| half.table);
        bits |= (table as u64) << (37 - 3 * half);
        let modifiers = MODIFIERS.get(table).copied().unwrap_or_default();
        let brightness = base.iter().sum::<i32>() as i16;
        let positions = positions.get(half).copied().unwrap_or_default();
        for (sum, position) in part.brightness.to_array().into_iter().zip(positions) {
            let difference = sum - brightness;
            bits |= u64::from(is_large(difference, modifiers)) << index_bit(position);
            bits |= u64::from(difference < 0) << (16 + index_bit(position));
        }
    }
    Some(Candidate { error: limit, bits })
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
        let sum = r + g + b;
        let mean = sum / 3;
        let hue = r * r + g * g + b * b - mean * (2 * sum - 3 * mean);
        hue + mean * mean / 8
    };
    // Break ties with the rounded colour first, then in B, G, R order.
    let mut least = spread(reds[1].1, greens[1].1, blues[1].1) << 5;
    let mut index = 1;
    for (_, db) in blues {
        for (_, dg) in greens {
            for (_, dr) in reds {
                let score = (spread(dr, dg, db) << 5) | index;
                least = least.min(score);
                index += 1;
            }
        }
    }
    if least & 31 == 0 {
        return start;
    }
    let index = (least & 31) - 1;
    [(r, index % 3), (g, index / 3 % 3), (b, index / 9)]
        .map(|(channel, offset)| (channel + offset - 1).clamp(0, levels))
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
    let low = i32::from(pixels.iter().copied().min().unwrap_or(0));
    let high = i32::from(pixels.iter().copied().max().unwrap_or(0));
    if low == high {
        // A multiplier of zero ignores the indices. Table 13 has an exact zero
        // for decoders that do not allow that.
        return alpha_block(low, 1, 13, [4; 16]).to_be_bytes();
    }
    let row = u8x16::from_array(*pixels);
    let mut best = i32::MAX;
    let mut winner = (0, 0, 0, [0; 8]);
    'tables: for (table, modifiers) in (0u64..).zip(&ALPHA_MODIFIERS) {
        let least = modifiers[3];
        let most = modifiers[7];
        let nearest = (high - low + (most - least) / 2) / (most - least);
        for multiplier in (nearest - 1).max(1)..=(nearest + 1).clamp(1, 15) {
            let center = (low + high - (most + least) * multiplier) / 2;
            for base in [center, center - 1, center + 1] {
                let base = clamp(base);
                let levels = modifiers.map(|step| clamp(base + step * multiplier) as u8);
                let mut diffs = u8x16::MAX;
                for level in levels {
                    let level = u128::from(level) * (u128::MAX / 255);
                    let level = u8x16::from_ne_bytes(level.to_ne_bytes());
                    diffs = diffs.min(row.max(level) - row.min(level));
                }
                let [a, b] = [i16x8::from_u8x16_low(diffs), i16x8::from_u8x16_high(diffs)];
                let error = (a.dot(a) + b.dot(b)).reduce_add();
                if error < best {
                    best = error;
                    winner = (base, multiplier, table, levels);
                    if error == 0 {
                        break 'tables;
                    }
                }
            }
        }
    }
    let (base, multiplier, table, levels) = winner;
    let indices = pixels.map(|pixel| {
        let choices = levels.into_iter().zip(0u64..);
        choices
            .min_by_key(|(value, _)| value.abs_diff(pixel))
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

    fn random() -> impl FnMut() -> u32 {
        let mut state = 1u32;
        move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        }
    }

    /// The encoder's own idea of its error must be what a decoder sees, which
    /// checks every bit position of every mode.
    #[test]
    fn predicts_what_a_decoder_reads() {
        let mut random = random();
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
                halves(&pixels, false, i32::MAX).unwrap(),
                halves(&pixels, true, i32::MAX).unwrap(),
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

    /// Most tables take a shortcut, and halves that cannot win are left out.
    #[test]
    fn finds_the_best_table_and_only_better_halves() {
        let mut random = random();
        for round in 0..4000 {
            let range = 1 + random() % (1 << (round % 9));
            let around = random().to_le_bytes();
            let mut color = || {
                std::array::from_fn(|channel| {
                    clamp(i32::from(around[channel]) + (random() % range) as i32)
                })
            };
            let pixels: [Color; 16] = std::array::from_fn(|_| color());
            let base = color();
            let [_, eight] = pixels.as_chunks::<8>().0 else {
                panic!("two halves")
            };
            let error = |[small, large]: [i16; 2]| {
                let errors = eight.map(|pixel| {
                    let difference = pixel.iter().sum::<i32>() - base.iter().sum::<i32>();
                    let is_large = 2 * difference.abs() > 3 * i32::from(small + large);
                    let step = i32::from(if is_large { large } else { small });
                    let step = if difference < 0 { -step } else { step };
                    distance(pixel, base.map(|channel| clamp(channel + step)))
                });
                errors.iter().sum::<i32>()
            };
            let errors = MODIFIERS.map(error);
            let least = *errors.iter().min().unwrap();
            let found = fit(&Part::new(eight), base);
            assert_eq!(found.error, least, "round {round}");
            assert_eq!(errors.iter().position(|e| *e == least), Some(found.table));

            let best = halves(&pixels, false, i32::MAX).unwrap();
            assert!(halves(&pixels, false, best.error).is_none());
            let same = halves(&pixels, false, best.error + 1).unwrap();
            assert_eq!(same.bits, best.bits);
        }
    }

    /// Other output needs a new `TRANSLATOR_REVISION`.
    #[test]
    fn keeps_its_output() {
        let mut random = random();
        let mut digest = 0xcbf2_9ce4_8422_2325u64;
        for round in 0..20_000 {
            let range = 1 + random() % (1 << (round % 9));
            let around = random().to_le_bytes();
            let pixels: [[u8; 4]; 16] = std::array::from_fn(|_| {
                around.map(|value| value.saturating_add((random() % range) as u8))
            });
            let color = encode_color(&pixels.map(|[r, g, b, _]| [r, g, b]));
            let alpha = encode_alpha(&pixels.map(|[.., a]| a));
            for byte in color.into_iter().chain(alpha) {
                digest = (digest ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
            }
        }
        assert_eq!(digest, 0xb7c6_feda_f07a_e6c2);
    }
}
