// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! What booting says of the machine (`BootInfo`): its memory map and command line, and on x86_64 where the ACPI tables are; read from the PVH start information (`hvm_start_info`, Xen's `arch-x86/hvm/start_info.h`) on x86_64, and from the device tree on aarch64 (`arch::boot_info`).

#[cfg(target_arch = "x86_64")]
const MAGIC: u32 = 0x336E_C578;

#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct StartInfo {
    magic: u32,
    version: u32,
    flags: u32,
    module_count: u32,
    modules: u64,
    command_line: u64,
    rsdp: u64,
    // Version 1 and later.
    memory_map: u64,
    memory_map_entries: u32,
    reserved: u32,
}

#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct MemoryRegion {
    pub address: u64,
    pub size: u64,
    pub kind: u32,
    reserved: u32,
}

impl MemoryRegion {
    /// Usable RAM, E820's kind 1.
    pub const RAM: u32 = 1;
    /// RAM the kernel must leave as it is, as the device tree's `/memreserve/` entries and `/reserved-memory` nodes, and the device tree itself, are: mapped as RAM, but not allocated from. Not one of E820's kinds.
    pub const RESERVED_RAM: u32 = 0x1000;

    pub const fn new(address: u64, size: u64, kind: u32) -> Self {
        Self {
            address,
            size,
            kind,
            reserved: 0,
        }
    }

    pub fn end(&self) -> u64 {
        self.address.saturating_add(self.size)
    }
}

pub struct BootInfo {
    pub memory_map: &'static [MemoryRegion],
    pub command_line: &'static [u8],
    pub rsdp: u64,
}

/// Read the start information at the physical address the boot code received.
///
/// # Safety
/// `address` must be the start information passed by a PVH boot, in identity-mapped memory that remains intact.
#[cfg(target_arch = "x86_64")]
pub unsafe fn read(address: usize) -> Result<BootInfo, &'static str> {
    // SAFETY: Upheld by the caller.
    let info = unsafe { &*(address as *const StartInfo) };
    if info.magic != MAGIC {
        return Err("not booted through PVH: the start information has the wrong magic number");
    }
    if info.version < 1 || info.memory_map == 0 {
        return Err("the PVH start information has no memory map");
    }
    // SAFETY: The start information describes these tables, which the boot code leaves intact.
    let memory_map = unsafe {
        core::slice::from_raw_parts(
            info.memory_map as *const MemoryRegion,
            info.memory_map_entries as usize,
        )
    };
    let command_line = if info.command_line == 0 {
        &[][..]
    } else {
        // SAFETY: The command line is a NUL-terminated string.
        unsafe { core::ffi::CStr::from_ptr(info.command_line as *const core::ffi::c_char) }
            .to_bytes()
    };
    Ok(BootInfo {
        memory_map,
        command_line,
        rsdp: info.rsdp,
    })
}
