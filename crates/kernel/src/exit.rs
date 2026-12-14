//! Stopping the virtual machine.
//!
//! QEMU's `isa-debug-exit` device (`-device isa-debug-exit,iobase=0xf4,iosize=0x04`) ends QEMU with exit code `(value << 1) | 1` when a value is written to its port, so a program's status `s` becomes QEMU's `2s + 1`. Without the device, the CPU halts.

use crate::arch::{halt, outl};

const DEBUG_EXIT_PORT: u16 = 0xF4;

/// The status reported for a CPU exception.
pub const FAULT_STATUS: i32 = 70;

/// The status reported by `abort`.
pub const ABORT_STATUS: i32 = 71;

pub fn exit(status: i32) -> ! {
    outl(DEBUG_EXIT_PORT, status as u32);
    loop {
        halt();
    }
}
