// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.
// Copyright, 2027, by Elijah McPherson.

//! gVNIC, Google Compute Engine's virtual NIC (`base_kernel_gvnic`), on the kernel's PCI, memory and time: its registers and doorbells mapped from its BARs, the memory it reaches from the heap, which is identity-mapped, and its notification blocks' MSI-X entries routed to the shard's owner, both of a queue pair's to the same vector.
//!
//! Its queues, DQO's with raw addressing, as machines from C3 on have them, or else GQI's with queue page lists, copy frames into and out of buffers, which GQI's register with the device: they cut bursts of TCP segments, GQI's where their pages hold four; the device completes transmitted checksums; and, of received ones, DQO's says which need no verifying, as Linux takes it, and GQI's gives a partial sum, which the driver does not use, so the stack verifies those.
//!
//! At boot, it says what the device said of itself, its options, and each queue pair's doorbells, since a first run on a machine's gVNIC is otherwise hard to read when it fails.
//!
//! The device asks to be reset through its management interrupt, its MSI-X entry after the notification blocks', which runs a handler on the boot CPU that has the network look (`network::attend`): `restart` then resets it, frees the memory it was given, which it reaches no more, and sets it up again, with new queue pairs, as Linux's `gve_reset` does.

use crate::drivers::pci::{Function, Msix};
use crate::{cpu, interrupt, kprintln, memory, time};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use base_kernel_gvnic::{self as gvnic, Hardware, Memory};
use base_kernel_net::tcp::FlowKey;
use base_kernel_net::tcp::send_queue::{Chunk, FRAGMENTS, Fragment};
use core::alloc::Layout;
use core::ptr::{read_volatile, write_volatile};
use spin::{Mutex, Once};

/// The device, kept so that it can be reset and set up again as it was: its BARs, its revision, its MSI-X table, its description, the queue pairs it was set up with, one for each shard, and where its management interrupt is routed, its CPU's APIC ID and vector.
struct Device {
    bars: Bars,
    revision: u8,
    msix: Arc<Msix>,
    description: gvnic::Description,
    pairs: usize,
    intervals: gvnic::Intervals,
    management: Option<(u32, u32)>,
    /// The admin queue. `None` while the device is being reset, and if it could not be set up again.
    admin: Mutex<Option<gvnic::Admin<Bars>>>,
}

/// The least time between the queues' interrupts, which `set_interrupt_intervals` may change before the device is set up.
static INTERVALS: Mutex<Option<gvnic::Intervals>> = Mutex::new(None);

/// Space the device's interrupts, of its receive and transmit queues, at least `receive` and `transmit` microseconds apart, each at most `gvnic::Intervals::MAXIMUM`, rather than `gvnic::Intervals::default()`: for the device set up after.
pub fn set_interrupt_intervals(receive: u32, transmit: u32) {
    *INTERVALS.lock() = Some(gvnic::Intervals { receive, transmit });
}

/// The device's status when its management interrupt was last looked into, and how many times it has been, to say each change.
static STATUS: Mutex<(u64, Option<u32>)> = Mutex::new((0, None));

static DEVICE: Once<Device> = Once::new();

/// The memory the device has been given, its addresses and layouts, to free once it is reset.
static ALLOCATIONS: Mutex<Vec<(usize, Layout)>> = Mutex::new(Vec::new());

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
        ALLOCATIONS.lock().push((pointer as usize, layout));
        // SAFETY: The heap is identity-mapped, so the device reaches the memory at its address; it is freed only once the device is reset (`restart`).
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
    let intervals = INTERVALS.lock().unwrap_or_default();
    let device = gvnic::start_with(bars, revision, msix.entries(), pairs, intervals)
        .map_err(|error| alloc::format!("{error}"))?;
    kprintln!(
        "base-kernel: gVNIC: {}; link {}; {} notification blocks",
        match device.description.format {
            gvnic::Format::Gqi => alloc::string::String::from("GQI's queues with queue page lists"),
            gvnic::Format::Dqo => {
                let apart = |microseconds: u32| match microseconds / 2 * 2 {
                    0 => alloc::string::String::from("unthrottled"),
                    microseconds => alloc::format!("at least {microseconds} µs apart"),
                };
                alloc::format!(
                    "DQO's queues with raw addressing, their interrupts {} for receiving, {} for transmitting",
                    apart(intervals.receive),
                    apart(intervals.transmit)
                )
            }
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
    // The management interrupt, after the notification blocks' entries, to a handler on this, the boot, CPU, kept for the machine's life.
    let management = match interrupt::register_handler(cpu::current_index(), management) {
        Some(registration) => {
            let route = (registration.hardware_id, registration.vector);
            route_management(&msix, device.blocks, route);
            core::mem::forget(registration);
            Some(route)
        }
        None => {
            kprintln!(
                "base-kernel: gVNIC: no vector for its management interrupt; it cannot ask to be reset"
            );
            None
        }
    };
    DEVICE.call_once(|| Device {
        bars,
        revision,
        msix: msix.clone(),
        description: device.description.clone(),
        pairs: device.pairs.len(),
        intervals,
        management,
        admin: Mutex::new(Some(device.admin)),
    });
    Ok(Gvnic {
        mac: device.description.mac,
        pairs: wrap(device.pairs, &msix),
    })
}

/// The device's queue pairs, each with the MSI-X table their interrupts are routed through.
fn wrap(pairs: Vec<gvnic::QueuePair<Bars>>, msix: &Arc<Msix>) -> Vec<QueuePair> {
    pairs
        .into_iter()
        .map(|pair| QueuePair {
            pair,
            msix: msix.clone(),
        })
        .collect()
}

/// The management interrupt: the device's status has changed, perhaps asking for a reset, which the network looks into.
fn management() {
    crate::network::attend();
}

/// Whether a gVNIC device was set up, which `restart` can reset.
pub fn resettable() -> bool {
    DEVICE.get().is_some()
}

/// Configure receive-side scaling with `key`, so that the device delivers each connection's packets to the queue pair of the shard that owns it (`FlowKey::shard`). A reset clears this. If the device does not support it, say so and carry on.
pub fn set_flow_key(key: &FlowKey) {
    let Some(device) = DEVICE.get() else {
        return;
    };
    let mut admin = device.admin.lock();
    let Some(admin) = admin.as_mut() else {
        return;
    };
    match admin.configure_rss(key.bytes(), FlowKey::BUCKETS) {
        Ok(()) => kprintln!("base-kernel: gVNIC: RSS uses the network's key"),
        Err(error) => kprintln!("base-kernel: gVNIC: RSS keeps the device's own key: {error}"),
    }
}

/// Route the device's management interrupt, its MSI-X entry after its notification blocks', to `(hardware_id, vector)`.
fn route_management(msix: &Msix, blocks: u16, (hardware_id, vector): (u32, u32)) {
    if let Err(message) = msix.route(blocks, hardware_id, vector) {
        kprintln!("base-kernel: gVNIC: its management interrupt cannot be routed: {message}");
    }
}

/// Whether the device asks to be reset, for the network to ask once the management interrupt has fired: its status said when it is first looked into and each time it changes, since what the device says through it has yet to be seen.
pub fn reset_requested() -> bool {
    let Some(device) = DEVICE.get() else {
        return false;
    };
    let status = gvnic::status(&device.bars);
    let mut seen = STATUS.lock();
    seen.0 += 1;
    if seen.1 != Some(status) {
        kprintln!(
            "base-kernel: gVNIC: management interrupt {}, status {status:#x}",
            seen.0
        );
        seen.1 = Some(status);
    }
    gvnic::reset_requested(status)
}

/// Reset the device, free the memory it was given, which it reaches no more, and set it up again: its new queue pairs, which take the old ones' places, with their interrupts routed as theirs were. The old pairs, `pairs`, go with their memory: dropped, and the memory they keep for frames in flight, such as send queues' chunks, released, once the device is reset; or forgotten, with it, if the device did not say it was, as it may still read it: the owners of output their frames were read from, which those frames' connections, or the socket table, keep until the device lets them go, are then never released.
pub fn restart(pairs: Vec<super::QueuePair>) -> Result<Vec<QueuePair>, String> {
    let device = DEVICE.get().ok_or("no gVNIC device was set up")?;
    // The admin queue's memory is freed with the rest.
    let mut admin = device.admin.lock();
    *admin = None;
    let old = core::mem::take(&mut *ALLOCATIONS.lock());
    // Reset first, within `restart`, so that the old memory is free to go once it returns, whether or not the device then sets up.
    let started = gvnic::restart(
        device.bars,
        device.revision,
        device.msix.entries(),
        device.pairs,
        device.intervals,
        &device.description,
    );
    // A device that did not say it was reset may still reach its memory, which is kept, to be freed after a reset it does say.
    if started.as_ref().err() == Some(&gvnic::Error::NotReset) {
        ALLOCATIONS.lock().extend(old);
        core::mem::forget(pairs);
    } else {
        drop(pairs);
        for (pointer, layout) in old {
            // SAFETY: Allocated by `allocate`, with this layout, and reached by the device no more, which is reset.
            unsafe { memory::deallocate(pointer as *mut u8, layout) };
        }
    }
    let started = started.map_err(|error| alloc::format!("{error}"))?;
    *admin = Some(started.admin);
    // Routed again, as Linux requests it again, though the device's reset leaves its MSI-X table as it was.
    if let Some(route) = device.management {
        route_management(&device.msix, started.blocks, route);
    }
    kprintln!(
        "base-kernel: gVNIC: set up again, with {} queue pairs; link {}",
        started.pairs.len(),
        if started.link { "up" } else { "down" }
    );
    Ok(wrap(started.pairs, &device.msix))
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
    pub fn route_interrupts(&self, hardware_id: u32, vector: u32) -> Result<(), &'static str> {
        self.pair
            .entries()
            .into_iter()
            .try_for_each(|entry| self.msix.route(entry, hardware_id, vector))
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

    /// The most payload of a burst the device cuts into TCP segments, over either family, if the pair's queues do: DQO's, and GQI's whose pages hold four.
    pub fn segmentation(&self, _ipv6: bool) -> Option<usize> {
        self.pair.segments().then_some(base_kernel_gvnic::BURST)
    }

    /// The segment sizes the device cuts bursts into, at least and at most: DQO's limits (Linux's `GVE_TX_MIN_TSO_MSS_DQO` and `GVE_TX_MAX_TSO_MSS_DQO`), which GQI's are given too, though Linux sets none for them, so that a connection with segments under 88 bytes is sent in them, uncut.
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
            segmentation.ipv6,
            write,
        )
    }

    pub fn send(&mut self, write: impl FnOnce(&mut [u8]) -> Option<usize>) -> bool {
        self.0.send(write)
    }

    /// Transmit a TCP frame of the `headers` bytes `write` writes and `payload`'s fragments, which the device reads where they are, keeping their chunks until it completes the frame, as `FrameSink::send_gathered` asks; a burst, with `segmentation`. `None` if it is not a frame to send so, for the caller to copy: a payload shorter than `COPYBREAK`, which costs less to copy than to describe; one not all in chunks, or in memory the device reaches at its address; or one spanning more descriptors than the device takes, or a queue that takes none, as GQI's; and before `write` is asked.
    pub fn send_gathered(
        &mut self,
        segmentation: Option<base_kernel_net::Segmentation>,
        headers: usize,
        write: impl Fn(&mut [u8]),
        payload: &[Fragment<'_>],
    ) -> Option<bool> {
        if payload.iter().map(|fragment| fragment.len()).sum::<usize>() < COPYBREAK {
            return None;
        }
        let mut pieces = [(0, 0); FRAGMENTS];
        for (piece, fragment) in pieces.iter_mut().zip(payload) {
            fragment.chunk?;
            *piece = (memory::device_address(fragment.bytes)?, fragment.len());
        }
        // Each chunk once, which fragments next to each other may share.
        let mut previous: Option<&Arc<Chunk>> = None;
        let holds = payload.iter().filter_map(|fragment| {
            let chunk = fragment
                .chunk
                .expect("every fragment's chunk, as checked above");
            let repeated = previous.is_some_and(|previous| Arc::ptr_eq(previous, chunk));
            previous = Some(chunk);
            (!repeated).then(|| chunk.clone() as gvnic::Hold)
        });
        let segmentation = segmentation.map(|segmentation| {
            (
                segmentation.headers,
                segmentation.size,
                segmentation.start,
                segmentation.offset,
            )
        });
        let written = |buffer: &mut [u8]| {
            write(&mut buffer[..headers]);
            headers
        };
        match self
            .0
            .send_gathered(written, &pieces[..payload.len()], holds, segmentation)
        {
            gvnic::Gathered::Sent => Some(true),
            gvnic::Gathered::Full => Some(false),
            gvnic::Gathered::Unfit => None,
        }
    }
}

/// The shortest payload the device reads where it is: a shorter one costs less to copy than its descriptor and its chunk's keeping do.
const COPYBREAK: usize = 512;
