// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The machine's memory, and what of it is reserved.

use crate::{DeviceTree, Node, Region};
use alloc::vec::Vec;

/// A reserved region: of the memory reservation block, or a child of `/reserved-memory`, which may say it is not to be mapped at all (`no-map`), as firmware's own memory may need.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reserved {
    pub region: Region,
    pub no_map: bool,
}

impl<'a> DeviceTree<'a> {
    /// The memory: every region of every enabled node of `device_type` `memory`, in the tree's order.
    pub fn memory(&self) -> Vec<Region> {
        self.nodes()
            .filter(|node| node.is_enabled() && node.device_type() == Some("memory"))
            .flat_map(|node| node.reg().into_iter().flatten())
            .collect()
    }

    /// The reserved regions: the memory reservation block's entries, then every region of every enabled child of `/reserved-memory`. A child without `reg`, which asks for memory to be allocated anywhere by its `size`, is left out.
    pub fn reserved(&self) -> Vec<Reserved> {
        let block = self.reservations().map(|region| Reserved {
            region,
            no_map: false,
        });
        let nodes = self
            .root()
            .child("reserved-memory")
            .into_iter()
            .flat_map(Node::children)
            .filter(|node| node.is_enabled())
            .flat_map(|node| {
                let no_map = node.has_property("no-map");
                node.reg()
                    .into_iter()
                    .flatten()
                    .map(move |region| Reserved { region, no_map })
            });
        block.chain(nodes).collect()
    }
}
