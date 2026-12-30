// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! The UDP socket table: bindings, peers, receive queues, and the wakers of readers waiting on them.
//!
//! A connected socket receives only its peer's datagrams, at the address it sends to the peer from, and learns of the peer's port being closed, as ICMP or this host's own delivery reports it (`refuse`), from its next receive, before any datagram already queued, as Linux's connected sockets do (`sock_error` in `__skb_recv_udp`). A socket whose reads are shut down delivers what was queued, then completes every receive as shut down: arrivals after the shutdown are dropped, and refusals, whether before it or after, are never reported. One whose writes are shut down sends nothing more (`sending_address`). A connected socket stays connected, though it may connect again to another peer: the API has no way to disconnect one, as `connect` to `AF_UNSPEC` does on Linux.
//!
//! Wakers are returned to the caller rather than woken here, so that the caller can wake them after releasing whatever lock guards the table.

use crate::address;
use crate::error::Error;
use crate::tcp::Shutdown;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;
use core::net::{IpAddr, SocketAddr};
use core::ops::RangeInclusive;
use core::task::Waker;

/// Ports for binding to port zero, as IANA suggests for dynamic ports.
pub const EPHEMERAL_PORTS: RangeInclusive<u16> = 49152..=65535;
/// Bytes a socket queues before dropping arrivals, counting each datagram's payload and `DATAGRAM_COST`.
pub const QUEUE_LIMIT: usize = 256 * 1024;
/// What each queued datagram costs beyond its payload, so that empty datagrams are limited too.
pub const DATAGRAM_COST: usize = 256;

/// A socket in the table; stale after the socket closes, even if its slot is reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SocketId {
    index: u32,
    generation: u32,
}

/// A received datagram and its sender.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Datagram {
    pub source: SocketAddr,
    pub payload: Vec<u8>,
}

#[derive(Debug, Default)]
struct Socket {
    /// The address it is bound to.
    local: Option<SocketAddr>,
    /// The peer it is connected to, whose datagrams alone it receives; and, for a socket bound to a wildcard, the address it sends to the peer from, and receives at.
    peer: Option<SocketAddr>,
    source: Option<IpAddr>,
    queue: VecDeque<Datagram>,
    queued: usize,
    waiters: Vec<Waker>,
    /// Whether its reads, and its writes, are shut down.
    read_shut: bool,
    write_shut: bool,
    /// Whether the peer refused a datagram, its port being closed, which the next receive that finds the queue empty reports.
    refused: bool,
}

impl Socket {
    /// Its own address, as it sends and receives: the one it is bound to, or, connected, the address it sends to the peer from.
    fn address(&self) -> Option<SocketAddr> {
        self.local
            .map(|local| SocketAddr::new(self.source.unwrap_or(local.ip()), local.port()))
    }
}

#[derive(Debug)]
struct Slot {
    generation: u32,
    socket: Option<Socket>,
}

#[derive(Debug, Default)]
pub struct UdpSockets {
    slots: Vec<Slot>,
    free: Vec<u32>,
    /// The slots of the sockets bound to each port.
    by_port: BTreeMap<u16, Vec<u32>>,
    /// The state of the generator choosing ephemeral ports.
    random: u64,
}

impl UdpSockets {
    pub fn is_empty(&self) -> bool {
        self.free.len() == self.slots.len()
    }

    pub fn open(&mut self) -> SocketId {
        let index = match self.free.pop() {
            Some(index) => index,
            None => {
                self.slots.push(Slot {
                    generation: 0,
                    socket: None,
                });
                (self.slots.len() - 1) as u32
            }
        };
        let slot = &mut self.slots[index as usize];
        slot.socket = Some(Socket::default());
        SocketId {
            index,
            generation: slot.generation,
        }
    }

    fn socket(&self, id: SocketId) -> Result<&Socket, Error> {
        self.slots
            .get(id.index as usize)
            .filter(|slot| slot.generation == id.generation)
            .and_then(|slot| slot.socket.as_ref())
            .ok_or(Error::InvalidSocket)
    }

    fn socket_mut(&mut self, id: SocketId) -> Result<&mut Socket, Error> {
        self.slots
            .get_mut(id.index as usize)
            .filter(|slot| slot.generation == id.generation)
            .and_then(|slot| slot.socket.as_mut())
            .ok_or(Error::InvalidSocket)
    }

    /// Close the socket, returning the wakers of its waiting readers, which then find it closed.
    pub fn close(&mut self, id: SocketId) -> Result<Vec<Waker>, Error> {
        let socket = self.socket_mut(id).map(core::mem::take)?;
        let slot = &mut self.slots[id.index as usize];
        slot.socket = None;
        slot.generation = slot.generation.wrapping_add(1);
        self.free.push(id.index);
        if let Some(local) = socket.local
            && let Some(indices) = self.by_port.get_mut(&local.port())
        {
            indices.retain(|&index| index != id.index);
            if indices.is_empty() {
                self.by_port.remove(&local.port());
            }
        }
        Ok(socket.waiters)
    }

    /// The socket's own address, as it sends and receives (see `connect`).
    pub fn local_address(&self, id: SocketId) -> Result<Option<SocketAddr>, Error> {
        Ok(self.socket(id)?.address())
    }

    /// The address the socket is bound to, which for a wildcard binding stays the wildcard once it is connected.
    pub fn binding(&self, id: SocketId) -> Result<Option<SocketAddr>, Error> {
        Ok(self.socket(id)?.local)
    }

    fn port_is_free(&self, address: IpAddr, port: u16) -> bool {
        self.by_port.get(&port).is_none_or(|indices| {
            indices.iter().all(|&index| {
                let bound = self.slots[index as usize]
                    .socket
                    .as_ref()
                    .and_then(|socket| socket.local);
                bound.is_none_or(|bound| !address::overlaps(address, bound.ip()))
            })
        })
    }

    /// Bind the socket to `address`, choosing an ephemeral port for port zero. The caller checks that the address is this host's.
    pub fn bind(&mut self, id: SocketId, address: SocketAddr) -> Result<SocketAddr, Error> {
        if self.socket(id)?.local.is_some() {
            return Err(Error::AddressInUse);
        }
        let port = if address.port() == 0 {
            self.ephemeral_port(address.ip())?
        } else if self.port_is_free(address.ip(), address.port()) {
            address.port()
        } else {
            return Err(Error::AddressInUse);
        };
        let local = SocketAddr::new(address.ip(), port);
        self.slots[id.index as usize]
            .socket
            .as_mut()
            .expect("the socket was found open above")
            .local = Some(local);
        self.by_port.entry(port).or_default().push(id.index);
        Ok(local)
    }

    /// Choose a free ephemeral port, searching from a random one each time, so that one port does not predict the next (RFC 6056, section 3.3.2).
    fn ephemeral_port(&mut self, address: IpAddr) -> Result<u16, Error> {
        let count = u32::from(EPHEMERAL_PORTS.end() - EPHEMERAL_PORTS.start()) + 1;
        let offset = (self.next_random() % u64::from(count)) as u32;
        for step in 0..count {
            let port = EPHEMERAL_PORTS.start() + ((offset + step) % count) as u16;
            if self.port_is_free(address, port) {
                return Ok(port);
            }
        }
        Err(Error::PortsExhausted)
    }

    /// The next number from SplitMix64: not cryptographic, but unpredictable from the ports it yields without the seed.
    fn next_random(&mut self) -> u64 {
        self.random = self.random.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.random;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// The slot of the socket that receives a datagram from `source` to `destination`: bound to `destination`, preferring an exact address, then its family's wildcard, then IPv6's taking IPv4 (`address::closeness`), and, if connected, connected to `source`.
    fn receiver(&self, destination: SocketAddr, source: SocketAddr) -> Option<u32> {
        let indices = self.by_port.get(&destination.port())?;
        let index = indices
            .iter()
            .filter_map(|&index| {
                let socket = self.slots[index as usize]
                    .socket
                    .as_ref()
                    .expect("`by_port` lists only open sockets");
                let local = socket.address().expect("`by_port` lists bound sockets");
                (address::covers(local.ip(), destination.ip())
                    && socket.peer.is_none_or(|peer| peer == source))
                .then(|| (address::closeness(local.ip(), destination.ip()), index))
            })
            .max_by_key(|&(closeness, _)| closeness)?
            .1;
        Some(index)
    }

    /// Whether a socket would receive a datagram from `source` to `destination`, were there room for it and its reads not shut down.
    pub fn receives(&self, destination: SocketAddr, source: SocketAddr) -> bool {
        self.receiver(destination, source).is_some()
    }

    /// Queue `datagram` on the socket that receives it (`receiver`). Returns the wakers of its readers, or `None` if no socket receives it, its queue is full, or its reads are shut down.
    pub fn deliver(&mut self, destination: SocketAddr, datagram: Datagram) -> Option<Vec<Waker>> {
        let index = self.receiver(destination, datagram.source)?;
        let socket = self.slots[index as usize]
            .socket
            .as_mut()
            .expect("`by_port` lists only open sockets");
        let cost = DATAGRAM_COST + datagram.payload.len();
        if socket.read_shut || socket.queued + cost > QUEUE_LIMIT {
            return None;
        }
        socket.queued += cost;
        socket.queue.push_back(datagram);
        Some(core::mem::take(&mut socket.waiters))
    }

    /// The peer's refusal, once, as `ConnectionRefused`, before anything queued; or the next queued datagram; or, when there is none: `ReadShutDown` once the socket's reads are shut down; or else `None` after registering `waker` to be woken when one arrives, the peer refuses, the reads are shut down, or the socket closes.
    pub fn poll_receive(
        &mut self,
        id: SocketId,
        waker: &Waker,
    ) -> Result<Option<&Datagram>, Error> {
        let socket = self.socket_mut(id)?;
        if core::mem::take(&mut socket.refused) {
            return Err(Error::ConnectionRefused);
        }
        if socket.queue.is_empty() {
            if socket.read_shut {
                return Err(Error::ReadShutDown);
            }
            if !socket.waiters.iter().any(|waiter| waiter.will_wake(waker)) {
                socket.waiters.push(waker.clone());
            }
            return Ok(None);
        }
        Ok(socket.queue.front())
    }

    /// Forget `waker`, registered by a receive that has been abandoned. Does nothing for a closed socket.
    pub fn forget_waiter(&mut self, id: SocketId, waker: &Waker) {
        if let Ok(socket) = self.socket_mut(id) {
            socket.waiters.retain(|waiter| !waiter.will_wake(waker));
        }
    }

    /// How many receives are waiting on the socket.
    pub fn waiters(&self, id: SocketId) -> Result<usize, Error> {
        Ok(self.socket(id)?.waiters.len())
    }

    /// Take every waiting receive's waker, of every socket, so that they look again; for example, because their sockets' owner is closing.
    pub fn take_all_waiters(&mut self) -> Vec<Waker> {
        self.slots
            .iter_mut()
            .filter_map(|slot| slot.socket.as_mut())
            .flat_map(|socket| core::mem::take(&mut socket.waiters))
            .collect()
    }

    /// Seed the choice of ephemeral ports, with a random number, so that they are not predictable (RFC 6056).
    pub fn seed_ephemeral_ports(&mut self, seed: u64) {
        self.random = seed;
    }

    /// Connect the bound socket to `peer`, whose datagrams alone it then receives, and to which sends without a destination go; again, to another peer. A socket bound to a wildcard sends to the peer from `source`, and receives at it, its local address then (as `connect` sets the source on Linux). A refusal not yet reported is forgotten.
    pub fn connect(
        &mut self,
        id: SocketId,
        peer: SocketAddr,
        source: Option<IpAddr>,
    ) -> Result<(), Error> {
        let socket = self.socket_mut(id)?;
        socket.peer = Some(peer);
        socket.source = source;
        socket.refused = false;
        Ok(())
    }

    /// The peer the socket is connected to, if any.
    pub fn peer_address(&self, id: SocketId) -> Result<Option<SocketAddr>, Error> {
        Ok(self.socket(id)?.peer)
    }

    /// Shut down the connected socket's reads, writes or both, returning the wakers of its waiting readers if its reads were shut down, so that they find it so. Fails with `NotConnected` for a socket that is not connected, as Linux does.
    pub fn shutdown(&mut self, id: SocketId, how: Shutdown) -> Result<Vec<Waker>, Error> {
        let socket = self.socket_mut(id)?;
        if socket.peer.is_none() {
            return Err(Error::NotConnected);
        }
        let (read, write) = match how {
            Shutdown::Read => (true, false),
            Shutdown::Write => (false, true),
            Shutdown::Both => (true, true),
        };
        socket.write_shut |= write;
        if !read {
            return Ok(Vec::new());
        }
        // Every receive after it completes as shut down, as the scheduler's `SocketReceiveResult::closed` says, so that a refusal not yet reported is not.
        socket.read_shut = true;
        socket.refused = false;
        Ok(core::mem::take(&mut socket.waiters))
    }

    /// The address the socket sends from, as `local_address`, or `BrokenPipe` once its writes are shut down.
    pub fn sending_address(&self, id: SocketId) -> Result<Option<SocketAddr>, Error> {
        let socket = self.socket(id)?;
        if socket.write_shut {
            return Err(Error::BrokenPipe);
        }
        Ok(socket.address())
    }

    /// Record that `peer` refused a datagram from `local`, its port being closed, on the socket at `local` that is connected to `peer`, if there is one and its reads are not shut down, returning the wakers of its waiting readers, so that its next receive fails with `ConnectionRefused`. Unconnected sockets learn nothing of it, as on Linux.
    pub fn refuse(&mut self, local: SocketAddr, peer: SocketAddr) -> Vec<Waker> {
        let Some(indices) = self.by_port.get(&local.port()) else {
            return Vec::new();
        };
        let found = indices.iter().copied().find(|&index| {
            let socket = self.slots[index as usize]
                .socket
                .as_ref()
                .expect("`by_port` lists only open sockets");
            let bound = socket.address().expect("`by_port` lists bound sockets");
            socket.peer == Some(peer)
                && !socket.read_shut
                && address::covers(bound.ip(), local.ip())
        });
        let Some(index) = found else {
            return Vec::new();
        };
        let socket = self.slots[index as usize]
            .socket
            .as_mut()
            .expect("`by_port` lists only open sockets");
        socket.refused = true;
        core::mem::take(&mut socket.waiters)
    }

    /// Remove the next queued datagram.
    pub fn take_received(&mut self, id: SocketId) -> Result<Option<Datagram>, Error> {
        let socket = self.socket_mut(id)?;
        let datagram = socket.queue.pop_front();
        if let Some(datagram) = &datagram {
            socket.queued -= DATAGRAM_COST + datagram.payload.len();
        }
        Ok(datagram)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::sync::Arc;
    use alloc::task::Wake;
    use alloc::vec;
    use core::sync::atomic::{AtomicUsize, Ordering};

    struct Counter(AtomicUsize);

    impl Wake for Counter {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn waker() -> (Arc<Counter>, Waker) {
        let counter = Arc::new(Counter(AtomicUsize::new(0)));
        (counter.clone(), Waker::from(counter))
    }

    fn address(octets: [u8; 4], port: u16) -> SocketAddr {
        SocketAddr::new(core::net::Ipv4Addr::from(octets).into(), port)
    }

    fn address6(last: u16, port: u16) -> SocketAddr {
        let ip = core::net::Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, last);
        SocketAddr::new(ip.into(), port)
    }

    fn datagram(payload: &[u8]) -> Datagram {
        Datagram {
            source: address([10, 0, 0, 1], 9),
            payload: payload.to_vec(),
        }
    }

    #[test]
    fn serves_both_families_from_the_ipv6_wildcard() {
        let mut sockets = UdpSockets::default();
        let (dual, ipv4, ipv6) = (sockets.open(), sockets.open(), sockets.open());
        let any6 = SocketAddr::new(core::net::Ipv6Addr::UNSPECIFIED.into(), 53);
        sockets.bind(dual, any6).unwrap();
        // Its wildcard covers IPv4's addresses, and IPv6's.
        assert_eq!(
            sockets.bind(ipv4, address([0, 0, 0, 0], 53)),
            Err(Error::AddressInUse)
        );
        assert_eq!(
            sockets.bind(ipv4, address([10, 0, 0, 2], 53)),
            Err(Error::AddressInUse)
        );
        assert_eq!(
            sockets.bind(ipv6, address6(2, 53)),
            Err(Error::AddressInUse)
        );
        assert!(
            sockets
                .deliver(address([10, 0, 0, 2], 53), datagram(b"four"))
                .is_some()
        );
        let from6 = Datagram {
            source: address6(1, 9),
            payload: b"six".to_vec(),
        };
        assert!(sockets.deliver(address6(2, 53), from6.clone()).is_some());
        assert_eq!(
            sockets.take_received(dual).unwrap().unwrap().payload,
            b"four"
        );
        assert_eq!(sockets.take_received(dual).unwrap(), Some(from6));
        // On another port, IPv4's wildcard and an IPv6 address do not conflict, and each takes its own family, before IPv6's wildcard.
        sockets.bind(ipv4, address([0, 0, 0, 0], 54)).unwrap();
        sockets.bind(ipv6, address6(2, 54)).unwrap();
        assert!(
            sockets
                .deliver(address([10, 0, 0, 2], 54), datagram(b"to four"))
                .is_some()
        );
        assert_eq!(
            sockets.take_received(ipv4).unwrap().unwrap().payload,
            b"to four"
        );
        assert!(
            sockets
                .deliver(address6(3, 54), datagram(b"nobody"))
                .is_none()
        );
    }

    #[test]
    fn binds_ports_without_conflicts() {
        let mut sockets = UdpSockets::default();
        let (a, b, c) = (sockets.open(), sockets.open(), sockets.open());
        assert_eq!(
            sockets.bind(a, address([127, 0, 0, 1], 53)),
            Ok(address([127, 0, 0, 1], 53))
        );
        assert_eq!(
            sockets.bind(b, address([0, 0, 0, 0], 53)),
            Err(Error::AddressInUse),
            "the wildcard overlaps"
        );
        assert_eq!(
            sockets.bind(b, address([10, 0, 0, 2], 53)),
            Ok(address([10, 0, 0, 2], 53)),
            "another address"
        );
        assert_eq!(
            sockets.bind(b, address([10, 0, 0, 2], 54)),
            Err(Error::AddressInUse),
            "already bound"
        );
        let ephemeral = sockets.bind(c, address([0, 0, 0, 0], 0)).unwrap();
        assert!(EPHEMERAL_PORTS.contains(&ephemeral.port()));
        assert_eq!(sockets.local_address(c), Ok(Some(ephemeral)));
        sockets.close(a).unwrap();
        let d = sockets.open();
        assert_eq!(
            sockets.bind(d, address([127, 0, 0, 1], 53)),
            Ok(address([127, 0, 0, 1], 53)),
            "freed by close"
        );
    }

    #[test]
    fn stale_ids_are_rejected() {
        let mut sockets = UdpSockets::default();
        let first = sockets.open();
        sockets.close(first).unwrap();
        let second = sockets.open();
        assert_ne!(first, second, "the reused slot has a new generation");
        assert_eq!(sockets.local_address(first), Err(Error::InvalidSocket));
        assert_eq!(sockets.close(first).err(), Some(Error::InvalidSocket));
        assert_eq!(
            sockets.connect(first, address([10, 0, 0, 1], 9), None),
            Err(Error::InvalidSocket)
        );
        assert_eq!(sockets.take_received(first), Err(Error::InvalidSocket));
        let (_, waker) = waker();
        assert_eq!(
            sockets.poll_receive(first, &waker),
            Err(Error::InvalidSocket)
        );
        assert_eq!(
            sockets.bind(first, address([0, 0, 0, 0], 1)),
            Err(Error::InvalidSocket)
        );
    }

    #[test]
    fn runs_out_of_ephemeral_ports() {
        let mut sockets = UdpSockets::default();
        for _ in EPHEMERAL_PORTS {
            let id = sockets.open();
            sockets.bind(id, address([0, 0, 0, 0], 0)).unwrap();
        }
        let id = sockets.open();
        assert_eq!(
            sockets.bind(id, address([0, 0, 0, 0], 0)),
            Err(Error::PortsExhausted)
        );
    }

    #[test]
    fn delivers_to_the_most_specific_binding_and_wakes_readers() {
        let mut sockets = UdpSockets::default();
        let exact = sockets.open();
        sockets.bind(exact, address([10, 0, 0, 2], 7)).unwrap();
        let wildcard = sockets.open();
        // A wildcard on a different port coexists, and catches what no exact binding takes.
        sockets.bind(wildcard, address([0, 0, 0, 0], 8)).unwrap();
        let (counter, waker) = waker();
        assert_eq!(sockets.poll_receive(exact, &waker), Ok(None));
        assert_eq!(
            sockets.poll_receive(exact, &waker),
            Ok(None),
            "registered once"
        );
        let wakers = sockets
            .deliver(address([10, 0, 0, 2], 7), datagram(b"one"))
            .unwrap();
        assert_eq!(wakers.len(), 1);
        wakers.into_iter().for_each(Waker::wake);
        assert_eq!(counter.0.load(Ordering::SeqCst), 1);
        assert_eq!(
            sockets
                .poll_receive(exact, &waker)
                .unwrap()
                .unwrap()
                .payload,
            b"one"
        );
        assert_eq!(
            sockets.take_received(exact).unwrap().unwrap().payload,
            b"one"
        );
        assert_eq!(sockets.take_received(exact), Ok(None));
        assert!(
            sockets
                .deliver(address([10, 0, 0, 3], 8), datagram(b"two"))
                .is_some(),
            "to the wildcard"
        );
        assert!(
            sockets
                .deliver(address([10, 0, 0, 3], 7), datagram(b"three"))
                .is_none(),
            "no binding for that address"
        );
        assert!(
            sockets
                .deliver(address([10, 0, 0, 2], 9), datagram(b"four"))
                .is_none(),
            "no binding for that port"
        );
    }

    #[test]
    fn closing_wakes_readers_and_unbinds() {
        let mut sockets = UdpSockets::default();
        let id = sockets.open();
        sockets.bind(id, address([0, 0, 0, 0], 7)).unwrap();
        let (_, waker) = waker();
        sockets.poll_receive(id, &waker).unwrap();
        assert_eq!(sockets.close(id).unwrap().len(), 1);
        assert!(
            sockets
                .deliver(address([10, 0, 0, 2], 7), datagram(b"late"))
                .is_none()
        );
        let unbound = sockets.open();
        assert!(sockets.close(unbound).unwrap().is_empty());
    }

    #[test]
    fn drops_arrivals_beyond_the_queue_limit() {
        let mut sockets = UdpSockets::default();
        let id = sockets.open();
        sockets.bind(id, address([0, 0, 0, 0], 7)).unwrap();
        let destination = address([10, 0, 0, 2], 7);
        let large = Datagram {
            source: address([10, 0, 0, 1], 9),
            payload: vec![0; QUEUE_LIMIT - DATAGRAM_COST],
        };
        assert!(sockets.deliver(destination, large).is_some());
        assert!(
            sockets.deliver(destination, datagram(b"x")).is_none(),
            "full"
        );
        sockets.take_received(id).unwrap();
        assert!(
            sockets.deliver(destination, datagram(b"x")).is_some(),
            "room again"
        );
    }

    #[test]
    fn limits_empty_datagrams_too() {
        let mut sockets = UdpSockets::default();
        let id = sockets.open();
        sockets.bind(id, address([0, 0, 0, 0], 7)).unwrap();
        let destination = address([10, 0, 0, 2], 7);
        let accepted = (0..QUEUE_LIMIT)
            .take_while(|_| sockets.deliver(destination, datagram(b"")).is_some())
            .count();
        assert_eq!(accepted, QUEUE_LIMIT / DATAGRAM_COST);
    }

    #[test]
    fn forgets_abandoned_waiters_and_wakes_all_on_request() {
        let mut sockets = UdpSockets::default();
        let (first, second) = (sockets.open(), sockets.open());
        let (_, a) = waker();
        let (_, b) = waker();
        sockets.poll_receive(first, &a).unwrap();
        sockets.poll_receive(first, &b).unwrap();
        sockets.poll_receive(second, &a).unwrap();
        assert_eq!(sockets.waiters(first), Ok(2));
        sockets.forget_waiter(first, &a);
        assert_eq!(sockets.waiters(first), Ok(1));
        assert_eq!(sockets.take_all_waiters().len(), 2);
        assert_eq!(
            (sockets.waiters(first), sockets.waiters(second)),
            (Ok(0), Ok(0))
        );
        sockets.close(second).unwrap();
        sockets.forget_waiter(second, &a);
        assert_eq!(sockets.waiters(second), Err(Error::InvalidSocket));
    }

    #[test]
    fn chooses_ephemeral_ports_at_random_from_the_seed() {
        let ports = |seed| {
            let mut sockets = UdpSockets::default();
            sockets.seed_ephemeral_ports(seed);
            (0..8)
                .map(|_| {
                    let id = sockets.open();
                    sockets.bind(id, address([0, 0, 0, 0], 0)).unwrap().port()
                })
                .collect::<Vec<_>>()
        };
        let first = ports(1_000_000);
        assert!(first.iter().all(|port| EPHEMERAL_PORTS.contains(port)));
        assert_eq!(ports(1_000_000), first, "the seed decides the ports");
        assert_ne!(ports(1_000_001), first);
        assert!(
            first.windows(2).any(|pair| pair[1] != pair[0] + 1),
            "not sequential: {first:?}"
        );
    }
}
