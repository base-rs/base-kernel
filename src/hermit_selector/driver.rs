//! Per-worker readiness drivers over Hermit's `poll`.
//!
//! Each Native worker enters one driver. An operation that would block registers a one-shot readiness wait with the driver that owns its descriptor. The driver's turn polls every registered descriptor with its eventfd, marks the ready ones and wakes their tasks.

use super::sys;
use base_scheduler_native::{SelectorDriver, SelectorWorker};
use std::{
    collections::HashMap,
    future::Future,
    io,
    marker::PhantomData,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Wake, Waker},
    time::Duration,
};

struct Registration {
    fd: i32,
    events: i16,
    waker: Waker,
    ready: bool,
}

#[derive(Default)]
struct Registry {
    registrations: HashMap<u64, Registration>,
    next_key: u64,
    /// Whether the driver may be blocked in `poll`, so that a new registration must interrupt it.
    waiting: bool,
}

/// State shared between a driver, its waits and its wakers.
pub(crate) struct DriverShared {
    eventfd: i32,
    registry: Mutex<Registry>,
    closed: Arc<AtomicBool>,
}

impl DriverShared {
    pub(crate) fn new(closed: Arc<AtomicBool>) -> io::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            eventfd: sys::eventfd()?,
            registry: Mutex::default(),
            closed,
        }))
    }

    /// Wake every wait so that it observes closure, and interrupt the driver.
    pub(crate) fn close(&self) {
        let wakers: Vec<Waker> = {
            let mut registry = self.registry.lock().unwrap();
            registry
                .registrations
                .values_mut()
                .map(|registration| {
                    registration.ready = true;
                    registration.waker.clone()
                })
                .collect()
        };
        wakers.into_iter().for_each(Waker::wake);
        sys::eventfd_signal(self.eventfd);
    }
}

impl Drop for DriverShared {
    fn drop(&mut self) {
        sys::close(self.eventfd).ok();
    }
}

/// Interrupts the driver's `poll`. The eventfd stays readable until the next turn drains it, so a wake that races the driver's preparation to wait is not lost.
impl Wake for DriverShared {
    fn wake(self: Arc<Self>) {
        sys::eventfd_signal(self.eventfd);
    }

    fn wake_by_ref(self: &Arc<Self>) {
        sys::eventfd_signal(self.eventfd);
    }
}

fn closed_error() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the Hermit selector is closed")
}

/// One readiness wait for `events` on `fd`. Dropping it removes its registration.
pub(crate) struct Readiness {
    driver: Arc<DriverShared>,
    fd: i32,
    events: i16,
    key: Option<u64>,
}

impl Readiness {
    pub(crate) fn new(driver: Arc<DriverShared>, fd: i32, events: i16) -> Self {
        Self {
            driver,
            fd,
            events,
            key: None,
        }
    }
}

impl Future for Readiness {
    type Output = io::Result<()>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let mut registry = this.driver.registry.lock().unwrap();
        if this.driver.closed.load(Ordering::Acquire) {
            if let Some(key) = this.key.take() {
                registry.registrations.remove(&key);
            }
            return Poll::Ready(Err(closed_error()));
        }
        match this.key {
            Some(key) => match registry.registrations.get_mut(&key) {
                Some(registration) if !registration.ready => {
                    registration.waker.clone_from(context.waker());
                    Poll::Pending
                }
                _ => {
                    registry.registrations.remove(&key);
                    this.key = None;
                    Poll::Ready(Ok(()))
                }
            },
            None => {
                let key = registry.next_key;
                registry.next_key += 1;
                registry.registrations.insert(
                    key,
                    Registration {
                        fd: this.fd,
                        events: this.events,
                        waker: context.waker().clone(),
                        ready: false,
                    },
                );
                this.key = Some(key);
                if registry.waiting {
                    sys::eventfd_signal(this.driver.eventfd);
                }
                Poll::Pending
            }
        }
    }
}

impl Drop for Readiness {
    fn drop(&mut self) {
        if let Some(key) = self.key {
            self.driver
                .registry
                .lock()
                .unwrap()
                .registrations
                .remove(&key);
        }
    }
}

/// A movable driver, entered by one Native worker.
pub struct HermitDriver {
    pub(crate) shared: Arc<DriverShared>,
}

impl SelectorDriver for HermitDriver {
    type Worker = HermitWorker;

    fn enter(self) -> HermitWorker {
        HermitWorker {
            shared: self.shared,
            fds: Vec::new(),
            keys: Vec::new(),
            _thread_bound: PhantomData,
        }
    }
}

/// An entered driver, polling on its worker's thread.
pub struct HermitWorker {
    shared: Arc<DriverShared>,
    fds: Vec<sys::pollfd>,
    keys: Vec<u64>,
    _thread_bound: PhantomData<*const ()>,
}

/// Round a wait up to whole milliseconds, which is `poll`'s resolution, so that timers never fire early.
fn timeout_milliseconds(timeout: Option<Duration>) -> i32 {
    match timeout {
        None => -1,
        Some(timeout) => {
            let milliseconds = timeout.as_nanos().div_ceil(1_000_000);
            i32::try_from(milliseconds).unwrap_or(i32::MAX)
        }
    }
}

impl SelectorWorker for HermitWorker {
    fn waker(&self) -> Waker {
        Waker::from(self.shared.clone())
    }

    fn close(&mut self) {
        self.shared.close();
    }

    fn turn(&mut self, timeout: Option<Duration>) -> io::Result<bool> {
        let blocking = timeout != Some(Duration::ZERO);
        self.fds.clear();
        self.keys.clear();
        self.fds.push(sys::pollfd {
            fd: self.shared.eventfd,
            events: sys::POLLIN,
            revents: 0,
        });
        {
            let mut registry = self.shared.registry.lock().unwrap();
            for (key, registration) in &registry.registrations {
                if !registration.ready {
                    self.fds.push(sys::pollfd {
                        fd: registration.fd,
                        events: registration.events,
                        revents: 0,
                    });
                    self.keys.push(*key);
                }
            }
            // Registrations made after this point interrupt the wait through the eventfd.
            registry.waiting = blocking;
        }

        let result = sys::poll(&mut self.fds, timeout_milliseconds(timeout));

        let mut wakers = Vec::new();
        {
            let mut registry = self.shared.registry.lock().unwrap();
            registry.waiting = false;
            if matches!(result, Ok(count) if count > 0) {
                for (fd, key) in self.fds[1..].iter().zip(&self.keys) {
                    if fd.revents == 0 {
                        continue;
                    }
                    // A registration dropped during the wait is no longer present.
                    if let Some(registration) = registry.registrations.get_mut(key) {
                        registration.ready = true;
                        wakers.push(registration.waker.clone());
                    }
                }
            }
        }
        if self.fds[0].revents != 0 {
            sys::eventfd_drain(self.shared.eventfd);
        }
        wakers.into_iter().for_each(Waker::wake);

        match result {
            Ok(_) => Ok(self.shared.closed.load(Ordering::Acquire)),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(false),
            Err(error) => Err(error),
        }
    }
}
