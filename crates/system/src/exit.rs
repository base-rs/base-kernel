// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! Stopping the virtual machine.
//!
//! QEMU's `isa-debug-exit` device (`-device isa-debug-exit,iobase=0xf4,iosize=0x04`) ends QEMU with exit code `(value << 1) | 1` when a value is written to its port. The kernel writes the status plus one, so a program's status `s` becomes QEMU's `2s + 3`, and QEMU's own failure status, 1, cannot be mistaken for a program's success. QEMU's exit code is 8 bits, so statuses above 126 cannot be reported. Without the device, the machine enters ACPI soft-off (`power::off`), which reports no status, or else the CPU halts. So the status is also printed on the console first, `base-kernel: exit status N`, for virtual machine monitors without the device, as Cloud Hypervisor and Firecracker, and the clouds' serial logs. Where soft-off does not stop the machine within 100 ms, as on Firecracker, whose ACPI has no power management, the kernel says so and resets it through the keyboard controller: Firecracker stops on that, as it does when Linux reboots, and QEMU with `-no-reboot`. A machine that restarts instead, with neither soft-off nor such a monitor, boots the program again, after a fault or a panic too, rather than halting for good: for a service, as a supervisor would restart it.

use crate::arch::{halt, power_off, report_exit, reset};
use crate::{console, time};
use core::sync::atomic::{AtomicBool, Ordering};

/// How long soft-off has to stop the machine before the reset, and the most spins spent waiting.
const SOFT_OFF_WAIT: u64 = 100_000_000;
const SOFT_OFF_SPINS: u32 = 100_000_000;

/// Whether a thread has begun to exit; and whether its status has been reported.
static EXITING: AtomicBool = AtomicBool::new(false);
static REPORTED: AtomicBool = AtomicBool::new(false);

/// Wait until `done`, or `wait` nanoseconds have passed, bounded in spins too, since an exit before the clock is calibrated finds no time passing, and then waits the spins out, a few seconds.
fn wait_until(wait: u64, done: impl Fn() -> bool) {
    let deadline = time::monotonic_nanoseconds().saturating_add(wait);
    for _ in 0..SOFT_OFF_SPINS {
        if done() || time::monotonic_nanoseconds() >= deadline {
            return;
        }
        core::hint::spin_loop();
    }
}

/// The status reported for a CPU exception.
pub const FAULT_STATUS: i32 = 70;

/// The status reported by `abort`.
pub const ABORT_STATUS: i32 = 71;

pub fn exit(status: i32) -> ! {
    // The first exit's status stands: another thread may exit, panic or fault while this one reports, or waits for soft-off. Later ones wait for the report, so as not to stop the machine before it, and then stop the machine, a while later at most, so that a fault within the first exit still does.
    if EXITING.swap(true, Ordering::AcqRel) {
        // Twice as long as the reporter may wait for the console, so as to outlast it.
        wait_until(2 * SOFT_OFF_WAIT, || REPORTED.load(Ordering::Acquire));
    } else {
        // What the heap's caches did, for tuning them, before the status, which ends the output.
        #[cfg(feature = "heap-statistics")]
        crate::memory::cache::statistics::print();
        console::print_regardless(format_args!("base-kernel: exit status {status}\n"));
        report_exit(status);
        REPORTED.store(true, Ordering::Release);
    }
    power_off();
    // Entering soft-off need not take effect at once: give it a while.
    wait_until(SOFT_OFF_WAIT, || false);
    // Said, so that a restart in a serial log is explained, and so that `test.sh` can tell soft-off from the reset that follows it.
    console::print_regardless(format_args!(
        "base-kernel: soft-off did not stop the machine; resetting it\n"
    ));
    reset();
    loop {
        halt();
    }
}
