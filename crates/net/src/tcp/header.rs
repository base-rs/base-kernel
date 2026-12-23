// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! TCP headers (RFC 9293, section 3.1), with the checksum over the IPv4 pseudo-header, and the options the stack uses: the maximum segment size, window scaling and timestamps (RFC 7323), and selective acknowledgments (RFC 2018).

use super::Sequence;
use crate::checksum;
use crate::field;
use crate::ipv4::PROTOCOL_TCP;
use core::net::IpAddr;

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

    /// Whether any of `other`'s flags is set.
    pub fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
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
    /// Whether the sender takes selective acknowledgments, offered with SYN.
    pub sack_permitted: bool,
    /// The blocks of data the sender holds beyond a gap in what it has received.
    pub sack: SackBlocks,
}

/// The most SACK blocks an option carries: four, in the 40 bytes of options a header has room for; three beside a timestamp.
pub const SACK_BLOCKS: usize = 4;

/// Up to `SACK_BLOCKS` blocks of data that a receiver holds beyond a gap, each from its first sequence number to the one after its last (RFC 2018, section 3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SackBlocks {
    blocks: [(Sequence, Sequence); SACK_BLOCKS],
    length: u8,
}

impl SackBlocks {
    /// Add the block from `start` to `end`, unless the option is full.
    pub fn push(&mut self, start: Sequence, end: Sequence) {
        if let Some(block) = self.blocks.get_mut(usize::from(self.length)) {
            *block = (start, end);
            self.length += 1;
        }
    }

    pub fn len(&self) -> usize {
        usize::from(self.length)
    }

    pub fn is_empty(&self) -> bool {
        self.length == 0
    }

    /// The blocks, in the order they were added.
    pub fn iter(&self) -> impl Iterator<Item = (Sequence, Sequence)> + '_ {
        self.blocks[..self.len()].iter().copied()
    }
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
        // SACK-permitted takes the place of the no-operations that would align a timestamp.
        if self.timestamp.is_some() {
            length += 12;
        } else if self.sack_permitted {
            length += 4;
        }
        if !self.sack.is_empty() {
            length += 4 + 8 * self.sack.len();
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
                (4, 2) => options.sack_permitted = true,
                (5, _) if length % 8 == 2 => {
                    for &[a, b, c, d, e, f, g, h] in bytes[2..length].as_chunks::<8>().0 {
                        options.sack.push(
                            Sequence(u32::from_be_bytes([a, b, c, d])),
                            Sequence(u32::from_be_bytes([e, f, g, h])),
                        );
                    }
                }
                _ => {}
            }
            bytes = &bytes[length..];
        }
        options
    }

    /// Write the options at the start of `bytes`, which holds at least `length()` bytes: at most 40, so at most three SACK blocks beside a timestamp.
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
            // Two no-operations align the ten-byte option, or SACK-permitted does, as Linux sends them.
            let prefix = if self.sack_permitted {
                [4, 2, 8, 10]
            } else {
                [1, 1, 8, 10]
            };
            bytes[offset..offset + 4].copy_from_slice(&prefix);
            bytes[offset + 4..offset + 8].copy_from_slice(&timestamp.value.to_be_bytes());
            bytes[offset + 8..offset + 12].copy_from_slice(&timestamp.echo.to_be_bytes());
            offset += 12;
        } else if self.sack_permitted {
            bytes[offset..offset + 4].copy_from_slice(&[1, 1, 4, 2]);
            offset += 4;
        }
        if !self.sack.is_empty() {
            bytes[offset..offset + 4].copy_from_slice(&[1, 1, 5, 2 + 8 * self.sack.length]);
            offset += 4;
            for (start, end) in self.sack.iter() {
                bytes[offset..offset + 4].copy_from_slice(&start.0.to_be_bytes());
                bytes[offset + 4..offset + 8].copy_from_slice(&end.0.to_be_bytes());
                offset += 8;
            }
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
fn segment_checksum<'a>(
    source: IpAddr,
    destination: IpAddr,
    pieces: impl Iterator<Item = &'a [u8]> + Clone,
) -> u16 {
    let length: usize = pieces.clone().map(<[u8]>::len).sum();
    let mut sum = checksum::pseudo_sum(source, destination, PROTOCOL_TCP, length);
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
    pub fn parse(source: IpAddr, destination: IpAddr, segment: &[u8]) -> Option<(Self, &[u8])> {
        let parsed = Self::parse_verified(segment)?;
        (segment_checksum(source, destination, core::iter::once(segment)) == 0).then_some(parsed)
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
    pub fn write<P: AsRef<[u8]>>(
        &self,
        bytes: &mut [u8],
        source: IpAddr,
        destination: IpAddr,
        payload: &[P],
    ) {
        self.write_fields(bytes);
        let header = &mut bytes[..self.length()];
        let pieces = core::iter::once(&header[..]).chain(payload.iter().map(AsRef::as_ref));
        let sum = segment_checksum(source, destination, pieces);
        header[16..18].copy_from_slice(&sum.to_be_bytes());
    }

    /// Write the header at the start of `bytes`, for a segment of `length` bytes in all, with the sum of its pseudo-header where the checksum goes, for a device or `checksum::complete` to finish (at `CHECKSUM_OFFSET`).
    pub fn write_partial(
        &self,
        bytes: &mut [u8],
        source: IpAddr,
        destination: IpAddr,
        length: usize,
    ) {
        self.write_fields(bytes);
        let sum = checksum::pseudo_header(source, destination, PROTOCOL_TCP, length);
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

    use core::net::Ipv4Addr;

    const SOURCE: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 77, 0, 1));
    const DESTINATION: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 77, 0, 2));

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
    fn checksums_over_ipv6() {
        let source = IpAddr::V6(core::net::Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 1));
        let destination = IpAddr::V6(core::net::Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 2));
        let sent = header(Options::default());
        let mut bytes = alloc::vec![0; sent.length()];
        sent.write(&mut bytes, source, destination, &[b"hello"]);
        bytes.extend_from_slice(b"hello");
        assert_eq!(
            Header::parse(source, destination, &bytes),
            Some((sent, &b"hello"[..]))
        );
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &bytes),
            None,
            "IPv4's pseudo-header"
        );
        // Partially, for a device to complete.
        let mut partial = alloc::vec![0; sent.length()];
        sent.write_partial(&mut partial, source, destination, bytes.len());
        partial.extend_from_slice(b"hello");
        checksum::complete(&mut partial, 0, CHECKSUM_OFFSET);
        assert_eq!(partial, bytes);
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
            ..Options::default()
        };
        let sent = header(options);
        assert_eq!(sent.length(), 40);
        // SACK-permitted beside a timestamp costs nothing more.
        let permitted = header(Options {
            sack_permitted: true,
            ..options
        });
        assert_eq!(permitted.length(), 40);
        let bytes = segment(&permitted, &[]);
        assert_eq!(&bytes[28..32], [4, 2, 8, 10]);
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &bytes),
            Some((permitted, &b""[..]))
        );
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
    fn round_trips_selective_acknowledgments() {
        // SACK-permitted alone, aligned by no-operations.
        let permitted = header(Options {
            sack_permitted: true,
            ..Options::default()
        });
        assert_eq!(permitted.length(), 24);
        let bytes = segment(&permitted, &[]);
        assert_eq!(&bytes[20..24], [1, 1, 4, 2]);
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &bytes),
            Some((permitted, &b""[..]))
        );
        // Four blocks fill the options; a fifth does not fit.
        let mut sack = SackBlocks::default();
        assert!(sack.is_empty());
        for index in 0..5 {
            sack.push(Sequence(u32::MAX - index), Sequence(index * 100));
        }
        assert_eq!(sack.len(), 4);
        let four = header(Options {
            sack,
            ..Options::default()
        });
        assert_eq!(four.length(), 56);
        let bytes = segment(&four, &[b"x"]);
        assert_eq!(&bytes[20..24], [1, 1, 5, 34]);
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &bytes),
            Some((four, &b"x"[..]))
        );
        // Three beside a timestamp.
        let mut sack = SackBlocks::default();
        for index in 0..3 {
            sack.push(Sequence(index), Sequence(index + 1));
        }
        let three = header(Options {
            timestamp: Some(Timestamp { value: 1, echo: 2 }),
            sack,
            ..Options::default()
        });
        assert_eq!(three.length(), 60);
        let bytes = segment(&three, &[]);
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &bytes),
            Some((three, &b""[..]))
        );
        assert_eq!(
            three.options.sack.iter().collect::<alloc::vec::Vec<_>>(),
            [
                (Sequence(0), Sequence(1)),
                (Sequence(1), Sequence(2)),
                (Sequence(2), Sequence(3))
            ]
        );
    }

    #[test]
    fn rejects_corruption_and_bad_lengths() {
        let mut bytes = segment(&header(Options::default()), &[b"x"]);
        assert_eq!(
            Header::parse(IpAddr::V4(Ipv4Addr::new(10, 77, 0, 3)), DESTINATION, &bytes),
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
                ..Options::default()
            },
            "no-operations, then the end of the options"
        );
        assert!(
            parse(&[5, 9, 0, 0, 0, 1, 0, 0, 0]).sack.is_empty(),
            "a SACK option whose length is not of whole blocks is skipped"
        );
        assert!(
            !parse(&[4, 3, 0]).sack_permitted,
            "SACK-permitted has a length of two"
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
