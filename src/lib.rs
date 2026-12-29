// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A unikernel for Base's explicit scheduler capabilities.
//!
//! [`Scheduler`] composes Native's executor and timers, work stealing unless the program's options or the kernel parameter `placement=` choose exclusive placement ([`TaskPlacement`]), with [`KernelSelector`], one driver per worker, on our own kernel (`crates/system`), which linking this crate links. Images build for `x86_64-unknown-hermit`, whose standard library calls the kernel's `sys_*` functions.

pub use base_scheduler_native::{NativeExecutorOptions, TaskPlacement};
pub use resolver::{Dns, Exchange, Literals, NameResolver, ResolverContext, ResolverNetwork};

// Built for the host only for its tests.
#[cfg(any(target_os = "hermit", test))]
mod placement;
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
///
/// The kernel parameter `placement=work-stealing|exclusive`, the last of them, overrides `options.placement`, so that one image runs under either, and says so on standard error; a value that is neither fails with `ErrorKind::InvalidInput`.
#[cfg(target_os = "hermit")]
pub fn scheduler_with_resolver<R: NameResolver>(
    mut options: NativeExecutorOptions,
    resolver: R,
) -> std::io::Result<Scheduler<R>> {
    if let Some((placement, name)) = placement::parse(base_kernel_system::parameters())
        .map_err(|message| std::io::Error::new(std::io::ErrorKind::InvalidInput, message))?
    {
        eprintln!("base-kernel: {name} placement, as `placement={name}` asks");
        options.placement = placement;
    }
    let (selector, drivers) = KernelSelector::with_placement(
        options.worker_count,
        resolver,
        options.placement == TaskPlacement::Exclusive,
    );
    Scheduler::with_drivers(selector, drivers, options)
}
