// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

/// Why a device tree was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The bytes are shorter than the header, or than the size the header gives the tree.
    Truncated,
    /// The header does not begin with the device tree's magic number, `0xd00dfeed`.
    NotDeviceTree,
    /// The tree is of a version before 16, or not compatible with version 17.
    UnsupportedVersion,
    /// The memory reservation block is not aligned to 8 bytes, or the structure block to 4.
    Misaligned,
    /// A block lies beyond the tree's end.
    OutOfBounds,
    /// The memory reservation block has no terminating entry within the tree.
    UnterminatedReservations,
    /// The structure block ends within a token, a node's name or a property's value, or before its end token.
    UnexpectedEnd,
    /// The structure block has a token of no kind the specification defines.
    UnknownToken(u32),
    /// A node's or property's name has no terminating NUL within its block.
    UnterminatedString,
    /// A node's or property's name is not UTF-8.
    InvalidString,
    /// A property's name is beyond the strings block's end.
    StringOutOfBounds,
    /// The structure block's tokens are out of order: a property outside a node, or after its node's children; a node's end without its beginning; a second root; or the block's end before the root's.
    Structure,
    /// The header gives the tree more than `MAXIMUM_SIZE` bytes, which `DeviceTree::from_address` reads at most.
    TooLarge,
    /// `DeviceTree::from_address` was given address 0, where no tree is.
    NullAddress,
}

impl core::fmt::Display for Error {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Truncated => formatter.write_str("the device tree is truncated"),
            Self::NotDeviceTree => formatter.write_str("the bytes are not a device tree"),
            Self::UnsupportedVersion => {
                formatter.write_str("the device tree's version is not supported")
            }
            Self::Misaligned => formatter.write_str("a block of the device tree is misaligned"),
            Self::OutOfBounds => formatter.write_str("a block lies beyond the device tree's end"),
            Self::UnterminatedReservations => {
                formatter.write_str("the memory reservation block is unterminated")
            }
            Self::UnexpectedEnd => formatter.write_str("the structure block ends unexpectedly"),
            Self::UnknownToken(token) => write!(
                formatter,
                "the structure block has an unknown token, {token:#x}"
            ),
            Self::UnterminatedString => formatter.write_str("a name is unterminated"),
            Self::InvalidString => formatter.write_str("a name is not UTF-8"),
            Self::StringOutOfBounds => {
                formatter.write_str("a property's name lies beyond the strings block")
            }
            Self::Structure => formatter.write_str("the structure block's tokens are out of order"),
            Self::TooLarge => formatter.write_str("the device tree is too large"),
            Self::NullAddress => formatter.write_str("the device tree's address is 0"),
        }
    }
}

impl core::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::string::ToString;

    #[test]
    fn describes_every_error() {
        let errors = [
            Error::Truncated,
            Error::NotDeviceTree,
            Error::UnsupportedVersion,
            Error::Misaligned,
            Error::OutOfBounds,
            Error::UnterminatedReservations,
            Error::UnexpectedEnd,
            Error::UnknownToken(7),
            Error::UnterminatedString,
            Error::InvalidString,
            Error::StringOutOfBounds,
            Error::Structure,
            Error::TooLarge,
            Error::NullAddress,
        ];
        let descriptions: std::vec::Vec<_> = errors.iter().map(ToString::to_string).collect();
        assert!(
            descriptions
                .iter()
                .all(|description| !description.is_empty())
        );
        assert_eq!(
            descriptions[7],
            "the structure block has an unknown token, 0x7"
        );
        let mut unique = descriptions.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), errors.len());
    }
}
