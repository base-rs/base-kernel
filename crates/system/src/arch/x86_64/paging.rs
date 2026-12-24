// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! x86_64's page-table entries, of four-level paging, which `memory` builds the identity map and stack mappings with.

use super::cpuid;
use core::arch::asm;

const PRESENT: u64 = 1;
const WRITABLE: u64 = 1 << 1;
const WRITE_THROUGH: u64 = 1 << 3;
const CACHE_DISABLE: u64 = 1 << 4;
const PAGE_SIZE_BIT: u64 = 1 << 7;
const NO_EXECUTE: u64 = 1 << 63;
const ADDRESS_MASK: u64 = 0x000F_FFFF_FFFF_F000;

/// What a mapping maps, which decides how it is cached.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Memory {
    /// RAM, or the kernel's image: write-back.
    Normal,
    /// A device's registers: uncached.
    Device,
}

/// Whether the identity map must tell devices' memory from RAM: not on x86_64, whose MTRRs make the firmware's device ranges uncached whatever the page tables say, so that the identity map is write-back throughout, devices below its end included.
pub const SEPARATES_DEVICE_MEMORY: bool = false;

/// An entry pointing at the next level's table at `address`.
#[inline]
pub const fn table(address: u64) -> u64 {
    address | PRESENT | WRITABLE
}

/// A 1 GiB or 2 MiB entry mapping `address`, writable and executable if normal.
#[inline]
pub const fn block(address: u64, memory: Memory) -> u64 {
    match memory {
        Memory::Normal => address | PRESENT | WRITABLE | PAGE_SIZE_BIT,
        Memory::Device => {
            address
                | PRESENT
                | WRITABLE
                | PAGE_SIZE_BIT
                | WRITE_THROUGH
                | CACHE_DISABLE
                | NO_EXECUTE
        }
    }
}

/// A 4 KiB entry mapping `address`, writable and not executable.
#[inline]
pub const fn page(address: u64, memory: Memory) -> u64 {
    match memory {
        Memory::Normal => address | PRESENT | WRITABLE | NO_EXECUTE,
        Memory::Device => address | PRESENT | WRITABLE | WRITE_THROUGH | CACHE_DISABLE | NO_EXECUTE,
    }
}

#[inline]
pub const fn is_present(entry: u64) -> bool {
    entry & PRESENT != 0
}

/// Whether a present entry above the last level maps a block, rather than pointing at a table.
#[inline]
pub const fn is_block(entry: u64) -> bool {
    entry & PAGE_SIZE_BIT != 0
}

/// The address a present entry points at or maps.
#[inline]
pub const fn address(entry: u64) -> u64 {
    entry & ADDRESS_MASK
}

/// Whether the CPU maps 1 GiB pages.
pub fn has_gigabyte_blocks() -> bool {
    cpuid(0x8000_0001, 0).edx & (1 << 26) != 0
}

/// Make an entry written since the last call visible to the CPUs' page walks: on x86_64 they see stores as other loads do, so the compiler's order is all that is wanted.
#[inline]
pub fn publish() {
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

/// Load the page table at `root`.
///
/// # Safety
/// `root` must be a complete page table that maps the running code and its data.
pub unsafe fn load(root: u64) {
    // SAFETY: Upheld by the caller.
    unsafe { asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags)) };
}
