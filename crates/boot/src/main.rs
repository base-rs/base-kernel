// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! base-kernel's UEFI loader, `\EFI\BOOT\BOOTX64.EFI` or `BOOTAA64.EFI` on the image's EFI system partition, where firmware looks without being configured: it reads the kernel (`\base-kernel\kernel`) and its command line (`\base-kernel\command-line`, optional) from the same partition, loads the kernel (`arch::load`), writes PVH's start information, with ACPI's root pointer from UEFI's configuration table, into pages of a type of its own, which the memory map it hands over reserves, exits boot services, converts UEFI's final memory map, and starts the kernel (`arch::enter`).
//!
//! On x86_64 the kernel is an ELF, its segments loaded at their physical addresses, and started at its 64-bit entry as PVH would start it, but in 64-bit mode. On aarch64 it is a Linux arm64 Image, placed at a 2 MiB boundary, past the offset its header gives, and started as Linux's boot protocol starts one, the MMU and data cache off, but with the start information's address in `x0` rather than a device tree's, which the kernel tells apart by their magic numbers.
//!
//! Messages go to UEFI's console, which clouds show in their serial logs, until boot services exit; then the kernel's console takes over.

#![cfg_attr(target_os = "uefi", no_std, no_main)]

#[cfg(target_os = "uefi")]
mod uefi_main {
    extern crate alloc;

    use alloc::string::String;
    use base_kernel_boot::{memory_map, start_info};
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
    const KERNEL: &CStr16 = cstr16!("\\base-kernel\\kernel");
    const COMMAND_LINE: &CStr16 = cstr16!("\\base-kernel\\command-line");

    fn fail(message: &str) -> Status {
        println!("base-kernel-boot: {message}");
        Status::LOAD_ERROR
    }

    /// Allocate `pages` pages of `kind`, below `arch::HIGHEST`, or at `address`.
    fn allocate(address: Option<u64>, pages: usize, kind: MemoryType) -> Option<NonNull<u8>> {
        let placement = match address {
            Some(address) => AllocateType::Address(address),
            None => AllocateType::MaxAddress(arch::HIGHEST),
        };
        boot::allocate_pages(placement, kind, pages).ok()
    }

    #[cfg(target_arch = "x86_64")]
    mod arch {
        use super::{MemoryType, PAGE_SIZE, allocate};
        use base_kernel_boot::elf;
        use base_kernel_boot::start_info::WallClock;

        /// The highest address of what the loader allocates: below 4 GiB, as the start information's 32-bit address, in `rdi`, requires.
        pub const HIGHEST: u64 = 0xFFFF_FFFF;
        /// CR4's five-level paging.
        const CR4_LA57: u64 = 1 << 12;
        /// The kernel's AP trampoline (`arch::x86_64::smp`).
        const TRAMPOLINE: u64 = 0x8000;

        /// Load the kernel's segments at their physical addresses; returns its entry.
        pub fn load(kernel: &[u8]) -> Result<u64, &'static str> {
            let image = elf::parse(kernel)?;
            // Paging as the kernel's entry expects it: four levels, which a CPU in long mode cannot leave for, as it cannot leave five.
            // SAFETY: Reading CR4 has no side effects.
            let cr4: u64 = unsafe {
                let cr4;
                core::arch::asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
                cr4
            };
            if cr4 & CR4_LA57 != 0 {
                return Err(
                    "the firmware enabled five-level paging, which the kernel does not support",
                );
            }
            // The page the kernel starts the other CPUs from: taken now, so that it is free memory, which becomes RAM once boot services exit, and so that nothing allocated hereafter, as the start information, lands on it.
            if allocate(Some(TRAMPOLINE), 1, MemoryType::LOADER_DATA).is_none() {
                return Err(
                    "the page at 0x8000, from which the kernel starts the other CPUs, is not free",
                );
            }
            // Each page once, though segments share them; as code, which firmware that keeps data from executing lets run, since the kernel's entry runs under its page tables.
            for pages in image.pages(PAGE_SIZE as u64) {
                let count = ((pages.end - pages.start) / PAGE_SIZE as u64) as usize;
                if allocate(Some(pages.start), count, MemoryType::LOADER_CODE).is_none() {
                    uefi::println!(
                        "base-kernel-boot: the memory at {:#x}, {count} pages, for the kernel is not free",
                        pages.start
                    );
                    return Err("the memory the kernel's segments are linked at is not free");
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
            Ok(image.entry)
        }

        /// The firmware's clock, which the kernel need not be told, as it reads the machine's own.
        pub fn wall_clock() -> Option<WallClock> {
            None
        }

        /// Start the kernel at `entry`, with the start information at `start_info`.
        ///
        /// # Safety
        /// Boot services have exited, and `entry` is the loaded kernel's.
        pub unsafe fn enter(entry: u64, start_info: u64, _start_info_size: usize) -> ! {
            // SAFETY: The kernel's entry, which expects the start information in `rdi`, interrupts off, and returns never.
            unsafe {
                core::arch::asm!(
                    "cli",
                    "jmp {entry}",
                    entry = in(reg) entry,
                    in("rdi") start_info,
                    options(noreturn)
                )
            }
        }
    }

    #[cfg(target_arch = "aarch64")]
    mod arch {
        use super::{MemoryType, PAGE_SIZE, allocate};
        use base_kernel_boot::arm64_image::{self, ALIGNMENT};
        use base_kernel_boot::start_info::{self, WallClock};
        use core::sync::atomic::{AtomicU64, Ordering};

        /// The highest address of what the loader allocates: below 512 GiB, which the kernel's boot tables map (`arch::aarch64::boot`).
        pub const HIGHEST: u64 = (1 << 39) - 1;

        /// Where the image was placed and how many bytes it takes, which `enter` cleans to memory.
        static IMAGE: AtomicU64 = AtomicU64::new(0);
        static IMAGE_SIZE: AtomicU64 = AtomicU64::new(0);

        /// Refuse a CPU without the atomics the kernel is built for; place the image at a 2 MiB boundary, past its header's offset, its zero-initialized data zeroed; returns its first byte, its entry.
        pub fn load(kernel: &[u8]) -> Result<u64, &'static str> {
            // The kernel is built for these (`.cargo/config.toml`), and its boot code stops without them, with no console yet to say why.
            let (isa0, isa1): (u64, u64);
            // SAFETY: Reads of the instruction set's ID registers, which EL1 and EL2 may read.
            unsafe {
                core::arch::asm!("mrs {}, id_aa64isar0_el1", out(reg) isa0, options(nomem, nostack, preserves_flags));
                core::arch::asm!("mrs {}, id_aa64isar1_el1", out(reg) isa1, options(nomem, nostack, preserves_flags));
            }
            if (isa0 >> 20) & 0xF < 2 {
                return Err(
                    "the CPU lacks the Large System Extensions' atomics (ARMv8.1), which the kernel is built for",
                );
            }
            if (isa1 >> 20) & 0xF == 0 {
                return Err(
                    "the CPU lacks RCpc load-acquire (ARMv8.3's LRCPC), which the kernel is built for",
                );
            }
            let image = arm64_image::parse(kernel)?;
            let span = image.offset + image.size;
            // Room to align it in, as UEFI allocates at page boundaries alone.
            let pages = (span + ALIGNMENT).div_ceil(PAGE_SIZE as u64) as usize;
            let block = allocate(None, pages, MemoryType::LOADER_CODE)
                .ok_or("cannot allocate memory below 512 GiB for the kernel")?;
            let address = (block.as_ptr() as u64).next_multiple_of(ALIGNMENT) + image.offset;
            // SAFETY: Within the block, which has room for the image past its alignment.
            unsafe {
                let destination = address as *mut u8;
                core::ptr::copy_nonoverlapping(kernel.as_ptr(), destination, kernel.len());
                core::ptr::write_bytes(
                    destination.add(kernel.len()),
                    0,
                    image.size as usize - kernel.len(),
                );
            }
            IMAGE.store(address, Ordering::Relaxed);
            IMAGE_SIZE.store(image.size, Ordering::Relaxed);
            Ok(address)
        }

        /// The firmware's clock, as UEFI's runtime services read it, and the generic timer's virtual counter just after, by which the kernel keeps time: the kernel's wall clock, as ACPI describes no clock it reads.
        pub fn wall_clock() -> Option<WallClock> {
            let time = uefi::runtime::get_time().ok()?;
            let counter: u64;
            // SAFETY: Reading the counter has no side effects; the barrier keeps it from being read before the clock.
            unsafe {
                core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) counter, options(nomem, nostack, preserves_flags))
            };
            let seconds = start_info::unix_seconds(
                time.year(),
                time.month(),
                time.day(),
                time.hour(),
                time.minute(),
                time.second(),
                time.time_zone().unwrap_or(2047),
            )?;
            Some(WallClock {
                seconds,
                nanoseconds: u64::from(time.nanosecond()),
                counter,
            })
        }

        /// Start the kernel at `entry`, with the start information at `start_info`, `start_info_size` bytes, as Linux's boot protocol starts an Image: interrupts masked, the image and the start information cleaned to the point of coherency, which the kernel reads with its MMU off, the instruction cache invalidated, and the MMU and caches turned off at the exception level the firmware runs at.
        ///
        /// # Safety
        /// Boot services have exited, and `entry` is the loaded kernel's.
        pub unsafe fn enter(entry: u64, start_info: u64, start_info_size: usize) -> ! {
            let image = IMAGE.load(Ordering::Relaxed);
            let image_size = IMAGE_SIZE.load(Ordering::Relaxed);
            // Scratch registers x9 to x12: the cache's line, its mask, an address, and a range's end.
            // SAFETY: The ranges are the image's and the start information's, which UEFI maps at their own addresses; the code from `2:` on, which runs with the MMU off, is cleaned too, so that it is fetched as written; then the kernel's entry, which returns never.
            unsafe {
                core::arch::asm!(
                    "msr daifset, #0xf",
                    // The data cache's smallest line, from CTR_EL0.DminLine.
                    "mrs x9, ctr_el0",
                    "ubfx x9, x9, #16, #4",
                    "mov x11, #4",
                    "lsl x9, x11, x9",
                    "sub x10, x9, #1",
                    "bic x11, x4, x10",
                    "add x12, x4, x5",
                    "1:",
                    "dc cvac, x11",
                    "add x11, x11, x9",
                    "cmp x11, x12",
                    "b.lo 1b",
                    "bic x11, x0, x10",
                    "add x12, x0, x6",
                    "3:",
                    "dc cvac, x11",
                    "add x11, x11, x9",
                    "cmp x11, x12",
                    "b.lo 3b",
                    "adr x11, 2f",
                    "bic x11, x11, x10",
                    "adr x12, 5f",
                    "4:",
                    "dc cvac, x11",
                    "add x11, x11, x9",
                    "cmp x11, x12",
                    "b.lo 4b",
                    "dsb sy",
                    "ic iallu",
                    "dsb sy",
                    "isb",
                    "2:",
                    // The MMU, data cache and instruction cache off (SCTLR's M, C and I), at EL2 or EL1, whichever the firmware ran at.
                    "mrs x11, CurrentEL",
                    "cmp x11, #(2 << 2)",
                    "b.ne 6f",
                    "mrs x11, sctlr_el2",
                    "bic x11, x11, #1",
                    "bic x11, x11, #(1 << 2)",
                    "bic x11, x11, #(1 << 12)",
                    "msr sctlr_el2, x11",
                    "b 7f",
                    "6:",
                    "mrs x11, sctlr_el1",
                    "bic x11, x11, #1",
                    "bic x11, x11, #(1 << 2)",
                    "bic x11, x11, #(1 << 12)",
                    "msr sctlr_el1, x11",
                    "7:",
                    "isb",
                    "ic iallu",
                    "dsb sy",
                    "isb",
                    "mov x1, xzr",
                    "mov x2, xzr",
                    "mov x3, xzr",
                    "br x7",
                    "5:",
                    in("x4") image,
                    in("x5") image_size,
                    in("x6") start_info_size,
                    in("x7") entry,
                    in("x0") start_info,
                    options(noreturn)
                )
            }
        }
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
        let entry = match arch::load(&kernel) {
            Ok(entry) => entry,
            Err(message) => return fail(message),
        };
        // At a multiple of its size, the extra pages taken to align it, so that it lies within one 2 MiB block, and one gigabyte, which the aarch64 kernel's boot tables map as normal memory by its first byte.
        let Some(block) = allocate(None, 2 * START_INFO_PAGES - 1, START_INFO_TYPE) else {
            return fail("cannot allocate memory for the start information");
        };
        let base = (block.as_ptr() as u64).next_multiple_of((START_INFO_PAGES * PAGE_SIZE) as u64);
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
        // The firmware's clock, where the kernel needs telling: read last before boot services exit, so that little passes between it and the kernel.
        let wall_clock = arch::wall_clock();
        if let Some(clock) = wall_clock {
            // SAFETY: Within the block, where the layout puts the module's entry, its bytes and its name.
            unsafe {
                (layout.module as *mut start_info::Module).write(layout.wall_clock_module());
                (layout.wall_clock as *mut start_info::WallClock).write(clock);
                core::ptr::copy_nonoverlapping(
                    start_info::WALL_CLOCK.as_ptr(),
                    layout.module_name as *mut u8,
                    start_info::WALL_CLOCK.len(),
                );
            }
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
            entry,
            if command_line.is_empty() {
                String::new()
            } else {
                alloc::format!(", with {command_line:?}")
            }
        );
        drop((kernel, file_system));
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
                    descriptor.att.bits(),
                )
            }),
            regions,
        );
        // SAFETY: The block's start, which the layout fits; then the kernel, loaded above, as boot services have exited.
        unsafe {
            (layout.start_info as *mut start_info::StartInfo).write(layout.start_info(
                count,
                rsdp,
                wall_clock.is_some(),
            ));
            arch::enter(entry, layout.start_info, START_INFO_PAGES * PAGE_SIZE)
        }
    }
}

/// On the host, where it is built with the workspace: say what it is.
#[cfg(not(target_os = "uefi"))]
fn main() -> std::process::ExitCode {
    eprintln!(
        "base-kernel-boot is a UEFI program: build it with --target x86_64-unknown-uefi or aarch64-unknown-uefi"
    );
    std::process::ExitCode::from(2)
}
