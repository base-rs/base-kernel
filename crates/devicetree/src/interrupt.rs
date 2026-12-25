// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Interrupts, three cells each as the GIC's bindings give them, and the interrupt controller and timer the kernel programs: GICv3, with its redistributors and ITSs, or GICv2, with its GICv2m frames; and the generic timer's four interrupts.

use crate::{DeviceTree, Node, Property, Region};
use alloc::vec::Vec;

/// An interrupt's kind, its first cell, which says the range of INTIDs its number is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterruptKind {
    /// A shared peripheral interrupt, 0: INTID 32 and on.
    Spi,
    /// A private peripheral interrupt, each CPU's own, 1: INTID 16 and on.
    Ppi,
    /// An SPI of GICv3.1's extended range, 2: INTID 4096 and on.
    ExtendedSpi,
    /// A PPI of GICv3.1's extended range, 3: INTID 1056 and on.
    ExtendedPpi,
}

/// How an interrupt is triggered, which the GIC's configuration registers take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// By an edge, rising or falling: the flags' bit 0 or 1.
    Edge,
    /// By a level, high or low, or as the flags give none.
    Level,
}

/// An interrupt, as the GIC's bindings give it: its kind, its number within its kind's range, and its flags, the third cell, whose bits 0 to 3 are its trigger, and, for a PPI of GICv2, bits 8 to 15 the CPUs it reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interrupt {
    pub kind: InterruptKind,
    pub number: u32,
    pub trigger: Trigger,
    pub flags: u32,
}

impl Interrupt {
    /// The interrupt of an entry of `interrupts`, its three cells; none if its kind is not one the bindings define, or its number is beyond its kind's range.
    pub(crate) fn decode([kind, number, flags]: [u64; 3]) -> Option<Self> {
        let (kind, count) = match kind {
            0 => (InterruptKind::Spi, 988),
            1 => (InterruptKind::Ppi, 16),
            2 => (InterruptKind::ExtendedSpi, 1024),
            3 => (InterruptKind::ExtendedPpi, 64),
            _ => return None,
        };
        let trigger = if flags & 0b11 != 0 {
            Trigger::Edge
        } else {
            Trigger::Level
        };
        (number < count).then_some(Self {
            kind,
            number: number as u32,
            trigger,
            flags: flags as u32,
        })
    }

    /// The interrupt's INTID, the GIC's number for it: an SPI's number plus 32, a PPI's plus 16, an extended SPI's plus 4096, and an extended PPI's plus 1056.
    pub fn id(self) -> u32 {
        self.number
            + match self.kind {
                InterruptKind::Spi => 32,
                InterruptKind::Ppi => 16,
                InterruptKind::ExtendedSpi => 4096,
                InterruptKind::ExtendedPpi => 1056,
            }
    }
}

/// The interrupt controller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gic {
    V3(GicV3),
    V2(GicV2),
}

/// A GICv3 (`arm,gic-v3`): its distributor, its redistributors' regions, as many as `#redistributor-regions` says, 1 without it, and its enabled ITSs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GicV3 {
    pub distributor: Region,
    pub redistributors: Vec<Region>,
    pub its: Vec<Its>,
    pub phandle: Option<u32>,
}

/// An interrupt translation service of a GICv3 (`arm,gic-v3-its`), which translates PCI devices' MSIs: its registers, its phandle, by which `msi-parent` and `msi-map` name it, and whether it says it is an MSI controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Its {
    pub region: Region,
    pub phandle: Option<u32>,
    pub msi_controller: bool,
}

/// A GICv2 (`arm,gic-400` or `arm,cortex-a15-gic`): its distributor, its CPU interface, and its enabled GICv2m frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GicV2 {
    pub distributor: Region,
    pub cpu_interface: Region,
    pub frames: Vec<V2mFrame>,
    pub phandle: Option<u32>,
}

/// A GICv2m frame (`arm,gic-v2m-frame`), which turns MSIs into SPIs: its registers, its phandle, whether it says it is an MSI controller, and the SPIs it raises, `arm,msi-base-spi` and `arm,msi-num-spis`, if it gives them rather than its registers saying so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct V2mFrame {
    pub region: Region,
    pub phandle: Option<u32>,
    pub msi_controller: bool,
    pub base_spi: Option<u32>,
    pub spi_count: Option<u32>,
}

/// The generic timer (`arm,armv8-timer` or `arm,armv7-timer`): its four PPIs, in the bindings' order, of which the kernel, at EL1 in a virtual machine, uses the virtual timer's; and `clock-frequency`, which firmware that does not set `CNTFRQ_EL0` gives instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timer {
    pub secure_physical: Option<Interrupt>,
    pub physical: Option<Interrupt>,
    pub virtual_timer: Option<Interrupt>,
    pub hypervisor: Option<Interrupt>,
    pub frequency: Option<u32>,
}

impl<'a> DeviceTree<'a> {
    /// The interrupt controller: the first enabled GICv3 or GICv2; none if its distributor's registers, or a GICv2's CPU interface's, cannot be decoded.
    pub fn interrupt_controller(&self) -> Option<Gic> {
        let node = self.enabled_compatible(&["arm,gic-v3", "arm,gic-400", "arm,cortex-a15-gic"])?;
        let mut reg = node.reg()?;
        let distributor = reg.next()?;
        let phandle = node.phandle();
        if node.is_compatible("arm,gic-v3") {
            let count = node
                .property("#redistributor-regions")
                .and_then(Property::as_u32)
                .unwrap_or(1);
            let its = enabled_children(node, "arm,gic-v3-its")
                .filter_map(|its| {
                    Some(Its {
                        region: its.region()?,
                        phandle: its.phandle(),
                        msi_controller: its.has_property("msi-controller"),
                    })
                })
                .collect();
            Some(Gic::V3(GicV3 {
                distributor,
                redistributors: reg.take(count as usize).collect(),
                its,
                phandle,
            }))
        } else {
            let cpu_interface = reg.next()?;
            let frames = enabled_children(node, "arm,gic-v2m-frame")
                .filter_map(|frame| {
                    Some(V2mFrame {
                        region: frame.region()?,
                        phandle: frame.phandle(),
                        msi_controller: frame.has_property("msi-controller"),
                        base_spi: frame
                            .property("arm,msi-base-spi")
                            .and_then(Property::as_u32),
                        spi_count: frame
                            .property("arm,msi-num-spis")
                            .and_then(Property::as_u32),
                    })
                })
                .collect();
            Some(Gic::V2(GicV2 {
                distributor,
                cpu_interface,
                frames,
                phandle,
            }))
        }
    }

    /// The generic timer: the first enabled one's interrupts, each none if it is missing or cannot be decoded.
    pub fn timer(&self) -> Option<Timer> {
        let node = self.enabled_compatible(&["arm,armv8-timer", "arm,armv7-timer"])?;
        Some(Timer {
            secure_physical: node.interrupt(0),
            physical: node.interrupt(1),
            virtual_timer: node.interrupt(2),
            hypervisor: node.interrupt(3),
            frequency: node.property("clock-frequency").and_then(Property::as_u32),
        })
    }

    /// The performance monitors' overflow interrupt (`arm,armv8-pmuv3`), each CPU's PPI: the first enabled node's first interrupt; none without one, or if it cannot be decoded.
    pub fn performance_monitor(&self) -> Option<Interrupt> {
        self.enabled_compatible(&["arm,armv8-pmuv3"])?.interrupt(0)
    }
}

/// The enabled children of `node` compatible with `compatible`.
fn enabled_children<'t, 'a>(
    node: Node<'t, 'a>,
    compatible: &str,
) -> impl Iterator<Item = Node<'t, 'a>> {
    node.children()
        .filter(move |child| child.is_enabled() && child.is_compatible(compatible))
}
