// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! IPv6 headers (RFC 8200), and the addresses that neighbor discovery uses (RFC 4291).

use crate::checksum;
use crate::ethernet::MacAddress;
use core::net::Ipv6Addr;

pub const HEADER_LENGTH: usize = 40;
pub const NEXT_TCP: u8 = 6;
pub const NEXT_UDP: u8 = 17;
pub const NEXT_ICMP: u8 = 58;
/// The hop limit of the packets this host sends, unless a router advertises another, as Linux's default.
pub const HOP_LIMIT: u8 = 64;
/// The smallest MTU that every IPv6 link carries (RFC 8200, section 5).
pub const MINIMUM_MTU: usize = 1280;
/// The groups every host belongs to, and every router.
pub const ALL_NODES: Ipv6Addr = Ipv6Addr::new(0xFF02, 0, 0, 0, 0, 0, 0, 1);
pub const ALL_ROUTERS: Ipv6Addr = Ipv6Addr::new(0xFF02, 0, 0, 0, 0, 0, 0, 2);

/// The solicited-node multicast address of `address` (RFC 4291, section 2.7.1): `ff02::1:ff00:0/104` and its last 24 bits, to which neighbor solicitations for it are sent.
pub fn solicited_node(address: Ipv6Addr) -> Ipv6Addr {
    let octets = address.octets();
    Ipv6Addr::new(
        0xFF02,
        0,
        0,
        0,
        0,
        1,
        0xFF00 | u16::from(octets[13]),
        u16::from_be_bytes([octets[14], octets[15]]),
    )
}

/// The Ethernet address of the multicast `address` (RFC 2464, section 7): `33:33` and its last 32 bits.
pub fn multicast_mac(address: Ipv6Addr) -> MacAddress {
    let octets = address.octets();
    MacAddress([0x33, 0x33, octets[12], octets[13], octets[14], octets[15]])
}

/// Whether `mac` is an IPv6 multicast Ethernet address.
pub fn is_multicast_mac(mac: MacAddress) -> bool {
    mac.0[..2] == [0x33, 0x33]
}

/// A network prefix, such as `2001:db8::/64`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Prefix {
    address: Ipv6Addr,
    length: u8,
}

impl Prefix {
    /// The link-local prefix, `fe80::/64`, from which every interface takes an address of its own (RFC 4291, section 2.5.6).
    pub const LINK_LOCAL: Self = Self {
        address: Ipv6Addr::new(0xFE80, 0, 0, 0, 0, 0, 0, 0),
        length: 64,
    };

    /// The prefix of `length` bits of `address`, the rest cleared. Lengths beyond 128 are 128.
    pub fn new(address: Ipv6Addr, length: u8) -> Self {
        let length = length.min(128);
        Self {
            address: Ipv6Addr::from_bits(address.to_bits() & Self::mask(length)),
            length,
        }
    }

    fn mask(length: u8) -> u128 {
        u128::MAX.checked_shl(128 - u32::from(length)).unwrap_or(0)
    }

    pub fn address(&self) -> Ipv6Addr {
        self.address
    }

    pub fn length(&self) -> u8 {
        self.length
    }

    /// Whether `address` is in the prefix.
    pub fn contains(&self, address: Ipv6Addr) -> bool {
        (address.to_bits() ^ self.address.to_bits()) & Self::mask(self.length) == 0
    }

    /// The address in a 64-bit prefix with `identifier` as its interface identifier, its last 64 bits.
    pub fn with_identifier(&self, identifier: u64) -> Ipv6Addr {
        Ipv6Addr::from_bits(self.address.to_bits() | u128::from(identifier))
    }
}

impl core::fmt::Display for Prefix {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(formatter, "{}/{}", self.address, self.length)
    }
}

/// The checksum of an upper-layer message of `next`, such as ICMPv6, from `source` to `destination`, over its pseudo-header (RFC 8200, section 8.1) and `message`, whose checksum field is zero, or holds a correct checksum, when the result is zero.
pub fn checksum(source: Ipv6Addr, destination: Ipv6Addr, next: u8, message: &[u8]) -> u16 {
    let mut sum = checksum::add(0, &source.octets());
    sum = checksum::add(sum, &destination.octets());
    sum = checksum::add(sum, &(message.len() as u32).to_be_bytes());
    sum = checksum::add(sum, &[0, 0, 0, next]);
    checksum::finish(checksum::add(sum, message))
}

/// A header's fields, which the protocols above need. Extension headers are not parsed: a packet with one has its kind as `next`, which this host takes for a protocol it does not handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub payload_length: usize,
    pub next: u8,
    pub hop_limit: u8,
    pub source: Ipv6Addr,
    pub destination: Ipv6Addr,
}

impl Header {
    /// Parse the header at the start of `packet`. Returns `None` for anything not IPv6, or whose payload is longer than the packet.
    pub fn parse(packet: &[u8]) -> Option<Self> {
        let header = packet.first_chunk::<HEADER_LENGTH>()?;
        if header[0] >> 4 != 6 {
            return None;
        }
        let payload_length = usize::from(u16::from_be_bytes([header[4], header[5]]));
        if HEADER_LENGTH + payload_length > packet.len() {
            return None;
        }
        let address = |offset: usize| {
            Ipv6Addr::from(core::array::from_fn::<u8, 16, _>(|index| {
                header[offset + index]
            }))
        };
        Some(Self {
            payload_length,
            next: header[6],
            hop_limit: header[7],
            source: address(8),
            destination: address(24),
        })
    }

    /// The payload that follows the header in `packet`, which it was parsed from.
    pub fn payload<'a>(&self, packet: &'a [u8]) -> &'a [u8] {
        &packet[HEADER_LENGTH..HEADER_LENGTH + self.payload_length]
    }

    /// Write the header at the start of `packet`, with no traffic class or flow label.
    pub fn write(&self, packet: &mut [u8]) {
        let header = &mut packet[..HEADER_LENGTH];
        header[..4].copy_from_slice(&[0x60, 0, 0, 0]);
        header[4..6].copy_from_slice(&(self.payload_length as u16).to_be_bytes());
        header[6] = self.next;
        header[7] = self.hop_limit;
        header[8..24].copy_from_slice(&self.source.octets());
        header[24..40].copy_from_slice(&self.destination.octets());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_multicast_addresses() {
        let address = Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0x0211, 0x22FF, 0xFE33, 0x4455);
        assert_eq!(
            solicited_node(address),
            Ipv6Addr::new(0xFF02, 0, 0, 0, 0, 1, 0xFF33, 0x4455)
        );
        assert_eq!(
            multicast_mac(solicited_node(address)),
            MacAddress([0x33, 0x33, 0xFF, 0x33, 0x44, 0x55])
        );
        assert!(is_multicast_mac(multicast_mac(ALL_NODES)));
        assert!(!is_multicast_mac(MacAddress::BROADCAST));
    }

    #[test]
    fn holds_prefixes() {
        let prefix = Prefix::new(Ipv6Addr::new(0x2001, 0xDB8, 1, 2, 3, 4, 5, 6), 64);
        assert_eq!(
            prefix.address(),
            Ipv6Addr::new(0x2001, 0xDB8, 1, 2, 0, 0, 0, 0)
        );
        assert_eq!(prefix.length(), 64);
        assert!(prefix.contains(Ipv6Addr::new(0x2001, 0xDB8, 1, 2, 9, 9, 9, 9)));
        assert!(!prefix.contains(Ipv6Addr::new(0x2001, 0xDB8, 1, 3, 0, 0, 0, 0)));
        assert_eq!(
            prefix.with_identifier(0x0211_22FF_FE33_4455),
            Ipv6Addr::new(0x2001, 0xDB8, 1, 2, 0x0211, 0x22FF, 0xFE33, 0x4455)
        );
        assert_eq!(alloc::format!("{prefix}"), "2001:db8:1:2::/64");
        assert!(Prefix::new(Ipv6Addr::UNSPECIFIED, 0).contains(ALL_NODES));
        assert_eq!(Prefix::new(ALL_NODES, 200).length(), 128);
        assert!(Prefix::LINK_LOCAL.contains(Ipv6Addr::new(0xFE80, 0, 0, 0, 1, 2, 3, 4)));
    }

    #[test]
    fn round_trips_headers() {
        let header = Header {
            payload_length: 4,
            next: NEXT_ICMP,
            hop_limit: 255,
            source: Ipv6Addr::new(0xFE80, 0, 0, 0, 0, 0, 0, 1),
            destination: ALL_NODES,
        };
        let mut packet = [0; HEADER_LENGTH + 4];
        header.write(&mut packet);
        assert_eq!(Header::parse(&packet), Some(header));
        assert_eq!(header.payload(&packet).len(), 4);
        assert_eq!(Header::parse(&packet[..HEADER_LENGTH + 3]), None, "short");
        assert_eq!(Header::parse(&packet[..10]), None);
        packet[0] = 0x45;
        assert_eq!(Header::parse(&packet), None, "IPv4");
    }

    #[test]
    fn checksums_over_the_pseudo_header() {
        let (source, destination) = (Ipv6Addr::LOCALHOST, ALL_NODES);
        let mut message = [128, 0, 0, 0, 0, 1, 0, 1, b'x'];
        let sum = checksum(source, destination, NEXT_ICMP, &message);
        message[2..4].copy_from_slice(&sum.to_be_bytes());
        assert_eq!(checksum(source, destination, NEXT_ICMP, &message), 0);
        assert_ne!(checksum(destination, source, NEXT_TCP, &message), 0);
    }
}
