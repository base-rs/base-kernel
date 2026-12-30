// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! TCP sockets: binding, listening and accepting, connecting, and the connections they own, found by their addresses when segments arrive.
//!
//! A socket's readers and writers register wakers, which are woken when it may be read or written again, and collected for the caller to wake once it has released the stack. Output that a writer hands over, owned, is copied into the connection's send buffer as room appears, so that it progresses without the writer; spent owners are collected likewise, to be dropped outside the stack. A socket that is closed while its connection is still open leaves the connection to finish on its own.

use super::connection::Connection;
use super::send_queue::{Chunk, Fragment, release_held};
use super::{Flags, FlowKey, Header, Sequence};
use crate::Error;
use crate::address;
use crate::siphash::siphash;
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;
use core::net::{IpAddr, Ipv6Addr, SocketAddr};
use core::sync::atomic::{AtomicU32, Ordering};
use core::task::Waker;

/// The ports from which unbound sockets that connect take one: IANA's dynamic range (RFC 6335), as for UDP.
pub use crate::udp_sockets::EPHEMERAL_PORTS;

/// The most connections being established for one listener, apart from its backlog of established ones waiting for `accept`, so that a flood of SYNs cannot take the backlog's place: as many as a client that opens 1024 at once, as the benchmark's sweep does, needs, so that none waits a second to send its SYN again. A connection being established holds no data yet.
pub const HALF_OPEN_LIMIT: usize = 1024;
/// The most that connections' buffers, in one table, may grow beyond `connection::BUFFER` in all: room for two connections with both buffers at `connection::BUFFER_LIMIT`, or many more grown less far, per shard. A connection grows its receive buffer only while its application reads quickly, and its send buffer only while its peer acknowledges quickly, but either may stop after, so that what it was granted then fills.
pub const BUFFER_MEMORY: usize = 32 * 1024 * 1024;

/// Output handed over to a socket, owned until it has been copied, or, if it was taken whole without copying (`ADOPT_AT`), until its bytes are acknowledged and no device transmits from them: any owner of bytes, which its caller can take back by downcasting.
///
/// While the socket owns it, `bytes` must return the same bytes, at the same address, unchanged: a device may read them where they are, without the socket, which never asks for them mutably. Owners that only safe code changes keep this, as changing bytes needs `&mut`; one that changes them through interior mutability or `unsafe`, or moves them, must not.
pub trait Output: Any + Send {
    fn bytes(&self) -> &[u8];
}

impl<T: AsRef<[u8]> + Any + Send> Output for T {
    fn bytes(&self) -> &[u8] {
        self.as_ref()
    }
}

pub type Owner = Box<dyn Output>;

/// A TCP socket's identity: its slot, and the generation that tells a reused slot's new socket from a closed one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SocketId {
    index: u32,
    generation: u32,
}

#[cfg(test)]
impl SocketId {
    /// An identity no socket has.
    pub(crate) fn default_for_tests() -> Self {
        Self {
            index: u32::MAX,
            generation: 0,
        }
    }
}

/// The direction of a shutdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shutdown {
    Read,
    Write,
    Both,
}

#[derive(Debug)]
enum Kind {
    Unconnected,
    Listening {
        backlog: usize,
        /// Connections established and waiting for `accept`.
        ready: VecDeque<u32>,
        /// Connections still being established.
        pending: usize,
    },
    Connection {
        connection: Box<Connection>,
        origin: Origin,
    },
}

/// Where a connection stands with the listener that answered its SYN, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    /// Opened by `connect`, or accepted.
    Owned,
    /// Being established, for this listener.
    Pending(u32),
    /// Established, waiting in this listener's ready queue.
    Ready(u32),
}

/// A socket's options, which its connection takes, and a listener's connections from it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// Nagle's algorithm off (`TCP_NODELAY`).
    pub nodelay: bool,
    /// Keep-alive probes on (`SO_KEEPALIVE`).
    pub keepalive: bool,
}

struct Socket {
    kind: Kind,
    /// The address the socket was bound to, by `bind`, `listen` or `connect`.
    bound: Option<SocketAddr>,
    /// Whether a handle still owns the socket; a connection without one finishes on its own.
    open: bool,
    settings: Settings,
    readers: Vec<Waiter>,
    writers: Vec<Waiter>,
    /// Counts the times its readers were taken, to be woken or dropped, once a reader has asked for it (`reader_epoch`): so that a reader that registered may see, without the stack, that its registration is still there, unwoken.
    reader_epoch: Option<Arc<AtomicU32>>,
    /// Owned output, and how much of the first has been copied already.
    submissions: VecDeque<Owner>,
    submitted: usize,
    /// The handle closed with owned output still to copy: the connection closes once it has been.
    closing: bool,
    /// Whether it is among the connections whose transmissions wait for `transmit_deferred`.
    deferred: bool,
}

impl core::fmt::Debug for Socket {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("Socket")
            .field("kind", &self.kind)
            .field("bound", &self.bound)
            .field("open", &self.open)
            .field("submissions", &self.submissions.len())
            .finish_non_exhaustive()
    }
}

impl Socket {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            bound: None,
            open: true,
            settings: Settings::default(),
            readers: Vec::new(),
            writers: Vec::new(),
            reader_epoch: None,
            submissions: VecDeque::new(),
            submitted: 0,
            closing: false,
            deferred: false,
        }
    }

    fn connection(&self) -> Result<&Connection, Error> {
        match &self.kind {
            Kind::Connection { connection, .. } => Ok(connection),
            _ => Err(Error::NotConnected),
        }
    }

    fn connection_mut(&mut self) -> Result<&mut Connection, Error> {
        match &mut self.kind {
            Kind::Connection { connection, .. } => Ok(connection),
            _ => Err(Error::NotConnected),
        }
    }
}

#[derive(Debug, Default)]
struct Slot {
    generation: u32,
    socket: Option<Socket>,
}

/// The room for connections above which the table shrinks when it is mostly empty.
const SHRINK_ABOVE: usize = 64;

/// The address pair that names a connection.
type Endpoints = (SocketAddr, SocketAddr);

/// The connections by address pair: each one's slot, found by the pair's hash, keyed so that a peer, which chooses its own address and port, cannot choose pairs whose hashes collide, as Linux keys its connection hash; asked of every segment received, twice, to steer it and to deliver it, where a tree's comparisons of address pairs cost more.
#[derive(Default)]
struct ConnectionTable {
    table: hashbrown::HashTable<(Endpoints, u32)>,
    key: [u64; 3],
}

impl ConnectionTable {
    /// Hash with `key`, making the table again under it if it has entries.
    fn rekey(&mut self, key: [u64; 3]) {
        self.key = key;
        let entries: Vec<_> = self.table.drain().collect();
        for (endpoints, index) in entries {
            self.insert(endpoints, index);
        }
    }

    /// The hash of `endpoints` under `key`: each address as two words, an IPv4 one in the first, and the ports, folded in by multiplication, which spreads every bit of each word over the hash. Each multiplier has a constant of its own beside the key, so that none is zero for a key of zeros, an unseeded table's, as an IPv4 address's second word would make it: a zero multiplier would hash every pair by its ports alone.
    fn hash(key: &[u64; 3], (local, remote): &Endpoints) -> u64 {
        fn words(address: &SocketAddr) -> [u64; 2] {
            match address.ip() {
                core::net::IpAddr::V4(ip) => [u64::from(u32::from(ip)), 0],
                core::net::IpAddr::V6(ip) => {
                    let bits = u128::from(ip);
                    [bits as u64, (bits >> 64) as u64]
                }
            }
        }
        fn fold(first: u64, second: u64) -> u64 {
            let product = u128::from(first) * u128::from(second);
            product as u64 ^ (product >> 64) as u64
        }
        let [local_low, local_high] = words(local);
        let [remote_low, remote_high] = words(remote);
        let ports = u64::from(local.port()) << 16
            | u64::from(remote.port())
            | u64::from(local.is_ipv6()) << 32;
        let hash = fold(
            local_low ^ key[0],
            local_high ^ key[1] ^ 0x243F_6A88_85A3_08D3,
        );
        let hash = fold(
            hash ^ remote_low,
            remote_high ^ key[2] ^ 0x1319_8A2E_0370_7345,
        );
        fold(hash ^ ports, key[0] ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn get(&self, endpoints: &Endpoints) -> Option<u32> {
        self.table
            .find(Self::hash(&self.key, endpoints), |(entry, _)| {
                entry == endpoints
            })
            .map(|&(_, index)| index)
    }

    fn contains(&self, endpoints: &Endpoints) -> bool {
        self.get(endpoints).is_some()
    }

    /// Name slot `index` by `endpoints`, which no other entry has: the table would hold both, and find either.
    fn insert(&mut self, endpoints: Endpoints, index: u32) {
        debug_assert!(!self.contains(&endpoints), "{endpoints:?} named twice");
        let key = self.key;
        self.table.insert_unique(
            Self::hash(&key, &endpoints),
            (endpoints, index),
            |(entry, _)| Self::hash(&key, entry),
        );
    }

    /// Forget `endpoints`, if they still name slot `index`, as a newer connection may have taken them since; returns whether they did. A table left with an eighth of its room used gives back half of it, as the table never shrinks itself, so that a shard that once held many connections does not keep their room.
    fn remove(&mut self, endpoints: &Endpoints, index: u32) -> bool {
        let removed = self
            .table
            .find_entry(Self::hash(&self.key, endpoints), |entry| {
                *entry == (*endpoints, index)
            })
            .map(|entry| entry.remove())
            .is_ok();
        if self.table.capacity() > SHRINK_ABOVE && self.table.len() < self.table.capacity() / 8 {
            let key = self.key;
            self.table
                .shrink_to(self.table.len() * 4, |(entry, _)| Self::hash(&key, entry));
        }
        removed
    }

    #[cfg(test)]
    fn capacity(&self) -> usize {
        self.table.capacity()
    }

    fn len(&self) -> usize {
        self.table.len()
    }
}

/// How the stack sends a segment: from the local address to the remote one, with the connection's segment size, into which a longer payload is cut (see `TcpSockets::set_burst`), returning `false` when the device has no room for it.
pub trait Emit: FnMut(SocketAddr, SocketAddr, &Header, &[Fragment<'_>], usize) -> bool {}
impl<F: FnMut(SocketAddr, SocketAddr, &Header, &[Fragment<'_>], usize) -> bool + ?Sized> Emit
    for F
{
}

#[derive(Default)]
pub struct TcpSockets {
    /// The budget for buffers' growth, if not `BUFFER_MEMORY`; and what the connections have been granted of it, kept as they grow and go, so that a grant costs nothing to count.
    buffer_memory: Option<usize>,
    granted: usize,
    slots: Vec<Slot>,
    free: Vec<u32>,
    /// The slots of the sockets bound to each port, while their handles are open.
    by_port: BTreeMap<u16, Vec<u32>>,
    connections: ConnectionTable,
    /// How many connections in `connections` use each local port, so that binding to port zero can avoid them at once.
    connection_ports: BTreeMap<u16, usize>,
    /// The generator choosing ephemeral ports, and the key that makes initial sequence numbers unpredictable.
    random: u64,
    /// The ephemeral ports this table chooses from: those whose remainder divided by the second is the first (see `set_partition`).
    partition: (u16, u16),
    /// The key that maps connections to shards, if they are not mapped by their local ports (see `set_flow_key`).
    flow_key: Option<FlowKey>,
    /// The most one emitted segment carries over a route with smaller segments, over IPv4 and over IPv6 (see `set_burst`).
    burst: [usize; 2],
    /// The segment sizes the device cuts bursts into, if it limits them (see `set_burst_sizes`).
    burst_sizes: Option<(usize, usize)>,
    key: [u64; 2],
    /// Connections that had segments to send when the device had no room: they try again when it has.
    blocked: Vec<u32>,
    /// Whether the transmissions that received segments call for wait for `transmit_deferred` (`defer_transmissions`), and the connections whose do.
    deferring: bool,
    deferred: Vec<u32>,
    /// No later than the earliest of the connections' deadlines: kept as connections set them, and made exact by `poll`, so that asking costs nothing. It may be early, when a deadline is put off or a connection goes, which costs a `poll` with nothing due.
    earliest: Option<u64>,
    wakers: Vec<Waker>,
    /// The last registration given an operation's wait (`Registration`).
    registrations: u64,
    released: Vec<Owner>,
    /// The chunks of owners, of connections gone, that a device still holds, released once it does not.
    held: Vec<Arc<Chunk>>,
    /// Resets sent for segments for no connection.
    pub(crate) resets: u64,
}

impl core::fmt::Debug for TcpSockets {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("TcpSockets")
            .field("slots", &self.slots)
            .field("connections", &self.connections.len())
            .field("blocked", &self.blocked)
            .finish_non_exhaustive()
    }
}

fn find(slots: &[Slot], id: SocketId) -> Result<&Socket, Error> {
    slots
        .get(id.index as usize)
        .filter(|slot| slot.generation == id.generation)
        .and_then(|slot| slot.socket.as_ref())
        .filter(|socket| socket.open)
        .ok_or(Error::InvalidSocket)
}

fn find_mut(slots: &mut [Slot], id: SocketId) -> Result<&mut Socket, Error> {
    slots
        .get_mut(id.index as usize)
        .filter(|slot| slot.generation == id.generation)
        .and_then(|slot| slot.socket.as_mut())
        .filter(|socket| socket.open)
        .ok_or(Error::InvalidSocket)
}

/// The socket in slot `index`, which a table names.
fn at(slots: &mut [Slot], index: u32) -> &mut Socket {
    slots[index as usize]
        .socket
        .as_mut()
        .expect("an index in the tables names a socket")
}

/// The shortest owned output taken whole, without copying it: shorter output is copied, as it costs less to copy than to keep apart, as a chunk of its own, which a segment's payload spans one fragment of, until acknowledged, and its owner with it.
pub(crate) const ADOPT_AT: usize = 16 * 1024;

/// Take owned output into the connection's send queue while it has room: an owner of `ADOPT_AT` bytes or more whole, without copying it, where it fits, and otherwise copied, as far as it fits, releasing the owners copied in full; and hand on the owners of adopted output the connection has released. Returns whether this took the last of it.
fn fill(
    connection: &mut Connection,
    submissions: &mut VecDeque<Owner>,
    submitted: &mut usize,
    released: &mut Vec<Owner>,
) -> bool {
    connection.take_released(released);
    let pending = !submissions.is_empty();
    while let Some(owner) = submissions.front() {
        let length = owner.bytes().len();
        if *submitted == 0 && length >= ADOPT_AT && connection.can_adopt(length) {
            let owner = submissions.pop_front().expect("the front was found above");
            connection.adopt(owner);
            continue;
        }
        let bytes = &owner.bytes()[*submitted..];
        match connection.write([bytes]) {
            Ok(written) => *submitted += written,
            // No room, or the connection cannot send: the owners wait, for room or for the writer to learn so and close.
            Err(_) => return false,
        }
        if *submitted < owner.bytes().len() {
            return false;
        }
        *submitted = 0;
        released.push(submissions.pop_front().expect("the front was found above"));
    }
    pending
}

/// An operation waiting on a socket, by its registration, which it forgets it by.
#[derive(Debug)]
struct Waiter {
    registration: Registration,
    waker: Waker,
}

/// An operation's wait on a socket (`TcpSockets::wait_readable`, `wait_writable`), which it is forgotten by if abandoned (`forget_waiter`): its own, so that forgetting one leaves the others' waits, even its task's, and no other operation's waker can be taken for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registration(u64);

/// The wakers of `waiters`, taken from them.
fn wakers_of(waiters: &mut Vec<Waiter>) -> impl Iterator<Item = Waker> + '_ {
    waiters.drain(..).map(|waiter| waiter.waker)
}

/// The wakers of the socket's readers, taken from them, its reader epoch advanced first if it has one, and it has readers. Only the stack's holder writes it, so a load and a store advance it, rather than an atomic increment; the store releases it to readers that look without the stack, who, if they miss it, are woken.
fn readers_of(socket: &mut Socket) -> impl Iterator<Item = Waker> + '_ {
    if !socket.readers.is_empty()
        && let Some(epoch) = &socket.reader_epoch
    {
        epoch.store(
            epoch.load(Ordering::Relaxed).wrapping_add(1),
            Ordering::Release,
        );
    }
    wakers_of(&mut socket.readers)
}

/// Have `waker` wake the operation of registration `previous` among `waiters`, if it is still there, cloned only if it wakes another task than the one it had; or else a new registration, numbered from `next`, the operation's wait in the other direction, among `others`, forgotten, as it now waits in this one.
fn register(
    waiters: &mut Vec<Waiter>,
    others: &mut Vec<Waiter>,
    next: &mut u64,
    waker: &Waker,
    previous: Option<Registration>,
) -> Registration {
    if let Some(previous) = previous {
        if let Some(waiter) = waiters
            .iter_mut()
            .find(|waiter| waiter.registration == previous)
        {
            if !waiter.waker.will_wake(waker) {
                waiter.waker = waker.clone();
            }
            return previous;
        }
        others.retain(|waiter| waiter.registration != previous);
    }
    *next += 1;
    let registration = Registration(*next);
    waiters.push(Waiter {
        registration,
        waker: waker.clone(),
    });
    registration
}

impl TcpSockets {
    /// Seed the ephemeral port generator and the initial sequence numbers' key, with random numbers.
    pub fn seed(&mut self, seed: [u64; 3]) {
        self.random = seed[0];
        self.key = [seed[1], seed[2]];
        // The connection table's key, derived from the sequence numbers' by SipHash under a name of its own, so that neither reveals the other, nor the ports' generator either.
        let derive = |word: u8| siphash(self.key, &[b'c', b'o', b'n', b'n', word]);
        self.connections.rekey([derive(0), derive(1), derive(2)]);
    }

    /// Let connections over IPv6 if `ipv6`, or else IPv4, over routes whose segments are smaller than `bytes`, emit segments of up to `bytes`, which the device cuts into segments of the connection's size (TCP segmentation offload; see `Connection::set_burst`). Connections made from then on take it.
    pub fn set_burst(&mut self, bytes: usize, ipv6: bool) {
        self.burst[usize::from(ipv6)] = bytes;
    }

    /// Let connections send bursts only while their segment size is at least the first of `sizes` and at most the second, as a device requires; or at any, if `None`. Connections made from then on take it.
    pub fn set_burst_sizes(&mut self, sizes: Option<(usize, usize)>) {
        self.burst_sizes = sizes;
    }

    /// The burst for connections from `local`.
    fn burst(&self, local: SocketAddr) -> usize {
        self.burst[usize::from(local.is_ipv6())]
    }

    /// Choose ephemeral ports only among those whose remainder divided by `count` is `index`, so that tables sharing a host's ports between them, one per shard, never choose the same one.
    pub fn set_partition(&mut self, index: u16, count: u16) {
        self.partition = (index, count);
    }

    /// Map connections to shards by `key` instead of by their local ports. Connecting then chooses an ephemeral port that maps the connection to this table's own shard.
    pub fn set_flow_key(&mut self, key: FlowKey) {
        self.flow_key = Some(key);
    }

    /// The shard that the flow key maps the connection between `local` and `remote` to, or `None` without a key.
    pub fn owner(&self, local: SocketAddr, remote: SocketAddr) -> Option<usize> {
        let count = usize::from(self.partition.1);
        self.flow_key
            .as_ref()
            .map(|key| key.shard(local, remote, count))
    }

    /// Whether there is no socket, nor a connection that is still finishing after its socket was closed.
    pub fn is_empty(&self) -> bool {
        self.free.len() == self.slots.len()
    }

    pub fn open(&mut self) -> SocketId {
        let index = self.free.pop().unwrap_or_else(|| {
            self.slots.push(Slot::default());
            (self.slots.len() - 1) as u32
        });
        let slot = &mut self.slots[index as usize];
        slot.socket = Some(Socket::new(Kind::Unconnected));
        SocketId {
            index,
            generation: slot.generation,
        }
    }

    fn release_slot(&mut self, index: u32) {
        let slot = &mut self.slots[index as usize];
        let mut socket = slot.socket.take().expect("a released slot holds a socket");
        if let Kind::Connection { connection, .. } = &mut socket.kind {
            self.granted -= connection.grown();
            // Its adopted output released, as far as no device holds it, and the rest once none does.
            connection.discard_sending(&mut self.held);
            connection.take_released(&mut self.released);
        }
        self.wakers.extend(readers_of(&mut socket));
        self.released.extend(socket.submissions);
        self.wakers
            .extend(socket.writers.into_iter().map(|waiter| waiter.waker));
        slot.generation = slot.generation.wrapping_add(1);
        self.free.push(index);
        self.blocked.retain(|&blocked| blocked != index);
        self.deferred.retain(|&deferred| deferred != index);
    }

    // Binding.

    fn port_is_free(&self, address: IpAddr, port: u16) -> bool {
        self.by_port.get(&port).is_none_or(|indices| {
            indices.iter().all(|&index| {
                let bound = self.slots[index as usize]
                    .socket
                    .as_ref()
                    .and_then(|socket| socket.bound);
                bound.is_none_or(|bound| !address::overlaps(address, bound.ip()))
            })
        })
    }

    fn next_random(&mut self) -> u64 {
        self.random = self.random.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.random;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A free ephemeral port, searched for from a random one (RFC 6056, section 3.3.2). For a connection, from `source` to `remote`, the port must not be in use by a connection to the same peer either, such as one waiting out TIME-WAIT; for a binding, by any connection.
    fn ephemeral_port(
        &mut self,
        address: IpAddr,
        connection: Option<(IpAddr, SocketAddr)>,
    ) -> Result<u16, Error> {
        let count = u32::from(EPHEMERAL_PORTS.end() - EPHEMERAL_PORTS.start()) + 1;
        let offset = (self.next_random() % u64::from(count)) as u32;
        let (index, modulus) = self.partition;
        (0..count)
            .map(|step| EPHEMERAL_PORTS.start() + ((offset + step) % count) as u16)
            .find(|&port| {
                let owner = connection
                    .and_then(|(source, remote)| self.owner(SocketAddr::new(source, port), remote));
                owner.map_or(port % modulus.max(1) == index, |owner| {
                    owner == usize::from(index)
                }) && self.port_is_free(address, port)
                    && match connection {
                        Some((source, remote)) => !self
                            .connections
                            .contains(&(SocketAddr::new(source, port), remote)),
                        // A port bound now may connect anywhere later: none that a connection uses, such as one waiting out TIME-WAIT, as Linux's bind table holds them.
                        None => !self.connection_ports.contains_key(&port),
                    }
            })
            .ok_or(Error::PortsExhausted)
    }

    /// Enter a connection in the connection table.
    fn link(&mut self, endpoints: Endpoints, index: u32) {
        self.connections.insert(endpoints, index);
        *self.connection_ports.entry(endpoints.0.port()).or_default() += 1;
    }

    /// Remove the connection in slot `index` from the connection table, if the table still names it there: a newer connection may have taken its addresses since it finished.
    fn unlink(&mut self, endpoints: Endpoints, index: u32) {
        if !self.connections.remove(&endpoints, index) {
            return;
        }
        let port = endpoints.0.port();
        let count = self
            .connection_ports
            .get_mut(&port)
            .expect("a linked connection's port is counted");
        *count -= 1;
        if *count == 0 {
            self.connection_ports.remove(&port);
        }
    }

    /// Record the socket's binding.
    fn record_binding(&mut self, id: SocketId, local: SocketAddr) {
        at(&mut self.slots, id.index).bound = Some(local);
        self.by_port.entry(local.port()).or_default().push(id.index);
    }

    /// Bind the socket to `address`, choosing an ephemeral port for port zero. The caller checks that the address is this host's.
    pub fn bind(&mut self, id: SocketId, address: SocketAddr) -> Result<SocketAddr, Error> {
        let socket = find(&self.slots, id)?;
        if socket.bound.is_some() || !matches!(socket.kind, Kind::Unconnected) {
            return Err(Error::AddressInUse);
        }
        let port = match address.port() {
            0 => self.ephemeral_port(address.ip(), None)?,
            port if self.port_is_free(address.ip(), port) => port,
            _ => return Err(Error::AddressInUse),
        };
        let local = SocketAddr::new(address.ip(), port);
        self.record_binding(id, local);
        Ok(local)
    }

    pub fn local_address(&self, id: SocketId) -> Result<Option<SocketAddr>, Error> {
        let socket = find(&self.slots, id)?;
        Ok(match &socket.kind {
            Kind::Connection { connection, .. } => Some(connection.local),
            _ => socket.bound,
        })
    }

    pub fn peer_address(&self, id: SocketId) -> Result<SocketAddr, Error> {
        Ok(find(&self.slots, id)?.connection()?.remote)
    }

    // Listening and accepting.

    /// Listen for connections, binding to an ephemeral port on every address, of both families, first if the socket is unbound. At most `backlog` connections wait to be accepted, or are being established.
    pub fn listen(&mut self, id: SocketId, backlog: usize) -> Result<(), Error> {
        let socket = find(&self.slots, id)?;
        match socket.kind {
            Kind::Connection { .. } => return Err(Error::AlreadyConnected),
            Kind::Listening { .. } => {}
            Kind::Unconnected if socket.bound.is_none() => {
                self.bind(id, SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0))?;
            }
            Kind::Unconnected => {}
        }
        let backlog = backlog.max(1);
        let socket = at(&mut self.slots, id.index);
        match &mut socket.kind {
            Kind::Listening {
                backlog: current, ..
            } => *current = backlog,
            kind => {
                *kind = Kind::Listening {
                    backlog,
                    ready: VecDeque::new(),
                    pending: 0,
                };
            }
        }
        Ok(())
    }

    /// Take an established connection from a listener, as a new socket, with its peer's address.
    pub fn accept(&mut self, id: SocketId) -> Result<(SocketId, SocketAddr), Error> {
        let Kind::Listening { ready, .. } = &mut find_mut(&mut self.slots, id)?.kind else {
            return Err(Error::NotConnected);
        };
        let index = ready.pop_front().ok_or(Error::WouldBlock)?;
        let generation = self.slots[index as usize].generation;
        let socket = at(&mut self.slots, index);
        socket.open = true;
        let Kind::Connection { connection, origin } = &mut socket.kind else {
            unreachable!("a listener's ready queue holds connections");
        };
        *origin = Origin::Owned;
        Ok((SocketId { index, generation }, connection.remote))
    }

    // Connecting.

    /// Start connecting to `remote` from `source`, this host's address on the route there, over which segments carry at most `segment_limit` bytes. The socket keeps its bound address, or is bound to an ephemeral port; bound to an address of the other family, or to IPv4's wildcard for an IPv6 peer, it cannot reach `remote`. The handshake proceeds as the stack transmits; `connected` tells when it finishes.
    pub fn connect(
        &mut self,
        id: SocketId,
        remote: SocketAddr,
        source: IpAddr,
        segment_limit: usize,
        now: u64,
        emit: &mut (impl Emit + ?Sized),
    ) -> Result<(), Error> {
        let socket = find(&self.slots, id)?;
        match socket.kind {
            Kind::Unconnected => {}
            _ => return Err(Error::AlreadyConnected),
        }
        if let Some(bound) = socket.bound
            && !address::reaches(bound.ip(), source)
        {
            return Err(Error::Unreachable);
        }
        let bound = match socket.bound {
            Some(bound) => bound,
            None => {
                let unspecified = address::unspecified(source);
                let port = self.ephemeral_port(unspecified, Some((source, remote)))?;
                let local = SocketAddr::new(unspecified, port);
                self.record_binding(id, local);
                local
            }
        };
        let local = SocketAddr::new(
            if bound.ip().is_unspecified() {
                source
            } else {
                bound.ip()
            },
            bound.port(),
        );
        if self.connections.contains(&(local, remote)) {
            return Err(Error::AddressInUse);
        }
        // The peer's replies would go to the shard that owns the connection.
        if self
            .owner(local, remote)
            .is_some_and(|owner| owner != usize::from(self.partition.0))
        {
            return Err(Error::AddressNotAvailable);
        }
        let initial = self.initial_sequence(local, remote, now);
        let offset = self.timestamp_offset(local, remote);
        let burst = self.burst(local);
        let socket = at(&mut self.slots, id.index);
        let mut connection = Connection::connect(local, remote, initial, segment_limit);
        connection.set_timestamp_offset(offset);
        if burst > segment_limit {
            connection.set_burst(burst);
            connection.set_burst_sizes(self.burst_sizes);
        }
        connection.set_nodelay(socket.settings.nodelay);
        connection.set_keepalive(socket.settings.keepalive, now);
        socket.kind = Kind::Connection {
            connection: Box::new(connection),
            origin: Origin::Owned,
        };
        self.link((local, remote), id.index);
        self.transmit(id.index, now, emit);
        Ok(())
    }

    /// An initial sequence number: a clock ticking every four microseconds, plus a keyed hash of the connection's addresses (RFC 6528).
    fn initial_sequence(&self, local: SocketAddr, remote: SocketAddr, now: u64) -> Sequence {
        Sequence((now / 4_000) as u32) + self.keyed(local, remote, 0) as u32
    }

    /// A connection's timestamp clock's offset: the same keyed hash of its addresses, kept apart from the initial sequence number's by its last byte, so that neither tells anything of the other, nor of the machine's clock (RFC 7323, section 5.4); the same for the same addresses, so that a new incarnation's timestamps follow the last one's.
    fn timestamp_offset(&self, local: SocketAddr, remote: SocketAddr) -> u32 {
        self.keyed(local, remote, 1) as u32
    }

    /// A keyed hash of a connection's addresses, for the purpose `domain` names.
    fn keyed(&self, local: SocketAddr, remote: SocketAddr, domain: u8) -> u64 {
        let mut message = [0; 37];
        let mut length = 0;
        for address in [local, remote] {
            let octets = match address.ip() {
                IpAddr::V4(ip) => ip.to_ipv6_mapped().octets(),
                IpAddr::V6(ip) => ip.octets(),
            };
            message[length..length + 16].copy_from_slice(&octets);
            message[length + 16..length + 18].copy_from_slice(&address.port().to_be_bytes());
            length += 18;
        }
        message[length] = domain;
        siphash(self.key, &message)
    }

    /// Whether the socket's connection has finished its handshake: `Ok(false)` while it continues, the error if it failed.
    pub fn connected(&self, id: SocketId) -> Result<bool, Error> {
        find(&self.slots, id)?.connection()?.connected()
    }

    // Reading and writing.

    /// Read from the connection into `buffers` in turn (see `Connection::read`).
    pub fn read<'a>(
        &mut self,
        id: SocketId,
        buffers: impl IntoIterator<Item = &'a mut [u8]>,
        peek: bool,
        now: u64,
        emit: &mut (impl Emit + ?Sized),
    ) -> Result<usize, Error> {
        let read = find_mut(&mut self.slots, id)?
            .connection_mut()?
            .read(buffers, peek);
        // Reading may open the window, which the peer must hear of.
        if matches!(read, Ok(count) if count > 0 && !peek) {
            self.transmit(id.index, now, emit);
        }
        read
    }

    /// Lend the connection's buffered data to `take` (see `Connection::read_with`).
    pub fn read_with(
        &mut self,
        id: SocketId,
        take: impl FnMut(&[u8]) -> usize,
        now: u64,
        emit: &mut (impl Emit + ?Sized),
    ) -> Result<usize, Error> {
        let read = find_mut(&mut self.slots, id)?
            .connection_mut()?
            .read_with(take);
        // As in `read`.
        if matches!(read, Ok(count) if count > 0) {
            self.transmit(id.index, now, emit);
        }
        read
    }

    /// Write what fits of the concatenation of `pieces` (see `Connection::write`), after any owned output before it.
    pub fn write<'a>(
        &mut self,
        id: SocketId,
        pieces: impl IntoIterator<Item = &'a [u8]>,
        now: u64,
        emit: &mut (impl Emit + ?Sized),
    ) -> Result<usize, Error> {
        let socket = find_mut(&mut self.slots, id)?;
        if !socket.submissions.is_empty() {
            return Err(Error::WouldBlock);
        }
        let written = socket.connection_mut()?.write(pieces)?;
        self.transmit(id.index, now, emit);
        Ok(written)
    }

    /// Hand over owned output, to be sent after what was handed over before it. Fails, returning it, if the socket cannot send.
    pub fn submit(
        &mut self,
        id: SocketId,
        owner: Owner,
        now: u64,
        emit: &mut (impl Emit + ?Sized),
    ) -> Result<(), (Error, Owner)> {
        let socket = match find_mut(&mut self.slots, id) {
            Ok(socket) => socket,
            Err(error) => return Err((error, owner)),
        };
        // A write of nothing shows whether the connection can send at all.
        if let Err(
            error @ (Error::NotConnected
            | Error::BrokenPipe
            | Error::ConnectionReset
            | Error::ConnectionRefused
            | Error::TimedOut),
        ) = socket
            .connection_mut()
            .and_then(|connection| connection.write([]))
        {
            return Err((error, owner));
        }
        socket.submissions.push_back(owner);
        self.transmit(id.index, now, emit);
        Ok(())
    }

    /// Whether every owned output has been copied for sending: `Ok(true)` when it has, the connection's error if it failed first.
    pub fn flushed(&self, id: SocketId) -> Result<bool, Error> {
        let socket = find(&self.slots, id)?;
        if socket.submissions.is_empty() {
            return Ok(true);
        }
        // Only a connection takes owned output.
        match socket.connection().map(Connection::error) {
            Ok(Some(error)) => Err(error),
            _ => Ok(false),
        }
    }

    /// Abandon the owned output not yet copied, releasing its owners. What was copied of a partly copied owner is in the send buffer, and is still sent.
    pub fn cancel_submissions(&mut self, id: SocketId) -> Result<(), Error> {
        let socket = find_mut(&mut self.slots, id)?;
        socket.submitted = 0;
        let cancelled: Vec<Owner> = socket.submissions.drain(..).collect();
        self.released.extend(cancelled);
        Ok(())
    }

    pub fn readable(&self, id: SocketId) -> Result<bool, Error> {
        let socket = find(&self.slots, id)?;
        Ok(match &socket.kind {
            Kind::Unconnected => true,
            Kind::Listening { ready, .. } => !ready.is_empty(),
            Kind::Connection { connection, .. } => connection.readable(),
        })
    }

    /// Shut down reading, writing or both. Writing is shut down after the owned output already handed over.
    pub fn shutdown(
        &mut self,
        id: SocketId,
        how: Shutdown,
        now: u64,
        emit: &mut (impl Emit + ?Sized),
    ) -> Result<(), Error> {
        let socket = find_mut(&mut self.slots, id)?;
        let pending = !socket.submissions.is_empty();
        let connection = socket.connection_mut()?;
        if matches!(how, Shutdown::Read | Shutdown::Both) {
            connection.shutdown_read();
        }
        if matches!(how, Shutdown::Write | Shutdown::Both) {
            if pending {
                // Reading, if shut down too, is shut down all the same: its readers are woken to find the end, as they would be by the transmission below.
                if how == Shutdown::Both {
                    self.wake(id.index, false);
                }
                return Err(Error::WouldBlock);
            }
            connection.shutdown_write();
        }
        self.transmit(id.index, now, emit);
        Ok(())
    }

    /// Set a socket's options at `now`, and its connection's, if it has one.
    pub fn set_settings(
        &mut self,
        id: SocketId,
        settings: Settings,
        now: u64,
        emit: &mut (impl Emit + ?Sized),
    ) -> Result<(), Error> {
        let socket = find_mut(&mut self.slots, id)?;
        socket.settings = settings;
        if let Kind::Connection { connection, .. } = &mut socket.kind {
            connection.set_nodelay(settings.nodelay);
            connection.set_keepalive(settings.keepalive, now);
            // Data that Nagle's algorithm held may go now, and keep-alive's deadline is taken.
            self.transmit(id.index, now, emit);
        }
        Ok(())
    }

    pub fn settings(&self, id: SocketId) -> Result<Settings, Error> {
        Ok(find(&self.slots, id)?.settings)
    }

    // Waiting.

    /// Wake `waker` when the socket may be readable: data, the end of it, or an error for a connection; a connection to accept for a listener. `previous` is the operation's registration if it has one, as a pending operation polled again has, which it keeps, its waker replaced if it changed. Returns its registration.
    pub fn wait_readable(
        &mut self,
        id: SocketId,
        waker: &Waker,
        previous: Option<Registration>,
    ) -> Result<Registration, Error> {
        let socket = find_mut(&mut self.slots, id)?;
        Ok(register(
            &mut socket.readers,
            &mut socket.writers,
            &mut self.registrations,
            waker,
            previous,
        ))
    }

    /// Wake `waker` when the socket may be writable, the owned output may have been copied, or the handshake may have finished; with a registration as `wait_readable`'s.
    pub fn wait_writable(
        &mut self,
        id: SocketId,
        waker: &Waker,
        previous: Option<Registration>,
    ) -> Result<Registration, Error> {
        let socket = find_mut(&mut self.slots, id)?;
        Ok(register(
            &mut socket.writers,
            &mut socket.readers,
            &mut self.registrations,
            waker,
            previous,
        ))
    }

    /// The socket's reader epoch, made if it has none: it advances whenever the socket's readers are taken, to be woken or, as the socket is closed or released, dropped. A reader that registered, and read the epoch then, holding the stack, finds it unchanged later only while its registration is still there, unwoken, and so may wait on without the stack. Neither forgetting a registration (`forget_waiter`) nor moving it to the writers (`wait_writable` with it as `previous`) advances it, as only the operation that registered does either.
    pub fn reader_epoch(&mut self, id: SocketId) -> Result<Arc<AtomicU32>, Error> {
        let socket = find_mut(&mut self.slots, id)?;
        Ok(socket
            .reader_epoch
            .get_or_insert_with(|| Arc::new(AtomicU32::new(0)))
            .clone())
    }

    /// Forget the wait `registration` of an operation that has been abandoned.
    pub fn forget_waiter(&mut self, id: SocketId, registration: Registration) {
        if let Ok(socket) = find_mut(&mut self.slots, id) {
            socket
                .readers
                .retain(|waiter| waiter.registration != registration);
            socket
                .writers
                .retain(|waiter| waiter.registration != registration);
        }
    }

    /// How many operations wait on the socket.
    pub fn waiters(&self, id: SocketId) -> Result<usize, Error> {
        let socket = find(&self.slots, id)?;
        Ok(socket.readers.len() + socket.writers.len())
    }

    /// Take the wakers of every waiting operation, so that they look again.
    pub fn take_all_waiters(&mut self) -> Vec<Waker> {
        let mut wakers = core::mem::take(&mut self.wakers);
        for socket in self
            .slots
            .iter_mut()
            .filter_map(|slot| slot.socket.as_mut())
        {
            wakers.extend(readers_of(socket));
            wakers.extend(wakers_of(&mut socket.writers));
        }
        wakers
    }

    /// Take the wakers of operations that may now proceed, and the owners of output that has been copied or abandoned, for the caller to wake and drop once it has released the stack.
    pub fn take_effects(&mut self, wakers: &mut Vec<Waker>, released: &mut Vec<Owner>) {
        if !self.held.is_empty() {
            release_held(&mut self.held, &mut self.released);
        }
        wakers.append(&mut self.wakers);
        released.append(&mut self.released);
    }

    /// Wake whoever waits on the socket and may proceed: readers if it is readable; writers if it is writable after its owned output, if the last of that output was just copied (`drained`), which those waiting to flush or shut down wait for, or if the connection failed.
    fn wake(&mut self, index: u32, drained: bool) {
        let socket = at(&mut self.slots, index);
        let (readable, writable) = match &socket.kind {
            Kind::Connection { connection, .. } => (
                connection.readable(),
                drained
                    || socket.submissions.is_empty() && connection.writable()
                    || connection.error().is_some(),
            ),
            Kind::Listening { ready, .. } => (!ready.is_empty(), false),
            Kind::Unconnected => {
                unreachable!("only connections and listeners have waiters to wake")
            }
        };
        if readable {
            self.wakers.extend(readers_of(socket));
        }
        if writable {
            self.wakers.extend(wakers_of(&mut socket.writers));
        }
    }

    // Closing.

    /// Close the socket's handle. A connection finishes on its own (see `Connection::close`); a listener resets the connections nobody accepted.
    pub fn close(
        &mut self,
        id: SocketId,
        now: u64,
        emit: &mut (impl Emit + ?Sized),
    ) -> Result<(), Error> {
        let socket = find_mut(&mut self.slots, id)?;
        socket.open = false;
        let bound = socket.bound.take();
        self.wakers.extend(readers_of(socket));
        self.wakers.extend(wakers_of(&mut socket.writers));
        if let Some(bound) = bound
            && let Some(indices) = self.by_port.get_mut(&bound.port())
        {
            indices.retain(|&index| index != id.index);
            if indices.is_empty() {
                self.by_port.remove(&bound.port());
            }
        }
        let socket = at(&mut self.slots, id.index);
        match &mut socket.kind {
            Kind::Unconnected => self.release_slot(id.index),
            Kind::Listening { .. } => {
                // The connections nobody accepted are reset.
                let orphans: Vec<u32> = self
                    .slots
                    .iter()
                    .enumerate()
                    .filter_map(|(index, slot)| {
                        match slot.socket.as_ref().map(|socket| &socket.kind) {
                            Some(Kind::Connection {
                                origin: Origin::Pending(listener) | Origin::Ready(listener),
                                ..
                            }) if *listener == id.index => Some(index as u32),
                            _ => None,
                        }
                    })
                    .collect();
                self.release_slot(id.index);
                for orphan in orphans {
                    let Kind::Connection { connection, origin } =
                        &mut at(&mut self.slots, orphan).kind
                    else {
                        unreachable!("found among the listener's connections above");
                    };
                    connection.abort();
                    *origin = Origin::Owned;
                    self.transmit(orphan, now, emit);
                }
            }
            Kind::Connection { connection, .. } => {
                // Owned output already handed over is sent before the FIN, as data written before a close is.
                if socket.submissions.is_empty() {
                    connection.close(now);
                } else {
                    connection.orphan();
                    socket.closing = true;
                }
                self.transmit(id.index, now, emit);
            }
        }
        Ok(())
    }

    // Segments.

    /// The listener that connections to `local` reach: one bound to its address, or else to its family's wildcard, or else to IPv6's, taking IPv4 too (`address::closeness`).
    fn listener(&self, local: SocketAddr) -> Option<u32> {
        let indices = self.by_port.get(&local.port())?;
        indices
            .iter()
            .filter_map(|&index| {
                let socket = self.slots[index as usize]
                    .socket
                    .as_ref()
                    .expect("`by_port` lists open sockets");
                let bound = socket.bound.expect("`by_port` lists bound sockets").ip();
                (matches!(socket.kind, Kind::Listening { .. })
                    && address::covers(bound, local.ip()))
                .then(|| (address::closeness(bound, local.ip()), index))
            })
            .max_by_key(|&(closeness, _)| closeness)
            .map(|(_, index)| index)
    }

    /// Whether a socket listens for connections to `local`.
    pub fn listens(&self, local: SocketAddr) -> bool {
        self.listener(local).is_some()
    }

    /// Whether the table has a connection between `local` and `remote`, in any state, including one waiting out TIME-WAIT.
    pub fn has_connection(&self, local: SocketAddr, remote: SocketAddr) -> bool {
        self.connections.contains(&(local, remote))
    }

    /// Grant a connection's buffers the growth they ask for, as far as `BUFFER_MEMORY`, the most that this table's connections' buffers may have grown beyond `BUFFER` in all, allows: so that readers that slow down, or peers that stop acknowledging, after the buffers grew cannot hold more than that between them.
    fn grant(&mut self, index: u32) {
        let room = self
            .buffer_memory
            .unwrap_or(BUFFER_MEMORY)
            .saturating_sub(self.granted);
        let Kind::Connection { connection, .. } = &mut at(&mut self.slots, index).kind else {
            unreachable!("the caller found a connection");
        };
        let granted = connection.growth().min(room);
        connection.grant(granted);
        self.granted += granted;
    }

    /// Handle a segment from `remote` to `local`, whose route back carries segments of at most `segment_limit` bytes.
    #[allow(clippy::too_many_arguments)]
    pub fn receive(
        &mut self,
        local: SocketAddr,
        remote: SocketAddr,
        segment: &Header,
        payload: &[u8],
        segment_limit: usize,
        now: u64,
        emit: &mut (impl Emit + ?Sized),
    ) {
        if let Some(index) = self.connections.get(&(local, remote)) {
            let socket = at(&mut self.slots, index);
            let open = socket.open;
            let Kind::Connection { connection, .. } = &mut socket.kind else {
                unreachable!("the connection table names connections");
            };
            if open || !connection.accepts_new_syn(segment) {
                connection.receive(segment, payload, now);
                let at_once = connection.acknowledges_at_once();
                if connection.growth() > 0 {
                    self.grant(index);
                }
                // As Linux's GRO merges segments, but delivers at once one that ends what its sender wrote, or opens, finishes or resets the connection: so that a request is answered while its connection is still at hand.
                let ends = segment
                    .flags
                    .intersects(Flags::PSH | Flags::FIN | Flags::RST | Flags::SYN);
                if self.deferring && !at_once && !ends {
                    let socket = at(&mut self.slots, index);
                    if !core::mem::replace(&mut socket.deferred, true) {
                        self.deferred.push(index);
                    }
                    return;
                }
                self.transmit(index, now, emit);
                return;
            }
            // A new connection takes the addresses of one that a closed socket left waiting out TIME-WAIT (RFC 6191): the old one is forgotten, and the SYN goes to the listener.
            self.unlink((local, remote), index);
            self.release_slot(index);
        }
        let flags = segment.flags;
        if flags.contains(Flags::RST) {
            return;
        }
        match self.listener(local) {
            Some(listener) if flags.contains(Flags::SYN) && !flags.contains(Flags::ACK) => {
                self.answer_syn(listener, local, remote, segment, segment_limit, now, emit)
            }
            // A segment for no connection draws a reset (RFC 9293, section 3.10.7.1), except at a listener, where only an acknowledgment does (section 3.10.7.2).
            Some(_) if !flags.contains(Flags::ACK) => {}
            _ => {
                let reset = if flags.contains(Flags::ACK) {
                    Header {
                        sequence: segment.acknowledgment,
                        flags: Flags::RST,
                        ..Header::default()
                    }
                } else {
                    let length = payload.len()
                        + usize::from(flags.contains(Flags::SYN))
                        + usize::from(flags.contains(Flags::FIN));
                    Header {
                        acknowledgment: segment.sequence + length as u32,
                        flags: Flags::RST | Flags::ACK,
                        ..Header::default()
                    }
                };
                let reset = Header {
                    source_port: local.port(),
                    destination_port: remote.port(),
                    ..reset
                };
                self.resets += 1;
                emit(local, remote, &reset, &[], segment_limit);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn answer_syn(
        &mut self,
        listener: u32,
        local: SocketAddr,
        remote: SocketAddr,
        syn: &Header,
        segment_limit: usize,
        now: u64,
        emit: &mut (impl Emit + ?Sized),
    ) {
        let socket = at(&mut self.slots, listener);
        let settings = socket.settings;
        let Kind::Listening {
            backlog,
            ready,
            pending,
        } = &mut socket.kind
        else {
            unreachable!("the caller found a listener");
        };
        // A full backlog, or too many connections being established, drops the SYN; the peer sends it again later.
        if ready.len() >= *backlog || *pending >= HALF_OPEN_LIMIT {
            return;
        }
        *pending += 1;
        let initial = self.initial_sequence(local, remote, now);
        let mut connection = Connection::accept(local, remote, syn, initial, segment_limit, now);
        connection.set_timestamp_offset(self.timestamp_offset(local, remote));
        let burst = self.burst(local);
        if burst > segment_limit {
            connection.set_burst(burst);
            connection.set_burst_sizes(self.burst_sizes);
        }
        connection.set_nodelay(settings.nodelay);
        connection.set_keepalive(settings.keepalive, now);
        let index = self.free.pop().unwrap_or_else(|| {
            self.slots.push(Slot::default());
            (self.slots.len() - 1) as u32
        });
        let mut socket = Socket::new(Kind::Connection {
            connection: Box::new(connection),
            origin: Origin::Pending(listener),
        });
        // Nobody owns it until it is accepted.
        socket.open = false;
        socket.settings = settings;
        self.slots[index as usize].socket = Some(socket);
        self.link((local, remote), index);
        self.transmit(index, now, emit);
    }

    /// Transmit what the connection in slot `index` has to send, then act on its state: hand it to its listener once established, wake its waiters, and forget it once finished and unowned.
    fn transmit(&mut self, index: u32, now: u64, emit: &mut (impl Emit + ?Sized)) {
        let socket = at(&mut self.slots, index);
        let Kind::Connection { connection, origin } = &mut socket.kind else {
            unreachable!("only connections transmit");
        };
        let drained = fill(
            connection,
            &mut socket.submissions,
            &mut socket.submitted,
            &mut self.released,
        );
        if socket.closing && socket.submissions.is_empty() {
            socket.closing = false;
            connection.close(now);
        }
        let (local, remote) = (connection.local, connection.remote);
        let segment_size = connection.segment_size();
        let mut blocked = false;
        connection.transmit(now, &mut |header, payload| {
            let sent = emit(local, remote, header, payload, segment_size);
            blocked |= !sent;
            sent
        });
        // Every change to a connection's timers is followed by its transmission.
        if let Some(deadline) = connection.next_deadline() {
            self.earliest = Some(
                self.earliest
                    .map_or(deadline, |earliest| earliest.min(deadline)),
            );
        }
        if blocked && !self.blocked.contains(&index) {
            self.blocked.push(index);
        }
        if let Origin::Pending(listener) = *origin {
            match connection.connected() {
                Ok(false) => {}
                Ok(true) => {
                    *origin = Origin::Ready(listener);
                    let Kind::Listening { ready, pending, .. } =
                        &mut at(&mut self.slots, listener).kind
                    else {
                        unreachable!(
                            "a pending connection's listener is listening: closing it forgets its connections"
                        );
                    };
                    *pending -= 1;
                    ready.push_back(index);
                    self.wake(listener, false);
                }
                Err(_) => {
                    *origin = Origin::Owned;
                    let Kind::Listening { pending, .. } = &mut at(&mut self.slots, listener).kind
                    else {
                        unreachable!(
                            "a pending connection's listener is listening: closing it forgets its connections"
                        );
                    };
                    *pending -= 1;
                }
            }
        }
        self.wake(index, drained);
        self.settle(index);
    }

    /// Forget the connection in slot `index` if it has finished, nobody owns it, and no listener holds it for `accept`.
    fn settle(&mut self, index: u32) {
        let socket = at(&mut self.slots, index);
        let Kind::Connection {
            connection,
            origin: Origin::Owned,
        } = &socket.kind
        else {
            return;
        };
        if !connection.is_finished() {
            return;
        }
        // A finished connection's addresses are free for new connections, even while its socket stays open to report how it ended.
        let endpoints = (connection.local, connection.remote);
        let open = socket.open;
        self.unlink(endpoints, index);
        if !open {
            self.release_slot(index);
        }
    }

    /// Transmit again for the connections that found the device full, now that it may have room.
    pub fn retry_blocked(&mut self, now: u64, emit: &mut (impl Emit + ?Sized)) {
        for index in core::mem::take(&mut self.blocked) {
            self.transmit(index, now, emit);
        }
    }

    /// Hold back the transmissions that received segments call for until `transmit_deferred`, for a batch of frames received together, so that a connection given many of its segments acknowledges them all in one, as Linux's does, whose drivers merge a batch's segments before TCP sees them (GRO); but not a segment that ends what its sender wrote, or opens, finishes or resets the connection, which, as GRO does, goes on at once, nor what a connection acknowledges at once (`Connection::acknowledges_at_once`).
    pub fn defer_transmissions(&mut self) {
        self.deferring = true;
    }

    /// Transmit for the connections whose transmissions were held back, and hold back no more.
    pub fn transmit_deferred(&mut self, now: u64, emit: &mut (impl Emit + ?Sized)) {
        self.deferring = false;
        for index in core::mem::take(&mut self.deferred) {
            at(&mut self.slots, index).deferred = false;
            self.transmit(index, now, emit);
        }
    }

    /// Whether some connection waits for room on the device.
    pub fn is_blocked(&self) -> bool {
        !self.blocked.is_empty()
    }

    /// The connections, by slot.
    fn connections(&self) -> impl Iterator<Item = (u32, &Connection)> {
        self.slots.iter().enumerate().filter_map(|(index, slot)| {
            match slot.socket.as_ref().map(|socket| &socket.kind) {
                Some(Kind::Connection { connection, .. }) => Some((index as u32, &**connection)),
                _ => None,
            }
        })
    }

    /// Run the timers due at `now`, and transmit what they call for.
    pub fn poll(&mut self, now: u64, emit: &mut (impl Emit + ?Sized)) {
        let due: Vec<u32> = self
            .connections()
            .filter(|(_, connection)| {
                connection
                    .next_deadline()
                    .is_some_and(|deadline| deadline <= now)
            })
            .map(|(index, _)| index)
            .collect();
        for index in due {
            let Kind::Connection { connection, .. } = &mut at(&mut self.slots, index).kind else {
                unreachable!("found among the connections above");
            };
            connection.poll(now);
            self.transmit(index, now, emit);
        }
        self.earliest = self
            .connections()
            .filter_map(|(_, connection)| connection.next_deadline())
            .min();
    }

    /// Budget `bytes` for buffers' growth, rather than `BUFFER_MEMORY`.
    #[cfg(test)]
    #[cfg_attr(
        not(feature = "ipv4"),
        expect(dead_code, reason = "used by IPv4's stack tests")
    )]
    pub(crate) fn budget_buffer_memory(&mut self, bytes: usize) {
        self.buffer_memory = Some(bytes);
    }

    /// What the table counts as granted, and what its connections have grown by, which should be the same.
    #[cfg(test)]
    #[cfg_attr(
        not(feature = "ipv4"),
        expect(dead_code, reason = "used by IPv4's stack tests")
    )]
    pub(crate) fn granted(&self) -> (usize, usize) {
        let grown = self
            .connections()
            .map(|(_, connection)| connection.grown())
            .sum();
        (self.granted, grown)
    }

    /// How far a connection's buffers have grown beyond `connection::BUFFER`.
    #[cfg(test)]
    #[cfg_attr(
        not(feature = "ipv4"),
        expect(dead_code, reason = "used by IPv4's stack tests")
    )]
    pub(crate) fn grown(&self, id: SocketId) -> usize {
        find(&self.slots, id)
            .and_then(|socket| socket.connection())
            .map(|connection| connection.grown())
            .expect("a connection")
    }

    /// The earliest of the connections' deadlines, found by looking at each.
    #[cfg(test)]
    #[cfg_attr(
        not(feature = "ipv4"),
        expect(dead_code, reason = "used by IPv4's stack tests")
    )]
    pub(crate) fn exact_deadline(&self) -> Option<u64> {
        self.connections()
            .filter_map(|(_, connection)| connection.next_deadline())
            .min()
    }

    /// When `poll` next has work: perhaps nothing, if a deadline it knew of has been put off since.
    pub fn next_deadline(&self) -> Option<u64> {
        self.earliest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_connections_after_a_new_key() {
        let mut sockets = TcpSockets::default();
        let source: IpAddr = core::net::Ipv4Addr::new(10, 0, 0, 2).into();
        let remotes: Vec<SocketAddr> = (0..3)
            .map(|port| SocketAddr::new(core::net::Ipv6Addr::LOCALHOST.into(), 8000 + port))
            .chain([SocketAddr::new(
                core::net::Ipv4Addr::new(10, 0, 0, 1).into(),
                80,
            )])
            .collect();
        let mut locals = Vec::new();
        for &remote in &remotes {
            let id = sockets.open();
            let source = if remote.is_ipv6() {
                core::net::Ipv6Addr::LOCALHOST.into()
            } else {
                source
            };
            let mut local = None;
            sockets
                .connect(
                    id,
                    remote,
                    source,
                    1460,
                    0,
                    &mut |from, _, _: &Header, _: &[Fragment<'_>], _| {
                        local = Some(from);
                        true
                    },
                )
                .unwrap();
            locals.push(local.unwrap());
        }
        // Keyed again, with the connections in the table, as a late seeding would.
        sockets.seed([1, 2, 3]);
        for (&local, &remote) in locals.iter().zip(&remotes) {
            assert!(sockets.has_connection(local, remote));
            assert!(!sockets.has_connection(remote, local));
        }
    }

    #[test]
    fn hashes_pairs_by_their_addresses_under_a_key_of_zeros() {
        // An unseeded table's: IPv4 pairs that differ in their addresses alone hash differently.
        let key = [0; 3];
        let pair = |remote: [u8; 4]| {
            (
                SocketAddr::new(core::net::Ipv4Addr::new(10, 0, 0, 2).into(), 80),
                SocketAddr::new(core::net::Ipv4Addr::from(remote).into(), 5000),
            )
        };
        let hashes: Vec<u64> = (1..=4)
            .map(|last| ConnectionTable::hash(&key, &pair([10, 0, 0, last])))
            .collect();
        for (index, hash) in hashes.iter().enumerate() {
            assert!(!hashes[index + 1..].contains(hash), "{hashes:x?}");
        }
    }

    #[test]
    fn gives_back_room_once_mostly_empty() {
        let mut table = ConnectionTable::default();
        let pair = |port: u16| {
            (
                SocketAddr::new(core::net::Ipv4Addr::new(10, 0, 0, 2).into(), 80),
                SocketAddr::new(core::net::Ipv4Addr::new(10, 0, 0, 1).into(), port),
            )
        };
        for port in 0..1000 {
            table.insert(pair(port), u32::from(port));
        }
        let full = table.capacity();
        // Not for an entry that names another slot now.
        assert!(!table.remove(&pair(0), 1));
        for port in 0..990 {
            assert!(table.remove(&pair(port), u32::from(port)));
        }
        assert!(table.capacity() < full / 4);
        for port in 990..1000 {
            assert_eq!(table.get(&pair(port)), Some(u32::from(port)));
        }
        // A small table keeps its room.
        while table.len() > 0 {
            let port = 990 + (10 - table.len()) as u16;
            table.remove(&pair(port), u32::from(port));
        }
        assert!(table.capacity() > 0);
    }

    #[test]
    fn connects_only_open_sockets() {
        let mut sockets = TcpSockets::default();
        let remote = SocketAddr::new(core::net::Ipv4Addr::LOCALHOST.into(), 80);
        let result = sockets.connect(
            SocketId::default_for_tests(),
            remote,
            core::net::Ipv4Addr::LOCALHOST.into(),
            1460,
            0,
            &mut |_, _, _: &Header, _: &[Fragment<'_>], _| true,
        );
        assert_eq!(result, Err(Error::InvalidSocket));
    }
}
