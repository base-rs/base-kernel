// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! ENA, the Elastic Network Adapter of Amazon EC2 (`base_kernel_ena`), on the kernel's PCI, memory and time: its registers mapped from BAR 0, its memory, for low-latency transmit queues, from BAR 2 where it has one, the memory it reaches from the heap, which is identity-mapped, and each queue pair's MSI-X entry, after the device's own, routed to the shard's owner.
//!
//! Its queues copy frames into and out of buffers; they complete no checksums, cut no TCP segments, and verify none received, so the stack does all three.
//!
//! At boot, it says what the device said of itself, and where each queue pair's queues are, since a first run on an instance's ENA is otherwise hard to read when it fails.

use crate::drivers::pci::{Function, Msix};
use crate::{kprintln, memory, time};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use base_kernel_ena::{self as ena, Hardware, Memory};
use core::alloc::Layout;
use core::ptr::{read_volatile, write_volatile};

/// The device's registers and memory, mapped at their own addresses; its memory's size 0 if it has none.
#[derive(Clone, Copy)]
pub struct Bars {
    registers: u64,
    registers_size: u64,
    memory: u64,
    memory_size: u64,
}

impl Bars {
    /// The address of the register at `offset`, if 4 bytes there are within BAR 0.
    fn register(&self, offset: usize) -> Option<u64> {
        let offset = offset as u64;
        (offset.checked_add(4)? <= self.registers_size).then_some(self.registers + offset)
    }
}

impl Hardware for Bars {
    fn read32(&self, offset: usize) -> u32 {
        self.register(offset)
            // SAFETY: A register within the mapped BAR.
            .map_or(u32::MAX, |address| unsafe {
                read_volatile(address as *const u32)
            })
    }

    fn write32(&self, offset: usize, value: u32) {
        if let Some(address) = self.register(offset) {
            // SAFETY: A register within the mapped BAR.
            unsafe { write_volatile(address as *mut u32, value) };
        }
    }

    fn registers(&self) -> usize {
        self.registers_size as usize
    }

    fn device_memory(&self) -> usize {
        self.memory_size as usize
    }

    fn push(&self, offset: usize, entry: &[u8; 128]) {
        let offset = offset as u64;
        if offset
            .checked_add(128)
            .is_none_or(|end| end > self.memory_size)
        {
            return;
        }
        for (index, word) in entry.as_chunks::<8>().0.iter().enumerate() {
            // SAFETY: Within the mapped BAR, as checked.
            unsafe {
                write_volatile(
                    (self.memory + offset + index as u64 * 8) as *mut u64,
                    u64::from_ne_bytes(*word),
                )
            };
        }
        // The entry whole in the device's memory before anything after it, the doorbell above all.
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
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

    fn pause(&self) {
        let until = time::monotonic_nanoseconds() + 10_000;
        while time::monotonic_nanoseconds() < until {
            core::hint::spin_loop();
        }
    }

    /// Said at once, so that a setup that fails after can still be read.
    fn described(&self, description: &ena::Description) {
        kprintln!(
            "base-kernel: ENA: version {:#x}, controller {:#x}; features {:#x}; MTU up to {}; {} transmit and {} receive queues, of up to {} and {} entries; {} low-latency queues of up to {} entries, bursts of up to {} bytes",
            description.version,
            description.controller,
            description.features,
            description.max_mtu,
            description.transmit_queues,
            description.receive_queues,
            description.transmit_depth,
            description.receive_depth,
            description.low_latency_queues,
            description.low_latency_depth,
            description.low_latency_burst
        );
    }
}

/// The device's MAC address, and its queue pairs.
pub struct Ena {
    pub mac: [u8; 6],
    pub pairs: Vec<QueuePair>,
}

/// Set up the ENA device at `function`, with up to `pairs` queue pairs.
pub fn start(function: Function, pairs: usize) -> Result<Ena, String> {
    let registers = function
        .bar(ena::REGISTERS_BAR)
        .ok_or("the device's registers are in no memory BAR")?;
    let registers_size = function.bar_size(ena::REGISTERS_BAR).unwrap_or(0);
    memory::map_device(registers, registers_size)
        .map_err(|_| "the device's registers cannot be mapped")?;
    // Its memory, if it has any, for low-latency queues.
    let (memory, memory_size) = match function.bar(ena::MEMORY_BAR) {
        Some(base) => {
            let size = function.bar_size(ena::MEMORY_BAR).unwrap_or(0);
            memory::map_device(base, size).map_err(|_| "the device's memory cannot be mapped")?;
            (base, size)
        }
        None => (0, 0),
    };
    function.enable();
    let msix = Arc::new(Msix::enable(&function)?);
    let revision = function.read8(0x08);
    kprintln!(
        "base-kernel: ENA: revision {revision}, {} MSI-X entries, registers {registers:#x} ({registers_size} bytes), memory {memory:#x} ({memory_size} bytes)",
        msix.entries()
    );
    let bars = Bars {
        registers,
        registers_size,
        memory,
        memory_size,
    };
    let device = ena::start(bars, revision, msix.entries(), pairs)
        .map_err(|error| alloc::format!("{error}"))?;
    kprintln!(
        "base-kernel: ENA: transmit queues in {} memory, of {} entries, and receive queues of {}",
        if device.low_latency {
            "the device's"
        } else {
            "host"
        },
        device.transmit_depth,
        device.receive_depth
    );
    for (index, pair) in device.pairs.iter().enumerate() {
        let placement = pair.placement();
        kprintln!(
            "base-kernel: ENA: queue pair {index}: MSI-X entry {}, doorbells {:#x} (transmit), {:#x} (receive), interrupts {:#x} and {:#x}{}",
            pair.entry(),
            placement.transmit_doorbell,
            placement.receive_doorbell,
            placement.transmit_unmask,
            placement.receive_unmask,
            match placement.low_latency {
                Some(offset) => alloc::format!(", entries at {offset:#x}"),
                None => String::new(),
            }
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
    Ok(Ena {
        mac: device.description.mac,
        pairs,
    })
}

/// One of the device's queue pairs, which raises its own MSI-X entry.
pub struct QueuePair {
    pair: ena::QueuePair<Bars>,
    msix: Arc<Msix>,
}

/// Writes frames to a queue pair's transmit queue; the device is told of them at `QueuePair::flush`.
pub struct Transmitter<'a>(ena::Transmitter<'a, Bars>);

impl QueuePair {
    /// Route the pair's interrupts to `vector` on the CPU with this APIC ID.
    pub fn route_interrupts(&self, apic_id: u32, vector: u8) -> Result<(), &'static str> {
        self.msix.route(self.pair.entry(), apic_id, vector)
    }

    /// Hand up to `limit` received frames to `handle`, none of whose checksums the device verified, with a transmitter for any answers.
    pub fn receive(
        &mut self,
        limit: usize,
        mut handle: impl FnMut(&[u8], bool, Transmitter<'_>),
    ) -> usize {
        self.pair.receive(limit, |frame, transmitter| {
            handle(frame, false, Transmitter(transmitter))
        })
    }

    pub fn transmitter(&mut self) -> Transmitter<'_> {
        Transmitter(self.pair.transmitter())
    }

    /// The device cuts no TCP segments.
    pub fn segmentation(&self, _ipv6: bool) -> Option<usize> {
        None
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

    /// Transmit a frame as `send` does, its checksum completed here, since the device completes none.
    pub fn send_checksummed(
        &mut self,
        start: usize,
        offset: usize,
        write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        self.0.send(|frame| {
            let length = write(frame)?;
            base_kernel_net::checksum::complete(&mut frame[..length], start, offset);
            Some(length)
        })
    }

    /// Never called: the device cuts no segments (see `QueuePair::segmentation`).
    pub fn send_segmented(
        &mut self,
        _segmentation: base_kernel_net::Segmentation,
        _write: impl FnOnce(&mut [u8]) -> Option<usize>,
    ) -> bool {
        unreachable!("ENA's queue pairs cut no TCP segments")
    }

    pub fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        self.0.send(write)
    }
}
