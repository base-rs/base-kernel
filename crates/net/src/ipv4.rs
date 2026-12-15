// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! IPv4 headers.

use crate::{checksum, field};

pub const MINIMUM_HEADER_LENGTH: usize = 20;
pub const PROTOCOL_ICMP: u8 = 1;
pub const PROTOCOL_UDP: u8 = 17;
pub const PROTOCOL_TCP: u8 = 6;
const DEFAULT_TTL: u8 = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Address(pub [u8; 4]);

impl Address {
    pub const BROADCAST: Self = Self([255; 4]);

    /// Whether a packet may come from this address over a network: not unspecified (`0.0.0.0/8`), loopback, multicast or the limited broadcast (RFC 1122, section 3.2.1.3).
    pub fn is_routable(&self) -> bool {
        let [first, ..] = self.0;
        first != 0 && first != 127 && !(224..=239).contains(&first) && *self != Self::BROADCAST
    }

    /// Parse dotted-quad notation, such as `10.77.0.2`.
    pub fn parse(text: &str) -> Option<Self> {
        let mut octets = [0; 4];
        let mut parts = text.split('.');
        for octet in &mut octets {
            *octet = parts.next()?.parse().ok()?;
        }
        parts.next().is_none().then_some(Self(octets))
    }
}

impl core::fmt::Display for Address {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let [a, b, c, d] = self.0;
        write!(formatter, "{a}.{b}.{c}.{d}")
    }
}

/// An interface address with its network prefix length, such as `10.77.0.2/24`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cidr {
    pub address: Address,
    pub prefix: u8,
}

impl Cidr {
    /// No address yet: an interface's while DHCP acquires one, through which only broadcast is reachable.
    pub const UNSPECIFIED: Self = Self {
        address: Address([0; 4]),
        prefix: 32,
    };
}

impl Cidr {
    pub fn parse(text: &str) -> Option<Self> {
        let (address, prefix) = text.split_once('/')?;
        let prefix: u8 = prefix.parse().ok()?;
        (prefix <= 32).then_some(Self {
            address: Address::parse(address)?,
            prefix,
        })
    }

    fn mask(&self) -> u32 {
        u32::MAX
            .checked_shl(32 - u32::from(self.prefix))
            .unwrap_or(0)
    }

    /// Whether `address` is on this network.
    pub fn contains(&self, address: Address) -> bool {
        (u32::from_be_bytes(address.0) ^ u32::from_be_bytes(self.address.0)) & self.mask() == 0
    }

    /// The network's broadcast address; none for /31 and /32 networks, which have no room for one (RFC 3021).
    pub fn broadcast(&self) -> Option<Address> {
        (self.prefix < 31)
            .then(|| Address((u32::from_be_bytes(self.address.0) | !self.mask()).to_be_bytes()))
    }
}

impl core::fmt::Display for Cidr {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(formatter, "{}/{}", self.address, self.prefix)
    }
}

/// The fields of a valid, unfragmented header that the protocols above need.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub header_length: usize,
    pub total_length: usize,
    pub protocol: u8,
    pub source: Address,
    pub destination: Address,
}

impl Header {
    /// Parse and verify the header at the start of `packet`. Returns `None` for anything malformed, with a bad checksum, or fragmented (reassembly is not supported).
    pub fn parse(packet: &[u8]) -> Option<Self> {
        let &[first, _, length_high, length_low] = packet.first_chunk::<4>()?;
        if first >> 4 != 4 {
            return None;
        }
        let header_length = usize::from(first & 0x0F) * 4;
        let total_length = usize::from(u16::from_be_bytes([length_high, length_low]));
        if header_length < MINIMUM_HEADER_LENGTH
            || total_length < header_length
            || packet.len() < total_length
        {
            return None;
        }
        let header = &packet[..header_length];
        if checksum::checksum(header) != 0 {
            return None;
        }
        // More fragments, or a fragment offset: part of a fragmented datagram.
        if u16::from_be_bytes([header[6], header[7]]) & 0x3FFF != 0 {
            return None;
        }
        Some(Self {
            header_length,
            total_length,
            protocol: header[9],
            source: Address(field(header, 12)),
            destination: Address(field(header, 16)),
        })
    }

    /// Write a 20-byte header without options at the start of `packet`, for a datagram of `payload_length` bytes, with its checksum.
    pub fn write(
        packet: &mut [u8],
        protocol: u8,
        source: Address,
        destination: Address,
        payload_length: usize,
    ) {
        let total = (MINIMUM_HEADER_LENGTH + payload_length) as u16;
        let header = &mut packet[..MINIMUM_HEADER_LENGTH];
        header[0] = 0x45;
        header[1] = 0;
        header[2..4].copy_from_slice(&total.to_be_bytes());
        // Identification, and flags with "don't fragment".
        header[4..6].copy_from_slice(&[0, 0]);
        header[6..8].copy_from_slice(&0x4000u16.to_be_bytes());
        header[8] = DEFAULT_TTL;
        header[9] = protocol;
        header[10..12].copy_from_slice(&[0, 0]);
        header[12..16].copy_from_slice(&source.0);
        header[16..20].copy_from_slice(&destination.0);
        let sum = checksum::checksum(header);
        header[10..12].copy_from_slice(&sum.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_addresses() {
        assert_eq!(Address::parse("10.77.0.2"), Some(Address([10, 77, 0, 2])));
        assert_eq!(Address::parse("10.77.0"), None);
        assert_eq!(Address::parse("10.77.0.2.1"), None);
        assert_eq!(Address::parse("10.77.0.256"), None);
        let cidr = Cidr::parse("10.77.0.2/24").unwrap();
        assert_eq!(cidr.broadcast(), Some(Address([10, 77, 0, 255])));
        assert!(cidr.contains(Address([10, 77, 0, 200])));
        assert!(!cidr.contains(Address([10, 77, 1, 2])));
        assert_eq!(
            Cidr::parse("10.77.0.2/0").unwrap().broadcast(),
            Some(Address::BROADCAST)
        );
        assert_eq!(
            Cidr::parse("10.77.0.2/31").unwrap().broadcast(),
            None,
            "RFC 3021"
        );
        let host = Cidr::parse("10.77.0.2/32").unwrap();
        assert_eq!(host.broadcast(), None);
        assert!(host.contains(Address([10, 77, 0, 2])) && !host.contains(Address([10, 77, 0, 3])));
        assert_eq!(Cidr::parse("10.77.0.2/33"), None);
    }

    #[test]
    fn rejects_malformed_addresses_and_formats_them() {
        extern crate std;
        use std::string::ToString;
        assert_eq!(Cidr::parse("10.77.0.2"), None, "no prefix");
        assert_eq!(Cidr::parse("10.77.0.2/x"), None, "bad prefix");
        assert_eq!(Cidr::parse("10.77.0/24"), None, "bad address");
        assert_eq!(Address::parse("10.77.x.2"), None, "bad octet");
        let cidr = Cidr::parse("10.77.0.2/24").unwrap();
        assert_eq!(cidr.to_string(), "10.77.0.2/24");
        assert_eq!(cidr.address.to_string(), "10.77.0.2");
    }

    #[test]
    fn rejects_short_and_non_ipv4_packets() {
        assert_eq!(Header::parse(&[]), None, "empty");
        assert_eq!(
            Header::parse(&[0x45, 0, 0]),
            None,
            "shorter than the length field"
        );
        let mut packet = [0u8; 28];
        Header::write(
            &mut packet,
            PROTOCOL_ICMP,
            Address([10, 0, 0, 1]),
            Address([10, 0, 0, 2]),
            8,
        );
        let mut ipv6 = packet;
        ipv6[0] = 0x65;
        assert_eq!(Header::parse(&ipv6), None, "version 6");
        let mut short_header = packet;
        short_header[0] = 0x44;
        assert_eq!(Header::parse(&short_header), None, "header length below 20");
    }

    #[test]
    fn writes_what_it_parses() {
        let mut packet = [0u8; 28];
        Header::write(
            &mut packet,
            PROTOCOL_ICMP,
            Address([10, 0, 0, 1]),
            Address([10, 0, 0, 2]),
            8,
        );
        let header = Header::parse(&packet).unwrap();
        assert_eq!(header.header_length, 20);
        assert_eq!(header.total_length, 28);
        assert_eq!(header.protocol, PROTOCOL_ICMP);
        assert_eq!(header.source, Address([10, 0, 0, 1]));
        assert_eq!(header.destination, Address([10, 0, 0, 2]));
    }

    #[test]
    fn rejects_bad_headers() {
        let mut packet = [0u8; 28];
        Header::write(
            &mut packet,
            PROTOCOL_ICMP,
            Address([10, 0, 0, 1]),
            Address([10, 0, 0, 2]),
            8,
        );
        let mut corrupt = packet;
        corrupt[8] ^= 1;
        assert_eq!(Header::parse(&corrupt), None, "checksum");
        assert_eq!(Header::parse(&packet[..27]), None, "truncated");
        let mut fragment = packet;
        fragment[6] = 0x20; // more fragments
        fragment[10..12].copy_from_slice(&[0, 0]);
        let sum = checksum::checksum(&fragment[..20]);
        fragment[10..12].copy_from_slice(&sum.to_be_bytes());
        assert_eq!(Header::parse(&fragment), None, "fragment");
    }
}
