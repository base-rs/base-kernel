// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! base-kernel's network protocols.
//!
//! Independent of the kernel and its devices: the protocols take frames and the buffers to answer them in, and return what to send, so they build, test and fuzz on the host. The kernel's shards (`base_kernel_system::shard`) connect them to devices.
//!
//! So far: Ethernet, ARP and IPv4, and ICMP echo, enough for an interface to answer ARP and ping.

#![no_std]

pub mod arp;
pub mod checksum;
pub mod ethernet;
pub mod icmp;
pub mod ipv4;

use ethernet::MacAddress;
use ipv4::Cidr;

/// The `N` bytes of `bytes` at `offset`, for fields of a header whose length was checked when it was taken.
fn field<const N: usize>(bytes: &[u8], offset: usize) -> [u8; N] {
    core::array::from_fn(|index| bytes[offset + index])
}

/// One Ethernet interface's IPv4 configuration.
#[derive(Clone, Copy, Debug)]
pub struct Interface {
    pub mac: MacAddress,
    pub address: Cidr,
}

impl Interface {
    pub fn new(mac: MacAddress, address: Cidr) -> Self {
        Self { mac, address }
    }

    /// Handle a received frame. If it needs an answer, write the answer frame into `reply`, which must hold at least as many bytes as `frame`, and return its length.
    pub fn receive(&mut self, frame: &[u8], reply: &mut [u8]) -> Option<usize> {
        let header = ethernet::Header::parse(frame)?;
        if header.destination != self.mac && header.destination != MacAddress::BROADCAST {
            return None;
        }
        let payload = &frame[ethernet::HEADER_LENGTH..];
        match header.kind {
            ethernet::TYPE_ARP => self.receive_arp(payload, reply),
            ethernet::TYPE_IPV4 => self.receive_ipv4(header.source, payload, reply),
            _ => None,
        }
    }

    fn receive_arp(&mut self, packet: &[u8], reply: &mut [u8]) -> Option<usize> {
        let request = arp::Packet::parse(packet)?;
        if !request.is_request() || request.target_address != self.address.address {
            return None;
        }
        let length = ethernet::HEADER_LENGTH + arp::LENGTH;
        let reply = reply.get_mut(..length)?;
        ethernet::Header {
            destination: request.sender_mac,
            source: self.mac,
            kind: ethernet::TYPE_ARP,
        }
        .write(reply);
        request
            .reply(self.mac, self.address.address)
            .write(&mut reply[ethernet::HEADER_LENGTH..]);
        Some(length)
    }

    fn receive_ipv4(
        &mut self,
        source_mac: MacAddress,
        packet: &[u8],
        reply: &mut [u8],
    ) -> Option<usize> {
        let header = ipv4::Header::parse(packet)?;
        if header.destination != self.address.address {
            return None;
        }
        let payload = &packet[header.header_length..header.total_length];
        match header.protocol {
            ipv4::PROTOCOL_ICMP => {
                let start = ethernet::HEADER_LENGTH + ipv4::MINIMUM_HEADER_LENGTH;
                let length = icmp::echo_reply(payload, reply.get_mut(start..)?)?;
                ipv4::Header::write(
                    &mut reply[ethernet::HEADER_LENGTH..],
                    ipv4::PROTOCOL_ICMP,
                    self.address.address,
                    header.source,
                    length,
                );
                ethernet::Header {
                    destination: source_mac,
                    source: self.mac,
                    kind: ethernet::TYPE_IPV4,
                }
                .write(reply);
                Some(start + length)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ipv4::Address;

    const OURS: MacAddress = MacAddress([0x52, 0x54, 0, 0x12, 0x34, 0x56]);
    const PEER: MacAddress = MacAddress([0x02, 0, 0, 0, 0, 1]);
    const OUR_ADDRESS: Address = Address([10, 77, 0, 2]);
    const PEER_ADDRESS: Address = Address([10, 77, 0, 1]);

    fn interface() -> Interface {
        Interface::new(
            OURS,
            Cidr {
                address: OUR_ADDRESS,
                prefix: 24,
            },
        )
    }

    fn arp_request(target: Address) -> [u8; 42] {
        let mut frame = [0u8; 42];
        ethernet::Header {
            destination: MacAddress::BROADCAST,
            source: PEER,
            kind: ethernet::TYPE_ARP,
        }
        .write(&mut frame);
        arp::Packet {
            operation: 1,
            sender_mac: PEER,
            sender_address: PEER_ADDRESS,
            target_mac: MacAddress([0; 6]),
            target_address: target,
        }
        .write(&mut frame[14..]);
        frame
    }

    fn echo_request(destination: Address, payload: &[u8]) -> ([u8; 128], usize) {
        let mut frame = [0u8; 128];
        let icmp_length = icmp::HEADER_LENGTH + payload.len();
        ethernet::Header {
            destination: OURS,
            source: PEER,
            kind: ethernet::TYPE_IPV4,
        }
        .write(&mut frame);
        let icmp = &mut frame[34..34 + icmp_length];
        icmp[0] = icmp::ECHO_REQUEST;
        icmp[4..8].copy_from_slice(&[0x12, 0x34, 0, 7]); // identifier and sequence number
        icmp[8..].copy_from_slice(payload);
        let sum = checksum::checksum(icmp);
        icmp[2..4].copy_from_slice(&sum.to_be_bytes());
        ipv4::Header::write(
            &mut frame[14..],
            ipv4::PROTOCOL_ICMP,
            PEER_ADDRESS,
            destination,
            icmp_length,
        );
        (frame, 34 + icmp_length)
    }

    #[test]
    fn answers_arp_for_its_address() {
        let mut reply = [0u8; 64];
        let length = interface()
            .receive(&arp_request(OUR_ADDRESS), &mut reply)
            .unwrap();
        assert_eq!(length, 42);
        let header = ethernet::Header::parse(&reply).unwrap();
        assert_eq!(
            (header.destination, header.source, header.kind),
            (PEER, OURS, ethernet::TYPE_ARP)
        );
        let packet = arp::Packet::parse(&reply[14..]).unwrap();
        assert_eq!(packet.operation, 2);
        assert_eq!(
            (packet.sender_mac, packet.sender_address),
            (OURS, OUR_ADDRESS)
        );
        assert_eq!(
            (packet.target_mac, packet.target_address),
            (PEER, PEER_ADDRESS)
        );
    }

    #[test]
    fn ignores_arp_for_other_addresses() {
        let mut reply = [0u8; 64];
        assert_eq!(
            interface().receive(&arp_request(Address([10, 77, 0, 3])), &mut reply),
            None
        );
    }

    #[test]
    fn answers_ping() {
        let payload = *b"base-kernel ping payload";
        let (frame, length) = echo_request(OUR_ADDRESS, &payload);
        let mut reply = [0u8; 128];
        let reply_length = interface().receive(&frame[..length], &mut reply).unwrap();
        assert_eq!(reply_length, length);
        let header = ethernet::Header::parse(&reply).unwrap();
        assert_eq!((header.destination, header.source), (PEER, OURS));
        let ip = ipv4::Header::parse(&reply[14..reply_length]).unwrap();
        assert_eq!(
            (ip.source, ip.destination, ip.protocol),
            (OUR_ADDRESS, PEER_ADDRESS, ipv4::PROTOCOL_ICMP)
        );
        let icmp = &reply[34..reply_length];
        assert_eq!(icmp[0], icmp::ECHO_REPLY);
        assert_eq!(checksum::checksum(icmp), 0);
        assert_eq!(
            &icmp[4..8],
            &[0x12, 0x34, 0, 7],
            "identifier and sequence are echoed"
        );
        assert_eq!(&icmp[8..], &payload);
    }

    #[test]
    fn ignores_pings_for_other_addresses_and_corrupt_pings() {
        let mut reply = [0u8; 128];
        let (frame, length) = echo_request(Address([10, 77, 0, 3]), b"x");
        assert_eq!(interface().receive(&frame[..length], &mut reply), None);
        let (mut frame, length) = echo_request(OUR_ADDRESS, b"payload");
        frame[length - 1] ^= 0xFF;
        assert_eq!(
            interface().receive(&frame[..length], &mut reply),
            None,
            "ICMP checksum"
        );
    }

    #[test]
    fn ignores_other_protocols_and_malformed_packets() {
        let mut reply = [0u8; 128];
        let (frame, length) = echo_request(OUR_ADDRESS, b"x");
        let mut ipv6 = frame;
        ipv6[12..14].copy_from_slice(&[0x86, 0xDD]);
        assert_eq!(
            interface().receive(&ipv6[..length], &mut reply),
            None,
            "another Ethernet type"
        );
        let mut udp = frame;
        udp[14 + 9] = ipv4::PROTOCOL_UDP;
        udp[14 + 10..14 + 12].copy_from_slice(&[0, 0]);
        let sum = checksum::checksum(&udp[14..34]);
        udp[14 + 10..14 + 12].copy_from_slice(&sum.to_be_bytes());
        assert_eq!(
            interface().receive(&udp[..length], &mut reply),
            None,
            "an unsupported IP protocol"
        );
        assert_eq!(
            interface().receive(&frame[..20], &mut reply),
            None,
            "a truncated IPv4 header"
        );
        let arp = arp_request(OUR_ADDRESS);
        assert_eq!(
            interface().receive(&arp[..30], &mut reply),
            None,
            "a truncated ARP packet"
        );
    }

    #[test]
    fn answers_only_into_a_large_enough_buffer() {
        let arp = arp_request(OUR_ADDRESS);
        assert_eq!(interface().receive(&arp, &mut [0u8; 41]), None);
        let (frame, length) = echo_request(OUR_ADDRESS, b"payload");
        assert_eq!(interface().receive(&frame[..length], &mut [0u8; 30]), None);
    }

    #[test]
    fn ignores_frames_for_other_hosts_and_short_frames() {
        let mut reply = [0u8; 128];
        let (mut frame, length) = echo_request(OUR_ADDRESS, b"x");
        frame[0..6].copy_from_slice(&[2, 0, 0, 0, 0, 9]);
        assert_eq!(interface().receive(&frame[..length], &mut reply), None);
        assert_eq!(interface().receive(&frame[..10], &mut reply), None);
    }
}
