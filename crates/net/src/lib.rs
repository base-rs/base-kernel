// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! base-kernel's network protocols.
//!
//! Independent of the kernel and its devices, so that they build, test and fuzz on the host: a [`Stack`] takes received frames and the time, writes the frames to send through a [`FrameSink`], and says when its timers next need it. The kernel's network module (`base_kernel_system::network`) connects it to devices and sockets.
//!
//! So far: Ethernet; IPv4 without fragmentation, with ARP, ICMP echo and a DHCP client, which the default `ipv4` feature builds; IPv6, with neighbor discovery, stateless address autoconfiguration and ICMPv6 echo; and UDP sockets and TCP over both, with dual-stack sockets; over an Ethernet interface and loopback.

#![no_std]

extern crate alloc;

mod address;
#[cfg(feature = "ipv4")]
pub mod arp;
pub mod checksum;
#[cfg(feature = "ipv4")]
pub mod dhcp;
pub mod dhcpv6;
pub mod dns;
mod error;
pub mod ethernet;
#[cfg(feature = "ipv4")]
pub mod icmp;
pub mod icmpv6;
pub mod ipv4;
pub mod ipv6;
pub mod neighbors;
pub mod parameters;
pub mod siphash;
pub mod slaac;
mod stack;
pub mod tcp;
pub mod udp;
mod udp_sockets;

pub use error::Error;

/// Which task a waker wakes, as `Waker::will_wake` compares wakers: its data and its vtable, by address, without a clone of it, which would count one more reference to the task. Valid as long as the waker it was taken from could be: for a future's own task, while the future lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WakerIdentity {
    data: usize,
    vtable: usize,
}

impl WakerIdentity {
    pub fn of(waker: &core::task::Waker) -> Self {
        Self {
            data: waker.data() as usize,
            vtable: core::ptr::from_ref(waker.vtable()) as usize,
        }
    }

    /// Whether `waker` wakes the task this identifies.
    pub fn matches(&self, waker: &core::task::Waker) -> bool {
        *self == Self::of(waker)
    }
}

/// Whether this build carries IPv4: the default `ipv4` feature. The selector and the kernel consult it, so that they agree with the stack.
pub const IPV4: bool = cfg!(feature = "ipv4");
pub use stack::{
    DATAGRAM_LIMIT, FRAME_LIMIT, FrameSink, LOOPBACK_SEGMENT_LIMIT, MTU, SEGMENT_LIMIT,
    Segmentation, Stack, Steering,
};
pub use udp_sockets::{Datagram, EPHEMERAL_PORTS, QUEUE_LIMIT, SocketId};

use ethernet::MacAddress;
use ipv4::Cidr;

/// The earlier of two deadlines, either of which may be none: for the stack's deadlines, which are asked for at every transmission, so without the copies an iterator over an array of them compiles to.
#[inline]
pub(crate) fn earlier(first: Option<u64>, second: Option<u64>) -> Option<u64> {
    match (first, second) {
        (Some(first), Some(second)) => Some(first.min(second)),
        (first, second) => first.or(second),
    }
}

/// The `N` bytes of `bytes` at `offset`, for fields of a header whose length was checked when it was taken.
fn field<const N: usize>(bytes: &[u8], offset: usize) -> [u8; N] {
    core::array::from_fn(|index| bytes[offset + index])
}

/// One Ethernet interface's IPv4 configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interface {
    pub mac: MacAddress,
    pub address: Cidr,
    /// The router for destinations off the interface's network, if any.
    pub gateway: Option<ipv4::Address>,
    /// The largest IPv4 packet the interface sends: `MTU`, or less, as DHCP may say.
    pub mtu: usize,
}

impl Interface {
    /// Whether the interface has an address, rather than `Cidr::UNSPECIFIED`.
    pub fn is_configured(&self) -> bool {
        self.address != Cidr::UNSPECIFIED
    }

    /// Whether `address` is a broadcast address on this interface: the limited broadcast, or the network's.
    pub fn is_broadcast(&self, address: ipv4::Address) -> bool {
        address == ipv4::Address::BROADCAST || Some(address) == self.address.broadcast()
    }

    /// Whether a host at `address` could be a neighbor on this interface: a routable address on its network, or its gateway, and not this host's own or a broadcast address.
    pub fn could_be_neighbor(&self, address: ipv4::Address) -> bool {
        address != self.address.address
            && address.is_routable()
            && !self.is_broadcast(address)
            && (self.address.contains(address) || Some(address) == self.gateway)
    }
}
