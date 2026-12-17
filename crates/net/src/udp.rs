// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! UDP headers (RFC 768), with the checksum over the IPv4 pseudo-header.

use crate::checksum;
use crate::ipv4::PROTOCOL_UDP;
use core::net::IpAddr;

pub const HEADER_LENGTH: usize = 8;
/// Where the checksum is in the header.
pub const CHECKSUM_OFFSET: usize = 6;

/// The ports of a verified datagram; the payload follows `HEADER_LENGTH` bytes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub source_port: u16,
    pub destination_port: u16,
}

/// The checksum over the pseudo-header and `segment`, the UDP header and payload.
fn segment_checksum(source: IpAddr, destination: IpAddr, segment: &[u8]) -> u16 {
    let sum = checksum::pseudo_sum(source, destination, PROTOCOL_UDP, segment.len());
    checksum::finish(checksum::add(sum, segment))
}

impl Header {
    /// Parse and verify the datagram `segment`, sent from `source` to `destination`, returning its header and payload. A zero checksum means the sender computed none.
    pub fn parse(source: IpAddr, destination: IpAddr, segment: &[u8]) -> Option<(Self, &[u8])> {
        Self::parse_checked(segment, |segment| {
            segment[6..8] == [0, 0] || segment_checksum(source, destination, segment) == 0
        })
    }

    /// Parse the datagram `segment`, whose checksum a device has verified, or which never had one, coming from the host: returning its header and payload.
    pub fn parse_verified(segment: &[u8]) -> Option<(Self, &[u8])> {
        Self::parse_checked(segment, |_| true)
    }

    fn parse_checked(segment: &[u8], valid: impl FnOnce(&[u8]) -> bool) -> Option<(Self, &[u8])> {
        let header = segment.first_chunk::<HEADER_LENGTH>()?;
        let length = usize::from(u16::from_be_bytes([header[4], header[5]]));
        if length < HEADER_LENGTH || length > segment.len() {
            return None;
        }
        let segment = &segment[..length];
        if !valid(segment) {
            return None;
        }
        Some((
            Self {
                source_port: u16::from_be_bytes([header[0], header[1]]),
                destination_port: u16::from_be_bytes([header[2], header[3]]),
            },
            &segment[HEADER_LENGTH..],
        ))
    }

    /// Write the header at the start of `segment`, whose payload is already in place after it, and its checksum. `segment` is exactly the header and payload.
    pub fn write(&self, segment: &mut [u8], source: IpAddr, destination: IpAddr) {
        self.write_partial(segment, source, destination);
        // The pseudo-header's sum is in place, so the checksum completes as a device would complete it.
        checksum::complete(segment, 0, CHECKSUM_OFFSET);
    }

    /// Write the header at the start of `segment`, as `write` does, but with the sum of the pseudo-header where the checksum goes, for a device or `checksum::complete` to finish.
    pub fn write_partial(&self, segment: &mut [u8], source: IpAddr, destination: IpAddr) {
        segment[0..2].copy_from_slice(&self.source_port.to_be_bytes());
        segment[2..4].copy_from_slice(&self.destination_port.to_be_bytes());
        let length = segment.len() as u16;
        segment[4..6].copy_from_slice(&length.to_be_bytes());
        let sum = checksum::pseudo_header(source, destination, PROTOCOL_UDP, segment.len());
        segment[6..8].copy_from_slice(&sum.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use core::net::Ipv4Addr;

    const SOURCE: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 77, 0, 1));
    const DESTINATION: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 77, 0, 2));

    fn datagram(payload: &[u8]) -> ([u8; 64], usize) {
        let mut segment = [0u8; 64];
        let length = HEADER_LENGTH + payload.len();
        segment[HEADER_LENGTH..length].copy_from_slice(payload);
        Header {
            source_port: 1234,
            destination_port: 53,
        }
        .write(&mut segment[..length], SOURCE, DESTINATION);
        (segment, length)
    }

    #[test]
    fn checksums_over_ipv6() {
        let source = IpAddr::V6(core::net::Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 1));
        let destination = IpAddr::V6(core::net::Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 2));
        let mut segment = [0u8; HEADER_LENGTH + 5];
        segment[HEADER_LENGTH..].copy_from_slice(b"query");
        let header = Header {
            source_port: 1234,
            destination_port: 53,
        };
        header.write(&mut segment, source, destination);
        assert_eq!(
            Header::parse(source, destination, &segment),
            Some((header, &b"query"[..]))
        );
        // Checked over IPv6's pseudo-header, not IPv4's.
        assert_eq!(Header::parse(SOURCE, DESTINATION, &segment), None);
    }

    #[test]
    fn writes_what_it_parses() {
        let (segment, length) = datagram(b"query");
        let (header, payload) = Header::parse(SOURCE, DESTINATION, &segment[..length]).unwrap();
        assert_eq!(
            header,
            Header {
                source_port: 1234,
                destination_port: 53
            }
        );
        assert_eq!(payload, b"query");
        // Trailing bytes beyond the UDP length, such as Ethernet padding, are not payload.
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &segment[..length + 4])
                .unwrap()
                .1,
            b"query"
        );
    }

    #[test]
    fn rejects_corrupt_and_short_datagrams() {
        let (segment, length) = datagram(b"query");
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &segment[..HEADER_LENGTH - 1]),
            None,
            "no header"
        );
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &segment[..length - 1]),
            None,
            "shorter than its length"
        );
        let mut corrupt = segment;
        corrupt[HEADER_LENGTH] ^= 1;
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &corrupt[..length]),
            None,
            "checksum"
        );
        assert_eq!(
            Header::parse(
                SOURCE,
                IpAddr::V4(Ipv4Addr::new(10, 77, 0, 3)),
                &segment[..length]
            ),
            None,
            "pseudo-header"
        );
        let mut short_length = segment;
        short_length[4..6].copy_from_slice(&4u16.to_be_bytes());
        assert_eq!(
            Header::parse(SOURCE, DESTINATION, &short_length[..length]),
            None,
            "length below the header"
        );
    }

    #[test]
    fn accepts_datagrams_without_a_checksum() {
        let (mut segment, length) = datagram(b"query");
        segment[6..8].copy_from_slice(&[0, 0]);
        segment[HEADER_LENGTH] ^= 1;
        assert!(Header::parse(SOURCE, DESTINATION, &segment[..length]).is_some());
    }

    #[test]
    fn sends_a_zero_checksum_as_all_ones() {
        // A payload whose checksum computes to zero, found by adjusting its last word.
        let (segment, length) = datagram(&[0, 0]);
        let sum = u16::from_be_bytes([segment[6], segment[7]]);
        // With the zero word replaced by the checksum it produced, the ones' complement sum becomes all ones, so the computed checksum is zero.
        let (zero, zero_length) = datagram(&sum.to_be_bytes());
        assert_eq!(&zero[6..8], &[0xFF, 0xFF]);
        assert!(Header::parse(SOURCE, DESTINATION, &zero[..zero_length]).is_some());
        assert_eq!(length, zero_length);
    }
}
