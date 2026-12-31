// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Futexes: threads waiting for a 32-bit word to change, kept in a table of locked buckets hashed by address.

use super::{Thread, current, scheduler};
use crate::padded::Padded;
use crate::time;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use hermit_abi::errno;
use spin::Mutex;

struct Waiter {
    address: usize,
    thread: Arc<Thread>,
}

const BUCKETS: usize = 64;

/// Each bucket's lock on lines of its own, so that the waits and wakes of futexes in different buckets, which other CPUs make, do not take each other's lines, as four buckets to each 128 bytes did. The waiters' lists, allocated as they grow, are not padded.
#[used]
static TABLE: [Padded<Mutex<Vec<Waiter>>>; BUCKETS] =
    [const { Padded(Mutex::new(Vec::new())) }; BUCKETS];

fn bucket(address: usize) -> &'static Mutex<Vec<Waiter>> {
    // Fibonacci hashing of the word index.
    let hash = ((address >> 2) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58;
    &TABLE[hash as usize % BUCKETS]
}

/// Wait while `*address == expected`, until woken or until the monotonic clock reaches `deadline`. Returns 0 when woken, `-EAGAIN` if the value differed, or `-ETIMEDOUT`; an unpark is given back as it returns, as one of its parks may have taken an unpark that was not the futex's wake.
///
/// # Safety
/// `address` must be a valid, aligned futex word.
pub unsafe fn wait(address: *mut u32, expected: u32, deadline: Option<u64>) -> i32 {
    let thread = current();
    let key = address as usize;
    {
        let mut waiters = bucket(key).lock();
        // SAFETY: Upheld by the caller.
        if unsafe { AtomicU32::from_ptr(address) }.load(Ordering::SeqCst) != expected {
            return -errno::EAGAIN;
        }
        waiters.push(Waiter {
            address: key,
            thread: thread.clone(),
        });
    }
    // Parked until no longer listed, or past the deadline, and the thread's unpark given back as it ends, as `base_kernel_thread::futex::wait` says why: a park that returns with the thread still waiting took a token meant for whatever else unparks it.
    base_kernel_thread::futex::wait(
        #[inline(always)]
        || scheduler::park(deadline),
        #[inline(always)]
        || {
            let mut waiters = bucket(key).lock();
            let Some(index) = waiters
                .iter()
                .position(|waiter| Arc::ptr_eq(&waiter.thread, &thread))
            else {
                return Some(0);
            };
            if deadline.is_some_and(|deadline| time::monotonic_nanoseconds() >= deadline) {
                waiters.remove(index);
                return Some(-errno::ETIMEDOUT);
            }
            None
        },
        #[inline(always)]
        || scheduler::unpark(&thread),
    )
}

/// Wake up to `count` threads waiting on `address`, in the order they began waiting. Returns how many were woken.
pub fn wake(address: *mut u32, count: usize) -> usize {
    let key = address as usize;
    let mut woken = Vec::new();
    {
        let mut waiters = bucket(key).lock();
        let mut index = 0;
        while index < waiters.len() && woken.len() < count {
            if waiters[index].address == key {
                woken.push(waiters.remove(index).thread);
            } else {
                index += 1;
            }
        }
    }
    for thread in &woken {
        scheduler::unpark(thread);
    }
    woken.len()
}
