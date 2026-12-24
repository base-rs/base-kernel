// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The console's UART: a PL011, as QEMU's `virt` machine has it, or a 16550, as Firecracker and Cloud Hypervisor have it.

use crate::{DeviceTree, Interrupt, Node, Property, Region};

/// The UARTs the kernel drives, by their `compatible`.
const PL011: &str = "arm,pl011";
const NS16550: [&str; 3] = ["ns16550a", "ns16550", "snps,dw-apb-uart"];

/// The console's UART: its kind, its registers, its first interrupt, and its input clock, `clock-frequency`, if it gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uart {
    pub kind: UartKind,
    pub region: Region,
    pub interrupt: Option<Interrupt>,
    pub clock_frequency: Option<u32>,
}

/// A UART's kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UartKind {
    /// Arm's PL011 (`arm,pl011`).
    Pl011,
    /// A 16550 (`ns16550a`, `ns16550` or `snps,dw-apb-uart`), its registers `1 << register_shift` bytes apart (`reg-shift`, 0 without it), each accessed `register_width` bytes at a time (`reg-io-width`, 1 without it).
    Ns16550 {
        register_shift: u32,
        register_width: u32,
    },
}

impl<'a> DeviceTree<'a> {
    /// The console: the UART `/chosen`'s `stdout-path` names, if it is an enabled one the kernel drives, or else the first enabled one in the tree.
    pub fn console(&self) -> Option<Uart> {
        self.stdout().and_then(uart).or_else(|| {
            let compatibles = [PL011, NS16550[0], NS16550[1], NS16550[2]];
            self.enabled_compatible(&compatibles).and_then(uart)
        })
    }
}

/// The UART `node` is, if it is enabled, of a kind the kernel drives, and its registers can be decoded.
fn uart(node: Node<'_, '_>) -> Option<Uart> {
    let cell = |name, default| {
        node.property(name)
            .and_then(Property::as_u32)
            .unwrap_or(default)
    };
    let kind = if node.is_compatible(PL011) {
        UartKind::Pl011
    } else if NS16550
        .iter()
        .any(|compatible| node.is_compatible(compatible))
    {
        UartKind::Ns16550 {
            register_shift: cell("reg-shift", 0),
            register_width: cell("reg-io-width", 1),
        }
    } else {
        return None;
    };
    if !node.is_enabled() {
        return None;
    }
    Some(Uart {
        kind,
        region: node.region()?,
        interrupt: node.interrupt(0),
        clock_frequency: node.property("clock-frequency").and_then(Property::as_u32),
    })
}
