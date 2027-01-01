// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! `KernelSelector`: Native's selector on our kernel.
//!
//! Each Native worker enters one `KernelDriver`. Its turn parks the worker's kernel thread until the deadline or the driver's waker, which unparks it: a wake-up from another CPU costs an interrupt only if that CPU has halted.
//!
//! The drivers own the network's shards between them, driver `i` of `n` those whose index divided by `n` leaves `i`: its turn polls each shard's queue pair for frames and the shard's timers, and before parking asks the queue pairs to interrupt, so that a frame arriving meanwhile unparks it. A worker that owns shards declares itself affine to Native, which then leaves the tasks its turns wake on it, unless it stalls: those tasks' connections are in its shards, and run elsewhere they would contend for the shards' locks.
//!
//! Under Native's exclusive placement (`TaskPlacement::Exclusive`, which `KernelSelector::with_placement` is told of), a task never leaves the worker it is queued on, and one woken in a worker's turn moves to that worker for good: so each turn fires only its own worker's selector timers (`resolving`) and those that threads other than workers registered, and a worker's timers wait for it while it is held, and wake no other driver. One that a thread other than a worker registered, such as a root future, wakes every driver if it is earlier than every other such timer, whatever workers' timers are overdue. Under work stealing, the default, every turn fires every due timer, as whichever worker is free first should.
//!
//! Names resolve through a `NameResolver` chosen as the selector's type parameter (`resolver`), `Literals` by default.
//!
//! Sockets (`socket`) and their packet and stream handles (`packet`, `stream`) operate on the kernel's network directly, from any worker: an operation runs as far as it can under its socket's shard's lock, and otherwise waits for its socket's waker. TCP over loopback is delivered within the operation that sends it. Owned stream output belongs to its socket once submitted, which releases it when it is copied for sending, or acknowledged if it was taken whole, abandoned by its writer, or closed with the socket; a stream reader keeps its registration for its next read between reads, a clone of its task's waker that wakes the task once if data comes first, and is forgotten when the reader is closed or dropped; other operations retain no storage beyond their own futures, so closing the selector retires everything at once.

mod monitor;
mod packet;
mod resolving;
mod signals;
mod socket;
mod stream;

use crate::resolver::{self, Literals, NameResolver};
pub use packet::{KernelPacketReader, KernelPacketWriter};
pub use signals::{KernelSignalSubscription, raise};
pub use socket::KernelSocket;
pub use stream::{KernelStreamReader, KernelStreamWriter};

use base_kernel_system::network;
use base_kernel_system::thread::{self, Thread, scheduler};
use base_scheduler::HeapBufferPool;
use base_scheduler_native::{Selector, SelectorDriver, SelectorWorker, TaskPlacement};
use std::cell::Cell;
use std::future::Future;
use std::io;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Wake, Waker};
use std::time::Duration;

/// State shared between a driver, its waker and the selector.
struct DriverShared {
    /// Set by the waker; the next turn consumes it and returns.
    woken: AtomicBool,
    /// The worker's kernel thread, once it has entered the driver.
    thread: OnceLock<Arc<Thread>>,
    closed: Arc<AtomicBool>,
    /// The selector's timers, which every driver's turn fires, or, under exclusive placement, its own worker's and those of threads that are not workers.
    timers: Arc<resolving::Timers>,
}

thread_local! {
    /// The worker that has entered a driver on this thread: its selector's timers, by address, and its index.
    static ENTERED: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}

/// The index of the worker on this thread among the drivers of the selector whose timers are `timers`, if it is one of them.
fn worker_of(timers: &resolving::Timers) -> Option<usize> {
    let timers = std::ptr::from_ref(timers) as usize;
    ENTERED
        .get()
        .and_then(|(entered, index)| (entered == timers).then_some(index))
}

impl Wake for DriverShared {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        // Sequentially consistent with the worker's `thread` registration and its check of `woken`: either the worker sees `woken`, or this sees the thread to unpark.
        // Loom models this wake and the turn's park (`selector_waker` in `crates/thread/src/park/loom.rs`): update it with either.
        self.woken.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.get() {
            scheduler::unpark(thread);
        }
    }
}

/// Buffers in the default pool that owned packet reads share, each large enough for any datagram over loopback.
const DEFAULT_POOL_BUFFERS: usize = 64;
const DEFAULT_POOL_BUFFER_SIZE: usize = 64 * 1024;

/// Native's selector on our kernel, resolving names with `R`.
pub struct KernelSelector<R = Literals> {
    core: Core,
    resolver: R,
}

/// What a selector's sockets and handles need of it, whatever its resolver.
pub(crate) struct Core {
    closed: Arc<AtomicBool>,
    drivers: Vec<Arc<DriverShared>>,
    default_pool: OnceLock<HeapBufferPool>,
    timers: Arc<resolving::Timers>,
}

impl KernelSelector {
    /// A selector with one driver for each of `workers` Native workers, which own the network's shards between them, resolving only literal addresses and `localhost`.
    pub fn with_workers(workers: usize) -> (Self, Vec<KernelDriver>) {
        Self::with_resolver(workers, Literals)
    }
}

impl<R: NameResolver> KernelSelector<R> {
    /// A selector as `with_workers` makes, resolving names with `resolver`, for Native's work-stealing placement only: a program that builds its scheduler with `NativeScheduler::with_drivers` under `TaskPlacement::Exclusive` makes its selector with `with_placement` instead, since Native does not tell the drivers its placement, and timers fired by the work-stealing rule would move tasks between workers.
    pub fn with_resolver(workers: usize, resolver: R) -> (Self, Vec<KernelDriver>) {
        Self::with_placement(workers, resolver, TaskPlacement::WorkStealing)
    }

    /// A selector as `with_resolver` makes, for Native's `placement`, which must be the one the scheduler's options give (`NativeExecutorOptions::placement`; `crate::scheduler_with_resolver` makes both from them). Under exclusive placement, each driver's turn fires only its own worker's selector timers and those that threads other than workers registered: fired in another worker's turn, a timer's task would move to that worker for good.
    pub fn with_placement(
        workers: usize,
        resolver: R,
        placement: TaskPlacement,
    ) -> (Self, Vec<KernelDriver>) {
        let closed = Arc::new(AtomicBool::new(false));
        let timers = Arc::new(resolving::Timers::new(workers, placement));
        let drivers: Vec<Arc<DriverShared>> = (0..workers)
            .map(|_| {
                Arc::new(DriverShared {
                    woken: AtomicBool::new(false),
                    thread: OnceLock::new(),
                    closed: closed.clone(),
                    timers: timers.clone(),
                })
            })
            .collect();
        let handles = drivers
            .iter()
            .enumerate()
            .map(|(index, shared)| KernelDriver {
                shared: shared.clone(),
                index,
                shards: (index..network::count()).step_by(workers.max(1)).collect(),
            })
            .collect();
        (
            Self {
                core: Core {
                    closed,
                    drivers,
                    default_pool: OnceLock::new(),
                    timers,
                },
                resolver,
            },
            handles,
        )
    }
}

impl Core {
    pub(crate) fn check_open(&self) -> io::Result<()> {
        if self.closed.load(Ordering::Acquire) {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the selector is closed",
            ))
        } else {
            Ok(())
        }
    }

    /// The shared pool for owned reads, allocated on first use.
    pub(crate) fn default_pool(&self) -> io::Result<HeapBufferPool> {
        if let Some(pool) = self.default_pool.get() {
            return Ok(pool.clone());
        }
        let pool = HeapBufferPool::new(DEFAULT_POOL_BUFFERS, DEFAULT_POOL_BUFFER_SIZE)?;
        Ok(self.default_pool.get_or_init(|| pool).clone())
    }

    /// Wake every driver, so that each parks again, for a timer earlier than it parked for: whichever is free first fires it.
    pub(crate) fn wake_drivers(&self) {
        for driver in &self.drivers {
            driver.wake_by_ref();
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        for driver in &self.drivers {
            driver.wake_by_ref();
        }
        // Pending reads look again and find the selector closed. Readers of other selectors' sockets look again too, find nothing new, and wait again.
        for shard in 0..network::count() {
            let mut wakers = network::with(shard, |network| network.stack().take_all_waiters());
            network::wake(&mut wakers);
        }
    }
}

impl<R: NameResolver> Selector for KernelSelector<R> {
    fn close(&self) {
        self.core.close();
    }

    fn shutdown(&self) -> impl Future<Output = ()> + Send {
        self.close();
        // Owned output belongs to sockets, which release it as it is copied, abandoned or closed; nothing else outlives its future.
        std::future::ready(())
    }
}

impl<R: NameResolver> base_scheduler::AddressResolution for KernelSelector<R> {
    type Addresses = Vec<base_scheduler::AddressInfo>;

    async fn address_resolve(
        &self,
        name: Option<&str>,
        service: base_scheduler::AddressService<'_>,
        hints: base_scheduler::AddressHints,
        cancellation: &base_scheduler::Cancellation,
    ) -> base_scheduler::OperationResult<Self::Addresses> {
        let network = resolving::KernelNetwork { core: &self.core };
        let context = resolver::ResolverContext::new(&self.core.closed, &network);
        resolver::address_resolve(&self.resolver, &context, name, service, hints, cancellation)
            .await
    }
}

impl<R> Drop for KernelSelector<R> {
    fn drop(&mut self) {
        self.core.close();
    }
}

/// A movable driver, entered by one Native worker.
pub struct KernelDriver {
    shared: Arc<DriverShared>,
    /// Its worker's index, as Native gives worker `i` driver `i`.
    index: usize,
    /// The network shards this driver owns.
    shards: Vec<usize>,
}

impl SelectorDriver for KernelDriver {
    type Worker = KernelWorker;

    fn enter(self) -> KernelWorker {
        // Each driver is entered once, by its worker.
        let _ = self.shared.thread.set(thread::current());
        // Without interrupts a queue pair would be polled only when the worker happened to turn. Messages are printed once the shard's lock is released.
        let shards = self
            .shards
            .into_iter()
            .filter(|&shard| {
                let entered = network::lock(shard).enter();
                if let Err(message) = entered {
                    eprintln!("base-kernel: network shard {shard} cannot run: {message}");
                }
                entered.is_ok()
            })
            .collect();
        ENTERED.set(Some((
            Arc::as_ptr(&self.shared.timers) as usize,
            self.index,
        )));
        KernelWorker {
            shared: self.shared,
            index: self.index,
            shards,
            wakers: Vec::new(),
            _thread_bound: PhantomData,
        }
    }

    // Native's stall monitor runs as a kernel service, on whichever CPU is idle (`monitor`).
    fn monitor_host(&self) -> Option<Box<dyn base_scheduler_native::MonitorHost>> {
        Some(Box::new(monitor::KernelMonitorHost))
    }
}

/// An entered driver, on its worker's thread.
pub struct KernelWorker {
    shared: Arc<DriverShared>,
    /// Its worker's index, whose selector timers its turns fire under exclusive placement.
    index: usize,
    /// The network shards whose queue pairs this worker polls.
    shards: Vec<usize>,
    /// Readers to wake once a shard's lock is released.
    wakers: Vec<Waker>,
    _thread_bound: PhantomData<*const ()>,
}

/// The thread is a worker no more: its timers are no worker's, and their selector's address may be another's later.
impl Drop for KernelWorker {
    fn drop(&mut self) {
        let timers = Arc::as_ptr(&self.shared.timers) as usize;
        if ENTERED.get().is_some_and(|(entered, _)| entered == timers) {
            ENTERED.set(None);
        }
    }
}

impl KernelWorker {
    /// Poll the shards' queue pairs, waking readers whose datagrams arrived, dealing with their interrupts as `wait` says (see `network::Wait`). Returns whether there was work, frames arrived or tasks woken, and with `Wait::Prepare`, the earliest of the stacks' next timers. With it, every shard's interrupts are asked for unless there was work, when those asked for are stopped again, since the owner polls again rather than park.
    ///
    /// A wake is work even without frames, as transmit room, a stack's timer or a frame another shard handed on makes: Native takes a wake of a task of the worker's own, during its turn, as a task queued and the worker's `sleeping` cleared, with no unpark, so that a turn that parked after it would leave the task until the next interrupt or deadline.
    fn poll_network(&mut self, wait: network::Wait) -> (bool, Option<u64>) {
        let mut worked = false;
        let mut deadline = None;
        // The shards before the one with work, whose interrupts were asked for.
        let mut prepared = 0;
        for &shard in &self.shards {
            // Once one has work, the others need no interrupts asked for.
            let wait = if worked && wait == network::Wait::Prepare {
                network::Wait::Neither
            } else {
                wait
            };
            match network::poll(shard, &mut self.wakers, wait) {
                network::Polled::Received => worked = true,
                network::Polled::Nothing => {}
                network::Polled::Prepared(next) => {
                    prepared += 1;
                    deadline = earlier(deadline, next);
                }
            }
            worked |= !self.wakers.is_empty();
            network::wake(&mut self.wakers);
        }
        if worked {
            for &shard in &self.shards[..prepared] {
                network::lock(shard).finish_wait();
            }
        }
        (worked, deadline)
    }
}

/// The earlier of two deadlines, either of which may be none.
fn earlier(first: Option<u64>, second: Option<u64>) -> Option<u64> {
    match (first, second) {
        (Some(first), Some(second)) => Some(first.min(second)),
        (first, second) => first.or(second),
    }
}

impl SelectorWorker for KernelWorker {
    fn waker(&self) -> Waker {
        Waker::from(self.shared.clone())
    }

    fn close(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
    }

    /// A worker that owns network shards keeps the tasks its turns wake: their connections are in its shards, whose locks a task on another CPU would contend for. Native takes them from it only if it stalls.
    fn affine(&self) -> bool {
        !self.shards.is_empty()
    }

    fn turn(&mut self, timeout: Option<Duration>) -> io::Result<bool> {
        let shared = self.shared.clone();
        let now = base_kernel_system::time::monotonic_nanoseconds();
        // The selector's timers that are due: their tasks are work, which the turn returns to.
        let (fired, timer) = shared.timers.fire(now, self.index);
        // A wake after this, as the shards are polled, unparks the worker too, which makes `park` return at once.
        // Loom models this take of `woken`, the park and the clearing after it (`selector_waker` in `crates/thread/src/park/loom.rs`): update it with them.
        let woken = shared.woken.swap(false, Ordering::SeqCst);
        let waiting = !(fired || woken || timeout == Some(Duration::ZERO));
        // Polled and, if the worker is to park, the interrupts asked for in the same hold of each shard's lock.
        let (worked, stacks) = self.poll_network(if waiting {
            network::Wait::Prepare
        } else {
            network::Wait::Neither
        });
        if !waiting || worked {
            return Ok(shared.closed.load(Ordering::Acquire));
        }
        let timeout = timeout.map(|timeout| {
            now.saturating_add(u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX))
        });
        // Wake for the stacks' timers, such as ARP retries, too.
        let deadline = earlier(earlier(timeout, timer), stacks);
        // Returns early after a wake-up or a device interrupt, including one that raced the checks above, since `unpark` before `park` makes `park` return at once.
        scheduler::park(deadline);
        shared.woken.store(false, Ordering::SeqCst);
        // Interrupts stopped and the shards polled in the same hold of each one's lock.
        self.poll_network(network::Wait::Finish);
        Ok(shared.closed.load(Ordering::Acquire))
    }
}
