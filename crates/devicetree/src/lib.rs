// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Flattened device trees, as the devicetree specification (v0.4) lays them out, of version 16 or 17, for base-kernel's aarch64 port: QEMU's `virt` machine, Firecracker and Cloud Hypervisor boot a kernel through Linux's arm64 Image protocol with a tree's physical address in `x0`, and the tree says where the machine's memory, CPUs, interrupt controller, timer, PCI host bridges and console are.
//!
//! Independent of the kernel, so that it builds and tests on the host. [`DeviceTree::parse`] checks the whole tree once, its header, its blocks' bounds and its structure block's tokens, so that a malformed tree is refused with an [`Error`] rather than read out of bounds, and keeps its nodes and properties as an index into the tree's bytes, which it does not copy. Its [`Node`]s are then found by path, alias, `compatible` or phandle, and their `reg` and `interrupts` decoded, as their parents' cells give them. The queries the kernel needs, [`DeviceTree::memory`], [`DeviceTree::reserved`], [`DeviceTree::bootargs`], [`DeviceTree::cpus`], [`DeviceTree::psci`], [`DeviceTree::interrupt_controller`], [`DeviceTree::timer`], [`DeviceTree::pci_hosts`], [`DeviceTree::console`] and [`DeviceTree::rtc`], follow Linux's bindings and leave out disabled nodes; a property one cannot decode, such as a `reg` of more than two cells an address, leaves out what it would have given rather than failing the tree.
//!
//! Addresses are taken as their nodes give them, not translated through their parents' `ranges`: the machines this reads give their devices' parents none, or empty ones, which map addresses as they are.

#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod console;
mod cpu;
mod error;
mod interrupt;
mod memory;
mod node;
mod parse;
mod pci;

#[cfg(test)]
mod builder;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_machines;

pub use console::{Uart, UartKind};
pub use cpu::{Conduit, Cpu, EnableMethod, Psci, PsciVersion};
pub use error::Error;
pub use interrupt::{Gic, GicV2, GicV3, Interrupt, InterruptKind, Its, Timer, Trigger, V2mFrame};
pub use memory::Reserved;
pub use node::{Node, Property, Region};
pub use parse::MAXIMUM_SIZE;
pub use pci::{MsiMap, PciHost, Space, Window};

use alloc::vec::Vec;
use core::ops::Range;

/// A flattened device tree, checked whole: its nodes, in the order its structure block has them, each after its parent, and their properties, borrowed from the tree's bytes.
pub struct DeviceTree<'a> {
    /// The memory reservation block's entries, 16 bytes each, without its terminating one.
    pub(crate) reservations: &'a [u8],
    pub(crate) nodes: Vec<Record<'a>>,
    pub(crate) properties: Vec<Property<'a>>,
    /// The header's `boot_cpuid_phys`.
    pub(crate) boot_cpu: u32,
    /// The header's `totalsize`.
    pub(crate) total_size: u32,
}

/// A node as parsed: its name; its parent's index, which the root alone has none of; one past the index of its last descendant, where its next sibling is; and the range of its properties among the tree's.
pub(crate) struct Record<'a> {
    pub(crate) name: &'a str,
    pub(crate) parent: Option<usize>,
    pub(crate) end: usize,
    pub(crate) properties: Range<usize>,
}

impl<'a> DeviceTree<'a> {
    /// The physical ID of the CPU the tree was given to, from its header (`boot_cpuid_phys`): on aarch64, the low 32 bits of its CPU node's `reg`.
    pub fn boot_cpu(&self) -> u32 {
        self.boot_cpu
    }

    /// The tree's size in bytes, from its header (`totalsize`): the memory it occupies, which a kernel leaves as it is while it reads the tree.
    pub fn total_size(&self) -> u32 {
        self.total_size
    }

    /// The root node, `/`.
    pub fn root(&self) -> Node<'_, 'a> {
        Node::new(self, 0)
    }

    /// Every node, each before its children, as the structure block has them.
    pub fn nodes(&self) -> impl Iterator<Item = Node<'_, 'a>> {
        (0..self.nodes.len()).map(move |index| Node::new(self, index))
    }

    /// The node at `path`: absolute, such as `/cpus/cpu@0`, or beginning with an alias, such as `serial0`, which `/aliases` gives the absolute path of. Each component names a child by its full name or, as Linux allows, by its name without its unit address.
    pub fn find(&self, path: &str) -> Option<Node<'_, 'a>> {
        match path.strip_prefix('/') {
            Some(path) => self.root().descend(path),
            None => {
                let (alias, rest) = path.split_once('/').unwrap_or((path, ""));
                let target = self.alias(alias)?.strip_prefix('/')?;
                self.root().descend(target)?.descend(rest)
            }
        }
    }

    /// The path `/aliases` gives the alias `name`.
    pub fn alias(&self, name: &str) -> Option<&'a str> {
        self.root().child("aliases")?.property(name)?.as_str()
    }

    /// Every node whose `compatible` lists `compatible`, enabled or not.
    pub fn find_compatible(&self, compatible: &str) -> impl Iterator<Item = Node<'_, 'a>> {
        self.nodes()
            .filter(move |node| node.is_compatible(compatible))
    }

    /// The node whose `phandle`, or `linux,phandle`, is `phandle`.
    pub fn find_phandle(&self, phandle: u32) -> Option<Node<'_, 'a>> {
        self.nodes().find(|node| node.phandle() == Some(phandle))
    }

    /// `/chosen`, where the boot's parameters are.
    pub fn chosen(&self) -> Option<Node<'_, 'a>> {
        self.root().child("chosen")
    }

    /// The node `/chosen`'s `stdout-path` names, without its options after `:` (as in `serial0:115200n8`), its alias resolved.
    pub fn stdout(&self) -> Option<Node<'_, 'a>> {
        let path = self.chosen()?.property("stdout-path")?.as_str()?;
        self.find(path.split(':').next().unwrap_or_default())
    }

    /// The kernel's command line, `/chosen`'s `bootargs`, without its terminating NUL.
    pub fn bootargs(&self) -> Option<&'a [u8]> {
        let value = self.chosen()?.property("bootargs")?.value;
        Some(value.strip_suffix(b"\0").unwrap_or(value))
    }

    /// The memory reservation block's entries, in its order.
    pub fn reservations(&self) -> impl Iterator<Item = Region> + 'a {
        let (entries, _) = self.reservations.as_chunks::<16>();
        entries.iter().map(|entry| Region {
            address: node::integer(&entry[..8]),
            size: node::integer(&entry[8..]),
        })
    }

    /// The real-time clock: the first enabled PL031's registers.
    pub fn rtc(&self) -> Option<Region> {
        self.enabled_compatible(&["arm,pl031"])?.region()
    }

    /// The first enabled node, in the tree's order, compatible with any of `compatibles`.
    pub(crate) fn enabled_compatible(&self, compatibles: &[&str]) -> Option<Node<'_, 'a>> {
        self.nodes().find(|node| {
            node.is_enabled()
                && compatibles
                    .iter()
                    .any(|compatible| node.is_compatible(compatible))
        })
    }
}
