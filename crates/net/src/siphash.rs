// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! SipHash-2-4, a keyed hash for values that must be unpredictable without the key, such as TCP's initial sequence numbers (RFC 6528).

/// SipHash-2-4 of `message` under `key`.
pub fn siphash(key: [u64; 2], message: &[u8]) -> u64 {
    let mut state = [
        key[0] ^ 0x736f_6d65_7073_6575,
        key[1] ^ 0x646f_7261_6e64_6f6d,
        key[0] ^ 0x6c79_6765_6e65_7261,
        key[1] ^ 0x7465_6462_7974_6573,
    ];
    let (words, remainder) = message.as_chunks::<8>();
    for word in words {
        let word = u64::from_le_bytes(*word);
        state[3] ^= word;
        round(&mut state);
        round(&mut state);
        state[0] ^= word;
    }
    let mut last = [0; 8];
    last[..remainder.len()].copy_from_slice(remainder);
    last[7] = message.len() as u8;
    let last = u64::from_le_bytes(last);
    state[3] ^= last;
    round(&mut state);
    round(&mut state);
    state[0] ^= last;
    state[2] ^= 0xFF;
    for _ in 0..4 {
        round(&mut state);
    }
    state[0] ^ state[1] ^ state[2] ^ state[3]
}

fn round(v: &mut [u64; 4]) {
    v[0] = v[0].wrapping_add(v[1]);
    v[1] = v[1].rotate_left(13) ^ v[0];
    v[0] = v[0].rotate_left(32);
    v[2] = v[2].wrapping_add(v[3]);
    v[3] = v[3].rotate_left(16) ^ v[2];
    v[0] = v[0].wrapping_add(v[3]);
    v[3] = v[3].rotate_left(21) ^ v[0];
    v[2] = v[2].wrapping_add(v[1]);
    v[1] = v[1].rotate_left(17) ^ v[2];
    v[2] = v[2].rotate_left(32);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference implementation's key, bytes 0 to 15.
    const KEY: [u64; 2] = [0x0706_0504_0302_0100, 0x0F0E_0D0C_0B0A_0908];

    #[test]
    fn matches_the_reference_vectors() {
        let message: [u8; 64] = core::array::from_fn(|index| index as u8);
        assert_eq!(siphash(KEY, &message[..0]), 0x726F_DB47_DD0E_0E31);
        assert_eq!(siphash(KEY, &message[..15]), 0xA129_CA61_49BE_45E5);
        assert_eq!(siphash(KEY, &message[..16]), 0x3F2A_CC7F_57C2_9BDB);
    }
}
