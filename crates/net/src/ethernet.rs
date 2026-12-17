// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Ethernet II frames.

use crate::field;

pub const HEADER_LENGTH: usize = 14;
pub const TYPE_IPV4: u16 = 0x0800;
pub const TYPE_ARP: u16 = 0x0806;
pub const TYPE_IPV6: u16 = 0x86DD;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MacAddress(pub [u8; 6]);

impl MacAddress {
    pub const BROADCAST: Self = Self([0xFF; 6]);

    /// Whether this names one interface: not a group (multicast or broadcast) address, nor all zeros.
    pub fn is_unicast(&self) -> bool {
        self.0[0] & 1 == 0 && self.0 != [0; 6]
    }
}

impl core::fmt::Display for MacAddress {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let [a, b, c, d, e, f] = self.0;
        write!(formatter, "{a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{f:02x}")
    }
}

/// A frame's header fields; the payload follows `HEADER_LENGTH` bytes in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub destination: MacAddress,
    pub source: MacAddress,
    pub kind: u16,
}

impl Header {
    pub fn parse(frame: &[u8]) -> Option<Self> {
        let header = frame.first_chunk::<HEADER_LENGTH>()?;
        Some(Self {
            destination: MacAddress(field(header, 0)),
            source: MacAddress(field(header, 6)),
            kind: u16::from_be_bytes([header[12], header[13]]),
        })
    }

    /// Write the header at the start of `frame`, which must hold `HEADER_LENGTH` bytes.
    pub fn write(&self, frame: &mut [u8]) {
        frame[0..6].copy_from_slice(&self.destination.0);
        frame[6..12].copy_from_slice(&self.source.0);
        frame[12..14].copy_from_slice(&self.kind.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_addresses() {
        extern crate std;
        use std::string::ToString;
        assert_eq!(
            MacAddress([0x52, 0x54, 0, 0x12, 0x34, 0xAB]).to_string(),
            "52:54:00:12:34:ab"
        );
    }

    #[test]
    fn tells_unicast_addresses() {
        assert!(MacAddress([0x52, 0x54, 0, 0x12, 0x34, 0x56]).is_unicast());
        assert!(!MacAddress::BROADCAST.is_unicast());
        assert!(
            !MacAddress([0x01, 0, 0x5E, 0, 0, 1]).is_unicast(),
            "multicast"
        );
        assert!(!MacAddress([0; 6]).is_unicast());
    }

    #[test]
    fn rejects_short_frames() {
        assert_eq!(Header::parse(&[0; HEADER_LENGTH - 1]), None);
    }
}
