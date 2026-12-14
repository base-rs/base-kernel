// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! base-kernel's network protocols.
//!
//! Independent of the kernel and its devices, so that they build, test and fuzz on the host: a [`Stack`] takes received frames and the time, writes the frames to send through a [`FrameSink`], and says when its timers next need it. The kernel's network module (`base_kernel_system::network`) connects it to devices and sockets.
//!
//! So far: Ethernet, ARP with a neighbor table, IPv4 without fragmentation, ICMP echo, and UDP sockets, over an Ethernet interface and loopback.

#![no_std]

extern crate alloc;

pub mod arp;
pub mod checksum;
mod error;
pub mod ethernet;
pub mod icmp;
pub mod ipv4;
pub mod neighbors;
mod stack;
pub mod udp;
mod udp_sockets;

pub use error::Error;
pub use stack::{DATAGRAM_LIMIT, FRAME_LIMIT, FrameSink, MTU, Stack};
pub use udp_sockets::{Datagram, EPHEMERAL_PORTS, QUEUE_LIMIT, SocketId};

use ethernet::MacAddress;
use ipv4::Cidr;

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
}
