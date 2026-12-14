//! ARP for IPv4 over Ethernet (RFC 826): answering requests for the interface's address.

use crate::ethernet::MacAddress;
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
        let packet: &[u8; LENGTH] = packet.get(..LENGTH)?.try_into().ok()?;
        // Hardware type Ethernet, protocol type IPv4, address lengths 6 and 4.
        if packet[0..6] != [0, 1, 0x08, 0x00, 6, 4] {
            return None;
        }
        Some(Self {
            operation: u16::from_be_bytes([packet[6], packet[7]]),
            sender_mac: MacAddress(packet[8..14].try_into().ok()?),
            sender_address: Address(packet[14..18].try_into().ok()?),
            target_mac: MacAddress(packet[18..24].try_into().ok()?),
            target_address: Address(packet[24..28].try_into().ok()?),
        })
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
