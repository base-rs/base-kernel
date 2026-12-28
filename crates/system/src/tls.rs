// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Thread-local storage for the standard library's thread-locals (static executable, initial-exec model).
//!
//! On x86_64 (variant II), a thread's TLS block lies immediately below its thread pointer, which the FS base holds, and the thread pointer addresses a control block whose first word points to itself. On aarch64 (variant I), the thread pointer, `TPIDR_EL0`, addresses a control block of 16 bytes, and the TLS block follows it, at the next multiple of its alignment. Either way, the block starts as a copy of the image's TLS template: its initialized data, then zeros.

use crate::memory;
use crate::padded::LINE;
use core::alloc::Layout;
use core::ptr;

#[cfg(target_arch = "x86_64")]
const PT_TLS: u32 = 7;

#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct ElfHeader {
    ident: [u8; 16],
    kind: u16,
    machine: u16,
    version: u32,
    entry: u64,
    program_headers: u64,
    section_headers: u64,
    flags: u32,
    header_size: u16,
    program_header_size: u16,
    program_header_count: u16,
}

#[cfg(target_arch = "x86_64")]
#[repr(C)]
struct ProgramHeader {
    kind: u32,
    flags: u32,
    offset: u64,
    address: u64,
    physical_address: u64,
    file_size: u64,
    memory_size: u64,
    align: u64,
}

#[derive(Clone, Copy)]
struct Template {
    address: u64,
    file_size: usize,
    memory_size: usize,
    align: usize,
}

static TEMPLATE: crate::BootCell<Option<Template>> = crate::BootCell::new(None);

/// Find the image's TLS template in its program headers.
///
/// # Safety
/// Call once, on the boot CPU, before any thread's TLS is created.
#[cfg(target_arch = "x86_64")]
pub unsafe fn init() {
    unsafe extern "C" {
        static __ehdr_start: ElfHeader;
    }
    // SAFETY: The linker places the ELF header and program headers in the loaded image.
    unsafe {
        let header = &__ehdr_start;
        let base = (&raw const __ehdr_start) as u64;
        let headers = core::slice::from_raw_parts(
            (base + header.program_headers) as *const ProgramHeader,
            usize::from(header.program_header_count),
        );
        *TEMPLATE.get() = headers
            .iter()
            .find(|header| header.kind == PT_TLS)
            .map(|header| Template {
                address: header.address,
                file_size: header.file_size as usize,
                memory_size: header.memory_size as usize,
                align: (header.align as usize).max(1),
            });
    }
}

/// Find the image's TLS template where its linker script says (`arch/aarch64/link.ld`), as the Image holds no program headers.
///
/// # Safety
/// As for x86_64's.
#[cfg(target_arch = "aarch64")]
pub unsafe fn init() {
    unsafe extern "C" {
        static __tdata_start: u8;
        static __tdata_end: u8;
        static __tbss_end: u8;
        static __tls_alignment: u64;
    }
    // SAFETY: The linker script defines the symbols, and writes the alignment.
    unsafe {
        let start = (&raw const __tdata_start) as u64;
        let file_size = (&raw const __tdata_end) as usize - start as usize;
        let memory_size = (&raw const __tbss_end) as usize - start as usize;
        *TEMPLATE.get() = (memory_size > 0).then(|| Template {
            address: start,
            file_size,
            memory_size,
            align: (__tls_alignment as usize).max(1),
        });
    }
}

/// A thread's TLS block and control block, in an allocation aligned to `padded::LINE` and a multiple of it in size: its thread writes it at every turn of a scheduler, such as base-scheduler's borrows of its worker's context, so that its lines hold no other allocation, such as another thread's `Thread`, which other CPUs write to wake it; the allocator's tag for it, in the line after, is written only when a neighbor is freed.
pub struct ThreadLocals {
    allocation: *mut u8,
    layout: Layout,
    thread_pointer: u64,
}

impl ThreadLocals {
    /// Allocate a thread's TLS from the template.
    #[cfg(target_arch = "x86_64")]
    pub fn new() -> Option<Self> {
        // SAFETY: `init` ran before any thread starts.
        let template = unsafe { *TEMPLATE.get() }.unwrap_or(Template {
            address: 0,
            file_size: 0,
            memory_size: 0,
            align: 1,
        });
        // The linker addresses thread-locals at the thread pointer minus the template's size rounded up to the template's own alignment, so the block must lie exactly there.
        let block_size = template.memory_size.next_multiple_of(template.align);
        // The control block holds the self pointer; a second word is reserved. The thread pointer is also kept 16-byte aligned.
        let layout = Layout::from_size_align(
            (block_size.next_multiple_of(16) + 16).next_multiple_of(LINE),
            template.align.max(LINE),
        )
        .ok()?;
        let allocation = memory::allocate(layout);
        if allocation.is_null() {
            return None;
        }
        // SAFETY: The allocation holds the block and the control block; the template is in the image.
        unsafe {
            let block = allocation.add(block_size.next_multiple_of(16) - block_size);
            // Not from a null address, even for none, which the copy does not allow.
            if template.file_size > 0 {
                ptr::copy_nonoverlapping(template.address as *const u8, block, template.file_size);
            }
            ptr::write_bytes(
                block.add(template.file_size),
                0,
                block_size - template.file_size,
            );
            let thread_pointer = block.add(block_size);
            thread_pointer.cast::<u64>().write(thread_pointer as u64);
            thread_pointer.cast::<u64>().add(1).write(0);
            Some(Self {
                allocation,
                layout,
                thread_pointer: thread_pointer as u64,
            })
        }
    }

    /// Allocate a thread's TLS from the template: the control block, 16 bytes, at the thread pointer, then the block, at the next multiple of the template's alignment, where the linker addresses thread-locals from the thread pointer.
    #[cfg(target_arch = "aarch64")]
    pub fn new() -> Option<Self> {
        // SAFETY: `init` ran before any thread starts.
        let template = unsafe { *TEMPLATE.get() }.unwrap_or(Template {
            address: 0,
            file_size: 0,
            memory_size: 0,
            align: 1,
        });
        let offset = 16usize.next_multiple_of(template.align);
        let layout = Layout::from_size_align(
            (offset + template.memory_size).next_multiple_of(LINE),
            template.align.max(LINE),
        )
        .ok()?;
        let allocation = memory::allocate(layout);
        if allocation.is_null() {
            return None;
        }
        // SAFETY: The allocation holds the control block and the block; the template is in the image.
        unsafe {
            ptr::write_bytes(allocation, 0, offset);
            let block = allocation.add(offset);
            // Not from a null address, even for none, which the copy does not allow.
            if template.file_size > 0 {
                ptr::copy_nonoverlapping(template.address as *const u8, block, template.file_size);
            }
            ptr::write_bytes(
                block.add(template.file_size),
                0,
                template.memory_size - template.file_size,
            );
        }
        Some(Self {
            allocation,
            layout,
            thread_pointer: allocation as u64,
        })
    }

    /// Make these the running thread's thread-locals.
    ///
    /// # Safety
    /// They must outlive the thread's use of them.
    pub unsafe fn activate(&self) {
        // SAFETY: Upheld by the caller.
        unsafe { crate::arch::set_thread_pointer(self.thread_pointer) };
    }
}

impl Drop for ThreadLocals {
    fn drop(&mut self) {
        // SAFETY: Allocated in `new` with this layout.
        unsafe { memory::deallocate(self.allocation, self.layout) };
    }
}
