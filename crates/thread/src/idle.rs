// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A CPU's idle state, by which a CPU that gives it work knows whether to interrupt it.
//!
//! Its idle loop, finding nothing to run under its ready queue's lock, says how it will wait ([`announce`]) before it releases the lock; a CPU that makes a thread ready there, under the same lock, then sees whether the loop is halting ([`needs_interrupt`]), and if so interrupts it once the lock is released. The CPU runs with interrupts masked until it halts, and an interrupt sent meanwhile stays pending and ends the halt at once (x86's `sti; hlt`, aarch64's `wfi`), so that it runs the thread. A polling CPU, or one waiting in MWAIT, sees the write to its count of threads made ready instead, which the kernel keeps beside this state; the loop stores `BUSY` again, outside the lock, once it is done waiting.
//!
//! Another CPU may ask the loop for something without the lock, as one that found the heap exhausted asks for the loop's CPU's free blocks: it flags the request ([`ask`]), writes the count, and interrupts the CPU if it is halting ([`needs_interrupt`]); the loop, about to halt or wait, having said so, looks at the flag ([`asked_before_halting`]).

use crate::AtomicState;
#[cfg(loom)]
use crate::sync::fence;
use crate::sync::{AtomicBool, Ordering};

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

/// Flag a request in `asked`, for a CPU's idle loop, which it sees as it next passes, or, about to halt or wait, as `asked_before_halting` says; then write the CPU's count of threads made ready, so that a poll, or a wait in MWAIT, ends, and see whether it needs an interrupt (`needs_interrupt`).
///
/// The store is sequentially consistent, as the loop's store of its idle state (`announce`), its load of the flag after it (`asked_before_halting`), and this CPU's load of that state (`needs_interrupt`) are: the four are then in one order, in which, if the loop's load comes before this store, so does its store before this CPU's load, which then sees it halting. So the loop sees the request before it halts, or is interrupted, or both. Were either load weaker, it could see a value before the other CPU's store, as aarch64's relaxed loads pass the releasing store before them, and x86's every load passes a plain store, and the request would be lost until another interrupt.
///
/// Loom's model (`loom`) checks the protocol's shape: where each of the four sits, and that the loop's load of the flag at the top of each pass may be relaxed. It treats sequentially consistent loads and stores as acquiring and releasing only, so a sequentially consistent fence after this store and before that load, under `cfg(loom)` alone, stands in for their order; with the fences, the model passes with the four relaxed, or acquiring and releasing, too, so it does not show that they need be sequentially consistent. The kernel's correctness rests on the four being so, in one total order, which forbids both loads missing the other's store, as a store buffer would let them, and on the instructions they compile to: aarch64's `ldar` is not reordered before an earlier `stlr`, and x86's sequentially consistent stores are `xchg`, a full barrier. The kernel's disassembly shows it: on aarch64, the halting path's `ldarb` of `heap_cache_reclaimed` follows the announcing `stlrb` of the idle state, and the asker's `ldarb` of the idle state follows its `stlrb` of the flag; on x86, both stores are `xchg`.
#[inline(always)]
pub fn ask(asked: &AtomicBool) {
    asked.store(true, Ordering::SeqCst);
    #[cfg(loom)]
    fence(Ordering::SeqCst);
}

/// Whether a CPU's idle loop, about to halt or wait, having said so (`announce`), was asked for something (`ask`), its flag in `asked` set: sequentially consistent, so that it sees the request, or the CPU asking sees it halting, as `ask` says.
///
/// Before then, as the loop passes, a relaxed load sees a request: one made before a poll or a wait in MWAIT that the request's write of the count ended, and so before the loop's acquiring load of the count that saw the write, is seen by the next pass.
#[inline(always)]
pub fn asked_before_halting(asked: &AtomicBool) -> bool {
    #[cfg(loom)]
    fence(Ordering::SeqCst);
    asked.load(Ordering::SeqCst)
}

#[cfg(all(test, loom))]
mod loom;
#[cfg(all(test, not(loom)))]
mod tests;
