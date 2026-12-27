// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Native's stall monitor, run as a kernel service (`base_kernel_system::thread::service`): each pass on whichever CPU is idle, rather than on a thread of its own, which would run only while the worker placed on the same CPU blocked. A pass may come up to 50 microseconds after the time the last one asked for while any CPU is idle, against the millisecond the monitor allows a stall; while every CPU is busy, it waits for one to be idle, so a machine saturated with work forgoes rescue (base-scheduler's `design/stall-rescue.md`, decision 17).

use base_kernel_system::thread::service::{self, Handle, Next};
use base_kernel_system::time;
use base_scheduler_native::{MonitorHost, MonitorWait};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::task::{Wake, Waker};

pub(crate) struct KernelMonitorHost;

impl MonitorHost for KernelMonitorHost {
    fn start(
        self: Box<Self>,
        mut pass: Box<dyn FnMut() -> MonitorWait + Send>,
    ) -> io::Result<Waker> {
        let handle = service::start(move || {
            // A pass that unwinds is called no more, as the monitor's own thread would end; the service then drops it.
            match catch_unwind(AssertUnwindSafe(&mut pass)) {
                Ok(MonitorWait::After(wait)) => Next::At(
                    time::monotonic_nanoseconds()
                        .saturating_add(u64::try_from(wait.as_nanos()).unwrap_or(u64::MAX)),
                ),
                Ok(MonitorWait::UntilWoken) => Next::Woken,
                Ok(MonitorWait::Finished) | Err(_) => Next::Finished,
            }
        })
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::OutOfMemory,
                "no memory for the kernel's service threads",
            )
        })?;
        Ok(Waker::from(Arc::new(MonitorWake(handle))))
    }
}

struct MonitorWake(Handle);

impl Wake for MonitorWake {
    fn wake(self: Arc<Self>) {
        self.0.wake();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.wake();
    }
}
