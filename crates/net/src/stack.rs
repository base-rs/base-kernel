// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! One host's IPv4 and IPv6 stack: an optional Ethernet interface, loopback, the neighbor tables, and the UDP and TCP sockets.
//!
//! The stack does no I/O of its own. Received frames are given to `receive`; frames to transmit are written through a `FrameSink`; time is passed in as monotonic nanoseconds, with `next_deadline` saying when `poll` next has work. Readers' wakers are collected for the caller to wake once it has released the stack, with TCP's, and the owned output TCP has finished with, taken by `take_effects`.
//!
//! TCP segments between this host's own addresses are delivered before the operation that sent them returns, without IPv4 headers or checksums.
//!
//! A host may run one stack per CPU, each a shard with its own device queue (`set_shard`): `steer` says which shard should handle each received frame, so that each connection is handled by the shard that has it, every shard learns its neighbors, and UDP goes to the first shard, which holds every UDP socket.
//!
//! Frames from the network are not trusted: packets claiming an impossible source, such as a loopback address or this host's own, are dropped (RFC 1122, section 3.2.1.3), and ARP adds a neighbor only from ARP addressed to this host, by a sender that could be a neighbor, at a unicast link address not this host's; otherwise it only refreshes neighbors already in the table (RFC 826).

use crate::dhcp;
use crate::error::Error;
use crate::ethernet::{self, MacAddress};
use crate::ipv4::{self, Address, Cidr};
use crate::neighbors::{Neighbors, Resolution};
use crate::tcp::{self, Owner, TcpSockets};
use crate::udp_sockets::{Datagram, SocketId, UdpSockets};
use crate::{Interface, arp, icmp, slaac, udp};
use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;
use core::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4};
use core::task::Waker;

/// The largest IPv4 packet an interface sends without fragmenting.
pub const MTU: usize = 1500;
/// The largest frame the stack writes: the buffer a `FrameSink` must offer.
pub const FRAME_LIMIT: usize = ethernet::HEADER_LENGTH + MTU;
/// The largest UDP payload, over loopback, where no MTU applies.
pub const DATAGRAM_LIMIT: usize = 65_535 - ipv4::MINIMUM_HEADER_LENGTH - udp::HEADER_LENGTH;

/// The largest TCP segment over the interface.
pub const SEGMENT_LIMIT: usize = MTU - ipv4::MINIMUM_HEADER_LENGTH - tcp::header::HEADER_LENGTH;
/// The largest TCP segment between this host's own addresses: the largest IPv4 packet's.
pub const LOOPBACK_SEGMENT_LIMIT: usize =
    65_535 - ipv4::MINIMUM_HEADER_LENGTH - tcp::header::HEADER_LENGTH;

const UDP_OFFSET: usize = ipv4::MINIMUM_HEADER_LENGTH;
const PAYLOAD_OFFSET: usize = UDP_OFFSET + udp::HEADER_LENGTH;

/// Where the stack's frames go: a device's transmit queue.
pub trait FrameSink {
    /// Transmit the frame that `write` writes into the buffer it is given, of at least `FRAME_LIMIT` bytes, returning its length; `write` returning `None` sends nothing. Returns `false` if the frame was dropped for want of a buffer.
    fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool;

    /// Transmit a frame as `send` does, whose TCP or UDP segment starts `start` bytes in and runs to the frame's end, and whose checksum goes `offset` bytes into the segment, where `write` leaves the sum of its pseudo-header. A device that computes checksums is asked to complete it; by default, it is completed here.
    fn send_checksummed(
        &mut self,
        start: usize,
        offset: usize,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        self.send(|frame| {
            let length = write(frame)?;
            crate::checksum::complete(&mut frame[..length], start, offset);
            Some(length)
        })
    }

    /// Transmit a frame as `send_checksummed` does, whose TCP segment the device cuts as `segmentation` says, each piece with its checksum completed. `write` is given room for up to the burst passed to `Stack::set_segmentation`, and only a sink that can do this is given one there: the default panics.
    fn send_segmented(
        &mut self,
        segmentation: Segmentation,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        let _ = (segmentation, write);
        unimplemented!("segmentation was not set up for this sink");
    }
}

/// How a device is to cut a TCP segment larger than the connection's segment size into segments of that size (TCP segmentation offload; see `FrameSink::send_segmented`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segmentation {
    /// Where the TCP segment starts in the frame, and where its checksum is within it, as for `FrameSink::send_checksummed`.
    pub start: usize,
    pub offset: usize,
    /// The length of the Ethernet, IPv4 and TCP headers that every segment repeats.
    pub headers: usize,
    /// The payload of each segment but the last.
    pub size: usize,
}

/// An IPv4 packet waiting for its next hop's link address, and how the device is to cut it if it is a TCP burst, whose checksum is then partial as for `send_segmented`.
#[derive(Debug)]
pub struct Held {
    packet: Vec<u8>,
    segmentation: Option<Segmentation>,
}

/// Where a TCP or UDP segment starts in a frame the stack sends.
const SEGMENT_START: usize = ethernet::HEADER_LENGTH + ipv4::MINIMUM_HEADER_LENGTH;

#[derive(Debug, Default)]
pub struct Stack {
    interface: Option<Interface>,
    neighbors: Neighbors<Held>,
    sockets: UdpSockets,
    tcp: TcpSockets,
    /// TCP segments between this host's addresses, from source to destination, waiting to be delivered.
    loopback: VecDeque<(SocketAddrV4, SocketAddrV4, tcp::Header, Vec<u8>)>,
    /// The DHCP client that configures the interface, if it is configured so, and the change it last made, for `take_lease_change`.
    dhcp: Option<dhcp::Client>,
    lease_change: Option<Option<dhcp::Lease>>,
    /// The interface's IPv6 configuration, and its neighbors found by neighbor discovery.
    ipv6: slaac::Configuration,
    neighbors6: Neighbors<Held, Ipv6Addr>,
    /// The client autoconfiguring IPv6 on the interface, in the shard that does, and the change it last made, for `take_ipv6_change`.
    slaac: Option<slaac::Client>,
    ipv6_change: Option<slaac::Configuration>,
    /// Datagrams and packets dropped: no receiving socket or a full queue, no transmit buffer, an unresolved or evicted neighbor, or an impossible source address.
    pub dropped: u64,
    /// This stack's place among the host's shards: its index, and how many there are (none counts as one).
    shard: usize,
    shards: usize,
}

/// Which shard should handle a received frame, as `Stack::steer` decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Steering {
    /// This one: TCP for its connections and listeners, ICMP, and anything it will drop.
    Here,
    /// ARP, and IPv6 neighbor discovery: this one, and then every other shard learns from it (`Stack::learn`), so that each knows its neighbors, and the shard autoconfiguring IPv6 hears its routers.
    Everywhere,
    /// The shard with this index: UDP goes to the first.
    Shard(usize),
    /// TCP for a connection this shard does not have: the shard that has it, looking first in `first`, the shard of the connection's local port (see `Stack::set_shard`), or else this one, which answers it as a segment for no connection.
    Connection {
        local: SocketAddrV4,
        remote: SocketAddrV4,
        first: usize,
    },
}

fn address(ip: Ipv4Addr) -> Address {
    Address(ip.octets())
}

fn ip(address: Address) -> Ipv4Addr {
    Ipv4Addr::from(address.0)
}

/// Write the IPv4 packet carrying a UDP datagram of `payload` into `packet`, returning its length. `packet` holds at least that many bytes. If `partial`, the checksum is left for the sink to complete (see `FrameSink::send_checksummed`).
fn write_udp_packet(
    packet: &mut [u8],
    source: SocketAddrV4,
    destination: SocketAddrV4,
    payload: &[&[u8]],
    partial: bool,
) -> usize {
    let mut end = PAYLOAD_OFFSET;
    for piece in payload {
        packet[end..end + piece.len()].copy_from_slice(piece);
        end += piece.len();
    }
    let (source_address, destination_address) = (address(*source.ip()), address(*destination.ip()));
    let header = udp::Header {
        source_port: source.port(),
        destination_port: destination.port(),
    };
    let segment = &mut packet[UDP_OFFSET..end];
    if partial {
        header.write_partial(segment, (*source.ip()).into(), (*destination.ip()).into());
    } else {
        header.write(segment, (*source.ip()).into(), (*destination.ip()).into());
    }
    ipv4::Header::write(
        packet,
        ipv4::PROTOCOL_UDP,
        source_address,
        destination_address,
        end - UDP_OFFSET,
    );
    end
}

/// Where the stack sends packets: the device, through the neighbor table, or itself.
struct Router<'a, S: FrameSink> {
    interface: Option<Interface>,
    neighbors: &'a mut Neighbors<Held>,
    dropped: &'a mut u64,
    loopback: &'a mut VecDeque<(SocketAddrV4, SocketAddrV4, tcp::Header, Vec<u8>)>,
    sink: &'a mut S,
    now: u64,
}

impl<S: FrameSink> Router<'_, S> {
    /// Send a TCP segment from `local` to `remote`. Returns `false` if the device had no room, so that the connection may try again; segments that cannot be routed, or wait for a neighbor that never answers, are dropped, and retransmitted later.
    fn send_tcp(
        &mut self,
        local: SocketAddrV4,
        remote: SocketAddrV4,
        header: &tcp::Header,
        payload: &[&[u8]],
        segment_size: usize,
    ) -> bool {
        let interface = match self.interface {
            _ if is_local(self.interface, *remote.ip()) => {
                self.loopback
                    .push_back((local, remote, *header, payload.concat()));
                return true;
            }
            Some(interface) => interface,
            None => unreachable!("without an interface, connections only reach this host"),
        };
        let destination = address(*remote.ip());
        let next_hop = match interface.gateway {
            _ if interface.address.contains(destination) => destination,
            Some(gateway) => gateway,
            None => {
                *self.dropped += 1;
                return true;
            }
        };
        let segment_length =
            header.length() + payload.iter().map(|piece| piece.len()).sum::<usize>();
        let length = ipv4::MINIMUM_HEADER_LENGTH + segment_length;
        let source = address(*local.ip());
        // A segment held for a neighbor is sent later as it is, so with its checksum; one sent now leaves the checksum to the sink.
        let write = |packet: &mut [u8], partial: bool| {
            ipv4::Header::write(
                packet,
                ipv4::PROTOCOL_TCP,
                source,
                destination,
                segment_length,
            );
            let segment = &mut packet[ipv4::MINIMUM_HEADER_LENGTH..];
            let (source, destination) = (ip(source).into(), ip(destination).into());
            if partial {
                header.write_partial(segment, source, destination, segment_length);
            } else {
                header.write(segment, source, destination, payload);
            }
            let mut offset = header.length();
            for piece in payload {
                segment[offset..offset + piece.len()].copy_from_slice(piece);
                offset += piece.len();
            }
        };
        // A payload longer than the connection's segments is a burst, for the device to cut.
        let segmented = segment_length - header.length() > segment_size;
        let segmentation = segmented.then_some(Segmentation {
            start: SEGMENT_START,
            offset: tcp::header::CHECKSUM_OFFSET,
            headers: SEGMENT_START + header.length(),
            size: segment_size,
        });
        match self.neighbors.lookup(next_hop) {
            Some(mac) => {
                let frame = |frame: &mut [u8]| {
                    ethernet::Header {
                        destination: mac,
                        source: interface.mac,
                        kind: ethernet::TYPE_IPV4,
                    }
                    .write(frame);
                    write(&mut frame[ethernet::HEADER_LENGTH..], true);
                    Some(ethernet::HEADER_LENGTH + length)
                };
                match segmentation {
                    Some(segmentation) => self.sink.send_segmented(segmentation, frame),
                    None => self.sink.send_checksummed(
                        SEGMENT_START,
                        tcp::header::CHECKSUM_OFFSET,
                        frame,
                    ),
                }
            }
            None => {
                // A burst is held whole, for the device to cut and checksum when the neighbor answers. Up to `PENDING_LIMIT` of them per neighbor: held packets have no byte budget yet.
                let mut packet = vec![0; length];
                write(&mut packet, segmented);
                let held = Held {
                    packet,
                    segmentation,
                };
                let Resolution::Pending { request, dropped } =
                    self.neighbors.resolve(next_hop, held, self.now)
                else {
                    unreachable!("the neighbor's lookup above found no link address")
                };
                *self.dropped += dropped as u64;
                if request {
                    Stack::request(&interface, next_hop, self.sink);
                }
                true
            }
        }
    }
}

/// Send the packets `held` for a neighbor now found at `mac`, as frames of `kind`, returning how many were dropped for want of a buffer.
fn release(
    held: Vec<Held>,
    interface: &Interface,
    mac: MacAddress,
    kind: u16,
    sink: &mut impl FrameSink,
) -> u64 {
    let mut dropped = 0;
    for held in held {
        let write = |frame: &mut [u8]| {
            ethernet::Header {
                destination: mac,
                source: interface.mac,
                kind,
            }
            .write(frame);
            let length = ethernet::HEADER_LENGTH + held.packet.len();
            frame[ethernet::HEADER_LENGTH..length].copy_from_slice(&held.packet);
            Some(length)
        };
        let sent = match held.segmentation {
            Some(segmentation) => sink.send_segmented(segmentation, write),
            None => sink.send(write),
        };
        dropped += u64::from(!sent);
    }
    dropped
}

/// Whether `ip` is this host's: loopback, or the interface's address.
fn is_local(interface: Option<Interface>, ip: Ipv4Addr) -> bool {
    ip.is_loopback() || interface.is_some_and(|interface| address(ip) == interface.address.address)
}

/// How a TCP operation sends segments.
type TcpEmit<'a> =
    dyn FnMut(SocketAddrV4, SocketAddrV4, &tcp::Header, &[&[u8]], usize) -> bool + 'a;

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
        is_local(self.interface, ip)
    }

    /// Make this stack shard `index` of `count`, one per device queue, which share the host's addresses and ports. TCP chooses ephemeral ports only among those whose remainder divided by `count` is `index`; its caller binds sockets to port `p` only in shard `p % count`, and makes every shard listen where one does, so that the shards' ports never conflict, and each connection a shard starts uses a local port that names it. UDP sockets belong to shard 0.
    pub fn set_shard(&mut self, index: usize, count: usize) {
        assert!(
            index < count && count <= usize::from(u16::MAX),
            "shard {index} of {count}"
        );
        self.shard = index;
        self.shards = count;
        self.tcp.set_partition(index as u16, count as u16);
    }

    /// Which shard should handle `frame`, as received by this one: decided from its headers alone, verifying no checksum but the IPv4 header's, so that frames are verified once, by the shard that handles them.
    ///
    /// A SYN opening a connection is handled by the shard that receives it, if that shard listens, without asking the others whether they have the connection already: so a device must deliver each flow's segments to one queue, until it transmits on another, as a tap device does. One that spread a flow over queues could make two shards answer it.
    pub fn steer(&self, frame: &[u8]) -> Steering {
        let shards = self.shards.max(1);
        if shards == 1 {
            return Steering::Here;
        }
        let Some(header) = ethernet::Header::parse(frame) else {
            return Steering::Here;
        };
        let packet = &frame[ethernet::HEADER_LENGTH..];
        match header.kind {
            ethernet::TYPE_ARP => Steering::Everywhere,
            ethernet::TYPE_IPV6 if ipv6::is_discovery(packet) => Steering::Everywhere,
            ethernet::TYPE_IPV4 => {
                let Some(header) = ipv4::Header::parse(packet) else {
                    return Steering::Here;
                };
                match header.protocol {
                    ipv4::PROTOCOL_UDP if self.shard != 0 => Steering::Shard(0),
                    ipv4::PROTOCOL_TCP => {
                        let Some(segment) = packet[header.header_length..header.total_length]
                            .first_chunk::<{ tcp::header::HEADER_LENGTH }>()
                        else {
                            return Steering::Here;
                        };
                        let port = |offset: usize| {
                            u16::from_be_bytes([segment[offset], segment[offset + 1]])
                        };
                        let local = SocketAddrV4::new(ip(header.destination), port(2));
                        let remote = SocketAddrV4::new(ip(header.source), port(0));
                        let flags = tcp::header::Flags(segment[13]);
                        let opening = flags.contains(tcp::header::Flags::SYN)
                            && !flags.contains(tcp::header::Flags::ACK);
                        if self.tcp.has_connection(local, remote)
                            || (opening && self.tcp.listens(local))
                        {
                            Steering::Here
                        } else {
                            Steering::Connection {
                                local,
                                remote,
                                first: usize::from(local.port()) % shards,
                            }
                        }
                    }
                    _ => Steering::Here,
                }
            }
            _ => Steering::Here,
        }
    }

    /// Whether this stack has a TCP connection between `local` and `remote`, to decide where a frame that `steer` could not place goes.
    pub fn has_tcp_connection(&self, local: SocketAddrV4, remote: SocketAddrV4) -> bool {
        self.tcp.has_connection(local, remote)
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
        let mut wakers = self.sockets.take_all_waiters();
        wakers.append(&mut self.tcp.take_all_waiters());
        wakers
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
        let source = SocketAddrV4::new(
            if local.ip().is_unspecified() {
                ip(interface.address.address)
            } else {
                *local.ip()
            },
            local.port(),
        );
        self.send_datagram(
            &interface,
            source,
            destination,
            payload,
            dont_route,
            now,
            sink,
        )?;
        Ok(length)
    }

    /// Send a datagram of `payload`, which fits the interface's MTU, from `source` to `destination` over the interface: broadcast, or to its next hop, held for the neighbor if its link address is not yet known.
    #[allow(clippy::too_many_arguments)]
    fn send_datagram(
        &mut self,
        interface: &Interface,
        source: SocketAddrV4,
        destination: SocketAddrV4,
        payload: &[&[u8]],
        dont_route: bool,
        now: u64,
        sink: &mut impl FrameSink,
    ) -> Result<(), Error> {
        let length: usize = payload.iter().map(|piece| piece.len()).sum();
        let destination_address = address(*destination.ip());
        let broadcast = interface.is_broadcast(destination_address);
        let next_hop = if broadcast || interface.address.contains(destination_address) {
            destination_address
        } else if dont_route {
            return Err(Error::Unreachable);
        } else {
            interface.gateway.ok_or(Error::Unreachable)?
        };
        let mac = if broadcast {
            Some(MacAddress::BROADCAST)
        } else {
            self.neighbors.lookup(next_hop)
        };
        match mac {
            Some(mac) => {
                let sent = sink.send_checksummed(SEGMENT_START, udp::CHECKSUM_OFFSET, |frame| {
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
                                true,
                            ),
                    )
                });
                // Nothing was sent: the sender may wait for the queue to drain and try again.
                if !sent {
                    return Err(Error::QueueFull);
                }
            }
            None => {
                // Held until the neighbor answers, and then sent as it is, so with its checksum.
                let mut packet = vec![0; PAYLOAD_OFFSET + length];
                write_udp_packet(&mut packet, source, destination, payload, false);
                let held = Held {
                    packet,
                    segmentation: None,
                };
                let Resolution::Pending { request, dropped } =
                    self.neighbors.resolve(next_hop, held, now)
                else {
                    unreachable!("the neighbor's lookup above found no link address")
                };
                self.dropped += dropped as u64;
                if request {
                    Self::request(interface, next_hop, sink);
                }
            }
        }
        Ok(())
    }

    // DHCP.

    /// Configure the interface by DHCP from `now`: it has no address until a server grants one, and its address and router follow the lease from then on. `seed`, a random number, makes the client's transactions unpredictable. Other stacks for the same interface, as shards, take the changes through `take_lease_change` and `configure`.
    pub fn start_dhcp(&mut self, seed: u64, now: u64) {
        let interface = self
            .interface
            .as_mut()
            .expect("DHCP configures an interface");
        interface.address = Cidr::UNSPECIFIED;
        interface.gateway = None;
        self.dhcp = Some(dhcp::Client::new(interface.mac, seed, now));
    }

    /// The change DHCP last made to the interface, since the last call: a lease to use, or `None` when it lost one.
    pub fn take_lease_change(&mut self) -> Option<Option<dhcp::Lease>> {
        self.lease_change.take()
    }

    /// Use a lease's address and router for the interface, or, without one, no address.
    pub fn configure(&mut self, lease: Option<&dhcp::Lease>) {
        let interface = self
            .interface
            .as_mut()
            .expect("leases configure an interface");
        (interface.address, interface.gateway) = match lease {
            Some(lease) => (lease.address, lease.router),
            None => (Cidr::UNSPECIFIED, None),
        };
    }

    fn take_dhcp_event(&mut self, event: Option<dhcp::Event>) {
        let lease = match event {
            Some(dhcp::Event::Configured(lease)) => Some(lease),
            Some(dhcp::Event::Lost) => None,
            None => return,
        };
        self.configure(lease.as_ref());
        self.lease_change = Some(lease);
    }

    /// Send what the DHCP client has to send at `now`.
    fn transmit_dhcp(&mut self, now: u64, sink: &mut impl FrameSink) {
        let (Some(client), Some(interface)) = (&mut self.dhcp, self.interface) else {
            return;
        };
        let Some(transmission) = client.transmission(now) else {
            return;
        };
        let source = SocketAddrV4::new(ip(transmission.source), dhcp::CLIENT_PORT);
        let destination = SocketAddrV4::new(ip(transmission.destination), dhcp::SERVER_PORT);
        // A message lost for want of a buffer or a route is sent again on the client's schedule.
        let _ = self.send_datagram(
            &interface,
            source,
            destination,
            &[&transmission.payload],
            false,
            now,
            sink,
        );
    }

    // TCP.

    /// Run a TCP operation that may send segments, then deliver those sent to this host.
    fn tcp<T>(
        &mut self,
        now: u64,
        sink: &mut impl FrameSink,
        operation: impl FnOnce(&mut TcpSockets, &mut TcpEmit<'_>) -> T,
    ) -> T {
        let result = {
            let mut router = Router {
                interface: self.interface,
                neighbors: &mut self.neighbors,
                dropped: &mut self.dropped,
                loopback: &mut self.loopback,
                sink: &mut *sink,
                now,
            };
            operation(
                &mut self.tcp,
                &mut |local, remote, header, payload, size| {
                    router.send_tcp(local, remote, header, payload, size)
                },
            )
        };
        while let Some((source, destination, header, payload)) = self.loopback.pop_front() {
            let mut router = Router {
                interface: self.interface,
                neighbors: &mut self.neighbors,
                dropped: &mut self.dropped,
                loopback: &mut self.loopback,
                sink: &mut *sink,
                now,
            };
            self.tcp.receive(
                destination,
                source,
                &header,
                &payload,
                LOOPBACK_SEGMENT_LIMIT,
                now,
                &mut |local, remote, header, payload, size| {
                    router.send_tcp(local, remote, header, payload, size)
                },
            );
        }
        result
    }

    /// Let TCP connections over the interface hand the sink segments of up to `burst` bytes, which it cuts into segments of each connection's size (`FrameSink::send_segmented`): for a device with TCP segmentation offload. Connections made from then on take it. At most what an IPv4 packet carries after the longest headers.
    pub fn set_segmentation(&mut self, burst: usize) {
        assert!(
            burst <= 65_535 - ipv4::MINIMUM_HEADER_LENGTH - tcp::header::HEADER_LIMIT,
            "a burst of {burst} bytes does not fit an IPv4 packet"
        );
        self.tcp.set_burst(burst);
    }

    /// Seed TCP's ephemeral ports and initial sequence numbers, with random numbers.
    pub fn seed_tcp(&mut self, seed: [u64; 3]) {
        self.tcp.seed(seed);
    }

    pub fn tcp_open(&mut self) -> tcp::SocketId {
        self.tcp.open()
    }

    /// Bind a TCP socket to one of this host's addresses, or the wildcard, choosing an ephemeral port for port zero.
    pub fn tcp_bind(
        &mut self,
        id: tcp::SocketId,
        local: SocketAddrV4,
    ) -> Result<SocketAddrV4, Error> {
        if !local.ip().is_unspecified() && !self.is_local(*local.ip()) {
            return Err(Error::AddressNotAvailable);
        }
        self.tcp.bind(id, local)
    }

    pub fn tcp_listen(&mut self, id: tcp::SocketId, backlog: usize) -> Result<(), Error> {
        self.tcp.listen(id, backlog)
    }

    pub fn tcp_accept(
        &mut self,
        id: tcp::SocketId,
    ) -> Result<(tcp::SocketId, SocketAddrV4), Error> {
        self.tcp.accept(id)
    }

    /// Start connecting a TCP socket to `remote`: from loopback to this host's addresses, including the unspecified one, as on Linux, and otherwise from the interface, directly or through its gateway.
    pub fn tcp_connect(
        &mut self,
        id: tcp::SocketId,
        remote: SocketAddrV4,
        now: u64,
        sink: &mut impl FrameSink,
    ) -> Result<(), Error> {
        if remote.port() == 0 {
            return Err(Error::InvalidDestination);
        }
        let remote = if remote.ip().is_unspecified() {
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, remote.port())
        } else {
            remote
        };
        let bound = self.tcp.local_address(id)?.map(|bound| *bound.ip());
        let (source, segment_limit) = if self.is_local(*remote.ip()) {
            (
                if remote.ip().is_loopback() {
                    Ipv4Addr::LOCALHOST
                } else {
                    *remote.ip()
                },
                LOOPBACK_SEGMENT_LIMIT,
            )
        } else {
            match self.interface {
                Some(interface)
                    if !bound.is_some_and(|bound| bound.is_loopback())
                        && (interface.address.contains(address(*remote.ip()))
                            || interface.gateway.is_some()) =>
                {
                    (ip(interface.address.address), SEGMENT_LIMIT)
                }
                _ => return Err(Error::Unreachable),
            }
        };
        self.tcp(now, sink, |tcp, emit| {
            tcp.connect(id, remote, source, segment_limit, now, emit)
        })
    }

    pub fn tcp_connected(&self, id: tcp::SocketId) -> Result<bool, Error> {
        self.tcp.connected(id)
    }

    pub fn tcp_local_address(&self, id: tcp::SocketId) -> Result<Option<SocketAddrV4>, Error> {
        self.tcp.local_address(id)
    }

    pub fn tcp_peer_address(&self, id: tcp::SocketId) -> Result<SocketAddrV4, Error> {
        self.tcp.peer_address(id)
    }

    /// Read from a TCP connection into `buffers` in turn, consuming the data unless `peek`.
    pub fn tcp_read(
        &mut self,
        id: tcp::SocketId,
        buffers: &mut [&mut [u8]],
        peek: bool,
        now: u64,
        sink: &mut impl FrameSink,
    ) -> Result<usize, Error> {
        self.tcp(now, sink, |tcp, emit| {
            tcp.read(
                id,
                buffers.iter_mut().map(|buffer| &mut **buffer),
                peek,
                now,
                emit,
            )
        })
    }

    /// Write what fits of the concatenation of `pieces` to a TCP connection.
    pub fn tcp_write(
        &mut self,
        id: tcp::SocketId,
        pieces: &[&[u8]],
        now: u64,
        sink: &mut impl FrameSink,
    ) -> Result<usize, Error> {
        self.tcp(now, sink, |tcp, emit| {
            tcp.write(id, pieces.iter().copied(), now, emit)
        })
    }

    /// Hand owned output to a TCP connection, which sends it without further help.
    pub fn tcp_submit(
        &mut self,
        id: tcp::SocketId,
        owner: Owner,
        now: u64,
        sink: &mut impl FrameSink,
    ) -> Result<(), (Error, Owner)> {
        self.tcp(now, sink, |tcp, emit| tcp.submit(id, owner, now, emit))
    }

    pub fn tcp_flushed(&self, id: tcp::SocketId) -> Result<bool, Error> {
        self.tcp.flushed(id)
    }

    pub fn tcp_cancel_submissions(&mut self, id: tcp::SocketId) -> Result<(), Error> {
        self.tcp.cancel_submissions(id)
    }

    pub fn tcp_readable(&self, id: tcp::SocketId) -> Result<bool, Error> {
        self.tcp.readable(id)
    }

    pub fn tcp_shutdown(
        &mut self,
        id: tcp::SocketId,
        how: tcp::Shutdown,
        now: u64,
        sink: &mut impl FrameSink,
    ) -> Result<(), Error> {
        self.tcp(now, sink, |tcp, emit| tcp.shutdown(id, how, now, emit))
    }

    /// Set a TCP socket's options, and its connection's.
    pub fn tcp_set_settings(
        &mut self,
        id: tcp::SocketId,
        settings: tcp::Settings,
        now: u64,
        sink: &mut impl FrameSink,
    ) -> Result<(), Error> {
        self.tcp(now, sink, |tcp, emit| {
            tcp.set_settings(id, settings, now, emit)
        })
    }

    pub fn tcp_settings(&self, id: tcp::SocketId) -> Result<tcp::Settings, Error> {
        self.tcp.settings(id)
    }

    /// Close a TCP socket's handle; its connection finishes on its own.
    pub fn tcp_close(
        &mut self,
        id: tcp::SocketId,
        now: u64,
        sink: &mut impl FrameSink,
    ) -> Result<(), Error> {
        self.tcp(now, sink, |tcp, emit| tcp.close(id, now, emit))
    }

    pub fn tcp_wait_readable(&mut self, id: tcp::SocketId, waker: &Waker) -> Result<(), Error> {
        self.tcp.wait_readable(id, waker)
    }

    pub fn tcp_wait_writable(&mut self, id: tcp::SocketId, waker: &Waker) -> Result<(), Error> {
        self.tcp.wait_writable(id, waker)
    }

    pub fn tcp_forget_waiter(&mut self, id: tcp::SocketId, waker: &Waker) {
        self.tcp.forget_waiter(id, waker);
    }

    pub fn tcp_waiters(&self, id: tcp::SocketId) -> Result<usize, Error> {
        self.tcp.waiters(id)
    }

    /// Take the wakers of TCP operations that may now proceed, and the owners of output TCP has finished with, to wake and drop once the stack is released.
    pub fn take_effects(&mut self, wakers: &mut Vec<Waker>, released: &mut Vec<Owner>) {
        self.tcp.take_effects(wakers, released);
    }

    /// Whether a TCP connection waits for room on the device: call `retry_blocked` when it has some.
    pub fn is_blocked(&self) -> bool {
        self.tcp.is_blocked()
    }

    /// Transmit again for the TCP connections that found the device full.
    pub fn retry_blocked(&mut self, now: u64, sink: &mut impl FrameSink) {
        self.tcp(now, sink, |tcp, emit| tcp.retry_blocked(now, emit));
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
        self.receive_frame(frame, false, now, sink, wakers);
    }

    /// Handle a frame as `receive` does, whose TCP or UDP checksum a device has verified, or which has none to verify, coming from the device's host with the checksum left for its receiver's device to complete.
    pub fn receive_verified(
        &mut self,
        frame: &[u8],
        now: u64,
        sink: &mut impl FrameSink,
        wakers: &mut Vec<Waker>,
    ) {
        self.receive_frame(frame, true, now, sink, wakers);
    }

    fn receive_frame(
        &mut self,
        frame: &[u8],
        verified: bool,
        now: u64,
        sink: &mut impl FrameSink,
        wakers: &mut Vec<Waker>,
    ) {
        let (Some(interface), Some(header)) = (self.interface, ethernet::Header::parse(frame))
        else {
            return;
        };
        let payload = &frame[ethernet::HEADER_LENGTH..];
        if header.kind == ethernet::TYPE_IPV6 {
            // Multicast too: the groups are told apart by their IPv6 addresses.
            if header.destination == interface.mac
                || crate::ipv6::is_multicast_mac(header.destination)
            {
                self.receive_ipv6(&interface, header.source, payload, true, now, sink, wakers);
            }
            return;
        }
        if header.destination != interface.mac && header.destination != MacAddress::BROADCAST {
            return;
        }
        match header.kind {
            ethernet::TYPE_ARP => self.receive_arp(&interface, payload, now, sink, true),
            ethernet::TYPE_IPV4 => {
                let source = header.source;
                self.receive_ipv4(&interface, source, payload, verified, now, sink, wakers)
            }
            _ => {}
        }
    }

    /// Learn from an ARP or neighbor discovery frame that another shard received and handled (`Steering::Everywhere`): refresh or add its sender as `receive` would, send what waited for it, and take what routers advertise, but answer nothing. Other frames are ignored.
    pub fn learn(&mut self, frame: &[u8], now: u64, sink: &mut impl FrameSink) {
        let (Some(interface), Some(header)) = (self.interface, ethernet::Header::parse(frame))
        else {
            return;
        };
        if header.kind == ethernet::TYPE_IPV6
            && (header.destination == interface.mac
                || crate::ipv6::is_multicast_mac(header.destination))
        {
            let packet = &frame[ethernet::HEADER_LENGTH..];
            self.receive_ipv6(
                &interface,
                header.source,
                packet,
                false,
                now,
                sink,
                &mut Vec::new(),
            );
            return;
        }
        if header.kind == ethernet::TYPE_ARP
            && (header.destination == interface.mac || header.destination == MacAddress::BROADCAST)
        {
            self.receive_arp(
                &interface,
                &frame[ethernet::HEADER_LENGTH..],
                now,
                sink,
                false,
            );
        }
    }

    /// Handle an ARP packet, answering requests for this host's address if `answer`.
    fn receive_arp(
        &mut self,
        interface: &Interface,
        packet: &[u8],
        now: u64,
        sink: &mut impl FrameSink,
        answer: bool,
    ) {
        let Some(packet) = arp::Packet::parse(packet) else {
            return;
        };
        // An interface without an address yet answers for none.
        let for_us =
            packet.target_address == interface.address.address && interface.is_configured();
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
            self.dropped += release(
                held,
                interface,
                packet.sender_mac,
                ethernet::TYPE_IPV4,
                sink,
            );
        }
        if answer && for_us && plausible_mac && packet.is_request() {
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

    #[allow(clippy::too_many_arguments)]
    fn receive_ipv4(
        &mut self,
        interface: &Interface,
        source_mac: MacAddress,
        packet: &[u8],
        verified: bool,
        now: u64,
        sink: &mut impl FrameSink,
        wakers: &mut Vec<Waker>,
    ) {
        let Some(header) = ipv4::Header::parse(packet) else {
            return;
        };
        let broadcast = interface.is_broadcast(header.destination);
        // DHCP's replies, which an interface without an address takes whatever they are addressed to, having been sent to its link address or broadcast.
        if self.dhcp.is_some()
            && header.protocol == ipv4::PROTOCOL_UDP
            && (header.destination == interface.address.address
                || broadcast
                || !interface.is_configured())
        {
            let payload = &packet[header.header_length..header.total_length];
            if let Some((udp, data)) = (if verified {
                udp::Header::parse_verified(payload)
            } else {
                udp::Header::parse(
                    ip(header.source).into(),
                    ip(header.destination).into(),
                    payload,
                )
            }) && udp.destination_port == dhcp::CLIENT_PORT
            {
                let event = self
                    .dhcp
                    .as_mut()
                    .and_then(|client| client.receive(data, now));
                self.take_dhcp_event(event);
                self.transmit_dhcp(now, sink);
                return;
            }
        }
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
                let Some((udp, data)) = (if verified {
                    udp::Header::parse_verified(payload)
                } else {
                    udp::Header::parse(
                        ip(header.source).into(),
                        ip(header.destination).into(),
                        payload,
                    )
                }) else {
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
            ipv4::PROTOCOL_TCP if !broadcast => {
                let Some((segment, data)) = (if verified {
                    tcp::Header::parse_verified(payload)
                } else {
                    tcp::Header::parse(
                        ip(header.source).into(),
                        ip(header.destination).into(),
                        payload,
                    )
                }) else {
                    return;
                };
                let local = SocketAddrV4::new(ip(header.destination), segment.destination_port);
                let remote = SocketAddrV4::new(ip(header.source), segment.source_port);
                self.tcp(now, sink, |tcp, emit| {
                    tcp.receive(local, remote, &segment, data, SEGMENT_LIMIT, now, emit)
                });
            }
            _ => {}
        }
    }

    /// Do the timed work due at `now`: TCP's timers; DHCP's retransmissions and lease; IPv6 autoconfiguration's probes, solicitations and lifetimes; and ask again for neighbors that have not answered, and forget those that never did or have not been heard from.
    pub fn poll(&mut self, now: u64, sink: &mut impl FrameSink) {
        self.tcp(now, sink, |tcp, emit| tcp.poll(now, emit));
        let event = self.dhcp.as_mut().and_then(|client| client.poll(now));
        self.take_dhcp_event(event);
        self.transmit_dhcp(now, sink);
        let Some(interface) = self.interface else {
            return;
        };
        let expiry = self.neighbors.expire(now);
        self.dropped += expiry.dropped as u64;
        for target in expiry.retry {
            Self::request(&interface, target, sink);
        }
        self.poll_ipv6(&interface, now, sink);
    }

    /// The neighbor table, to inspect.
    pub fn neighbors(&self) -> &Neighbors<Held> {
        &self.neighbors
    }

    /// When `poll` next has work.
    pub fn next_deadline(&self) -> Option<u64> {
        [
            self.neighbors.next_deadline(),
            self.neighbors6.next_deadline(),
            self.slaac
                .as_ref()
                .map(slaac::Client::next_deadline)
                .filter(|&deadline| deadline < u64::MAX),
            self.tcp.next_deadline(),
            self.dhcp
                .as_ref()
                .map(dhcp::Client::next_deadline)
                .filter(|&deadline| deadline < u64::MAX),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

mod ipv6;

#[cfg(test)]
mod tests;
