// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! The protocols by which base-kernel's threads block and are woken: a thread's park and unpark ([`park`]), a futex wait's giving back of the unpark it may have taken ([`futex`]), and the idle states by which giving a CPU work, or asking its idle loop for something, knows whether to interrupt it ([`idle`]).
//!
//! The kernel (`base-kernel-system`) compiles to nothing off its target, so these live here, `no_std` and independent of it: they build and test on the host, and Loom checks them, its models beside each (`park::loom`, `futex::loom` and `idle::loom`), built with `RUSTFLAGS="--cfg loom"`, which puts Loom's atomics in place of core's (`sync`). Each function works on the kernel's own words through [`AtomicState`] and is inlined, so that the kernel's code is as it was before they moved here.

#![no_std]

#[cfg(test)]
extern crate std;

mod atomic_state;
pub mod futex;
pub mod idle;
pub mod park;
mod sync;
// Ordinary host builds' tests: under Loom, its models run instead (`sync::model`).
#[cfg(all(test, not(loom)))]
mod tests;

pub use atomic_state::AtomicState;
