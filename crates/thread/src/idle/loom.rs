// Released under the MIT License.
// Copyright, 2026, by Elijah McPherson.
// Copyright, 2026, by Samuel Williams.

//! Loom's models of a halting CPU's interrupt, and of a request to an idle CPU, as `crate::sync::model` says.

use crate::idle;
use crate::sync::model::{fails, model};
use crate::sync::{AtomicU8, AtomicU64, Ordering};
use loom::sync::{Arc, Mutex};
use loom::thread;
use std::vec::Vec;

/// Giving a CPU work: a thread made ready on a CPU whose idle loop is about to halt interrupts it, so that it runs the thread rather than halt until another interrupt.
///
/// The idle loop, as the kernel's: under its ready queue's lock, it takes a thread, or finds none and says how it will wait (`idle::announce`), polling first, then halting; it reads its count of threads made ready under the lock too. Polling is one look at the count, as a poll whose time ran out: polling the whole while would end it sooner. Halting is Loom's park, which an interrupt ends, Loom's unpark, kept pending if it comes first, as an interrupt sent before the halt ends it at once. Another CPU makes a thread ready, under the lock, counting it, and interrupts the CPU if it found it halting (`idle::needs_interrupt`). The loop must run the thread. Not checked: waiting in MWAIT, whose monitor Loom cannot model, the timer that ends a halt for a timed wait, and the idle loop's services; and the idle state's sequentially consistent ordering, which the lock orders here whatever it is, as it does in the kernel (see `crate::sync::model`).
#[test]
fn a_cpu_about_to_halt_is_interrupted_for_a_thread_made_ready() {
    model(6, || {
        let cpu = thread::current();
        let ready = Arc::new(Mutex::new(0usize));
        let enqueued = Arc::new(AtomicU64::new(0));
        let state = Arc::new(AtomicU8::new(idle::BUSY));
        let giver = {
            let (ready, enqueued, state) = (ready.clone(), enqueued.clone(), state.clone());
            thread::spawn(move || {
                let halted = {
                    let mut ready = ready.lock().unwrap();
                    *ready += 1;
                    enqueued.fetch_add(1, Ordering::Release);
                    idle::needs_interrupt(&*state)
                };
                if halted {
                    cpu.unpark();
                }
            })
        };
        let mut polled = false;
        loop {
            let (next, count) = {
                let mut ready = ready.lock().unwrap();
                let next = *ready > 0;
                if next {
                    *ready -= 1;
                } else {
                    idle::announce(&*state, polled, false);
                }
                (next, enqueued.load(Ordering::Acquire))
            };
            if next {
                break;
            }
            if !polled {
                polled = enqueued.load(Ordering::Acquire) == count;
            } else {
                thread::park();
                polled = false;
            }
            state.store(idle::BUSY, Ordering::SeqCst);
        }
        giver.join().unwrap();
    });
}

/// A CPU, as a request to it sees it: its idle state, count of threads made ready, request word, count of requests and record of answers (`idle`), and whether it has done what it was asked, as returning its free blocks, which the answer is to show; and, for the model alone, the threads waiting for its answer, which each answer unparks.
struct Cpu {
    state: AtomicU8,
    enqueued: AtomicU64,
    request: AtomicU8,
    requests: AtomicU64,
    answered: AtomicU64,
    returned: AtomicU64,
    waiting: Mutex<Vec<thread::Thread>>,
}

impl Cpu {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: AtomicU8::new(idle::BUSY),
            enqueued: AtomicU64::new(0),
            request: AtomicU8::new(0),
            requests: AtomicU64::new(0),
            answered: AtomicU64::new(0),
            returned: AtomicU64::new(0),
            waiting: Mutex::new(Vec::new()),
        })
    }

    /// Do what a taken request asks, and record it, as the kernel returns a CPU's free blocks; then wake the threads waiting for an answer, which look again.
    fn answer(&self) {
        idle::answer(&self.requests, &self.answered, || {
            self.returned.fetch_add(1, Ordering::Relaxed);
        });
        for thread in self.waiting.lock().unwrap().iter() {
            thread.unpark();
        }
    }

    /// Between waits, as a CPU allocates or frees, or its idle loop passes: answer a request it sees.
    fn look(&self) {
        if idle::asked(&self.request) {
            idle::take(&self.request);
            self.answer();
        }
    }
}

/// How the idle loop marks its wait, and how an asking CPU tells that it is answered: the kernel's, or, to show that the checks find what each part prevents, one that ends a wait without taking the request made in it, and one that waits for the request's mark to clear rather than for its number.
#[derive(Clone, Copy)]
struct Protocol {
    end_wait: fn(&AtomicU8) -> bool,
    answered: fn(&Cpu, u64) -> bool,
}

const KERNEL: Protocol = Protocol {
    end_wait: idle::end_wait,
    answered: |cpu, number| idle::answered(&cpu.answered, number),
};

/// The idle loop of CPU `cpu`, as the kernel's, for one wait, after which it runs a thread, `run`, which neither blocks, nor allocates or frees but as `run` says, and so never looks for a request again otherwise: at the top of the pass it looks for one; then, under its lock, says how it will wait, `halting` or polling, and reads its count; it marks the wait, unless it was asked, when it answers and tries again; it halts, Loom's park, until an interrupt, Loom's unpark, or polls, one look at the count; then it ends the wait, answering a request made in it.
fn idle_loop(
    cpu: Arc<Cpu>,
    halting: bool,
    protocol: Protocol,
    run: impl FnOnce(&Cpu) + Send + 'static,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let lock = Mutex::new(());
        cpu.look();
        let count = {
            let _queue = lock.lock().unwrap();
            idle::announce(&cpu.state, halting, false);
            cpu.enqueued.load(Ordering::Acquire)
        };
        while !idle::begin_wait(&cpu.request) {
            idle::take(&cpu.request);
            cpu.answer();
        }
        if halting {
            thread::park();
        } else {
            let _ended = cpu.enqueued.load(Ordering::Acquire) != count;
        }
        if (protocol.end_wait)(&cpu.request) {
            cpu.answer();
        }
        cpu.state.store(idle::BUSY, Ordering::SeqCst);
        run(&cpu);
    })
}

/// A CPU that found the heap exhausted, asking CPU `cpu`, whose idle loop is `thread`, for its blocks, as the kernel's `reclaim` does: it numbers the request and marks it, learning whether the loop is in a wait; writes the count, so that a poll ends, and interrupts the CPU if it finds it halting. If the loop was in a wait, it waits for the answer, however long it takes, looking for requests made of its own CPU, `own`, meanwhile; otherwise it looks for the answer `tries` times at most, as the kernel's does for a while. Once answered, it sees the CPU's blocks returned since it asked, as it read their count before numbering the request, so that an answer is to its request, not an earlier one. Returns the request's number, for `answered_if_taken`.
///
/// Where the kernel's spins, this one parks between looks, and each answer unparks it, so that an answer that never comes leaves it blocked, which Loom reports as a deadlock: a spin, which Loom would have to run again and again, it may not run the answering loop beside within its bound on preemptions. The unpark orders nothing the answer's record does not: the look is still at the record (`idle::answered`).
fn reclaim(
    cpu: &Cpu,
    thread: Option<&thread::Thread>,
    own: &Cpu,
    mut tries: usize,
    protocol: Protocol,
) -> u64 {
    cpu.waiting.lock().unwrap().push(thread::current());
    let before = cpu.returned.load(Ordering::Relaxed);
    let number = idle::number(&cpu.requests);
    let waiting = idle::ask(&cpu.request);
    cpu.enqueued.fetch_add(1, Ordering::Release);
    if idle::needs_interrupt(&cpu.state) {
        thread.expect("a halting CPU runs its idle loop").unpark();
    }
    loop {
        if (protocol.answered)(cpu, number) {
            assert!(
                cpu.returned.load(Ordering::Relaxed) > before,
                "answered, but nothing done since the request"
            );
            return number;
        }
        if !waiting {
            if tries == 0 {
                return number;
            }
            tries -= 1;
        }
        own.look();
        if waiting {
            thread::park();
        } else {
            thread::yield_now();
        }
    }
}

/// A CPU that found the heap exhausted asks another, whose idle loop is about to wait, halting or polling, then runs a thread that never looks for a request again: if the loop was in a wait when asked, it answers before it runs the thread, however long its CPU takes, and the asking CPU, which waits for that answer without end, has it; otherwise the asking CPU waits a while, and may go without. Not checked: waiting in MWAIT, whose monitor Loom cannot model, the timer that ends a halt, and what the request asks for. A halting loop that answered before its wait, and that the asking CPU then did not interrupt, as it need not, is ended by Loom's unpark at the end, as a later interrupt would end it.
///
/// A request made before the loop began its wait, which the asking CPU waits for a while only, the loop takes at the top of its pass or as it tries to begin the wait, and answers then (`answered_if_taken`).
fn a_cpu_in_a_wait_answers(halting: bool, protocol: Protocol) {
    model(4, move || {
        let cpu = Cpu::new();
        let idle = idle_loop(cpu.clone(), halting, protocol, |_| ());
        let number = asking(&cpu, idle.thread(), protocol).join().unwrap();
        idle.thread().unpark();
        idle.join().unwrap();
        answered_if_taken(&cpu, number);
    });
}

/// Once every thread has finished: CPU `cpu` answered request `number`, or a request is still marked in its word, not taken. A loop that takes a request, between waits (`idle::take`) or as a wait ends, answers it, whether or not the asking CPU still waits for the answer; which, for a CPU not in a wait when asked, it may not, so that it is checked here instead. The loop's look must see the request's number, which the asking CPU's mark orders before it: the order the take acquires, and the wait's end too. Loom's joins order these loads after everything, so that they may be relaxed.
fn answered_if_taken(cpu: &Cpu, number: u64) {
    assert!(
        cpu.answered.load(Ordering::Relaxed) >= number
            || cpu.request.load(Ordering::Relaxed) & idle::ASKED != 0,
        "a request taken but not answered"
    );
}

/// A thread of its own that asks CPU `cpu`, whose idle loop is `idle`, as `reclaim` says, so that the unparks that end its waits, any still pending as it ends, go with it, rather than being taken by a join.
fn asking(cpu: &Arc<Cpu>, idle: &thread::Thread, protocol: Protocol) -> thread::JoinHandle<u64> {
    let (cpu, idle) = (cpu.clone(), idle.clone());
    thread::spawn(move || reclaim(&cpu, Some(&idle), &Cpu::new(), 1, protocol))
}

#[test]
fn a_halting_cpu_in_a_wait_answers_before_it_runs_a_thread() {
    a_cpu_in_a_wait_answers(true, KERNEL);
}

#[test]
fn a_polling_cpu_in_a_wait_answers_before_it_runs_a_thread() {
    a_cpu_in_a_wait_answers(false, KERNEL);
}

#[test]
fn a_cpu_ending_its_wait_without_taking_the_request_leaves_the_asking_cpu_waiting() {
    fails(
        "idle::loom::a_cpu_ending_its_wait_without_taking_the_request_leaves_the_asking_cpu_waiting",
        || {
            a_cpu_in_a_wait_answers(
                true,
                Protocol {
                    end_wait: |request| {
                        request.fetch_and(!idle::IN_WAIT, Ordering::Acquire);
                        false
                    },
                    ..KERNEL
                },
            )
        },
    );
}

/// Two CPUs that found the heap exhausted ask a third, whose idle loop is about to halt, then runs a thread that never looks again: each that found it in a wait has its answer, though the other's request, made after the loop took the first, may stay unanswered, its mark set, which waiting for the mark to clear, rather than for the request's number, would wait for without end.
fn two_cpus_asking_one(protocol: Protocol) {
    model(3, move || {
        let cpu = Cpu::new();
        let idle = idle_loop(cpu.clone(), true, protocol, |_| ());
        let (first, second) = (
            asking(&cpu, idle.thread(), protocol),
            asking(&cpu, idle.thread(), protocol),
        );
        let numbers = [first.join().unwrap(), second.join().unwrap()];
        idle.thread().unpark();
        idle.join().unwrap();
        for number in numbers {
            answered_if_taken(&cpu, number);
        }
    });
}

#[test]
fn two_cpus_asking_one_in_a_wait_each_have_their_answer() {
    two_cpus_asking_one(KERNEL);
}

#[test]
fn two_cpus_waiting_for_the_mark_to_clear_could_wait_for_good() {
    fails(
        "idle::loom::two_cpus_waiting_for_the_mark_to_clear_could_wait_for_good",
        || {
            two_cpus_asking_one(Protocol {
                answered: |cpu, _| {
                    cpu.request.load(Ordering::Acquire) & idle::ASKED == 0
                        && cpu.returned.load(Ordering::Relaxed) > 0
                },
                ..KERNEL
            })
        },
    );
}

/// A CPU that found the heap exhausted asks another, whose idle loop is about to halt, and whose thread, once the loop has run it, finds the heap exhausted too, and asks the first: neither waits for the other without end, since a CPU that asks runs a thread, and so is never in a wait; and each looks for requests of its own as it waits, so that each answers the other's, or gives up waiting a while.
#[test]
fn two_cpus_asking_each_other_do_not_wait_for_each_other() {
    model(3, || {
        let (first, second) = (Cpu::new(), Cpu::new());
        // The thread the second CPU's loop runs, which finds the heap exhausted too, and asks the first, which runs a thread, and so has no idle loop to interrupt.
        let idle = {
            let first = first.clone();
            idle_loop(second.clone(), true, KERNEL, move |second| {
                reclaim(&first, None, second, 1, KERNEL);
            })
        };
        let asking = {
            let (first, second, idle) = (first.clone(), second.clone(), idle.thread().clone());
            thread::spawn(move || {
                reclaim(&second, Some(&idle), &first, 1, KERNEL);
            })
        };
        asking.join().unwrap();
        idle.thread().unpark();
        idle.join().unwrap();
    });
}
