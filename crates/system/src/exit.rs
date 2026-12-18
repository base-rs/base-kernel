// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Stopping the virtual machine.
//!
//! QEMU's `isa-debug-exit` device (`-device isa-debug-exit,iobase=0xf4,iosize=0x04`) ends QEMU with exit code `(value << 1) | 1` when a value is written to its port. The kernel writes the status plus one, so a program's status `s` becomes QEMU's `2s + 3`, and QEMU's own failure status, 1, cannot be mistaken for a program's success. QEMU's exit code is 8 bits, so statuses above 126 cannot be reported. Without the device, the machine enters ACPI soft-off (`power::off`), which reports no status, or else the CPU halts. So the status is also printed on the console first, `base-kernel: exit status N`, for virtual machine monitors without the device, as Cloud Hypervisor and Firecracker, and the clouds' serial logs. Where soft-off does not stop the machine, as on Firecracker, whose ACPI has no power management, the keyboard controller's reset does: Firecracker stops on it, as it does when Linux reboots, and a machine that restarts instead, without soft-off, at least does not hang.

use crate::arch::{halt, outb, outl};
use crate::{console, power};

const DEBUG_EXIT_PORT: u16 = 0xF4;
const I8042_COMMAND: u16 = 0x64;
const I8042_RESET: u8 = 0xFE;

/// The status reported for a CPU exception.
pub const FAULT_STATUS: i32 = 70;

/// The status reported by `abort`.
pub const ABORT_STATUS: i32 = 71;

pub fn exit(status: i32) -> ! {
    console::print_regardless(format_args!("base-kernel: exit status {status}\n"));
    outl(DEBUG_EXIT_PORT, (status as u32).wrapping_add(1));
    power::off();
    // The i8042's pulse of the reset line.
    outb(I8042_COMMAND, I8042_RESET);
    loop {
        halt();
    }
}
