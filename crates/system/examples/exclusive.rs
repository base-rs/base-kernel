// Released under the MIT License.
// Copyright, 2027, by Elijah McPherson.

//! Threads that each own a shard of the network, with an event loop of their own instead of a scheduler. A failed check panics, which ends the program with an error status.
//!
//! Without arguments, this checks what needs no network device: claiming the shards, a connection over loopback, and waiting.
//!
//! With `PEER REQUESTS [SECONDS]`, the threads also run a proxy. `bench/exclusive.py` runs its clients and, at PEER, the echo server behind it. Each thread keeps one connection to PEER. It accepts connections on port 7007, and greets each client with the number of its shard. The client then sends a record of 64 bytes. The thread forwards it to PEER, and returns the reply. The program ends once REQUESTS records have been answered. It then waits for SECONDS, because the console of a cloud machine disappears with the machine.
//!
//! A record that begins with `reset` also asks for a reset of the device, which only gVNIC can do. The thread that gets it sends a large block while its shard has no queue pair, and checks that the block comes back.
//!
//! This checks that data arrives intact. It does not measure performance.

#[cfg(not(target_os = "hermit"))]
fn main() {
    eprintln!("Boot this example: cargo boot -p base-kernel-system --example exclusive");
}

#[cfg(target_os = "hermit")]
fn main() {
    guest::run();
}

#[cfg(target_os = "hermit")]
mod guest {
    use base_kernel_net::tcp::{Owner, SocketId};
    use base_kernel_net::{Error, Stack};
    use base_kernel_system::network::exclusive::{self, Assignment, ExclusiveShard};
    use base_kernel_system::network::{self, Polled, Sink, Wait};
    use base_kernel_system::thread::{self as kernel, Thread, scheduler};
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, OnceLock};
    use std::task::Waker;
    use std::time::{Duration, Instant};
    use std::{array, panic, thread};

    /// The port that clients connect to.
    const PORT: u16 = 7007;
    /// The length of a record.
    const RECORD: usize = 64;
    /// The length of the block sent during a reset. The device would cut it into segments.
    const BLOCK: usize = 64 * 1024;

    /// What the workers share.
    struct Run {
        peer: Option<SocketAddr>,
        requests: usize,
        /// How many records have been answered. Only records are counted, so it does not matter which workers have started.
        answered: AtomicUsize,
        /// Whether a client has asked for a reset.
        reset: AtomicBool,
        /// The workers' threads, to unpark.
        threads: Vec<OnceLock<Arc<Thread>>>,
        barrier: Barrier,
    }

    impl Run {
        fn unpark(&self, index: usize) {
            scheduler::unpark(self.threads[index].get().expect("a worker that entered"));
        }
    }

    /// The owner of a shard.
    struct Worker {
        shard: ExclusiveShard,
        /// Tasks to wake. There are no tasks here, but a runtime would have some.
        wakers: Vec<Waker>,
        /// Output that TCP has finished with, to drop.
        released: Vec<Owner>,
    }

    impl Worker {
        fn poll(&mut self, wait: Wait) -> Polled {
            self.shard.poll(&mut self.wakers, &mut self.released, wait)
        }

        /// Poll the shard. If there is nothing to do, park until there is, and poll again.
        fn turn(&mut self) {
            if let Polled::Prepared(deadline) = self.poll(Wait::Prepare) {
                scheduler::park(deadline);
                self.poll(Wait::Finish);
            }
            network::wake(&mut self.wakers);
            self.released.clear();
        }

        /// Repeat a stack operation until it can finish. Connecting over IPv6 has no route at first, because the address comes from a router.
        fn retry<T>(
            &mut self,
            mut operation: impl FnMut(&mut Stack, u64, &mut Sink<'_, '_>) -> Result<T, Error>,
        ) -> T {
            loop {
                match self.shard.run(&mut operation) {
                    Err(Error::WouldBlock | Error::Unreachable) => self.turn(),
                    result => return result.unwrap(),
                }
            }
        }

        fn listen(&mut self, address: SocketAddr) -> SocketId {
            let stack = self.shard.stack();
            let id = stack.tcp_open();
            stack.tcp_bind(id, address).unwrap();
            stack.tcp_listen(id, 64).unwrap();
            id
        }

        fn connect(&mut self, peer: SocketAddr) -> SocketId {
            let id = self.shard.stack().tcp_open();
            self.retry(|stack, now, sink| stack.tcp_connect(id, peer, now, sink));
            while !self.shard.stack().tcp_connected(id).unwrap() {
                self.turn();
            }
            id
        }

        fn write(&mut self, id: SocketId, mut data: &[u8]) {
            while !data.is_empty() {
                let count = self.retry(|stack, now, sink| stack.tcp_write(id, &[data], now, sink));
                data = &data[count..];
            }
        }

        fn read<const LENGTH: usize>(&mut self, id: SocketId) -> [u8; LENGTH] {
            let mut data = [0; LENGTH];
            let mut filled = 0;
            while filled < LENGTH {
                let count = self.retry(|stack, now, sink| {
                    stack.tcp_read(id, &mut [&mut data[filled..]], false, now, sink)
                });
                assert_ne!(count, 0, "the connection ended early");
                filled += count;
            }
            data
        }

        fn close(&mut self, id: SocketId) {
            self.shard
                .run(|stack, now, sink| stack.tcp_close(id, now, sink))
                .unwrap();
        }

        /// Connect to a listener in the same shard, which needs no device.
        fn check_loopback(&mut self) {
            let address = SocketAddr::from((Ipv6Addr::LOCALHOST, PORT));
            let listener = self.listen(address);
            let waker = Waker::noop();
            self.shard
                .stack()
                .tcp_wait_readable(listener, waker, None)
                .unwrap();
            let client = self.connect(address);
            // The connection made a task ready without a packet from the device. If polling did not say so, the thread would park before it ran the task.
            assert_eq!(self.poll(Wait::Prepare), Polled::Received);
            assert_eq!(self.wakers.len(), 1);
            network::wake(&mut self.wakers);
            let (server, _) = self.shard.stack().tcp_accept(listener).unwrap();
            let record = [self.shard.index() as u8; RECORD];
            self.write(client, &record);
            assert_eq!(self.read(server), record);
            // TCP copies this output at once, and is finished with it. Dropping it could run any code, so polling gives it back, and does not say that the thread may park.
            let output: Owner = Box::new(record);
            self.shard
                .run(|stack, now, sink| stack.tcp_submit(client, output, now, sink))
                .map_err(|(error, _)| error)
                .unwrap();
            assert_eq!(self.poll(Wait::Prepare), Polled::Received);
            assert_eq!(self.released.len(), 1);
            self.released.clear();
            assert_eq!(self.read(server), record);
            for id in [client, server, listener] {
                self.close(id);
            }
        }

        /// Forward records between clients and `peer` until all of them have been answered.
        fn proxy(&mut self, peer: SocketAddr, run: &Run) {
            let any = match peer {
                SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
                SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
            };
            let upstream = self.connect(peer);
            // Say which shard this is, so that the peer can check that every one connects.
            let hello = [self.shard.index() as u8; RECORD];
            self.write(upstream, &hello);
            assert_eq!(self.read(upstream), hello);
            // Only now, because the peer may keep this worker waiting for its answer. Until it listens, its shard refuses the clients that map to it, which then try others.
            let listener = self.listen(SocketAddr::new(any, PORT));
            println!("exclusive: shard {} is connected", self.shard.index());
            while run.answered.load(Ordering::Acquire) < run.requests {
                let client = match self.shard.stack().tcp_accept(listener) {
                    Err(Error::WouldBlock) => {
                        self.turn();
                        continue;
                    }
                    accepted => accepted.unwrap().0,
                };
                self.write(client, &[self.shard.index() as u8]);
                let request: [u8; RECORD] = self.read(client);
                if request.starts_with(b"reset") {
                    run.reset.store(true, Ordering::Release);
                    self.reset_device(peer);
                }
                self.write(upstream, &request);
                let reply: [u8; RECORD] = self.read(upstream);
                assert_eq!(reply, request);
                self.write(client, &reply);
                // The client closes the connection once it has checked the reply.
                let end = self.retry(|stack, now, sink| {
                    stack.tcp_read(client, &mut [&mut [0; 1]], false, now, sink)
                });
                assert_eq!(end, 0);
                self.close(client);
                if run.answered.fetch_add(1, Ordering::AcqRel) + 1 == run.requests {
                    (0..run.threads.len()).for_each(|index| run.unpark(index));
                }
            }
            // The last record can be answered before this shard has its new queue pair.
            while run.reset.load(Ordering::Acquire) && self.shard.counters().resets == 0 {
                self.turn();
            }
            self.close(upstream);
            self.close(listener);
            self.shard.flush();
        }

        /// Reset the device, and send a block while this shard has no queue pair.
        fn reset_device(&mut self, peer: SocketAddr) {
            // The peer echoes everything on a connection that begins like this. It also lets the other clients go on, so that their packets are on the way during the reset.
            let echo = self.connect(peer);
            let mut hello = [0; RECORD];
            hello[..4].copy_from_slice(b"echo");
            self.write(echo, &hello);
            assert_eq!(self.read(echo), hello);
            let start = Instant::now();
            exclusive::reset_device("a client asked").unwrap();
            // This hands in the queue pair. A later poll takes the new one.
            self.poll(Wait::Neither);
            let block: [u8; BLOCK] = array::from_fn(|index| (index % 251) as u8);
            self.write(echo, &block);
            while self.shard.counters().resets == 0 {
                self.turn();
            }
            let away = start.elapsed().as_millis();
            assert!(self.read(echo) == block, "the block changed");
            self.close(echo);
            println!("exclusive: a block sent during the reset, of {away} ms, came back intact");
        }
    }

    fn work(assignment: Assignment, run: &Run) {
        let index = assignment.index();
        let mut worker = Worker {
            shard: assignment.enter().unwrap(),
            wakers: Vec::new(),
            released: Vec::new(),
        };
        worker.check_loopback();
        assert!(run.threads[index].set(kernel::current()).is_ok());
        run.barrier.wait();
        // Unpark the next worker. The barrier parks threads as well, but gives back an unpark that was not its own, so the turn after it must not sleep.
        run.unpark((index + 1) % run.threads.len());
        run.barrier.wait();
        worker.turn();
        if let Some(peer) = run.peer {
            worker.proxy(peer, run);
        }
        let counters = worker.shard.counters();
        println!(
            "exclusive: shard {index} received={} forwarded={} dropped={} resets={}",
            counters.received, counters.forwarded, counters.dropped, counters.resets
        );
        assert_eq!(counters.dropped, 0, "an inbox was full");
    }

    pub fn run() {
        let mut arguments = std::env::args().skip(1);
        let peer = arguments.next().map(|peer| peer.parse().unwrap());
        let requests = arguments.next().map_or(0, |count| count.parse().unwrap());
        let seconds = arguments
            .next()
            .map_or(0, |seconds| seconds.parse().unwrap());
        let linger = Duration::from_secs(seconds);
        // A panic ends the machine as well.
        let report = panic::take_hook();
        panic::set_hook(Box::new(move |panic| {
            report(panic);
            thread::sleep(linger);
        }));
        // The shards cannot be claimed while the network is in use, whether by a thread or by a socket in any shard, or twice.
        let shard = network::lock(network::UDP);
        assert!(exclusive::claim().is_err());
        drop(shard);
        let last = network::count() - 1;
        let socket = network::with(last, |shard| shard.stack().tcp_open());
        assert!(exclusive::claim().is_err());
        network::with(last, |shard| {
            shard.transmit(|stack, now, sink| stack.tcp_close(socket, now, sink))
        })
        .unwrap();
        let assignments = exclusive::claim().unwrap();
        assert!(exclusive::claim().is_err());
        let owners = assignments.len();
        let run = Run {
            peer,
            requests,
            answered: AtomicUsize::new(0),
            reset: AtomicBool::new(false),
            threads: (0..owners).map(|_| OnceLock::new()).collect(),
            barrier: Barrier::new(owners),
        };
        thread::scope(|scope| {
            for assignment in assignments {
                let run = &run;
                scope.spawn(move || work(assignment, run));
            }
        });
        println!("exclusive: ok ({owners} owners, {requests} records)");
        thread::sleep(linger);
    }
}
