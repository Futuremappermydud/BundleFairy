//! Unpacks Unity's variant of crunch, which packs DXT blocks further.
//!
//! The format was learned from [texture2ddecoder](https://crates.io/crates/texture2ddecoder)
//! (MIT or Apache-2.0), a port of [Unity's crunch](https://github.com/Unity-Technologies/crunch)
//! (zlib). That port only reads the largest level, and panics on damaged input.

use bundle_fairy_core::{Error, Limits, Result};

use crate::{Layout, Source};

const SIGNATURE: usize = 0x4878;
const DXT1: usize = 0;
const DXT5: usize = 2;
/// Where the offsets of the levels start in the header.
const LEVELS: usize = 70;
/// The longest Huffman code.
const LONGEST: usize = 16;
/// The order in which the lengths of the codes for code lengths are stored.
const LENGTH_ORDER: [usize; 21] = [
    17, 18, 19, 20, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15, 16,
];
/// The index in a DXT5 alpha block of each level, from the first end to the
/// second.
const ALPHA_INDICES: [u64; 8] = [0, 2, 3, 4, 5, 6, 7, 1];

fn damaged(what: &str) -> Error {
    Error::Malformed(format!("crunched texture: {what}"))
}

/// Returns the DXT blocks in Unity's order: every image in turn, each with all
/// its levels.
pub fn unpack(data: &[u8], layout: Layout, limits: &Limits) -> Result<(Source, Vec<u8>)> {
    let field = |offset: usize, bytes: usize| number(data, offset, bytes);
    if field(0, 2)? != SIGNATURE {
        return Err(damaged("no signature"));
    }
    let known = [field(12, 2)?, field(14, 2)?, field(16, 1)?, field(17, 1)?];
    let Layout {
        width,
        height,
        mips,
        images,
    } = layout;
    if known != [width, height, mips, images].map(|size| size as usize) {
        return Err(damaged("its size is not that of the texture"));
    }
    let source = match field(18, 1)? {
        DXT1 => Source::Bc1,
        DXT5 => Source::Bc3,
        other => return Err(Error::Unsupported(format!("crunch format {other}"))),
    };
    let mut size = 0u64;
    for mip in 0..mips {
        let (across, down) = blocks(layout, mip);
        size = size.saturating_add((across * down * source.block_bytes()) as u64);
    }
    limits.check_unpacked(size.saturating_mul(images.into()))?;

    let mut tables = Bits::new(data, field(67, 3)?, field(65, 2)?)?;
    let references = tables.codes()?;
    let color = Palette {
        deltas: tables.codes()?,
        choices: tables.codes()?,
        ends: color_ends(data)?,
        indices: color_indices(data)?,
    };
    let alpha = match source {
        Source::Bc3 => Some(Palette {
            deltas: tables.codes()?,
            choices: tables.codes()?,
            ends: alpha_ends(data)?,
            indices: alpha_indices(data)?,
        }),
        _ => None,
    };
    // In a DXT5 block, alpha is first. In the packed data it comes second.
    let palettes: Vec<&Palette> = std::iter::once(&color).chain(&alpha).collect();

    let mut output = vec![Vec::new(); images as usize];
    for mip in 0..mips as usize {
        let start = field(LEVELS + 4 * mip, 4)?;
        let end = match mip + 1 < mips as usize {
            true => field(LEVELS + 4 * mip + 4, 4)?,
            false => data.len(),
        };
        let size = end.checked_sub(start);
        let size = size.ok_or_else(|| damaged("levels out of order"))?;
        let mut bits = Bits::new(data, start, size)?;
        level(
            &mut bits,
            &references,
            &palettes,
            blocks(layout, mip as u32),
            &mut output,
        )?;
    }
    Ok((source, output.concat()))
}

/// Blocks across and down in a level.
fn blocks(layout: Layout, mip: u32) -> (usize, usize) {
    let size = |full: u32| full.checked_shr(mip).unwrap_or(0).max(1).div_ceil(4) as usize;
    (size(layout.width), size(layout.height))
}

/// Everything that color or alpha blocks are made of.
struct Palette {
    /// Codes for how far to go on in `ends`.
    deltas: Codes,
    /// Codes for an item of `indices`.
    choices: Codes,
    /// The two ends of a block, as stored in it.
    ends: Vec<u64>,
    /// The index of each pixel, as stored in a block after its ends.
    indices: Vec<u64>,
}

/// What a column of blocks passes on to the row below.
#[derive(Clone, Default)]
struct Above {
    /// How the block in the next odd row gets its ends.
    reference: u32,
    /// Those of the last block, for each palette.
    ends: [usize; 2],
}

/// Unpacks one level of every image.
fn level(
    bits: &mut Bits,
    references: &Codes,
    palettes: &[&Palette],
    (across, down): (usize, usize),
    output: &mut [Vec<u8>],
) -> Result<()> {
    // Blocks come in groups of two by two, even past the edge.
    let mut columns = vec![Above::default(); across.next_multiple_of(2)];
    let mut ends = [0; 2];
    let mut group = 0;
    for image in output {
        for y in 0..down.next_multiple_of(2) {
            for (x, above) in columns.iter_mut().enumerate() {
                if y % 2 == 0 && x % 2 == 0 {
                    group = references.read(bits)?;
                }
                let reference = if y % 2 == 0 {
                    let own = group & 3;
                    above.reference = group >> 2 & 3;
                    group >>= 4;
                    own
                } else {
                    above.reference
                };
                match reference {
                    0 => {
                        for (end, palette) in ends.iter_mut().zip(palettes) {
                            *end += palette.deltas.read(bits)? as usize;
                            if *end >= palette.ends.len() {
                                *end -= palette.ends.len();
                            }
                        }
                        above.ends = ends;
                    }
                    1 => above.ends = ends,
                    _ => ends = above.ends,
                }
                let mut block = [[0; 8]; 2];
                for ((part, end), palette) in block.iter_mut().zip(ends).zip(palettes) {
                    let choice = palette.choices.read(bits)? as usize;
                    let (Some(ends), Some(indices)) =
                        (palette.ends.get(end), palette.indices.get(choice))
                    else {
                        return Err(damaged("a block outside its palette"));
                    };
                    *part = (ends | indices).to_le_bytes();
                }
                if x < across && y < down {
                    let [color, alpha] = block;
                    if palettes.len() > 1 {
                        image.extend(alpha);
                    }
                    image.extend(color);
                }
            }
        }
    }
    Ok(())
}

/// Finds a palette by where the header describes it, and returns its bits and
/// how many items it has.
fn palette(data: &[u8], header: usize) -> Result<(Bits<'_>, usize)> {
    let (offset, size) = (number(data, header, 3)?, number(data, header + 3, 3)?);
    let count = number(data, header + 6, 2)?;
    Ok((Bits::new(data, offset, size)?, count))
}

fn color_ends(data: &[u8]) -> Result<Vec<u64>> {
    let (mut bits, count) = palette(data, 33)?;
    let (five, six) = (bits.codes()?, bits.codes()?);
    let mut ends = [0u32; 6];
    let mut found = Vec::with_capacity(count);
    for _ in 0..count {
        for (index, value) in ends.iter_mut().enumerate() {
            // Red, green and blue of each end.
            let (codes, mask) = if index % 3 == 1 {
                (&six, 63)
            } else {
                (&five, 31)
            };
            *value = (*value + codes.read(&mut bits)?) & mask;
        }
        let [r, g, b, s, h, c] = ends;
        let packed = b | g << 5 | r << 11 | c << 16 | h << 21 | s << 27;
        found.push(packed.into());
    }
    Ok(found)
}

fn color_indices(data: &[u8]) -> Result<Vec<u64>> {
    let (mut bits, count) = palette(data, 41)?;
    let codes = bits.codes()?;
    let mut levels = 0u32;
    let mut found = Vec::with_capacity(count);
    for _ in 0..count {
        for shift in (0..32).step_by(4) {
            levels ^= codes.read(&mut bits)? << shift;
        }
        // Two bits a pixel, from the first end to the second: 0, 2, 3, 1.
        let packed = (levels ^ levels << 1) & 0xaaaa_aaaa | levels >> 1 & 0x5555_5555;
        found.push(u64::from(packed) << 32);
    }
    Ok(found)
}

fn alpha_ends(data: &[u8]) -> Result<Vec<u64>> {
    let (mut bits, count) = palette(data, 49)?;
    let codes = bits.codes()?;
    let (mut a, mut b) = (0, 0);
    let mut found = Vec::with_capacity(count);
    for _ in 0..count {
        a = (a + codes.read(&mut bits)?) & 0xff;
        b = (b + codes.read(&mut bits)?) & 0xff;
        found.push((a | b << 8).into());
    }
    Ok(found)
}

fn alpha_indices(data: &[u8]) -> Result<Vec<u64>> {
    let (mut bits, count) = palette(data, 57)?;
    let codes = bits.codes()?;
    let mut levels = 0u64;
    let mut found = Vec::with_capacity(count);
    for _ in 0..count {
        for shift in (0..48).step_by(6) {
            levels ^= u64::from(codes.read(&mut bits)?) << shift;
        }
        let mut packed = 0;
        for shift in (0..48).step_by(3) {
            let index = ALPHA_INDICES.get((levels >> shift & 7) as usize);
            packed |= index.copied().unwrap_or(0) << shift;
        }
        found.push(packed << 16);
    }
    Ok(found)
}

/// Reads a big-endian number of up to four bytes.
fn number(data: &[u8], offset: usize, bytes: usize) -> Result<usize> {
    let end = offset.saturating_add(bytes);
    let bytes = data.get(offset..end);
    let bytes = bytes.ok_or_else(|| damaged("it is cut off"))?;
    Ok(bytes
        .iter()
        .fold(0, |value, byte| value << 8 | usize::from(*byte)))
}

/// Reads bits, the highest of each byte first. There are zeros after the end,
/// as the last code may be looked up with more bits than it has.
struct Bits<'a> {
    rest: std::slice::Iter<'a, u8>,
    buffer: u32,
    count: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8], offset: usize, size: usize) -> Result<Self> {
        let data = data.get(offset..offset.saturating_add(size));
        let data = data.ok_or_else(|| damaged("it is cut off"))?;
        Ok(Self {
            rest: data.iter(),
            buffer: 0,
            count: 0,
        })
    }

    /// The next 16 bits, without moving on.
    fn peek(&mut self) -> u32 {
        while self.count < 16 {
            let byte = self.rest.next().copied().unwrap_or(0);
            self.buffer = self.buffer << 8 | u32::from(byte);
            self.count += 8;
        }
        self.buffer >> (self.count - 16) & 0xffff
    }

    /// Takes up to 16 bits.
    fn take(&mut self, count: usize) -> u32 {
        let value = self.peek() >> (16 - count);
        self.count -= count as u32;
        value
    }

    /// Reads the lengths of Huffman codes, which are packed the same way.
    fn codes(&mut self) -> Result<Codes> {
        let total = self.take(14) as usize;
        let mut lengths = [0; LENGTH_ORDER.len()];
        let sent = self.take(5) as usize;
        for symbol in LENGTH_ORDER.iter().take(sent) {
            let length = self.take(3) as u8;
            if let Some(slot) = lengths.get_mut(*symbol) {
                *slot = length;
            }
        }
        let packed = Codes::new(&lengths)?;
        let mut lengths: Vec<u8> = Vec::with_capacity(total);
        while lengths.len() < total {
            let last = lengths.last().copied();
            let (length, count) = match packed.read(self)? {
                17 => (Some(0), 3 + self.take(3)),
                18 => (Some(0), 11 + self.take(7)),
                19 => (last, 3 + self.take(2)),
                20 => (last, 7 + self.take(6)),
                length => (Some(length as u8), 1),
            };
            let length = length.ok_or_else(|| damaged("no code length to repeat"))?;
            let end = lengths.len() + count as usize;
            if end > total {
                return Err(damaged("too many code lengths"));
            }
            lengths.resize(end, length);
        }
        Codes::new(&lengths)
    }
}

/// Canonical Huffman codes: shorter ones come first, and those of one length
/// count up in the order of their symbols.
struct Codes {
    /// For each length from one: the first 16-bit value that is past its codes,
    /// and what to add to a code to get its place in `symbols`.
    lengths: [(u32, i32); LONGEST],
    symbols: Vec<u16>,
}

impl Codes {
    fn new(lengths: &[u8]) -> Result<Self> {
        let mut symbols = Vec::new();
        let mut found = [(0, 0); LONGEST];
        let mut code = 0u32;
        for (length, slot) in (1u8..).zip(&mut found) {
            let first = symbols.len();
            let all = (0u16..).zip(lengths);
            symbols.extend(
                all.filter(|(_, own)| **own == length)
                    .map(|(symbol, _)| symbol),
            );
            let count = (symbols.len() - first) as u32;
            if count > 0 {
                let end = (code + count) << (LONGEST as u32 - u32::from(length));
                if end > 1 << LONGEST {
                    return Err(damaged("too many codes"));
                }
                *slot = (end, first as i32 - code as i32);
            }
            code = (code + count) << 1;
        }
        Ok(Self {
            lengths: found,
            symbols,
        })
    }

    fn read(&self, bits: &mut Bits) -> Result<u32> {
        let next = bits.peek();
        for (length, (end, offset)) in (1usize..).zip(&self.lengths) {
            if next < *end {
                let place = bits.take(length) as i32 + offset;
                let symbol = usize::try_from(place).ok();
                let symbol = symbol.and_then(|place| self.symbols.get(place));
                return symbol
                    .map(|symbol| u32::from(*symbol))
                    .ok_or_else(|| damaged("a bad code"));
            }
        }
        Err(damaged("a bad code"))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Writer {
        bits: Vec<bool>,
    }

    impl Writer {
        fn put(&mut self, value: u32, count: u32) {
            let bits = (0..count)
                .rev()
                .map(|bit| value.checked_shr(bit).unwrap_or(0) & 1 == 1);
            self.bits.extend(bits);
        }

        /// Codes for `1 << length` symbols, each of which is its own code.
        fn codes(&mut self, length: u32) {
            let count = 1 << length;
            self.put(count, 14);
            let place = LENGTH_ORDER
                .iter()
                .position(|item| *item == length as usize);
            let place = place.unwrap() as u32;
            self.put(place + 1, 5);
            for index in 0..=place {
                self.put(u32::from(index == place), 3);
            }
            self.put(0, count);
        }

        fn bytes(&self) -> Vec<u8> {
            let bytes = self.bits.chunks(8);
            let byte = |bits: &[bool]| {
                let bits = bits.iter().zip((0..8).rev());
                bits.fold(0, |byte, (bit, shift)| byte | u8::from(*bit) << shift)
            };
            bytes.map(byte).collect()
        }
    }

    const EIGHT: Layout = Layout {
        width: 8,
        height: 8,
        mips: 2,
        images: 1,
    };

    /// An image of 8 by 8 pixels and its next level. Each palette has two items.
    fn packed(with_alpha: bool) -> Vec<u8> {
        packed_images(with_alpha, 1)
    }

    fn packed_images(with_alpha: bool, images: usize) -> Vec<u8> {
        let palettes = if with_alpha { 2 } else { 1 };
        let mut tables = Writer::default();
        tables.codes(8);
        for _ in 0..palettes {
            tables.codes(1);
            tables.codes(1);
        }
        // Red to black, then blue to black. Each item adds to the last.
        let mut color_ends = Writer::default();
        color_ends.codes(5);
        color_ends.codes(6);
        for item in [[31, 0, 0, 0, 0, 0], [1, 0, 31, 0, 0, 0]] {
            for (index, delta) in item.into_iter().enumerate() {
                color_ends.put(delta, if index % 3 == 1 { 6 } else { 5 });
            }
        }
        // Only the first end, then only the second.
        let mut color_indices = Writer::default();
        color_indices.codes(4);
        color_indices.put(0, 32);
        color_indices.put(u32::MAX, 32);
        let mut alpha_ends = Writer::default();
        alpha_ends.codes(8);
        for delta in [255, 0, 129, 64] {
            alpha_ends.put(delta, 8);
        }
        let mut alpha_indices = Writer::default();
        alpha_indices.codes(6);
        for levels in [0, 0, u32::MAX, u32::MAX] {
            alpha_indices.put(levels, 24);
        }

        let mut large = Writer::default();
        // The second block has the ends of the one to its left, the third those
        // of the one above, and the others their own.
        large.put(0b0001_1000, 8);
        for (delta, choice) in [(Some(1), 0), (None, 1), (None, 1), (Some(1), 0)] {
            if let Some(delta) = delta {
                (0..palettes).for_each(|_| large.put(delta, 1));
            }
            (0..palettes).for_each(|_| large.put(choice, 1));
        }
        let mut small = Writer::default();
        small.put(0, 8);
        // Only the first block is inside the image.
        small.put(0, 4 * 2 * palettes);
        // Levels contain the faces back-to-back, without byte alignment.
        large.bits = large.bits.repeat(images);
        small.bits = small.bits.repeat(images);

        let mut data = vec![0; LEVELS + 8];
        let mut put = |offset: usize, bytes: usize, value: usize| {
            let value = value.to_be_bytes();
            data[offset..offset + bytes].copy_from_slice(&value[value.len() - bytes..]);
        };
        put(0, 2, SIGNATURE);
        put(12, 2, 8);
        put(14, 2, 8);
        put(16, 1, 2);
        put(17, 1, images);
        put(18, 1, if with_alpha { DXT5 } else { DXT1 });
        let mut parts: Vec<u8> = Vec::new();
        let mut place = |part: &Writer| {
            let part = part.bytes();
            let offset = LEVELS + 8 + parts.len();
            parts.extend(&part);
            (offset, part.len())
        };
        let (offset, size) = place(&tables);
        put(67, 3, offset);
        put(65, 2, size);
        let lists = [&color_ends, &color_indices, &alpha_ends, &alpha_indices];
        for (header, list) in (33..).step_by(8).zip(lists).take(2 * palettes as usize) {
            let (offset, size) = place(list);
            put(header, 3, offset);
            put(header + 3, 3, size);
            put(header + 6, 2, 2);
        }
        for (header, level) in [(LEVELS, &large), (LEVELS + 4, &small)] {
            put(header, 4, place(level).0);
        }
        data.extend(parts);
        data
    }

    #[test]
    fn unpacks_every_level() {
        let red = |index| [0, 0xf8, 0, 0, index, index, index, index];
        let blue = |index| [0x1f, 0, 0, 0, index, index, index, index];
        let limits = Limits::default();
        let (source, blocks) = unpack(&packed(false), EIGHT, &limits).unwrap();
        assert_eq!(source, Source::Bc1);
        let colors = [blue(0), blue(0x55), blue(0x55), red(0), red(0)];
        assert_eq!(blocks.as_chunks::<8>().0, colors);

        let (source, blocks) = unpack(&packed(true), EIGHT, &limits).unwrap();
        assert_eq!(source, Source::Bc3);
        // Index 1 is the second end, in three bits a pixel.
        let second = [0x49, 0x92, 0x24];
        let [a, b, c] = second;
        let faint = [128, 64, a, b, c, a, b, c];
        let clear = [128, 64, 0, 0, 0, 0, 0, 0];
        let solid = [255, 0, 0, 0, 0, 0, 0, 0];
        let alphas = [clear, faint, faint, solid, solid];
        let expected: Vec<_> = alphas.into_iter().zip(colors).collect();
        let found = blocks.as_chunks::<8>().0.as_chunks::<2>().0;
        let found: Vec<_> = found
            .iter()
            .map(|[alpha, color]| (*alpha, *color))
            .collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn cube_stores_each_face_with_its_mip_tail() {
        let limits = Limits::default();
        let cube = Layout { images: 6, ..EIGHT };
        for alpha in [false, true] {
            let (format, one) = unpack(&packed(alpha), EIGHT, &limits).unwrap();
            let (source, all) = unpack(&packed_images(alpha, 6), cube, &limits).unwrap();
            assert_eq!(source, format);
            assert_eq!(all, one.repeat(6));
            let rgba = crate::to_rgba8(&all, source, cube, &limits).unwrap();
            assert_eq!(rgba.data.len(), 6 * (8 * 8 + 4 * 4) * 4);
            let mobile = crate::to_etc2(&all, source, cube, &limits).unwrap();
            assert_eq!(mobile.data.len(), 6 * 5 * source.block_bytes());
        }
    }

    #[test]
    fn damaged_input_does_not_panic() {
        let limits = Limits::default();
        for with_alpha in [false, true] {
            let data = packed(with_alpha);
            for end in 0..data.len() {
                let _ = unpack(&data[..end], EIGHT, &limits);
            }
            assert!(unpack(&data[..LEVELS], EIGHT, &limits).is_err());
            for index in 0..data.len() {
                for value in [0, 1, 0x7f, 0x80, 0xff] {
                    let mut data = data.clone();
                    data[index] ^= value;
                    let _ = unpack(&data, EIGHT, &limits);
                }
            }
            let other = Layout { width: 16, ..EIGHT };
            assert!(unpack(&data, other, &limits).is_err());
        }
    }
}
