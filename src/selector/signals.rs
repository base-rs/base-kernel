// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

//! Signals: `KernelSelector`'s `Signals`, for the kernel's `SIGINT` (Ctrl-C on the serial console) and `SIGTERM` (the power button), and `raise`.
//!
//! Subscriptions are the program's, whichever selector made them, as signals are the machine's. Each holds the kernel's watch on its signals, so that a watched signal is delivered rather than stopping the machine. Delivery notifies the targets subscribed to the signal, outside every lock, so that a target may subscribe and unsubscribe, and an unsubscribing thread does not wait for a delivery in progress, whose target lives until it ends. The kernel's signals are delivered by a thread that waits for them, started with the first subscription; `raise` delivers on the thread that calls it. A signal delivered to no subscription takes its default action: the machine stops, with status 0.

use super::{KernelSelector, NameResolver};
use base_kernel_system::signal::{self, Watch};
use base_scheduler::{Notify, Signals};
use std::io;
use std::sync::{Arc, Mutex, Once};

/// A subscription's target, and the signals it wants.
struct Subscriber {
    id: u64,
    signals: Vec<i32>,
    target: Arc<dyn Notify<i32>>,
}

struct Registry {
    next: u64,
    subscribers: Vec<Subscriber>,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    next: 0,
    subscribers: Vec::new(),
});
static DISPATCHER: Once = Once::new();

/// A subscription to signals, which ends when dropped.
pub struct KernelSignalSubscription {
    id: u64,
    _watches: Vec<Watch>,
}

impl Drop for KernelSignalSubscription {
    fn drop(&mut self) {
        let mut registry = REGISTRY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        registry
            .subscribers
            .retain(|subscriber| subscriber.id != self.id);
    }
}

/// Notify the subscribers to `signal`, or take its default action if there are none.
fn deliver(signal: i32) {
    let targets: Vec<Arc<dyn Notify<i32>>> = {
        let registry = REGISTRY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        registry
            .subscribers
            .iter()
            .filter(|subscriber| subscriber.signals.contains(&signal))
            .map(|subscriber| subscriber.target.clone())
            .collect()
    };
    if targets.is_empty() {
        signal::default_action(signal);
    }
    for target in targets {
        target.notify(signal);
    }
}

/// Raise `signal`, `SIGINT` (2) or `SIGTERM` (15), as the kernel does: notify its subscribers on this thread before returning, or, without any, stop the machine with status 0. Fails with `InvalidInput` for another signal.
pub fn raise(signal: i32) -> io::Result<()> {
    if !signal::is_supported(signal) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the kernel raises only SIGINT and SIGTERM",
        ));
    }
    deliver(signal);
    Ok(())
}

impl<R: NameResolver> Signals for KernelSelector<R> {
    type Signal = i32;
    type Subscription = KernelSignalSubscription;

    fn signal_subscribe<Target>(
        &self,
        signals: &[i32],
        target: Target,
    ) -> io::Result<KernelSignalSubscription>
    where
        Target: Notify<i32> + 'static,
    {
        if let Some(&unsupported) = signals
            .iter()
            .find(|&&signal| !signal::is_supported(signal))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "signal {unsupported} is not one the kernel raises: only SIGINT and SIGTERM"
                ),
            ));
        }
        let mut signals = signals.to_vec();
        signals.sort_unstable();
        signals.dedup();
        DISPATCHER.call_once(|| {
            std::thread::Builder::new()
                .name("signals".into())
                .spawn(|| {
                    loop {
                        signal::wait().for_each(deliver);
                    }
                })
                .expect("a thread to deliver the kernel's signals");
        });
        // Watched and registered under the registry's lock, which delivery takes: a signal raised in between waits for the subscriber rather than finding none.
        let mut registry = REGISTRY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let watches = signals
            .iter()
            .map(|&signal| signal::watch(signal).expect("a supported signal"))
            .collect();
        let id = registry.next;
        registry.next += 1;
        registry.subscribers.push(Subscriber {
            id,
            signals,
            target: Arc::new(target),
        });
        Ok(KernelSignalSubscription {
            id,
            _watches: watches,
        })
    }
}
