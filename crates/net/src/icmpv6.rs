// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! ICMPv6 (RFC 4443): answering echo requests, and hearing that a peer's UDP port is closed; and neighbor discovery's messages (RFC 4861), with the options a host uses: link-layer addresses, prefix information and the MTU, and DNS servers (RFC 8106).
//!
//! Neighbor discovery's messages are checked as RFC 4861 requires (sections 6.1.2, 7.1.1 and 7.1.2), and dropped otherwise: a hop limit of 255, which no router forwards, so that none comes from beyond the link; code 0; a length that holds the message, and options of nonzero length; a router's from a link-local address; and a target that is not multicast, a solicitation from the unspecified address only to a solicited-node address and without a link-layer address, and an advertisement marked solicited only if sent to a unicast address.

use crate::ethernet::MacAddress;
use crate::ipv6::{self, Prefix};
use crate::udp;
use alloc::vec::Vec;
use core::net::{Ipv6Addr, SocketAddrV6};

pub const ECHO_REQUEST: u8 = 128;
pub const ECHO_REPLY: u8 = 129;
pub const ROUTER_SOLICITATION: u8 = 133;
pub const ROUTER_ADVERTISEMENT: u8 = 134;
pub const NEIGHBOR_SOLICITATION: u8 = 135;
pub const NEIGHBOR_ADVERTISEMENT: u8 = 136;
/// The type and code of a destination unreachable message for a closed port.
pub const PORT_UNREACHABLE: [u8; 2] = [1, 4];
/// Every neighbor discovery message's hop limit.
pub const DISCOVERY_HOP_LIMIT: u8 = 255;

const OPTION_SOURCE_LINK: u8 = 1;
const OPTION_TARGET_LINK: u8 = 2;
const OPTION_PREFIX: u8 = 3;
const OPTION_MTU: u8 = 5;
const OPTION_DNS: u8 = 25;

/// The longest neighbor discovery message this host sends: a solicitation or advertisement with a link-layer address.
pub const DISCOVERY_LIMIT: usize = 32;

/// A prefix information option (RFC 4861, section 4.6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrefixInformation {
    pub prefix: Prefix,
    /// Whether addresses in the prefix are on the link, and whether hosts may make addresses in it for themselves.
    pub on_link: bool,
    pub autonomous: bool,
    /// How long, in seconds, addresses in it stay valid and preferred; `u32::MAX` is forever.
    pub valid: u32,
    pub preferred: u32,
}

/// A router advertisement (RFC 4861, section 4.2), with the options a host uses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RouterAdvertisement {
    /// The hop limit to send with, if the router says.
    pub hop_limit: u8,
    /// Whether addresses, or other configuration, come from DHCPv6.
    pub managed: bool,
    pub other: bool,
    /// How long, in seconds, the router may be a default router; zero, not at all.
    pub lifetime: u16,
    pub source_link: Option<MacAddress>,
    pub mtu: Option<u32>,
    pub prefixes: Vec<PrefixInformation>,
    /// DNS servers, each with how long, in seconds, it may be used (RFC 8106, section 5.1).
    pub dns: Vec<(Ipv6Addr, u32)>,
}

/// A message this host handles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message<'a> {
    /// An echo request: the whole message, to echo.
    EchoRequest(&'a [u8]),
    RouterAdvertisement(RouterAdvertisement),
    NeighborSolicitation {
        target: Ipv6Addr,
        source_link: Option<MacAddress>,
    },
    NeighborAdvertisement {
        target: Ipv6Addr,
        solicited: bool,
        /// Whether the link address replaces one already known, rather than only filling in an unknown one (RFC 4861, section 7.2.5).
        overriding: bool,
        target_link: Option<MacAddress>,
    },
    /// A destination unreachable message for a closed port, refusing a UDP datagram: the datagram's sender, and the closed port, from the IPv6 header and the start of the datagram it quotes.
    PortUnreachable {
        local: SocketAddrV6,
        peer: SocketAddrV6,
    },
}

fn address(bytes: &[u8]) -> Ipv6Addr {
    Ipv6Addr::from(core::array::from_fn::<u8, 16, _>(|index| bytes[index]))
}

fn word(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// The options in `bytes`, each its kind and data, after its kind and length; `None` if one is of length zero, or runs beyond the message, which makes the message invalid.
fn options(mut bytes: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    let mut options = Vec::new();
    while let [kind, length, ..] = *bytes {
        let length = usize::from(length) * 8;
        if length == 0 || length > bytes.len() {
            return None;
        }
        options.push((kind, &bytes[2..length]));
        bytes = &bytes[length..];
    }
    bytes.is_empty().then_some(options)
}

/// The link-layer address in an option's data, if it is an Ethernet one.
fn link(data: &[u8]) -> Option<MacAddress> {
    (data.len() == 6).then(|| MacAddress(core::array::from_fn(|index| data[index])))
}

/// Parse and verify the ICMPv6 message `message`, which came in a packet with `header`. Returns `None` for messages that fail their checks, and kinds this host does not handle.
pub fn parse<'a>(header: &ipv6::Header, message: &'a [u8]) -> Option<Message<'a>> {
    let &[kind, code, ..] = message.first_chunk::<4>()?;
    if ipv6::checksum(header.source, header.destination, ipv6::NEXT_ICMP, message) != 0 {
        return None;
    }
    if kind == ECHO_REQUEST {
        return (message.len() >= 8 && code == 0).then_some(Message::EchoRequest(message));
    }
    if [kind, code] == PORT_UNREACHABLE {
        // After the message's own eight bytes, as much of the refused packet as fits: its header, with no extension headers, then the UDP header.
        let quoted = message.get(8..8 + ipv6::HEADER_LENGTH + udp::HEADER_LENGTH)?;
        if quoted[0] >> 4 != 6 || quoted[6] != ipv6::NEXT_UDP {
            return None;
        }
        let ports = &quoted[ipv6::HEADER_LENGTH..];
        let port = |offset: usize| u16::from_be_bytes([ports[offset], ports[offset + 1]]);
        return Some(Message::PortUnreachable {
            local: SocketAddrV6::new(address(&quoted[8..]), port(0), 0, 0),
            peer: SocketAddrV6::new(address(&quoted[24..]), port(2), 0, 0),
        });
    }
    if header.hop_limit != DISCOVERY_HOP_LIMIT || code != 0 {
        return None;
    }
    match kind {
        ROUTER_ADVERTISEMENT if message.len() >= 16 && header.source.is_unicast_link_local() => {
            let mut advertisement = RouterAdvertisement {
                hop_limit: message[4],
                managed: message[5] & 0x80 != 0,
                other: message[5] & 0x40 != 0,
                lifetime: u16::from_be_bytes([message[6], message[7]]),
                ..RouterAdvertisement::default()
            };
            for (kind, data) in options(&message[16..])? {
                match kind {
                    OPTION_SOURCE_LINK => advertisement.source_link = link(data),
                    OPTION_MTU if data.len() == 6 => advertisement.mtu = Some(word(&data[2..])),
                    OPTION_PREFIX if data.len() == 30 && data[0] <= 128 => {
                        advertisement.prefixes.push(PrefixInformation {
                            prefix: Prefix::new(address(&data[14..]), data[0]),
                            on_link: data[1] & 0x80 != 0,
                            autonomous: data[1] & 0x40 != 0,
                            valid: word(&data[2..]),
                            preferred: word(&data[6..]),
                        })
                    }
                    // Servers follow the lifetime, 16 bytes each; the length must leave room for at least one (RFC 8106, section 5.1).
                    OPTION_DNS if data.len() >= 22 && (data.len() - 6) % 16 == 0 => {
                        let lifetime = word(&data[2..]);
                        advertisement.dns.extend(
                            data[6..]
                                .as_chunks::<16>()
                                .0
                                .iter()
                                .map(|&octets| (Ipv6Addr::from(octets), lifetime)),
                        );
                    }
                    _ => {}
                }
            }
            Some(Message::RouterAdvertisement(advertisement))
        }
        NEIGHBOR_SOLICITATION | NEIGHBOR_ADVERTISEMENT if message.len() >= 24 => {
            let target = address(&message[8..]);
            if target.is_multicast() {
                return None;
            }
            let options = options(&message[24..])?;
            let find = |wanted: u8| {
                options
                    .iter()
                    .find(|(kind, _)| *kind == wanted)
                    .and_then(|(_, data)| link(data))
            };
            if kind == NEIGHBOR_SOLICITATION {
                let source_link = find(OPTION_SOURCE_LINK);
                // A solicitation from the unspecified address is a duplicate address probe: to a solicited-node address, and naming no link address to answer at.
                if header.source.is_unspecified()
                    && (header.destination != ipv6::solicited_node(target) || source_link.is_some())
                {
                    return None;
                }
                Some(Message::NeighborSolicitation {
                    target,
                    source_link,
                })
            } else {
                let solicited = message[4] & 0x40 != 0;
                if solicited && header.destination.is_multicast() {
                    return None;
                }
                Some(Message::NeighborAdvertisement {
                    target,
                    solicited,
                    overriding: message[4] & 0x20 != 0,
                    target_link: find(OPTION_TARGET_LINK),
                })
            }
        }
        _ => None,
    }
}

/// Fill in the checksum of `message`, from `source` to `destination`, and return its length.
fn finish(message: &mut [u8], source: Ipv6Addr, destination: Ipv6Addr) -> usize {
    message[2..4].copy_from_slice(&[0, 0]);
    let sum = ipv6::checksum(source, destination, ipv6::NEXT_ICMP, message);
    message[2..4].copy_from_slice(&sum.to_be_bytes());
    message.len()
}

/// Write into `reply` the reply to the echo request `request`, from `source` to `destination`, returning its length; `None` if `reply` has no room for it.
pub fn echo_reply(
    request: &[u8],
    reply: &mut [u8],
    source: Ipv6Addr,
    destination: Ipv6Addr,
) -> Option<usize> {
    let reply = reply.get_mut(..request.len())?;
    reply.copy_from_slice(request);
    reply[0] = ECHO_REPLY;
    Some(finish(reply, source, destination))
}

/// Write a link-layer address option of `kind` at the start of `bytes`.
fn write_link(bytes: &mut [u8], kind: u8, mac: MacAddress) {
    bytes[..2].copy_from_slice(&[kind, 1]);
    bytes[2..8].copy_from_slice(&mac.0);
}

/// Write a neighbor solicitation for `target` into `message`, from `source` to `destination`, naming `source_link` to answer at if it is given, returning its length.
pub fn neighbor_solicitation(
    message: &mut [u8],
    source: Ipv6Addr,
    destination: Ipv6Addr,
    target: Ipv6Addr,
    source_link: Option<MacAddress>,
) -> usize {
    message[..8].copy_from_slice(&[NEIGHBOR_SOLICITATION, 0, 0, 0, 0, 0, 0, 0]);
    message[8..24].copy_from_slice(&target.octets());
    let length = match source_link {
        Some(mac) => {
            write_link(&mut message[24..], OPTION_SOURCE_LINK, mac);
            32
        }
        None => 24,
    };
    finish(&mut message[..length], source, destination)
}

/// Write a neighbor advertisement for `target`, this host's, at `target_link`, into `message`, from `source` to `destination`: an answer to a solicitation if `solicited`, which overrides what the neighbor has learned before. Returns its length.
pub fn neighbor_advertisement(
    message: &mut [u8],
    source: Ipv6Addr,
    destination: Ipv6Addr,
    target: Ipv6Addr,
    solicited: bool,
    target_link: MacAddress,
) -> usize {
    let flags = 0x20 | if solicited { 0x40 } else { 0 };
    message[..8].copy_from_slice(&[NEIGHBOR_ADVERTISEMENT, 0, 0, 0, flags, 0, 0, 0]);
    message[8..24].copy_from_slice(&target.octets());
    write_link(&mut message[24..], OPTION_TARGET_LINK, target_link);
    finish(&mut message[..32], source, destination)
}

/// Write a router solicitation into `message`, from `source` to `destination`, naming `source_link` to answer at if it is given, which a solicitation from the unspecified address must not. Returns its length.
pub fn router_solicitation(
    message: &mut [u8],
    source: Ipv6Addr,
    destination: Ipv6Addr,
    source_link: Option<MacAddress>,
) -> usize {
    message[..8].copy_from_slice(&[ROUTER_SOLICITATION, 0, 0, 0, 0, 0, 0, 0]);
    let length = match source_link {
        Some(mac) => {
            write_link(&mut message[8..], OPTION_SOURCE_LINK, mac);
            16
        }
        None => 8,
    };
    finish(&mut message[..length], source, destination)
}

#[cfg(test)]
mod tests;
