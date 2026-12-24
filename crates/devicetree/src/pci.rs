// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! PCI host bridges with an ECAM (`pci-host-ecam-generic`), as QEMU's `virt` machine, Cloud Hypervisor and Firecracker have them: the ECAM, the buses it reaches, and the windows of CPU addresses its `ranges` map to PCI's.

use crate::node::records;
use crate::{DeviceTree, Node, Property, Region};
use alloc::vec::Vec;

/// A PCI host bridge: its ECAM, the configuration space of buses `first_bus` to `last_bus`, 1 MiB a bus from the first; its PCI domain, `linux,pci-domain`; its windows; whether its devices' DMA is coherent with the CPUs' caches, `dma-coherent`; and its devices' MSIs' controller, `msi-parent`'s phandle, or its map of requester IDs to controllers, `msi-map`, whose requester IDs are masked by `msi-map-mask` first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PciHost {
    pub ecam: Region,
    pub first_bus: u8,
    pub last_bus: u8,
    pub domain: u32,
    pub windows: Vec<Window>,
    pub dma_coherent: bool,
    pub msi_parent: Option<u32>,
    pub msi_map: Vec<MsiMap>,
    pub msi_map_mask: u32,
}

/// A window of `ranges`: `size` bytes of PCI's `space` from `pci_address`, which the CPU reaches from `cpu_address`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub space: Space,
    pub prefetchable: bool,
    pub pci_address: u64,
    pub cpu_address: u64,
    pub size: u64,
}

/// A PCI address space, bits 24 and 25 of a PCI address's first cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Space {
    Configuration,
    Io,
    Memory32,
    Memory64,
}

/// An entry of `msi-map`: requester IDs from `requester_id_base`, `length` of them, whose MSIs the controller of phandle `controller` takes, as IDs from `msi_base`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MsiMap {
    pub requester_id_base: u32,
    pub controller: u32,
    pub msi_base: u32,
    pub length: u32,
}

impl<'a> DeviceTree<'a> {
    /// The enabled PCI host bridges with an ECAM whose `reg` can be decoded, in the tree's order. Without `bus-range`, or with one that cannot be decoded or ends before it starts, a bridge reaches buses 0 to 255; its windows are those of its `ranges` that can be decoded, of 3 cells a PCI address, as many as its parent's `#address-cells` a CPU address, and its own `#size-cells` a size.
    pub fn pci_hosts(&self) -> Vec<PciHost> {
        self.nodes()
            .filter(|node| node.is_enabled() && node.is_compatible("pci-host-ecam-generic"))
            .filter_map(|node| {
                let [first_bus, last_bus] = node
                    .property("bus-range")
                    .and_then(|property| records(property.value, [1, 1])?.next())
                    .filter(|[first, last]| first <= last)
                    .unwrap_or([0, 255]);
                let msi_map = node
                    .property("msi-map")
                    .and_then(|property| records(property.value, [1, 1, 1, 1]))
                    .into_iter()
                    .flatten()
                    .map(|[requester_id_base, controller, msi_base, length]| MsiMap {
                        requester_id_base: requester_id_base as u32,
                        controller: controller as u32,
                        msi_base: msi_base as u32,
                        length: length as u32,
                    })
                    .collect();
                Some(PciHost {
                    ecam: node.region()?,
                    first_bus: first_bus.min(255) as u8,
                    last_bus: last_bus.min(255) as u8,
                    domain: node
                        .property("linux,pci-domain")
                        .and_then(Property::as_u32)
                        .unwrap_or(0),
                    windows: windows(node),
                    dma_coherent: node.has_property("dma-coherent"),
                    msi_parent: node
                        .property("msi-parent")
                        .and_then(|property| property.cells().next()),
                    msi_map,
                    msi_map_mask: node
                        .property("msi-map-mask")
                        .and_then(Property::as_u32)
                        .unwrap_or(u32::MAX),
                })
            })
            .collect()
    }
}

/// The windows of the bridge `node`'s `ranges`, if its `#address-cells` is PCI's 3: a PCI address's first cell, then its 64 bits.
fn windows(node: Node<'_, '_>) -> Vec<Window> {
    let parent_cells = node.parent().map_or(2, Node::address_cells);
    let fields = [1, 2, parent_cells, node.size_cells()];
    node.property("ranges")
        .filter(|_| node.address_cells() == 3)
        .and_then(|property| records(property.value, fields))
        .into_iter()
        .flatten()
        .map(|[high, pci_address, cpu_address, size]| Window {
            space: match (high >> 24) & 0b11 {
                0 => Space::Configuration,
                1 => Space::Io,
                2 => Space::Memory32,
                _ => Space::Memory64,
            },
            prefetchable: high & (1 << 30) != 0,
            pci_address,
            cpu_address,
            size,
        })
        .collect()
}
