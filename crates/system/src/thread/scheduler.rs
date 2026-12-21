// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Per-CPU scheduling: each thread stays on the CPU it was placed on, and gives up the CPU only when it blocks, yields or exits.
//!
//! A blocking thread switches to its CPU's idle loop, which runs the next ready thread, or fires expired timers, or waits. It polls for work for `POLL_NANOSECONDS` first, since waking a halted virtual CPU costs a VM exit on both sides, then halts until an interrupt: the TSC-deadline timer for the earliest timed wait, or a wake-up from another CPU that gave it work.
//!
//! Blocking is `park`, and ending a block is `unpark`, with the semantics of `std::thread::park`: an `unpark` before the `park` makes the `park` return at once, and `park` may return spuriously, so callers re-check their condition. Because a thread's own CPU is the only one that runs it, a thread that parks has always finished switching away before its idle loop can run it again.

use super::Thread;
use crate::arch::switch::switch_context;
use crate::arch::{self, apic};
use crate::{cpu, time};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use hermit_abi::Tid;

/// A CPU's idle states: running a thread or its idle loop, polling for work, or halted.
pub(crate) const BUSY: u8 = 0;
pub(crate) const POLLING: u8 = 1;
pub(crate) const HALTED: u8 = 2;

/// How long an idle CPU polls for work before halting.
const POLL_NANOSECONDS: u64 = 50_000;

/// Running, or ready to run.
pub(crate) const RUNNING: u8 = 0;
/// Blocked in `park`, until an `unpark`.
pub(crate) const PARKED: u8 = 1;
/// Running, with an `unpark` that the next `park` consumes.
pub(crate) const NOTIFIED: u8 = 2;

pub(crate) struct Queue {
    ready: VecDeque<Arc<Thread>>,
    /// Timed waits, by deadline in monotonic nanoseconds.
    timers: BTreeMap<(u64, Tid), Arc<Thread>>,
}

impl Queue {
    pub(crate) const fn new() -> Self {
        Self {
            ready: VecDeque::new(),
            timers: BTreeMap::new(),
        }
    }
}

/// Make `thread` ready on its CPU, interrupting that CPU if it is halted.
pub(crate) fn enqueue(thread: Arc<Thread>) {
    let target = &cpu::all()[thread.cpu];
    let mut queue = target.queue.lock();
    queue.ready.push_back(thread);
    target.enqueued.fetch_add(1, Ordering::Release);
    let halted = target.idle.load(Ordering::SeqCst) == HALTED;
    drop(queue);
    if halted {
        apic::send_wake(target.apic_id);
    }
}

/// End `thread`'s `park`, or make its next `park` return at once.
pub fn unpark(thread: &Arc<Thread>) {
    let mut state = thread.state.load(Ordering::Acquire);
    loop {
        let next = match state {
            NOTIFIED => return,
            RUNNING => NOTIFIED,
            _ => RUNNING,
        };
        match thread
            .state
            .compare_exchange_weak(state, next, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(PARKED) => return enqueue(thread.clone()),
            Ok(_) => return,
            Err(actual) => state = actual,
        }
    }
}

/// Block the running thread until `unpark`, or until the monotonic clock reaches `deadline`. May return spuriously.
pub fn park(deadline: Option<u64>) {
    let thread = super::current();
    if thread
        .state
        .compare_exchange(NOTIFIED, RUNNING, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
    {
        return;
    }
    let cpu = cpu::current();
    if let Some(deadline) = deadline {
        if time::monotonic_nanoseconds() >= deadline {
            return;
        }
        cpu.queue
            .lock()
            .timers
            .insert((deadline, thread.id), thread.clone());
    }
    match thread
        .state
        .compare_exchange(RUNNING, PARKED, Ordering::AcqRel, Ordering::Acquire)
    {
        Ok(_) => switch_to_idle(&thread),
        // An `unpark` arrived in between.
        Err(_) => thread.state.store(RUNNING, Ordering::Release),
    }
    if let Some(deadline) = deadline {
        cpu.queue.lock().timers.remove(&(deadline, thread.id));
    }
}

/// Let the other ready threads on this CPU run first.
pub fn yield_now() {
    let thread = super::current();
    let cpu = cpu::current();
    {
        let mut queue = cpu.queue.lock();
        if queue.ready.is_empty()
            && queue
                .timers
                .first_key_value()
                .is_none_or(|((deadline, _), _)| *deadline > time::monotonic_nanoseconds())
        {
            return;
        }
        queue.ready.push_back(thread.clone());
    }
    switch_to_idle(&thread);
}

/// Switch from the running thread to this CPU's idle loop, which resumes it after `unpark` or `enqueue`, or drops it if it has exited.
pub(crate) fn switch_to_idle(thread: &Thread) {
    let cpu = cpu::current();
    // SAFETY: Both stack pointers belong to this CPU's contexts; the idle loop keeps the thread alive while it runs.
    unsafe { switch_context(thread.stack_pointer.get(), *cpu.idle_stack_pointer.get()) };
}

/// The entry of a CPU's idle context, which `switch_to_idle` returns to.
pub(crate) extern "C" fn idle_entry(index: usize) -> ! {
    let cpu = &cpu::all()[index];
    let mut expired = Vec::new();
    // Whether the last wait for work ended without any, so that the next one halts at once.
    let mut polled = false;
    loop {
        // Device interrupts raised since the last pass wake their threads onto this queue.
        crate::interrupt::dispatch(cpu);
        let now = time::monotonic_nanoseconds();
        let (next, deadline) = {
            let mut queue = cpu.queue.lock();
            while let Some(entry) = queue.timers.first_entry() {
                if entry.key().0 > now {
                    break;
                }
                expired.push(entry.remove());
            }
            if expired.is_empty() {
                let next = queue.ready.pop_front();
                if next.is_none() {
                    cpu.idle
                        .store(if polled { HALTED } else { POLLING }, Ordering::SeqCst);
                }
                (
                    next,
                    queue
                        .timers
                        .first_key_value()
                        .map(|((deadline, _), _)| *deadline),
                )
            } else {
                (None, None)
            }
        };
        if !expired.is_empty() {
            for thread in expired.drain(..) {
                unpark(&thread);
            }
            continue;
        }
        match next {
            Some(thread) => {
                polled = false;
                cpu.current.set(Arc::as_ptr(&thread));
                // SAFETY: The thread's thread-locals and stack live as long as `thread`, which this loop holds while it runs.
                unsafe {
                    thread.tls.activate();
                    switch_context(cpu.idle_stack_pointer.get(), *thread.stack_pointer.get());
                }
                cpu.current.set(core::ptr::null());
                // An exited thread's last reference, which frees its stack and thread-locals.
                drop(thread);
            }
            None if !polled => {
                // Poll until work arrives, a device interrupts, a timer is due, or the polling time is over; then look again, halting if there is still nothing to do. Interrupts are enabled meanwhile, so that a device's is taken at once.
                let enqueued = cpu.enqueued.load(Ordering::Acquire);
                let end = (now + POLL_NANOSECONDS).min(deadline.unwrap_or(u64::MAX));
                let quiet = || {
                    cpu.enqueued.load(Ordering::Acquire) == enqueued
                        && cpu.interrupts.load(Ordering::Relaxed) == 0
                };
                arch::enable_interrupts();
                while quiet() && time::monotonic_nanoseconds() < end {
                    core::hint::spin_loop();
                }
                arch::disable_interrupts();
                cpu.idle_nanoseconds.fetch_add(
                    time::monotonic_nanoseconds().saturating_sub(now),
                    Ordering::Relaxed,
                );
                polled = quiet();
                cpu.idle.store(BUSY, Ordering::SeqCst);
            }
            None => {
                apic::set_deadline(deadline);
                let halted = time::monotonic_nanoseconds();
                arch::wait_for_interrupt();
                cpu.idle_nanoseconds.fetch_add(
                    time::monotonic_nanoseconds().saturating_sub(halted),
                    Ordering::Relaxed,
                );
                polled = false;
                cpu.idle.store(BUSY, Ordering::SeqCst);
            }
        }
    }
}
