// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! aarch64's stage 1 translation table entries, of the 4 KiB granule with 48-bit addresses: four levels, as x86_64's, which `memory` builds the identity map and stack mappings with. Memory attributes are indices into `MAIR_EL1`, which the boot code sets (`MAIR`).

use core::arch::asm;

/// `MAIR_EL1`: attribute 0, normal memory, write-back, read- and write-allocate, inner and outer; attribute 1, device memory, nGnRE, as Linux maps devices' registers.
pub const MAIR: u64 = 0xFF | (0x04 << 8);

const VALID: u64 = 1;
/// At levels 0 to 2, a table; at level 3, a page. Clear, at levels 1 and 2, a block.
const TABLE_OR_PAGE: u64 = 1 << 1;
const NORMAL: u64 = 0 << 2;
const DEVICE: u64 = 1 << 2;
/// Inner shareable: the CPUs see the same memory.
const INNER_SHAREABLE: u64 = 3 << 8;
/// The access flag, set, so that a first access does not fault.
const ACCESSED: u64 = 1 << 10;
const PRIVILEGED_NO_EXECUTE: u64 = 1 << 53;
const UNPRIVILEGED_NO_EXECUTE: u64 = 1 << 54;
const ADDRESS_MASK: u64 = 0x0000_FFFF_FFFF_F000;

/// What a mapping maps, which decides its memory type.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Memory {
    /// RAM, or the kernel's image: normal, write-back, inner shareable.
    Normal,
    /// A device's registers: device-nGnRE, never executed; mapped as normal memory they could be read speculatively and accesses to them merged, which neither devices nor KVM's emulation of them allow.
    Device,
}

/// Whether the identity map must tell devices' memory from RAM: on aarch64, which has no MTRRs, the page tables alone say how memory is accessed.
pub const SEPARATES_DEVICE_MEMORY: bool = true;

const fn attributes(memory: Memory) -> u64 {
    match memory {
        Memory::Normal => NORMAL | INNER_SHAREABLE | ACCESSED | UNPRIVILEGED_NO_EXECUTE,
        Memory::Device => DEVICE | ACCESSED | PRIVILEGED_NO_EXECUTE | UNPRIVILEGED_NO_EXECUTE,
    }
}

/// An entry pointing at the next level's table at `address`.
#[inline]
pub const fn table(address: u64) -> u64 {
    address | VALID | TABLE_OR_PAGE
}

/// A 1 GiB or 2 MiB block mapping `address`, readable and writable at EL1, and executable there if normal.
#[inline]
pub const fn block(address: u64, memory: Memory) -> u64 {
    address | VALID | attributes(memory)
}

/// A 4 KiB page mapping `address`, readable and writable at EL1, never executable.
#[inline]
pub const fn page(address: u64, memory: Memory) -> u64 {
    address | VALID | TABLE_OR_PAGE | attributes(memory) | PRIVILEGED_NO_EXECUTE
}

#[inline]
pub const fn is_present(entry: u64) -> bool {
    entry & VALID != 0
}

/// Whether a valid entry at level 1 or 2 maps a block, rather than pointing at a table.
#[inline]
pub const fn is_block(entry: u64) -> bool {
    entry & TABLE_OR_PAGE == 0
}

/// The address a valid entry points at or maps.
#[inline]
pub const fn address(entry: u64) -> u64 {
    entry & ADDRESS_MASK
}

/// Every aarch64 CPU maps 1 GiB blocks with the 4 KiB granule.
pub fn has_gigabyte_blocks() -> bool {
    true
}

/// Make entries written since the last call visible to every CPU's table walks, which, unlike x86_64's, do not see stores in program order: completed in the inner shareable domain, then this CPU's later instructions fetched after (Linux's `dsb(ishst); isb()` after `set_pte`).
#[inline]
pub fn publish() {
    // SAFETY: Barriers only.
    unsafe { asm!("dsb ishst", "isb", options(nostack, preserves_flags)) };
}

/// The ASID the kernel's tables are loaded under: the boot tables', all of whose entries are not global, are under 0, so that none of theirs, which map the same addresses in other block sizes, can match the kernel's, global, entries, which would be a TLB conflict.
const KERNEL_ASID: u64 = 1;

/// Load the translation table at `root` into `TTBR0_EL1`, under `KERNEL_ASID`, and forget every translation cached from the one before.
///
/// # Safety
/// `root` must be a complete table that maps the running code and its data, as the one before did.
pub unsafe fn load(root: u64) {
    // SAFETY: Upheld by the caller.
    unsafe {
        asm!(
            "dsb ishst",
            "msr ttbr0_el1, {root}",
            "isb",
            "tlbi vmalle1",
            "dsb ish",
            "isb",
            root = in(reg) root | (KERNEL_ASID << 48),
            options(nostack, preserves_flags),
        )
    };
}
