// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.
// Copyright, 2026-2027, by Elijah McPherson.

//! The atomics the protocols work on: core's, as the kernel's threads and CPUs keep theirs, or Loom's when the crate's tests are built with `RUSTFLAGS="--cfg loom"`, a dev-dependency, for its model checks. `model` holds what those share.

#[cfg(not(loom))]
pub(crate) use core::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};

#[cfg(loom)]
pub(crate) use loom::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};

/// What Loom's models share: a bounded exploration; a check that a model fails, for the logic before a fix; and a thread, as the kernel's scheduler sees it. Run the models with `RUSTFLAGS="--cfg loom" cargo test --release --package base-kernel-thread --lib loom::`.
///
/// Each explores every interleaving of a few threads, and every value the memory model lets each load see. A thread is modeled as the kernel's scheduler sees it: its state word, on which the crate's functions run as the kernel's `park` and `unpark` run them, and Loom's own thread, whose park stands for switching to the idle loop and whose unpark for being made ready and run again: a parked thread blocks in Loom's park until an unpark that ended its park makes it ready. A wake lost leaves a thread blocked for good, which Loom reports as a deadlock, failing the model. What the kernel does around the protocols, its queues, timers and interrupts, is modeled as each model says, and not otherwise checked. Nor are the orderings that its locks provide: Loom's unpark of a parked thread joins it to the unparker's causality, as the ready queue's lock, taken by the unparker to make the thread ready and by the CPU that runs it, does in the kernel, so that an unpark's acquiring load and compare-and-swap, and a park's compare-and-swap to parked, could be relaxed without any model failing; and the idle model runs under a mutex, as the kernel's idle states change under that lock, which orders them whatever their own ordering, sequentially consistent in the kernel; but not the request models, whose askers take no lock, and whose request word Loom checks as the kernel changes it, by read-modify-writes, with their orders (`idle::ask`). They rest on the kernel's locks, not on these models. The release of an unpark's compare-and-swap is checked: relaxed, it fails the park and selector models.
#[cfg(all(test, loom))]
pub(crate) mod model {
    use super::AtomicU8;
    use crate::park;
    use loom::sync::Arc;
    use loom::thread;
    use std::process::Command;
    use std::string::String;

    /// Explore `body` with at most `preemptions` forced switches between threads in each interleaving, which bounds models of three threads to seconds.
    pub(crate) fn model(preemptions: usize, body: impl Fn() + Sync + Send + 'static) {
        let mut builder = loom::model::Builder::new();
        builder.preemption_bound = Some(preemptions);
        builder.check(body);
    }

    /// Require that `model` fails, finding a deadlock: a lost wake. Loom aborts the process when a model fails, as unwinding drops its objects outside it, so the model runs in a process of its own, this test alone, named by its path in the crate (`test`), which this one starts with `EXPECTED_FAILURE` set.
    pub(crate) fn fails(test: &str, model: impl FnOnce()) {
        if std::env::var_os(EXPECTED_FAILURE).is_some() {
            return model();
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args([test, "--exact", "--nocapture", "--test-threads=1"])
            .env(EXPECTED_FAILURE, "1")
            .env("RUST_BACKTRACE", "0")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{test} passed:\n{stderr}");
        assert!(
            stderr.contains("deadlock;"),
            "{test} failed otherwise:\n{stderr}"
        );
    }

    const EXPECTED_FAILURE: &str = "BASE_KERNEL_THREAD_EXPECTED_FAILURE";

    /// How a model's threads unpark and mark themselves parked: the kernel's, or, to show that the checks find the lost wake it fixed, the logic before base-kernel #112.
    #[derive(Clone, Copy)]
    pub(crate) struct Protocol {
        pub(crate) unpark: fn(&AtomicU8) -> bool,
        pub(crate) try_park: fn(&AtomicU8) -> bool,
    }

    pub(crate) const KERNEL: Protocol = Protocol {
        unpark: park::unpark,
        try_park: park::try_park,
    };

    /// A thread, as the kernel's scheduler sees it, with Loom's thread to block and make ready.
    pub(crate) struct Thread {
        pub(crate) state: AtomicU8,
        handle: thread::Thread,
        protocol: Protocol,
    }

    impl Thread {
        /// The calling thread, in `state`.
        pub(crate) fn current(state: u8, protocol: Protocol) -> Arc<Self> {
            Arc::new(Self {
                state: AtomicU8::new(state),
                handle: thread::current(),
                protocol,
            })
        }

        /// The kernel's `park`, without a deadline, by the calling thread, which this must be.
        pub(crate) fn park(&self) {
            if park::take_notification(&self.state) {
                return;
            }
            if (self.protocol.try_park)(&self.state) {
                // Switched to the idle loop, until an unpark makes it ready and the loop runs it.
                thread::park();
            }
        }

        /// The kernel's `unpark`.
        pub(crate) fn unpark(&self) {
            if (self.protocol.unpark)(&self.state) {
                self.handle.unpark();
            }
        }
    }
}
