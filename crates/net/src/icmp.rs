// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! ICMP for IPv4 (RFC 792): answering echo requests, and hearing that a peer's UDP port is closed.

use crate::{checksum, ipv4, udp};
use core::net::{Ipv4Addr, SocketAddrV4};

pub const ECHO_REPLY: u8 = 0;
pub const ECHO_REQUEST: u8 = 8;
pub const HEADER_LENGTH: usize = 8;
/// The type and code of a destination unreachable message for a closed port.
pub const PORT_UNREACHABLE: [u8; 2] = [3, 3];

/// The datagram that the port unreachable message `message` refuses, as its sender's address and the closed port's, from the IP header and the start of the datagram it quotes; `None` if `message` is not a valid port unreachable message quoting a UDP datagram.
pub fn port_unreachable(message: &[u8]) -> Option<(SocketAddrV4, SocketAddrV4)> {
    if !message.starts_with(&PORT_UNREACHABLE) || checksum::checksum(message) != 0 {
        return None;
    }
    let quoted = message.get(HEADER_LENGTH..)?;
    let &[version_length, ..] = quoted.first_chunk::<1>()?;
    let length = usize::from(version_length & 0x0f) * 4;
    if version_length >> 4 != 4 || length < ipv4::MINIMUM_HEADER_LENGTH {
        return None;
    }
    let ports = quoted.get(length..length + udp::HEADER_LENGTH)?;
    if quoted[9] != ipv4::PROTOCOL_UDP {
        return None;
    }
    let address = |offset: usize| {
        Ipv4Addr::from(core::array::from_fn::<u8, 4, _>(|index| {
            quoted[offset + index]
        }))
    };
    let port = |offset: usize| u16::from_be_bytes([ports[offset], ports[offset + 1]]);
    Some((
        SocketAddrV4::new(address(12), port(0)),
        SocketAddrV4::new(address(16), port(2)),
    ))
}

/// Write the echo reply to the echo request `message` into `reply`, which must be at least as long, and return the reply's length. Returns `None` if `message` is not a valid echo request.
pub fn echo_reply(message: &[u8], reply: &mut [u8]) -> Option<usize> {
    if message.len() < HEADER_LENGTH
        || message[0] != ECHO_REQUEST
        || message[1] != 0
        || checksum::checksum(message) != 0
    {
        return None;
    }
    let reply = reply.get_mut(..message.len())?;
    reply.copy_from_slice(message);
    reply[0] = ECHO_REPLY;
    reply[2..4].copy_from_slice(&[0, 0]);
    let sum = checksum::checksum(reply);
    reply[2..4].copy_from_slice(&sum.to_be_bytes());
    Some(message.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipv4::Address;
    use alloc::vec::Vec;

    /// A port unreachable message quoting a UDP datagram, of `protocol`, from 10.0.0.2:5000 to 10.0.0.1:53, with `change` applied to the message before its checksum is filled in.
    fn refusal(protocol: u8, change: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut message = alloc::vec![0; HEADER_LENGTH + ipv4::MINIMUM_HEADER_LENGTH];
        message[..2].copy_from_slice(&PORT_UNREACHABLE);
        ipv4::Header::write(
            &mut message[HEADER_LENGTH..],
            protocol,
            Address([10, 0, 0, 2]),
            Address([10, 0, 0, 1]),
            udp::HEADER_LENGTH,
        );
        message.extend_from_slice(&[0x13, 0x88, 0, 53, 0, 8, 0, 0]);
        change(&mut message);
        let sum = checksum::checksum(&message);
        message[2..4].copy_from_slice(&sum.to_be_bytes());
        message
    }

    #[test]
    fn reads_the_datagram_a_closed_port_refused() {
        assert_eq!(
            port_unreachable(&refusal(ipv4::PROTOCOL_UDP, |_| {})),
            Some((
                SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 2), 5000),
                SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 53),
            ))
        );
        let mut corrupt = refusal(ipv4::PROTOCOL_UDP, |_| {});
        corrupt[30] ^= 1;
        let unusable = [
            corrupt,
            refusal(ipv4::PROTOCOL_TCP, |_| {}),
            // Another kind of message, or code.
            refusal(ipv4::PROTOCOL_UDP, |message| message[0] = ECHO_REQUEST),
            refusal(ipv4::PROTOCOL_UDP, |message| message[1] = 1),
            // Quoting too little: no UDP header, or no IP header at all.
            refusal(ipv4::PROTOCOL_UDP, |message| message.truncate(34)),
            refusal(ipv4::PROTOCOL_UDP, |message| {
                message.truncate(HEADER_LENGTH)
            }),
            refusal(ipv4::PROTOCOL_UDP, |message| message.truncate(4)),
            // Not an IPv4 header, or one too short to be one.
            refusal(ipv4::PROTOCOL_UDP, |message| message[HEADER_LENGTH] = 0x65),
            refusal(ipv4::PROTOCOL_UDP, |message| message[HEADER_LENGTH] = 0x44),
        ];
        for message in unusable {
            assert_eq!(port_unreachable(&message), None, "{message:?}");
        }
    }

    #[test]
    fn needs_room_for_the_reply() {
        let mut request = [ECHO_REQUEST, 0, 0, 0, 0, 1, 0, 1, b'x'];
        let sum = checksum::checksum(&request);
        request[2..4].copy_from_slice(&sum.to_be_bytes());
        let mut reply = [0u8; 9];
        assert_eq!(echo_reply(&request, &mut reply), Some(9));
        assert_eq!(echo_reply(&request, &mut reply[..8]), None);
        let mut reply_to_reply = [0u8; 9];
        assert_eq!(
            echo_reply(&reply, &mut reply_to_reply),
            None,
            "only requests are answered"
        );
    }
}
