//! `KernelSelector`: Native's selector on our kernel.
//!
//! Each Native worker enters one `KernelDriver`. Its turn parks the worker's kernel thread until the deadline or the driver's waker, which unparks it: a wake-up from another CPU costs an interrupt only if that CPU has halted. Sockets and packet handles arrive with the network milestones; until then the selector has no operations, so closing it retires everything at once.

use base_scheduler_native::{Selector, SelectorDriver, SelectorWorker};
use kernel::thread::{self, Thread, scheduler};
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
    /// A selector with one driver for each of `workers` Native workers.
    pub fn with_workers(workers: usize) -> (Self, Vec<KernelDriver>) {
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
}

impl SelectorDriver for KernelDriver {
    type Worker = KernelWorker;

    fn enter(self) -> KernelWorker {
        // Each driver is entered once, by its worker.
        let _ = self.shared.thread.set(thread::current());
        KernelWorker {
            shared: self.shared,
            _thread_bound: PhantomData,
        }
    }
}

/// An entered driver, on its worker's thread.
pub struct KernelWorker {
    shared: Arc<DriverShared>,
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
        if !shared.woken.swap(false, Ordering::SeqCst) && timeout != Some(Duration::ZERO) {
            let deadline = timeout.map(|timeout| {
                kernel::time::monotonic_nanoseconds()
                    .saturating_add(u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX))
            });
            // Returns early after a wake-up, including one that raced this check, since `unpark` before `park` makes `park` return at once.
            scheduler::park(deadline);
            shared.woken.store(false, Ordering::SeqCst);
        }
        Ok(shared.closed.load(Ordering::Acquire))
    }
}
