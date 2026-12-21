// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! gVNIC, Google Compute Engine's virtual NIC (`base_kernel_gvnic`), on the kernel's PCI, memory and time: its registers and doorbells mapped from its BARs, the memory it reaches from the heap, which is identity-mapped, and its notification blocks' MSI-X entries routed to the shard's owner, both of a queue pair's to the same vector.
//!
//! Its queues, DQO's with raw addressing, as machines from C3 on have them, or else GQI's with queue page lists, copy frames into and out of buffers, which GQI's register with the device: they cut no TCP segments; the device completes transmitted checksums; and, of received ones, DQO's says which need no verifying, as Linux takes it, and GQI's gives a partial sum, which the driver does not use, so the stack verifies those.
//!
//! At boot, it says what the device said of itself, its options, and each queue pair's doorbells, since a first run on a machine's gVNIC is otherwise hard to read when it fails.

use crate::drivers::pci::{Function, Msix};
use crate::{kprintln, memory, time};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use base_kernel_gvnic::{self as gvnic, Hardware, Memory};
use core::alloc::Layout;
use core::ptr::{read_volatile, write_volatile};

/// The device's registers and doorbells, mapped at their own addresses.
#[derive(Clone, Copy)]
pub struct Bars {
    registers: u64,
    registers_size: u64,
    doorbells: u64,
    doorbells_size: u64,
}

impl Bars {
    /// The address of `size` bytes `offset` into the BAR at `base` of `limit` bytes, or `None` beyond it.
    fn at(base: u64, limit: u64, offset: u64, size: u64) -> Option<u64> {
        (offset.checked_add(size)? <= limit).then_some(base + offset)
    }
}

impl Hardware for Bars {
    fn read32(&self, offset: usize) -> u32 {
        Self::at(self.registers, self.registers_size, offset as u64, 4)
            // SAFETY: A register within the mapped BAR.
            .map_or(u32::MAX, |address| unsafe {
                read_volatile(address as *const u32)
            })
    }

    fn write32(&self, offset: usize, value: u32) {
        if let Some(address) = Self::at(self.registers, self.registers_size, offset as u64, 4) {
            // SAFETY: A register within the mapped BAR.
            unsafe { write_volatile(address as *mut u32, value) };
        }
    }

    fn write16(&self, offset: usize, value: u16) {
        if let Some(address) = Self::at(self.registers, self.registers_size, offset as u64, 2) {
            // SAFETY: A register within the mapped BAR.
            unsafe { write_volatile(address as *mut u16, value) };
        }
    }

    fn write8(&self, offset: usize, value: u8) {
        if let Some(address) = Self::at(self.registers, self.registers_size, offset as u64, 1) {
            // SAFETY: A register within the mapped BAR.
            unsafe { write_volatile(address as *mut u8, value) };
        }
    }

    fn doorbells(&self) -> u32 {
        u32::try_from(self.doorbells_size / 4).unwrap_or(u32::MAX)
    }

    fn ring(&self, index: u32, value: u32) {
        // A doorbell the device named beyond its BAR is not rung, rather than writing memory that is not the device's.
        if let Some(address) =
            Self::at(self.doorbells, self.doorbells_size, u64::from(index) * 4, 4)
        {
            // SAFETY: A doorbell within the mapped BAR.
            unsafe { write_volatile(address as *mut u32, value) };
        }
    }

    fn allocate(&self, size: usize) -> Option<Memory> {
        let layout = Layout::from_size_align(size, 4096).ok()?;
        let pointer = memory::allocate(layout);
        if pointer.is_null() {
            return None;
        }
        // SAFETY: Freshly allocated, `size` bytes.
        unsafe { core::ptr::write_bytes(pointer, 0, size) };
        // SAFETY: The heap is identity-mapped, so the device reaches the memory at its address; it is never freed.
        Some(unsafe { Memory::new(pointer, pointer as u64, size) })
    }

    /// Said at once, so that a setup that fails after can still be read.
    fn described(&self, description: &gvnic::Description) {
        kprintln!(
            "base-kernel: gVNIC: MTU {}; rings of {} and {} descriptors, {} transmit pages, {} counters, {} registered pages, {} queues by default; options {:x?}",
            description.mtu,
            description.transmit_entries,
            description.receive_entries,
            description.transmit_pages,
            description.counters,
            description.registered_pages,
            description.default_queues,
            description.options
        );
    }

    fn note(&self, note: core::fmt::Arguments<'_>) {
        let at = crate::Seconds(crate::time::monotonic_nanoseconds());
        kprintln!("base-kernel: gVNIC: {note}, at {at}");
    }

    fn pause(&self) {
        let until = time::monotonic_nanoseconds() + 10_000;
        while time::monotonic_nanoseconds() < until {
            core::hint::spin_loop();
        }
    }
}

/// The device's MAC address, and its queue pairs.
pub struct Gvnic {
    pub mac: [u8; 6],
    pub pairs: Vec<QueuePair>,
}

/// Set up the gVNIC device at `function`, with up to `pairs` queue pairs.
pub fn start(function: Function, pairs: usize) -> Result<Gvnic, String> {
    let bar = |index| {
        let base = function
            .bar(index)
            .ok_or("the device's registers or doorbells are in no memory BAR")?;
        let size = function.bar_size(index).unwrap_or(0);
        memory::map_device(base, size)
            .map_err(|_| "the device's registers or doorbells cannot be mapped")?;
        Ok::<_, &'static str>((base, size))
    };
    let (registers, registers_size) = bar(gvnic::REGISTERS_BAR)?;
    let (doorbells, doorbells_size) = bar(gvnic::DOORBELLS_BAR)?;
    function.enable();
    let msix = Arc::new(Msix::enable(&function)?);
    let bars = Bars {
        registers,
        registers_size,
        doorbells,
        doorbells_size,
    };
    // The revision, in the configuration space's byte 8, says how the admin queue is given.
    let revision = function.read8(0x08);
    kprintln!(
        "base-kernel: gVNIC: revision {revision}, {} MSI-X entries, registers {registers:#x} ({registers_size} bytes), doorbells {doorbells:#x} ({doorbells_size} bytes)",
        msix.entries()
    );
    let device = gvnic::start(bars, revision, msix.entries(), pairs)
        .map_err(|error| alloc::format!("{error}"))?;
    kprintln!(
        "base-kernel: gVNIC: {}; link {}; {} notification blocks",
        match device.description.format {
            gvnic::Format::Gqi => "GQI's queues with queue page lists",
            gvnic::Format::Dqo => "DQO's queues with raw addressing",
        },
        if device.link { "up" } else { "down" },
        device.blocks
    );
    for (index, pair) in device.pairs.iter().enumerate() {
        let doorbells = pair.doorbells();
        kprintln!(
            "base-kernel: gVNIC: queue pair {index}: MSI-X entries {:?}, doorbells {:#x} (transmit), {:#x} (receive), {:x?} (interrupts), counter {}",
            pair.entries(),
            doorbells.transmit,
            doorbells.receive,
            doorbells.interrupts,
            doorbells.counter
        );
    }
    let pairs = device
        .pairs
        .into_iter()
        .map(|pair| QueuePair {
            pair,
            msix: msix.clone(),
        })
        .collect();
    Ok(Gvnic {
        mac: device.description.mac,
        pairs,
    })
}

/// One of the device's queue pairs, which raises two MSI-X entries, its transmit queue's notification block's and its receive queue's.
pub struct QueuePair {
    pair: gvnic::QueuePair<Bars>,
    msix: Arc<Msix>,
}

/// Posts frames to a queue pair's transmit queue; the device is told of them at `QueuePair::flush`.
pub struct Transmitter<'a>(gvnic::Transmitter<'a>);

impl QueuePair {
    /// What the pair has done since it started.
    pub fn statistics(&self) -> Option<super::Statistics> {
        let statistics = self.pair.statistics();
        Some(super::Statistics {
            sent: statistics.sent,
            bursts: statistics.bursts,
            refused: statistics.refused,
            completed: statistics.completed,
            received: statistics.received,
            dropped: statistics.dropped,
        })
    }

    /// Route both of the pair's interrupts to `vector` on the CPU with this APIC ID.
    pub fn route_interrupts(&self, apic_id: u32, vector: u8) -> Result<(), &'static str> {
        self.pair
            .entries()
            .into_iter()
            .try_for_each(|entry| self.msix.route(entry, apic_id, vector))
    }

    /// Hand up to `limit` received frames to `handle`, with whether the device says their checksums need no verifying, and a transmitter for any answers.
    pub fn receive(
        &mut self,
        limit: usize,
        mut handle: impl FnMut(&[u8], bool, Transmitter<'_>),
    ) -> usize {
        self.pair.receive(limit, |frame, verified, transmitter| {
            handle(frame, verified, Transmitter(transmitter))
        })
    }

    pub fn transmitter(&mut self) -> Transmitter<'_> {
        Transmitter(self.pair.transmitter())
    }

    /// The most payload of a burst the device cuts into TCP segments, over either family, if the pair's queues do: DQO's.
    pub fn segmentation(&self, _ipv6: bool) -> Option<usize> {
        self.pair.segments().then_some(base_kernel_gvnic::BURST)
    }

    /// The segment sizes the device cuts bursts into, at least and at most.
    pub fn segmentation_sizes(&self) -> Option<(usize, usize)> {
        self.pair
            .segments()
            .then_some(base_kernel_gvnic::SEGMENT_SIZES)
    }

    pub fn flush(&mut self) {
        self.pair.flush();
    }

    pub fn reclaim(&mut self) -> usize {
        self.pair.reclaim()
    }

    pub fn enable_receive_interrupts(&mut self) -> bool {
        self.pair.enable_receive_interrupts()
    }

    pub fn disable_receive_interrupts(&mut self) {
        self.pair.disable_receive_interrupts();
    }

    pub fn enable_transmit_interrupts(&mut self) -> bool {
        self.pair.enable_transmit_interrupts()
    }

    pub fn disable_transmit_interrupts(&mut self) {
        self.pair.disable_transmit_interrupts();
    }
}

impl Transmitter<'_> {
    pub fn completes_checksums(&self) -> bool {
        self.0.completes_checksums()
    }

    pub fn send_checksummed(
        &mut self,
        start: usize,
        offset: usize,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        self.0.send_checksummed(start, offset, write)
    }

    /// Never called: the device cuts no segments (see `QueuePair::segmentation`).
    /// Transmit a burst of TCP segments for the device to cut, as `segmentation` describes it. Only for a pair whose `segmentation` is some.
    pub fn send_segmented(
        &mut self,
        segmentation: base_kernel_net::Segmentation,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        self.0.send_segmented(
            segmentation.headers,
            segmentation.size,
            segmentation.start,
            segmentation.offset,
            write,
        )
    }

    pub fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        self.0.send(write)
    }
}
