//! A second LZ4 candidate for UnityFS chunks. Texture blocks and mesh data
//! often repeat at short intervals after long runs of unrelated bytes. Probe
//! every position and remember two matches per hash, with bounded scratch space.

const BUCKETS: usize = 1 << 14;
// The position fits in 17 bits. Store part of the word in the remaining
// bits to reject most collisions without a second read from the block.
const POSITION_BITS: u32 = super::LZ4_BLOCK.ilog2();
const POSITION_MASK: u32 = (1 << POSITION_BITS) - 1;

pub(super) struct Search {
    recent: Vec<[u32; 2]>,
    output: Vec<u8>,
}

impl Search {
    pub(super) fn new() -> Self {
        Self {
            recent: vec![[0; 2]; BUCKETS],
            output: Vec::new(),
        }
    }

    /// Returns a complete raw LZ4 block only if it beats the current candidate.
    pub(super) fn smaller(&mut self, input: &[u8], limit: usize) -> Option<&[u8]> {
        let word = |at: usize| Some(u32::from_le_bytes(*input.get(at..)?.first_chunk()?));
        let hash = |value: u32| (value.wrapping_mul(0x9e37_79b1) >> 18) as usize;
        let tag = |key: u32| key << POSITION_BITS;
        self.recent.fill([tag(word(0).unwrap_or_default()); 2]);
        self.output.clear();
        let mut start = 0;
        let mut pos = 1;
        // The last match must start at least 12 bytes from the end and
        // leave at least five literals for decoders that copy in wide loads.
        while pos + 12 <= input.len() {
            let key = word(pos)?;
            let bucket = self.recent.get_mut(hash(key))?;
            let candidates = *bucket;
            *bucket = [tag(key) | pos as u32, bucket[0]];
            let mut length = 0;
            let mut distance = 0;
            for candidate in candidates {
                if candidate & !POSITION_MASK != tag(key) {
                    continue;
                }
                let previous = (candidate & POSITION_MASK) as usize;
                let offset = pos - previous;
                if offset > u16::MAX as usize || word(previous)? != key {
                    continue;
                }
                let rest = input.get(pos + 4..input.len() - 5)?;
                let other = input.get(previous + 4..)?;
                let count = 4 + rest.iter().zip(other).take_while(|(a, b)| a == b).count();
                if count > length {
                    length = count;
                    distance = offset as u16;
                }
            }
            if length == 0 {
                pos += 1;
                continue;
            }
            let literals = input.get(start..pos)?;
            let extra = length - 4;
            self.output
                .push(((literals.len().min(15) << 4) | extra.min(15)) as u8);
            self.length(literals.len());
            self.output.extend_from_slice(literals);
            self.output.extend_from_slice(&distance.to_le_bytes());
            self.length(extra);
            if self.output.len() >= limit {
                return None;
            }
            pos += length;
            // Index the tail too, so an overlapping match can follow.
            for tail in pos - 3..pos {
                let key = word(tail)?;
                let bucket = self.recent.get_mut(hash(key))?;
                *bucket = [tag(key) | tail as u32, bucket[0]];
            }
            start = pos;
        }
        let literals = input.get(start..)?;
        self.output.push((literals.len().min(15) << 4) as u8);
        self.length(literals.len());
        self.output.extend_from_slice(literals);
        (self.output.len() < limit).then_some(&self.output)
    }

    /// A full length nibble is followed by extension bytes, even for 15.
    fn length(&mut self, length: usize) {
        if let Some(extra) = length.checked_sub(15) {
            self.output.resize(self.output.len() + extra / 255, 255);
            self.output.push((extra % 255) as u8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_overlap_and_lengths_cross_extension_boundaries() {
        let mut search = Search::new();
        for len in [
            0, 1, 4, 12, 13, 14, 15, 16, 19, 24, 25, 26, 269, 270, 271, 280, 65535, 131072,
        ] {
            for bytes in [vec![42; len], (0..len).map(|i| (i % 251) as u8).collect()] {
                let packed = search.smaller(&bytes, usize::MAX).unwrap();
                assert_eq!(lz4_flex::block::decompress(packed, len).unwrap(), bytes);
                let size = packed.len();
                assert!(search.smaller(&bytes, size).is_none());
            }
        }
    }
}
