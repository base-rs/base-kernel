// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The tree's nodes and their properties, and their `reg` and `interrupts`, decoded as their parents' cells give them.

use crate::{DeviceTree, Interrupt, Record};

/// A property: its name, from the strings block, and its value, as the tree has it, big-endian.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Property<'a> {
    pub name: &'a str,
    pub value: &'a [u8],
}

impl<'a> Property<'a> {
    /// The value as one 32-bit cell, if it is exactly one.
    pub fn as_u32(self) -> Option<u32> {
        <[u8; 4]>::try_from(self.value).ok().map(u32::from_be_bytes)
    }

    /// The value as one or two cells, the first the more significant, as a property of 64 bits, such as `cpu-release-addr`, may be.
    pub fn as_u64(self) -> Option<u64> {
        matches!(self.value.len(), 4 | 8).then(|| integer(self.value))
    }

    /// The value's 32-bit cells; bytes after the last whole cell are left out.
    pub fn cells(self) -> impl Iterator<Item = u32> + 'a {
        self.value
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_be_bytes)
    }

    /// The value as a list of NUL-terminated strings, such as `compatible`; none if it does not end with a NUL, and without those that are not UTF-8.
    pub fn strings(self) -> impl Iterator<Item = &'a str> + 'a {
        self.value
            .strip_suffix(b"\0")
            .into_iter()
            .flat_map(|strings| strings.split(|byte| *byte == 0))
            .filter_map(|string| core::str::from_utf8(string).ok())
    }

    /// The value's first string, which a property of one string, such as `status`, is.
    pub fn as_str(self) -> Option<&'a str> {
        self.strings().next()
    }
}

/// A range of addresses, such as an entry of a node's `reg`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub address: u64,
    pub size: u64,
}

/// A node of a tree, `'t` the tree's borrow and `'a` its bytes'.
#[derive(Clone, Copy)]
pub struct Node<'t, 'a> {
    tree: &'t DeviceTree<'a>,
    index: usize,
}

impl<'t, 'a> Node<'t, 'a> {
    pub(crate) fn new(tree: &'t DeviceTree<'a>, index: usize) -> Self {
        Self { tree, index }
    }

    fn record(self) -> &'t Record<'a> {
        &self.tree.nodes[self.index]
    }

    /// The node's full name, such as `pl011@9000000`, or the root's, which is empty.
    pub fn name(self) -> &'a str {
        self.record().name
    }

    /// The part of the name after `@`, which is the node's first address, such as `9000000`.
    pub fn unit_address(self) -> Option<&'a str> {
        self.name()
            .split_once('@')
            .map(|(_, unit_address)| unit_address)
    }

    /// The node's parent, which the root alone has none of.
    pub fn parent(self) -> Option<Self> {
        self.record()
            .parent
            .map(|index| Self::new(self.tree, index))
    }

    /// The node's children, in the tree's order.
    pub fn children(self) -> impl Iterator<Item = Self> {
        let tree = self.tree;
        let end = self.record().end;
        let mut next = self.index + 1;
        core::iter::from_fn(move || {
            let index = next;
            (index < end).then(|| {
                next = tree.nodes[index].end;
                Self::new(tree, index)
            })
        })
    }

    /// The first child named `name`, in full, or without its unit address.
    pub fn child(self, name: &str) -> Option<Self> {
        self.children()
            .find(|child| child.name() == name || child.name().split('@').next() == Some(name))
    }

    /// The node at `path` below this one, its components separated by `/`.
    pub(crate) fn descend(self, path: &str) -> Option<Self> {
        path.split('/')
            .filter(|component| !component.is_empty())
            .try_fold(self, Self::child)
    }

    /// The node's properties, in the tree's order.
    pub fn properties(self) -> impl Iterator<Item = Property<'a>> {
        self.tree.properties[self.record().properties.clone()]
            .iter()
            .copied()
    }

    /// The property named `name`.
    pub fn property(self, name: &str) -> Option<Property<'a>> {
        self.properties().find(|property| property.name == name)
    }

    /// Whether the node has the property named `name`, as a flag such as `dma-coherent` is given, without a value.
    pub fn has_property(self, name: &str) -> bool {
        self.property(name).is_some()
    }

    /// The strings of `compatible`, the most specific first.
    pub fn compatible(self) -> impl Iterator<Item = &'a str> {
        self.property("compatible")
            .into_iter()
            .flat_map(Property::strings)
    }

    /// Whether `compatible` lists `compatible`.
    pub fn is_compatible(self, compatible: &str) -> bool {
        self.compatible().any(|entry| entry == compatible)
    }

    /// Whether the node is enabled: without `status`, or with `okay` or `ok`.
    pub fn is_enabled(self) -> bool {
        self.property("status")
            .is_none_or(|status| matches!(status.as_str(), Some("okay" | "ok")))
    }

    /// The node's `device_type`, such as `memory` or `cpu`.
    pub fn device_type(self) -> Option<&'a str> {
        self.property("device_type")?.as_str()
    }

    /// The node's phandle, by which other nodes refer to it: `phandle`, or the older `linux,phandle`.
    pub fn phandle(self) -> Option<u32> {
        self.property("phandle")
            .or_else(|| self.property("linux,phandle"))
            .and_then(Property::as_u32)
    }

    /// The cells of an address in the node's children's `reg`, `#address-cells`, 2 without it.
    pub fn address_cells(self) -> u32 {
        self.property("#address-cells")
            .and_then(Property::as_u32)
            .unwrap_or(2)
    }

    /// The cells of a size in the node's children's `reg`, `#size-cells`, 1 without it.
    pub fn size_cells(self) -> u32 {
        self.property("#size-cells")
            .and_then(Property::as_u32)
            .unwrap_or(1)
    }

    /// The node's `reg`, as its parent's `#address-cells` and `#size-cells` give its entries; none if it has none, or if they cannot be decoded: of more than 2 cells an address or a size, of no cells at all, or not whole.
    pub fn reg(self) -> Option<impl Iterator<Item = Region> + 'a> {
        let (address_cells, size_cells) = self.parent().map_or((2, 1), |parent| {
            (parent.address_cells(), parent.size_cells())
        });
        let records = records(self.property("reg")?.value, [address_cells, size_cells])?;
        Some(records.map(|[address, size]| Region { address, size }))
    }

    /// The first entry of the node's `reg`.
    pub fn region(self) -> Option<Region> {
        self.reg()?.next()
    }

    /// The node's interrupt parent, as Linux finds it: the node `interrupt-parent` names, or else the node's parent, repeatedly, until one with `#interrupt-cells`, which is an interrupt controller or a nexus; none if they reach the root without one, name no node, or go round in a circle.
    pub fn interrupt_parent(self) -> Option<Self> {
        let mut node = self;
        for _ in 0..self.tree.nodes.len() {
            node = match node.property("interrupt-parent").and_then(Property::as_u32) {
                Some(phandle) => self.tree.find_phandle(phandle)?,
                None => node.parent()?,
            };
            if node.has_property("#interrupt-cells") {
                return Some(node);
            }
        }
        None
    }

    /// The node's `interrupts`, each of three cells, as an interrupt parent of 3 `#interrupt-cells`, the GIC, takes them; none unless the parent is one.
    fn specifiers(self) -> Option<impl Iterator<Item = [u64; 3]> + 'a> {
        let value = self.property("interrupts")?.value;
        let parent = self.interrupt_parent()?;
        if parent
            .property("#interrupt-cells")
            .and_then(Property::as_u32)
            != Some(3)
        {
            return None;
        }
        records(value, [1, 1, 1])
    }

    /// The node's interrupts, as the GIC's bindings give them, without those that cannot be decoded.
    pub fn interrupts(self) -> impl Iterator<Item = Interrupt> + 'a {
        self.specifiers()
            .into_iter()
            .flatten()
            .filter_map(Interrupt::decode)
    }

    /// The node's interrupt at `index` of its `interrupts`, if it can be decoded.
    pub fn interrupt(self, index: usize) -> Option<Interrupt> {
        Interrupt::decode(self.specifiers()?.nth(index)?)
    }
}

/// `value` as records of `fields`, each field of as many cells as `fields` gives, two at most, and read as one integer; none if a field has more than two cells, the records none at all, or the value is not of whole records.
pub(crate) fn records<const N: usize>(
    value: &[u8],
    fields: [u32; N],
) -> Option<impl Iterator<Item = [u64; N]> + '_> {
    let width = fields.iter().try_fold(0, |width, cells| {
        (*cells <= 2).then_some(width + *cells as usize * 4)
    })?;
    if width == 0 || !value.len().is_multiple_of(width) {
        return None;
    }
    Some(value.chunks_exact(width).map(move |record| {
        let mut offset = 0;
        fields.map(|cells| {
            let field = &record[offset..offset + cells as usize * 4];
            offset += field.len();
            integer(field)
        })
    }))
}

/// The big-endian integer of `bytes`, eight at most.
pub(crate) fn integer(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0, |value, byte| (value << 8) | u64::from(*byte))
}
