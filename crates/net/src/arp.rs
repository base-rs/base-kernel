// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! ARP for IPv4 over Ethernet (RFC 826): answering requests for the interface's address.

use crate::ethernet::MacAddress;
use crate::field;
use crate::ipv4::Address;

pub const LENGTH: usize = 28;
const REQUEST: u16 = 1;
const REPLY: u16 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packet {
    pub operation: u16,
    pub sender_mac: MacAddress,
    pub sender_address: Address,
    pub target_mac: MacAddress,
    pub target_address: Address,
}

impl Packet {
    /// Parse an Ethernet/IPv4 ARP packet.
    pub fn parse(packet: &[u8]) -> Option<Self> {
        let packet = packet.first_chunk::<LENGTH>()?;
        // Hardware type Ethernet, protocol type IPv4, address lengths 6 and 4.
        if packet[0..6] != [0, 1, 0x08, 0x00, 6, 4] {
            return None;
        }
        Some(Self {
            operation: u16::from_be_bytes([packet[6], packet[7]]),
            sender_mac: MacAddress(field(packet, 8)),
            sender_address: Address(field(packet, 14)),
            target_mac: MacAddress(field(packet, 18)),
            target_address: Address(field(packet, 24)),
        })
    }

    /// A request, from the interface with `mac` and `address`, for the link address of `target`.
    pub fn request(mac: MacAddress, address: Address, target: Address) -> Self {
        Self {
            operation: REQUEST,
            sender_mac: mac,
            sender_address: address,
            target_mac: MacAddress([0; 6]),
            target_address: target,
        }
    }

    pub fn is_request(&self) -> bool {
        self.operation == REQUEST
    }

    /// The reply to this request from the interface with `mac` and `address`.
    pub fn reply(&self, mac: MacAddress, address: Address) -> Self {
        Self {
            operation: REPLY,
            sender_mac: mac,
            sender_address: address,
            target_mac: self.sender_mac,
            target_address: self.sender_address,
        }
    }

    /// Write the packet at the start of `packet`, which must hold `LENGTH` bytes.
    pub fn write(&self, packet: &mut [u8]) {
        packet[0..6].copy_from_slice(&[0, 1, 0x08, 0x00, 6, 4]);
        packet[6..8].copy_from_slice(&self.operation.to_be_bytes());
        packet[8..14].copy_from_slice(&self.sender_mac.0);
        packet[14..18].copy_from_slice(&self.sender_address.0);
        packet[18..24].copy_from_slice(&self.target_mac.0);
        packet[24..28].copy_from_slice(&self.target_address.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_short_packets_and_other_protocols() {
        let mut packet = [0u8; LENGTH];
        Packet {
            operation: REQUEST,
            sender_mac: MacAddress([2, 0, 0, 0, 0, 1]),
            sender_address: Address([10, 0, 0, 1]),
            target_mac: MacAddress([0; 6]),
            target_address: Address([10, 0, 0, 2]),
        }
        .write(&mut packet);
        assert!(Packet::parse(&packet).is_some_and(|packet| packet.is_request()));
        assert_eq!(Packet::parse(&packet[..LENGTH - 1]), None, "truncated");
        let mut ipv6 = packet;
        ipv6[2..4].copy_from_slice(&[0x86, 0xDD]);
        assert_eq!(Packet::parse(&ipv6), None, "not IPv4");
    }
}
