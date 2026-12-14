// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The internet checksum (RFC 1071): the ones' complement of the ones' complement sum of 16-bit big-endian words.

/// Add `bytes` to a running ones' complement sum, as 16-bit big-endian words; an odd final byte is padded with zero.
pub fn add(mut sum: u32, bytes: &[u8]) -> u32 {
    let (words, remainder) = bytes.as_chunks::<2>();
    for &word in words {
        sum += u32::from(u16::from_be_bytes(word));
        // Fold early so that long inputs cannot overflow.
        if sum >= 0x8000_0000 {
            sum = (sum & 0xFFFF) + (sum >> 16);
        }
    }
    if let [last] = remainder {
        sum += u32::from(u16::from_be_bytes([*last, 0]));
    }
    sum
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

/// The checksum of `bytes`. Over data that includes its own correct checksum, the result is zero.
pub fn checksum(bytes: &[u8]) -> u16 {
    finish(add(0, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn long_input_does_not_overflow() {
        let bytes = [0xFF; 1 << 20];
        assert_eq!(checksum(&bytes), 0);
    }
}
