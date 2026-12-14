//! The base-kernel kernel: boot, memory, threads, time and devices, compiled into the application for `x86_64-unknown-hermit`.
//!
//! The image boots through PVH (`arch::x86_64::boot`), builds the identity map and heap, sets up the main thread's thread-locals, and enters the standard library, which runs `main`. The standard library reaches the kernel through the functions in `abi`. See `context/architecture.md`.

#![no_std]

pub mod abi;
#[path = "arch/x86_64/mod.rs"]
pub mod arch;
pub mod boot_info;
pub mod console;
pub mod exit;
pub mod memory;
pub mod time;
pub mod tls;

/// Data written on the boot CPU before other CPUs start, or written by the hypervisor, and read through raw pointers.
pub(crate) struct BootCell<T>(core::cell::UnsafeCell<T>);

// SAFETY: Each use documents why its accesses do not race: boot-time initialization on one CPU, or hypervisor updates read through version checks.
unsafe impl<T> Sync for BootCell<T> {}

impl<T> BootCell<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(core::cell::UnsafeCell::new(value))
    }

    pub(crate) const fn get(&self) -> *mut T {
        self.0.get()
    }
}

use core::alloc::Layout;
use core::ffi::c_char;

unsafe extern "C" {
    /// The standard library's entry: it initializes the environment, runs `main`, and exits.
    fn runtime_entry(argc: i32, argv: *const *const c_char, env: *const *const c_char) -> !;
}

/// Stop with a message, for failures before the standard library runs.
fn fail(message: &str) -> ! {
    kprintln!("base-kernel: {message}");
    exit::exit(exit::ABORT_STATUS)
}

/// Copy `words` into NUL-terminated strings and a null-terminated array of pointers to them, on the heap.
fn c_strings<'a>(words: impl Iterator<Item = &'a [u8]> + Clone) -> *const *const c_char {
    let count = words.clone().count();
    let array =
        memory::allocate(Layout::array::<*const c_char>(count + 1).expect("argument array"))
            .cast::<*const c_char>();
    if array.is_null() {
        fail("out of memory for the arguments");
    }
    for (index, word) in words.enumerate() {
        let string = memory::allocate(Layout::array::<u8>(word.len() + 1).expect("argument"));
        if string.is_null() {
            fail("out of memory for the arguments");
        }
        // SAFETY: Both allocations are large enough for what is written.
        unsafe {
            core::ptr::copy_nonoverlapping(word.as_ptr(), string, word.len());
            string.add(word.len()).write(0);
            array.add(index).write(string.cast());
        }
    }
    // SAFETY: The array has room for the terminating null.
    unsafe { array.add(count).write(core::ptr::null()) };
    array
}

/// Called by the boot code in 64-bit mode, on the boot stack, with the physical address of the PVH start information.
#[unsafe(no_mangle)]
extern "C" fn kernel_main(start_info: usize) -> ! {
    console::init();
    kprintln!("base-kernel: booting");
    arch::exceptions::init();
    // SAFETY: The boot code passed the PVH start information.
    let info = unsafe { boot_info::read(start_info) }.unwrap_or_else(|message| fail(message));
    // SAFETY: Only the boot CPU runs, and nothing has used memory, the clock or thread-locals yet.
    unsafe {
        memory::init(&info).unwrap_or_else(|message| fail(message));
        time::init().unwrap_or_else(|message| fail(message));
        tls::init();
    }

    // Kernel parameters come before `--`, and the program's arguments after it. `env=KEY=VALUE` sets an environment variable.
    let command_line = info.command_line;
    let split = command_line
        .windows(2)
        .position(|window| window == b"--")
        .unwrap_or(command_line.len());
    let words = |bytes: &'static [u8]| {
        bytes
            .split(u8::is_ascii_whitespace)
            .filter(|word| !word.is_empty())
    };
    let parameters = words(&command_line[..split]);
    let arguments = words(command_line.get(split + 2..).unwrap_or(&[]));
    let program: &'static [u8] = b"base-kernel";
    let argv = c_strings(core::iter::once(program).chain(arguments.clone()));
    let env = c_strings(parameters.filter_map(|word| word.strip_prefix(b"env=")));
    let argc = 1 + arguments.count() as i32;

    let Some(main_thread) = tls::ThreadLocals::new() else {
        fail("out of memory for the main thread's thread-locals");
    };
    // SAFETY: The main thread's thread-locals live for the rest of the run.
    unsafe { main_thread.activate() };
    core::mem::forget(main_thread);

    // SAFETY: The standard library's entry runs `main` and never returns.
    unsafe { runtime_entry(argc, argv, env) }
}
