// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! One host's IPv4 stack: an optional Ethernet interface, loopback, the neighbor table and the UDP sockets.
//!
//! The stack does no I/O of its own. Received frames are given to `receive`; frames to transmit are written through a `FrameSink`; time is passed in as monotonic nanoseconds, with `next_deadline` saying when `poll` next has work. Readers' wakers are collected for the caller to wake once it has released the stack.
//!
//! Frames from the network are not trusted: packets claiming an impossible source, such as a loopback address or this host's own, are dropped (RFC 1122, section 3.2.1.3), and ARP adds a neighbor only from ARP addressed to this host, by a sender that could be a neighbor, at a unicast link address not this host's; otherwise it only refreshes neighbors already in the table (RFC 826).

use crate::error::Error;
use crate::ethernet::{self, MacAddress};
use crate::ipv4::{self, Address};
use crate::neighbors::{Neighbors, Resolution};
use crate::udp_sockets::{Datagram, SocketId, UdpSockets};
use crate::{Interface, arp, icmp, udp};
use alloc::vec;
use alloc::vec::Vec;
use core::net::{Ipv4Addr, SocketAddrV4};
use core::task::Waker;

/// The largest IPv4 packet an interface sends without fragmenting.
pub const MTU: usize = 1500;
/// The largest frame the stack writes: the buffer a `FrameSink` must offer.
pub const FRAME_LIMIT: usize = ethernet::HEADER_LENGTH + MTU;
/// The largest UDP payload, over loopback, where no MTU applies.
pub const DATAGRAM_LIMIT: usize = 65_535 - ipv4::MINIMUM_HEADER_LENGTH - udp::HEADER_LENGTH;

const UDP_OFFSET: usize = ipv4::MINIMUM_HEADER_LENGTH;
const PAYLOAD_OFFSET: usize = UDP_OFFSET + udp::HEADER_LENGTH;

/// Where the stack's frames go: a device's transmit queue.
pub trait FrameSink {
    /// Transmit the frame that `write` writes into the buffer it is given, of at least `FRAME_LIMIT` bytes, returning its length; `write` returning `None` sends nothing. Returns `false` if the frame was dropped for want of a buffer.
    fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool;
}

#[derive(Debug, Default)]
pub struct Stack {
    interface: Option<Interface>,
    neighbors: Neighbors,
    sockets: UdpSockets,
    /// Datagrams and packets dropped: no receiving socket or a full queue, no transmit buffer, an unresolved or evicted neighbor, or an impossible source address.
    pub dropped: u64,
}

fn address(ip: Ipv4Addr) -> Address {
    Address(ip.octets())
}

fn ip(address: Address) -> Ipv4Addr {
    Ipv4Addr::from(address.0)
}

/// Write the IPv4 packet carrying a UDP datagram of `payload` into `packet`, returning its length. `packet` holds at least that many bytes.
fn write_udp_packet(
    packet: &mut [u8],
    source: SocketAddrV4,
    destination: SocketAddrV4,
    payload: &[&[u8]],
) -> usize {
    let mut end = PAYLOAD_OFFSET;
    for piece in payload {
        packet[end..end + piece.len()].copy_from_slice(piece);
        end += piece.len();
    }
    let (source_address, destination_address) = (address(*source.ip()), address(*destination.ip()));
    udp::Header {
        source_port: source.port(),
        destination_port: destination.port(),
    }
    .write(
        &mut packet[UDP_OFFSET..end],
        source_address,
        destination_address,
    );
    ipv4::Header::write(
        packet,
        ipv4::PROTOCOL_UDP,
        source_address,
        destination_address,
        end - UDP_OFFSET,
    );
    end
}

impl Stack {
    pub fn new(interface: Option<Interface>) -> Self {
        Self {
            interface,
            ..Self::default()
        }
    }

    pub fn interface(&self) -> Option<&Interface> {
        self.interface.as_ref()
    }

    /// Whether `ip` is this host's: loopback, or the interface's address.
    fn is_local(&self, ip: Ipv4Addr) -> bool {
        ip.is_loopback()
            || self
                .interface
                .is_some_and(|interface| address(ip) == interface.address.address)
    }

    /// Start choosing ephemeral ports at a point derived from `seed`, such as a random number, so that they are not predictable (RFC 6056).
    pub fn seed_ephemeral_ports(&mut self, seed: u64) {
        self.sockets.seed_ephemeral_ports(seed);
    }

    pub fn open_udp(&mut self) -> SocketId {
        self.sockets.open()
    }

    /// Close a UDP socket, returning the wakers of its waiting readers.
    pub fn close_udp(&mut self, id: SocketId) -> Result<Vec<Waker>, Error> {
        self.sockets.close(id)
    }

    /// Bind a UDP socket to one of this host's addresses, or the wildcard, choosing an ephemeral port for port zero.
    pub fn bind_udp(&mut self, id: SocketId, local: SocketAddrV4) -> Result<SocketAddrV4, Error> {
        if !local.ip().is_unspecified() && !self.is_local(*local.ip()) {
            return Err(Error::AddressNotAvailable);
        }
        self.sockets.bind(id, local)
    }

    pub fn local_address(&self, id: SocketId) -> Result<Option<SocketAddrV4>, Error> {
        self.sockets.local_address(id)
    }

    /// The socket's next datagram, or `None` after registering `waker` for its arrival.
    pub fn poll_receive(
        &mut self,
        id: SocketId,
        waker: &Waker,
    ) -> Result<Option<&Datagram>, Error> {
        self.sockets.poll_receive(id, waker)
    }

    pub fn take_received(&mut self, id: SocketId) -> Result<Option<Datagram>, Error> {
        self.sockets.take_received(id)
    }

    /// Forget a waker registered by `poll_receive` for a receive that has been abandoned.
    pub fn forget_waiter(&mut self, id: SocketId, waker: &Waker) {
        self.sockets.forget_waiter(id, waker);
    }

    /// How many receives are waiting on the socket.
    pub fn waiters(&self, id: SocketId) -> Result<usize, Error> {
        self.sockets.waiters(id)
    }

    /// Take the wakers of every waiting receive, so that they look again.
    pub fn take_all_waiters(&mut self) -> Vec<Waker> {
        self.sockets.take_all_waiters()
    }

    /// Send `payload`, the concatenation of its pieces, as one datagram from the socket to `destination`, binding the socket to an ephemeral port first if it is unbound. Destinations on this host, including the unspecified address, are delivered at once, adding their readers' wakers to `wakers`. With `dont_route`, only destinations on the interface's link are reachable. Returns the payload's length; a datagram dropped on the way, for want of a receiver or with an unresolved neighbor, is counted in `dropped`. Fails with `QueueFull`, having sent nothing, when the device's transmit queue has no room.
    #[allow(clippy::too_many_arguments)]
    pub fn send_udp(
        &mut self,
        id: SocketId,
        destination: SocketAddrV4,
        payload: &[&[u8]],
        dont_route: bool,
        now: u64,
        sink: &mut impl FrameSink,
        wakers: &mut Vec<Waker>,
    ) -> Result<usize, Error> {
        let length: usize = payload.iter().map(|piece| piece.len()).sum();
        if length > DATAGRAM_LIMIT {
            return Err(Error::MessageTooLong);
        }
        if destination.port() == 0 {
            return Err(Error::InvalidDestination);
        }
        // The unspecified address means this host, as on Linux.
        let destination = if destination.ip().is_unspecified() {
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, destination.port())
        } else {
            destination
        };
        let local = match self.sockets.local_address(id)? {
            Some(local) => local,
            None => self
                .sockets
                .bind(id, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))?,
        };
        if self.is_local(*destination.ip()) {
            let source = if local.ip().is_unspecified() {
                *destination.ip()
            } else {
                *local.ip()
            };
            let datagram = Datagram {
                source: SocketAddrV4::new(source, local.port()),
                payload: payload.concat(),
            };
            match self.sockets.deliver(destination, datagram) {
                Some(woken) => wakers.extend(woken),
                None => self.dropped += 1,
            }
            return Ok(length);
        }
        let interface = match self.interface {
            Some(interface) if !local.ip().is_loopback() => interface,
            _ => return Err(Error::Unreachable),
        };
        if PAYLOAD_OFFSET + length > MTU {
            return Err(Error::MessageTooLong);
        }
        let destination_address = address(*destination.ip());
        let broadcast = interface.is_broadcast(destination_address);
        let next_hop = if broadcast || interface.address.contains(destination_address) {
            destination_address
        } else if dont_route {
            return Err(Error::Unreachable);
        } else {
            interface.gateway.ok_or(Error::Unreachable)?
        };
        let source = SocketAddrV4::new(
            if local.ip().is_unspecified() {
                ip(interface.address.address)
            } else {
                *local.ip()
            },
            local.port(),
        );
        let mac = if broadcast {
            Some(MacAddress::BROADCAST)
        } else {
            self.neighbors.lookup(next_hop)
        };
        match mac {
            Some(mac) => {
                let sent = sink.send(|frame| {
                    ethernet::Header {
                        destination: mac,
                        source: interface.mac,
                        kind: ethernet::TYPE_IPV4,
                    }
                    .write(frame);
                    Some(
                        ethernet::HEADER_LENGTH
                            + write_udp_packet(
                                &mut frame[ethernet::HEADER_LENGTH..],
                                source,
                                destination,
                                payload,
                            ),
                    )
                });
                // Nothing was sent: the sender may wait for the queue to drain and try again.
                if !sent {
                    return Err(Error::QueueFull);
                }
            }
            None => {
                let mut packet = vec![0; PAYLOAD_OFFSET + length];
                write_udp_packet(&mut packet, source, destination, payload);
                let Resolution::Pending { request, dropped } =
                    self.neighbors.resolve(next_hop, packet, now)
                else {
                    unreachable!("the neighbor's lookup above found no link address")
                };
                self.dropped += dropped as u64;
                if request {
                    Self::request(&interface, next_hop, sink);
                }
            }
        }
        Ok(length)
    }

    /// Broadcast an ARP request for `target`.
    fn request(interface: &Interface, target: Address, sink: &mut impl FrameSink) {
        sink.send(|frame| {
            ethernet::Header {
                destination: MacAddress::BROADCAST,
                source: interface.mac,
                kind: ethernet::TYPE_ARP,
            }
            .write(frame);
            arp::Packet::request(interface.mac, interface.address.address, target)
                .write(&mut frame[ethernet::HEADER_LENGTH..]);
            Some(ethernet::HEADER_LENGTH + arp::LENGTH)
        });
    }

    /// Handle a frame received at `now`: answer ARP and pings, learn neighbors, and queue UDP datagrams, adding their readers' wakers to `wakers`.
    pub fn receive(
        &mut self,
        frame: &[u8],
        now: u64,
        sink: &mut impl FrameSink,
        wakers: &mut Vec<Waker>,
    ) {
        let (Some(interface), Some(header)) = (self.interface, ethernet::Header::parse(frame))
        else {
            return;
        };
        if header.destination != interface.mac && header.destination != MacAddress::BROADCAST {
            return;
        }
        let payload = &frame[ethernet::HEADER_LENGTH..];
        match header.kind {
            ethernet::TYPE_ARP => self.receive_arp(&interface, payload, now, sink),
            ethernet::TYPE_IPV4 => {
                self.receive_ipv4(&interface, header.source, payload, sink, wakers)
            }
            _ => {}
        }
    }

    fn receive_arp(
        &mut self,
        interface: &Interface,
        packet: &[u8],
        now: u64,
        sink: &mut impl FrameSink,
    ) {
        let Some(packet) = arp::Packet::parse(packet) else {
            return;
        };
        let for_us = packet.target_address == interface.address.address;
        // RFC 826's merge rule: refresh a neighbor already in the table, including one being resolved, and add one only from ARP addressed to this host, a request or an unsolicited reply. Either way, the sender must be a possible neighbor.
        let known = self.neighbors.contains(packet.sender_address);
        // A group or all-zero link address, or this host's own, cannot be a neighbor's.
        let plausible_mac = packet.sender_mac.is_unicast() && packet.sender_mac != interface.mac;
        if (known || for_us) && plausible_mac && interface.could_be_neighbor(packet.sender_address)
        {
            let (held, evicted) =
                self.neighbors
                    .learn(packet.sender_address, packet.sender_mac, now);
            self.dropped += evicted as u64;
            for held in held {
                let sent = sink.send(|frame| {
                    ethernet::Header {
                        destination: packet.sender_mac,
                        source: interface.mac,
                        kind: ethernet::TYPE_IPV4,
                    }
                    .write(frame);
                    frame[ethernet::HEADER_LENGTH..ethernet::HEADER_LENGTH + held.len()]
                        .copy_from_slice(&held);
                    Some(ethernet::HEADER_LENGTH + held.len())
                });
                if !sent {
                    self.dropped += 1;
                }
            }
        }
        if for_us && plausible_mac && packet.is_request() {
            sink.send(|frame| {
                ethernet::Header {
                    destination: packet.sender_mac,
                    source: interface.mac,
                    kind: ethernet::TYPE_ARP,
                }
                .write(frame);
                packet
                    .reply(interface.mac, interface.address.address)
                    .write(&mut frame[ethernet::HEADER_LENGTH..]);
                Some(ethernet::HEADER_LENGTH + arp::LENGTH)
            });
        }
    }

    fn receive_ipv4(
        &mut self,
        interface: &Interface,
        source_mac: MacAddress,
        packet: &[u8],
        sink: &mut impl FrameSink,
        wakers: &mut Vec<Waker>,
    ) {
        let Some(header) = ipv4::Header::parse(packet) else {
            return;
        };
        let broadcast = interface.is_broadcast(header.destination);
        if header.destination != interface.address.address && !broadcast {
            return;
        }
        // An impossible source: a loopback, multicast or broadcast address, or this host's own.
        if !header.source.is_routable()
            || header.source == interface.address.address
            || interface.is_broadcast(header.source)
        {
            self.dropped += 1;
            return;
        }
        let payload = &packet[header.header_length..header.total_length];
        match header.protocol {
            ipv4::PROTOCOL_ICMP if !broadcast => {
                sink.send(|frame| {
                    let start = ethernet::HEADER_LENGTH + ipv4::MINIMUM_HEADER_LENGTH;
                    let length = icmp::echo_reply(payload, &mut frame[start..])?;
                    ipv4::Header::write(
                        &mut frame[ethernet::HEADER_LENGTH..],
                        ipv4::PROTOCOL_ICMP,
                        interface.address.address,
                        header.source,
                        length,
                    );
                    ethernet::Header {
                        destination: source_mac,
                        source: interface.mac,
                        kind: ethernet::TYPE_IPV4,
                    }
                    .write(frame);
                    Some(start + length)
                });
            }
            ipv4::PROTOCOL_UDP => {
                let Some((udp, data)) =
                    udp::Header::parse(header.source, header.destination, payload)
                else {
                    return;
                };
                let datagram = Datagram {
                    source: SocketAddrV4::new(ip(header.source), udp.source_port),
                    payload: data.to_vec(),
                };
                match self.sockets.deliver(
                    SocketAddrV4::new(ip(header.destination), udp.destination_port),
                    datagram,
                ) {
                    Some(woken) => wakers.extend(woken),
                    None => self.dropped += 1,
                }
            }
            _ => {}
        }
    }

    /// Do the timed work due at `now`: ask again for neighbors that have not answered, and forget those that never did or have not been heard from.
    pub fn poll(&mut self, now: u64, sink: &mut impl FrameSink) {
        let Some(interface) = self.interface else {
            return;
        };
        let expiry = self.neighbors.expire(now);
        self.dropped += expiry.dropped as u64;
        for target in expiry.retry {
            Self::request(&interface, target, sink);
        }
    }

    /// The neighbor table, to inspect.
    pub fn neighbors(&self) -> &Neighbors {
        &self.neighbors
    }

    /// When `poll` next has work.
    pub fn next_deadline(&self) -> Option<u64> {
        self.neighbors.next_deadline()
    }
}

#[cfg(test)]
mod tests;
