// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! Per-CPU scheduling: each thread stays on the CPU it was placed on, and gives up the CPU only when it blocks, yields or exits.
//!
//! A blocking thread switches to its CPU's idle loop, which runs the next ready thread, or fires expired timers, or waits. It polls for work for `POLL_NANOSECONDS` first, since waking a halted virtual CPU costs a VM exit on both sides, then halts until an interrupt: the TSC-deadline timer for the earliest timed wait, or a wake-up from another CPU that gave it work. Where the CPU has MWAIT, as GCE's C4 machines and KVM with `-overcommit cpu-pm=on` give guests, to wait in without exiting, the idle loop, having polled, waits in it instead of halting, since a wait's waking, on C4, costs the work after it cycles, as though its caches had gone cold, which a CPU given work while it polls is spared: on the line of its count of threads made ready, which a CPU giving it work writes, ending the wait without an interrupt, so that it is woken as a polling CPU is, at no cost to either; or until an interrupt, as a halted one is; or for 10 ms at most (`MWAIT_NANOSECONDS`), so that a hypervisor that advertised MONITOR but waits in MWAIT as in HLT, without its monitor, which no wake-up interrupt then ends, delays a CPU's work no longer. The kernel parameter `idle=halt` keeps to polling and halting; `idle=poll`, as Linux's, keeps to polling, never halting, so that work and interrupts find each idle CPU awake, at the cost of the host's CPU, which a halted virtual CPU would give back: to tell what waking a halted CPU costs. The last `idle=` parameter is the one taken.
//!
//! Blocking is `park`, and ending a block is `unpark`, with the semantics of `std::thread::park`: an `unpark` before the `park` makes the `park` return at once, and `park` may return spuriously, so callers re-check their condition. Because a thread's own CPU is the only one that runs it, a thread that parks has always finished switching away before its idle loop can run it again.

use super::Thread;
use crate::arch::switch::switch_context;
use crate::arch::{self, send_wake, set_deadline};
use crate::{cpu, time};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;
use hermit_abi::Tid;

/// A CPU's idle states: running a thread or its idle loop, polling for work, for `POLL_NANOSECONDS` at most, halted, or waiting in MWAIT, which a write to its count of threads made ready ends, as it ends a poll.
pub(crate) const BUSY: u8 = 0;
pub(crate) const POLLING: u8 = 1;
pub(crate) const HALTED: u8 = 2;
pub(crate) const WAITING: u8 = 3;

/// How long an idle CPU polls for work before halting, or before it looks again, polling only.
pub(crate) const POLL_NANOSECONDS: u64 = 50_000;

/// The longest wait in MWAIT, after which the CPU looks again.
const MWAIT_NANOSECONDS: u64 = 10_000_000;

/// Whether idle CPUs wait in MWAIT, rather than halting, having polled (`configure`).
static MWAIT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Whether idle CPUs only poll, never halting or waiting in MWAIT (`configure`).
static POLL: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Choose how idle CPUs wait, before any idles: in MWAIT, where the CPU has it, unless the kernel parameters say `idle=halt`, or only polling, if they say `idle=poll`; by the last `idle=` of them.
pub fn configure<'a>(parameters: impl Iterator<Item = &'a [u8]>) {
    let asked = parameters
        .filter(|word| matches!(*word, b"idle=halt" | b"idle=poll"))
        .last();
    let halt = asked == Some(b"idle=halt");
    let poll = asked == Some(b"idle=poll");
    let mwait = arch::has_monitor() && !halt && !poll;
    MWAIT.store(mwait, Ordering::Relaxed);
    POLL.store(poll, Ordering::Relaxed);
    if poll {
        crate::kprintln!("base-kernel: idle CPUs poll, never halting, as `idle=poll` asks");
    } else if mwait {
        crate::kprintln!("base-kernel: idle CPUs wait in MWAIT");
    } else if halt {
        crate::kprintln!("base-kernel: idle CPUs poll, then halt, as `idle=halt` asks");
    } else {
        crate::kprintln!(
            "base-kernel: idle CPUs poll, then halt, as {}",
            arch::WITHOUT_MONITOR
        );
    }
}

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
    let mut queue = target.wake.queue.lock();
    queue.ready.push_back(thread);
    target.wake.enqueued.fetch_add(1, Ordering::Release);
    let halted = target.wake.idle.load(Ordering::SeqCst) == HALTED;
    drop(queue);
    if halted {
        send_wake(target.hardware_id);
    }
}

/// Make CPU `cpu`'s idle loop pass again, as giving it a thread would, without giving it one: a write to its count of threads made ready ends a poll, or a wait in MWAIT, and a halted CPU is interrupted. What the caller stored before, sequentially consistent, the loop sees as it passes, or, about to halt, as it loads it so after storing that it halts.
#[cfg(feature = "heap-cache")]
pub(crate) fn nudge(cpu: &cpu::Cpu) {
    cpu.wake.enqueued.fetch_add(1, Ordering::Release);
    if cpu.wake.idle.load(Ordering::SeqCst) == HALTED {
        arch::send_wake(cpu.hardware_id);
    }
}

/// End `thread`'s `park`, or make its next `park` return at once.
///
/// The `park` that takes the notification sees everything written before the `unpark`, as with `std::thread::park`. So this writes the state even when the thread is already notified, by an earlier `unpark`: without the write, the `park` could take that one's notification, not see what was written before this one, and leave the thread to park again with nothing to wake it.
pub fn unpark(thread: &Arc<Thread>) {
    let mut state = thread.state.load(Ordering::Acquire);
    loop {
        let next = match state {
            PARKED => RUNNING,
            _ => NOTIFIED,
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
///
/// The timed wait stays queued after the thread wakes, until its next park asks for another deadline, or none, or the deadline passes, when the idle loop drops it without waking the thread unless it is still parked: so that a thread parking for the same deadline over and over, as a network shard's owner does for its stack's next timer, takes the queue's lock for none of them, and one parking for a new deadline, once.
pub fn park(deadline: Option<u64>) {
    let cpu = cpu::current();
    // SAFETY: The running thread, which its CPU's idle loop (or, for the main thread, `start_main`) keeps alive while it runs: borrowed, rather than counted, for the park.
    let thread = unsafe { &*cpu.current.get() };
    if thread
        .state
        .compare_exchange(NOTIFIED, RUNNING, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
    {
        return;
    }
    if deadline.is_some_and(|deadline| time::monotonic_nanoseconds() >= deadline) {
        return;
    }
    if thread.timer.get() != deadline {
        let mut queue = cpu.wake.queue.lock();
        // The entry from an earlier park, moved to the new deadline, with its reference to the thread.
        let entry = thread
            .timer
            .replace(deadline)
            .and_then(|earlier| queue.timers.remove(&(earlier, thread.id)));
        if let Some(deadline) = deadline {
            let entry = entry.unwrap_or_else(super::current);
            queue.timers.insert((deadline, thread.id), entry);
        }
    }
    match thread
        .state
        .compare_exchange(RUNNING, PARKED, Ordering::AcqRel, Ordering::Acquire)
    {
        Ok(_) => switch_to_idle(thread),
        // An `unpark` arrived in between, and others may have followed it. This reads the last one's write, to see everything written before it.
        Err(_) => {
            thread.state.swap(RUNNING, Ordering::Acquire);
        }
    }
}

/// Drop the running thread's timed wait, if one is kept from its last park (see `park`).
pub(crate) fn cancel_timer() {
    let cpu = cpu::current();
    // SAFETY: The running thread, as in `park`.
    let thread = unsafe { &*cpu.current.get() };
    if let Some(deadline) = thread.timer.take() {
        cpu.wake.queue.lock().timers.remove(&(deadline, thread.id));
    }
}

/// Let the other ready threads on this CPU run first.
pub fn yield_now() {
    let thread = super::current();
    let cpu = cpu::current();
    {
        let mut queue = cpu.wake.queue.lock();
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
    let mwait = MWAIT.load(Ordering::Relaxed);
    let poll = POLL.load(Ordering::Relaxed);
    let mut local = super::service::Local::new(index);
    loop {
        // The profiler, started or stopped since the last pass, arms or disarms this CPU's counter.
        #[cfg(feature = "profiler")]
        crate::profile::attend(index);
        // Device interrupts raised since the last pass wake their threads onto this queue.
        crate::interrupt::dispatch(cpu);
        // Another CPU that found the heap exhausted may have asked for this one's free blocks.
        #[cfg(feature = "heap-cache")]
        crate::memory::cache::idle(cpu, false);
        let now = time::monotonic_nanoseconds();
        let (next, deadline, enqueued, leaves) = {
            let mut queue = cpu.wake.queue.lock();
            while let Some(entry) = queue.timers.first_entry() {
                if entry.key().0 > now {
                    break;
                }
                let thread = entry.remove();
                thread.timer.set(None);
                expired.push(thread);
            }
            if expired.is_empty() {
                let next = queue.ready.pop_front();
                if next.is_none() {
                    // Waiting in MWAIT, a CPU is woken by the count's write, as a polling one is.
                    cpu.wake.idle.store(
                        match (polled, mwait) {
                            (false, _) => POLLING,
                            (true, false) => HALTED,
                            (true, true) => WAITING,
                        },
                        Ordering::SeqCst,
                    );
                }
                // The count as the queue was found empty, under its lock, so that a thread made ready since, even before the monitor is armed, ends the wait.
                let enqueued = cpu.wake.enqueued.load(Ordering::Acquire);
                // Looked for under the lock: on aarch64, a sequentially consistent load waits for this CPU's release stores before it, as the lock's acquisition already has here, but after the lock's release it would wait for that store too, outside the poll.
                local.find();
                let leaves = next.is_some() && local.leaves();
                (
                    next,
                    queue
                        .timers
                        .first_key_value()
                        .map(|((deadline, _), _)| *deadline),
                    enqueued,
                    leaves,
                )
            } else {
                (None, None, 0, false)
            }
        };
        if !expired.is_empty() {
            for thread in expired.drain(..) {
                // A thread woken otherwise since it parked for the deadline, which its wait was kept past (see `park`), sees it pass itself, as it looks again: unparking it too would only end its next park at once.
                if thread
                    .state
                    .compare_exchange(PARKED, RUNNING, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    enqueue(thread);
                }
            }
            continue;
        }
        // With nothing to run, this CPU is idle, its idle state stored: it runs a service that is due (`service`), on its service thread, or, if it watches, waits for the next as for a timer. One due sooner pokes it, as giving it a thread would.
        let service = match next {
            None => super::service::idle(&local, now, polled),
            Some(_) => super::service::Idle::Wait(None),
        };
        let mut next = next;
        let deadline = match service {
            super::service::Idle::Claimed(thread) => {
                cpu.wake.idle.store(BUSY, Ordering::SeqCst);
                // It waits in `park`, nothing having been ready to run here: run it now, rather than behind a thread made ready here meanwhile, which might stall before it ran.
                if thread
                    .state
                    .compare_exchange(PARKED, RUNNING, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    // Not parked, it is ready to run already.
                    polled = false;
                    continue;
                }
                next = Some(thread);
                deadline
            }
            super::service::Idle::Wait(Some(service)) => {
                Some(deadline.map_or(service, |deadline| deadline.min(service)))
            }
            super::service::Idle::Wait(None) => deadline,
        };
        match next {
            Some(thread) => {
                if leaves {
                    super::service::run(&local, &thread);
                }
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
                // Poll until work arrives, a device interrupts, a timer is due, or the polling time is over; then look again, halting if there is still nothing to do. Interrupts are enabled meanwhile, so that a device's is taken at once. Work is told by the count as the queue was found empty, under its lock, so that a thread made ready since ends the poll at once, as it ends a wait in MWAIT.
                let end = (now + POLL_NANOSECONDS).min(deadline.unwrap_or(u64::MAX));
                let quiet = || {
                    cpu.wake.enqueued.load(Ordering::Acquire) == enqueued
                        && cpu.interrupts.load(Ordering::Relaxed) == 0
                };
                let since = cpu.begin_idle();
                arch::enable_interrupts();
                while quiet() && time::monotonic_nanoseconds() < end {
                    core::hint::spin_loop();
                }
                arch::disable_interrupts();
                cpu.end_idle(since);
                // Polling only, it polls again, never halting, once it has looked for timers due and work.
                polled = quiet() && !poll;
                cpu.wake.idle.store(BUSY, Ordering::SeqCst);
            }
            None if mwait => {
                // Having polled, and so idle a while: keeping little of the heap from the others.
                #[cfg(feature = "heap-cache")]
                crate::memory::cache::idle(cpu, true);
                // Having polled: until work arrives, a device interrupts, or a timer is due, the monitor armed first, so that a write after the check below still ends the wait.
                let longest = time::monotonic_nanoseconds() + MWAIT_NANOSECONDS;
                set_deadline(Some(
                    deadline.map_or(longest, |deadline| deadline.min(longest)),
                ));
                let since = cpu.begin_idle();
                arch::monitor((&raw const cpu.wake.enqueued).cast());
                if cpu.wake.enqueued.load(Ordering::Acquire) == enqueued
                    && cpu.interrupts.load(Ordering::Relaxed) == 0
                {
                    arch::wait_for_write_or_interrupt();
                }
                cpu.end_idle(since);
                // Woken, it polls first again when next idle, as after halting.
                polled = false;
                cpu.wake.idle.store(BUSY, Ordering::SeqCst);
            }
            None => {
                // As before waiting in MWAIT.
                #[cfg(feature = "heap-cache")]
                crate::memory::cache::idle(cpu, true);
                set_deadline(deadline);
                let since = cpu.begin_idle();
                arch::wait_for_interrupt();
                cpu.end_idle(since);
                polled = false;
                cpu.wake.idle.store(BUSY, Ordering::SeqCst);
            }
        }
    }
}
