// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A CPU's idle state, by which a CPU that gives it work knows whether to interrupt it.
//!
//! Its idle loop, finding nothing to run under its ready queue's lock, says how it will wait ([`announce`]) before it releases the lock; a CPU that makes a thread ready there, under the same lock, then sees whether the loop is halting ([`needs_interrupt`]), and if so interrupts it once the lock is released. The CPU runs with interrupts masked until it halts, and an interrupt sent meanwhile stays pending and ends the halt at once (x86's `sti; hlt`, aarch64's `wfi`), so that it runs the thread. A polling CPU, or one waiting in MWAIT, sees the write to its count of threads made ready instead, which the kernel keeps beside this state; the loop stores `BUSY` again, outside the lock, once it is done waiting.

use crate::AtomicState;
use crate::sync::Ordering;

/// Running a thread or the idle loop.
pub const BUSY: u8 = 0;
/// Polling for work, for a while at most.
pub const POLLING: u8 = 1;
/// Halted, until an interrupt.
pub const HALTED: u8 = 2;
/// Waiting in MWAIT, which a write to the count of threads made ready ends, as it ends a poll.
pub const WAITING: u8 = 3;

/// Say how the idle loop, finding nothing to run, will wait, under its ready queue's lock: polling, if it did not poll last time (`polled`); or else halting, or waiting in MWAIT, if it uses it (`mwait`).
#[inline(always)]
pub fn announce(idle: &impl AtomicState, polled: bool, mwait: bool) {
    idle.store(
        match (polled, mwait) {
            (false, _) => POLLING,
            (true, false) => HALTED,
            (true, true) => WAITING,
        },
        Ordering::SeqCst,
    );
}

/// Whether a thread made ready on the CPU, under its ready queue's lock, needs an interrupt to wake it: only if it is halting.
#[inline(always)]
pub fn needs_interrupt(idle: &impl AtomicState) -> bool {
    idle.load(Ordering::SeqCst) == HALTED
}

#[cfg(all(test, loom))]
mod loom;
#[cfg(all(test, not(loom)))]
mod tests;
