// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Services: functions run on whichever CPU is idle when they fall due, one call at a time each.
//!
//! A thread stays on the CPU it was placed on and runs only when the thread before it there blocks, so work that must not wait behind a busy or stalled thread, such as an executor's stall monitor, cannot have a thread of its own. Each CPU has a service thread instead, which its idle loop makes ready when it claims a service that is due. Any idle CPU claims a service that is due as it looks for work. One that polls for work looks again within a poll (`scheduler::POLL_NANOSECONDS`), and needs no wake for a deadline: so a service may be called up to a poll after its deadline. One about to wait longer, halted or in MWAIT, while a service is pending, takes the watch (`WATCHER`) if no CPU has it, and waits for the earliest deadline of the services not running (`EARLIEST`) as for a timer, so that the others do not all wake for it. A CPU that gives the watch up, to run a thread other than its own service thread or because that thread is blocked inside a call, hands it on to a CPU halted or waiting in MWAIT, if one is, while a service is pending, and so does a CPU poked to take it that runs a thread instead (`Slot::owes`). A CPU that claims a service runs its service thread next, ahead of any thread made ready there meanwhile. So, while any CPU is idle, a service waits at most a poll past its deadline, unless every idle CPU is blocked in a call of a service, or the watcher's CPU runs its own service thread's call.

use super::{Thread, scheduler};
use crate::{arch, cpu};
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use spin::{Mutex, Once};

/// The stack of each service thread, as large as a standard library thread's by default.
const STACK_SIZE: usize = 1 << 20;

/// What a service asks for after a call.
pub enum Next {
    /// To be called again at this monotonic time, or sooner if woken: up to one poll, 50 µs (`scheduler::POLL_NANOSECONDS`), later while any CPU is idle and none of them blocked in a call, and, while every CPU is busy, not until one is idle.
    At(u64),
    /// To be called again when woken.
    Woken,
    /// To be called no more: it is dropped, on its service thread.
    Finished,
}

type Function = Box<dyn FnMut() -> Next + Send>;

struct Service {
    /// Taken when it finishes, and dropped then: a handle may outlive it, and the function may hold what someone waits to see dropped.
    function: Mutex<Option<Function>>,
}

/// A started service, through which it is woken.
pub struct Handle(Arc<Service>);

impl Handle {
    /// Call the service again promptly: once an idle CPU looks, which this brings about if one is idle, or after the call that is running, if one is.
    pub fn wake(&self) {
        {
            let mut entries = ENTRIES.lock();
            let Some(entry) = entries
                .iter_mut()
                .find(|entry| Arc::ptr_eq(&entry.service, &self.0))
            else {
                // The service has finished, and is gone.
                return;
            };
            if entry.running {
                entry.woken = true;
                return;
            }
            entry.deadline = 0;
            EARLIEST.store(0, Ordering::SeqCst);
        }
        kick_due(NO_WATCHER);
    }
}

struct Entry {
    service: Arc<Service>,
    /// When it is next due, while it is not running.
    deadline: u64,
    /// Claimed by a CPU, whose service thread calls it.
    running: bool,
    /// Woken while running, so that it is due again as soon as the call returns.
    woken: bool,
}

static ENTRIES: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
/// A value on a cache line of its own, so that writes to its neighbors cost its readers no miss. A static of it must be `#[used]`, which has LLVM treat the whole static as referenced: otherwise LLVM, which sees only its field accessed, may split the static into the field alone, dropping the padding, and the linker places other statics beside it.
#[repr(align(128))]
struct Padded<T>(T);

impl<T> core::ops::Deref for Padded<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

/// The earliest deadline among the services not running, `u64::MAX` for none: stored under `ENTRIES`, then the watcher, or an idle CPU, poked, so that an idle loop that stores its CPU's idle state before loading this either sees it, or is seen.
#[used]
static EARLIEST: Padded<AtomicU64> = Padded(AtomicU64::new(u64::MAX));
/// `WATCHER` while no CPU watches.
const NO_WATCHER: usize = usize::MAX;
/// The CPU whose idle loop waits for `EARLIEST`, or `NO_WATCHER`: taken by an idle CPU while none watches, and given up before it runs a thread other than its own service thread.
#[used]
static WATCHER: Padded<AtomicUsize> = Padded(AtomicUsize::new(NO_WATCHER));

/// Each CPU's service thread, once it has started, the service its idle loop gave it to call, whether it is inside a call, or about to be, whether the CPU watches, and whether it owes the watch: on a line of its own, which its CPU reads at each switch, and others write only to poke it.
#[repr(align(128))]
struct Slot {
    thread: Once<Arc<Thread>>,
    claimed: Mutex<Option<Arc<Service>>>,
    /// Written and read only on this slot's CPU, by its idle loop and its service thread.
    calling: AtomicBool,
    /// Set on a CPU poked to take the watch or claim, and on one whose service thread ended a call while no CPU watched, which relies on it to take the watch: such a CPU, if it runs a thread first, hands the watch on (`leave`). Cleared once it watches, someone does, or it has handed the watch on, so that only it, and the watcher, look for an idle CPU as they leave idle.
    owes: AtomicBool,
    /// Whether `WATCHER` is this slot's CPU, which alone stores its own index there and takes it out: so that its switches read this line rather than `WATCHER`'s, which each hand-off writes. Written and read only on this slot's CPU.
    watching: AtomicBool,
}

/// The service threads, or `None` if they could not all be created, for want of memory: then no service runs, and none is tried again.
static SLOTS: Once<Option<Box<[Slot]>>> = Once::new();

/// A CPU's own slot and service thread, for its idle loop, found once they exist and kept, since neither changes after: so that its passes load neither `Once` again.
pub(crate) struct Local {
    index: usize,
    slot: Option<&'static Slot>,
    thread: Option<&'static Arc<Thread>>,
}

impl Local {
    pub(crate) const fn new(index: usize) -> Self {
        Self {
            index,
            slot: None,
            thread: None,
        }
    }

    /// Look for this CPU's slot and service thread, until both are found.
    pub(crate) fn find(&mut self) {
        if self.thread.is_some() {
            return;
        }
        if self.slot.is_none() {
            self.slot = match SLOTS.get() {
                Some(Some(slots)) => Some(&slots[self.index]),
                _ => None,
            };
        }
        self.thread = self.slot.and_then(|slot| slot.thread.get());
    }

    /// Whether this CPU, about to run a thread, watches or owes the watch, and so must hand it on first (`run`). Loaded after the CPU's idle state's store, as the mark's store comes before the load of that state in `poke_any`.
    pub(crate) fn leaves(&self) -> bool {
        self.slot.is_some_and(|slot| {
            slot.watching.load(Ordering::Relaxed) || slot.owes.load(Ordering::SeqCst)
        })
    }
}

/// Start `function` as a service, with its first call promptly. `None` if the service threads cannot be created, for want of memory.
pub fn start(function: impl FnMut() -> Next + Send + 'static) -> Option<Handle> {
    SLOTS.call_once(spawn_threads).as_ref()?;
    let service = Arc::new(Service {
        function: Mutex::new(Some(Box::new(function))),
    });
    {
        let mut entries = ENTRIES.lock();
        entries.push(Entry {
            service: service.clone(),
            deadline: 0,
            running: false,
            woken: false,
        });
        update_earliest(&entries);
    }
    kick_due(NO_WATCHER);
    Some(Handle(service))
}

fn spawn_threads() -> Option<Box<[Slot]>> {
    let count = cpu::count();
    let mut slots = Vec::new();
    slots.try_reserve_exact(count).ok()?;
    slots.extend((0..count).map(|_| Slot {
        thread: Once::new(),
        claimed: Mutex::new(None),
        calling: AtomicBool::new(false),
        owes: AtomicBool::new(false),
        watching: AtomicBool::new(false),
    }));
    // A thread whose sibling failed to spawn finds no slots, and exits.
    for index in 0..count {
        super::spawn(service_thread, index, STACK_SIZE, index as isize)?;
    }
    Some(slots.into_boxed_slice())
}

/// What an idle CPU does for the services.
pub(crate) enum Idle {
    /// It claimed a service that was due: once it has stored itself busy, it makes this, its service thread, ready to call it.
    Claimed(Arc<Thread>),
    /// It waits for this deadline too, as the watcher, or for none.
    Wait(Option<u64>),
}

/// For CPU `index`'s idle loop, with nothing ready to run, after storing its idle state: claim a service due at `now` for its service thread, or else, if it is about to wait long (`long`: halted, or in MWAIT), watch, if no other CPU does. A pass that polls instead looks again within `POLL_NANOSECONDS`, and claims what is due then, so it takes no watch, and keeps what it owes of one; the watcher, polling, keeps the watch. A pass that polls makes three relaxed loads: whether its service thread is inside a call, `EARLIEST`, and whether this CPU watches. One about to wait long also stores `owes`, and loads `EARLIEST` up to twice more, sequentially consistent, and `WATCHER`.
pub(crate) fn idle(local: &Local, now: u64, long: bool) -> Idle {
    let (Some(slot), Some(thread)) = (local.slot, local.thread) else {
        return Idle::Wait(None);
    };
    let index = local.index;
    // Its service thread is blocked inside a call, so this CPU can neither claim nor watch until the call returns.
    if slot.calling.load(Ordering::Relaxed) {
        leave(index, slot);
        return Idle::Wait(None);
    }
    // Relaxed, as every load of a pass that polls without watching is, since a sequentially consistent one would wait, on aarch64, for the CPU's release stores before it, its wake queue's unlocking among them: one that misses a service falling due looks again within a poll, and a pass that will wait long loads `EARLIEST` again below, after its idle state's store, as `kick_due` and `poke_any` need.
    if EARLIEST.load(Ordering::Relaxed) <= now {
        let mut entries = ENTRIES.lock();
        if let Some(entry) = entries
            .iter_mut()
            .find(|entry| !entry.running && entry.deadline <= now)
        {
            entry.running = true;
            entry.woken = false;
            *slot.claimed.lock() = Some(entry.service.clone());
            update_earliest(&entries);
            slot.calling.store(true, Ordering::Relaxed);
            return Idle::Claimed(thread.clone());
        }
    }
    // Polling, it looks again before it waits long, and then watches, if no other CPU does: so watching costs a CPU that polls, as each does between bursts of work, no write of `WATCHER` as it comes and goes.
    if !long && !slot.watching.load(Ordering::Relaxed) {
        return Idle::Wait(None);
    }
    // Watching, or another CPU watching, this one owes nothing: cleared before the watcher is loaded, so that a watcher that leaves after that load, and pokes this CPU, owes it the watch afresh.
    slot.owes.store(false, Ordering::SeqCst);
    // With no service pending there is nothing to watch: a CPU that does not watch already leaves `WATCHER` alone, rather than take it here and give it up at its next switch, at the rate of its switches. A service made pending after this load pokes an idle CPU, as one is when none watches (`kick_due`, `finish`), and this CPU, idle, is seen.
    if !slot.watching.load(Ordering::Relaxed) && EARLIEST.load(Ordering::SeqCst) == u64::MAX {
        return Idle::Wait(None);
    }
    let watcher = WATCHER.load(Ordering::SeqCst);
    let watching = watcher == index
        || watcher == NO_WATCHER
            && WATCHER
                .compare_exchange(NO_WATCHER, index, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok();
    if !watching {
        return Idle::Wait(None);
    }
    slot.watching.store(true, Ordering::Relaxed);
    // Loaded again once watching: a change stored before the watch was taken poked no watcher, and no other CPU takes the watch for it now.
    match EARLIEST.load(Ordering::SeqCst) {
        u64::MAX => Idle::Wait(None),
        earliest => Idle::Wait(Some(earliest)),
    }
}

/// For a CPU's idle loop, about to run `thread`, if it found it watches or owes the watch (`Local::leaves`): unless `thread` is the CPU's own service thread, give up the watch, or what it owes of it, and hand it on.
pub(crate) fn run(local: &Local, thread: &Arc<Thread>) {
    if let Some(slot) = local.slot
        && !local.thread.is_some_and(|own| Arc::ptr_eq(own, thread))
    {
        leave(local.index, slot);
    }
}

/// CPU `index` stops watching, if it does, or owing the watch, if it does, and has another idle CPU take the watch while a service is pending.
fn leave(index: usize, slot: &Slot) {
    if slot.watching.load(Ordering::Relaxed) {
        slot.watching.store(false, Ordering::Relaxed);
        WATCHER.store(NO_WATCHER, Ordering::SeqCst);
        slot.owes.store(false, Ordering::Relaxed);
    } else if !(slot.owes.load(Ordering::SeqCst) && slot.owes.swap(false, Ordering::SeqCst)) {
        // Loaded first, so that a CPU owing nothing, as most do at most switches, writes no line: after its idle state's store, as the swap was, which pairs with a poker's mark and then load of that state.
        return;
    }
    // Loaded after giving the watch up: a change stored before that poked this CPU, the watcher then, which it will not see. Only a CPU waiting long can miss the deadline: one polling looks again within a poll, and takes the watch before it waits long.
    let earliest = EARLIEST.load(Ordering::SeqCst);
    if earliest != u64::MAX {
        poke_any(index, earliest, &[scheduler::WAITING, scheduler::HALTED]);
    }
}

fn update_earliest(entries: &[Entry]) {
    let earliest = entries
        .iter()
        .filter(|entry| !entry.running)
        .map(|entry| entry.deadline)
        .min()
        .unwrap_or(u64::MAX);
    EARLIEST.store(earliest, Ordering::SeqCst);
}

/// Bring CPU `index`'s idle loop to look at `EARLIEST` again, if it is idle, before `deadline`, as giving it a thread would: if it is polling, or waiting in MWAIT, by a write to its count of threads made ready, which ends either wait, and if it is halted, by an interrupt. Returns whether it was idle. A CPU that stores its idle state after this loaded it sees `EARLIEST` before it waits, and one that reads the count this wrote sees it too. One that polls is left to poll unless `deadline` comes before its poll could end: it looks again by then, before it waits long, and so does a CPU that has stored itself polling and not yet begun, its poll's end reckoned from a clock read before that store. A poke so spared costs it no pass of its idle loop.
fn poke(index: usize, deadline: u64) -> bool {
    let cpu = &cpu::all()[index];
    match cpu.wake.idle.load(Ordering::SeqCst) {
        scheduler::POLLING => {
            if deadline
                < crate::time::monotonic_nanoseconds().saturating_add(scheduler::POLL_NANOSECONDS)
            {
                cpu.wake.enqueued.fetch_add(1, Ordering::Release);
            }
            true
        }
        scheduler::WAITING => {
            cpu.wake.enqueued.fetch_add(1, Ordering::Release);
            true
        }
        scheduler::HALTED => {
            arch::send_wake(cpu.hardware_id);
            true
        }
        _ => false,
    }
}

/// Poke one idle CPU other than `except` before `deadline`, in the first of `states` that one is in, which then owes the watch: each looked for from the CPU after `except`, so that CPUs handing the watch on do not all poke the same one. A CPU found idle may have left idle before it was marked as owing the watch, and missed the mark: the poke, loading its idle state after the mark, finds it busy then, and the next is tried.
fn poke_any(except: usize, deadline: u64, states: &[u8]) {
    let cpus = cpu::all();
    let Some(Some(slots)) = SLOTS.get() else {
        return;
    };
    // Orders the caller's stores before the scan's loads of idle states, which are relaxed, so that a CPU the scan passes over as busy stored its idle state after them, and sees them as it looks again.
    core::sync::atomic::fence(Ordering::SeqCst);
    let start = except.wrapping_add(1);
    for &state in states {
        for offset in 0..cpus.len() {
            let index = start.wrapping_add(offset) % cpus.len();
            if index == except || cpus[index].wake.idle.load(Ordering::Relaxed) != state {
                continue;
            }
            slots[index].owes.store(true, Ordering::SeqCst);
            if poke(index, deadline) {
                return;
            }
        }
    }
}

/// After a service fell due now: poke the watcher, if it is idle, or else another idle CPU but `except`, whichever claims it as it looks.
fn kick_due(except: usize) {
    let watcher = WATCHER.load(Ordering::SeqCst);
    if watcher == except || watcher == NO_WATCHER || !poke(watcher, 0) {
        poke_any(
            except,
            0,
            &[scheduler::POLLING, scheduler::WAITING, scheduler::HALTED],
        );
    }
}

extern "C" fn service_thread(index: usize) {
    let Some(slots) = SLOTS.wait() else {
        return;
    };
    let slot = &slots[index];
    slot.thread.call_once(super::current);
    loop {
        let claimed = slot.claimed.lock().take();
        match claimed {
            Some(service) => {
                let next = service
                    .function
                    .lock()
                    .as_mut()
                    .map_or(Next::Finished, |function| function());
                finish(index, service, next);
                slot.calling.store(false, Ordering::Relaxed);
            }
            None => scheduler::park(None),
        }
    }
}

/// On CPU `index`'s service thread, record a call's result: the service's next deadline, or its end.
fn finish(index: usize, service: Arc<Service>, next: Next) {
    let (finished, earliest) = {
        let mut entries = ENTRIES.lock();
        let position = entries
            .iter()
            .position(|entry| Arc::ptr_eq(&entry.service, &service))
            .expect("a running service stays registered");
        let entry = &mut entries[position];
        entry.running = false;
        let woken = core::mem::take(&mut entry.woken);
        let deadline = match next {
            Next::Finished => None,
            Next::At(deadline) => Some(deadline),
            Next::Woken => Some(u64::MAX),
        };
        let finished = match deadline {
            Some(deadline) => {
                entry.deadline = if woken { 0 } else { deadline };
                false
            }
            None => {
                entries.swap_remove(position);
                true
            }
        };
        update_earliest(&entries);
        (finished, EARLIEST.load(Ordering::Relaxed))
    };
    if earliest <= crate::time::monotonic_nanoseconds() {
        // Woken while it ran, or another due: for any idle CPU, or for this one once its service thread waits.
        kick_due(index);
    } else if earliest != u64::MAX {
        // This CPU, if it watches or none does, waits for the deadline once its service thread waits, or hands the watch on first (`run`). Another watcher is poked to see it.
        match WATCHER.load(Ordering::SeqCst) {
            NO_WATCHER => {
                if let Some(Some(slots)) = SLOTS.get() {
                    slots[index].owes.store(true, Ordering::Relaxed);
                }
            }
            watcher if watcher == index => {}
            watcher => {
                poke(watcher, earliest);
            }
        }
    }
    if finished {
        // Outside every lock, since dropping it may wake others, and free what holds the service's handle.
        let function = service.function.lock().take();
        drop(function);
    }
}
