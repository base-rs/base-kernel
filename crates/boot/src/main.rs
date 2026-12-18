// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! base-kernel's UEFI loader, `\EFI\BOOT\BOOTX64.EFI` on the image's EFI system partition, where firmware looks without being configured: it reads the kernel (`\base-kernel\kernel`) and its command line (`\base-kernel\command-line`, optional) from the same partition, loads the kernel's segments at their physical addresses, writes PVH's start information, with ACPI's root pointer from UEFI's configuration table, into pages of a type of its own, which the memory map it hands over reserves, exits boot services, converts UEFI's final memory map, and jumps to the kernel's 64-bit entry, as PVH would start it, but in 64-bit mode.
//!
//! Messages go to UEFI's console, which clouds show in their serial logs, until boot services exit; then the kernel's console takes over.

#![cfg_attr(target_os = "uefi", no_std, no_main)]

#[cfg(target_os = "uefi")]
mod uefi_main {
    extern crate alloc;

    use alloc::string::String;
    use base_kernel_boot::{elf, memory_map, start_info};
    use core::ptr::NonNull;
    use uefi::boot::{self, AllocateType, MemoryType};
    use uefi::fs::FileSystem;
    use uefi::mem::memory_map::MemoryMap;
    use uefi::table::cfg::ConfigTableEntry;
    use uefi::{CStr16, Status, cstr16, println};

    const PAGE_SIZE: usize = 4096;
    /// The loader's own memory type, for the start information, which the memory map it hands over reserves (OS-defined types begin at 0x80000000).
    const START_INFO_TYPE: MemoryType = MemoryType::custom(0x8000_0000);
    /// Room for the start information, the memory map, and the command line.
    const START_INFO_PAGES: usize = 16;
    const REGIONS: usize = 512;
    /// CR4's five-level paging.
    const CR4_LA57: u64 = 1 << 12;
    /// The kernel's AP trampoline (`arch::x86_64::smp`).
    const TRAMPOLINE: u64 = 0x8000;
    const KERNEL: &CStr16 = cstr16!("\\base-kernel\\kernel");
    const COMMAND_LINE: &CStr16 = cstr16!("\\base-kernel\\command-line");

    fn fail(message: &str) -> Status {
        println!("base-kernel-boot: {message}");
        Status::LOAD_ERROR
    }

    /// Allocate `pages` pages of `kind`, below 4 GiB, as the start information's 32-bit address requires, or at `address`.
    fn allocate(address: Option<u64>, pages: usize, kind: MemoryType) -> Option<NonNull<u8>> {
        let placement = match address {
            Some(address) => AllocateType::Address(address),
            None => AllocateType::MaxAddress(0xFFFF_FFFF),
        };
        boot::allocate_pages(placement, kind, pages).ok()
    }

    #[uefi::entry]
    fn main() -> Status {
        let Ok(file_system) = boot::get_image_file_system(boot::image_handle()) else {
            return fail("cannot open the partition the loader came from");
        };
        let mut file_system = FileSystem::new(file_system);
        let Ok(kernel) = file_system.read(KERNEL) else {
            return fail("cannot read \\base-kernel\\kernel");
        };
        // The command line, without a final newline, as an editor leaves.
        let command_line = file_system
            .read(COMMAND_LINE)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or_default();
        let command_line = command_line.trim_end_matches(['\n', '\r']);
        let image = match elf::parse(&kernel) {
            Ok(image) => image,
            Err(message) => return fail(message),
        };
        // Paging as the kernel's entry expects it: four levels, which a CPU in long mode cannot leave for, as it cannot leave five.
        // SAFETY: Reading CR4 has no side effects.
        let cr4: u64 = unsafe {
            let cr4;
            core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
            cr4
        };
        if cr4 & CR4_LA57 != 0 {
            return fail(
                "the firmware enabled five-level paging, which the kernel does not support",
            );
        }
        // The page the kernel starts the other CPUs from must be memory the firmware no longer needs once boot services exit.
        let trampoline_free = boot::memory_map(MemoryType::LOADER_DATA).is_ok_and(|memory| {
            memory.entries().any(|descriptor| {
                let end = descriptor.phys_start + descriptor.page_count * PAGE_SIZE as u64;
                (descriptor.phys_start..end).contains(&TRAMPOLINE)
                    && memory_map::kind(descriptor.ty.0) == memory_map::RAM
            })
        });
        if !trampoline_free {
            return fail(
                "the page at 0x8000, from which the kernel starts the other CPUs, is the firmware's",
            );
        }
        // Each page once, though segments share them; as code, which firmware that keeps data from executing lets run, since the kernel's entry runs under its page tables.
        for pages in image.pages(PAGE_SIZE as u64) {
            let count = ((pages.end - pages.start) / PAGE_SIZE as u64) as usize;
            if allocate(Some(pages.start), count, MemoryType::LOADER_CODE).is_none() {
                println!(
                    "base-kernel-boot: the memory at {:#x}, {count} pages, for the kernel is not free",
                    pages.start
                );
                return Status::LOAD_ERROR;
            }
        }
        for segment in &image.segments {
            // SAFETY: The segment's pages were allocated above, and its file range checked.
            unsafe {
                let destination = segment.address as *mut u8;
                let bytes = &kernel[segment.file.clone()];
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), destination, bytes.len());
                core::ptr::write_bytes(
                    destination.add(bytes.len()),
                    0,
                    segment.memory_size as usize - bytes.len(),
                );
            }
        }
        let Some(block) = allocate(None, START_INFO_PAGES, START_INFO_TYPE) else {
            return fail("cannot allocate memory below 4 GiB for the start information");
        };
        let base = block.as_ptr() as u64;
        let Some(layout) = start_info::Layout::new(
            base,
            START_INFO_PAGES * PAGE_SIZE,
            command_line.len(),
            REGIONS,
        ) else {
            return fail("the command line is too long");
        };
        // SAFETY: Within the block, which the layout fits.
        unsafe {
            let line = layout.command_line as *mut u8;
            core::ptr::copy_nonoverlapping(command_line.as_ptr(), line, command_line.len());
            *line.add(command_line.len()) = 0;
        }
        let rsdp = uefi::system::with_config_table(|tables| {
            let find = |guid| {
                tables
                    .iter()
                    .find(|table| table.guid == guid)
                    .map(|table| table.address as u64)
            };
            find(ConfigTableEntry::ACPI2_GUID).or_else(|| find(ConfigTableEntry::ACPI_GUID))
        })
        .unwrap_or(0);
        println!(
            "base-kernel-boot: starting the kernel, {} bytes, at {:#x}{}",
            kernel.len(),
            image.entry,
            if command_line.is_empty() {
                String::new()
            } else {
                alloc::format!(", with {command_line:?}")
            }
        );
        let entry = image.entry;
        drop((kernel, image, file_system));
        // SAFETY: Nothing of boot services is used after this.
        let memory = unsafe { boot::exit_boot_services(None) };
        // SAFETY: The block is ours, reserved in the map below, and the layout fits it.
        let regions = unsafe {
            core::slice::from_raw_parts_mut(
                layout.memory_map as *mut memory_map::Region,
                layout.regions,
            )
        };
        let count = memory_map::convert(
            memory.entries().map(|descriptor| {
                (
                    descriptor.phys_start,
                    descriptor.page_count,
                    descriptor.ty.0,
                )
            }),
            regions,
        );
        // SAFETY: The block's start; then the kernel's entry, which expects the start information in `rdi`, interrupts off, and returns never.
        unsafe {
            (layout.start_info as *mut start_info::StartInfo).write(layout.start_info(count, rsdp));
            core::arch::asm!(
                "cli",
                "jmp {entry}",
                entry = in(reg) entry,
                in("rdi") layout.start_info,
                options(noreturn)
            );
        }
    }
}

/// On the host, where it is built with the workspace: say what it is.
#[cfg(not(target_os = "uefi"))]
fn main() -> std::process::ExitCode {
    eprintln!("base-kernel-boot is a UEFI program: build it with --target x86_64-unknown-uefi");
    std::process::ExitCode::from(2)
}
