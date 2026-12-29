// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! Physical memory: one identity map, built once on the boot CPU, and the heap.
//!
//! Every address below the end of RAM (and at least 4 GiB, which covers the devices below 4 GiB) maps to itself, so a pointer is also the address a device uses: as write-back memory throughout on x86_64, whose MTRRs make devices' ranges uncached; and on aarch64, which has none, RAM as normal memory and the rest as device memory (`arch::paging::SEPARATES_DEVICE_MEMORY`). The heap is all RAM above 1 MiB outside the image.
//!
//! Both architectures' tables have four levels of 512 entries over 4 KiB pages, 48-bit addresses, so one walk builds either; `arch::paging` encodes their entries.
//!
//! The only mappings made after boot are in `STACK_REGION`, for thread stacks. They are added under one lock and never removed, so no CPU holds a stale translation and no TLB shootdown is needed.

use crate::arch::paging::{self, Memory};
use crate::boot_info::{BootInfo, MemoryRegion};
use crate::cpu::Cpu;
use crate::padded::Padded;
use base_kernel_heap::{Cache, SizeClass, Source};
use core::alloc::Layout;
use core::ptr::{self, NonNull};
use spin::Mutex;
use talc::{DefaultBinning, base::Talc, source::Manual};

const PAGE_SIZE: u64 = 4096;
const LARGE_PAGE: u64 = 2 << 20;
const HUGE_PAGE: u64 = 1 << 30;

/// The end of the identity map built at boot.
static IDENTITY_END: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The address a device reaches `bytes` at, where it may: in the identity-mapped memory, where an address is its physical one, as the heap's and the kernel image's are, and thread stacks' are not.
pub fn device_address(bytes: &[u8]) -> Option<u64> {
    let start = bytes.as_ptr() as u64;
    let end = start.checked_add(bytes.len() as u64)?;
    (end <= IDENTITY_END.load(core::sync::atomic::Ordering::Relaxed)).then_some(start)
}

/// Virtual addresses for thread stacks: the last 512 GiB level-4 entry of the lower half, so that everything below it is free for identity-mapped RAM and device memory (QEMU's firmware places 64-bit BARs at tens of TiB).
pub const STACK_REGION: u64 = 0x7F80_0000_0000;
pub const STACK_REGION_SIZE: u64 = 1 << 39;

/// Serializes changes to the stack region's page tables.
static MAPPING: Mutex<()> = Mutex::new(());

#[repr(C, align(4096))]
struct Table([u64; 512]);

const TABLE_COUNT: usize = 64;

/// Page tables for the identity map: one level-4 table, one level-3 table per 512 GiB, and level-2 tables only without 1 GiB pages.
static TABLES: crate::BootCell<[Table; TABLE_COUNT]> =
    crate::BootCell::new([const { Table([0; 512]) }; TABLE_COUNT]);

struct Heap(Talc<Manual, DefaultBinning>);

// SAFETY: The allocator's pointers refer to heap memory, which every CPU may use; the mutex serializes access.
unsafe impl Send for Heap {}

/// The allocator's lock and pointers, which every allocation and release on any CPU writes, on lines of their own: the linker had placed the network's shards (`network::SHARDS`), which every network operation loads, on the same 64-byte line on aarch64, in images built with the stall monitor's service (`context/architecture.md`), so that each allocation took that line from every other CPU.
#[used]
static HEAP: Padded<Mutex<Heap>> = Padded(Mutex::new(Heap(Talc::new(Manual))));

/// A small arena in the image, for what is allocated before `init`: on aarch64, the device tree, which the console and the memory map are read from, is parsed into vectors first. In the image, so that `init` does not claim it again.
#[cfg(target_arch = "aarch64")]
#[repr(C, align(4096))]
struct BootArena([u8; 256 << 10]);

#[cfg(target_arch = "aarch64")]
static BOOT_ARENA: crate::BootCell<BootArena> = crate::BootCell::new(BootArena([0; 256 << 10]));

#[cfg(target_arch = "aarch64")]
static BOOT_ARENA_CLAIMED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Give the heap the boot arena, once, for allocations before `init`.
#[cfg(target_arch = "aarch64")]
pub fn claim_boot_arena() {
    if !BOOT_ARENA_CLAIMED.swap(true, core::sync::atomic::Ordering::Relaxed) {
        // SAFETY: The arena is the image's, used by nothing else, and claimed once.
        unsafe {
            HEAP.lock()
                .0
                .claim(BOOT_ARENA.get().cast(), core::mem::size_of::<BootArena>())
        };
    }
}

unsafe extern "C" {
    /// The image's first byte: on x86_64, the ELF header, which the linker places at the image base; on aarch64, the Image's header, as its linker script places it (`arch/aarch64/link.ld`).
    #[cfg(target_arch = "x86_64")]
    #[link_name = "__ehdr_start"]
    static IMAGE_START: u8;
    #[cfg(target_arch = "aarch64")]
    #[link_name = "__image_start"]
    static IMAGE_START: u8;
    /// The end of the image, including its zero-initialized data and the boot stack.
    static _end: u8;
}

/// The physical address range of the loaded image.
pub fn image() -> (u64, u64) {
    (
        (&raw const IMAGE_START) as u64,
        ((&raw const _end) as u64).next_multiple_of(PAGE_SIZE),
    )
}

/// Build the identity map and the heap.
///
/// # Safety
/// Call once, on the boot CPU, before any other CPU starts or the heap is used.
pub unsafe fn init(info: &BootInfo) -> Result<(), &'static str> {
    // RAM, and the first 4 GiB, which hold the devices below 4 GiB. Device memory elsewhere is mapped when its device is found.
    let end = info
        .memory_map
        .iter()
        .filter(|region| region.kind == MemoryRegion::RAM)
        .map(MemoryRegion::end)
        .max()
        .unwrap_or(0)
        .max(4 << 30);
    // SAFETY: Upheld by the caller.
    unsafe { map_identity(end, info.memory_map)? };
    IDENTITY_END.store(
        end.next_multiple_of(HUGE_PAGE),
        core::sync::atomic::Ordering::Relaxed,
    );

    let (image_start, image_end) = image();
    let mut heap = HEAP.lock();
    let mut total = 0;
    for region in info
        .memory_map
        .iter()
        .filter(|region| region.kind == MemoryRegion::RAM)
    {
        let start = region.address.max(1 << 20);
        let end = region.end();
        for (start, end) in [(start, end.min(image_start)), (start.max(image_end), end)] {
            if end <= start || end - start < 64 * 1024 {
                continue;
            }
            // SAFETY: This RAM is identity-mapped and used by nothing else.
            if unsafe { heap.0.claim(start as *mut u8, (end - start) as usize) }.is_some() {
                total += end - start;
            }
        }
    }
    drop(heap);
    if total == 0 {
        return Err("the memory map has no usable RAM for the heap");
    }
    crate::kprintln!(
        "base-kernel: heap {} MiB, identity map to {:#x}",
        total >> 20,
        end
    );
    Ok(())
}

/// Map every address below `end` to itself: as normal memory throughout, or, where the architecture must tell the two apart (`paging::SEPARATES_DEVICE_MEMORY`), RAM, as `memory_map` says, as normal memory and the rest as device memory, in 1 GiB blocks, or 2 MiB ones where a gigabyte holds both, each normal if any of it is RAM: RAM and devices' registers do not share 2 MiB on the machines the kernel runs on.
///
/// # Safety
/// As for `init`.
unsafe fn map_identity(end: u64, memory_map: &[MemoryRegion]) -> Result<(), &'static str> {
    // SAFETY: Only the boot CPU runs, and nothing else uses these tables yet.
    let tables = unsafe { &mut *TABLES.get() };
    let gigabyte_blocks = paging::has_gigabyte_blocks();
    // What `start..start + size` holds: RAM wholly, partly, or not at all.
    let ram = |start: u64, size: u64| -> (bool, bool) {
        if !paging::SEPARATES_DEVICE_MEMORY {
            return (true, true);
        }
        let end = start + size;
        let mut covered = 0;
        for region in memory_map.iter().filter(|region| {
            region.kind == MemoryRegion::RAM || region.kind == MemoryRegion::RESERVED_RAM
        }) {
            covered += region
                .end()
                .min(end)
                .saturating_sub(region.address.max(start));
        }
        (covered == size, covered > 0)
    };
    let pml4 = &raw mut tables[0];
    let mut next = 1;
    let mut allocate = || -> Result<*mut Table, &'static str> {
        let table = tables
            .get_mut(next)
            .ok_or("too much memory for the boot page tables")? as *mut Table;
        next += 1;
        Ok(table)
    };
    let mut address = 0;
    while address < end {
        let level3 = allocate()?;
        // SAFETY: The tables are distinct static pages.
        unsafe { (*pml4).0[(address >> 39) as usize & 511] = paging::table(level3 as u64) };
        let chunk_end = (address + (512 * HUGE_PAGE)).min(end.next_multiple_of(HUGE_PAGE));
        while address < chunk_end {
            let index = (address >> 30) as usize & 511;
            let (all, any) = ram(address, HUGE_PAGE);
            if gigabyte_blocks && (all || !any) {
                let memory = if all { Memory::Normal } else { Memory::Device };
                // SAFETY: As above.
                unsafe { (*level3).0[index] = paging::block(address, memory) };
            } else {
                let level2 = allocate()?;
                for entry in 0..512 {
                    let start = address + entry as u64 * LARGE_PAGE;
                    let memory = if ram(start, LARGE_PAGE).1 {
                        Memory::Normal
                    } else {
                        Memory::Device
                    };
                    // SAFETY: As above.
                    unsafe { (*level2).0[entry] = paging::block(start, memory) };
                }
                // SAFETY: As above.
                unsafe { (*level3).0[index] = paging::table(level2 as u64) };
            }
            address += HUGE_PAGE;
        }
    }
    // The stack region's level-3 table, installed now so that every CPU shares the tables below it.
    let stacks = allocate()?;
    // SAFETY: As above.
    unsafe { (*pml4).0[(STACK_REGION >> 39) as usize & 511] = paging::table(stacks as u64) };
    paging::publish();
    // SAFETY: The new tables map everything the boot tables did, identically.
    unsafe { paging::load(pml4 as u64) };
    Ok(())
}

/// The level-4 page table, which every CPU loads.
pub fn page_table() -> u64 {
    TABLES.get() as u64
}

/// A zeroed page from the heap, for a page table.
fn table_page() -> Option<*mut u64> {
    let page = allocate(Layout::from_size_align(PAGE_SIZE as usize, PAGE_SIZE as usize).ok()?);
    if page.is_null() {
        return None;
    }
    // SAFETY: A fresh page-sized allocation.
    unsafe { ptr::write_bytes(page, 0, PAGE_SIZE as usize) };
    Some(page.cast())
}

/// Map the 4 KiB page at `virtual_address` to `physical`, as `memory`, adding page tables as needed. A page already mapped is left as it is: mappings are only ever added, so no CPU needs its TLB flushed.
fn map_page(virtual_address: u64, physical: u64, memory: Memory) -> Result<(), &'static str> {
    let _guard = MAPPING.lock();
    let mut table = page_table() as *mut u64;
    for level in [39, 30, 21] {
        let index = (virtual_address >> level) as usize & 511;
        // SAFETY: Page tables are identity-mapped pages; only this lock's holder adds entries, and it never changes present ones.
        unsafe {
            let entry = table.add(index);
            if !paging::is_present(*entry) {
                let next = table_page().ok_or("out of memory for page tables")?;
                // The zeroed table seen before the entry that points at it.
                paging::publish();
                *entry = paging::table(next as u64);
            } else if paging::is_block(*entry) {
                // Inside a large page of the identity map, which already maps it.
                return Ok(());
            }
            table = paging::address(*entry) as *mut u64;
        }
    }
    // SAFETY: As above.
    unsafe {
        let entry = table.add((virtual_address >> 12) as usize & 511);
        if !paging::is_present(*entry) {
            *entry = paging::page(physical, memory);
        }
    }
    // Before the page is used, on this CPU or, once its address is handed over, another.
    paging::publish();
    Ok(())
}

/// Map the 4 KiB page at `virtual_address` in the stack region to `physical`, writable and not executable.
pub fn map_stack_page(virtual_address: u64, physical: u64) -> Result<(), &'static str> {
    if !(STACK_REGION..STACK_REGION + STACK_REGION_SIZE).contains(&virtual_address) {
        return Err("not a stack address");
    }
    map_page(virtual_address, physical, Memory::Normal)
}

/// Make a device's registers at `physical..physical + size` addressable at their own address. Below the identity map's end they already are; above it they are mapped uncached and not executable.
pub fn map_device(physical: u64, size: u64) -> Result<(), &'static str> {
    let end = physical.checked_add(size).ok_or("device range overflows")?;
    if end > STACK_REGION {
        return Err("device memory overlaps the stack region");
    }
    let identity_end = IDENTITY_END.load(core::sync::atomic::Ordering::Relaxed);
    let start = (physical & !(PAGE_SIZE - 1)).max(identity_end);
    for page in (start..end).step_by(PAGE_SIZE as usize) {
        map_page(page, page, Memory::Device)?;
    }
    Ok(())
}

/// The heap, as the source of each CPU's cache.
pub(crate) struct HeapSource;

// SAFETY: A block from the heap has the size and alignment it was allocated with, and belongs to its user alone until it is freed.
unsafe impl Source for HeapSource {
    fn allocate(&self, class: SizeClass, count: usize, mut take: impl FnMut(NonNull<u8>)) {
        let mut heap = HEAP.lock();
        for _ in 0..count {
            // SAFETY: The size of a class's layout is never zero.
            let Some(block) = (unsafe { heap.0.allocate(class.layout()) }) else {
                return;
            };
            take(block);
        }
    }

    unsafe fn deallocate(&self, class: SizeClass, blocks: impl Iterator<Item = NonNull<u8>>) {
        let mut heap = HEAP.lock();
        for block in blocks {
            // SAFETY: The caller guarantees that the block came from the heap with this layout.
            unsafe { heap.0.deallocate(block.as_ptr(), class.layout()) };
        }
    }
}

/// Run `operation` on this CPU's cache of free blocks. Returns `None` early in boot, before the CPU has one.
///
/// `operation` must not allocate, free or switch threads.
#[inline]
fn with_cache<T>(operation: impl FnOnce(&mut Cache<HeapSource>) -> T) -> Option<T> {
    let cpu = crate::arch::cpu_base() as *const Cpu;
    if cpu.is_null() {
        return None;
    }
    // SAFETY: `cpu::enter` set the base to this CPU's entry, which is never freed. Nothing else can use the cache at the same time. Only this function reaches it, on its own CPU, where a thread runs with interrupts disabled until it blocks, which `operation` does not do. The profiler's interrupt can still arrive, but it does not allocate.
    Some(operation(unsafe { &mut *(*cpu).free_blocks.get() }))
}

/// Allocate memory. Returns null when there is none left.
///
/// Common sizes come from this CPU's cache (`base_kernel_heap`). The rest come from the heap, under its lock.
#[inline]
pub fn allocate(layout: Layout) -> *mut u8 {
    let Some(class) = SizeClass::of(layout) else {
        return allocate_from_heap(layout);
    };
    match with_cache(|cache| cache.allocate(class)) {
        Some(Some(block)) => block.as_ptr(),
        // The block may be freed into a cache later, so it needs the class's layout even when it does not come from one.
        _ => allocate_from_heap(class.layout()),
    }
}

/// Allocate from the heap itself. If it is exhausted, return this CPU's cached blocks to it and try again.
#[cold]
#[inline(never)]
fn allocate_from_heap(layout: Layout) -> *mut u8 {
    if layout.size() == 0 {
        return ptr::without_provenance_mut(layout.align());
    }
    // SAFETY: The size is nonzero.
    let allocate = || unsafe { HEAP.lock().0.allocate(layout) };
    allocate()
        .or_else(|| {
            with_cache(Cache::clear);
            allocate()
        })
        .map_or(ptr::null_mut(), NonNull::as_ptr)
}

/// # Safety
/// `pointer` must have been allocated with `layout` and not freed.
#[inline]
pub unsafe fn deallocate(pointer: *mut u8, layout: Layout) {
    let Some(block) = NonNull::new(pointer) else {
        return;
    };
    let class = SizeClass::of(layout);
    if let Some(class) = class
        // SAFETY: The caller guarantees the block, and `allocate` gives every layout of a class the class's own.
        && with_cache(|cache| unsafe { cache.deallocate(class, block) }).is_some()
    {
        return;
    }
    // SAFETY: As above.
    unsafe { deallocate_to_heap(pointer, class.map_or(layout, SizeClass::layout)) };
}

/// # Safety
/// `pointer` must have been allocated from the heap with `layout`, and not freed.
#[cold]
#[inline(never)]
unsafe fn deallocate_to_heap(pointer: *mut u8, layout: Layout) {
    if layout.size() != 0 {
        // SAFETY: Upheld by the caller.
        unsafe { HEAP.lock().0.deallocate(pointer, layout) };
    }
}

/// # Safety
/// As for `deallocate`; `new_size` must be nonzero.
pub unsafe fn reallocate(pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else {
        return ptr::null_mut();
    };
    let in_place = match (SizeClass::of(layout), SizeClass::of(new_layout)) {
        // A block of the class already fits both.
        (Some(old), Some(new)) => old == new,
        // SAFETY: The caller guarantees the allocation. It has no class, so it has its own layout in the heap.
        (None, None) if layout.size() != 0 => unsafe {
            HEAP.lock()
                .0
                .try_realloc_in_place(pointer, layout, new_size)
        },
        _ => false,
    };
    if in_place {
        return pointer;
    }
    let new = allocate(new_layout);
    if !new.is_null() {
        // SAFETY: Both allocations are valid for the smaller size and do not overlap.
        unsafe {
            ptr::copy_nonoverlapping(pointer, new, layout.size().min(new_size));
            deallocate(pointer, layout);
        }
    }
    new
}

/// The kernel heap as Rust's global allocator, for the application to install with `#[global_allocator]`.
pub struct Allocator;

// SAFETY: Delegates to the heap, which upholds `GlobalAlloc`'s contract.
unsafe impl core::alloc::GlobalAlloc for Allocator {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        allocate(layout)
    }

    #[inline]
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: Upheld by the caller.
        unsafe { deallocate(pointer, layout) }
    }

    #[inline]
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: Upheld by the caller.
        unsafe { reallocate(pointer, layout, new_size) }
    }
}
