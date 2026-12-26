// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! GICv3's Interrupt Translation Service (Arm IHI 0069, chapter 5), through which a PCI device's MSI-X messages become LPIs: a device writes its event, its MSI-X entry's number, to the ITS's translation register, and the ITS, by the device's ID, its requester ID as the host's `msi-map` maps it, finds the LPI the event is mapped to and the collection, a CPU's redistributor, that takes it.
//!
//! The ITS is told what to map by commands, 32 bytes each, in a queue in memory (`Commands`). Its own tables, of devices and of collections, are memory it is given, flat, in pages of the smallest size it takes; each device has an interrupt translation table of its events (`MAPD`); each CPU is a collection, its index (`MAPC`); and each routed MSI-X entry an event mapped to an LPI of a slot of the CPU's (`MAPTI`), one of the slot's own (`gic::LPIS_PER_SLOT`) no other event is mapped to, as an LPI may be mapped from one event alone (KVM's ITS drops a second mapping), and discarded first if it was mapped before, as moving an entry to another CPU's slot changes its LPI. The LPIs' configuration, a byte each, priority and enable, is one table every redistributor reads, and each CPU has a table of its pending LPIs.
//!
//! The tables are in normal, inner shareable, write-back memory, which the ITS and redistributors are told to read so: they are I/O coherent, as QEMU's `virt` machine and GCE's Axion machines are.

use crate::memory;
use alloc::collections::{BTreeMap, BTreeSet};
use core::alloc::Layout;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use spin::Mutex;

const CONTROL: u64 = 0x0000;
const TYPE: u64 = 0x0008;
const COMMAND_BASE: u64 = 0x0080;
const COMMAND_WRITE: u64 = 0x0088;
const COMMAND_READ: u64 = 0x0090;
const TABLES: u64 = 0x0100;
/// The translation register, in the ITS's second 64 KiB frame, which devices write their events to.
pub const TRANSLATER: u64 = 0x1_0040;

const ENABLED: u32 = 1;
/// The memory attributes a base register gives its table: inner write-back, read- and write-allocating, and inner shareable.
const INNER_WRITE_BACK: u64 = 0b111 << 59;
const INNER_SHAREABLE: u64 = 0b01 << 10;
const VALID: u64 = 1 << 63;
/// A table's page size, in its base register (bits 8 and 9): 4, 16 or 64 KiB, as the ITS takes.
const PAGE_SIZES: [(u64, u64); 3] = [(0b00, 4 << 10), (0b01, 16 << 10), (0b10, 64 << 10)];
const PAGE_SIZE_FIELD: u64 = 0b11 << 8;
/// The command queue's reader stopped at a command in error (`GITS_CREADR.Stalled`).
const STALLED: u64 = 1;
/// A table's type, in its base register: devices' and collections'.
const DEVICES: u64 = 1;
const COLLECTIONS: u64 = 4;

/// The redistributor's registers for LPIs: its control's enable, and the configuration and pending tables' bases.
const REDISTRIBUTOR_CONTROL: u64 = 0x0000;
const ENABLE_LPIS: u32 = 1;
const PROPERTIES_BASE: u64 = 0x0070;
const PENDING_BASE: u64 = 0x0078;
/// The pending table's contents are zero, so that the redistributor need not read them.
const PENDING_ZEROED: u64 = 1 << 62;
/// The redistributor's caches for its tables: inner write-back, read- and write-allocating (bits 7 to 9).
const REDISTRIBUTOR_WRITE_BACK: u64 = 0b111 << 7;

/// The LPIs' interrupt ID bits, as many as the distributor has to 16, as Linux takes: 16, LPIs 8192 to 65535, room for 224 CPUs' 64 slots of `gic::LPIS_PER_SLOT` each (`gic::MAXIMUM_CPUS`), 15, to 32767, for 96 CPUs', or 14, the fewest, to 16383, for 32 CPUs' (`cpus_reached`). Set by `init`.
static LPI_BITS: AtomicU32 = AtomicU32::new(0);
const MOST_LPI_BITS: u32 = 16;

/// The first interrupt ID past those `LPI_BITS` have, which the redistributors' tables cover.
fn id_end() -> u32 {
    1 << LPI_BITS.load(Ordering::Relaxed)
}

/// The first interrupt ID past the LPIs the kernel maps: `id_end`, or fewer where a hypervisor limits the LPIs (`GICD_TYPER.num_LPIs`). Set by `init`.
static LPI_END: AtomicU32 = AtomicU32::new(0);

fn lpi_end() -> u32 {
    LPI_END.load(Ordering::Relaxed)
}

/// The collections the ITS has IDs for (`GITS_TYPER.CIDbits`, or 16 bits), one for each CPU it reaches. Set by `init`.
static COLLECTION_IDS: AtomicUsize = AtomicUsize::new(0);

/// Once the ITS is set up, how many CPUs it reaches: as many as its LPIs have room for the slots of, and it has collections for, to `gic::MAXIMUM_CPUS`. CPUs past them are not delivered MSI-X. None before, or without an ITS.
pub fn cpus_reached() -> Option<usize> {
    if PROPERTIES.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let per_cpu = crate::interrupt::DEVICE_VECTORS as u32 * super::gic::LPIS_PER_SLOT;
    let cpus = ((lpi_end() - super::gic::FIRST_LPI) / per_cpu) as usize;
    Some(
        cpus.min(COLLECTION_IDS.load(Ordering::Relaxed))
            .min(super::gic::MAXIMUM_CPUS),
    )
}
/// Each LPI's configuration: the one priority every interrupt has, bit 1, which is reserved as one, and enabled.
const LPI_ENABLED: u8 = 0x80 | 0b10 | 1;

/// The events a device's table has room for: MSI-X's most, 2048.
const EVENT_BITS: u64 = 11;

/// The command queue: 64 KiB, 2048 commands.
const QUEUE_SIZE: usize = 64 << 10;
const COMMAND: usize = 32;

const MAP_DEVICE: u64 = 0x08;
const MAP_COLLECTION: u64 = 0x09;
const MAP_TRANSLATION: u64 = 0x0A;
const DISCARD: u64 = 0x0F;
const INVALIDATE: u64 = 0x0C;
const SYNCHRONIZE: u64 = 0x05;

/// The ITS's registers, 0 without one; the LPI configuration table, which every CPU's redistributor reads.
static BASE: AtomicU64 = AtomicU64::new(0);
static PROPERTIES: AtomicU64 = AtomicU64::new(0);

/// The ITS's state that commands change: its queue, where the next command goes, each device's translation table and the LPI each of its events is mapped to, and the LPIs mapped from any event.
struct Commands {
    queue: u64,
    next: usize,
    /// Whether collections are named by their redistributors' physical addresses (`GITS_TYPER.PTA`), rather than their processor numbers.
    by_address: bool,
    /// The device IDs the ITS has, and its device table covers, past which a device's commands would stop it in error.
    device_ids: u64,
    devices: BTreeMap<u32, BTreeMap<u32, u32>>,
    lpis: BTreeSet<u32>,
}

static COMMANDS: Mutex<Option<Commands>> = Mutex::new(None);

fn read64(address: u64) -> u64 {
    // SAFETY: The ITS's or a redistributor's registers, which the device tree names and the identity map maps as device memory.
    unsafe {
        u64::from(super::read32(address as usize))
            | (u64::from(super::read32(address as usize + 4)) << 32)
    }
}

fn write64(address: u64, value: u64) {
    // SAFETY: As for `read64`.
    unsafe {
        super::write32(address as usize, value as u32);
        super::write32(address as usize + 4, (value >> 32) as u32);
    }
}

/// `size` zeroed bytes of the heap, aligned to `align`, kept for the machine's life, as the ITS may read them until it is reset.
fn table(size: usize, align: usize) -> Result<u64, &'static str> {
    let layout = Layout::from_size_align(size, align).map_err(|_| "a table's layout")?;
    let memory = memory::allocate(layout);
    if memory.is_null() {
        return Err("out of memory for the ITS's tables");
    }
    // SAFETY: A fresh allocation of `size` bytes.
    unsafe { core::ptr::write_bytes(memory, 0, size) };
    Ok(memory as u64)
}

/// Set up the ITS at `base`, on the boot CPU, after the distributor and before any CPU's redistributor: its device and collection tables, its command queue, and the LPIs' configuration table; and enable it. Without one, MSI-X is not delivered.
///
/// `id_bits` is how many bits of interrupt ID the distributor has (`GICD_TYPER.IDbits`, plus one), at least 14 where it takes LPIs; `limited`, its `GICD_TYPER.num_LPIs`, nonzero where a hypervisor limits the LPIs to 2 to the power of one more than it.
pub fn init(base: u64, id_bits: u32, limited: u32) -> Result<(), &'static str> {
    // Fewer, which the architecture does not allow, would leave no LPIs at all.
    if id_bits < 14 {
        return Err("the distributor's interrupt IDs have too few bits for LPIs");
    }
    LPI_BITS.store(id_bits.min(MOST_LPI_BITS), Ordering::Relaxed);
    let end = match limited {
        0 => id_end(),
        limited => id_end().min(super::gic::FIRST_LPI.saturating_add(1 << (limited + 1).min(31))),
    };
    LPI_END.store(end, Ordering::Relaxed);
    let per_cpu = crate::interrupt::DEVICE_VECTORS as u32 * super::gic::LPIS_PER_SLOT;
    if end - super::gic::FIRST_LPI < per_cpu {
        return Err("the hypervisor's LPIs are too few for even one CPU's");
    }
    let kind = read64(base + TYPE);
    // Checked here rather than left to stop the ITS at a command in error, which stops every command after it too.
    if ((kind >> 8) & 0x1F) + 1 < EVENT_BITS {
        return Err("the ITS's event IDs have too few bits for MSI-X's 2048 vectors");
    }
    let collection_bits = if kind & (1 << 36) != 0 {
        ((kind >> 32) & 0xF) + 1
    } else {
        16
    };
    let mut collections = 1 << collection_bits;
    let device_bits = ((kind >> 13) & 0x1F) + 1;
    // The device IDs the device table covers, which may be fewer than the ITS's bits of them; and whether there is a collection table, without which the ITS's own collections (`GITS_TYPER.HCC`) are all there are.
    let mut device_ids = 1u64 << device_bits;
    let mut collection_table = false;
    for index in 0..8 {
        let register = base + TABLES + 8 * index;
        let current = read64(register);
        let table_type = (current >> 56) & 0b111;
        let entry = ((current >> 48) & 0x1F) + 1;
        let entries = match table_type {
            DEVICES => 1u64 << device_bits.min(16),
            COLLECTIONS => super::gic::MAXIMUM_CPUS as u64,
            _ => continue,
        };
        // The smallest page size the ITS takes for the table, as the register reads back.
        let (field, page) = PAGE_SIZES
            .into_iter()
            .find(|&(field, _)| {
                write64(register, (current & !PAGE_SIZE_FIELD) | (field << 8));
                read64(register) & PAGE_SIZE_FIELD == field << 8
            })
            .ok_or("the ITS takes none of the page sizes for a table")?;
        // Whole pages, at most 256 of them, flat.
        let pages = (entries * entry).div_ceil(page).clamp(1, 256);
        match table_type {
            DEVICES => device_ids = device_ids.min(pages * page / entry),
            _ => collection_table = true,
        }
        let address = table((pages * page) as usize, page as usize)?;
        write64(
            register,
            VALID
                | INNER_WRITE_BACK
                | (table_type << 56)
                | address
                | INNER_SHAREABLE
                | (field << 8)
                | (pages - 1),
        );
        if read64(register) & (0b11 << 10) != INNER_SHAREABLE {
            return Err("the ITS will not read its tables as shareable memory");
        }
    }
    if !collection_table {
        collections = collections.min(((kind >> 24) & 0xFF) as usize);
    }
    COLLECTION_IDS.store(collections, Ordering::Relaxed);
    let queue = table(QUEUE_SIZE, 64 << 10)?;
    write64(
        base + COMMAND_BASE,
        VALID | INNER_WRITE_BACK | queue | INNER_SHAREABLE | (QUEUE_SIZE / 4096 - 1) as u64,
    );
    write64(base + COMMAND_WRITE, 0);
    let properties = table((id_end() - super::gic::FIRST_LPI) as usize, 4096)?;
    PROPERTIES.store(properties, Ordering::Relaxed);
    *COMMANDS.lock() = Some(Commands {
        queue,
        next: 0,
        by_address: kind & (1 << 19) != 0,
        device_ids,
        devices: BTreeMap::new(),
        lpis: BTreeSet::new(),
    });
    BASE.store(base, Ordering::Release);
    // SAFETY: The ITS's control register.
    unsafe { super::write32((base + CONTROL) as usize, ENABLED) };
    Ok(())
}

/// Enable LPIs at this CPU's redistributor, at `frame`, of processor number `processor`, and make the CPU, entry `index`, the ITS's collection `index`: an error if its slots' LPIs lie past the LPIs the kernel maps.
pub fn init_cpu(frame: u64, processor: u64, index: usize) -> Result<(), &'static str> {
    let properties = PROPERTIES.load(Ordering::Relaxed);
    if properties == 0 {
        return Ok(());
    }
    let last = super::gic::device_vector(index, crate::interrupt::DEVICE_VECTORS - 1);
    if last + super::gic::LPIS_PER_SLOT > lpi_end() {
        return Err("the CPU's LPIs lie past those the kernel maps");
    }
    write64(
        frame + PROPERTIES_BASE,
        properties
            | INNER_SHAREABLE
            | REDISTRIBUTOR_WRITE_BACK
            | u64::from(LPI_BITS.load(Ordering::Relaxed) - 1),
    );
    let pending = table((id_end() / 8) as usize, 64 << 10)?;
    write64(
        frame + PENDING_BASE,
        PENDING_ZEROED | pending | INNER_SHAREABLE | REDISTRIBUTOR_WRITE_BACK,
    );
    // SAFETY: The redistributor's control register.
    unsafe {
        let control = (frame + REDISTRIBUTOR_CONTROL) as usize;
        super::write32(control, super::read32(control) | ENABLE_LPIS);
    }
    let mut commands = COMMANDS.lock();
    let commands = commands.as_mut().ok_or("the ITS is not set up")?;
    let target = if commands.by_address {
        frame >> 16
    } else {
        processor
    };
    commands.send([MAP_COLLECTION, 0, VALID | (target << 16) | index as u64, 0])?;
    commands.send([SYNCHRONIZE, 0, target << 16, 0])
}

impl Commands {
    /// Queue `command` and wait until the ITS has read it, for a million reads of its reader at most, or it stops at the command in error.
    fn send(&mut self, command: [u64; 4]) -> Result<(), &'static str> {
        let base = BASE.load(Ordering::Acquire);
        let slot = self.queue + self.next as u64;
        // SAFETY: The queue's next slot, which the ITS has read past.
        unsafe { core::ptr::copy_nonoverlapping(command.as_ptr(), slot as *mut u64, 4) };
        self.next = (self.next + COMMAND) % QUEUE_SIZE;
        // The command written before the ITS is told of it.
        // SAFETY: A barrier.
        unsafe { core::arch::asm!("dsb ishst", options(nostack, preserves_flags)) };
        write64(base + COMMAND_WRITE, self.next as u64);
        for _ in 0..1_000_000 {
            let read = read64(base + COMMAND_READ);
            if read & STALLED != 0 {
                return Err("the ITS stopped at a command in error");
            }
            if read & 0xF_FFE0 == self.next as u64 {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err("the ITS did not read its command")
    }
}

/// Map event `event` of the device of ID `device` to a free LPI of the slot whose first is `vector`, taken by the CPU, collection `cpu`, its redistributor at `frame` or processor `processor`: the device's translation table made on its first event, an earlier mapping of the event discarded and its LPI freed, the LPI enabled, and the ITS's caches of it made to agree.
pub fn map(
    device: u32,
    event: u32,
    vector: u32,
    cpu: usize,
    frame: u64,
    processor: u64,
) -> Result<(), &'static str> {
    if vector < super::gic::FIRST_LPI || vector + super::gic::LPIS_PER_SLOT > lpi_end() {
        return Err("no LPI for the vector");
    }
    let mut commands = COMMANDS.lock();
    let commands = commands
        .as_mut()
        .ok_or("MSI-X on aarch64 needs a GICv3 ITS, which the machine has none of")?;
    let target = if commands.by_address {
        frame >> 16
    } else {
        processor
    };
    if u64::from(device) >= commands.device_ids {
        return Err("the device's ID is past those the ITS's device table covers");
    }
    let device_id = u64::from(device) << 32;
    if !commands.devices.contains_key(&device) {
        let entry = ((read64(BASE.load(Ordering::Acquire) + TYPE) >> 4) & 0xF) + 1;
        let translations = table(((1 << EVENT_BITS) * entry) as usize, 256)?;
        commands.send([
            MAP_DEVICE | device_id,
            EVENT_BITS - 1,
            VALID | translations,
            0,
        ])?;
        commands.devices.insert(device, BTreeMap::new());
    }
    let mapped = commands
        .devices
        .get(&device)
        .and_then(|events| events.get(&event))
        .copied();
    if let Some(lpi) = mapped {
        commands.send([DISCARD | device_id, u64::from(event), 0, 0])?;
        commands.lpis.remove(&lpi);
        if let Some(events) = commands.devices.get_mut(&device) {
            events.remove(&event);
        }
    }
    let interrupt = (vector..vector + super::gic::LPIS_PER_SLOT)
        .find(|lpi| !commands.lpis.contains(lpi))
        .ok_or("the slot's LPIs are all mapped from other events")?;
    // SAFETY: The LPI's byte of the configuration table, which `init` made.
    unsafe {
        ((PROPERTIES.load(Ordering::Relaxed) + u64::from(interrupt - super::gic::FIRST_LPI))
            as *mut u8)
            .write_volatile(LPI_ENABLED)
    };
    commands.send([
        MAP_TRANSLATION | device_id,
        u64::from(event) | (u64::from(interrupt) << 32),
        cpu as u64,
        0,
    ])?;
    commands.send([INVALIDATE | device_id, u64::from(event), 0, 0])?;
    commands.send([SYNCHRONIZE, 0, target << 16, 0])?;
    if let Some(events) = commands.devices.get_mut(&device) {
        events.insert(event, interrupt);
    }
    commands.lpis.insert(interrupt);
    Ok(())
}

/// The address devices write their events to.
pub fn translater() -> Option<u64> {
    let base = BASE.load(Ordering::Acquire);
    (base != 0).then_some(base + TRANSLATER)
}
