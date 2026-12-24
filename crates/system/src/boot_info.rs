// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! What booting says of the machine (`BootInfo`): its memory map and command line, and, booted through UEFI or PVH, where the ACPI tables are; read from the PVH start information (`hvm_start_info`, Xen's `arch-x86/hvm/start_info.h`), which PVH and the UEFI loader (`crates/boot`) hand over, or on aarch64 from the device tree a monitor hands over instead (`arch::boot_info`).

const MAGIC: u32 = 0x336E_C578;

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

/// Whether what the boot code received at `address` is PVH's start information, by its magic number, rather than, on aarch64, a device tree, whose magic number differs.
///
/// # Safety
/// `address` must be readable, as the boot code's handoff is.
pub unsafe fn is_start_info(address: usize) -> bool {
    // SAFETY: Upheld by the caller.
    unsafe { (address as *const u32).read() == MAGIC }
}

/// The bytes of memory the start information at `address` takes, with its memory map and command line, from its first: what must be kept as it is while `BootInfo` is used.
///
/// # Safety
/// As for `read`.
pub unsafe fn start_info_span(address: usize) -> u64 {
    // SAFETY: Upheld by the caller.
    let info = unsafe { &*(address as *const StartInfo) };
    let base = address as u64;
    let memory_map =
        info.memory_map + u64::from(info.memory_map_entries) * size_of::<MemoryRegion>() as u64;
    let command_line = if info.command_line == 0 {
        0
    } else {
        // SAFETY: The command line is a NUL-terminated string.
        let length =
            unsafe { core::ffi::CStr::from_ptr(info.command_line as *const core::ffi::c_char) }
                .count_bytes() as u64;
        info.command_line + length + 1
    };
    (base + size_of::<StartInfo>() as u64)
        .max(memory_map)
        .max(command_line)
        - base
}

/// The wall clock the UEFI loader read, if it passed one, as its `wall-clock` module (`crates/boot`'s `start_info`): seconds and nanoseconds since the Unix epoch, and the counter's value then.
///
/// # Safety
/// As for `read`.
pub unsafe fn wall_clock(address: usize) -> Option<(u64, u64, u64)> {
    // SAFETY: Upheld by the caller.
    let info = unsafe { &*(address as *const StartInfo) };
    if info.modules == 0 {
        return None;
    }
    (0..u64::from(info.module_count)).find_map(|index| {
        // SAFETY: The module list the start information names, each entry 32 bytes: its bytes' address and size, and its name's address.
        let (bytes, size, name) = unsafe {
            let entry = (info.modules + index * 32) as *const u64;
            (entry.read(), entry.add(1).read(), entry.add(2).read())
        };
        // SAFETY: A module's name is a NUL-terminated string.
        let named = name != 0
            && unsafe { core::ffi::CStr::from_ptr(name as *const core::ffi::c_char) }.to_bytes()
                == b"wall-clock";
        // SAFETY: The module's bytes, at least the three words it holds.
        (named && size >= 24).then(|| unsafe {
            let words = bytes as *const u64;
            (words.read(), words.add(1).read(), words.add(2).read())
        })
    })
}

/// Read the start information at the physical address the boot code received.
///
/// # Safety
/// `address` must be the start information passed by a PVH boot, in identity-mapped memory that remains intact.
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
