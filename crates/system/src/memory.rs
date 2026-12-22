// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Physical memory: one identity map, built once on the boot CPU, and the heap.
//!
//! Every address below the end of RAM (and at least 4 GiB, which covers the devices below 4 GiB) maps to itself, so a pointer is also the address a device uses. The heap is all RAM above 1 MiB outside the image.
//!
//! The only mappings made after boot are in `STACK_REGION`, for thread stacks. They are added under one lock and never removed, so no CPU holds a stale translation and no TLB shootdown is needed.

use crate::arch;
use crate::boot_info::{BootInfo, MemoryRegion};
use core::alloc::Layout;
use core::ptr::{self, NonNull};
use spin::Mutex;
use talc::{DefaultBinning, base::Talc, source::Manual};

const PAGE_SIZE: u64 = 4096;
const LARGE_PAGE: u64 = 2 << 20;
const HUGE_PAGE: u64 = 1 << 30;
const PRESENT: u64 = 1;
const WRITABLE: u64 = 1 << 1;
const PAGE_SIZE_BIT: u64 = 1 << 7;
const WRITE_THROUGH: u64 = 1 << 3;
const CACHE_DISABLE: u64 = 1 << 4;
const NO_EXECUTE: u64 = 1 << 63;

/// The end of the identity map built at boot.
static IDENTITY_END: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The address a device reaches `bytes` at, where it may: in the identity-mapped memory, where an address is its physical one, as the heap's and the kernel image's are, and thread stacks' are not.
pub fn device_address(bytes: &[u8]) -> Option<u64> {
    let start = bytes.as_ptr() as u64;
    let end = start.checked_add(bytes.len() as u64)?;
    (end <= IDENTITY_END.load(core::sync::atomic::Ordering::Relaxed)).then_some(start)
}
const ADDRESS_MASK: u64 = 0x000F_FFFF_FFFF_F000;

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

static HEAP: Mutex<Heap> = Mutex::new(Heap(Talc::new(Manual)));

unsafe extern "C" {
    /// The image's first byte, the ELF header, which the linker places at the image base.
    static __ehdr_start: u8;
    /// The end of the image, including its zero-initialized data and the boot stack.
    static _end: u8;
}

/// The physical address range of the loaded image.
pub fn image() -> (u64, u64) {
    (
        (&raw const __ehdr_start) as u64,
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
    unsafe { map_identity(end)? };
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

/// Map every address below `end` to itself.
///
/// # Safety
/// As for `init`.
unsafe fn map_identity(end: u64) -> Result<(), &'static str> {
    // SAFETY: Only the boot CPU runs, and nothing else uses these tables yet.
    let tables = unsafe { &mut *TABLES.get() };
    let gigabyte_pages = arch::has_gigabyte_pages();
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
        unsafe { (*pml4).0[(address >> 39) as usize & 511] = level3 as u64 | PRESENT | WRITABLE };
        let chunk_end = (address + (512 * HUGE_PAGE)).min(end.next_multiple_of(HUGE_PAGE));
        while address < chunk_end {
            let index = (address >> 30) as usize & 511;
            if gigabyte_pages {
                // SAFETY: As above.
                unsafe { (*level3).0[index] = address | PRESENT | WRITABLE | PAGE_SIZE_BIT };
            } else {
                let level2 = allocate()?;
                for entry in 0..512 {
                    // SAFETY: As above.
                    unsafe {
                        (*level2).0[entry] = (address + entry as u64 * LARGE_PAGE)
                            | PRESENT
                            | WRITABLE
                            | PAGE_SIZE_BIT;
                    }
                }
                // SAFETY: As above.
                unsafe { (*level3).0[index] = level2 as u64 | PRESENT | WRITABLE };
            }
            address += HUGE_PAGE;
        }
    }
    // The stack region's level-3 table, installed now so that every CPU shares the tables below it.
    let stacks = allocate()?;
    // SAFETY: As above.
    unsafe { (*pml4).0[(STACK_REGION >> 39) as usize & 511] = stacks as u64 | PRESENT | WRITABLE };
    // SAFETY: The new tables map everything the boot tables did, identically.
    unsafe { arch::load_page_table(pml4 as u64) };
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

/// Map the 4 KiB page at `virtual_address` to `physical` with `flags`, adding page tables as needed. A page already mapped is left as it is: mappings are only ever added, so no CPU needs its TLB flushed.
fn map_page(virtual_address: u64, physical: u64, flags: u64) -> Result<(), &'static str> {
    let _guard = MAPPING.lock();
    let mut table = page_table() as *mut u64;
    for level in [39, 30, 21] {
        let index = (virtual_address >> level) as usize & 511;
        // SAFETY: Page tables are identity-mapped pages; only this lock's holder adds entries, and it never changes present ones.
        unsafe {
            let entry = table.add(index);
            if *entry & PRESENT == 0 {
                let next = table_page().ok_or("out of memory for page tables")?;
                *entry = next as u64 | PRESENT | WRITABLE;
            } else if *entry & PAGE_SIZE_BIT != 0 {
                // Inside a large page of the identity map, which already maps it.
                return Ok(());
            }
            table = (*entry & ADDRESS_MASK) as *mut u64;
        }
    }
    // SAFETY: As above.
    unsafe {
        let entry = table.add((virtual_address >> 12) as usize & 511);
        if *entry & PRESENT == 0 {
            *entry = physical | flags | PRESENT;
        }
    }
    Ok(())
}

/// Map the 4 KiB page at `virtual_address` in the stack region to `physical`, writable and not executable.
pub fn map_stack_page(virtual_address: u64, physical: u64) -> Result<(), &'static str> {
    if !(STACK_REGION..STACK_REGION + STACK_REGION_SIZE).contains(&virtual_address) {
        return Err("not a stack address");
    }
    map_page(virtual_address, physical, WRITABLE | NO_EXECUTE)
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
        map_page(
            page,
            page,
            WRITABLE | WRITE_THROUGH | CACHE_DISABLE | NO_EXECUTE,
        )?;
    }
    Ok(())
}

/// Allocate from the heap; null when it is exhausted.
pub fn allocate(layout: Layout) -> *mut u8 {
    if layout.size() == 0 {
        return ptr::without_provenance_mut(layout.align());
    }
    // SAFETY: The size is nonzero.
    unsafe { HEAP.lock().0.allocate(layout) }.map_or(ptr::null_mut(), NonNull::as_ptr)
}

/// # Safety
/// `pointer` must have been allocated with `layout` and not freed.
pub unsafe fn deallocate(pointer: *mut u8, layout: Layout) {
    if layout.size() != 0 && !pointer.is_null() {
        // SAFETY: Upheld by the caller.
        unsafe { HEAP.lock().0.deallocate(pointer, layout) };
    }
}

/// # Safety
/// As for `deallocate`; `new_size` must be nonzero.
pub unsafe fn reallocate(pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    if layout.size() != 0 {
        // SAFETY: Upheld by the caller.
        if unsafe {
            HEAP.lock()
                .0
                .try_realloc_in_place(pointer, layout, new_size)
        } {
            return pointer;
        }
    }
    let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else {
        return ptr::null_mut();
    };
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
