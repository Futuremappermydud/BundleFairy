//! Reads ASTC blocks, as the Khronos Data Format Specification describes them.
//!
//! Only the profile for ordinary colours is read, as blocks with a high dynamic
//! range need a texture format of their own.

/// The size of a block, which Unity only has square ones of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Astc {
    X4 = 4,
    X5 = 5,
    X6 = 6,
    X8 = 8,
    X10 = 10,
    X12 = 12,
}

/// The largest block has 12 by 12 pixels.
pub const MOST_PIXELS: usize = 144;
type Pixels = [[u8; 4]; MOST_PIXELS];
/// What a GPU shows for a block that is not valid.
const MAGENTA: [u8; 4] = [255, 0, 255, 255];

/// Why a block has no colours.
enum Without {
    /// It is not valid.
    Colors,
    /// It has a high dynamic range.
    LowRange,
}

/// Decodes a block row by row. Returns `None` if it has a high dynamic range.
pub fn decode(block: &[u8; 16], size: Astc) -> Option<Pixels> {
    match read(u128::from_le_bytes(*block), size as u32) {
        Ok(pixels) => Some(pixels),
        Err(Without::Colors) => Some([MAGENTA; MOST_PIXELS]),
        Err(Without::LowRange) => None,
    }
}

fn read(block: u128, size: u32) -> Result<Pixels, Without> {
    if bits(block, 0, 9) == 0b1_1111_1100 {
        return single_color(block).map(|color| [color; MOST_PIXELS]);
    }
    let grid = Grid::read(block, size).ok_or(Without::Colors)?;
    let partitions = bits(block, 11, 2) + 1;
    if grid.planes == 2 && partitions == 4 {
        return Err(Without::Colors);
    }
    // Weights grow down from the end, with the colours before them.
    let mut end = 128 - grid.range.length(grid.count());
    let mut below = |count: u32| {
        end = end.checked_sub(count).ok_or(Without::Colors)?;
        Ok(bits(block, end, count))
    };
    let mut kinds = [0; 4];
    let start = if partitions == 1 {
        kinds = [bits(block, 13, 4); 4];
        17
    } else {
        let field = bits(block, 23, 6);
        if let Some(class) = (field & 3).checked_sub(1) {
            // Each partition adds 0 or 1 to the class, and has a mode.
            let field = field >> 2 | below(3 * partitions - 4)? << 4;
            for (index, kind) in (0..partitions).zip(&mut kinds) {
                let mode = field >> (partitions + 2 * index) & 3;
                *kind = (class + (field >> index & 1)) << 2 | mode;
            }
        } else {
            kinds = [field >> 2; 4];
        }
        29
    };
    // The channel that the second plane of weights is for.
    let second = if grid.planes == 2 { below(2)? } else { 4 };

    let kinds = kinds.iter().take(partitions as usize);
    let count = kinds.clone().map(|kind| ((kind >> 2) + 1) * 2).sum();
    let space = end.checked_sub(start).ok_or(Without::Colors)?;
    let mut ranges = RANGES.iter().skip(FIRST_COLOR_RANGE).rev();
    let range = ranges.find(|range| count <= 18 && range.length(count) <= space);
    let range = range.ok_or(Without::Colors)?;
    let mut values = [0; 18];
    range.read(block >> start, count, &mut values, Range::color);
    let mut ends = [[[0; 4]; 2]; 4];
    let mut rest = values.as_slice();
    for (kind, ends) in kinds.zip(&mut ends) {
        let (values, tail) = rest
            .split_at_checked((*kind as usize / 4 + 1) * 2)
            .ok_or(Without::Colors)?;
        rest = tail;
        *ends = colors(*kind, values).ok_or(Without::LowRange)?;
    }

    let mut weights = [0; 64];
    let from_end = block.reverse_bits();
    grid.range
        .read(from_end, grid.count(), &mut weights, Range::weight);
    let seed = bits(block, 13, 10);
    let mut pixels = [[0; 4]; MOST_PIXELS];
    let places = (0..size).flat_map(|y| (0..size).map(move |x| (x, y)));
    for (pixel, (x, y)) in pixels.iter_mut().zip(places) {
        let partition = match partitions {
            1 => 0,
            _ => partition(seed, x, y, partitions, size * size < 31),
        };
        let [low, high] = ends.get(partition).copied().unwrap_or_default();
        let first = grid.weight(&weights, 0, x, y, size);
        let other = match grid.planes {
            1 => first,
            _ => grid.weight(&weights, 1, x, y, size),
        };
        let channels = low.into_iter().zip(high).zip(0..);
        for (out, ((low, high), channel)) in pixel.iter_mut().zip(channels) {
            let weight = if channel == second { other } else { first };
            // The 16 bits that a GPU has for 8, of which it keeps the top ones.
            let [low, high] = [low, high].map(|end: i32| (end as u32) << 8 | 0x80);
            *out = ((low * (64 - weight) + high * weight + 32) >> 14) as u8;
        }
    }
    Ok(pixels)
}

fn bits(value: u128, start: u32, count: u32) -> u32 {
    (value.checked_shr(start).unwrap_or(0) & ((1 << count) - 1)) as u32
}

/// A block with one colour, and the part of the texture that has it too.
fn single_color(block: u128) -> Result<[u8; 4], Without> {
    if bits(block, 9, 1) == 1 {
        return Err(Without::LowRange);
    }
    let [left, right, top, bottom] = [12, 25, 38, 51].map(|start| bits(block, start, 13));
    let is_unknown = [left, right, top, bottom] == [0x1fff; 4];
    if bits(block, 10, 2) != 3 || !is_unknown && (left >= right || top >= bottom) {
        return Err(Without::Colors);
    }
    // Only the high byte of each number.
    Ok([72, 88, 104, 120].map(|start| bits(block, start, 8) as u8))
}

#[derive(Clone, Copy)]
enum Digit {
    /// Only bits.
    None,
    /// Five numbers from 0 to 2 share 8 bits.
    Trit,
    /// Three numbers from 0 to 4 share 7 bits.
    Quint,
}

/// How numbers are packed: each has some bits, below a digit that is not a
/// power of two.
#[derive(Clone, Copy)]
struct Range {
    digit: Digit,
    bits: u32,
}

const fn range(digit: Digit, bits: u32) -> Range {
    Range { digit, bits }
}

/// By size. Weights use the first 12, and colours those from 6 values on.
const RANGES: [Range; 21] = [
    range(Digit::None, 1),
    range(Digit::Trit, 0),
    range(Digit::None, 2),
    range(Digit::Quint, 0),
    range(Digit::Trit, 1),
    range(Digit::None, 3),
    range(Digit::Quint, 1),
    range(Digit::Trit, 2),
    range(Digit::None, 4),
    range(Digit::Quint, 2),
    range(Digit::Trit, 3),
    range(Digit::None, 5),
    range(Digit::Quint, 3),
    range(Digit::Trit, 4),
    range(Digit::None, 6),
    range(Digit::Quint, 4),
    range(Digit::Trit, 5),
    range(Digit::None, 7),
    range(Digit::Quint, 5),
    range(Digit::Trit, 6),
    range(Digit::None, 8),
];
const FIRST_COLOR_RANGE: usize = 4;

impl Range {
    /// How many bits some numbers take.
    fn length(self, count: u32) -> u32 {
        let digits = match self.digit {
            Digit::None => 0,
            Digit::Trit => (8 * count).div_ceil(5),
            Digit::Quint => (7 * count).div_ceil(3),
        };
        digits + count * self.bits
    }

    /// Reads numbers from the lowest bits up, and scales them with `scale`.
    fn read(
        self,
        mut source: u128,
        count: u32,
        output: &mut [i32],
        scale: impl Fn(Self, u32, u32) -> u32,
    ) {
        let mut take = |count: u32| {
            let value = bits(source, 0, count);
            source >>= count;
            value
        };
        // How the bits of the shared digits are spread between the numbers.
        let spread: &[u32] = match self.digit {
            Digit::None => &[0],
            Digit::Trit => &[2, 2, 1, 2, 1],
            Digit::Quint => &[3, 2, 2],
        };
        let output = output.get_mut(..count as usize).unwrap_or_default();
        for group in output.chunks_mut(spread.len()) {
            let (mut low, mut shared, mut at) = ([0; 5], 0, 0);
            for ((_, low), count) in group.iter().zip(&mut low).zip(spread) {
                *low = take(self.bits);
                shared |= take(*count) << at;
                at += count;
            }
            let digits = match self.digit {
                Digit::None => [0; 5],
                Digit::Trit => trits(shared),
                Digit::Quint => quints(shared),
            };
            for (out, (low, digit)) in group.iter_mut().zip(low.into_iter().zip(digits)) {
                *out = scale(self, digit, low) as i32;
            }
        }
    }

    /// Scales a number for a colour to 0 to 255.
    fn color(self, digit: u32, low: u32) -> u32 {
        let high = low >> 1;
        let (step, spread) = match (self.digit, self.bits) {
            (Digit::None, count) => {
                let wide = low << (8 - count);
                return wide | wide >> count | wide >> (2 * count) | wide >> (3 * count).min(31);
            }
            (Digit::Trit, 1) => (204, 0),
            (Digit::Trit, 2) => (93, high * 0b1_0001_0110),
            (Digit::Trit, 3) => (44, high << 7 | high << 2 | high),
            (Digit::Trit, 4) => (22, high << 6 | high),
            (Digit::Trit, 5) => (11, high << 5 | high >> 2),
            (Digit::Trit, _) => (5, high << 4 | high >> 4),
            (Digit::Quint, 1) => (113, 0),
            (Digit::Quint, 2) => (54, high * 0b1_0000_1100),
            (Digit::Quint, 3) => (26, high << 7 | high << 1 | high >> 1),
            (Digit::Quint, 4) => (13, high << 6 | high >> 1),
            (Digit::Quint, _) => (6, high << 5 | high >> 3),
        };
        let flip = (low & 1) * 0x1ff;
        flip & 0x80 | ((digit * step + spread) ^ flip) >> 2
    }

    /// Scales a number for a weight to 0 to 64.
    fn weight(self, digit: u32, low: u32) -> u32 {
        let high = low >> 1;
        let scaled = match (self.digit, self.bits) {
            (Digit::None, 1) => low * 63,
            (Digit::None, 2) => low * 21,
            (Digit::None, 3) => low * 9,
            (Digit::None, 4) => low << 2 | low >> 2,
            (Digit::None, _) => low << 1 | low >> 4,
            (Digit::Trit, 0) => [0, 32, 63, 0, 0]
                .into_iter()
                .nth(digit as usize)
                .unwrap_or(0),
            (Digit::Quint, 0) => [0, 16, 32, 47, 63]
                .into_iter()
                .nth(digit as usize)
                .unwrap_or(0),
            (kind, count) => {
                let (step, spread) = match (kind, count) {
                    (Digit::Trit, 1) => (50, 0),
                    (Digit::Trit, 2) => (23, high * 0b100_0101),
                    (Digit::Trit, _) => (11, high << 5 | high),
                    (_, 1) => (28, 0),
                    _ => (13, high * 0b100_0010),
                };
                let flip = (low & 1) * 0x7f;
                flip & 0x20 | ((digit * step + spread) ^ flip) >> 2
            }
        };
        scaled + u32::from(scaled > 32)
    }
}

/// Unpacks five numbers from 0 to 2.
fn trits(shared: u32) -> [u32; 5] {
    let bit = |at: u32| shared >> at & 1;
    let (rest, d, e) = if shared >> 2 & 7 == 7 {
        (shared >> 5 << 2 | shared & 3, 2, 2)
    } else if shared >> 5 & 3 == 3 {
        (shared & 0x1f, bit(7), 2)
    } else {
        (shared & 0x1f, shared >> 5 & 3, bit(7))
    };
    let (low, middle, top) = (rest & 3, rest >> 2 & 3, rest >> 4);
    let one = |pair: u32| pair & 2 | pair & 1 & !(pair >> 1);
    let [a, b, c] = if low == 3 {
        [one(middle), top, 2]
    } else if middle == 3 {
        [low, 2, 2]
    } else {
        [one(low), middle, top]
    };
    [a, b, c, d, e]
}

/// Unpacks three numbers from 0 to 4.
fn quints(shared: u32) -> [u32; 5] {
    let last = shared & 1;
    let (rest, c) = if shared >> 1 & 3 == 3 {
        if shared >> 5 & 3 == 0 {
            let c = (last << 2) | ((shared >> 3 & 3) * (1 - last));
            return [4, 4, c, 0, 0];
        }
        ((shared & 0x18) | ((!(shared >> 5) & 3) << 1) | last, 4)
    } else {
        (shared & 0x1f, shared >> 5)
    };
    let (low, high) = (rest & 7, rest >> 3);
    if low == 5 {
        [high, 4, c, 0, 0]
    } else {
        [low, high, c, 0, 0]
    }
}

/// The weights of a block, which often has fewer of them than pixels.
struct Grid {
    width: u32,
    height: u32,
    planes: u32,
    range: Range,
}

impl Grid {
    /// Returns `None` if the block cannot have such a grid.
    fn read(block: u128, size: u32) -> Option<Self> {
        let (a, b) = (bits(block, 5, 2), bits(block, 7, 2));
        let (mut is_double, mut is_precise) = (bits(block, 10, 1), bits(block, 9, 1));
        let (index, [width, height]) = if bits(block, 0, 2) != 0 {
            let size = match (bits(block, 2, 2), b) {
                (0, _) => [b + 4, a + 2],
                (1, _) => [b + 8, a + 2],
                (2, _) => [a + 2, b + 8],
                (_, 0 | 1) => [a + 2, b + 6],
                _ => [b, a + 2],
            };
            (bits(block, 0, 2), size)
        } else {
            let size = match (b, a) {
                (0, _) => [12, a + 2],
                (1, _) => [a + 2, 12],
                (2, _) => {
                    (is_double, is_precise) = (0, 0);
                    [a + 6, bits(block, 9, 2) + 6]
                }
                (_, 0) => [6, 10],
                (_, 1) => [10, 6],
                _ => return None,
            };
            (bits(block, 2, 2), size)
        };
        let index = (index << 1 | bits(block, 4, 1)).checked_sub(2)? + 6 * is_precise;
        let grid = Self {
            width,
            height,
            planes: 1 + is_double,
            range: RANGES.get(index as usize).copied()?,
        };
        let is_valid = width <= size
            && height <= size
            && grid.count() <= 64
            && (24..=96).contains(&grid.range.length(grid.count()));
        is_valid.then_some(grid)
    }

    fn count(&self) -> u32 {
        self.width * self.height * self.planes
    }

    /// The weight of a pixel, from the four that are closest.
    fn weight(&self, weights: &[i32; 64], plane: u32, x: u32, y: u32, size: u32) -> u32 {
        let step = (1024 + size / 2) / (size - 1);
        let place = |at: u32, count: u32| {
            let place = (step * at * (count - 1) + 32) >> 6;
            (place >> 4, place & 15)
        };
        let ((left, across), (top, down)) = (place(x, self.width), place(y, self.height));
        let both = (across * down + 8) >> 4;
        let first = top * self.width + left;
        let shares = [
            (first, 16 + both - across - down),
            (first + 1, across - both),
            (first + self.width, down - both),
            (first + self.width + 1, both),
        ];
        let sum: u32 = shares
            .iter()
            .map(|(index, share)| {
                let weight = weights.get((index * self.planes + plane) as usize);
                weight.map_or(0, |weight| *weight as u32 * share)
            })
            .sum();
        (sum + 8) >> 4
    }
}

/// The two colours that a partition has between. Returns `None` if they have a
/// high dynamic range.
fn colors(kind: u32, values: &[i32]) -> Option<[[i32; 4]; 2]> {
    let mut v = [0; 8];
    for (to, from) in v.iter_mut().zip(values) {
        *to = *from;
    }
    // The odd numbers are what to add to the even ones, which get their top bit.
    let mut moved = v;
    for [base, offset] in moved.as_chunks_mut::<2>().0 {
        *base = *base >> 1 | *offset & 0x80;
        *offset = *offset >> 1 & 0x3f;
        if *offset & 0x20 != 0 {
            *offset -= 0x40;
        }
    }
    let scaled = [v[0], v[1], v[2]].map(|value| (value * v[3]) >> 8);
    let blue = |[r, g, b, a]: [i32; 4]| [(r + b) >> 1, (g + b) >> 1, b, a];
    let pair = |v: [i32; 8], is_opaque: bool, is_swapped: bool| {
        let [low, high] = if is_opaque { [255; 2] } else { [v[6], v[7]] };
        let ends = [[v[0], v[2], v[4], low], [v[1], v[3], v[5], high]];
        if is_swapped {
            [blue(ends[1]), blue(ends[0])]
        } else {
            ends
        }
    };
    let ends = match kind {
        0 => [[v[0], v[0], v[0], 255], [v[1], v[1], v[1], 255]],
        1 => {
            let low = v[0] >> 2 | v[1] & 0xc0;
            let high = low + (v[1] & 0x3f);
            [[low, low, low, 255], [high, high, high, 255]]
        }
        4 => [[v[0], v[0], v[0], v[2]], [v[1], v[1], v[1], v[3]]],
        5 => {
            let [low, add, alpha, more, ..] = moved;
            let high = low + add;
            [[low, low, low, alpha], [high, high, high, alpha + more]]
        }
        6 | 10 => {
            let [low, high] = if kind == 6 { [255; 2] } else { [v[4], v[5]] };
            let [r, g, b] = scaled;
            [[r, g, b, low], [v[0], v[1], v[2], high]]
        }
        8 | 12 => pair(v, kind == 8, v[1] + v[3] + v[5] < v[0] + v[2] + v[4]),
        9 | 13 => {
            let is_swapped = moved[1] + moved[3] + moved[5] < 0;
            for [base, offset] in moved.as_chunks_mut::<2>().0 {
                *offset += *base;
            }
            pair(moved, kind == 9, is_swapped)
        }
        _ => return None,
    };
    Some(ends.map(|end| end.map(|value| value.clamp(0, 255))))
}

/// Which partition a pixel is in, by the function that the format defines.
fn partition(seed: u32, x: u32, y: u32, count: u32, is_small: bool) -> usize {
    let (x, y) = if is_small { (x << 1, y << 1) } else { (x, y) };
    let seed = seed + (count - 1) * 1024;
    let mut hash = seed;
    hash ^= hash >> 15;
    hash = hash.wrapping_sub(hash << 17);
    hash = hash.wrapping_add(hash << 7);
    hash = hash.wrapping_add(hash << 4);
    hash ^= hash >> 5;
    hash = hash.wrapping_add(hash << 16);
    hash ^= hash >> 7;
    hash ^= hash >> 3;
    hash ^= hash << 6;
    hash ^= hash >> 17;

    let wide = if count == 3 { 6 } else { 5 };
    let narrow = if seed & 2 != 0 { 4 } else { 5 };
    let shifts = if seed & 1 != 0 {
        [narrow, wide]
    } else {
        [wide, narrow]
    };
    let [across, down] = shifts;
    let part = |index: u32| {
        // Each direction has 4 bits, which are squared.
        let step = |start: u32, shift: u32| {
            let bits = (hash >> start) & 15;
            (bits * bits) >> shift
        };
        let along = step(8 * index, across) * x + step(8 * index + 4, down) * y;
        (along + (hash >> (14 - 4 * index))) & 0x3f
    };
    let mut best = (part(0), 0);
    for index in 1..count {
        let value = part(index);
        if value > best.0 {
            best = (value, index as usize);
        }
    }
    best.1
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZES: [Astc; 6] = [Astc::X4, Astc::X5, Astc::X6, Astc::X8, Astc::X10, Astc::X12];

    /// For each size 16 random blocks, and what an Apple M4 GPU reads from them
    /// through Metal. They have each kind of colour, up to four partitions, one
    /// or two planes of weights, a single colour, or are not valid.
    const REFERENCE: &[u8] = include_bytes!("astc/reference.bin");

    #[test]
    fn reads_blocks_as_a_gpu_does() {
        let mut rest = REFERENCE;
        for size in SIZES {
            let (blocks, tail) = rest.split_at(16 * 16);
            let pixels = size as usize * size as usize;
            let (expected, tail) = tail.split_at(16 * pixels * 4);
            rest = tail;
            let blocks = blocks.as_chunks::<16>().0;
            for (index, block) in blocks.iter().enumerate() {
                let found = decode(block, size).unwrap();
                let expected = &expected.as_chunks::<4>().0[index * pixels..][..pixels];
                for (place, (found, expected)) in found.iter().zip(expected).enumerate() {
                    let close = |(a, b): (&u8, &u8)| a.abs_diff(*b) <= 1;
                    assert!(
                        found.iter().zip(expected).all(close),
                        "{size:?} block {index} pixel {place}: {found:?} for {expected:?}"
                    );
                }
            }
        }
        assert!(rest.is_empty());
    }

    #[test]
    fn refuses_a_high_dynamic_range() {
        // One partition, a grid of 4 by 4 weights with 2 bits each.
        let block = |kind: u128| (0x42 | kind << 13).to_le_bytes();
        for kind in 0..16 {
            let is_high = [2, 3, 7, 11, 14, 15].contains(&kind);
            assert_eq!(decode(&block(kind), Astc::X4).is_none(), is_high, "{kind}");
        }
        // A single colour, as 16-bit floats and as integers.
        assert!(decode(&(!0u128 << 9 | 0x1fc).to_le_bytes(), Astc::X4).is_none());
        assert!(decode(&((!0u128 << 9 | 0x1fc) & !0x200).to_le_bytes(), Astc::X4).is_some());
    }

    #[test]
    fn any_block_can_be_read() {
        // A generator from Marsaglia's "Xorshift RNGs".
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..50_000 {
            let block = u128::from(random()) << 64 | u128::from(random());
            for size in SIZES {
                decode(&block.to_le_bytes(), size);
            }
        }
    }
}
