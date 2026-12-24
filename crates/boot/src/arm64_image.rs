// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The header of a Linux arm64 Image (Linux's `Documentation/arch/arm64/booting.rst`), which the aarch64 kernel is flattened to: its size in memory, zero-initialized data included, and the offset from a 2 MiB boundary to place it at, which the loader places it by.

/// What the header says of where the image goes.
#[derive(Debug, PartialEq, Eq)]
pub struct Image {
    /// The bytes the image takes in memory, from its first, its zero-initialized data and anything else it uses past its file included.
    pub size: u64,
    /// Where to place its first byte, past a 2 MiB boundary.
    pub offset: u64,
}

/// The header's size, and where its magic number is.
const HEADER: usize = 64;
const MAGIC_AT: usize = 56;
const MAGIC: &[u8; 4] = b"ARM\x64";
/// The flags' endianness: big-endian, which the loader does not run.
const BIG_ENDIAN: u64 = 1;
/// The alignment the image is placed at, past its offset.
pub const ALIGNMENT: u64 = 2 << 20;

fn word(bytes: &[u8], at: usize) -> u64 {
    let mut word = [0; 8];
    word.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(word)
}

/// Read the header of the image `bytes`.
pub fn parse(bytes: &[u8]) -> Result<Image, &'static str> {
    if bytes.len() < HEADER || &bytes[MAGIC_AT..MAGIC_AT + 4] != MAGIC {
        return Err("the kernel is not a Linux arm64 Image");
    }
    let offset = word(bytes, 8);
    let size = word(bytes, 16);
    let flags = word(bytes, 24);
    if flags & BIG_ENDIAN != 0 {
        return Err("the kernel is big-endian");
    }
    // An image that gives no size is older than the header's size field, and its file is all there is.
    if size < bytes.len() as u64 || offset >= ALIGNMENT {
        return Err(
            "the kernel's header gives a size smaller than its file, or an offset past 2 MiB",
        );
    }
    Ok(Image { size, offset })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    fn header(offset: u64, size: u64, flags: u64) -> Vec<u8> {
        let mut bytes = vec![0; HEADER];
        bytes[8..16].copy_from_slice(&offset.to_le_bytes());
        bytes[16..24].copy_from_slice(&size.to_le_bytes());
        bytes[24..32].copy_from_slice(&flags.to_le_bytes());
        bytes[MAGIC_AT..MAGIC_AT + 4].copy_from_slice(MAGIC);
        bytes
    }

    #[test]
    fn reads_the_size_and_offset() {
        assert_eq!(
            parse(&header(0, 0x40_0000, 0xA)),
            Ok(Image {
                size: 0x40_0000,
                offset: 0
            })
        );
        assert_eq!(
            parse(&header(0x8_0000, 64, 0)).map(|image| image.offset),
            Ok(0x8_0000)
        );
    }

    #[test]
    fn rejects_what_is_not_an_image() {
        assert!(parse(&[0; 16]).is_err());
        let mut bytes = header(0, 64, 0);
        bytes[MAGIC_AT] = b'X';
        assert!(parse(&bytes).is_err());
    }

    #[test]
    fn rejects_big_endian_images_and_impossible_headers() {
        assert!(parse(&header(0, 64, 1)).is_err());
        assert!(parse(&header(0, 0, 0)).is_err());
        assert!(parse(&header(ALIGNMENT, 64, 0)).is_err());
    }
}
