// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A unikernel for Base's explicit scheduler capabilities.
//!
//! [`Scheduler`] composes Native's work-stealing executor and timers with [`KernelSelector`], one driver per worker, on our own kernel (`crates/system`), which linking this crate links. Images build for `x86_64-unknown-hermit`, whose standard library calls the kernel's `sys_*` functions.

pub use base_scheduler_native::NativeExecutorOptions;
pub use resolver::{Dns, Exchange, Literals, NameResolver, ResolverContext, ResolverNetwork};

mod resolver;

#[cfg(target_os = "hermit")]
mod selector;

#[cfg(target_os = "hermit")]
pub use selector::{
    KernelDriver, KernelPacketReader, KernelPacketWriter, KernelSelector, KernelSignalSubscription,
    KernelSocket, KernelStreamReader, KernelStreamWriter, KernelWorker, raise,
};

/// Allocation goes straight to the kernel's heap, rather than through the standard library's system allocator.
#[cfg(target_os = "hermit")]
#[global_allocator]
static ALLOCATOR: base_kernel_system::memory::Allocator = base_kernel_system::memory::Allocator;

/// Native's executor and timers over our kernel, resolving names with `R` (see [`NameResolver`]).
#[cfg(target_os = "hermit")]
pub type Scheduler<R = Literals> = base_scheduler_native::NativeScheduler<KernelSelector<R>>;

/// Create a scheduler with one kernel driver per Native worker, resolving only IP literals, the absent name and `localhost`.
#[cfg(target_os = "hermit")]
pub fn scheduler(options: NativeExecutorOptions) -> std::io::Result<Scheduler> {
    scheduler_with_resolver(options, Literals)
}

/// Create a scheduler as `scheduler` does, resolving names with `resolver`.
#[cfg(target_os = "hermit")]
pub fn scheduler_with_resolver<R: NameResolver>(
    options: NativeExecutorOptions,
    resolver: R,
) -> std::io::Result<Scheduler<R>> {
    let (selector, drivers) = KernelSelector::with_resolver(options.worker_count, resolver);
    Scheduler::with_drivers(selector, drivers, options)
}
