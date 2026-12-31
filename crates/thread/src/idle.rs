// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! A CPU's idle state, by which a CPU that gives it work knows whether to interrupt it.
//!
//! Its idle loop, finding nothing to run under its ready queue's lock, says how it will wait ([`announce`]) before it releases the lock; a CPU that makes a thread ready there, under the same lock, then sees whether the loop is halting ([`needs_interrupt`]), and if so interrupts it once the lock is released. The CPU runs with interrupts masked until it halts, and an interrupt sent meanwhile stays pending and ends the halt at once (x86's `sti; hlt`, aarch64's `wfi`), so that it runs the thread. A polling CPU, or one waiting in MWAIT, sees the write to its count of threads made ready instead, which the kernel keeps beside this state; the loop stores `BUSY` again, outside the lock, once it is done waiting.
//!
//! Another CPU may ask the loop for something without the lock, as one that found the heap exhausted asks for the loop's CPU's free blocks, on a word of the CPU's own, its request word: it numbers the request ([`number`]), marks it in the word ([`ask`]), which tells it whether the loop is in a wait, writes the count, and interrupts the CPU if it is halting ([`needs_interrupt`]). The loop marks each of its waits in the word, beginning one only if it was not asked ([`begin_wait`]), and taking any request made meanwhile as it ends ([`end_wait`]); between waits, a relaxed look ([`asked`]) sees a request, which it takes ([`take`]). Having done what it was asked, it records the number of the latest request it may have answered ([`answer`]), for which the CPU that asked looks ([`answered`]).
//!
//! Every change to the word is a read-modify-write of it, so that its changes are in one order, each seeing the last: a CPU that asks while the loop is in a wait sees that it is, and the loop then sees the request as the wait ends, before it runs anything; one that asks before then has the loop see the request as it tries to begin the wait, and answer instead of waiting; and a halting loop's state, announced before its wait began, is seen by a CPU that sees the wait. So a CPU that asks may wait for the answer of a loop that was in a wait, however long that takes, since the loop takes no lock in its wait, and answers once it ends; but not for one that was running a thread, which may not answer until that thread allocates, frees or blocks.

use crate::AtomicState;
use crate::sync::{AtomicU8, AtomicU64, Ordering};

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

/// In a CPU's request word: another CPU asked for something.
pub const ASKED: u8 = 1;
/// In a CPU's request word: its idle loop is in a wait, polling, halted or in MWAIT, until it ends the wait (`end_wait`).
pub const IN_WAIT: u8 = 2;

/// Number a request to a CPU, from `requests`, the count of the requests made of it: just before it is marked (`ask`), so that the loop that takes it sees the count at its number at least, and a loop that sees the count there took no request before the asking CPU had all but marked its own.
#[inline(always)]
pub fn number(requests: &AtomicU64) -> u64 {
    requests.fetch_add(1, Ordering::Relaxed) + 1
}

/// Mark a request in a CPU's word, `request`; then write the CPU's count of threads made ready, so that a poll, or a wait in MWAIT, ends, and see whether it needs an interrupt (`needs_interrupt`). Returns whether its idle loop was in a wait, and so answers the request once the wait ends (`end_wait`), before it runs anything, however long that takes; otherwise it answers when it next looks (`asked`), or tries to begin a wait (`begin_wait`), which may be never, if it runs a thread that does not let it.
///
/// Releasing, so that the loop that takes the request, by any later change to the word, all of which read and modify it, sees its number (`number`); acquiring, so that, having seen the wait, it sees the loop's idle state, announced before the wait began, as halting if the loop halts.
#[inline(always)]
pub fn ask(request: &AtomicU8) -> bool {
    request.fetch_or(ASKED, Ordering::AcqRel) & IN_WAIT != 0
}

/// Whether CPU's idle loop has been asked for something, by a relaxed look at its word, `request`, between waits: the look a CPU makes as it allocates or frees, and at the top of each pass of its idle loop. A request it misses, it sees at a later look, or as it tries to begin a wait (`begin_wait`).
#[inline(always)]
pub fn asked(request: &AtomicU8) -> bool {
    request.load(Ordering::Relaxed) != 0
}

/// Take the request a look found (`asked`), between waits, so that a later request is told from it; then do what it asks and record it (`answer`).
#[inline(always)]
pub fn take(request: &AtomicU8) {
    request.swap(0, Ordering::Acquire);
}

/// As a CPU's idle loop is about to wait, polling, halting or in MWAIT, having announced it (`announce`): mark the wait in its word, `request`, unless it was asked for something. Returns whether it began the wait; if not, the loop takes the request (`take`), does what it asks, and tries again.
///
/// Releasing, so that a CPU that sees the wait sees the idle state announced before it (`ask`).
#[inline(always)]
pub fn begin_wait(request: &AtomicU8) -> bool {
    request
        .compare_exchange(0, IN_WAIT, Ordering::Release, Ordering::Relaxed)
        .is_ok()
}

/// As a CPU's idle loop ends a wait (`begin_wait`), before it does anything else: end it in its word, `request`, taking any request made meanwhile. Returns whether there was one, which it then does, and records (`answer`).
#[inline(always)]
pub fn end_wait(request: &AtomicU8) -> bool {
    request.swap(0, Ordering::Acquire) & ASKED != 0
}

/// Having taken a request (`take`, `end_wait`), do what it asks (`operation`), and record, in `answered`, the latest request it may have answered: the count of its requests (`requests`), as the request was taken, and so at the number of each request marked by then, at least. Only the CPU itself writes `answered`.
#[inline(always)]
pub fn answer<T>(requests: &AtomicU64, answered: &AtomicU64, operation: impl FnOnce() -> T) -> T {
    let latest = requests.load(Ordering::Relaxed);
    let result = operation();
    answered.store(latest, Ordering::Release);
    result
}

/// Whether a CPU answered request `number`, by its record, `answered` (`answer`), seeing what it did to answer.
#[inline(always)]
pub fn answered(answered: &AtomicU64, number: u64) -> bool {
    answered.load(Ordering::Acquire) >= number
}

#[cfg(all(test, loom))]
mod loom;
#[cfg(all(test, not(loom)))]
mod tests;
