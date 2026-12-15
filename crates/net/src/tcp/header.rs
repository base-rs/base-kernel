// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! TCP headers (RFC 9293, section 3.1), with the checksum over the IPv4 pseudo-header, and the options the stack uses: the maximum segment size, and window scaling and timestamps (RFC 7323).

use super::Sequence;
use crate::checksum;
use crate::field;
use crate::ipv4::{Address, PROTOCOL_TCP};

/// The length of a header without options.
pub const HEADER_LENGTH: usize = 20;
/// Where the checksum is in the header.
pub const CHECKSUM_OFFSET: usize = 16;
/// The longest header: the data offset counts 32-bit words in four bits.
pub const HEADER_LIMIT: usize = 60;

/// The control bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags(pub u8);

impl Flags {
    pub const FIN: Self = Self(0x01);
    pub const SYN: Self = Self(0x02);
    pub const RST: Self = Self(0x04);
    pub const PSH: Self = Self(0x08);
    pub const ACK: Self = Self(0x10);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl core::ops::BitOr for Flags {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// The options a segment carries; others are ignored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// The largest segment the sender will receive, offered with SYN.
    pub maximum_segment_size: Option<u16>,
    /// The shift the sender applies to the windows it advertises, offered with SYN.
    pub window_scale: Option<u8>,
    /// The sender's clock, and the latest of the receiver's that it has seen: offered with SYN, and then on every segment.
    pub timestamp: Option<Timestamp>,
}

/// A timestamp option's values (RFC 7323, section 3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timestamp {
    pub value: u32,
    pub echo: u32,
}

impl Options {
    /// The options' length in a header, padded to 32-bit words.
    pub fn length(&self) -> usize {
        let mut length = 0;
        if self.maximum_segment_size.is_some() {
            length += 4;
        }
        if self.window_scale.is_some() {
            length += 4;
        }
        if self.timestamp.is_some() {
            length += 12;
        }
        length
    }

    /// Parse the options in `bytes`, stopping at the end-of-options marker or at an option whose length is malformed.
    fn parse(mut bytes: &[u8]) -> Self {
        let mut options = Self::default();
        while let Some(&kind) = bytes.first() {
            match kind {
                0 => break,
                1 => {
                    bytes = &bytes[1..];
                    continue;
                }
                _ => {}
            }
            let length = match bytes.get(1) {
                Some(&length) if length >= 2 && usize::from(length) <= bytes.len() => {
                    usize::from(length)
                }
                _ => break,
            };
            match (kind, length) {
                (2, 4) => {
                    options.maximum_segment_size = Some(u16::from_be_bytes([bytes[2], bytes[3]]))
                }
                (3, 3) => options.window_scale = Some(bytes[2]),
                (8, 10) => {
                    options.timestamp = Some(Timestamp {
                        value: u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]),
                        echo: u32::from_be_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]),
                    })
                }
                _ => {}
            }
            bytes = &bytes[length..];
        }
        options
    }

    /// Write the options at the start of `bytes`, which holds at least `length()` bytes.
    fn write(&self, bytes: &mut [u8]) {
        let mut offset = 0;
        if let Some(size) = self.maximum_segment_size {
            bytes[offset..offset + 2].copy_from_slice(&[2, 4]);
            bytes[offset + 2..offset + 4].copy_from_slice(&size.to_be_bytes());
            offset += 4;
        }
        if let Some(shift) = self.window_scale {
            // A no-operation pads the three-byte option to a word.
            bytes[offset..offset + 4].copy_from_slice(&[1, 3, 3, shift]);
            offset += 4;
        }
        if let Some(timestamp) = self.timestamp {
            // Two no-operations align the ten-byte option, as Linux sends it.
            bytes[offset..offset + 4].copy_from_slice(&[1, 1, 8, 10]);
            bytes[offset + 4..offset + 8].copy_from_slice(&timestamp.value.to_be_bytes());
            bytes[offset + 8..offset + 12].copy_from_slice(&timestamp.echo.to_be_bytes());
        }
    }
}

/// A verified segment's header; the payload follows `length()` bytes in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub source_port: u16,
    pub destination_port: u16,
    pub sequence: Sequence,
    pub acknowledgment: Sequence,
    pub flags: Flags,
    /// The receive window, before scaling.
    pub window: u16,
    pub options: Options,
}

/// The checksum over the pseudo-header and `pieces`, which together are the TCP header and payload.
fn segment_checksum(source: Address, destination: Address, pieces: &[&[u8]]) -> u16 {
    let length: usize = pieces.iter().map(|piece| piece.len()).sum();
    let mut sum = checksum::add(0, &source.0);
    sum = checksum::add(sum, &destination.0);
    sum = checksum::add(sum, &[0, PROTOCOL_TCP]);
    sum = checksum::add(sum, &(length as u16).to_be_bytes());
    // A piece starting at an odd offset adds its bytes in the other halves of the words: its sum, byte-swapped (RFC 1071, section 2).
    let mut odd = false;
    for piece in pieces {
        let piece_sum = checksum::fold(checksum::add(0, piece));
        sum += u32::from(if odd {
            piece_sum.swap_bytes()
        } else {
            piece_sum
        });
        odd ^= piece.len() % 2 == 1;
    }
    checksum::finish(sum)
}

impl Header {
    /// The header's length, with its options.
    pub fn length(&self) -> usize {
        HEADER_LENGTH + self.options.length()
    }

    /// Parse and verify `segment`, sent from `source` to `destination`, returning its header and payload.
    pub fn parse(source: Address, destination: Address, segment: &[u8]) -> Option<(Self, &[u8])> {
        let parsed = Self::parse_verified(segment)?;
        (segment_checksum(source, destination, &[segment]) == 0).then_some(parsed)
    }

    /// Parse `segment`, whose checksum a device has verified, or which never had one, coming from the host: returning its header and payload.
    pub fn parse_verified(segment: &[u8]) -> Option<(Self, &[u8])> {
        let fixed = segment.first_chunk::<HEADER_LENGTH>()?;
        let length = usize::from(fixed[12] >> 4) * 4;
        if length < HEADER_LENGTH || length > segment.len() {
            return None;
        }
        let header = Self {
            source_port: u16::from_be_bytes(field(fixed, 0)),
            destination_port: u16::from_be_bytes(field(fixed, 2)),
            sequence: Sequence(u32::from_be_bytes(field(fixed, 4))),
            acknowledgment: Sequence(u32::from_be_bytes(field(fixed, 8))),
            flags: Flags(fixed[13]),
            window: u16::from_be_bytes(field(fixed, 14)),
            options: Options::parse(&segment[HEADER_LENGTH..length]),
        };
        Some((header, &segment[length..]))
    }

    /// Write the header, with its checksum, at the start of `bytes`, which holds at least `length()` bytes, for a segment whose payload is the concatenation of `payload`.
    pub fn write(
        &self,
        bytes: &mut [u8],
        source: Address,
        destination: Address,
        payload: &[&[u8]],
    ) {
        self.write_fields(bytes);
        let header = &mut bytes[..self.length()];
        assert!(payload.len() <= 3, "a payload has at most three pieces");
        let sum = {
            let mut pieces = [&header[..]; 4];
            pieces[1..=payload.len()].copy_from_slice(payload);
            segment_checksum(source, destination, &pieces[..=payload.len()])
        };
        header[16..18].copy_from_slice(&sum.to_be_bytes());
    }

    /// Write the header at the start of `bytes`, for a segment of `length` bytes in all, with the sum of its pseudo-header where the checksum goes, for a device or `checksum::complete` to finish (at `CHECKSUM_OFFSET`).
    pub fn write_partial(
        &self,
        bytes: &mut [u8],
        source: Address,
        destination: Address,
        length: usize,
    ) {
        self.write_fields(bytes);
        let sum = checksum::pseudo_header(source.0, destination.0, PROTOCOL_TCP, length);
        bytes[16..18].copy_from_slice(&sum.to_be_bytes());
    }

    /// Write the header's fields at the start of `bytes`, with a zero checksum.
    fn write_fields(&self, bytes: &mut [u8]) {
        let length = self.length();
        let header = &mut bytes[..length];
        header[0..2].copy_from_slice(&self.source_port.to_be_bytes());
        header[2..4].copy_from_slice(&self.destination_port.to_be_bytes());
        header[4..8].copy_from_slice(&self.sequence.0.to_be_bytes());
        header[8..12].copy_from_slice(&self.acknowledgment.0.to_be_bytes());
        header[12] = ((length / 4) as u8) << 4;
        header[13] = self.flags.0;
        header[14..16].copy_from_slice(&self.window.to_be_bytes());
        header[16..20].copy_from_slice(&[0; 4]);
        self.options.write(&mut header[HEADER_LENGTH..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: Address = Address([10, 77, 0, 1]);
    const DESTINATION: Address = Address([10, 77, 0, 2]);

    fn header(options: Options) -> Header {
        Header {
            source_port: 40_000,
            destination_port: 80,
            sequence: Sequence(0xFFFF_FFF0),
            acknowledgment: Sequence(7),
            flags: Flags::SYN | Flags::ACK,
            window: 65_535,
            options,
        }
    }

    fn segment(header: &Header, payload: &[&[u8]]) -> alloc::vec::Vec<u8> {
        let mut segment = alloc::vec![0; header.length()];
        header.write(&mut segment, SOURCE, DESTINATION, payload);
        for piece in payload {
            segment.extend_from_slice(piece);
        }
        segment
    }

    #[test]
    fn round_trips_with_options_and_a_payload_in_pieces() {
        let options = Options {
            maximum_segment_size: Some(1460),
            window_scale: Some(7),
            timestamp: Some(Timestamp {
                value: 0x0102_0304,
                echo: 0xFFFF_FFFF,
            }),
        };
        let sent = header(options);
        assert_eq!(sent.length(), 40);
        let bytes = segment(&sent, &[b"hello,", b" wor", b"ld"]);
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &bytes),
            Some((sent, &b"hello, world"[..]))
        );
        // Odd pieces shift the bytes after them into the other halves of the checksum's words.
        let bytes = segment(&sent, &[b"hello", b", w", b"orld"]);
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &bytes),
            Some((sent, &b"hello, world"[..]))
        );
        let plain = header(Options::default());
        let bytes = segment(&plain, &[]);
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &bytes),
            Some((plain, &b""[..]))
        );
        assert!(Flags::SYN.contains(Flags::SYN) && !Flags::SYN.contains(Flags::ACK));
    }

    #[test]
    fn rejects_corruption_and_bad_lengths() {
        let mut bytes = segment(&header(Options::default()), &[b"x"]);
        assert_eq!(
            Header::parse(Address([10, 77, 0, 3]), DESTINATION, &bytes),
            None,
            "another pseudo-header"
        );
        bytes[20] ^= 1;
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &bytes),
            None,
            "a corrupt payload"
        );
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &bytes[..19]),
            None,
            "too short"
        );
        let mut short_offset = segment(&header(Options::default()), &[]);
        short_offset[12] = 4 << 4;
        assert_eq!(Header::parse(SOURCE, DESTINATION, &short_offset), None);
        let mut long_offset = segment(&header(Options::default()), &[]);
        long_offset[12] = 6 << 4;
        assert_eq!(Header::parse(SOURCE, DESTINATION, &long_offset), None);
    }

    #[test]
    fn parses_options_leniently() {
        let parse = |bytes: &[u8]| Options::parse(bytes);
        assert_eq!(
            parse(&[1, 1, 3, 3, 9, 2, 4, 0x05, 0xB4, 0, 2, 4, 0, 1]),
            Options {
                maximum_segment_size: Some(1460),
                window_scale: Some(9),
                timestamp: None,
            },
            "no-operations, then the end of the options"
        );
        assert_eq!(
            parse(&[8, 10, 0, 0, 0, 1, 0, 0, 0, 2, 2, 4, 0, 1]).maximum_segment_size,
            Some(1),
            "unknown options are skipped"
        );
        assert_eq!(
            parse(&[2, 3, 0, 2, 4, 0, 1]).maximum_segment_size,
            Some(1),
            "a wrong length for the kind is skipped, and the next option read"
        );
        assert_eq!(
            parse(&[2, 1, 0, 0]),
            Options::default(),
            "a length shorter than two stops parsing"
        );
        assert_eq!(
            parse(&[2, 9, 0, 0]),
            Options::default(),
            "a length beyond the options stops parsing"
        );
        assert_eq!(
            parse(&[2]),
            Options::default(),
            "a kind without a length stops parsing"
        );
    }
}
