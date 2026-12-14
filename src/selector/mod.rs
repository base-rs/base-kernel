// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! `KernelSelector`: Native's selector on our kernel.
//!
//! Each Native worker enters one `KernelDriver`. Its turn parks the worker's kernel thread until the deadline or the driver's waker, which unparks it: a wake-up from another CPU costs an interrupt only if that CPU has halted.
//!
//! The first driver owns the network shard, if the image has one: its turn polls the shard, and before parking asks the device to interrupt, so that a frame arriving meanwhile unparks it. Sockets and packet handles arrive with the next milestones; until then the selector has no operations, so closing it retires everything at once.

use base_kernel_system::shard::Shard;
use base_kernel_system::thread::{self, Thread, scheduler};
use base_scheduler_native::{Selector, SelectorDriver, SelectorWorker};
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
}

impl Wake for DriverShared {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        // Sequentially consistent with the worker's `thread` registration and its check of `woken`: either the worker sees `woken`, or this sees the thread to unpark.
        self.woken.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.get() {
            scheduler::unpark(thread);
        }
    }
}

/// Native's selector on our kernel.
pub struct KernelSelector {
    closed: Arc<AtomicBool>,
    drivers: Vec<Arc<DriverShared>>,
}

impl KernelSelector {
    /// A selector with one driver for each of `workers` Native workers. The first driver takes the network shard, if there is one.
    pub fn with_workers(workers: usize) -> (Self, Vec<KernelDriver>) {
        let mut shard = base_kernel_system::shard::take();
        let closed = Arc::new(AtomicBool::new(false));
        let drivers: Vec<Arc<DriverShared>> = (0..workers)
            .map(|_| {
                Arc::new(DriverShared {
                    woken: AtomicBool::new(false),
                    thread: OnceLock::new(),
                    closed: closed.clone(),
                })
            })
            .collect();
        let handles = drivers
            .iter()
            .map(|shared| KernelDriver {
                shared: shared.clone(),
                shard: shard.take(),
            })
            .collect();
        (Self { closed, drivers }, handles)
    }
}

impl Selector for KernelSelector {
    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        for driver in &self.drivers {
            driver.wake_by_ref();
        }
    }

    fn shutdown(&self) -> impl Future<Output = ()> + Send {
        self.close();
        // No operations exist yet, so nothing remains to retire.
        std::future::ready(())
    }
}

impl Drop for KernelSelector {
    fn drop(&mut self) {
        self.close();
    }
}

/// A movable driver, entered by one Native worker.
pub struct KernelDriver {
    shared: Arc<DriverShared>,
    shard: Option<Shard>,
}

impl SelectorDriver for KernelDriver {
    type Worker = KernelWorker;

    fn enter(self) -> KernelWorker {
        // Each driver is entered once, by its worker.
        let _ = self.shared.thread.set(thread::current());
        let mut shard = self.shard;
        if let Some(entered) = &mut shard
            && let Err(message) = entered.enter()
        {
            // Without interrupts the shard would answer only when the worker happened to turn.
            eprintln!("base-kernel: the network shard cannot run: {message}");
            shard = None;
        }
        KernelWorker {
            shared: self.shared,
            shard,
            _thread_bound: PhantomData,
        }
    }
}

/// An entered driver, on its worker's thread.
pub struct KernelWorker {
    shared: Arc<DriverShared>,
    shard: Option<Shard>,
    _thread_bound: PhantomData<*const ()>,
}

impl SelectorWorker for KernelWorker {
    fn waker(&self) -> Waker {
        Waker::from(self.shared.clone())
    }

    fn close(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
    }

    fn turn(&mut self, timeout: Option<Duration>) -> io::Result<bool> {
        let shared = &self.shared;
        let worked = self.shard.as_mut().is_some_and(Shard::poll);
        let woken = shared.woken.swap(false, Ordering::SeqCst);
        if worked || woken || timeout == Some(Duration::ZERO) {
            return Ok(shared.closed.load(Ordering::Acquire));
        }
        // Frames that arrived after the poll: poll again rather than park.
        if let Some(shard) = &mut self.shard
            && !shard.prepare_wait()
        {
            return Ok(shared.closed.load(Ordering::Acquire));
        }
        let deadline = timeout.map(|timeout| {
            base_kernel_system::time::monotonic_nanoseconds()
                .saturating_add(u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX))
        });
        // Returns early after a wake-up or a device interrupt, including one that raced the checks above, since `unpark` before `park` makes `park` return at once.
        scheduler::park(deadline);
        shared.woken.store(false, Ordering::SeqCst);
        if let Some(shard) = &mut self.shard {
            shard.finish_wait();
            shard.poll();
        }
        Ok(shared.closed.load(Ordering::Acquire))
    }
}
