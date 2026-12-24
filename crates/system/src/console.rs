// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The serial console (`arch::serial`: COM1's 16550 on x86_64; the PL011, or 16550, the device tree names on aarch64): kernel messages, and the standard library's standard output and error; and, received, Ctrl-C, which raises `SIGINT`. Other input is discarded.
//!
//! Writers take turns, but a CPU that already holds the console, as one that faults, panics or is interrupted while writing, writes at once rather than wait on itself, so that its last words, and the exit after them, are not lost.

use crate::arch::serial::{this_cpu, write_byte};
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicU64, Ordering};
use spin::{Mutex, MutexGuard};

pub use crate::arch::serial::{enable_input, init};

static LOCK: Mutex<()> = Mutex::new(());

/// Which CPU holds `LOCK` (`arch::serial::this_cpu`), nonzero even before the CPU table is set up; or 0.
static OWNER: AtomicU64 = AtomicU64::new(0);

/// The console, held for a write; or, when this CPU held it already, not.
struct Held(Option<MutexGuard<'static, ()>>);

impl Drop for Held {
    fn drop(&mut self) {
        // Before the guard, a field, unlocks.
        if self.0.is_some() {
            OWNER.store(0, Ordering::Release);
        }
    }
}

/// Hold the console for a write, waiting for other CPUs, or, unless `patient`, for a while and then going ahead regardless. A CPU that holds it already, as one that faulted, panicked or was interrupted while writing, goes ahead at once, rather than wait on itself for ever.
fn hold(patient: bool) -> Held {
    let cpu = this_cpu();
    if OWNER.load(Ordering::Acquire) == cpu {
        return Held(None);
    }
    let guard = if patient {
        Some(LOCK.lock())
    } else {
        (0..REGARDLESS_TRIES).find_map(|_| {
            let guard = LOCK.try_lock();
            if guard.is_none() {
                core::hint::spin_loop();
            }
            guard
        })
    };
    if guard.is_some() {
        OWNER.store(cpu, Ordering::Release);
    }
    Held(guard)
}

/// Write bytes without interleaving with other writers.
pub fn write(bytes: &[u8]) {
    let _held = hold(true);
    for &byte in bytes {
        write_byte(byte);
    }
}

struct Console;

impl Write for Console {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for &byte in text.as_bytes() {
            write_byte(byte);
        }
        Ok(())
    }
}

pub fn print_fmt(arguments: fmt::Arguments<'_>) {
    let _held = hold(true);
    let _ = Console.write_fmt(arguments);
}

/// How many times `print_regardless` tries for the console before writing without it.
const REGARDLESS_TRIES: u32 = 1_000_000;

/// Print, waiting a while for other CPUs' writers, and then writing regardless: for the last words of a machine that stops, which a writer stuck on another CPU must not hold back. Without allocating.
pub fn print_regardless(arguments: fmt::Arguments<'_>) {
    let _held = hold(false);
    let _ = Console.write_fmt(arguments);
}

/// Print a kernel message to the console.
#[macro_export]
macro_rules! kprintln {
    ($($argument:tt)*) => {
        $crate::console::print_fmt(format_args!("{}\n", format_args!($($argument)*)))
    };
}
