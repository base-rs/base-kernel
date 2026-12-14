// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The internet checksum (RFC 1071): the ones' complement of the ones' complement sum of 16-bit big-endian words.

/// Add `bytes` to a running ones' complement sum, as 16-bit big-endian words; an odd final byte is padded with zero. Chaining calls sums the concatenation only when every piece but the last has an even length; a piece at an odd offset is summed alone and its sum byte-swapped instead (RFC 1071, section 2).
///
/// The words are summed in the processor's byte order, four bytes at a time into a 64-bit accumulator, which the compiler can vectorize, and folded and swapped into big-endian order once: the ones' complement sum does not depend on byte order but for that swap (RFC 1071, section 2).
pub fn add(sum: u32, bytes: &[u8]) -> u32 {
    let (words, rest) = bytes.as_chunks::<4>();
    // Fewer than 2^32 words cannot overflow 64 bits.
    let mut total: u64 = words
        .iter()
        .map(|&word| u64::from(u32::from_ne_bytes(word)))
        .sum();
    let (pairs, last) = rest.as_chunks::<2>();
    if let [pair] = pairs {
        total += u64::from(u16::from_ne_bytes(*pair));
    }
    if let [byte] = last {
        total += u64::from(u16::from_ne_bytes([*byte, 0]));
    }
    let native = fold64(total);
    let sum = u64::from(sum) + u64::from(u16::from_be_bytes(native.to_ne_bytes()));
    // Folded to 16 bits, whatever the running sum given, keeping room for further additions.
    u32::from(fold64(sum))
}

/// Fold a 64-bit sum of 16-bit words to 16 bits.
fn fold64(mut sum: u64) -> u16 {
    while sum > 0xFFFF {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    sum as u16
}

/// Fold a running sum to 16 bits.
pub fn fold(mut sum: u32) -> u16 {
    while sum > 0xFFFF {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    sum as u16
}

/// Fold a running sum to 16 bits and complement it.
pub fn finish(sum: u32) -> u16 {
    !fold(sum)
}

/// The folded sum of a TCP or UDP pseudo-header (RFC 9293, section 3.1; RFC 768), for a segment of `length` bytes: what a segment's checksum field holds when a device is to complete the checksum (see `complete`).
pub fn pseudo_header(source: [u8; 4], destination: [u8; 4], protocol: u8, length: usize) -> u16 {
    let sum = add(add(0, &source), &destination);
    fold(add(
        add(sum, &[0, protocol]),
        &(length as u16).to_be_bytes(),
    ))
}

/// Complete the checksum of the segment at `start` in `frame`, which runs to the frame's end, storing it at `start + offset`, where the segment holds the sum of its pseudo-header: what a device that computes checksums does. A computed zero is stored as all ones, which UDP requires and TCP takes as the same.
pub fn complete(frame: &mut [u8], start: usize, offset: usize) {
    let sum = match checksum(&frame[start..]) {
        0 => 0xFFFF,
        sum => sum,
    };
    frame[start + offset..start + offset + 2].copy_from_slice(&sum.to_be_bytes());
}

/// The checksum of `bytes`. Over data that includes its own correct checksum, the result is zero.
pub fn checksum(bytes: &[u8]) -> u16 {
    finish(add(0, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    #[test]
    fn rfc_1071_example() {
        // RFC 1071 section 3: the sum of these words is 0xDDF2.
        let bytes = [0x00, 0x01, 0xF2, 0x03, 0xF4, 0xF5, 0xF6, 0xF7];
        assert_eq!(checksum(&bytes), !0xDDF2);
    }

    #[test]
    fn odd_length_pads_with_zero() {
        assert_eq!(
            checksum(&[0x12, 0x34, 0x56]),
            checksum(&[0x12, 0x34, 0x56, 0x00])
        );
    }

    #[test]
    fn verifies_to_zero() {
        let mut bytes = [
            0x45, 0x00, 0x00, 0x1C, 0x12, 0x34, 0x00, 0x00, 0x40, 0x01, 0x00, 0x00, 10, 77, 0, 1,
            10, 77, 0, 2,
        ];
        let sum = checksum(&bytes);
        bytes[10..12].copy_from_slice(&sum.to_be_bytes());
        assert_eq!(checksum(&bytes), 0);
    }

    /// A word at a time, as RFC 1071 defines it.
    fn reference(bytes: &[u8]) -> u16 {
        let mut sum = 0u32;
        for pair in bytes.chunks(2) {
            sum += u32::from(u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)]));
            sum = (sum & 0xFFFF) + (sum >> 16);
        }
        !(sum as u16)
    }

    #[test]
    fn agrees_with_rfc_1071_at_every_length_and_alignment() {
        let bytes: Vec<u8> = (0..300u32).map(|index| (index * 151 + 7) as u8).collect();
        for start in 0..8 {
            for end in start..bytes.len() {
                assert_eq!(
                    checksum(&bytes[start..end]),
                    reference(&bytes[start..end]),
                    "{start}..{end}"
                );
            }
        }
        // Running sums carry across calls, in any number of even-length pieces.
        let pieces = add(add(add(0, &bytes[..64]), &bytes[64..200]), &bytes[200..]);
        assert_eq!(finish(pieces), reference(&bytes));
        assert_eq!(
            finish(add(0x1_FFFF, &[0xFF, 0xFF])),
            reference(&[0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x01])
        );
        // Any running sum, however large.
        assert_eq!(
            finish(add(u32::MAX, &[0, 1])),
            finish(add(add(0, &[0xFF, 0xFF, 0xFF, 0xFF]), &[0, 1]))
        );
    }

    #[test]
    fn long_input_does_not_overflow() {
        let bytes = [0xFF; 1 << 20];
        assert_eq!(checksum(&bytes), 0);
    }
}
