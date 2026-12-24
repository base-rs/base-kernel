// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! The orderings between the CPU's accesses and the device's, as Linux's barriers give them (`dma_wmb`, `dma_rmb`, `mb`, and the one in `writel`): the device is hardware that reaches memory of itself, outside the CPUs' inner shareable domain, so that on aarch64 `core::sync::atomic::fence`, which orders accesses among the CPUs alone (`dmb ish`), would not do. On x86_64, whose stores, loads and the device's accesses to write-back memory keep their order, only the compiler's is wanted, but for `order_with_device`; there each is the fence it was before these were.

#[cfg(not(target_arch = "aarch64"))]
use core::sync::atomic::{Ordering, fence};

/// The CPU's writes to memory the device reads, before its later writes, to memory or the device's registers, such as a doorbell (`dma_wmb`; `writel`'s `__iowmb`).
#[inline(always)]
pub(crate) fn order_writes() {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: A barrier, which reaches no memory.
    unsafe {
        core::arch::asm!("dmb oshst", options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "aarch64"))]
    fence(Ordering::Release);
}

/// The CPU's read of what says the device wrote, such as a descriptor's sequence number or a completion's generation, before its later reads of what it wrote (`dma_rmb`).
#[inline(always)]
pub(crate) fn order_reads() {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: A barrier, which reaches no memory.
    unsafe {
        core::arch::asm!("dmb oshld", options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "aarch64"))]
    fence(Ordering::Acquire);
}

/// The CPU's reads and writes of memory the device reaches, before its later writes: so that frames read are read before a doorbell lets the device write their pages again.
#[inline(always)]
pub(crate) fn order_accesses() {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: A barrier, which reaches no memory.
    unsafe {
        core::arch::asm!("dmb osh", options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "aarch64"))]
    fence(Ordering::Release);
}

/// The CPU's write of a device's register, such as one enabling an interrupt, done before its later reads of memory the device writes (`mb`), so that what the device wrote before it took the write is seen, and what after is announced.
#[inline(always)]
pub(crate) fn order_with_device() {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: A barrier, which reaches no memory.
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "aarch64"))]
    fence(Ordering::SeqCst);
}
