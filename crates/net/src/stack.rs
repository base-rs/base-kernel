// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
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

use crate::error::Error;
use crate::ethernet::{self, MacAddress};
use crate::neighbors::Neighbors;
use crate::tcp::{self, Owner, TcpSockets};
use crate::udp_sockets::{Datagram, SocketId, UdpSockets};
use crate::{Interface, address, slaac, udp};
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::sync::atomic::AtomicU32;
use core::task::Waker;
#[cfg(feature = "ipv4")]
use ipv4::address;
use link::{Link, Outcome, Segment};

/// The largest IPv4 packet an interface sends without fragmenting.
pub const MTU: usize = 1500;
/// The largest frame the stack writes: the buffer a `FrameSink` must offer.
pub const FRAME_LIMIT: usize = ethernet::HEADER_LENGTH + MTU;
/// The largest UDP payload, over loopback, where no MTU applies.
pub const DATAGRAM_LIMIT: usize = 65_535 - crate::ipv4::MINIMUM_HEADER_LENGTH - udp::HEADER_LENGTH;

/// The largest TCP segment over the interface.
pub const SEGMENT_LIMIT: usize =
    MTU - crate::ipv4::MINIMUM_HEADER_LENGTH - tcp::header::HEADER_LENGTH;
/// The largest TCP segment between this host's own addresses: the largest IPv4 packet's.
pub const LOOPBACK_SEGMENT_LIMIT: usize =
    65_535 - crate::ipv4::MINIMUM_HEADER_LENGTH - tcp::header::HEADER_LENGTH;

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

    /// Transmit a frame of the `headers` bytes `write` writes, which it may be asked to more than once, Ethernet's, IP's and TCP's, and `payload`'s fragments after them, as `send_checksummed` does, its checksum partial, `offset` bytes into the TCP segment `start` bytes in; with `segmentation`, a burst, as `send_segmented` does. A device that transmits from memory, rather than copying, keeps the fragments' chunks until it is done; by default, they are copied after the headers (`send_gathered_copied`).
    fn send_gathered(
        &mut self,
        start: usize,
        offset: usize,
        segmentation: Option<Segmentation>,
        headers: usize,
        write: impl Fn(&mut [u8]),
        payload: &[tcp::send_queue::Fragment<'_>],
    ) -> bool {
        self.send_gathered_copied(start, offset, segmentation, headers, write, payload)
    }

    /// Transmit a frame as `send_gathered` does, copying its payload after its headers, as a device that cannot transmit from memory needs.
    fn send_gathered_copied(
        &mut self,
        start: usize,
        offset: usize,
        segmentation: Option<Segmentation>,
        headers: usize,
        write: impl Fn(&mut [u8]),
        payload: &[tcp::send_queue::Fragment<'_>],
    ) -> bool {
        let frame = |frame: &mut [u8]| {
            write(&mut frame[..headers]);
            let mut at = headers;
            for fragment in payload {
                frame[at..at + fragment.len()].copy_from_slice(fragment);
                at += fragment.len();
            }
            Some(at)
        };
        match segmentation {
            Some(segmentation) => self.send_segmented(segmentation, frame),
            None => self.send_checksummed(start, offset, frame),
        }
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
    /// The length of the Ethernet, IP and TCP headers that every segment repeats.
    pub headers: usize,
    /// The payload of each segment but the last.
    pub size: usize,
    /// Whether the segments go over IPv6, rather than IPv4.
    pub ipv6: bool,
}

/// An IP packet waiting for its next hop's link address, and how the device is to cut it if it is a TCP burst, whose checksum is then partial as for `send_segmented`.
#[derive(Debug)]
pub struct Held {
    packet: Vec<u8>,
    segmentation: Option<Segmentation>,
}

#[derive(Debug, Default)]
pub struct Stack {
    interface: Option<Interface>,
    #[cfg(feature = "ipv4")]
    neighbors: Neighbors<Held>,
    sockets: UdpSockets,
    tcp: TcpSockets,
    /// TCP segments between this host's addresses, from source to destination, waiting to be delivered.
    loopback: VecDeque<Looped>,
    /// The DHCP client that configures the interface, if it is configured so, and the change it last made, for `take_lease_change`.
    #[cfg(feature = "ipv4")]
    dhcp: Option<crate::dhcp::Client>,
    #[cfg(feature = "ipv4")]
    lease_change: Option<Option<crate::dhcp::Lease>>,
    /// The interface's IPv6 configuration, and its neighbors found by neighbor discovery.
    ipv6: slaac::Configuration,
    neighbors6: Neighbors<Held, Ipv6Addr>,
    /// The client autoconfiguring IPv6 on the interface, in the shard that does, and the change it last made, for `take_ipv6_change`.
    slaac: Option<slaac::Client>,
    ipv6_change: Option<slaac::Configuration>,
    /// The DHCPv6 client, in that shard, once routers say addresses or other configuration come from DHCPv6, and the seed it is to start with.
    dhcpv6: Option<crate::dhcpv6::Client>,
    dhcpv6_seed: u64,
    /// Datagrams and packets dropped: no receiving socket or a full queue, no transmit buffer, an unresolved or evicted neighbor, or an impossible source address.
    pub dropped: u64,
    /// This stack's place among the host's shards: its index, and how many there are (none counts as one).
    shard: usize,
    shards: usize,
    /// Whether IPv4, with ARP, or IPv6 is turned off on the interface (see `turn_off`).
    ipv4_off: bool,
    ipv6_off: bool,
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
        local: SocketAddr,
        remote: SocketAddr,
        first: usize,
    },
}

/// A TCP segment between this host's own addresses, from its source to its destination, waiting to be delivered.
type Looped = (SocketAddr, SocketAddr, tcp::Header, Vec<u8>);

/// Where the stack sends TCP segments: over the interface, or to itself.
struct Router<'a, S: FrameSink> {
    link: Option<Link<'a, S>>,
    loopback: &'a mut VecDeque<Looped>,
    local: Local<'a>,
}

impl<S: FrameSink> Router<'_, S> {
    /// Send a TCP segment from `local` to `remote`. Returns `false` if the device had no room, so that the connection may try again; segments that cannot be routed, or wait for a neighbor that never answers, are dropped, and retransmitted later.
    fn send_tcp(
        &mut self,
        local: SocketAddr,
        remote: SocketAddr,
        header: &tcp::Header,
        payload: &[tcp::send_queue::Fragment<'_>],
        segment_size: usize,
    ) -> bool {
        if self.local.has(remote.ip()) {
            self.loopback
                .push_back((local, remote, *header, payload.concat()));
            return true;
        }
        let link = self
            .link
            .as_mut()
            .expect("without an interface, connections only reach this host");
        let length = header.length() + payload.iter().map(|piece| piece.len()).sum::<usize>();
        // A payload longer than the connection's segments is a burst, for the device to cut.
        let segment = Segment {
            protocol: crate::ipv6::NEXT_TCP,
            length,
            checksum_offset: tcp::header::CHECKSUM_OFFSET,
            burst: (length - header.length() > segment_size).then_some(segment_size),
            header: header.length(),
        };
        let (source, destination) = (local.ip(), remote.ip());
        // The header alone, its checksum partial, for the device to complete, or whole, over the payload, which the link puts after it.
        let write = |bytes: &mut [u8], partial: bool| {
            if partial {
                header.write_partial(bytes, source, destination, length);
            } else {
                header.write(bytes, source, destination, payload);
            }
        };
        let sent = link.send(source, destination, &segment, false, write, payload);
        match sent {
            Outcome::Sent | Outcome::Held => true,
            Outcome::Full => false,
            Outcome::Unreachable => {
                *link.dropped += 1;
                true
            }
        }
    }
}

/// This host's addresses: loopback's, the interface's IPv4 address, and its IPv6 addresses.
#[derive(Clone, Copy)]
struct Local<'a> {
    #[cfg(feature = "ipv4")]
    interface: Option<&'a Interface>,
    ipv6: &'a slaac::Configuration,
}

impl Local<'_> {
    /// Whether `ip` is this host's.
    fn has(&self, ip: IpAddr) -> bool {
        match ip {
            #[cfg(feature = "ipv4")]
            IpAddr::V4(ip) => {
                ip.is_loopback()
                    || self
                        .interface
                        .is_some_and(|interface| address(ip) == interface.address.address)
            }
            // Without IPv4, none of its addresses is this host's.
            #[cfg(not(feature = "ipv4"))]
            IpAddr::V4(_) => false,
            IpAddr::V6(ip) => ip.is_loopback() || self.ipv6.has(ip),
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

/// The loopback address of `ip`'s family: `127.0.0.1` or `::1`.
fn loopback(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
        IpAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
    }
}

/// `ip`, or, for the unspecified address, which means this host as a destination on Linux, its family's loopback address.
fn here(ip: IpAddr) -> IpAddr {
    if ip.is_unspecified() {
        loopback(ip)
    } else {
        ip
    }
}

/// How a TCP operation sends segments.
type TcpEmit<'a> = dyn FnMut(SocketAddr, SocketAddr, &tcp::Header, &[tcp::send_queue::Fragment<'_>], usize) -> bool
    + 'a;

/// The UDP datagram `segment` from `source` to `destination`: its header and payload, its checksum verified unless a device has (`verified`).
fn parse_udp(
    source: IpAddr,
    destination: IpAddr,
    segment: &[u8],
    verified: bool,
) -> Option<(udp::Header, &[u8])> {
    if verified {
        udp::Header::parse_verified(segment)
    } else {
        udp::Header::parse(source, destination, segment)
    }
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

    /// Turn IPv4, with ARP, off on the interface if `ipv4`, and IPv6 if `ipv6`: their frames are dropped, by the shard that receives them, and nothing is sent to their addresses over the interface. Loopback keeps both, of the families built in.
    pub fn turn_off(&mut self, ipv4: bool, ipv6: bool) {
        self.ipv4_off = ipv4;
        self.ipv6_off = ipv6;
    }

    /// Whether the interface carries frames of `kind`: IPv4's and ARP's, and IPv6's, unless turned off.
    fn carries(&self, kind: u16) -> bool {
        match kind {
            ethernet::TYPE_ARP | ethernet::TYPE_IPV4 => !self.ipv4_off,
            ethernet::TYPE_IPV6 => !self.ipv6_off,
            _ => true,
        }
    }

    /// This host's addresses.
    fn local(&self) -> Local<'_> {
        Local {
            #[cfg(feature = "ipv4")]
            interface: self.interface.as_ref(),
            ipv6: &self.ipv6,
        }
    }

    /// Whether `ip` is this host's: loopback, or one of the interface's addresses.
    fn is_local(&self, ip: IpAddr) -> bool {
        self.local().has(ip)
    }

    /// The interface, its neighbors and its device, to send through: only once a route over the interface was found, so with an interface.
    fn link<'a, S: FrameSink>(&'a mut self, sink: &'a mut S, now: u64) -> Link<'a, S> {
        Link {
            interface: self
                .interface
                .as_ref()
                .expect("a route over the interface needs one"),
            ipv6: &self.ipv6,
            #[cfg(feature = "ipv4")]
            neighbors: &mut self.neighbors,
            neighbors6: &mut self.neighbors6,
            dropped: &mut self.dropped,
            sink,
            now,
        }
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

    /// Give each TCP connection to the shard that `key` maps its addresses to, whichever shard receives its packets.
    ///
    /// Every shard then knows a connection's owner without asking the others. Give all of them the same key, before any has connections, and listen on the same addresses in all of them: a shard that is not listening refuses the connections that map to it. A socket bound to another shard's port cannot connect.
    pub fn set_flow_key(&mut self, key: tcp::FlowKey) {
        self.tcp.set_flow_key(key);
    }

    /// Whether the stack has a socket, or a TCP connection that is still finishing after its socket was closed.
    pub fn has_sockets(&self) -> bool {
        !(self.sockets.is_empty() && self.tcp.is_empty())
    }

    /// Which shard should handle `frame`, as received by this one: decided from its headers alone, verifying no checksum but the IPv4 header's, so that frames are verified once, by the shard that handles them.
    ///
    /// A SYN opening a connection is handled by the shard that receives it, if that shard listens, without asking the others whether they have the connection already: so a device must deliver each flow's segments to one queue, until it transmits on another, as a tap device does. One that spread a flow over queues could make two shards answer it. With a flow key (`set_flow_key`), the key decides instead.
    pub fn steer(&self, frame: &[u8]) -> Steering {
        let shards = self.shards.max(1);
        if shards == 1 {
            return Steering::Here;
        }
        let Some(header) = ethernet::Header::parse(frame) else {
            return Steering::Here;
        };
        // A family turned off is dropped where it arrives, not copied to every shard.
        if !self.carries(header.kind) {
            return Steering::Here;
        }
        let packet = &frame[ethernet::HEADER_LENGTH..];
        // The packet's addresses, transport protocol and segment, of either family.
        let (source, destination, protocol, segment): (IpAddr, IpAddr, u8, &[u8]) =
            match header.kind {
                #[cfg(feature = "ipv4")]
                ethernet::TYPE_ARP => return Steering::Everywhere,
                #[cfg(feature = "ipv4")]
                ethernet::TYPE_IPV4 => match ipv4::transport(packet) {
                    Some(transport) => transport,
                    None => return Steering::Here,
                },
                ethernet::TYPE_IPV6 if ipv6::is_discovery(packet) => return Steering::Everywhere,
                ethernet::TYPE_IPV6 => {
                    let Some(header) = crate::ipv6::Header::parse(packet) else {
                        return Steering::Here;
                    };
                    (
                        header.source.into(),
                        header.destination.into(),
                        header.next,
                        header.payload(packet),
                    )
                }
                _ => return Steering::Here,
            };
        match protocol {
            crate::ipv4::PROTOCOL_UDP if self.shard != 0 => Steering::Shard(0),
            // Refusals, which concern UDP's sockets, all of which are the first shard's.
            #[cfg(feature = "ipv4")]
            crate::ipv4::PROTOCOL_ICMP
                if self.shard != 0 && segment.starts_with(&crate::icmp::PORT_UNREACHABLE) =>
            {
                Steering::Shard(0)
            }
            crate::ipv6::NEXT_ICMP
                if self.shard != 0 && segment.starts_with(&crate::icmpv6::PORT_UNREACHABLE) =>
            {
                Steering::Shard(0)
            }
            crate::ipv4::PROTOCOL_TCP => {
                let Some(segment) = segment.first_chunk::<{ tcp::header::HEADER_LENGTH }>() else {
                    return Steering::Here;
                };
                let port =
                    |offset: usize| u16::from_be_bytes([segment[offset], segment[offset + 1]]);
                let local = SocketAddr::new(destination, port(2));
                let remote = SocketAddr::new(source, port(0));
                let flags = tcp::header::Flags(segment[13]);
                let opening = flags.contains(tcp::header::Flags::SYN)
                    && !flags.contains(tcp::header::Flags::ACK);
                if self.tcp.has_connection(local, remote) {
                    Steering::Here
                } else if let Some(owner) = self.tcp.owner(local, remote) {
                    if owner == self.shard {
                        Steering::Here
                    } else {
                        Steering::Shard(owner)
                    }
                } else if opening && self.tcp.listens(local) {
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

    /// How many resets TCP has sent for segments for no connection: such as a connection's segments handed to a shard that lacks it.
    pub fn tcp_resets(&self) -> u64 {
        self.tcp.resets
    }

    /// Whether this stack has a TCP connection between `local` and `remote`, to decide where a frame that `steer` could not place goes.
    pub fn has_tcp_connection(&self, local: SocketAddr, remote: SocketAddr) -> bool {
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

    /// Bind a UDP socket to one of this host's addresses, or a wildcard, choosing an ephemeral port for port zero.
    pub fn bind_udp(&mut self, id: SocketId, local: SocketAddr) -> Result<SocketAddr, Error> {
        if !local.ip().is_unspecified() && !self.is_local(local.ip()) {
            return Err(Error::AddressNotAvailable);
        }
        self.sockets.bind(id, local)
    }

    pub fn local_address(&self, id: SocketId) -> Result<Option<SocketAddr>, Error> {
        self.sockets.local_address(id)
    }

    /// Connect a UDP socket to `peer`, binding it first, as `send_udp` would, if it is unbound: it then receives only `peer`'s datagrams, sends without a destination go there, and a refusal from `peer`'s closed port fails its next receive (`UdpSockets::refuse`). The unspecified address is taken to mean this host, as in `send_udp`. A socket bound to a wildcard takes the address `send_udp` would send to the peer from as its own, which `local_address` then reports, as Linux's `connect` does: the peer's, on this host, or else the route's (`route_source`), failing with `Unreachable` if no route reaches the peer.
    pub fn connect_udp(&mut self, id: SocketId, peer: SocketAddr) -> Result<(), Error> {
        if peer.port() == 0 {
            return Err(Error::InvalidDestination);
        }
        let peer = SocketAddr::new(here(peer.ip()), peer.port());
        let local = match self.sockets.binding(id)? {
            Some(local) => local,
            None => self
                .sockets
                .bind(id, SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0))?,
        };
        if !address::reaches(local.ip(), peer.ip()) {
            return Err(Error::Unreachable);
        }
        let source = if !local.ip().is_unspecified() {
            None
        } else if self.is_local(peer.ip()) {
            Some(peer.ip())
        } else {
            Some(self.route_source(peer.ip()).ok_or(Error::Unreachable)?)
        };
        self.sockets.connect(id, peer, source)
    }

    /// The peer a UDP socket is connected to, if any.
    pub fn udp_peer_address(&self, id: SocketId) -> Result<Option<SocketAddr>, Error> {
        self.sockets.peer_address(id)
    }

    /// Shut down a connected UDP socket's reads, writes or both (see `UdpSockets::shutdown`), returning the wakers of its readers when its reads are shut down.
    pub fn shutdown_udp(&mut self, id: SocketId, how: tcp::Shutdown) -> Result<Vec<Waker>, Error> {
        self.sockets.shutdown(id, how)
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

    /// Send `payload`, the concatenation of its pieces, as one datagram from the socket to `destination`, or else to the peer it is connected to (`DestinationRequired` if it is not), binding the socket to an ephemeral port on IPv6's wildcard, which reaches both families, first if it is unbound; `BrokenPipe` once its writes are shut down, and `AddressNotAvailable` if its own address, as bound or taken at connect, is no longer this host's. Destinations on this host, including the unspecified address of either family, are delivered at once, adding their readers' wakers to `wakers`; one that no socket receives refuses it, as its port is closed, which a sender connected there learns (`UdpSockets::refuse`), its readers' wakers added too. With `dont_route`, only destinations on the interface's link are reachable. Returns the payload's length; a datagram dropped on the way, for want of a receiver or with an unresolved neighbor, is counted in `dropped`. Fails with `QueueFull`, having sent nothing, when the device's transmit queue has no room.
    #[allow(clippy::too_many_arguments)]
    pub fn send_udp(
        &mut self,
        id: SocketId,
        destination: Option<SocketAddr>,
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
        let destination = match destination {
            Some(destination) => destination,
            None => self
                .sockets
                .peer_address(id)?
                .ok_or(Error::DestinationRequired)?,
        };
        if destination.port() == 0 {
            return Err(Error::InvalidDestination);
        }
        let destination = SocketAddr::new(here(destination.ip()), destination.port());
        let local = match self.sockets.sending_address(id)? {
            Some(local) => local,
            None => self
                .sockets
                .bind(id, SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0))?,
        };
        if !address::reaches(local.ip(), destination.ip()) {
            return Err(Error::Unreachable);
        }
        // An address the host no longer has, since a lease or autoconfiguration moved it, as Linux refuses with `EINVAL`.
        if !local.ip().is_unspecified() && !self.is_local(local.ip()) {
            return Err(Error::AddressNotAvailable);
        }
        if self.is_local(destination.ip()) {
            let source = if local.ip().is_unspecified() {
                destination.ip()
            } else {
                local.ip()
            };
            let source = SocketAddr::new(source, local.port());
            let datagram = Datagram {
                source,
                payload: payload.concat(),
            };
            match self.sockets.deliver(destination, datagram) {
                Some(woken) => wakers.extend(woken),
                None => {
                    self.dropped += 1;
                    // Where ICMP would say so, over loopback on Linux: the port is closed, rather than full or shut.
                    if !self.sockets.receives(destination, source) {
                        wakers.extend(self.sockets.refuse(source, destination));
                    }
                }
            }
            return Ok(length);
        }
        if local.ip().is_loopback() {
            return Err(Error::Unreachable);
        }
        let mtu = match destination {
            SocketAddr::V4(_) => self.ipv4_mtu(),
            SocketAddr::V6(_) => self.ipv6.mtu,
        };
        if link::header_length(destination.ip()) + udp::HEADER_LENGTH + length > mtu {
            return Err(Error::MessageTooLong);
        }
        let source = if local.ip().is_unspecified() {
            self.route_source(destination.ip())
                .ok_or(Error::Unreachable)?
        } else {
            local.ip()
        };
        self.send_datagram(
            SocketAddr::new(source, local.port()),
            destination,
            payload,
            dont_route,
            now,
            sink,
        )?;
        Ok(length)
    }

    /// Send a datagram of `payload`, which fits the interface's MTU, from `source` to `destination` over the interface: broadcast or multicast, or to its next hop, held for the neighbor if its link address is not yet known.
    fn send_datagram(
        &mut self,
        source: SocketAddr,
        destination: SocketAddr,
        payload: &[&[u8]],
        dont_route: bool,
        now: u64,
        sink: &mut impl FrameSink,
    ) -> Result<(), Error> {
        let length = udp::HEADER_LENGTH + payload.iter().map(|piece| piece.len()).sum::<usize>();
        let segment = Segment {
            protocol: crate::ipv6::NEXT_UDP,
            length,
            checksum_offset: udp::CHECKSUM_OFFSET,
            burst: None,
            header: udp::HEADER_LENGTH,
        };
        let header = udp::Header {
            source_port: source.port(),
            destination_port: destination.port(),
        };
        let (from, to) = (source.ip(), destination.ip());
        let mut link = self.link(sink, now);
        let sent = link.send(
            from,
            to,
            &segment,
            dont_route,
            |bytes, partial| {
                let mut end = udp::HEADER_LENGTH;
                for piece in payload {
                    bytes[end..end + piece.len()].copy_from_slice(piece);
                    end += piece.len();
                }
                if partial {
                    header.write_partial(bytes, from, to);
                } else {
                    header.write(bytes, from, to);
                }
            },
            &[],
        );
        match sent {
            Outcome::Sent | Outcome::Held => Ok(()),
            // Nothing was sent: the sender may wait for the queue to drain and try again.
            Outcome::Full => Err(Error::QueueFull),
            Outcome::Unreachable => Err(Error::Unreachable),
        }
    }

    // TCP.

    /// Run a TCP operation that may send segments, then deliver those sent to this host.
    fn tcp<T>(
        &mut self,
        now: u64,
        sink: &mut impl FrameSink,
        operation: impl FnOnce(&mut TcpSockets, &mut TcpEmit<'_>) -> T,
    ) -> T {
        // The router borrows the stack's fields that TCP's operation does not.
        macro_rules! router {
            () => {
                Router {
                    link: self.interface.as_ref().map(|interface| Link {
                        interface,
                        ipv6: &self.ipv6,
                        #[cfg(feature = "ipv4")]
                        neighbors: &mut self.neighbors,
                        neighbors6: &mut self.neighbors6,
                        dropped: &mut self.dropped,
                        sink: &mut *sink,
                        now,
                    }),
                    loopback: &mut self.loopback,
                    local: Local {
                        #[cfg(feature = "ipv4")]
                        interface: self.interface.as_ref(),
                        ipv6: &self.ipv6,
                    },
                }
            };
        }
        let result = {
            let mut router = router!();
            operation(
                &mut self.tcp,
                &mut |local, remote, header, payload, size| {
                    router.send_tcp(local, remote, header, payload, size)
                },
            )
        };
        while let Some((source, destination, header, payload)) = self.loopback.pop_front() {
            let mut router = router!();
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

    /// Let TCP connections over the interface, over IPv6 if `ipv6` or else IPv4, hand the sink segments of up to `burst` bytes, which it cuts into segments of each connection's size (`FrameSink::send_segmented`): for a device with TCP segmentation offload for that family. Connections made from then on take it. At most what a packet of the family carries after the longest TCP header.
    pub fn set_segmentation(&mut self, burst: usize, ipv6: bool) {
        // IPv6's payload length leaves out its header; IPv4's total length counts it.
        let header = if ipv6 {
            0
        } else {
            crate::ipv4::MINIMUM_HEADER_LENGTH
        };
        assert!(
            burst <= 65_535 - header - tcp::header::HEADER_LIMIT,
            "a burst of {burst} bytes does not fit an {} packet",
            if ipv6 { "IPv6" } else { "IPv4" }
        );
        self.tcp.set_burst(burst, ipv6);
    }

    /// Let TCP connections hand the sink bursts only while their segment size is at least `smallest` and at most `largest`, as a device that cuts them into segments within those sizes requires: those of others are sent as segments. Connections made from then on take it.
    pub fn set_segmentation_sizes(&mut self, smallest: usize, largest: usize) {
        self.tcp.set_burst_sizes(Some((smallest, largest)));
    }

    /// Without IPv4, its packets are never sent; its MTU stays the stack's.
    #[cfg(not(feature = "ipv4"))]
    fn ipv4_mtu(&self) -> usize {
        MTU
    }

    /// The largest TCP segment over the interface to `remote`'s family.
    fn segment_limit(&self, remote: IpAddr) -> usize {
        match remote {
            IpAddr::V4(_) => {
                self.ipv4_mtu() - crate::ipv4::MINIMUM_HEADER_LENGTH - tcp::header::HEADER_LENGTH
            }
            IpAddr::V6(_) => {
                self.ipv6.mtu - crate::ipv6::HEADER_LENGTH - tcp::header::HEADER_LENGTH
            }
        }
    }

    /// The address this host sends to `remote` from, over the interface, if a route reaches it: IPv4's interface address, through its network or gateway; or an IPv6 address of the same scope (`slaac::Configuration::source`), on the link or through a router.
    fn route_source(&self, remote: IpAddr) -> Option<IpAddr> {
        #[cfg_attr(
            not(feature = "ipv4"),
            expect(unused_variables, reason = "only IPv4 asks the interface")
        )]
        let interface = self.interface?;
        let off = match remote {
            IpAddr::V4(_) => self.ipv4_off,
            IpAddr::V6(_) => self.ipv6_off,
        };
        if off {
            return None;
        }
        match remote {
            #[cfg(feature = "ipv4")]
            IpAddr::V4(remote) => self.route_source4(&interface, remote),
            #[cfg(not(feature = "ipv4"))]
            IpAddr::V4(_) => None,
            IpAddr::V6(remote) => {
                self.ipv6.next_hop(remote)?;
                self.ipv6.source(remote).map(IpAddr::V6)
            }
        }
    }

    /// Seed TCP's ephemeral ports and initial sequence numbers, with random numbers.
    pub fn seed_tcp(&mut self, seed: [u64; 3]) {
        self.tcp.seed(seed);
    }

    pub fn tcp_open(&mut self) -> tcp::SocketId {
        self.tcp.open()
    }

    /// Bind a TCP socket to one of this host's addresses, or the wildcard, choosing an ephemeral port for port zero.
    pub fn tcp_bind(&mut self, id: tcp::SocketId, local: SocketAddr) -> Result<SocketAddr, Error> {
        if !local.ip().is_unspecified() && !self.is_local(local.ip()) {
            return Err(Error::AddressNotAvailable);
        }
        self.tcp.bind(id, local)
    }

    pub fn tcp_listen(&mut self, id: tcp::SocketId, backlog: usize) -> Result<(), Error> {
        self.tcp.listen(id, backlog)
    }

    pub fn tcp_accept(&mut self, id: tcp::SocketId) -> Result<(tcp::SocketId, SocketAddr), Error> {
        self.tcp.accept(id)
    }

    /// Start connecting a TCP socket to `remote`: from loopback to this host's addresses, including the unspecified address of either family, as on Linux, and otherwise from the interface, directly or through a router.
    pub fn tcp_connect(
        &mut self,
        id: tcp::SocketId,
        remote: SocketAddr,
        now: u64,
        sink: &mut impl FrameSink,
    ) -> Result<(), Error> {
        if remote.port() == 0 {
            return Err(Error::InvalidDestination);
        }
        let remote = SocketAddr::new(here(remote.ip()), remote.port());
        let bound = self.tcp.local_address(id)?.map(|bound| bound.ip());
        let (source, segment_limit) = if self.is_local(remote.ip()) {
            // From loopback's own address, or else from the address connected to, so that the connection stays on this host.
            let source = if remote.ip().is_loopback() {
                loopback(remote.ip())
            } else {
                remote.ip()
            };
            (source, LOOPBACK_SEGMENT_LIMIT)
        } else if bound.is_some_and(|bound| bound.is_loopback()) {
            return Err(Error::Unreachable);
        } else {
            let source = self.route_source(remote.ip()).ok_or(Error::Unreachable)?;
            (source, self.segment_limit(remote.ip()))
        };
        self.tcp(now, sink, |tcp, emit| {
            tcp.connect(id, remote, source, segment_limit, now, emit)
        })
    }

    pub fn tcp_connected(&self, id: tcp::SocketId) -> Result<bool, Error> {
        self.tcp.connected(id)
    }

    pub fn tcp_local_address(&self, id: tcp::SocketId) -> Result<Option<SocketAddr>, Error> {
        self.tcp.local_address(id)
    }

    pub fn tcp_peer_address(&self, id: tcp::SocketId) -> Result<SocketAddr, Error> {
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

    /// Read from a TCP connection without a buffer: `take` is lent the received bytes, and returns how many of them it took (see `tcp::Connection::read_with`). It runs while the stack is borrowed, so it cannot use the stack.
    pub fn tcp_read_with(
        &mut self,
        id: tcp::SocketId,
        take: impl FnMut(&[u8]) -> usize,
        now: u64,
        sink: &mut impl FrameSink,
    ) -> Result<usize, Error> {
        self.tcp(now, sink, |tcp, emit| tcp.read_with(id, take, now, emit))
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

    pub fn tcp_wait_readable(
        &mut self,
        id: tcp::SocketId,
        waker: &Waker,
        previous: Option<tcp::Registration>,
    ) -> Result<tcp::Registration, Error> {
        self.tcp.wait_readable(id, waker, previous)
    }

    pub fn tcp_wait_writable(
        &mut self,
        id: tcp::SocketId,
        waker: &Waker,
        previous: Option<tcp::Registration>,
    ) -> Result<tcp::Registration, Error> {
        self.tcp.wait_writable(id, waker, previous)
    }

    /// The socket's reader epoch (`TcpSockets::reader_epoch`).
    pub fn tcp_reader_epoch(&mut self, id: tcp::SocketId) -> Result<Arc<AtomicU32>, Error> {
        self.tcp.reader_epoch(id)
    }

    pub fn tcp_forget_waiter(&mut self, id: tcp::SocketId, registration: tcp::Registration) {
        self.tcp.forget_waiter(id, registration);
    }

    pub fn tcp_waiters(&self, id: tcp::SocketId) -> Result<usize, Error> {
        self.tcp.waiters(id)
    }

    /// Hold back what TCP transmits for the frames received from now until `transmit_deferred`, for a batch of frames received together, so that each connection answers all of its at once (`TcpSockets::defer_transmissions`).
    pub fn defer_transmissions(&mut self) {
        self.tcp.defer_transmissions();
    }

    /// Transmit what TCP held back for the frames received since `defer_transmissions`, and hold back no more.
    pub fn transmit_deferred(&mut self, now: u64, sink: &mut impl FrameSink) {
        self.tcp(now, sink, |tcp, emit| tcp.transmit_deferred(now, emit));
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
        if !self.carries(header.kind) {
            return;
        }
        let payload = &frame[ethernet::HEADER_LENGTH..];
        if header.kind == ethernet::TYPE_IPV6 {
            // Multicast too: the groups are told apart by their IPv6 addresses.
            if header.destination == interface.mac
                || crate::ipv6::is_multicast_mac(header.destination)
            {
                self.receive_ipv6(
                    &interface,
                    header.source,
                    payload,
                    true,
                    verified,
                    now,
                    sink,
                    wakers,
                );
            }
            return;
        }
        if header.destination != interface.mac && header.destination != MacAddress::BROADCAST {
            return;
        }
        match header.kind {
            #[cfg(feature = "ipv4")]
            ethernet::TYPE_ARP => self.receive_arp(&interface, payload, now, sink, true),
            #[cfg(feature = "ipv4")]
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
        if !self.carries(header.kind) {
            return;
        }
        let packet = &frame[ethernet::HEADER_LENGTH..];
        match header.kind {
            ethernet::TYPE_IPV6
                if header.destination == interface.mac
                    || crate::ipv6::is_multicast_mac(header.destination) =>
            {
                self.receive_ipv6(
                    &interface,
                    header.source,
                    packet,
                    false,
                    false,
                    now,
                    sink,
                    &mut Vec::new(),
                );
            }
            #[cfg(feature = "ipv4")]
            ethernet::TYPE_ARP
                if header.destination == interface.mac
                    || header.destination == MacAddress::BROADCAST =>
            {
                self.receive_arp(&interface, packet, now, sink, false);
            }
            _ => {}
        }
    }

    /// Handle a UDP datagram or TCP segment, `protocol`, from `source` to `destination`, of either family: queueing a datagram on its socket, adding its readers' wakers to `wakers`, or handing a segment to TCP. Its checksum is verified unless `verified`. Over IPv6, a datagram must have a checksum (RFC 8200, section 8.1).
    #[allow(clippy::too_many_arguments)]
    fn receive_transport(
        &mut self,
        protocol: u8,
        source: IpAddr,
        destination: IpAddr,
        payload: &[u8],
        verified: bool,
        now: u64,
        sink: &mut impl FrameSink,
        wakers: &mut Vec<Waker>,
    ) {
        match protocol {
            crate::ipv4::PROTOCOL_UDP => {
                if source.is_ipv6() && payload.get(6..8) == Some(&[0, 0]) {
                    self.dropped += 1;
                    return;
                }
                let Some((udp, data)) = parse_udp(source, destination, payload, verified) else {
                    return;
                };
                let datagram = Datagram {
                    source: SocketAddr::new(source, udp.source_port),
                    payload: data.to_vec(),
                };
                match self
                    .sockets
                    .deliver(SocketAddr::new(destination, udp.destination_port), datagram)
                {
                    Some(woken) => wakers.extend(woken),
                    None => self.dropped += 1,
                }
            }
            crate::ipv4::PROTOCOL_TCP => {
                let parsed = if verified {
                    tcp::Header::parse_verified(payload)
                } else {
                    tcp::Header::parse(source, destination, payload)
                };
                let Some((segment, data)) = parsed else {
                    return;
                };
                let local = SocketAddr::new(destination, segment.destination_port);
                let remote = SocketAddr::new(source, segment.source_port);
                let limit = self.segment_limit(source);
                self.tcp(now, sink, |tcp, emit| {
                    tcp.receive(local, remote, &segment, data, limit, now, emit)
                });
            }
            _ => {}
        }
    }

    /// Do the timed work due at `now`: TCP's timers; DHCP's retransmissions and lease; IPv6 autoconfiguration's probes, solicitations and lifetimes; and ask again for neighbors that have not answered, and forget those that never did or have not been heard from.
    pub fn poll(&mut self, now: u64, sink: &mut impl FrameSink) {
        self.tcp(now, sink, |tcp, emit| tcp.poll(now, emit));
        #[cfg(feature = "ipv4")]
        self.poll_ipv4(now, sink);
        let Some(interface) = self.interface else {
            return;
        };
        self.poll_ipv6(&interface, now, sink);
    }

    /// When `poll` next has work.
    pub fn next_deadline(&self) -> Option<u64> {
        let deadline = crate::earlier(self.tcp.next_deadline(), self.neighbors6.next_deadline());
        #[cfg(feature = "ipv4")]
        let deadline = crate::earlier(deadline, self.ipv4_deadline());
        let slaac = self
            .slaac
            .as_ref()
            .map(slaac::Client::next_deadline)
            .filter(|&deadline| deadline < u64::MAX);
        let dhcpv6 = self
            .dhcpv6
            .as_ref()
            .map(crate::dhcpv6::Client::next_deadline)
            .filter(|&deadline| deadline < u64::MAX);
        crate::earlier(deadline, crate::earlier(slaac, dhcpv6))
    }
}

#[cfg(feature = "ipv4")]
mod ipv4;
mod ipv6;
mod link;

#[cfg(test)]
mod tests;
