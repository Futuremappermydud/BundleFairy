//! The container checksum: MD5 with different padding.
//!
//! Written from RFC 1321 and Microsoft's description of the difference in
//! hlsl-specs, INF-0004 "Validator Hashing". MD5 puts the message length in the
//! last eight bytes. Here the bit count comes first in the final block, and the
//! block ends with twice the byte count plus one.

use bundle_fairy_core::{Error, Result};

const SHIFTS: [[u32; 4]; 4] = [
    [7, 12, 17, 22],
    [5, 9, 14, 20],
    [4, 11, 16, 23],
    [6, 10, 15, 21],
];

#[rustfmt::skip]
const SINES: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

/// Computes the checksum of a whole DXBC blob. The magic and the stored
/// checksum are not part of the sum.
pub fn checksum(blob: &[u8]) -> Result<[u8; 16]> {
    let data = blob
        .get(20..)
        .ok_or_else(|| Error::Malformed("truncated DXBC container".into()))?;
    let mut state = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    let (blocks, rest) = data.as_chunks::<64>();
    for block in blocks {
        compress(&mut state, block);
    }

    // The format counts in 32 bits, and larger inputs wrap as they do there.
    let bytes = data.len() as u32;
    let mut tail = rest.to_vec();
    tail.push(0x80);
    let mut last = Vec::with_capacity(64);
    last.extend(bytes.wrapping_mul(8).to_le_bytes());
    if rest.len() < 56 {
        last.append(&mut tail);
    } else {
        tail.resize(64, 0);
        if let Some(block) = tail.first_chunk() {
            compress(&mut state, block);
        }
    }
    last.resize(60, 0);
    last.extend((bytes.wrapping_mul(2) | 1).to_le_bytes());
    if let Some(block) = last.first_chunk() {
        compress(&mut state, block);
    }

    let mut sum = [0; 16];
    for (out, word) in sum.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *out = word.to_le_bytes();
    }
    Ok(sum)
}

/// The MD5 block function, unchanged from RFC 1321.
fn compress(state: &mut [u32; 4], block: &[u8; 64]) {
    let words = block.as_chunks::<4>().0;
    let [mut a, mut b, mut c, mut d] = *state;
    for (step, sine) in SINES.iter().enumerate() {
        let (mix, word) = match step / 16 {
            0 => ((b & c) | (!b & d), step),
            1 => ((b & d) | (c & !d), step * 5 + 1),
            2 => (b ^ c ^ d, step * 3 + 5),
            _ => (c ^ (b | !d), step * 7),
        };
        // Both lookups are always in range.
        let word = words.get(word % 16).copied().unwrap_or_default();
        let shift = SHIFTS.get(step / 16).and_then(|row| row.get(step % 4));
        let sum = a
            .wrapping_add(mix)
            .wrapping_add(u32::from_le_bytes(word))
            .wrapping_add(*sine)
            .rotate_left(shift.copied().unwrap_or_default());
        (a, d, c, b) = (d, c, b, b.wrapping_add(sum));
    }
    for (total, value) in state.iter_mut().zip([a, b, c, d]) {
        *total = total.wrapping_add(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_function_is_md5() {
        // MD5 of the empty string, which is one block of standard padding.
        let mut block = [0; 64];
        block[0] = 0x80;
        let mut state = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
        compress(&mut state, &block);
        let expected = [0xd98c1dd4_u32, 0x04b2008f, 0x980980e9, 0x7e42f8ec];
        assert_eq!(state, expected);
    }

    #[test]
    fn covers_every_padding_length() {
        // Lengths on both sides of each block boundary give distinct sums.
        let sums: std::collections::BTreeSet<_> = (20..220)
            .map(|len| checksum(&vec![0; len]).unwrap())
            .collect();
        assert_eq!(sums.len(), 200);
        assert!(checksum(&[0; 19]).is_err());
    }
}
