// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! PSCI, the Power State Coordination Interface (Arm DEN 0022): the hypervisor's, or firmware's, calls to start CPUs and to turn the machine off or reset it, through `hvc` or `smc`, as the device tree's `/psci` node says (`method`).

use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering};

const CPU_ON: u64 = 0xC400_0003;
const SYSTEM_OFF: u64 = 0x8400_0008;
const SYSTEM_RESET: u64 = 0x8400_0009;

/// Whether PSCI is called through `smc`, rather than `hvc`, which KVM and QEMU's `virt` machine take.
static SECURE_MONITOR: AtomicBool = AtomicBool::new(false);

/// Call PSCI through `smc`, rather than `hvc`, as the device tree says for firmware at EL3.
pub fn use_secure_monitor(secure_monitor: bool) {
    SECURE_MONITOR.store(secure_monitor, Ordering::Relaxed);
}

/// Call PSCI's `function` with up to three arguments, returning its result: 0 for success, negative for an error.
fn call(function: u64, first: u64, second: u64, third: u64) -> i64 {
    let result: u64;
    if SECURE_MONITOR.load(Ordering::Relaxed) {
        // SAFETY: A PSCI call, which may change x0 to x17, as SMCCC 1.0 lets it, and returns, but for the calls that stop the machine.
        unsafe {
            asm!("smc #0", inout("x0") function => result, inout("x1") first => _, inout("x2") second => _, inout("x3") third => _, out("x4") _, out("x5") _, out("x6") _, out("x7") _, out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _, out("x13") _, out("x14") _, out("x15") _, out("x16") _, out("x17") _, options(nostack))
        };
    } else {
        // SAFETY: As above, through the hypervisor.
        unsafe {
            asm!("hvc #0", inout("x0") function => result, inout("x1") first => _, inout("x2") second => _, inout("x3") third => _, out("x4") _, out("x5") _, out("x6") _, out("x7") _, out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _, out("x13") _, out("x14") _, out("x15") _, out("x16") _, out("x17") _, options(nostack))
        };
    }
    result as i64
}

/// Start the CPU of `mpidr` at the physical address `entry`, with the MMU off and `x0` holding `context`. Returns PSCI's result: 0 if it is starting.
pub fn cpu_on(mpidr: u64, entry: u64, context: u64) -> i64 {
    call(CPU_ON, mpidr, entry, context)
}

/// Turn the machine off; returns only if the call failed.
pub fn system_off() {
    call(SYSTEM_OFF, 0, 0, 0);
}

/// Reset the machine; returns only if the call failed.
pub fn system_reset() {
    call(SYSTEM_RESET, 0, 0, 0);
}
