//! A unikernel for Base's explicit scheduler capabilities.
//!
//! On Hermit (`x86_64-unknown-hermit`), [`Scheduler`] composes Native's work-stealing executor and timers with [`HermitSelector`], one readiness driver per worker over Hermit's sockets. Linking this crate links the Hermit kernel.

#[cfg(target_os = "hermit")]
use hermit as _;

#[cfg(target_os = "hermit")]
mod hermit_selector;

#[cfg(target_os = "hermit")]
pub use hermit_selector::{
    HermitDriver, HermitPacketReader, HermitPacketWriter, HermitSelector, HermitSocket,
    HermitStreamReader, HermitStreamWriter, HermitWorker,
};

pub use base_scheduler_native::NativeExecutorOptions;

/// Native's executor and timers over Hermit's sockets.
#[cfg(target_os = "hermit")]
pub type Scheduler = base_scheduler_native::NativeScheduler<HermitSelector>;

/// Create a scheduler with one Hermit readiness driver per Native worker.
#[cfg(target_os = "hermit")]
pub fn scheduler(options: NativeExecutorOptions) -> std::io::Result<Scheduler> {
    let (selector, drivers) = HermitSelector::with_workers(options.workers)?;
    Scheduler::with_drivers(selector, drivers, options)
}
