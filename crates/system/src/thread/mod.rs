// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Threads: creation, exit, joining and sleeping. Scheduling is in `scheduler`, futexes in `futex`, stacks in `stack`, and work for whichever CPU is idle in `service`.

pub mod futex;
pub mod scheduler;
pub mod service;
pub mod stack;

use crate::arch::switch;
use crate::tls::ThreadLocals;
use crate::{cpu, memory, time};
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use core::alloc::Layout;
use core::cell::{Cell, UnsafeCell};
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use hermit_abi::Tid;
use spin::Mutex;
use stack::Stack;

/// The stack of each CPU's idle loop, which also runs timers and frees exited threads.
const IDLE_STACK_SIZE: usize = 64 * 1024;

pub struct Thread {
    pub(crate) id: Tid,
    /// The CPU this thread runs on, the only one that ever runs it.
    pub(crate) cpu: usize,
    /// `scheduler::RUNNING`, `PARKED` or `NOTIFIED`.
    pub(crate) state: AtomicU8,
    /// The saved stack pointer while switched away; only this thread's CPU accesses it.
    pub(crate) stack_pointer: UnsafeCell<u64>,
    /// The deadline of this thread's entry in its CPU's timed waits, if it has one: kept from one `scheduler::park` to the next, rather than taken out as it wakes, so that a park for the same deadline touches neither the entry nor the queue's lock. Changed only on the thread's CPU; the entry is changed with it, under its queue's lock.
    pub(crate) timer: Cell<Option<u64>>,
    pub(crate) tls: ThreadLocals,
    /// The function and argument a new thread starts with, taken when it first runs.
    start: Cell<Option<(extern "C" fn(usize), usize)>>,
    join: Arc<Join>,
    /// `None` for the main thread, which runs on the boot stack.
    _stack: Option<Stack>,
}

// SAFETY: `stack_pointer`, `timer` and `start` are accessed only by the thread's own CPU; the thread-locals are used only by the thread; everything else is synchronized.
unsafe impl Send for Thread {}
unsafe impl Sync for Thread {}

/// What a joining thread waits for; outlives the thread.
#[derive(Default)]
struct Join {
    exited: AtomicBool,
    joiner: Mutex<Option<Arc<Thread>>>,
}

static JOINS: Mutex<BTreeMap<Tid, Arc<Join>>> = Mutex::new(BTreeMap::new());
static NEXT_ID: AtomicU32 = AtomicU32::new(1);
/// Round-robin placement, starting after the boot CPU, where the main thread runs.
static NEXT_CPU: AtomicUsize = AtomicUsize::new(1);

/// The running thread.
pub fn current() -> Arc<Thread> {
    let thread = cpu::current().current.get();
    // SAFETY: The running thread is kept alive by its CPU's idle loop (or, for the main thread, by `start_main`), and `current` is only called by threads.
    unsafe {
        Arc::increment_strong_count(thread);
        Arc::from_raw(thread)
    }
}

/// A heap-allocated stack for a CPU's idle loop: its 16-byte aligned top.
pub fn idle_stack() -> Option<u64> {
    let stack = memory::allocate(Layout::from_size_align(IDLE_STACK_SIZE, 16).ok()?);
    (!stack.is_null()).then(|| stack as u64 + IDLE_STACK_SIZE as u64)
}

/// Make the code running on the boot CPU the main thread, with `tls` as its thread-locals, and prepare the boot CPU's idle loop for when it first blocks.
///
/// # Safety
/// Call once, on the boot CPU, after `cpu::enter`.
pub unsafe fn start_main(tls: ThreadLocals) -> Result<(), &'static str> {
    let cpu = cpu::current();
    let top = idle_stack().ok_or("out of memory for the idle stack")?;
    // SAFETY: A fresh stack, used only by this CPU's idle loop.
    unsafe {
        *cpu.idle_stack_pointer.get() = switch::initial_stack(top, scheduler::idle_entry, cpu.index)
    };
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let join = Arc::new(Join::default());
    JOINS.lock().insert(id, join.clone());
    let thread = Arc::new(Thread {
        id,
        cpu: cpu.index,
        state: AtomicU8::new(scheduler::RUNNING),
        stack_pointer: UnsafeCell::new(0),
        timer: Cell::new(None),
        tls,
        start: Cell::new(None),
        join,
        _stack: None,
    });
    // SAFETY: The main thread's thread-locals live as long as it does.
    unsafe { thread.tls.activate() };
    // The main thread never exits (its return ends the program), so this reference is never released.
    cpu.current.set(Arc::into_raw(thread));
    Ok(())
}

/// Create a thread running `function(argument)` with a stack of at least `stack_size` bytes, on CPU `core` (modulo the CPU count) or, if negative, the next CPU in turn. Returns `None` if memory is exhausted.
pub fn spawn(
    function: extern "C" fn(usize),
    argument: usize,
    stack_size: usize,
    core: isize,
) -> Option<Tid> {
    let count = cpu::count();
    let cpu = match usize::try_from(core) {
        Ok(core) => core % count,
        Err(_) => NEXT_CPU.fetch_add(1, Ordering::Relaxed) % count,
    };
    let stack = Stack::new(stack_size)?;
    let tls = ThreadLocals::new()?;
    // SAFETY: A fresh stack, used only by this thread.
    let stack_pointer = unsafe { switch::initial_stack(stack.top(), thread_entry, 0) };
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let join = Arc::new(Join::default());
    JOINS.lock().insert(id, join.clone());
    scheduler::enqueue(Arc::new(Thread {
        id,
        cpu,
        state: AtomicU8::new(scheduler::RUNNING),
        stack_pointer: UnsafeCell::new(stack_pointer),
        timer: Cell::new(None),
        tls,
        start: Cell::new(Some((function, argument))),
        join,
        _stack: Some(stack),
    }));
    Some(id)
}

extern "C" fn thread_entry(_: usize) -> ! {
    let thread = current();
    let start = thread.start.take();
    drop(thread);
    if let Some((function, argument)) = start {
        function(argument);
    }
    exit()
}

/// End the running thread, waking the thread joining it.
fn exit() -> ! {
    let thread = current();
    thread.join.exited.store(true, Ordering::Release);
    let joiner = thread.join.joiner.lock().take();
    if let Some(joiner) = joiner {
        scheduler::unpark(&joiner);
    }
    // Its timed wait, kept from its last park, would keep it until the deadline.
    scheduler::cancel_timer();
    let pointer = Arc::as_ptr(&thread);
    // The idle loop holds the last reference, and drops it once this thread's stack is no longer in use.
    drop(thread);
    // SAFETY: The idle loop keeps the thread alive until the switch completes.
    scheduler::switch_to_idle(unsafe { &*pointer });
    unreachable!("an exited thread was resumed");
}

/// Wait for thread `id` to exit. Returns `false` if there is no such thread, or it was already joined.
pub fn join(id: Tid) -> bool {
    let Some(join) = JOINS.lock().get(&id).cloned() else {
        return false;
    };
    let thread = current();
    while !join.exited.load(Ordering::Acquire) {
        *join.joiner.lock() = Some(thread.clone());
        // `exit` sets `exited` before taking the joiner, so if it took nothing, this sees `exited`.
        if join.exited.load(Ordering::Acquire) {
            break;
        }
        scheduler::park(None);
    }
    join.joiner.lock().take();
    JOINS.lock().remove(&id);
    true
}

/// Sleep until the monotonic clock reaches `deadline`.
pub fn sleep_until(deadline: u64) {
    while time::monotonic_nanoseconds() < deadline {
        scheduler::park(Some(deadline));
    }
}
