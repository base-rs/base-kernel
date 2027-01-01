# Exclusive Network Ownership

## Requirement

A program whose threads each run an event loop, and never share a connection, must be able to give each thread a shard of the network to use without a lock. A shard is a TCP/IP stack and one of the device's queue pairs.

- **One owner.** Only the thread that takes a shard uses it, until the program ends. Other threads can put packets in the shard's inbox and unpark the owner. They have no way to use its stack, even while the owner sleeps.
- **No network lock.** An owner's socket operations take none of the network's locks. Allocating memory is a separate matter: the kernel's heap has a lock of its own.
- **The shared network is unchanged.** A program that does not claim the shards behaves and performs as before. Both ways use the same stack and drivers, and a program uses one or the other.
- **Shards agree who owns a connection.** The owner follows from the connection's addresses, from its first segment on. A connection that a shard starts has a local port that maps back to that shard.
- **Steering is only an optimization.** A device that can use the shards' key delivers packets to their owners. With any other device, the shard that receives a packet forwards it, and the result is the same.
- **Bounded inboxes.** A full inbox drops packets, and counts them. It never loses a signal.
- **No lost wake.** An owner is not told that it may park while there is anything for it to do: packets, signals, tasks that its own polling made ready, or output to drop.
- **No program code inside the shard.** Polling runs no destructor and wakes no task. It returns both to the owner, which may then use the shard again.
- **Nothing from before.** The shards can be claimed only while they have no owner, no socket, and no connection that is still finishing. A connection made without the shards' key could belong to another shard under it.
- **The device can be reset.** No owner uses another's shard to do so, or waits for another. The device is not reset while a shard still has a queue pair, and connections survive.

In return, the program must run an owner for every shard, and each owner must keep polling until the program ends. Nothing takes over from an owner that stops. Its connections stop, and a reset of the device cannot finish.

## Rationale

A worker with [selector affinity](../context/architecture.md#network-shards-milestone-6) keeps the tasks of its shards' connections, but other threads still use those shards: to forward a packet, to accept, or to ask a socket's address. So the worker cannot skip the lock. An exclusive owner can, because no other thread has a way in.

Native needs shared shards even with `placement=exclusive`: its sockets work from any thread. Exclusive ownership is for programs that bring their own event loops.

## Scope

- TCP over IPv4 and IPv6, through `base_kernel_system::network::exclusive`. UDP sockets belong to shard 0, as on the shared network.
- There is a shard for each queue pair. A program with fewer event loops than the machine has CPUs sets the number with the boot parameter `queues=COUNT`.
- Every owner listens on the same addresses, at ports outside `EPHEMERAL_PORTS`, which the shards' own connections use.
- Connections are mapped to shards by the Toeplitz hash that devices use for receive-side scaling, with a random key and 128 buckets. Some keys would leave a shard without a local port for some peer, so a few of the key's bits are fixed.

## Validation

1. `cargo test -p base-kernel-net -p base-kernel-gvnic`, with and without default features. The hash must match the published examples, and every shard must have ports for every peer. `cargo kani`, in `crates/net`, proves both for every key, address and port: the first against the hash's definition.
2. `RUSTFLAGS="--cfg loom" cargo test --release -p base-kernel-thread --lib loom::`. In every interleaving of two owners, within a bound on preemptions, one reset and two in a row must replace every queue pair, and the device must never be reset while an owner has one. No signal may be missed by an owner that is starting, polling or about to park. The kernel runs the code that is checked.
3. `./test.sh`. It boots the [example](../crates/system/examples/exclusive.rs) on both architectures, and runs it as a proxy on a tap device: over IPv4, over IPv6, and with fewer owners than CPUs. A tap device cannot use the key, so this also tests forwarding. Every record must come back intact. Which connections map to which shard must not matter to the check, which `bench/exclusive_test.py` tests with a model of the example.
4. The same proxy on a machine with gVNIC, which no emulator has, between the clients and echo server of `bench/exclusive.py`. No TCP packet may be forwarded.
5. The same with `bench/exclusive.py --reset`. Every shard must get a new queue pair, and a block sent while a shard has none must come back intact.
6. The optimized code of a program that uses `ExclusiveShard`. Its socket operations must reach no function that locks a shard.
7. `cloud/gcp_bench.sh --baseline` on the shared network against `main`, as in [Throughput Against Linux](throughput-against-linux.md#validation). At equal offered load, CPU time per request must not rise beyond the spread between rounds. Check unpaced throughput separately.
