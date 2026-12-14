// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A unikernel for Base's explicit scheduler capabilities.
//!
//! [`Scheduler`] composes Native's work-stealing executor and timers with [`KernelSelector`], one driver per worker, on our own kernel (`crates/system`), which linking this crate links. Images build for `x86_64-unknown-hermit`, whose standard library calls the kernel's `sys_*` functions.

pub use base_scheduler_native::NativeExecutorOptions;

#[cfg(target_os = "hermit")]
mod selector;

#[cfg(target_os = "hermit")]
pub use selector::{
    KernelDriver, KernelPacketReader, KernelPacketWriter, KernelSelector, KernelSocket,
    KernelStreamReader, KernelStreamWriter, KernelWorker,
};

/// Allocation goes straight to the kernel's heap, rather than through the standard library's system allocator.
#[cfg(target_os = "hermit")]
#[global_allocator]
static ALLOCATOR: base_kernel_system::memory::Allocator = base_kernel_system::memory::Allocator;

/// Native's executor and timers over our kernel.
#[cfg(target_os = "hermit")]
pub type Scheduler = base_scheduler_native::NativeScheduler<KernelSelector>;

/// Create a scheduler with one kernel driver per Native worker.
#[cfg(target_os = "hermit")]
pub fn scheduler(options: NativeExecutorOptions) -> std::io::Result<Scheduler> {
    let (selector, drivers) = KernelSelector::with_workers(options.workers);
    Scheduler::with_drivers(selector, drivers, options)
}
