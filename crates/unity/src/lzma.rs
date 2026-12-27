//! Reads the LZMA streams that Unity packs whole bundles in.
//!
//! Most of the time that a PC conversion takes goes into this. Unity states the
//! unpacked size, and we hold all of the input and the output, so the output
//! itself can be the dictionary, and nothing has to stop and resume.
//!
//! The format is described in the LZMA specification by Igor Pavlov. Values are
//! coded a bit at a time, and each bit depends on the one before it. So bits
//! that are hard to guess are read without branches, and both candidates for
//! the next probability are loaded before the bit that chooses is known.

use std::hint::select_unpredictable as select;

use bundle_fairy_core::{Error, Result};

/// Below this the range needs another byte of input.
const TOP: u32 = 1 << 24;
/// A probability is the chance of a zero, out of `1 << PROB_BITS`.
const PROB_BITS: u32 = 11;
const PROB_ONE: u16 = 1 << PROB_BITS;
const EVEN: u16 = PROB_ONE / 2;
/// How fast probabilities adapt.
const MOVE_BITS: u32 = 5;

const SHORTEST_MATCH: usize = 2;
/// The distance that marks the end of a stream.
const END_MARKER: u32 = u32::MAX;

/// States below this follow a literal, the others a match.
const FIRST_MATCH_STATE: usize = 7;
/// The state after a literal, by the one before it.
const AFTER_LITERAL: [u8; 16] = [0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 4, 5, 0, 0, 0, 0];

fn malformed(why: &str) -> Error {
    Error::Malformed(format!("LZMA block: {why}"))
}

/// Unpacks a stream that starts with its properties and dictionary size. Fails
/// unless it fills `out` exactly and ends there.
pub(crate) fn unpack(packed: &[u8], out: &mut [u8]) -> Result<()> {
    let [properties, a, b, c, d, input @ ..] = packed else {
        return Err(malformed("missing properties"));
    };
    let properties = usize::from(*properties);
    if properties >= 9 * 5 * 5 {
        return Err(malformed("unknown properties"));
    }
    let context_bits = properties % 9;
    let literal_mask = (1 << (properties / 9 % 5)) - 1;
    let position_mask = (1 << (properties / 45)) - 1;
    let dictionary = u32::from_le_bytes([*a, *b, *c, *d]) as usize;
    let farthest = dictionary.min(out.len()).max(4096).next_multiple_of(16);

    let mut range = Range::new(input)?;
    let mut model = Model::new((literal_mask + 1) << context_bits);
    let mut state = 0;
    let mut distances = [0u32; 4];
    let mut previous = 0u8;
    let mut at = 0;
    let mut is_full = false;
    loop {
        if at == out.len() {
            range.normalize();
            range.check()?;
            if range.code == 0 {
                return Ok(());
            }
            // Only an end marker may follow.
            if is_full {
                return Err(malformed("it is longer than its size"));
            }
            is_full = true;
        }
        range.check()?;
        let position = at & position_mask;
        if !range.flag(entry(entry(&mut model.is_match, state), position)) {
            let context = ((at & literal_mask) << context_bits)
                + (usize::from(previous) >> (8 - context_bits));
            let probs = model
                .literals
                .get_mut(context)
                .ok_or_else(|| malformed("literal"))?;
            previous = if state < FIRST_MATCH_STATE {
                range.tree::<8, _>(probs) as u8
            } else {
                let from = at.wrapping_sub(distances[0] as usize + 1);
                range.literal_after_match(probs, out.get(from).copied().unwrap_or(0))
            };
            *out.get_mut(at)
                .ok_or_else(|| malformed("it is longer than its size"))? = previous;
            at += 1;
            state = usize::from(AFTER_LITERAL.get(state).copied().unwrap_or(0));
            continue;
        }

        let follows_literal = state < FIRST_MATCH_STATE;
        let mut length = 1;
        if !range.flag(entry(&mut model.is_repeat, state)) {
            length = model.match_length.read(&mut range, position);
            let [a, b, c, _] = distances;
            distances = [model.distance(&mut range, length), a, b, c];
            state = select(follows_literal, 7, 10);
            if distances[0] == END_MARKER {
                range.normalize();
                range.check()?;
                if is_full && range.code == 0 {
                    return Ok(());
                }
                return Err(malformed("it is shorter than its size"));
            }
        } else {
            let [a, b, c, d] = distances;
            let mut is_long = true;
            if !range.flag(entry(&mut model.is_first, state)) {
                is_long = range.flag(entry(entry(&mut model.is_long, state), position));
            } else if !range.flag(entry(&mut model.is_second, state)) {
                distances = [b, a, c, d];
            } else if !range.flag(entry(&mut model.is_third, state)) {
                distances = [c, a, b, d];
            } else {
                distances = [d, a, b, c];
            }
            if is_long {
                length = model.repeat_length.read(&mut range, position);
                state = select(follows_literal, 8, 11);
            } else {
                state = select(follows_literal, 9, 11);
            }
        }
        let distance = distances[0] as usize + 1;
        if distance > at.min(farthest) {
            return Err(malformed("a match starts before the data"));
        }
        if length > out.len() - at {
            return Err(malformed("it is longer than its size"));
        }
        repeat(out, at, distance, length);
        at += length;
        previous = out.get(at - 1).copied().unwrap_or(0);
    }
}

/// Repeats `length` bytes from `distance` before `at`. It may also change the
/// next 16 bytes, which have not been read yet.
#[inline(always)]
fn repeat(out: &mut [u8], at: usize, distance: usize, length: usize) {
    const STEP: usize = 8;
    let Some(span) = out.get_mut(at - distance..) else {
        return;
    };
    if distance >= STEP && distance + length + 2 * STEP <= span.len() {
        // Most matches fit in the first two steps.
        for pair in (0..length).step_by(2 * STEP) {
            for from in [pair, pair + STEP] {
                let bytes = span.get(from..).and_then(|rest| rest.first_chunk::<STEP>());
                let bytes = bytes.copied().unwrap_or_default();
                let to = span.get_mut(distance + from..);
                if let Some(to) = to.and_then(|rest| rest.first_chunk_mut::<STEP>()) {
                    *to = bytes;
                }
            }
        }
        return;
    }
    for from in 0..length {
        let byte = span.get(from).copied().unwrap_or(0);
        if let Some(to) = span.get_mut(distance + from) {
            *to = byte;
        }
    }
}

/// Finds a table's entry by the low bits of `index`. Every table is large enough
/// for its indices, so this only shows the compiler that none is out of bounds.
#[inline(always)]
#[allow(clippy::indexing_slicing)] // Cannot panic, as the index is cut to the size.
fn entry<T, const SIZE: usize>(table: &mut [T; SIZE], index: usize) -> &mut T {
    const { assert!(SIZE.is_power_of_two()) };
    &mut table[index & (SIZE - 1)]
}

type Probs<const SIZE: usize> = [u16; SIZE];

/// The range decoder.
struct Range<'a> {
    input: &'a [u8],
    /// Goes past the end of `input` if that is cut short.
    read: usize,
    range: u32,
    code: u32,
}

impl<'a> Range<'a> {
    fn new(input: &'a [u8]) -> Result<Self> {
        let [0, a, b, c, d, input @ ..] = input else {
            return Err(malformed("wrong start"));
        };
        Ok(Self {
            input,
            read: 0,
            range: u32::MAX,
            code: u32::from_be_bytes([*a, *b, *c, *d]),
        })
    }

    /// Fails if a byte after the end of the input was needed.
    #[inline(always)]
    fn check(&self) -> Result<()> {
        if self.read > self.input.len() {
            return Err(malformed("it is cut short"));
        }
        Ok(())
    }

    #[inline(always)]
    fn normalize(&mut self) {
        if self.range < TOP {
            let byte = self.input.get(self.read).copied().unwrap_or(0);
            self.read += 1;
            self.range <<= 8;
            self.code = self.code << 8 | u32::from(byte);
        }
    }

    /// Reads a bit that the caller branches on.
    #[inline(always)]
    fn flag(&mut self, prob: &mut u16) -> bool {
        self.normalize();
        let bound = (self.range >> PROB_BITS) * u32::from(*prob);
        if self.code < bound {
            self.range = bound;
            *prob += (PROB_ONE - *prob) >> MOVE_BITS;
            false
        } else {
            self.range -= bound;
            self.code -= bound;
            *prob -= *prob >> MOVE_BITS;
            true
        }
    }

    /// Reads a bit of a value without a branch on it. Also returns the
    /// probability to store.
    #[inline(always)]
    fn bit(&mut self, prob: u16) -> (bool, u16) {
        self.normalize();
        let bound = (self.range >> PROB_BITS) * u32::from(prob);
        let is_one = self.code >= bound;
        self.range = select(is_one, self.range.wrapping_sub(bound), bound);
        self.code = select(is_one, self.code.wrapping_sub(bound), self.code);
        let more = prob + (PROB_ONE.wrapping_sub(prob) >> MOVE_BITS);
        let less = prob - (prob >> MOVE_BITS);
        (is_one, select(is_one, less, more))
    }

    /// Reads `BITS` bits, highest first. The result has another one above them.
    #[inline(always)]
    fn tree<const BITS: u32, const SIZE: usize>(&mut self, probs: &mut Probs<SIZE>) -> usize {
        let mut node = 1;
        let mut prob = *entry(probs, node);
        for _ in 0..BITS {
            let zero = *entry(probs, 2 * node);
            let one = *entry(probs, 2 * node + 1);
            let (bit, new) = self.bit(prob);
            *entry(probs, node) = new;
            node = 2 * node + usize::from(bit);
            prob = select(bit, one, zero);
        }
        node
    }

    /// Reads `bits` bits, lowest first. The nodes of the tree start after `base`.
    #[inline(always)]
    fn reverse_tree<const SIZE: usize>(
        &mut self,
        probs: &mut Probs<SIZE>,
        base: usize,
        bits: u32,
    ) -> u32 {
        let mut node = 1;
        let mut value = 0;
        for place in 0..bits {
            let prob = entry(probs, base + node);
            let (bit, new) = self.bit(*prob);
            *prob = new;
            node = 2 * node + usize::from(bit);
            value |= u32::from(bit) << place;
        }
        value
    }

    /// Reads bits that are as likely to be one as zero, highest first.
    #[inline(always)]
    fn direct(&mut self, bits: u32) -> u32 {
        let mut value = 0;
        for _ in 0..bits {
            self.normalize();
            self.range >>= 1;
            let rest = self.code.wrapping_sub(self.range);
            let is_one = rest >> 31 == 0;
            self.code = select(is_one, rest, self.code);
            value = value << 1 | u32::from(is_one);
        }
        value
    }

    /// Reads a literal right after a match. It differs from `expected`, the byte
    /// that would have continued the match, so the bits of that choose the
    /// probabilities until the first one that differs.
    #[inline(always)]
    fn literal_after_match(&mut self, probs: &mut Probs<LITERAL>, expected: u8) -> u8 {
        let mut expected = usize::from(expected) << 1;
        let mut node = 1;
        // Is 0x100 as long as all bits were as expected, then 0.
        let mut same = 0x100;
        let mut expected_bit = expected & same;
        let mut index = same + expected_bit + node;
        let mut prob = *entry(probs, index);
        for _ in 0..8 {
            expected <<= 1;
            let same_if_zero = same ^ expected_bit;
            let next_if_zero = expected & same_if_zero;
            let zero = same_if_zero + next_if_zero + 2 * node;
            let same_if_one = expected_bit;
            let next_if_one = expected & same_if_one;
            let one = same_if_one + next_if_one + 2 * node + 1;
            let (zero_prob, one_prob) = (*entry(probs, zero), *entry(probs, one));
            let (bit, new) = self.bit(prob);
            *entry(probs, index) = new;
            node = 2 * node + usize::from(bit);
            same = select(bit, same_if_one, same_if_zero);
            expected_bit = select(bit, next_if_one, next_if_zero);
            index = select(bit, one, zero);
            prob = select(bit, one_prob, zero_prob);
        }
        node as u8
    }
}

/// Three trees of 256 for each context: for literals that follow a literal, and
/// for those after a match by the bit expected. The rest pads the size.
const LITERAL: usize = 0x400;

/// Everything that adapts. States and positions have at most 16 values.
struct Model {
    literals: Vec<Probs<LITERAL>>,
    is_match: [Probs<16>; 16],
    is_repeat: Probs<16>,
    is_first: Probs<16>,
    is_long: [Probs<16>; 16],
    is_second: Probs<16>,
    is_third: Probs<16>,
    match_length: Length,
    repeat_length: Length,
    slots: [Probs<64>; 4],
    middle_bits: Probs<128>,
    low_bits: Probs<16>,
}

impl Model {
    fn new(contexts: usize) -> Self {
        Self {
            literals: vec![[EVEN; LITERAL]; contexts],
            is_match: [[EVEN; 16]; 16],
            is_repeat: [EVEN; 16],
            is_first: [EVEN; 16],
            is_long: [[EVEN; 16]; 16],
            is_second: [EVEN; 16],
            is_third: [EVEN; 16],
            match_length: Length::new(),
            repeat_length: Length::new(),
            slots: [[EVEN; 64]; 4],
            middle_bits: [EVEN; 128],
            low_bits: [EVEN; 16],
        }
    }

    /// Reads a new distance, less one.
    #[inline(always)]
    fn distance(&mut self, range: &mut Range, length: usize) -> u32 {
        // The slot holds the two highest bits and how many follow them.
        let slots = entry(&mut self.slots, (length - SHORTEST_MATCH).min(3));
        let slot = range.tree::<6, _>(slots) as u32 - 64;
        if slot < 4 {
            return slot;
        }
        let bits = slot / 2 - 1;
        let base = (2 | slot & 1) << bits;
        if slot < 14 {
            let start = (base - slot) as usize;
            return base + range.reverse_tree(&mut self.middle_bits, start, bits);
        }
        let high = range.direct(bits - 4) << 4;
        base | high | range.reverse_tree(&mut self.low_bits, 0, 4)
    }
}

struct Length {
    is_long: Probs<2>,
    short: [Probs<8>; 16],
    middle: [Probs<8>; 16],
    long: Probs<256>,
}

impl Length {
    fn new() -> Self {
        Self {
            is_long: [EVEN; 2],
            short: [[EVEN; 8]; 16],
            middle: [[EVEN; 8]; 16],
            long: [EVEN; 256],
        }
    }

    #[inline(always)]
    fn read(&mut self, range: &mut Range, position: usize) -> usize {
        let [is_middle, is_long] = &mut self.is_long;
        // Each part starts where the one before it ends, and each tree's result
        // has a one above its bits.
        SHORTEST_MATCH
            + if !range.flag(is_middle) {
                range.tree::<3, _>(entry(&mut self.short, position)) - 8
            } else if !range.flag(is_long) {
                range.tree::<3, _>(entry(&mut self.middle, position))
            } else {
                range.tree::<8, _>(&mut self.long) - 256 + 16
            }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use lzma_rust2::{LzmaOptions, LzmaReader, LzmaWriter};

    use super::*;

    struct Random(u32);

    impl Random {
        fn next(&mut self) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0 as usize
        }

        /// Noise, runs, and repeats from near and far, as in textures and meshes.
        fn data(&mut self, len: usize) -> Vec<u8> {
            let mut data = Vec::with_capacity(len + 300);
            while data.len() < len {
                let count = 1 + self.next() % [4, 20, 300][self.next() % 3];
                match self.next() % 4 {
                    0 => data.extend((0..count).map(|_| self.next() as u8)),
                    1 => data.extend((0..count).map(|_| self.next() as u8 & 3 | 0x40)),
                    _ if data.is_empty() => {}
                    kind => {
                        let limit = if kind == 2 { 40 } else { data.len() };
                        let distance = 1 + self.next() % limit.min(data.len());
                        for _ in 0..count {
                            data.push(data[data.len() - distance]);
                        }
                    }
                }
            }
            data.truncate(len);
            data
        }
    }

    /// Packs `data` like Unity: properties, dictionary size, then the stream.
    fn pack(data: &[u8], [lc, lp, pb]: [u32; 3], dictionary: u32, end_marker: bool) -> Vec<u8> {
        let mut options = LzmaOptions::with_preset(3);
        (options.lc, options.lp, options.pb) = (lc, lp, pb);
        options.dict_size = dictionary;
        let mut packed = vec![((pb * 5 + lp) * 9 + lc) as u8];
        packed.extend(dictionary.to_le_bytes());
        let mut writer = LzmaWriter::new_no_header(&mut packed, &options, end_marker).unwrap();
        writer.write_all(data).unwrap();
        writer.finish().unwrap();
        packed
    }

    fn ours(packed: &[u8], size: usize) -> Option<Vec<u8>> {
        let mut out = vec![0; size];
        unpack(packed, &mut out).ok().map(|()| out)
    }

    /// The decoder that we used before.
    fn reference(packed: &[u8], size: usize) -> Option<Vec<u8>> {
        let [props, a, b, c, d, stream @ ..] = packed else {
            return None;
        };
        let dictionary = u32::from_le_bytes([*a, *b, *c, *d]).min(size as u32);
        let mut reader =
            LzmaReader::new_with_props(stream, size as u64, *props, dictionary, None).ok()?;
        reader.set_relaxed_end_condition(false);
        let mut out = Vec::new();
        reader.read_to_end(&mut out).ok()?;
        (out.len() == size).then_some(out)
    }

    const SETTINGS: [[u32; 3]; 6] = [
        [3, 0, 2], // All that Unity uses.
        [0, 0, 0],
        [4, 0, 4],
        [0, 4, 0],
        [2, 2, 1],
        [1, 3, 3],
    ];

    #[test]
    fn unpacks_every_setting_and_size() {
        let mut random = Random(1);
        for settings in SETTINGS {
            for len in (0..40).chain([4095, 4096, 4097, 70_000, 300_000]) {
                let data = random.data(len);
                for (dictionary, end_marker) in [(4096, false), (1 << 19, true)] {
                    let packed = pack(&data, settings, dictionary, end_marker);
                    assert!(
                        ours(&packed, len).as_deref() == Some(&data[..]),
                        "{settings:?} {len} {dictionary} {end_marker}"
                    );
                }
            }
        }
    }

    #[test]
    fn repeats_at_every_distance_and_length() {
        for distance in 1..40 {
            for length in [2, 3, 7, 8, 9, 15, 16, 17, 31, 32, 33, 273, 274, 600] {
                let mut data: Vec<u8> = (0..distance).map(|i| (i * 37) as u8).collect();
                for _ in 0..length {
                    data.push(data[data.len() - distance]);
                }
                // The end of the output needs more care than the rest of it.
                for tail in [&b""[..], b"x", b"a tail of some length"] {
                    let data = [&data[..], tail].concat();
                    let packed = pack(&data, [3, 0, 2], 1 << 19, false);
                    assert!(ours(&packed, data.len()) == Some(data));
                }
            }
        }
    }

    #[test]
    fn refuses_what_the_reference_refuses() {
        let mut random = Random(7);
        let (mut accepted, mut refused) = (0, 0);
        for round in 0..6000 {
            let len = random.next() % [30, 3000][round % 2];
            let data = random.data(len);
            let settings = SETTINGS[random.next() % SETTINGS.len()];
            let mut packed = pack(&data, settings, 4096, round % 3 == 0);
            let mut size = len;
            match random.next() % 5 {
                0 => packed.truncate(random.next() % (packed.len() + 1)),
                1 => size = (len + random.next() % 5).saturating_sub(2),
                2 => packed.extend([0, 1, 2]),
                _ => {
                    for _ in 0..1 + random.next() % 3 {
                        let at = random.next() % packed.len();
                        packed[at] ^= 1 << (random.next() % 8);
                    }
                }
            }
            let expected = reference(&packed, size);
            assert!(ours(&packed, size) == expected, "round {round}");
            match expected {
                Some(_) => accepted += 1,
                None => refused += 1,
            }
        }
        assert!(accepted > 500 && refused > 2000, "{accepted} {refused}");
    }

    #[test]
    fn refuses_a_match_from_before_the_dictionary() {
        // The far half repeats data that a smaller dictionary has dropped.
        let mut data = Random(3).data(20_000);
        data.extend_from_within(..);
        let mut packed = pack(&data, [3, 0, 2], 1 << 16, false);
        assert!(ours(&packed, data.len()).is_some());
        packed[1..5].copy_from_slice(&4096u32.to_le_bytes());
        assert!(reference(&packed, data.len()).is_none());
        assert!(ours(&packed, data.len()).is_none());
    }
}
