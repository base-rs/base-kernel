//! A unikernel for Base's explicit scheduler capabilities.
//!
//! By default, [`Scheduler`] composes Native's work-stealing executor and timers with [`KernelSelector`], one driver per worker, on our own kernel (`crates/kernel`). With the `hermit` feature it is the proof of concept instead: [`HermitSelector`] over the Hermit kernel's sockets, which linking this crate then links.

#[cfg(all(target_os = "hermit", feature = "kernel", feature = "hermit"))]
compile_error!(
    "the `kernel` and `hermit` features select different kernels: build Hermit with `--no-default-features --features hermit`"
);

pub use base_scheduler_native::NativeExecutorOptions;

#[cfg(all(target_os = "hermit", feature = "kernel"))]
mod selector;

#[cfg(all(target_os = "hermit", feature = "kernel"))]
pub use selector::{KernelDriver, KernelSelector, KernelWorker};

/// Allocation goes straight to the kernel's heap, rather than through the standard library's system allocator.
#[cfg(all(target_os = "hermit", feature = "kernel"))]
#[global_allocator]
static ALLOCATOR: kernel::memory::Allocator = kernel::memory::Allocator;

/// Native's executor and timers over our kernel.
#[cfg(all(target_os = "hermit", feature = "kernel"))]
pub type Scheduler = base_scheduler_native::NativeScheduler<KernelSelector>;

/// Create a scheduler with one kernel driver per Native worker.
#[cfg(all(target_os = "hermit", feature = "kernel"))]
pub fn scheduler(options: NativeExecutorOptions) -> std::io::Result<Scheduler> {
    let (selector, drivers) = KernelSelector::with_workers(options.workers);
    Scheduler::with_drivers(selector, drivers, options)
}

#[cfg(all(target_os = "hermit", feature = "hermit"))]
use hermit as _;

#[cfg(all(target_os = "hermit", feature = "hermit"))]
mod hermit_selector;

#[cfg(all(target_os = "hermit", feature = "hermit"))]
pub use hermit_selector::{
    HermitDriver, HermitPacketReader, HermitPacketWriter, HermitSelector, HermitSocket,
    HermitStreamReader, HermitStreamWriter, HermitWorker,
};

/// Native's executor and timers over Hermit's sockets.
#[cfg(all(target_os = "hermit", feature = "hermit"))]
pub type Scheduler = base_scheduler_native::NativeScheduler<HermitSelector>;

/// Create a scheduler with one Hermit readiness driver per Native worker.
#[cfg(all(target_os = "hermit", feature = "hermit"))]
pub fn scheduler(options: NativeExecutorOptions) -> std::io::Result<Scheduler> {
    let (selector, drivers) = HermitSelector::with_workers(options.workers)?;
    Scheduler::with_drivers(selector, drivers, options)
}
