// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.
// Copyright, 2026-2027, by Elijah McPherson.

//! The network: a shard for each of the network device's queue pairs (one per CPU, as far as the device allows), or one per CPU, for loopback, without a device. Each shard is an IPv4 and IPv6 stack (`base_kernel_net::Stack`) and its queue pair behind its own lock.
//!
//! Any thread takes a shard's lock to use the sockets in it. Each shard has an owner, one of the selector's workers, which polls the queue pair for received frames and runs the stack's timers, woken by the queue pair's interrupt, or by an operation on another thread that gives the stack an earlier timer. Senders reclaim transmitted buffers themselves, so sending needs nothing from the owner.
//!
//! The device chooses which queue receives a frame. Each shard's stack steers the frames it receives (`Stack::steer`): those for its own connections, listeners and pings it handles; the owner then hands the rest, copied, to the shards they belong to, taking one shard's lock at a time: UDP to shard 0, which holds every UDP socket; ARP and IPv6 neighbor discovery to every shard, which each learn their neighbors from; and TCP for a connection the shard lacks to the shard that has it, looking first in the shard of its local port, or else back to the shard that received it, which answers it as a segment for no connection. A tap device delivers a flow's frames to the queue that last transmitted on it, which is its shard's, so forwarding is rare.
//!
//! Operations run through `with`, which wakes the tasks they made ready, and drops the owned output TCP has finished with, after releasing the lock.
//!
//! A program whose threads never share a connection can instead give each thread a shard of its own, which that thread uses without the lock (`exclusive`).
//!
//! Configured by DHCP, the interface's address comes from shard 0's stack, which runs the client because it holds every UDP socket; `with` hands each change of lease to the other shards once shard 0 is released. Shard 0 also autoconfigures IPv6 on the interface, whose changes `with` hands on in the same way.

use crate::drivers::net::{QueuePair, Transmitter};
use crate::interrupt::{self, Registration};
use crate::padded::Padded;
use crate::thread::{Thread, scheduler};
use crate::{arch, cpu, kprintln, thread, time};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
#[cfg(feature = "ipv4")]
use base_kernel_net::dhcp::Lease;
use base_kernel_net::ethernet::MacAddress;
use base_kernel_net::ipv4::Cidr;
use base_kernel_net::parameters::{Ipv4, Ipv6, Parameters};
use base_kernel_net::slaac::Configuration;
use base_kernel_net::tcp::Owner;
use base_kernel_net::{FrameSink, Interface, Stack, Steering};
use core::net::IpAddr;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use core::task::Waker;
use spin::{Mutex, MutexGuard, Once};

pub mod exclusive;

/// The most frames one `poll` handles, so that a flood cannot starve the owner's other work.
const BATCH: usize = 64;

/// The shard that holds every UDP socket.
pub const UDP: usize = 0;

/// Frames received from the device, by every shard; and those a shard received for another, and handed on. Counted by each shard, under its lock, rather than in an atomic every CPU's polls write, which would pass its cache line between them on every poll.
pub fn received() -> (u64, u64) {
    (0..count())
        .map(|index| {
            let shard = lock(index);
            (shard.received, shard.forwarded)
        })
        .fold((0, 0), |(received, forwarded), (more, handed)| {
            (received + more, forwarded + handed)
        })
}

/// Whether the device may complete checksums and cut TCP segments (`offload=`), as set up.
static OFFLOAD: AtomicBool = AtomicBool::new(true);

/// Whether to say each DHCP message sent and received, until the first lease: what a slow first lease is read from.
#[cfg(feature = "ipv4")]
pub(crate) static TRACING_DHCP: AtomicBool = AtomicBool::new(false);

/// Say `frame`, sent, or received by shard `shard`, if it is a DHCP message and DHCP is being traced: its type, transaction, offered address, source and length, and when.
#[cfg(feature = "ipv4")]
fn trace_dhcp(frame: &[u8], shard: Option<usize>) {
    if !TRACING_DHCP.load(Ordering::Relaxed) {
        return;
    }
    let Some(message) = dhcp_message(frame, shard.is_none()) else {
        return;
    };
    let (kind, transaction, offered, source) = message;
    let kind = match kind {
        1 => "DISCOVER",
        2 => "OFFER",
        3 => "REQUEST",
        4 => "DECLINE",
        5 => "ACK",
        6 => "NAK",
        7 => "RELEASE",
        _ => "message",
    };
    let at = crate::Seconds(time::monotonic_nanoseconds());
    let length = frame.len();
    match shard {
        None => kprintln!(
            "base-kernel: network: DHCP {kind} sent at {at}, transaction {transaction:#010x}, {length} bytes"
        ),
        Some(shard) => kprintln!(
            "base-kernel: network: DHCP {kind} received at {at} by shard {shard}, transaction {transaction:#010x}, offering {offered}, from {source}, {length} bytes"
        ),
    }
}

/// The DHCP message type, transaction, `yiaddr` and IP source of `frame`, if it is a DHCP message to a server, when `sent`, or else to a client.
#[cfg(feature = "ipv4")]
fn dhcp_message(
    frame: &[u8],
    sent: bool,
) -> Option<(u8, u32, core::net::Ipv4Addr, core::net::Ipv4Addr)> {
    let be16 = |at: usize| Some(u16::from_be_bytes([*frame.get(at)?, *frame.get(at + 1)?]));
    let address = |at: usize| {
        Some(core::net::Ipv4Addr::from(
            <[u8; 4]>::try_from(frame.get(at..at + 4)?).ok()?,
        ))
    };
    if be16(12)? != 0x0800 || *frame.get(23)? != 17 {
        return None;
    }
    let udp = 14 + usize::from(frame.get(14)? & 0xF) * 4;
    if be16(udp + 2)? != if sent { 67 } else { 68 } {
        return None;
    }
    let dhcp = udp + 8;
    let transaction = u32::from_be_bytes(frame.get(dhcp + 4..dhcp + 8)?.try_into().ok()?);
    let offered = address(dhcp + 16)?;
    let mut at = dhcp + 240;
    loop {
        match *frame.get(at)? {
            0 => at += 1,
            255 => return None,
            53 => return Some((*frame.get(at + 2)?, transaction, offered, address(26)?)),
            _ => at += 2 + usize::from(*frame.get(at + 1)?),
        }
    }
}

/// The lease DHCP holds for the interface, if it configures it, as the other shards have it: with the number of the change that brought it, which shard 0 numbers in order as it makes them, so that a change handed on late cannot undo a later one.
#[cfg(feature = "ipv4")]
static LEASE: Mutex<(u64, Option<Lease>)> = Mutex::new((0, None));
#[cfg(feature = "ipv4")]
static CHANGES: AtomicU64 = AtomicU64::new(0);

/// The interface's IPv6 configuration, as autoconfiguration in shard 0 last made it and the other shards have it, numbered as `LEASE` is.
static IPV6: Mutex<(u64, Option<Configuration>)> = Mutex::new((0, None));
static IPV6_CHANGES: AtomicU64 = AtomicU64::new(0);

/// The interface's IPv6 configuration: its addresses, routers and DNS servers. Not to be called while holding a shard's lock, as for `lease`.
pub fn ipv6() -> Configuration {
    IPV6.lock().1.clone().unwrap_or_default()
}

/// Whether the interface has an IPv4 address: given, or leased.
pub fn has_ipv4_address() -> bool {
    count() > 0
        && lock(UDP)
            .stack()
            .interface()
            .is_some_and(Interface::is_configured)
}

/// The DNS servers given by hand (`dns=`), which come before those DHCP, routers and DHCPv6 name.
static GIVEN_DNS: Once<Vec<IpAddr>> = Once::new();

/// The DNS servers to ask, in order: those given by hand, then those of DHCP's lease, then those routers advertise, then those DHCPv6 names; each once, and IPv6's alone without IPv4. Not to be called while holding a shard's lock, as for `lease`.
pub fn name_servers() -> Vec<IpAddr> {
    let mut servers: Vec<IpAddr> = GIVEN_DNS.get().cloned().unwrap_or_default();
    #[cfg(feature = "ipv4")]
    servers.extend(
        lease()
            .into_iter()
            .flat_map(|lease| lease.dns)
            .map(|server| IpAddr::V4(server.0.into())),
    );
    servers.extend(ipv6().dns.into_iter().map(IpAddr::V6));
    // Without IPv4, its servers given by hand cannot be reached.
    #[cfg(not(feature = "ipv4"))]
    servers.retain(IpAddr::is_ipv6);
    let mut seen = Vec::new();
    servers.retain(|server| {
        let first = !seen.contains(server);
        seen.push(*server);
        first
    });
    servers
}

/// The lease the interface's address comes from, if DHCP configures it and holds one: with its router and DNS servers. Not to be called while holding a shard's lock, since applying a change holds this lease's lock while it takes the shards'.
#[cfg(feature = "ipv4")]
pub fn lease() -> Option<Lease> {
    LEASE.lock().1.clone()
}

/// One shard of the network: a stack, and the device queue pair it receives from and transmits on.
pub struct Shard {
    /// Its number, among the shards.
    index: usize,
    stack: Stack,
    device: Option<QueuePair>,
    registration: Option<Registration>,
    /// The thread that polls the queue pair, to wake when the stack's timers need it sooner than `waited`, the deadline it last took into its wait.
    owner: Option<Arc<Thread>>,
    waited: Option<u64>,
    /// Senders waiting for room in the transmit queue.
    transmit_waiters: Vec<Waker>,
    /// Tasks made ready, to wake once the lock is released.
    woken: Vec<Waker>,
    /// Frames received from the device, and those handed on to other shards (see `received`).
    received: u64,
    forwarded: u64,
}

/// A frame a shard received for others, with where it goes, and whether its checksum needs no verifying.
type Forward = (Steering, Vec<u8>, bool);

/// A random number from the processor's generator; or, should it fail, as it is retried ten times, the time stamp counter, which is not secret, but differs between boots, where zero would be the same every boot.
fn random() -> u64 {
    arch::random().unwrap_or_else(|| {
        kprintln!("base-kernel: network: the processor's random number generator failed; using the time stamp counter");
        arch::counter()
    })
}

/// Shard `index` of `count`.
fn shard(
    index: usize,
    count: usize,
    interface: Option<Interface>,
    device: Option<QueuePair>,
) -> PaddedShard {
    let mut stack = Stack::new(interface);
    stack.set_shard(index, count);
    for ipv6 in [false, true] {
        if let Some(burst) = device
            .as_ref()
            .and_then(|device| device.segmentation(ipv6))
            .filter(|_| OFFLOAD.load(Ordering::Relaxed))
        {
            stack.set_segmentation(burst, ipv6);
        }
    }
    // A device that cuts segments of some sizes alone is handed bursts of those.
    if let Some((smallest, largest)) = device.as_ref().and_then(QueuePair::segmentation_sizes) {
        stack.set_segmentation_sizes(smallest, largest);
    }
    // Unpredictable ephemeral ports and TCP sequence numbers, from the processor's random number generator.
    stack.seed_ephemeral_ports(random());
    stack.seed_tcp([random(), random(), random()]);
    Padded(Mutex::new(Shard {
        index,
        stack,
        device,
        registration: None,
        owner: None,
        waited: None,
        transmit_waiters: Vec::new(),
        woken: Vec::new(),
        received: 0,
        forwarded: 0,
    }))
}

/// Transmits through a queue pair, or drops frames without a device.
pub struct Sink<'a, 'device>(Option<&'a mut Transmitter<'device>>);

impl FrameSink for Sink<'_, '_> {
    fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        self.0.as_mut().is_some_and(|transmitter| {
            transmitter.send(|frame| {
                let length = write(frame)?;
                #[cfg(feature = "ipv4")]
                trace_dhcp(&frame[..length], None);
                Some(length)
            })
        })
    }

    fn send_checksummed(
        &mut self,
        start: usize,
        offset: usize,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        match &mut self.0 {
            Some(transmitter)
                if OFFLOAD.load(Ordering::Relaxed) && transmitter.completes_checksums() =>
            {
                transmitter.send_checksummed(start, offset, |frame| {
                    let length = write(frame)?;
                    #[cfg(feature = "ipv4")]
                    trace_dhcp(&frame[..length], None);
                    Some(length)
                })
            }
            _ => self.send(|frame| {
                let length = write(frame)?;
                base_kernel_net::checksum::complete(&mut frame[..length], start, offset);
                Some(length)
            }),
        }
    }

    fn send_gathered(
        &mut self,
        start: usize,
        offset: usize,
        segmentation: Option<base_kernel_net::Segmentation>,
        headers: usize,
        write: impl Fn(&mut [u8]),
        payload: &[base_kernel_net::tcp::send_queue::Fragment<'_>],
    ) -> bool {
        // From where the payload is, if the device reads it there and completes the checksums; otherwise copied.
        if let Some(transmitter) = self.0.as_mut()
            && OFFLOAD.load(Ordering::Relaxed)
            && transmitter.completes_checksums()
            && let Some(sent) = transmitter.send_gathered(segmentation, headers, &write, payload)
        {
            return sent;
        }
        self.send_gathered_copied(start, offset, segmentation, headers, write, payload)
    }

    fn send_segmented(
        &mut self,
        segmentation: base_kernel_net::Segmentation,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        // Without a device there is no room, as in `send`, and the connection keeps its data. A shard has none while the device is reset under exclusive owners, or after a reset that failed.
        self.0
            .as_mut()
            .is_some_and(|transmitter| transmitter.send_segmented(segmentation, write))
    }
}

static SHARDS: Once<Vec<PaddedShard>> = Once::new();

/// A shard, on cache lines of its own: its first line, which holds the lock every operation on its sockets takes, and its last, which holds the fields its owner reads on every poll, would otherwise be shared with the shards beside it, which other CPUs' owners and tasks use.
type PaddedShard = Padded<Mutex<Shard>>;

/// Set up the network: a shard for each of the device's queue pairs, its interface at link address `mac` configured as `parameters` say, if the image has a device; otherwise one for each CPU, for loopback. Shard 0 runs DHCP and IPv6's configuration, when they run.
pub(crate) fn init(device: Option<(Vec<QueuePair>, MacAddress, Parameters)>) {
    SHARDS.call_once(|| match device {
        Some((pairs, mac, parameters)) if !pairs.is_empty() => {
            GIVEN_DNS.call_once(|| parameters.dns.clone());
            OFFLOAD.store(parameters.offload, Ordering::Relaxed);
            let count = pairs.len();
            let (address, gateway) = match parameters.ipv4 {
                Ipv4::Static { address, gateway } => (address, gateway),
                Ipv4::Dhcp | Ipv4::Off => (Cidr::UNSPECIFIED, None),
            };
            let interface = Interface {
                mac,
                address,
                gateway,
                mtu: base_kernel_net::MTU,
            };
            let mut shards: Vec<_> = pairs
                .into_iter()
                .enumerate()
                .map(|(index, pair)| shard(index, count, Some(interface), Some(pair)))
                .collect();
            for shard in &mut shards {
                shard
                    .get_mut()
                    .stack
                    .turn_off(parameters.ipv4 == Ipv4::Off, parameters.ipv6 == Ipv6::Off);
            }
            let now = time::monotonic_nanoseconds();
            let stack = &mut shards[UDP].get_mut().stack;
            #[cfg(feature = "ipv4")]
            if parameters.ipv4 == Ipv4::Dhcp {
                stack.start_dhcp(random(), now);
            }
            let seed = random();
            match parameters.ipv6 {
                Ipv6::Slaac => stack.start_slaac(seed, now),
                Ipv6::Static {
                    address,
                    prefix,
                    gateway,
                } => stack.start_fixed_ipv6(address, prefix, gateway, seed, now),
                Ipv6::Off => {}
            }
            // The fixed configuration's router, at once, for every shard.
            if let Some(configuration) = stack.take_ipv6_change() {
                for shard in &mut shards {
                    shard.get_mut().stack.configure_ipv6(configuration.clone());
                }
                *IPV6.lock() = (0, Some(configuration));
            }
            shards
        }
        _ => loopback(),
    });
}

/// A shard for each CPU, without a device.
fn loopback() -> Vec<PaddedShard> {
    let count = cpu::count();
    (0..count)
        .map(|index| shard(index, count, None, None))
        .collect()
}

fn shards() -> &'static [PaddedShard] {
    SHARDS.call_once(loopback)
}

/// How many shards there are.
pub fn count() -> usize {
    shards().len()
}

/// The shard for sockets that the running CPU starts: its own, if each CPU has one.
pub fn home() -> usize {
    cpu::current_index() % count()
}

/// Each CPU's vectors that `with` gathers the wakers it wakes, and the buffers it releases, into, once the shard is unlocked: borrowed where they are, and left empty, so that they keep their capacity, rather than being allocated each time, as nearly every call has someone to wake. A CPU's are only ever touched by code on that CPU: a thread stays on the CPU it was made on, threads are not preempted, as they run with interrupts off, and the kernel's interrupt handlers run only in the idle loop, never within a thread's `with`. A call within another, or on the same CPU while a thread that parked within `with` waits, finds them lent, and uses vectors of its own.
struct Scratch(Box<[Slot]>);

/// A CPU's vectors, and whether they are lent: on cache lines of their own, which no other CPU's share, as each CPU writes its own on every call, and CPUs writing one line between them would pass it back and forth (two lines, as Intel's processors fetch lines in adjacent pairs). Borrowed in place, rather than moved in and out of a cell: a move copies them through the stack, in pieces that a later load may span, which the store buffer cannot forward, so that the load waits for every store before it to drain, the shard's unlocking among them; a profile on C4 put 5% of the samples on one such load.
#[repr(align(128))]
#[derive(Default)]
struct Slot {
    lent: core::cell::Cell<bool>,
    vectors: core::cell::UnsafeCell<(Vec<Waker>, Vec<Owner>)>,
}

// SAFETY: Each CPU's slot is touched by code on that CPU alone, as above, and its vectors by the one call `lent` says has them.
unsafe impl Sync for Scratch {}

static SCRATCH: Once<Scratch> = Once::new();

/// The most room a CPU's vectors keep: a call that grew them past it, as waking every task at once does, gives its room back.
const KEPT: usize = 1024;

/// Run `work` with this CPU's vectors, empty, which it leaves empty; or with new ones, if they are lent to a call this one is within.
fn with_lent<T>(work: impl FnOnce(&mut Vec<Waker>, &mut Vec<Owner>) -> T) -> T {
    let slot = SCRATCH
        .call_once(|| Scratch((0..cpu::count()).map(|_| Slot::default()).collect()))
        .0
        .get(cpu::current_index());
    match slot {
        Some(slot) if !slot.lent.replace(true) => {
            // SAFETY: This CPU's, which no other CPU touches, and now lent to this call alone, until it sets `lent` back.
            let (wakers, released) = unsafe { &mut *slot.vectors.get() };
            let result = work(wakers, released);
            debug_assert!(wakers.is_empty() && released.is_empty());
            if wakers.capacity() > KEPT {
                *wakers = Vec::new();
            }
            if released.capacity() > KEPT {
                *released = Vec::new();
            }
            slot.lent.set(false);
            result
        }
        _ => work(&mut Vec::new(), &mut Vec::new()),
    }
}

/// Lock shard `index`. Hold it briefly: socket operations from every CPU and the shard's owner share it. Lock one shard at a time. Panics if the shard has an exclusive owner, which never releases it.
pub fn lock(index: usize) -> MutexGuard<'static, Shard> {
    let shard = &shards()[index];
    loop {
        if let Some(shard) = shard.try_lock() {
            return shard;
        }
        while shard.is_locked() {
            assert!(
                !exclusive::claimed(),
                "network shard {index} has an exclusive owner"
            );
            core::hint::spin_loop();
        }
    }
}

/// Wake readers whose datagrams arrived, after the shard's lock is released.
pub fn wake(wakers: &mut Vec<Waker>) {
    wakers.drain(..).for_each(Waker::wake);
}

/// Run `operation` on locked shard `index`; then, with the lock released, wake the tasks it made ready, and drop the owned output TCP has finished with.
pub fn with<T>(index: usize, operation: impl FnOnce(&mut Shard) -> T) -> T {
    let (result, change) = with_lent(|wakers, released| {
        let (result, change) = locked(index, wakers, released, |shard, _| operation(shard));
        wake(wakers);
        released.clear();
        (result, change)
    });
    if let Some(change) = change {
        hand_on_changes(index, *change);
    }
    result
}

/// As `with`, but the tasks `operation` made ready, and those it adds itself, added to `wakers`, for the caller to wake once it has released every lock, and to count as its work: an owner's poll's, whose wakes are work its turn returns to rather than park (see `poll`).
fn with_adding<T>(
    index: usize,
    wakers: &mut Vec<Waker>,
    operation: impl FnOnce(&mut Shard, &mut Vec<Waker>) -> T,
) -> T {
    let (result, change) = with_lent(|_, released| {
        let result = locked(index, wakers, released, operation);
        released.clear();
        result
    });
    if let Some(change) = change {
        hand_on_changes(index, *change);
    }
    result
}

/// Run `operation` on locked shard `index`, adding the tasks it made ready to `wakers` and the owned output TCP has finished with to `released`, and taking the configuration's changes it made, if any, all before the lock is released.
fn locked<T>(
    index: usize,
    wakers: &mut Vec<Waker>,
    released: &mut Vec<Owner>,
    operation: impl FnOnce(&mut Shard, &mut Vec<Waker>) -> T,
) -> (T, Option<Box<Changes>>) {
    let mut shard = lock(index);
    let result = operation(&mut shard, wakers);
    let change = shard.take_effects(wakers, released);
    (result, change)
}

/// The changes to the interface's configuration that a shard made, to hand to the others.
struct Changes {
    lease: LeaseChange,
    ipv6: Option<(u64, Configuration)>,
}

/// Take `stack`'s changes, numbered while the shard that made them is locked, so in order.
#[cold]
#[inline(never)]
fn take_changes(stack: &mut Stack) -> Option<Box<Changes>> {
    let ipv6 = stack.take_ipv6_change().map(|configuration| {
        (
            IPV6_CHANGES.fetch_add(1, Ordering::Relaxed) + 1,
            configuration,
        )
    });
    Some(Box::new(Changes {
        lease: take_lease_change(stack),
        ipv6,
    }))
}

/// Have `configure` change the stack of every shard but `from`. Exclusive owners get `signal` instead, and change their own stacks.
fn configure_others(from: usize, signal: usize, mut configure: impl FnMut(&mut Stack)) {
    for index in (0..count()).filter(|&index| index != from) {
        if !exclusive::notify(index, signal) {
            configure(&mut lock(index).stack);
        }
    }
}

/// Hand the changes shard `from` made to the other shards.
#[cold]
#[inline(never)]
fn hand_on_changes(from: usize, change: Changes) {
    let Changes { lease, ipv6 } = change;
    hand_on_lease(from, lease);
    if let Some((number, configuration)) = ipv6 {
        configure_ipv6(from, number, configuration);
    }
}

/// Give every shard but `from`, which autoconfigures IPv6, `configuration`, unless a later change came first, as `configure` does for leases.
fn configure_ipv6(from: usize, number: u64, configuration: Configuration) {
    let mut current = IPV6.lock();
    if number <= current.0 {
        return;
    }
    // An address another host has, configured by hand or made from a router's prefix, is worth saying once.
    for duplicate in &configuration.duplicates {
        if current
            .1
            .as_ref()
            .is_none_or(|previous| !previous.duplicates.contains(duplicate))
        {
            kprintln!("base-kernel: network IPv6 {duplicate} is another host's; given up");
        }
    }
    // Only changes of address, router or DNS server are worth a line, not of lifetimes.
    let shown = |configuration: &Configuration| {
        let addresses: Vec<_> = configuration
            .addresses
            .iter()
            .map(|assigned| assigned.address)
            .collect();
        (
            addresses,
            configuration.routers.clone(),
            configuration.dns.clone(),
        )
    };
    if current.1.as_ref().map(shown) != Some(shown(&configuration)) {
        use core::fmt::Write;
        let mut text = alloc::string::String::from("base-kernel: network IPv6");
        for (index, assigned) in configuration.addresses.iter().enumerate() {
            let _ = write!(
                text,
                "{} {}",
                if index == 0 { "" } else { "," },
                assigned.address
            );
        }
        if configuration.addresses.is_empty() {
            text.push_str(" without an address");
        }
        if let Some(router) = configuration.routers.first() {
            let _ = write!(text, " via {router}");
        }
        for (index, server) in configuration.dns.iter().enumerate() {
            let _ = write!(text, "{} {server}", if index == 0 { ", DNS" } else { "," });
        }
        kprintln!("{text}");
    }
    configure_others(from, exclusive::IPV6_CHANGED, |stack| {
        stack.configure_ipv6(configuration.clone());
    });
    *current = (number, Some(configuration));
}

/// Give every shard but `from`, whose DHCP client obtained or lost it, `lease`'s configuration, unless a later change came first. Holds `LEASE` while it locks the shards one at a time, which no holder of a shard's lock takes.
/// A change of lease that a shard's DHCP client made, numbered; nothing, without IPv4.
#[cfg(feature = "ipv4")]
type LeaseChange = Option<(u64, Option<Lease>)>;
#[cfg(not(feature = "ipv4"))]
type LeaseChange = ();

/// Take the change of lease `stack` made, if any, numbering it.
fn take_lease_change(stack: &mut Stack) -> LeaseChange {
    #[cfg(feature = "ipv4")]
    return stack
        .take_lease_change()
        .map(|lease| (CHANGES.fetch_add(1, Ordering::Relaxed) + 1, lease));
    #[cfg(not(feature = "ipv4"))]
    let _ = stack;
}

/// Hand `change`, which shard `from` made, to the other shards (see `configure`).
fn hand_on_lease(from: usize, change: LeaseChange) {
    #[cfg(feature = "ipv4")]
    if let Some((number, lease)) = change {
        configure(from, number, lease);
    }
    #[cfg(not(feature = "ipv4"))]
    let ((), _) = (change, from);
}

#[cfg(feature = "ipv4")]
fn configure(from: usize, number: u64, lease: Option<Lease>) {
    let mut current = LEASE.lock();
    if number <= current.0 {
        return;
    }
    // A renewal that changes nothing is not worth a line.
    let same = |a: &Lease, b: &Lease| {
        (a.address, a.router, &a.dns, a.mtu) == (b.address, b.router, &b.dns, b.mtu)
    };
    match (&lease, &current.1) {
        (Some(lease), Some(previous)) if same(lease, previous) => {}
        (Some(lease), _) => {
            use core::fmt::Write;
            let mut text = alloc::format!("base-kernel: network {}", lease.address);
            if let Some(router) = lease.router {
                let _ = write!(text, " via {router}");
            }
            for (index, server) in lease.dns.iter().enumerate() {
                let _ = write!(text, "{} {server}", if index == 0 { ", DNS" } else { "," });
            }
            if let Some(mtu) = lease.mtu {
                let _ = write!(text, ", MTU {mtu}");
            }
            kprintln!(
                "{text}, leased from {} for {} s",
                lease.server,
                lease.seconds
            );
        }
        (None, _) => kprintln!("base-kernel: network: lease lost; asking again"),
    }
    if lease.is_some() {
        TRACING_DHCP.store(false, Ordering::Relaxed);
    }
    configure_others(from, exclusive::LEASE_CHANGED, |stack| {
        stack.configure(lease.as_ref());
    });
    *current = (number, lease);
}

/// Whether the device has raised its management interrupt since shard 0's owner last looked; and that owner, to wake when it does.
static ATTENTION: AtomicBool = AtomicBool::new(false);
static MANAGER: Mutex<Option<Arc<Thread>>> = Mutex::new(None);

/// From the device's management interrupt, on the boot CPU with interrupts off: have shard 0's owner look at the device, which may ask to be reset. Its lock is only tried, as an interrupt may come while it is held.
#[cfg(feature = "gvnic")]
pub(crate) fn attend() {
    ATTENTION.store(true, Ordering::Release);
    if let Some(manager) = MANAGER.try_lock()
        && let Some(owner) = manager.as_ref()
    {
        scheduler::unpark(owner);
    }
}

/// Reset the network device and set it up again, as it asks or as a test does, with every shard held: each shard's queue pair replaced by a new one, its interrupts routed as the old one's were; then each shard's senders waiting for room are woken, and its owner, to poll the new pair, arm its interrupts, and retry connections that found the old one full. Connections carry on, what was in flight lost, which TCP sends again; each pair's counts start again from nothing. Every shard's network work waits meanwhile, for seconds if the device is slow to reset or set up. If the device cannot be set up again, the shards have no pair, and their frames go nowhere, until it asks to be reset again.
pub fn reset_device(why: &str) -> Result<(), alloc::string::String> {
    // A device that cannot be reset keeps its queue pairs.
    if !crate::drivers::net::resettable() {
        return Err(alloc::string::String::from(
            "the network device cannot be reset",
        ));
    }
    kprintln!("base-kernel: network: resetting the device: {why}");
    let mut wakers = Vec::new();
    let mut owners = Vec::new();
    let result = {
        // Every shard, in order, as no holder of one waits for another.
        let mut shards: Vec<MutexGuard<'static, Shard>> = (0..count()).map(lock).collect();
        let old: Vec<_> = shards
            .iter_mut()
            .filter_map(|shard| shard.device.take())
            .collect();
        let result = crate::drivers::net::restart(old).map(|pairs| {
            for (shard, pair) in shards.iter_mut().zip(pairs) {
                shard.device = Some(pair);
                shard.route_interrupts();
            }
        });
        // Whether or not the device is set up again: without a pair, senders find room, their frames going nowhere.
        for shard in shards.iter_mut() {
            wakers.append(&mut shard.transmit_waiters);
            owners.extend(shard.owner.clone());
        }
        result
    };
    wake(&mut wakers);
    for owner in &owners {
        scheduler::unpark(owner);
    }
    if let Err(message) = &result {
        kprintln!("base-kernel: network: the device could not be set up again: {message}");
    }
    result
}

/// What an owner's `poll` does with the shard's interrupts, in the same hold of its lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// Nothing: the owner goes on polling.
    Neither,
    /// The owner is about to park: if the poll receives nothing, ask for the interrupts (`Shard::prepare_wait`).
    Prepare,
    /// The owner has just woken: stop them first (`Shard::finish_wait`).
    Finish,
}

/// What an owner's `poll` found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Polled {
    /// Frames; or with `Wait::Prepare`, frames or transmitted ones' completions that arrived as it asked for the interrupts, which it stopped again: the owner polls again rather than park.
    Received,
    /// No frames.
    Nothing,
    /// With `Wait::Prepare`, no frames, and the interrupts asked for: the owner may park, until the stack's next timer, if it has one (`Shard::next_deadline`).
    Prepared(Option<u64>),
}

/// For shard 0's owner: whether the device has asked to be reset since it last looked.
fn reset_requested() -> bool {
    // Read before it is taken, so that polls do not take its cache line from the CPUs that read it while it is clear, as it nearly always is.
    ATTENTION.load(Ordering::Relaxed)
        && ATTENTION.swap(false, Ordering::AcqRel)
        && crate::drivers::net::reset_requested()
}

/// For shard `index`'s owner: poll it (see `Shard::poll`), dealing with its interrupts as `wait` says in the same hold of its lock, then hand the frames it received for other shards to them, adding every task the poll and they made ready to `wakers`, for the owner to wake, and to count as work, which `Polled` alone does not say: those a stack's timer, transmit room or a frame handed on woke, as well as the readers of frames received; shard 0's first resets the device, if it has asked.
pub fn poll(index: usize, wakers: &mut Vec<Waker>, wait: Wait) -> Polled {
    if index == 0 && reset_requested() {
        let _ = reset_device("the device asked");
    }
    let mut forwards = Vec::new();
    let polled = with_adding(index, wakers, |shard, wakers| {
        if wait == Wait::Finish {
            shard.finish_wait();
        }
        let received = shard.poll(wakers, &mut forwards);
        shard.forwarded += forwards.len() as u64;
        if received {
            Polled::Received
        } else if wait != Wait::Prepare {
            Polled::Nothing
        } else if shard.prepare_wait() {
            Polled::Prepared(shard.next_deadline())
        } else {
            shard.finish_wait();
            Polled::Received
        }
    });
    for (steering, frame, verified) in forwards {
        forward(index, steering, &frame, verified, wakers);
    }
    polled
}

/// Have `stack` handle `frame` as received, trusting its checksum if `verified`.
fn receive_into(
    stack: &mut Stack,
    frame: &[u8],
    verified: bool,
    now: u64,
    sink: &mut Sink<'_, '_>,
    wakers: &mut Vec<Waker>,
) {
    if verified {
        stack.receive_verified(frame, now, sink, wakers);
    } else {
        stack.receive(frame, now, sink, wakers);
    }
}

/// Have `shard` handle `frame` as received, transmitting any answer on its own queue.
fn receive(shard: &mut Shard, frame: &[u8], verified: bool, wakers: &mut Vec<Waker>) {
    shard.transmit(|stack, now, sink| receive_into(stack, frame, verified, now, sink, wakers));
}

/// Hand `frame`, which shard `from` received, to the shards `steering` names, adding the tasks they made ready to `wakers`.
fn forward(from: usize, steering: Steering, frame: &[u8], verified: bool, wakers: &mut Vec<Waker>) {
    match steering {
        Steering::Here => with_adding(from, wakers, |shard, wakers| {
            receive(shard, frame, verified, wakers)
        }),
        Steering::Everywhere => {
            for index in (0..count()).filter(|&index| index != from) {
                with_adding(index, wakers, |shard, _| {
                    shard.transmit(|stack, now, sink| stack.learn(frame, now, sink))
                });
            }
        }
        Steering::Shard(index) => with_adding(index, wakers, |shard, wakers| {
            receive(shard, frame, verified, wakers)
        }),
        Steering::Connection {
            local,
            remote,
            first,
        } => {
            let candidates =
                core::iter::once(first).chain((0..count()).filter(|&index| index != first));
            for index in candidates.filter(|&index| index != from) {
                let delivered = with_adding(index, wakers, |shard, wakers| {
                    let owns = shard.stack.has_tcp_connection(local, remote);
                    if owns {
                        receive(shard, frame, verified, wakers);
                    }
                    owns
                });
                if delivered {
                    return;
                }
            }
            with_adding(from, wakers, |shard, wakers| {
                receive(shard, frame, verified, wakers)
            });
        }
    }
}

impl Shard {
    /// The stack, for socket operations that send nothing.
    pub fn stack(&mut self) -> &mut Stack {
        &mut self.stack
    }

    /// The stack, to inspect.
    pub fn stack_ref(&self) -> &Stack {
        &self.stack
    }

    /// What the shard's queue pair has done, if it has one whose driver counts it.
    pub fn statistics(&self) -> Option<crate::drivers::net::Statistics> {
        self.device
            .as_ref()
            .and_then(crate::drivers::net::QueuePair::statistics)
    }

    /// Whether the queue pair has interrupted since the shard's owner registered for its interrupts, or, before it has one, since boot routed them to the recorder; which a device reset keeps: which a device whose interrupts never arrive has not, its owner woken by its timers alone. Read when asked, rather than said on the console as it happens, as a shard that wrote to the console before it answered would make its first frame wait for every character's trip to the host.
    pub fn has_interrupted(&self) -> bool {
        self.registration
            .as_ref()
            .is_some_and(Registration::has_interrupted)
    }

    pub fn has_device(&self) -> bool {
        self.device.is_some()
    }

    /// Run a stack operation that may transmit: reclaim transmitted buffers first, retrying connections that found the queue full; give the operation the queue's transmitter and the time; notify the device of its frames; and wake the owner if the stack's timers now need it sooner than the deadline it last took into its wait (`next_deadline`), which the wake then moves to, so that a later operation needing no sooner wakes it no more.
    pub fn transmit<T>(
        &mut self,
        operation: impl FnOnce(&mut Stack, u64, &mut Sink<'_, '_>) -> T,
    ) -> T {
        let result = self.run(operation);
        self.flush();
        // The owner itself, running, looks again before it parks, so needs no waking.
        if let (Some(after), Some(owner)) = (self.stack.next_deadline(), &self.owner)
            && self.waited.is_none_or(|waited| after < waited)
            && Arc::as_ptr(owner) != cpu::current().current.get()
        {
            self.waited = Some(after);
            scheduler::unpark(owner);
        }
        result
    }

    /// Run a stack operation as `transmit` does, without notifying the device or waking the owner: for the owner itself, which calls `flush` once for several operations.
    fn run<T>(&mut self, operation: impl FnOnce(&mut Stack, u64, &mut Sink<'_, '_>) -> T) -> T {
        let now = time::monotonic_nanoseconds();
        if let Some(device) = &mut self.device
            && device.reclaim() > 0
        {
            if !self.transmit_waiters.is_empty() {
                device.disable_transmit_interrupts();
                self.woken.append(&mut self.transmit_waiters);
            }
            if self.stack.is_blocked() {
                self.stack
                    .retry_blocked(now, &mut Sink(Some(&mut device.transmitter())));
            }
        }
        let mut transmitter = self.device.as_mut().map(QueuePair::transmitter);
        operation(&mut self.stack, now, &mut Sink(transmitter.as_mut()))
    }

    /// Notify the device of the frames written since it was last notified.
    fn flush(&mut self) {
        if let Some(device) = &mut self.device {
            device.flush();
        }
    }

    /// Add the tasks made ready to `wakers`, and the owned output TCP has finished with to `released`; and take the changes made to the interface's configuration, if any.
    fn take_effects(
        &mut self,
        wakers: &mut Vec<Waker>,
        released: &mut Vec<Owner>,
    ) -> Option<Box<Changes>> {
        wakers.append(&mut self.woken);
        self.stack.take_effects(wakers, released);
        // Rarely any: taken, boxed, out of line, so that the common call carries no more than a pointer.
        if self.stack.has_configuration_change() {
            take_changes(&mut self.stack)
        } else {
            None
        }
    }

    /// Route the interrupts of the shard's new queue pair, if it has one, after a device reset, as the old one's were.
    fn route_interrupts(&self) {
        if let Some(registration) = &self.registration
            && let Some(pair) = &self.device
            && let Err(message) =
                pair.route_interrupts(registration.hardware_id, registration.vector)
        {
            kprintln!(
                "base-kernel: network: shard {}'s interrupts cannot be routed: {message}",
                self.index
            );
        }
    }

    /// Send a UDP datagram (see `Stack::send_udp`), reclaiming transmitted buffers first and notifying the device of any frame. If the send gives the stack an earlier timer, such as an ARP retry, the owner is woken to keep it. Fails with `QueueFull` when the transmit queue has no room; the sender may then `wait_for_transmit`.
    pub fn send_udp(
        &mut self,
        id: base_kernel_net::SocketId,
        destination: Option<core::net::SocketAddr>,
        payload: &[&[u8]],
        dont_route: bool,
        wakers: &mut Vec<Waker>,
    ) -> Result<usize, base_kernel_net::Error> {
        self.transmit(|stack, now, sink| {
            stack.send_udp(id, destination, payload, dont_route, now, sink, wakers)
        })
    }

    /// Register a sender to wake when the transmit queue has room, after `send_udp` failed with `QueueFull`. Returns `true` if transmitted frames have completed already, so that the sender should retry at once instead of waiting.
    pub fn wait_for_transmit(&mut self, waker: &Waker) -> bool {
        // Without an owner, nothing takes the transmit interrupt: the sender retries, reclaiming as it does.
        let (Some(device), Some(_)) = (&mut self.device, &self.owner) else {
            return true;
        };
        if !device.enable_transmit_interrupts() {
            return true;
        }
        if !self
            .transmit_waiters
            .iter()
            .any(|waiter| waiter.will_wake(waker))
        {
            self.transmit_waiters.push(waker.clone());
        }
        false
    }

    /// Before the shard has an owner, take its queue pair's interrupts on this CPU, recording them only, so that they can be armed as the shard is polled, without firing into masked MSI-X entries. Returns whether they are routed, as they need not be without a device, or with no vector free.
    pub fn route_to_recorder(&mut self) -> bool {
        let Some(device) = &self.device else {
            return false;
        };
        if self.registration.is_some() {
            return true;
        }
        let Some(registration) = interrupt::register_recorder(cpu::current().index) else {
            return false;
        };
        if device
            .route_interrupts(registration.hardware_id, registration.vector)
            .is_err()
        {
            return false;
        }
        self.registration = Some(registration);
        true
    }

    /// Become the shard's owner: its queue pair's interrupts wake the running thread, on the running thread's CPU.
    pub fn enter(&mut self) -> Result<(), &'static str> {
        // Only an owner that takes the queue pair's interrupts is one: senders wait for transmit interrupts only when there is one.
        let Some(device) = &self.device else {
            self.owner = Some(thread::current());
            return Ok(());
        };
        let registration =
            interrupt::register(thread::current()).ok_or("no free interrupt vector")?;
        device.route_interrupts(registration.hardware_id, registration.vector)?;
        self.registration = Some(registration);
        self.owner = Some(thread::current());
        // Shard 0's owner looks at the device when it raises its management interrupt.
        if self.index == 0 {
            *MANAGER.lock() = Some(thread::current());
        }
        Ok(())
    }

    /// For the owner: handle a batch of received frames and the stack's due timers, reclaim transmitted buffers, and transmit again for connections that found the queue full. Frames for other shards are copied into `forwards`, for the owner to hand on once it has released this shard. Returns whether frames arrived.
    fn poll(&mut self, wakers: &mut Vec<Waker>, forwards: &mut Vec<Forward>) -> bool {
        let now = time::monotonic_nanoseconds();
        let due = self
            .stack
            .next_deadline()
            .is_some_and(|deadline| deadline <= now);
        let Some(device) = &mut self.device else {
            // Without a device, only loopback's timers run.
            if due {
                self.stack.poll(now, &mut Sink(None));
            }
            return false;
        };
        let stack = &mut self.stack;
        #[cfg(feature = "ipv4")]
        let index = self.index;
        // Room in the transmit queue wakes the senders waiting for it, and lets blocked connections go on.
        if device.reclaim() > 0 && !self.transmit_waiters.is_empty() {
            device.disable_transmit_interrupts();
            wakers.append(&mut self.transmit_waiters);
        }
        if stack.is_blocked() {
            stack.retry_blocked(now, &mut Sink(Some(&mut device.transmitter())));
        }
        // With offloads off, the device is not trusted to have verified checksums either.
        let offload = OFFLOAD.load(Ordering::Relaxed);
        // Each connection answers the batch's segments at once, after it: one acknowledgment for all, as Linux's after GRO.
        stack.defer_transmissions();
        let received = device.receive(BATCH, |frame, verified, mut transmitter| {
            let verified = verified && offload;
            #[cfg(feature = "ipv4")]
            trace_dhcp(frame, Some(index));
            let steering = stack.steer(frame);
            if matches!(steering, Steering::Here | Steering::Everywhere) {
                let sink = &mut Sink(Some(&mut transmitter));
                receive_into(stack, frame, verified, now, sink, wakers);
            }
            if steering != Steering::Here {
                forwards.push((steering, frame.to_vec(), verified));
            }
        });
        stack.transmit_deferred(now, &mut Sink(Some(&mut device.transmitter())));
        if due {
            stack.poll(now, &mut Sink(Some(&mut device.transmitter())));
        }
        device.flush();
        self.received += received as u64;
        received > 0
    }

    /// For the owner, before it parks: when the stack's timers next need `poll`, which the owner's wait is to end by, kept as the deadline it waits for, which a transmission needing sooner wakes it from.
    fn next_deadline(&mut self) -> Option<u64> {
        self.waited = self.stack.next_deadline();
        self.waited
    }

    /// For the owner, before it parks: ask for an interrupt when frames arrive, and when transmitted frames complete if a connection waits for room. Returns `false` if either happened already, so that the owner must poll instead.
    fn prepare_wait(&mut self) -> bool {
        let blocked = self.stack.is_blocked();
        self.device.as_mut().is_none_or(|device| {
            device.enable_receive_interrupts() && (!blocked || device.enable_transmit_interrupts())
        })
    }

    /// For the owner, after it wakes: stop interrupts while it polls.
    pub fn finish_wait(&mut self) {
        if let Some(device) = &mut self.device {
            device.disable_receive_interrupts();
            if self.transmit_waiters.is_empty() {
                device.disable_transmit_interrupts();
            }
        }
    }
}
