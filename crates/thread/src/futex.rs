// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! A futex wait's parks, and the unpark it gives back as it ends.
//!
//! The thread's one unpark token is shared with whatever else unparks it, such as a network shard's interrupt, or the waker of the driver a worker's turn parks in: a park that returns with the thread still waiting, before its deadline, took a token meant for one of those. It is given back once the wait ends, so that their next park returns at once rather than sleep to its deadline, the wake lost. The wait parks again meanwhile, as giving the token back at once would make each of the caller's waits again return at once, spinning until the futex's wake.
//!
//! It is given back whether or not a park was seen to take another's: an unpark pending as the wait began and the futex's wake before its first park make one token, which that park takes with the thread woken, as if the futex's alone, the other wake otherwise lost. Giving it back always costs at most one extra pass of the thread's next park.

/// Wait, once the thread is listed as waiting on the futex: `park` until `ended`, which looks at the list, says how the wait ended, then `give_back` the thread's unpark (see above), and return how it ended.
#[inline(always)]
pub fn wait<T>(
    mut park: impl FnMut(),
    mut ended: impl FnMut() -> Option<T>,
    give_back: impl FnOnce(),
) -> T {
    let result = loop {
        park();
        if let Some(result) = ended() {
            break result;
        }
    };
    give_back();
    result
}

#[cfg(all(test, loom))]
mod loom;
#[cfg(all(test, not(loom)))]
mod tests;
