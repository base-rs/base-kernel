// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! PCI enumeration through the memory-mapped configuration space (ECAM), where the machine says it is (`arch::pci_segments`: ACPI's MCFG on x86_64, the device tree's host bridges on aarch64); or, on an x86_64 machine without one, as GCP's and QEMU's i440FX are, through the legacy configuration ports (mechanism #1, 0xCF8 and 0xCFC, with `pci-ports`), which reach each function's first 256 bytes, where its capabilities are.
//!
//! The firmware has already assigned every BAR, so the kernel reads addresses rather than allocating them. Enumeration walks bridges from bus 0 instead of probing every bus, since each configuration access is a VM exit.

#[cfg(pci_ports)]
use crate::arch::{inb, inl, inw, outl, outw};
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
#[cfg(pci_ports)]
use spin::Mutex;

/// A range of PCI buses whose configuration space is memory-mapped (ECAM): its base, bus 0's, as MCFG gives it; and, where no firmware assigned its functions' BARs, as on QEMU's aarch64 `virt` machine booted directly, the windows of the host bridge's memory space they may be placed in.
#[derive(Clone, Copy, Debug)]
pub struct PciSegment {
    pub base: u64,
    pub segment: u16,
    pub first_bus: u8,
    pub last_bus: u8,
    pub windows: [Option<Window>; 2],
}

/// A window of a host bridge's memory space, at `address` in the CPU's addresses, which are its PCI ones too, that BARs may be placed in: below 4 GiB, or, `wide`, anywhere, as 64-bit BARs may be.
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub address: u64,
    pub size: u64,
    pub wide: bool,
}

/// The legacy mechanism's address and data ports, and the address's enable bit.
#[cfg(pci_ports)]
const CONFIG_ADDRESS: u16 = 0xCF8;
#[cfg(pci_ports)]
const CONFIG_DATA: u16 = 0xCFC;
#[cfg(pci_ports)]
const CONFIG_ENABLE: u32 = 1 << 31;
/// A host bridge's base class and subclass.
#[cfg(pci_ports)]
const CLASS_BRIDGE: u8 = 0x06;
#[cfg(pci_ports)]
const SUBCLASS_HOST: u8 = 0x00;
/// How much of a function's configuration space the legacy ports reach.
#[cfg(pci_ports)]
const PORTS_REACH: u16 = 256;
/// Held across a legacy access, which writes the address and then reads or writes the data.
#[cfg(pci_ports)]
static PORTS: Mutex<()> = Mutex::new(());

const COMMAND: u16 = 0x04;
const COMMAND_IO: u16 = 1 << 0;
const COMMAND_MEMORY: u16 = 1 << 1;
const COMMAND_BUS_MASTER: u16 = 1 << 2;
const COMMAND_INTX_DISABLE: u16 = 1 << 10;
const STATUS_CAPABILITIES: u16 = 1 << 4;
pub const CAPABILITY_MSIX: u8 = 0x11;
pub const CAPABILITY_VENDOR: u8 = 0x09;

/// One PCI function, addressed through its 4 KiB of configuration space.
#[derive(Clone, Copy, Debug)]
pub struct Function {
    config: Config,
    /// The PCI segment, or domain, the function is in.
    pub segment: u16,
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor: u16,
    pub device_id: u16,
}

/// How a function's configuration space is reached: at its address in the ECAM, 4 KiB; or through the legacy ports, by its bus, device and function, 256 bytes.
#[derive(Clone, Copy, Debug)]
enum Config {
    Memory(u64),
    #[cfg(pci_ports)]
    Ports(u32),
}

#[cfg(pci_ports)]
impl Config {
    fn ports(bus: u8, device: u8, function: u8) -> Self {
        Config::Ports(
            CONFIG_ENABLE
                | u32::from(bus) << 16
                | u32::from(device) << 11
                | u32::from(function) << 8,
        )
    }

    /// Select the register holding `offset`, below 256, through the legacy ports, returning the data port that reaches it, and the lock held meanwhile.
    fn select(address: u32, offset: u16) -> (spin::MutexGuard<'static, ()>, u16) {
        let guard = PORTS.lock();
        outl(CONFIG_ADDRESS, address | u32::from(offset & 0xFC));
        (guard, CONFIG_DATA + (offset & 3))
    }
}

impl Function {
    pub fn read8(&self, offset: u16) -> u8 {
        match self.config {
            // SAFETY: The configuration space is identity-mapped device memory; `offset` is within its 4 KiB.
            Config::Memory(base) => unsafe {
                read_volatile((base + u64::from(offset & 0xFFF)) as *const u8)
            },
            // Beyond the legacy ports' reach: as if absent.
            #[cfg(pci_ports)]
            Config::Ports(_) if offset >= PORTS_REACH => u8::MAX,
            #[cfg(pci_ports)]
            Config::Ports(address) => {
                let (_guard, port) = Config::select(address, offset);
                inb(port)
            }
        }
    }

    pub fn read16(&self, offset: u16) -> u16 {
        match self.config {
            // SAFETY: As for `read8`, aligned.
            Config::Memory(base) => unsafe {
                read_volatile((base + u64::from(offset & 0xFFE)) as *const u16)
            },
            #[cfg(pci_ports)]
            Config::Ports(_) if offset >= PORTS_REACH => u16::MAX,
            #[cfg(pci_ports)]
            Config::Ports(address) => {
                let (_guard, port) = Config::select(address, offset & !1);
                inw(port)
            }
        }
    }

    pub fn read32(&self, offset: u16) -> u32 {
        match self.config {
            // SAFETY: As for `read8`, aligned.
            Config::Memory(base) => unsafe {
                read_volatile((base + u64::from(offset & 0xFFC)) as *const u32)
            },
            #[cfg(pci_ports)]
            Config::Ports(_) if offset >= PORTS_REACH => u32::MAX,
            #[cfg(pci_ports)]
            Config::Ports(address) => {
                let (_guard, port) = Config::select(address, offset & !3);
                inl(port)
            }
        }
    }

    pub fn write16(&self, offset: u16, value: u16) {
        match self.config {
            // SAFETY: As for `read8`; callers write registers they own.
            Config::Memory(base) => unsafe {
                write_volatile((base + u64::from(offset & 0xFFE)) as *mut u16, value)
            },
            #[cfg(pci_ports)]
            Config::Ports(_) if offset >= PORTS_REACH => {}
            #[cfg(pci_ports)]
            Config::Ports(address) => {
                let (_guard, port) = Config::select(address, offset & !1);
                outw(port, value);
            }
        }
    }

    pub fn write32(&self, offset: u16, value: u32) {
        match self.config {
            // SAFETY: As for `read8`; callers write registers they own.
            Config::Memory(base) => unsafe {
                write_volatile((base + u64::from(offset & 0xFFC)) as *mut u32, value)
            },
            #[cfg(pci_ports)]
            Config::Ports(_) if offset >= PORTS_REACH => {}
            #[cfg(pci_ports)]
            Config::Ports(address) => {
                let (_guard, port) = Config::select(address, offset & !3);
                outl(port, value);
            }
        }
    }

    /// The size of the memory that BAR `index` decodes, as it answers being written all ones, its decoding off meanwhile; or `None` for an I/O or unassigned BAR. For a function not yet in use: its BAR moves while it is sized.
    pub fn bar_size(&self, index: u8) -> Option<u64> {
        self.bar(index)?;
        Some(self.decoded(index))
    }

    /// What memory BAR `index` decodes, assigned or not, as `bar_size` sizes it: 0 for a BAR that answers 0, which decodes nothing.
    fn decoded(&self, index: u8) -> u64 {
        let offset = 0x10 + 4 * u16::from(index);
        let wide = (self.read32(offset) >> 1) & 0b11 == 0b10;
        let command = self.read16(COMMAND);
        self.write16(COMMAND, command & !(COMMAND_IO | COMMAND_MEMORY));
        let answer = |offset| {
            let original = self.read32(offset);
            self.write32(offset, u32::MAX);
            let answer = self.read32(offset);
            self.write32(offset, original);
            answer
        };
        let low = u64::from(answer(offset) & !0xF);
        let mask = if wide {
            low | u64::from(answer(offset + 4)) << 32
        } else if low == 0 {
            0
        } else {
            low | 0xFFFF_FFFF_0000_0000
        };
        self.write16(COMMAND, command);
        (!mask).wrapping_add(1)
    }

    /// The memory address that BAR `index` decodes, or `None` for an I/O or unassigned BAR.
    pub fn bar(&self, index: u8) -> Option<u64> {
        if index > 5 {
            return None;
        }
        let offset = 0x10 + 4 * u16::from(index);
        let low = self.read32(offset);
        if low & 1 != 0 {
            return None;
        }
        let address = if (low >> 1) & 0b11 == 0b10 {
            u64::from(low & !0xF) | (u64::from(self.read32(offset + 4)) << 32)
        } else {
            u64::from(low & !0xF)
        };
        (address != 0).then_some(address)
    }

    /// The I/O port at which BAR `index` decodes, or `None` for a memory or unassigned BAR.
    pub fn io_bar(&self, index: u8) -> Option<u16> {
        if index > 5 {
            return None;
        }
        let low = self.read32(0x10 + 4 * u16::from(index));
        let port = u16::try_from(low & !0b11).ok()?;
        (low & 1 != 0 && port != 0).then_some(port)
    }

    /// The offsets of the function's capabilities with this ID.
    pub fn capabilities(&self, id: u8) -> impl Iterator<Item = u16> + '_ {
        let mut next = if self.read16(0x06) & STATUS_CAPABILITIES != 0 {
            u16::from(self.read8(0x34) & 0xFC)
        } else {
            0
        };
        // A bound on the walk, against a looping list.
        let mut remaining = 48;
        core::iter::from_fn(move || {
            while next != 0 && remaining > 0 {
                remaining -= 1;
                let current = next;
                next = u16::from(self.read8(current + 1) & 0xFC);
                if self.read8(current) == id {
                    return Some(current);
                }
            }
            None
        })
    }

    /// Let the function decode its memory and I/O BARs and master the bus (DMA, and MSI-X messages), with legacy interrupts off.
    pub fn enable(&self) {
        let command = self.read16(COMMAND);
        self.write16(
            COMMAND,
            command | COMMAND_IO | COMMAND_MEMORY | COMMAND_BUS_MASTER | COMMAND_INTX_DISABLE,
        );
    }
}

/// A function's MSI-X table, mapped, and enabled with every entry masked until it is routed.
pub struct Msix {
    table: u64,
    entries: u16,
    /// The function's requester ID, its bus, device and function, beside its segment: what an MSI's translation may need to know it by (`arch::msi_message`).
    requester: Requester,
}

/// A PCI function as its messages name it: its segment, and its bus, device and function as its requester ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Requester {
    pub segment: u16,
    pub id: u16,
}

impl Msix {
    /// Find, map and enable `function`'s MSI-X table, masking every entry.
    pub fn enable(function: &Function) -> Result<Self, &'static str> {
        let capability = function
            .capabilities(CAPABILITY_MSIX)
            .next()
            .ok_or("the device lacks MSI-X")?;
        let control = function.read16(capability + 2);
        let table = function.read32(capability + 4);
        let entries = (control & 0x7FF) + 1;
        let table = function
            .bar((table & 7) as u8)
            .ok_or("the device's MSI-X table is in no memory BAR")?
            + u64::from(table & !7);
        crate::memory::map_device(table, u64::from(entries) * 16)
            .map_err(|_| "the device's MSI-X table cannot be mapped")?;
        function.write16(capability + 2, control | (1 << 15));
        let requester = Requester {
            segment: function.segment,
            id: u16::from(function.bus) << 8
                | u16::from(function.device) << 3
                | u16::from(function.function),
        };
        let msix = Self {
            table,
            entries,
            requester,
        };
        for entry in 0..entries {
            msix.mask(entry);
        }
        Ok(msix)
    }

    /// How many entries the table has.
    pub fn entries(&self) -> u16 {
        self.entries
    }

    /// Mask entry `entry`, which must be in the table.
    pub fn mask(&self, entry: u16) {
        // SAFETY: The table was mapped in `enable`, and the entry is within it; the vector control word is at offset 12.
        unsafe { write_volatile((self.table + u64::from(entry) * 16 + 12) as *mut u32, 1) };
    }

    /// Deliver entry `entry` as `vector` to the CPU of `hardware_id`, and unmask it: masked while its message changes, so that an entry routed before is not sent half-changed, and left as it was if no message can reach the CPU (`arch::check_msi_target`). The message is the architecture's (`arch::msi_message`).
    pub fn route(&self, entry: u16, hardware_id: u32, vector: u32) -> Result<(), &'static str> {
        if entry >= self.entries {
            return Err("no such MSI-X entry");
        }
        crate::arch::check_msi_target(hardware_id)?;
        let address = self.table + u64::from(entry) * 16;
        self.mask(entry);
        let (message, data) = crate::arch::msi_message(self.requester, entry, hardware_id, vector)?;
        // SAFETY: As for `mask`: the message's address, its upper address, its data, then the vector control.
        unsafe {
            write_volatile(address as *mut u32, message as u32);
            write_volatile((address + 4) as *mut u32, (message >> 32) as u32);
            write_volatile((address + 8) as *mut u32, data);
            write_volatile((address + 12) as *mut u32, 0);
        }
        Ok(())
    }
}

/// How the configuration spaces on a bus are reached: through an ECAM segment, or the legacy ports.
#[derive(Clone, Copy)]
enum Space<'a> {
    Segment(&'a PciSegment),
    #[cfg(pci_ports)]
    Ports,
}

impl Space<'_> {
    fn config(&self, bus: u8, device: u8, function: u8) -> Config {
        match self {
            Space::Segment(segment) => Config::Memory(
                segment.base
                    + (u64::from(bus) << 20)
                    + (u64::from(device) << 15)
                    + (u64::from(function) << 12),
            ),
            #[cfg(pci_ports)]
            Space::Ports => Config::ports(bus, device, function),
        }
    }

    fn segment(&self) -> u16 {
        match self {
            Space::Segment(segment) => segment.segment,
            #[cfg(pci_ports)]
            Space::Ports => 0,
        }
    }

    fn covers(&self, bus: u8) -> bool {
        match self {
            Space::Segment(segment) => (segment.first_bus..=segment.last_bus).contains(&bus),
            #[cfg(pci_ports)]
            Space::Ports => true,
        }
    }
}

fn scan_bus(space: Space, bus: u8, functions: &mut Vec<Function>, depth: u32) {
    if !space.covers(bus) || depth > 8 {
        return;
    }
    for device in 0..32 {
        for function in 0..8 {
            let mut found = Function {
                config: space.config(bus, device, function),
                segment: space.segment(),
                bus,
                device,
                function,
                vendor: 0,
                device_id: 0,
            };
            let id = found.read32(0);
            let vendor = id as u16;
            // No function answers with all ones; through the legacy ports, perhaps with zeros.
            if vendor == 0xFFFF || vendor == 0 {
                if function == 0 {
                    break;
                }
                continue;
            }
            found.vendor = vendor;
            found.device_id = (id >> 16) as u16;
            functions.push(found);
            let header = found.read8(0x0E);
            // A PCI-to-PCI bridge: scan its secondary bus.
            if header & 0x7F == 1 {
                scan_bus(space, found.read8(0x19), functions, depth + 1);
            }
            // Only multifunction devices have functions beyond 0.
            if function == 0 && header & 0x80 == 0 {
                break;
            }
        }
    }
}

/// Whether the legacy configuration ports are there: the address port reads back what was written, as Linux checks (`pci_check_type1`), and, since a monitor without them may echo what was written to any port, 00:00.0 is a host bridge, as Linux's `pci_sanity_check` asks of a bus.
#[cfg(pci_ports)]
fn ports_present() -> bool {
    let echoed = {
        let _guard = PORTS.lock();
        let saved = inl(CONFIG_ADDRESS);
        outl(CONFIG_ADDRESS, CONFIG_ENABLE);
        let echoed = inl(CONFIG_ADDRESS) == CONFIG_ENABLE;
        outl(CONFIG_ADDRESS, saved);
        echoed
    };
    let host = Function {
        config: Config::ports(0, 0, 0),
        segment: 0,
        bus: 0,
        device: 0,
        function: 0,
        vendor: 0,
        device_id: 0,
    };
    echoed && host.read8(0x0B) == CLASS_BRIDGE && host.read8(0x0A) == SUBCLASS_HOST
}

/// Each memory BAR of `function`'s, a general device's: its index, its register's low word, and whether it is 64 bits wide.
fn memory_bars(function: &Function) -> impl Iterator<Item = (u8, u32, bool)> + '_ {
    let general = function.read8(0x0E) & 0x7F == 0;
    let mut index = if general { 0 } else { 6 };
    core::iter::from_fn(move || {
        while index < 6 {
            let at = index;
            let low = function.read32(0x10 + 4 * u16::from(at));
            let wide = low & 1 == 0 && (low >> 1) & 0b11 == 0b10;
            index += if wide { 2 } else { 1 };
            if low & 1 == 0 {
                return Some((at, low, wide));
            }
        }
        None
    })
}

/// Place the memory BARs of `functions`, on a segment's own buses, that no firmware assigned, reading 0, in `windows`, each at a multiple of its size, past any BAR already assigned in the window: a 64-bit one in a wide window if there is room, else, as the rest, below 4 GiB. Bridges are left alone, their windows not set, so that functions behind them are not reached so. Returns how many were placed.
fn assign(functions: &[Function], windows: &[Window]) -> usize {
    let mut free: Vec<(Window, u64)> = windows
        .iter()
        .map(|window| (*window, window.address))
        .collect();
    for function in functions {
        for (index, _, _) in memory_bars(function) {
            let Some(address) = function.bar(index) else {
                continue;
            };
            let end = address.saturating_add(function.decoded(index));
            for (window, next) in &mut free {
                if (window.address..window.address + window.size).contains(&address) {
                    *next = (*next).max(end);
                }
            }
        }
    }
    let mut placed = 0;
    for function in functions {
        for (index, low, wide) in memory_bars(function) {
            let offset = 0x10 + 4 * u16::from(index);
            if function.bar(index).is_none() {
                let size = function.decoded(index);
                let place = |(window, next): &(Window, u64)| {
                    let address = next.next_multiple_of(size);
                    (address + size <= window.address + window.size).then_some(address)
                };
                // A wide window for a 64-bit BAR, then one below 4 GiB, for either.
                let fits = |choose_wide: bool| {
                    free.iter()
                        .enumerate()
                        .filter(|(_, (window, _))| window.wide == choose_wide)
                        .find_map(|(at, slot)| place(slot).map(|address| (at, address)))
                };
                let slot = (size.is_power_of_two() && size >= 16)
                    .then(|| wide.then(|| fits(true)).flatten().or_else(|| fits(false)))
                    .flatten();
                if let Some((at, address)) = slot {
                    free[at].1 = address + size;
                    function.write32(offset, address as u32 | (low & 0xF));
                    if wide {
                        function.write32(offset + 4, (address >> 32) as u32);
                    }
                    placed += 1;
                }
            }
        }
    }
    placed
}

/// Every PCI function, in bus order.
pub fn functions() -> Vec<Function> {
    let mut functions = Vec::new();
    let segments = crate::arch::pci_segments();
    // The ECAM, if ACPI describes one and the image reaches it so (`pci-ecam`).
    let ecam = !segments.is_empty() && cfg!(feature = "pci-ecam");
    for segment in segments.iter().filter(|_| ecam) {
        // On QEMU the configuration space lies below 4 GiB; elsewhere, map it before reading.
        let size = (u64::from(segment.last_bus) + 1) << 20;
        if crate::memory::map_device(segment.base, size).is_err() {
            continue;
        }
        let first = functions.len();
        scan_bus(
            Space::Segment(segment),
            segment.first_bus,
            &mut functions,
            0,
        );
        let windows: Vec<Window> = segment.windows.iter().flatten().copied().collect();
        if !windows.is_empty() {
            let placed = assign(&functions[first..], &windows);
            crate::kprintln!(
                "base-kernel: PCI segment {}: {placed} BARs placed in the host bridge's windows, as no firmware did",
                segment.segment
            );
        }
    }
    if ecam {
        return functions;
    }
    // Otherwise the legacy ports, from bus 0, if the image has them (`pci-ports`) and the machine does: the address port keeps its enable bit only where it is.
    let reason = if segments.is_empty() {
        if cfg!(target_arch = "aarch64") {
            "without a PCI host bridge in the device tree"
        } else {
            "without an MCFG"
        }
    } else {
        "this image being built without `pci-ecam`"
    };
    #[cfg(not(pci_ports))]
    crate::kprintln!(
        "base-kernel: no PCI devices: {reason}, and without {}, there is no way to reach them",
        if cfg!(target_arch = "aarch64") {
            "legacy configuration ports, which aarch64 has none of"
        } else {
            "`pci-ports`"
        }
    );
    #[cfg(pci_ports)]
    if ports_present() {
        crate::kprintln!("base-kernel: PCI through the legacy configuration ports, {reason}");
        scan_bus(Space::Ports, 0, &mut functions, 0);
    } else if !segments.is_empty() {
        crate::kprintln!(
            "base-kernel: no PCI devices: {reason}, and the machine has no legacy configuration ports"
        );
    }
    functions
}
