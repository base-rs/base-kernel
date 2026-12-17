# Kernel Architecture

## Status

Milestones 1 to 4 are implemented; the rest is a proposal. The kernel replaces the Hermit kernel used by the proof of concept ([its record](hermit.md); the code was removed after commit `89185e5`), keeping what the proof of concept established: Native's executor and timers run unchanged over a selector supplied by this crate, and the `base-scheduler-conformance` suites and the Linux comparison in `bench/` measure the result. Requirements will move into `design/*.md` as each part is implemented.

## Why

The proof of concept ran an echo and an HTTP server, written once against the scheduler capabilities, in Hermit and in a minimal Linux guest with io_uring, under the same QEMU configuration (`bench/`, December 2026). With one connection Hermit reached 0.67–0.94 of Linux's throughput. With 32 connections Linux scaled about tenfold, to 306,000–377,000 requests per second, while Hermit fell below its single-connection rate, to 7,000–12,000, with p99 latency of 9–14 ms. Hermit drives one network device behind a global lock from its own internal executor, copies every payload through smoltcp's socket buffers, and changes its page tables without synchronization, which crashed it when threads were created on several CPUs at once. Those are its architecture rather than tunable details, and the zero-copy and QUIC goals need the network path itself.

## Goals

- Network servers written against `base-scheduler` run unchanged, as a bootable image.
- Throughput and latency at least matching Linux with io_uring on the same virtual hardware, scaling with CPUs and connections.
- Zero-copy transfers where the interface's ownership contracts allow: received payloads handed out in the buffers the device wrote, and owned output transmitted from the application's buffers.
- A small, auditable kernel: one address space, a fixed set of devices, no general-purpose operating system features.

Non-goals: processes, users, isolation inside the image (the virtual machine is the isolation boundary), dynamic loading, POSIX beyond what the standard library needs, and hardware other than virtual machines.

## Principles

- **The kernel is a library.** A `no_std` crate compiled into the application's own build, for the same target. Its interfaces are Rust functions and types, inlined and optimized across the boundary, not system calls.
- **Per-CPU, shared-nothing data paths.** Each CPU owns a device queue pair, its connections, their timers and its buffers, and runs them on its Native worker without locks. Work for another CPU crosses by message, as Native's io_uring selector already does between rings.
- **Run to completion, poll while busy, interrupt when idle.** A worker processes its queues in its driver turn. Interrupts only wake idle CPUs.
- **Fixed after boot.** Memory is identity-mapped once, devices are found once, before other CPUs start. What must change at run time, such as thread stacks, changes under a lock.
- **System calls are function calls, and their fast paths inline.** Kernel services are compiled with the application under full LTO, so each one splits a small `#[inline]` fast path from a `#[cold]` out-of-line slow path: reading the clock is the TSC read, an allocation pops this CPU's free list, releasing an uncontended lock wakes no one, and an operation on the current CPU's shard runs in the caller. Only work that is slow by nature, such as blocking, switching threads, or reaching another CPU, remains a call.
- **The interface contracts are the design.** Buffer ownership, cancellation and retirement in `base-scheduler` say exactly when the device may access memory, which is what zero-copy needs.

## How it fits together

```
 application: protocols and servers, generic over base-scheduler traits
 ───────────────────────────────────────────────────────────────────────────────
 base-kernel (std)   Scheduler<R> = NativeScheduler<KernelSelector<R>>
                     KernelSelector: socket capabilities, buffer pools,
                       name resolution through its NameResolver R;
                     KernelDriver per CPU: SelectorDriver / SelectorWorker
 base-scheduler-native: executor, work stealing, timers, stall rescue
 Rust std (x86_64-unknown-hermit): threads, alloc, time ── via ~25 sys_* functions
 ───────────────────────────────────────────────────────────────────────────────
 kernel (no_std)     abi:      sys_* for std, runtime entry, TLS
                     thread:   per-CPU run queues, futexes, stacks
                     memory:   identity map, heap, DMA = virtual address
                     time:     TSC clock, TSC-deadline timers
                     arch:     boot, GDT/IDT/IST, x2APIC, MSI-X, IPIs, SMP
                     drivers:  PCI, virtio (PCI transport, split virtqueues),
                               virtio-net, serial console
                     network:  a shard per CPU, each a queue pair and a
                               stack behind its own lock
 net (no_std)        Ethernet, ARP, IPv4, ICMP, UDP, TCP; host-testable
 ───────────────────────────────────────────────────────────────────────────────
 QEMU/KVM: virtio-net (vhost-net, multiqueue), x2APIC, TSC
```

A request to a server on CPU 2 flows as: the device writes a frame into a receive buffer leased from CPU 2's pool and signals queue 2. CPU 2's Native worker, in its driver turn, takes the frame from the used ring, and the shard runs Ethernet, IP and TCP on it in place. The payload, still in the same buffer, completes the connection's pending `read` and wakes its task. The task's response, submitted as an owned buffer, is queued by TCP and posted to transmit queue 2 by address, with the device computing checksums. The buffer returns to its owner when TCP no longer needs it for retransmission.

## Components

### Standard library interface (`base_kernel_system::abi`)

Applications build for `x86_64-unknown-hermit` with Hermit's prebuilt standard library (`rust-std-hermit`). The standard library calls these functions, which the kernel defines; the list comes from linking a standard-library program without a kernel:

| Area | Functions |
| --- | --- |
| Memory | `sys_malloc`, `sys_realloc`, `sys_free`, and `memcpy`, `memmove`, `memset`, `memcmp`, `strlen` |
| Threads | `sys_spawn2`, `sys_join`, `sys_futex_wait`, `sys_futex_wake`, `sys_usleep`, `sys_available_parallelism` |
| Time, entropy | `sys_clock_gettime`, `sys_read_entropy` |
| Process | `sys_write`, `sys_writev`, `sys_close`, `sys_exit`, `sys_abort` |
| Networking through `std::net` | `sys_socket`, `sys_connect`, `sys_getaddrinfo`, `sys_freeaddrinfo`: return `ENOSYS`; servers use the scheduler capabilities |

The kernel defines these functions with the types `hermit-abi` declares, never transcribed signatures: a mismatched declaration is undefined behavior, and it also stops the optimizer from inlining. Images build with `lto = "fat"` and one codegen unit; the prebuilt standard library carries LLVM bitcode, so its calls into these functions inline across the boundary (a probe showed `Instant::now` reduced to the TSC read, and allocation to the allocator's code, once the signatures matched). The `base-kernel` crate also installs the kernel's allocator as Rust's `#[global_allocator]`, so allocation reaches it directly without relying on LTO.

The kernel enters the program through the standard library's `runtime_entry(argc, argv, env)`, with arguments from the boot command line, and sets each thread's TLS block from the image's TLS template (static PIE, initial-exec model). Performance-sensitive work never passes through this interface; if it ever constrains us, it is the one layer to replace.

The target shapes the kernel: application code may use the red zone below the stack pointer and SSE registers, so every interrupt and exception switches to a per-CPU interrupt stack (IST) and saves the SIMD state (`xsaveopt`) before running Rust code.

### Boot (`base_kernel_system::arch::boot`)

The image is the application's static PIE ELF with a PVH note, booted directly by QEMU's `-kernel` (and later Firecracker and Cloud Hypervisor) without a loader. It is linked at a fixed base above 1 MiB, where QEMU's PVH loading places its segments; the boot code applies the image's relative relocations before running Rust code that depends on them. A short 32-bit entry builds the boot page tables, enables long mode and jumps to Rust with the PVH start information: memory map, command line, ACPI root pointer.

### Memory (`base_kernel_system::memory`)

- All RAM is identity-mapped with 1 GiB pages (2 MiB where needed), with code read-only and executable and everything else non-executable, built before any other CPU starts. Device registers are mapped uncached during device discovery, also before other CPUs start. A virtual address is therefore the physical address the device uses: any heap buffer is DMA-capable and physically contiguous, and no translation or bounce buffer is needed.
- The heap is the remaining RAM, behind a scalable allocator with per-CPU caches; `sys_malloc` and Rust's global allocator share it.
- Thread stacks come from a reserved region of fixed slots separated by unmapped guard pages, mapped with 4 KiB pages. A slot's pages are mapped on first touch by the page-fault handler under one lock, and kept for reuse, so slots are never unmapped and need no TLB shootdowns.

### CPUs, interrupts and time (`base_kernel_system::arch`, `base_kernel_system::time`)

- SMP start-up through the x2APIC with INIT-SIPI, from the CPUs in ACPI's MADT, through a real-mode trampoline copied to `0x8000`; per-CPU data reached through `gs`.
- Interrupts: threads run with interrupts disabled, and a CPU enables them only in its idle loop, for one `sti; hlt`. An interrupt therefore never lands in application code, so its red zone and vector registers never need saving, kernel locks need no interrupt masking, and the handlers only acknowledge the interrupt. Faults that may come from a broken stack (NMI, double fault, page fault, machine check) run on a per-CPU IST stack. Later: MSI-X vectors routed to the CPU that owns each device queue; IPIs to wake a halted CPU or to forward work.
- Time: the invariant TSC as the monotonic clock, calibrated from the hypervisor (kvmclock or CPUID); the TSC-deadline timer for per-CPU wake-ups; wall-clock time from kvmclock. Timers stay in Native's per-worker queues; the kernel only needs "wake this CPU at time T".

### Threads (`base_kernel_system::thread`)

Few threads: one Native worker per CPU, plus blocking-pool threads. Each thread is placed on a CPU when created, round-robin unless the creator names one, and stays there. Each CPU has a run queue and switches only when its running thread blocks, on a futex, a sleep, a join or a driver wait. Futexes are a hash of wait queues keyed by address.

Threads are pinned unless marked preemptible. Event-driven workers do best when they run until they block, on a CPU of their own, so that is the default; preemption is an opt-in property of a thread, not a policy applied to all of them. This is not yet implemented, and will be when the selector's blocking pool needs it:

- **Pinned (the default).** Runs until it blocks, is never preempted, and never migrates. Native's workers are pinned. Pinned threads run with interrupts disabled, so they pay nothing for preemption existing.
- **Preemptible (opt-in).** Marked by the thread itself with `base_kernel_system::thread::set_preemptible(true)`, since the standard library's `sys_spawn2` carries no such flag (it always passes the normal priority). The selector marks its blocking-pool threads, which run long synchronous work beside the workers. A preemptible thread runs with interrupts enabled. A preempting interrupt runs on a per-CPU IST stack, so the thread's red zone is preserved, and saves its full register state, including the vector registers with `XSAVE`, into an area only preemptible threads have.

Preemption has two triggers, and no tick runs otherwise:

- A pinned thread becomes ready on a CPU running a preemptible thread: the wake-up IPI that `enqueue` already sends preempts it at once, so a worker waits one IPI behind a preemptible thread, as behind a halt. Pinned threads thus take priority over the preemptible threads sharing their CPU, like Linux's `SCHED_FIFO` over `SCHED_OTHER`.
- Two or more preemptible threads are runnable on one CPU: only then is a time-slice deadline armed, sharing the TSC-deadline timer with timed waits.

An application's own unmarked threads are pinned, so one that computes for a long time on a worker's CPU delays that worker until it blocks. A diagnostic reports this once on the console when a pinned thread has waited behind a long-running pinned thread, so the latency is visible rather than silent. With N workers on N CPUs every other thread shares a CPU with a worker; placement is round-robin, and migrating preemptible threads to idle CPUs waits for a measured need.

Blocking is `park` and `unpark`, with `std::thread::park`'s semantics. A blocked thread switches to its CPU's idle loop, which runs the next ready thread, fires due timers, or waits. Because only a thread's own CPU runs it, a parking thread has always finished switching away before it can be resumed, so a wake-up needs no handshake with the switch. Making a thread ready on a halted CPU sends that CPU an IPI.

An idle CPU polls its queue for 50 µs before halting, since waking a halted virtual CPU costs a VM exit on both sides; while it polls, other CPUs give it work without an IPI. This brought a cross-CPU channel round trip from 18 µs to 1.7 µs, in line with a round trip between threads on one CPU.

Thread stacks are fixed 64 MiB slots in a virtual region above RAM, mapped from the top down with 4 KiB pages and an unmapped guard below. A finished thread's slot, with its memory, goes to the next thread, and mappings are only added, never removed, so no CPU needs a TLB shootdown; Hermit's equivalent race, unlocked page-table updates during concurrent thread creation, cannot occur.

### Devices (`base_kernel_system::drivers`)

- PCI enumeration through the configuration space (ECAM from ACPI MCFG on QEMU's `q35` machine, which the kernel targets; the legacy I/O ports otherwise), MSI-X set-up.
- Virtio 1.x over PCI (modern only): feature negotiation, split virtqueues with event-index notification suppression, per-queue MSI-X.
- virtio-net: multiqueue (`VIRTIO_NET_F_MQ`) with one receive/transmit pair per CPU; mergeable receive buffers; checksum offload (`CSUM`, `GUEST_CSUM`); segmentation offload (`HOST_TSO4/6`, `GUEST_TSO4/6`, later `HOST_USO` for QUIC). The driver posts buffers by address and returns used ones; it has no protocol knowledge.
- Serial console (16550) for logs, panics and the boot command line's output, and Ctrl-C received, which raises `SIGINT`. Exit through QEMU's debug exit device, then ACPI soft-off (S5).
- ACPI power management with fixed hardware (`power.rs`): the FADT's PM1 registers and SCI, the DSDT's `\_S5` sleep types, ACPI mode entered through the SMI command port, and the power button, which raises `SIGTERM`. The SCI and the serial port reach the boot CPU through the I/O APIC (`arch/x86_64/ioapic.rs`), as the MADT's interrupt source overrides say, as vectors that run kernel handlers in the idle loop with interrupts disabled, so that a level-triggered source is quieted before the CPU takes interrupts again. Only the power button may raise the SCI: other PM1 and general-purpose events are disabled and cleared, and a handler's vector is acknowledged only after the handler has run, so that the level-triggered SCI is not delivered again before its source is quiet. Interrupts are taken only in the idle loop, so the power button and Ctrl-C are seen when the boot CPU next idles: a thread that keeps it busy delays them. `\_S5` is found by scanning the DSDT's AML rather than interpreting it, as QEMU defines it. Hardware-reduced ACPI, which Cloud Hypervisor uses, signals its button through a Generic Event Device that AML methods drive, and is not yet supported.
- Signals (`signal.rs`): `SIGINT` and `SIGTERM`, raised by the console and the power button, are queued for a waiting thread while something watches them; otherwise they stop the machine with status 0, as an orchestrator's or a terminal's request to stop is a clean one. The selector delivers them through base-scheduler's `Signals`.

Later: virtio-blk, virtio-fs and a read-only image for files; virtio-rng if RDRAND is unavailable; virtio over MMIO for Firecracker.

### Network protocols (`base-kernel-net`)

A `no_std` crate with `alloc`, independent of the kernel and the hardware, so that it is tested, fuzzed and benchmarked on the host:

- `ethernet.rs`, `arp.rs`, `ipv4.rs`, `icmp.rs`: parsing and building headers in place, a neighbor table, echo replies. IPv6 with neighbor discovery follows.
- `dhcp.rs`: a DHCP client (RFC 2131), as a state machine that the stack drives: discovering, requesting, and renewing and rebinding its lease, with randomized backoff. Until it holds a lease, the interface's address is `0.0.0.0/32`, through which only broadcast is reachable.
- `udp.rs`: datagrams delivered as the received buffer with the payload's offset and source address; sends prepend headers in a separate small buffer so the payload is never copied.
- `tcp/`: our own TCP. Connection state machine (RFC 9293), sequence-number checks and RST protection (RFC 5961), ISNs from a keyed hash (RFC 6528), MSS and window scaling (RFC 7323), retransmission timeouts (RFC 6298), delayed ACKs, Nagle in Minshall's variant with `TCP_NODELAY`, NewReno (RFC 5681, RFC 6582) with an initial window of ten segments, window probes, and bounded out-of-order reassembly. Milestone 5's connections copy: each has a 256 KiB send buffer and a 256 KiB receive buffer, and owned output waits in its socket until there is room to copy it. Later: timestamps (RFC 7323), SACK (RFC 2018), keep-alive, CUBIC (RFC 9438), and the zero-copy design: receive keeps in-order data as a queue of buffer slices and out-of-order data as buffers by sequence range; send keeps a queue of owned buffers until acknowledged, segmented by the device.

The crate's interfaces are explicit: it receives a frame, the time and a buffer allocator, and returns the frames to send, the events for connections, and the next deadline. It owns no threads, clocks or devices.

### Network (`base_kernel_system::network`)

`network.rs` keeps the network as shards (below), each a stack and a device queue pair behind its own spin lock, which any thread takes to use a socket in that shard. Each shard has an owner among the selector's workers: the queue pair's interrupts wake it, and it receives frames and keeps the stack's timers; a send that gives the stack an earlier timer, such as an ARP retry, wakes it too. Senders reclaim transmitted buffers themselves, and when the transmit queue is full they wait for its interrupt rather than drop the datagram. Wakers are collected under the lock and woken after it is released.

Frames from the network are not trusted: packets from impossible sources (loopback, multicast, broadcast, unspecified, or this host's own address) are dropped, and ARP adds a neighbor only from ARP addressed to this host, at a unicast link address, refreshing known neighbors otherwise (RFC 826). The neighbor table is bounded; entries expire, though one still in use keeps its address while it is asked again; and each ephemeral port is chosen at random (RFC 6056).

### Network shards (milestone 6)

One per virtio-net queue pair, and so per CPU as far as the device has queue pairs (one per CPU, for loopback, without a device): each a complete `Stack` (the interface, its own neighbor table, sockets, connections and their timers) and its queue pair, behind its own lock. The driver negotiates `VIRTIO_NET_F_MQ` and sets the number of pairs through the control queue; each pair raises its own MSI-X entry, routed to its owner's CPU. Shards share no state: what they must agree on is kept consistent by where things are put.

- **Flow ownership.** A connection belongs to the shard that created it: the one that received its SYN, or the one its socket was in when it connected. A shard steers each frame it receives (`Stack::steer`, from the headers alone) and the owner hands frames for other shards on, copied, once it has released its own lock, taking one shard's lock at a time; correctness never depends on how the device chooses receive queues. A tap device sends a flow's frames to the queue that last transmitted on it, which is its shard's, and otherwise chooses by a hash of the flow, which is how the SYN chose its shard; so forwarding is rare: about ten frames, of over a hundred thousand, in a single-connection benchmark run. Correctness does depend on one property of the device's choice: a SYN opening a connection is handled by the listening shard that receives it, without asking the others whether they hold its addresses already (as after TIME-WAIT, or for a retransmitted SYN), which would cost every shard's lock per connection; so each flow's segments must reach one queue until the shard transmits on another, as with a tap device or RSS with a fixed key.
- **Ports.** Every binding of port `p` is in shard `p % n` of `n`: a TCP socket opens in the running CPU's shard and moves, while unbound, to its port's shard when bound to one, and each shard chooses ephemeral ports only from its own residue class. Binding never needs more than one shard's lock, and a segment for a connection a shard lacks is looked for first in its local port's shard.
- **Listening.** A listener listens in every shard, as the same address, as `SO_REUSEPORT` does; a connection's handshake completes in the shard that received its SYN, and `accept` takes from the caller's shard first, then any other. Listening binds every copy before any listens, so that a failure leaves none listening. Each copy has the whole backlog and half-open limit, so a listener holds up to `n` times as many. Over loopback, a connection stays in the shard that started it: it reaches listeners, which are in every shard, but not a connected socket in another shard, so a simultaneous open between shards is refused.
- **ARP and UDP.** A shard answers the ARP it receives, and the others learn from it without answering (`Stack::learn`), so each knows the neighbors. UDP sockets all live in shard 0, which other shards forward UDP to.

### Selector (`base-kernel` crate)

The `std` crate that applications use. `KernelSelector` implements `Selector` and the socket, packet and buffer-pool capabilities; `KernelDriver` implements `SelectorDriver`, driver `i` of `w` owning the shards whose index divided by `w` leaves `i`, so that every shard has an owner whatever the number of workers; and `scheduler()` returns `NativeScheduler<KernelSelector>` with one worker per CPU.

`KernelSelector<R>` also implements `AddressResolution`, through the `NameResolver` `R` (`src/resolver.rs`), a type parameter so that an image links only the resolvers it chooses, with `scheduler_with_resolver`. The selector does what every resolver shares: cancellation, rejecting empty and NUL-containing input, ports from numeric services and a few well-known names, refusing names that are not IP literals under `numeric_host`, and an entry of each returned address for each transport the hints allow, in the resolver's order, filtered by family. The resolver sees every request that passes, literals included, with its hints and a `ResolverContext`, which so far says whether the selector has closed and is where a DNS client is to find the network's operations; it answers with socket addresses, keeping IPv6 scopes and flow information, whose ports the selector sets, or fails, or declines. In a tuple, members decline what is not theirs: an answer or an error, `NameNotFound` included, ends the search. `Literals`, the default, takes IP literals, the absent name (loopback, or the wildcard for binding) and `localhost` (RFC 6761), and declines the rest, which then are not found; a tuple tries its members in turn, so that a DNS client or a hosts table follows it, as `(Literals, Dns)`. Handles borrow the selector's resolver-independent `Core`, so that only the selector and its scheduler carry the parameter. Where resolution differs from `getaddrinfo` is listed in `src/resolver.rs`.

`SelectorWorker::turn(timeout)` is its shards' loop: collect a bounded batch from each receive queue, run the protocols, wake the tasks made ready, reclaim transmitted buffers, fire due protocol timers, hand on frames for other shards, and return. With nothing to do it enables queue interrupts, re-checks, sets the deadline to the earliest of `timeout` and its protocol timers, and parks; a device interrupt, the deadline, or the worker's waker (an IPI) wakes it.

Socket handles share their socket's place, its shard and identity there, which they look up at each operation: an atomic load once the socket is bound or connected. An operation takes its shard's lock from whichever CPU polls it; since a task is usually woken, and so run, by the worker that owns its connection's shard, the lock is mostly taken on its own CPU. Submitting operations to the owner instead, so that they need no lock, waits on measurements that show the lock's cost.

Zero-copy follows the existing contracts. A stream reader's owned `read` returns a lease on the receive buffer, sliced to the payload; a packet reader's `read` returns the datagram's buffer as its message. Owned `submit` and `write_owned` pass the application's buffer to the device and retain it until TCP has it acknowledged, or until UDP's transmission completes. Borrowed `read_into` and `write` copy, as they must, since their buffers are only valid during a poll.

## Workspace

```
base-kernel/
  Cargo.toml            workspace; the `base-kernel` crate (std): selector, scheduler()
  src/selector/         KernelSelector, KernelDriver, socket and packet handles, signals
  src/resolver.rs       NameResolver, Literals, tuples of resolvers, the resolution pipeline
  crates/system/        base-kernel-system: no_std
    src/abi.rs          sys_* functions, runtime entry; files are stubs (standard
                        streams only, `open` fails) until a file system exists
    src/arch/x86_64/    boot (PVH), GDT/IDT/IST, x2APIC, I/O APIC, SMP, TSC
    src/memory/         identity map, heap, stack slots, page faults
    src/thread/         threads, run queues, futexes
    src/drivers/        pci.rs, virtio/{pci.rs, queue.rs}, net/virtio.rs, serial.rs
    src/network.rs      shards: a stack and a queue pair behind a lock each,
                        forwarding frames between them
    src/acpi.rs         MADT, MCFG, FADT, the DSDT's \_S5
    src/power.rs        the power button (SCI), soft-off
    src/signal.rs       SIGINT and SIGTERM for the program, and their default
  crates/net/           base-kernel-net: no_std: ethernet.rs, arp.rs, ipv4.rs, icmp.rs, udp.rs,
                        dhcp.rs, neighbors.rs, udp_sockets.rs, stack.rs, tcp/ (header.rs,
                        connection.rs, sockets.rs), siphash.rs
  examples/             bench, smoke, network (ping and UDP echo), udp_send, stop (signals)
  tests/                conformance suites, run in QEMU
  bench/                the Linux comparison
```

Device drivers live under `crates/system/src/drivers/`; protocol implementations live in `base-kernel-net` (`crates/net/src/tcp/`, `crates/net/src/udp.rs`), separate from the drivers so that they build and test on the host.

## Milestones

Each milestone ends with something that runs in QEMU and a measurement or test that shows it.

1. **Boot.** PVH entry, long mode, identity map, serial, heap, `runtime_entry`, TLS, exit: a standard-library "hello" runs. *Done*: `crates/system`, `cargo boot -p base-kernel-system --example hello`; a 107 KiB image runs from QEMU start to exit in about 110 ms, including a 20 ms sleep, and `sys_clock_gettime` inlines away entirely in release builds.
2. **Threads and time.** SMP start-up, run queues, futexes, stacks, TSC clock and deadlines: Native's smoke example runs on all CPUs. *Done*: `KernelSelector` in `src/selector/`; `./test.sh` passes up to 8 CPUs, and soak runs pass at 16, 24 and 32.
3. **Devices.** PCI, MSI-X, virtio transport and virtqueues, single-queue virtio-net: the image answers ARP and ping. *Done*: `drivers/`, `interrupt.rs` and the network module (then `shard.rs`) in `crates/system`, and `crates/net` (Ethernet, ARP, IPv4, ICMP echo, with 100% coverage on the host); the `network` example answers pings in 35–40 µs at 2 ms intervals, and in 90 µs from a halted CPU, in line with a Linux 7.3.8 guest under the same QEMU configuration (38 µs and 112 µs).
4. **UDP and IP.** Ethernet, ARP, IPv4, ICMP, UDP, the selector's packet handles: the datagram conformance suites pass. *Done*: the stack in `base-kernel-net` (UDP sockets, a neighbor table with ARP retries, routing through an optional gateway, and loopback, with 100% coverage on the host), `network.rs` in `base-kernel-system`, and the selector's sockets and packet handles; all 9 datagram conformance cases pass, including the peek and `dont_route` cases Hermit could not, and UDP echo over virtio-net returns datagrams of up to 1,472 bytes in 17 µs median. As a step towards shards, the stack and device share one lock, which any worker takes to use a socket; milestone 6 replaces it.
5. **TCP, one shard.** Our TCP with copying buffers on a single queue: the stream conformance suites pass, and the echo and HTTP benchmarks run against Linux. *Done*: TCP in `base-kernel-net` (connections, a socket table, and owned output that progresses without its writer, with 100% coverage on the host), served through the selector's stream handles and socket operations, with loopback delivered within the operation that sends; all 47 conformance cases pass, 36 of them stream cases, and `test.sh` echoes TCP over virtio-net with a Linux peer (64 MiB at about 850 MB/s each way). `bench/run.py` measures both guests under the same QEMU configuration (q35, 4 vCPUs, vhost-net; medians of 3 runs of 5 s):

   | Workload | Connections | Linux, requests/s (p50, p99 µs) | base-kernel, requests/s (p50, p99 µs) |
   | --- | --- | --- | --- |
   | echo 64 B | 1 | 35,542 (27, 43) | 51,880 (18, 34) |
   | echo 4096 B | 1 | 26,400 (36, 57) | 30,233 (32, 47) |
   | HTTP hello | 1 | 28,835 (31, 71) | 40,207 (23, 42) |
   | echo 64 B | 32 | 343,422 (92, 161) | 142,347 (219, 466) |
   | echo 4096 B | 32 | 183,594 (170, 340) | 136,332 (224, 434) |
   | HTTP hello | 32 | 219,072 (130, 432) | 140,819 (165, 756) |

   One connection runs faster than on Linux; 32 run behind it, through one lock and one queue pair, all received on one CPU, which is what milestone 6 replaces. Deferred: SYN cookies, compact TIME-WAIT records, and a deadline heap for the stack's timers, which scan every connection.
6. **Shards.** Multiqueue, one shard per CPU, flow ownership: throughput scales with connections in the 32-connection benchmarks. *Done*: multiqueue virtio-net (`VIRTIO_NET_F_MQ` through the control queue, an MSI-X entry per queue pair), a shard per queue pair in `network.rs`, each a stack behind its own lock, with steering, forwarding, port partitions, listeners in every shard and ARP learned everywhere in `base-kernel-net` (100% coverage on the host), and sockets that find their shard in the selector; all 48 conformance cases pass on 1, 2 and 4 CPUs, one of them for the shards. On the way, profiling the guest from the host (`perf kvm --guest`, with the image as its `vmlinux`) showed four CPUs spending 62% of their time spinning on milestone 5's one lock at 32 connections, and 11% in `Stack::next_deadline`, which scanned every connection twice per socket operation under it; keeping a conservative earliest deadline instead, made exact when timers run, took 64-byte echo at 32 connections from 131,000 to 333,000 requests per second before the shards. Guests now use a multiqueue tap device (`multi_queue`, opened with `queues=N` and `mq=on`), with a queue pair per vCPU for both. `bench/run.py`, medians of 3 runs of 5 s:

   | Workload | vCPUs | Connections | Linux, requests/s (p50, p99 µs) | base-kernel, requests/s (p50, p99 µs) |
   | --- | --- | --- | --- | --- |
   | echo 64 B | 4 | 1 | 18,161 (28, 607) | 54,562 (18, 24) |
   | echo 4096 B | 4 | 1 | 25,633 (37, 65) | 31,259 (30, 39) |
   | HTTP hello | 4 | 1 | 33,865 (28, 42) | 50,639 (19, 27) |
   | echo 64 B | 4 | 32 | 199,200 (156, 308) | 543,307 (45, 124) |
   | echo 4096 B | 4 | 32 | 159,702 (185, 465) | 276,884 (98, 550) |
   | HTTP hello | 4 | 32 | 221,969 (138, 284) | 530,728 (58, 101) |
   | echo 64 B | 8 | 32 | 442,881 (68, 135) | 717,284 (43, 82) |
   | echo 64 B | 8 | 128 | 761,494 (142, 464) | 1,192,680 (88, 432) |
   | HTTP hello | 8 | 32 | 416,821 (72, 147) | 708,060 (43, 77) |
   | HTTP hello | 8 | 128 | 662,850 (147, 535) | 1,431,873 (88, 154) |

   At 8 vCPUs the guests run on 8 host cores and their SMT siblings, with the clients on the other 8. Both guests sometimes show millisecond stalls with one connection, as Linux's 64-byte median shows here and ours did in some early runs (16,000 requests per second, p99 0.9 ms), which further runs did not reproduce; the host's scheduling of vCPU and vhost threads is the likely cause, and it is not yet understood. Deferred: submitting operations to their shard's owner rather than taking its lock from other CPUs; looking for a segment's connection only in its local port's shard unless the port is a listener's, since a flood of segments for no connection now takes every shard's lock for each; polling a shard whose owner could not route its interrupts, which is left unpolled as the single shard was; SYN cookies, compact TIME-WAIT records, and a deadline heap.
7. **Zero-copy.** Receive leases, owned transmission, checksum and segmentation offload: measured against milestone 6 and Linux. *So far*: at 32 connections of 4096-byte echo, the guest spent 25% of its time in TCP checksums, summed a 16-bit word at a time, much of it in the owners' receive batches, under shard locks that other CPUs spun on. Summing 32-bit words into a 64-bit accumulator, which the compiler vectorizes, took that workload from 277,000 to 312,000 requests per second, and one connection from 31,000 to 37,000. The device now completes transmitted checksums (`VIRTIO_NET_F_CSUM`, through `FrameSink::send_checksummed`, which completes them in software for a device that cannot) and vouches for received ones (`VIRTIO_NET_F_GUEST_CSUM`: frames it verified, or that come from the host without a checksum yet, skip verification), which removes checksums from the profile; its effect on throughput was within the noise of a host busy with other work, where the remaining cost, spinning on shard locks, was the next step.

   That spinning came from the scheduler, not the shards. Counting shard lock acquisitions showed 40% of them taken from a CPU other than the shard owner's at 32 connections, 80% of those finding the lock held: Native's idle workers stole tasks that an owner's driver turn had woken, ran them on their own CPUs, and the tasks' next events brought them back. With stealing disabled, cross-CPU acquisitions fell to almost none. Moving connections to their task's CPU instead, as Linux's receive flow steering does, did not help: stolen tasks return within a few operations, so each steal became a migration (about 0.4 per request), and throughput fell. base-scheduler now lets a selector worker declare itself affine (its `design/selector-affinity.md`): Native's idle workers leave the tasks it wakes with it unless it stops reaching turn boundaries, which idle workers watch for, so stall rescue still holds. `KernelWorker` declares itself affine when it owns shards, and cross-CPU shard locking and spinning disappear: 64-byte echo at 32 connections rose from about 521,000 to 619,000 requests per second, and HTTP from 523,000 to 598,000. `bench/run.py`, medians of 3 runs of 5 s, against Linux under the same configuration:

   | Workload | vCPUs | Connections | Linux, requests/s (p50, p99 µs) | base-kernel, requests/s (p50, p99 µs) |
   | --- | --- | --- | --- | --- |
   | echo 64 B | 4 | 1 | 33,004 (29, 56) | 52,984 (18, 28) |
   | echo 4096 B | 4 | 1 | 21,470 (43, 110) | 35,994 (26, 67) |
   | HTTP hello | 4 | 1 | 30,531 (30, 52) | 45,162 (20, 38) |
   | echo 64 B | 4 | 32 | 208,641 (145, 330) | 589,324 (49, 122) |
   | echo 4096 B | 4 | 32 | 152,854 (186, 689) | 323,718 (96, 179) |
   | HTTP hello | 4 | 32 | 205,034 (147, 307) | 508,024 (57, 121) |
   | echo 64 B | 8 | 32 | 272,494 (79, 582) | 500,134 (44, 202) |
   | echo 64 B | 8 | 128 | 648,912 (163, 546) | 1,120,186 (87, 609) |
   | HTTP hello | 8 | 32 | 277,363 (95, 421) | 652,623 (45, 104) |
   | HTTP hello | 8 | 128 | 544,209 (167, 660) | 1,334,336 (87, 249) |

   The host's load rose from 7 to 25 during these runs, from other work. 4096-byte echo at 32 connections collapsed under that load, to 107,402 (p99 2.5 ms) in the table's first run, and with affinity more than without (65,000 against 124,000 in one paired round). On the host once quieter (load 3 to 8), its row above was measured again: 323,718, and affinity matched or beat stealing in five paired rounds (320,000 to 334,000 against 310,000 to 327,000). Why load makes it collapse is not yet known. Candidates:
   - Tasks on a vCPU the host deschedules wait for it until watchers judge it stuck (1 ms), where they would otherwise have been stolen.
   - Its queue pair's frames and its shards' timers wait for it regardless, for the host's whole timeslice, which a p99 of 2.5 ms fits better than the 1 ms bound.
   - An owner preempted while it holds its shard's lock, across a whole receive batch, leaves other CPUs spinning; they reach no turn boundary, watchers judge them stuck and steal tasks whose connections are in the same shards.
   - Without segmentation offload, 4096 bytes takes three frames each way where Linux sends one, tripling the work of vhost threads that share the loaded host CPUs, and filling transmit rings, which makes connections wait for transmit interrupts.

   To tell them apart, a collapsed run needs the guest's steal time, watchers' judgements, shard lock spins, transmit-queue waits and receive batch sizes, and a rerun on a quiet host. Watching also costs idle vCPUs a turn about once a millisecond while affine workers hold tasks (a few uncontended shard locks and a halt and timer exit), which belongs in that measurement too.

   Transmit segmentation offload (`VIRTIO_NET_F_HOST_TSO4`) came next. TCP connections over the interface hand the sink bursts of up to about 64 KiB (`Stack::set_segmentation`, `FrameSink::send_segmented`), which the device cuts at the connection's segment size, repeating the headers. A burst carries whole segments, and its short end only where that segment would have gone at once on its own, so Nagle's algorithm and the sender's silly window avoidance decide as they did. The driver writes bursts into one of 16 large buffers per queue pair, which a transmit descriptor points at until the device returns it. Bulk echo in `test.sh` rose from about 1,200 to 1,600 MB/s each way. In paired rounds on a host loaded from 10 to 19, 4096-byte echo at 32 connections rose from 212,000–218,000 to 225,000–250,000 requests per second, and 64 KiB echo from 29,000–34,000 to 45,000–49,000; 64-byte echo and HTTP, whose replies fit one segment, did not change. In one round both builds collapsed, offload more (45,000 against 76,000), so segmentation offload on transmit does not explain the collapse.

   Then receiving segments whole: the driver negotiates `VIRTIO_NET_F_GUEST_TSO4` with mergeable receive buffers (`VIRTIO_NET_F_MRG_RXBUF`), so the host hands over the TCP segments its own stack formed, of up to 64 KiB, instead of cutting them; a frame spread across several 2 KiB buffers is gathered into one per queue pair, a copy that receive leases would avoid, and frames in one buffer are handed up where they lie. If the device publishes a frame's buffers one at a time, as virtio allows and VMMs built on rust-vmm do, the gathering resumes in the next receive batch. The stack takes segments longer than its own, and acknowledges by bytes received; but segments held out of order, until then bounded by count, could each now be 64 KiB, so they are bounded by the receive window's bytes too. A ring of 256 buffers of 2 KiB holds about seven frames of 64 KiB, which a larger receive queue would raise. The host's BIG TCP (`gso_max_size` above 65,536 on the tap) would send IPv4 packets longer than their length field can say, which the stack drops: it is to be left off. In paired rounds on a quiet host (load 4), against transmit offload alone:

   | Workload | Connections | Before, requests/s | After, requests/s |
   | --- | --- | --- | --- |
   | echo 4096 B | 32 | 309,000–347,000 | 398,000–407,000 |
   | echo 64 KiB | 32 | 59,000–65,000 | 159,000–169,000 |
   | echo 4096 B | 1 | 34,000–35,000 | 43,000–44,000 |

   64-byte echo and HTTP did not change, and bulk echo in `test.sh` rose from about 1,600 to 2,100 MB/s each way.

   What copying remains was measured last. Through the borrowed `read_into` and `write` that the benchmarks use, a byte of a segment spread across receive buffers is copied five times in the guest: gathered from mergeable buffers, into the connection's receive buffer, out to the reader, into the send buffer, and into a transmit buffer (four for a segment in one buffer; out-of-order data and frames forwarded between shards once more). Linux copies it twice: its virtio-net attaches mergeable pages to the packet as fragments, the reader's copy is the first, the writer's into the packet the second, and the device reads the fragments where they lie. At 64 KiB echo at 32 connections, `memcpy` took 25% of guest time across 4 vCPUs, about 5.9 µs per request against a mean round trip of 192 µs (32 connections at 166,664 requests per second); at 4096 bytes, 3%. Removing three of the five copies would shorten the round trip, which in these closed-loop benchmarks is what raises throughput, by about 2% at 64 KiB, unless queueing behind a busy shard owner multiplies it; the guest's CPUs were 57% and 68% idle, so it would not free capacity that is short either. Receive leases and owned transmission are deferred on priority, behind making images deployable, with this design:
   - Transmission from reference-counted chunks: the send buffer becomes a queue of shared blocks, which a borrowed write appends to (never rewriting bytes already handed to the device) and an owned one (`submit`, `write_owned_vectored`) joins as it is. A burst is a descriptor chain: a per-segment buffer of the virtio, Ethernet, IPv4 and TCP headers, then descriptors pointing into the chunks (memory is identity-mapped), as one indirect descriptor where `VIRTIO_RING_F_INDIRECT_DESC` is negotiated and chained otherwise; chains are bounded by the queue's size and vhost's 1,024 pieces, so many small owned pieces are copied together past a limit. Each piece holds its chunk until the device returns it, and the connection until the peer acknowledges it, which changes when a submitted owner is released, and so what base-scheduler's flushing means, from copied to acknowledged.
   - Receive leases: receive buffers become reference-counted blocks from a pool, returned to it when the last slice is dropped; the stack parses headers in a frame's first buffer and takes the payload as slices across its buffers, so nothing is gathered; connections queue the slices, in order and out of order, forwarding between shards moves them, and readers copy from them or take them as shared bytes. Payloads under about 512 bytes are copied instead, as base-buffer's stream buffers do, and blocks are charged at their size, not their payload's, against receive windows and the out-of-order bound. The pool is sized to the ring plus what connections may hold, and when it runs low, frames are copied and their buffers reposted at once, as Linux's copybreak does, so that slow readers cannot starve a queue's ring and stall every connection on it.

8. **Deployable.** DHCP and DNS, and graceful shutdown from ACPI power-off, so that an image runs where addresses are assigned and VMs are stopped by their orchestrators. *So far*: DHCP; graceful shutdown, through base-scheduler's `Signals`, which `KernelSelector` implements (`src/selector/signals.rs`) for the kernel's `SIGTERM`, raised by the power button, and `SIGINT`, by Ctrl-C on the serial console, and for `base_kernel::raise`, which delivers on its caller's thread; the kernel's signals are delivered by a thread that waits for them, outside every lock, so that targets may subscribe and unsubscribe, and one delivered to no subscription stops the machine with status 0; and an exit powers the machine off through ACPI. And name resolution without DNS (see the selector), so that code generic over `AddressResolution`, as base-endpoint's `HostEndpoint` is for binding and connecting, runs on base-kernel; a DNS client is to follow as a `NameResolver`, when programs connect out by name. Without `ip=`, or with `ip=dhcp`, shard 0's stack, which holds every UDP socket, runs `dhcp::Client`; it intercepts datagrams to port 68, which it takes whatever their destination address until it has one, and sends the client's messages from `0.0.0.0` by broadcast, or to the server once leased, through the UDP path. A change of lease leaves shard 0 through `Stack::take_lease_change`, which `network::with` collects with the stack's other effects and gives the other shards (`Stack::configure`) once shard 0 is released, so that no two shards are locked at once. Boot waits up to 10 s for the first lease, polling every shard, since the device chooses the queue that receives the server's broadcasts; the program starts then even without one. The client asks for broadcast replies, so that servers need not unicast to an address the interface does not have, and neither probes an offered address with ARP nor reads options from the `sname` and `file` fields. Leases shorter than a minute are held for one, so that a server granting none cannot keep the client cycling. Changes are numbered as shard 0 makes them and applied under one lock, so that one handed on late cannot undo a later one; renewals that change nothing are not logged. While the client runs, it takes every datagram to port 68, and, as on Linux, sockets bound to an address that a new lease replaces or a lost one takes away are left as they are, their connections failing by timeout. `test.sh` leases an address from QEMU's user-mode network (`BASE_KERNEL_USER_NETWORK`), with its router and DNS server, and echoes TCP through a forwarded port.

9. **TCP for real networks.** Measured on simulated paths that delay, queue and lose segments, then timestamps, SACK with loss recovery for many losses a window, CUBIC, keep-alive, SYN cookies, compact TIME-WAIT and a deadline heap. *So far*: the simulator (`tcp/connection/tests/simulation.rs`), on which two connections exchange data through a link each way, with a propagation delay, a bottleneck that serializes segments at its rate, a drop-tail queue before it, and chosen or seeded random losses, in simulated time; and `Connection::statistics`, segments and bytes sent and retransmitted, timeouts and fast recoveries, which it measures. It found that the receiver kept at most 64 out-of-order segments, so that on any path of more than 64 segments in flight, about 93 kB, the segments after a loss were dropped beyond the 64th, and one loss cost a retransmission timeout and the window again: out-of-order data is now held as disjoint ranges, merged as they meet, so that the limit counts holes; a merge keeps the largest range and copies into it only what lies outside it, so that a peer's tiny segments in front of a large range cost their own bytes rather than the range's. On 100 Mbit/s with 10 ms round trips (`cargo test -p base-kernel-net report -- --ignored --nocapture`):

   | Path | Before | After |
   | --- | --- | --- |
   | 4 MiB, queue deeper than the window, no loss | 375 ms | 375 ms |
   | 1 MiB, one loss | 1,178 ms, 161 segments sent again, a timeout | 143 ms, 1 segment again |
   | 1 MiB, four losses in a window | 1,172 ms, 224 again, a timeout | 167 ms, 4 again |
   | 4 MiB, a queue of one round trip, which slow start overflows | 2,951 ms | 666 ms, the 21 losses repaired at one a round trip |
   | 2 MiB, 1% random loss each way | 1,972 ms, 373 again | 1,271 ms, 15 again |

   NewReno's one repair a round trip, after slow start overflows a queue, is what SACK is to improve.

   Then timestamps (RFC 7323), offered on every SYN and sent on every segment when both sides offer them, as Linux does by default. The clock ticks in milliseconds from an offset that the socket table keys by the connection's addresses, as it does initial sequence numbers but with a hash of its own (section 5.4, Linux's `secure_tcp_ts_off`), so that timestamps reveal neither the machine's uptime nor, compared with sequence numbers, anything else, and a new incarnation's follow the last one's. PAWS (section 5.3) comes first, before the sequence number is judged: a segment whose timestamp is older than TS.Recent, the peer's latest, is an old duplicate, dropped and answered, unless it is a reset or TS.Recent is 24 days old. TS.Recent is taken from accepted segments that reach the window's left edge (Last.ACK.sent), even once it has expired, as Linux takes it, and only after their acknowledgments are accepted, so that a refused one cannot move it. The echo of an acknowledgment after a retransmission timeout, which Karn's algorithm leaves untimed, measures its round trip, unless it is zero or older than the longest timeout; round trips are otherwise still measured in nanoseconds, once a window, which millisecond timestamps could not match within a data center. Segments without a timestamp are taken, as Linux takes them, though section 3.2 would drop them. Segments carry 12 bytes fewer, 1,448 with an MSS of 1,460, so the simulator, which uses timestamps from here on, reports slightly different numbers. Against Linux on the tap, its segment size falls from 1,460 to 1,448, as it does only when both sides send timestamps.

   Then selective acknowledgments (RFC 2018), offered on every SYN, packed beside the timestamp as Linux packs them, so that a SYN's options stay 20 bytes. The receiver reports its held ranges in the acknowledgments it sends while it holds any: the range that grew last first, then the others by how recently they grew, so that blocks repeat across acknowledgments, three beside a timestamp and four without. Segments of data carry none, since blocks would take their payload's room and break segmentation offload's cutting, so a pending acknowledgment still follows them to carry the blocks; and data that fills part of a gap is acknowledged at once (RFC 5681, section 4.2), as it should have been without SACK. The sender keeps a scoreboard of what the peer reports, at most 128 ranges, and ignores blocks that start at or below the cumulative acknowledgment, as RFC 2883's duplicate reports do and a reordered acknowledgment's may, or end beyond what it sent. Recovery follows RFC 6675: it begins on the third duplicate, which is any acknowledgment that reports more data, or one that reports none at all, as from a peer that takes SACK and sends no blocks, but not one whose blocks report nothing new, as duplicate reports do; or once more than two segments' worth, or three ranges, lie beyond the first unacknowledged byte (IsLost); the congestion window is halved without inflation, and what is sent is the window less the pipe, an estimate of what is in flight from the holes the scoreboard does not count lost and the retransmissions; lost holes go first, then new data, then holes not yet counted lost, which keep acknowledgments coming. A timeout forgets the scoreboard, since the peer may give up what it reported (section 8), but going back then skips what the peer reports from there on. Nothing is timed in recovery, with SACK or without, since the acknowledgment of new data sent then waits for the holes below it, which go again (Karn's algorithm); NewReno timed new data in recovery before, and so could time a partial acknowledgment's retransmission. Two parts of RFC 6675 are not here yet: the rescue retransmission (rule 4), and any detection of a lost retransmission, so that a loss at the tail of recovery, or of a retransmission, waits for the timeout, which Linux's RACK-TLP (RFC 8985) avoids; and the window falls to half at once on entry, rather than by proportional rate reduction (RFC 6937), so that after many losses, when the pipe is far below the window, the retransmissions go out in one burst. Peers without SACK keep NewReno, and the simulator reports both (`report`):

   | Path | NewReno | SACK |
   | --- | --- | --- |
   | 4 MiB, queue deeper than the window, no loss | 378 ms | 378 ms |
   | 1 MiB, one loss | 143 ms | 143 ms |
   | 1 MiB, four losses in a window | 168 ms | 144 ms, as one |
   | 4 MiB, a queue of one round trip, which slow start overflows | 686 ms, 23 losses in two recoveries | 386 ms, 17 losses in one |
   | 2 MiB, 1% random loss each way | 1,112 ms | 1,110 ms |

   Isolated random losses, one a window, gain nothing from SACK. Against Linux, on a tap in a user and network namespace (`unshare -rn`, so that no root is needed) that delays frames to the guest by 5 ms and loses 1% of them (netem), and drops 1% of the guest's on ingress, a verified 16 MiB echo took 6.2–10.0 s with SACK against 9.2–17.3 s without, in five runs on three seeds, and 1.4 s against 2.6 s on a fourth, luckier one. Linux's counters in the namespace show it took every block the guest sent (no `TCPSACKDiscard`), and, sending to the guest, recovered 30 times by SACK with one timeout, where without SACK it timed out 17 times and failed 6 of its 13 recoveries. On the tap without loss, on a quiet host (load 1–6), echo and HTTP throughput did not change: 64-byte echo at 32 connections 601,000–655,000 requests per second against 619,000–629,000, HTTP 596,000–649,000 against 559,000–654,000. The receiver sends no D-SACK (RFC 2883), with which Linux would undo the retransmissions its loss probes and reordering heuristics find needless.

   Then CUBIC (RFC 9438), Linux's congestion control, in `tcp/cubic.rs`, which connections use from here on; Reno's remains for tests and the simulator's comparisons. A loss takes the window to 70% of what was in flight, rather than half; then, in congestion avoidance, it grows towards a cubic function of the time since the epoch began, `W_max + C(t − K)³` with C = 0.4 segments a second cubed, aiming a round trip ahead and at most 1.5 times the window a round trip, concave as it returns to the window before the loss, W_max, which it reaches after K, and convex beyond, probing; and never more slowly than Reno's estimate, growing by 9/17 of a segment a round trip until the window before the loss and by one after, which on short round trips is the faster. A loss while still below the last maximum lowers it to 85% of the window (fast convergence). The arithmetic is in integers, without a floating-point unit's cube root: K by bisection, the cubic in microseconds in 128 bits, and growth counted in 1/1024ths of a byte, so that the small increase each acknowledgment brings adds up. And windows now grow only while they limit what is sent (RFC 7661; RFC 9438, section 5.8): when less than a segment of the window is left after sending, or, in slow start, as on Linux, at least half of it is in flight; time when it does not limit does not count in CUBIC's epoch, nor does time idle, with nothing in flight, which sending new data again skips, as Linux's `CA_EVENT_TX_START` does, so that a connection resumes the cubic where it left it rather than far beyond K, growing half its window each round trip. After a timeout, the first epoch grows from the window it begins with, as from a maximum (section 4.8), rather than back towards the window before. Not here yet: HyStart++ (RFC 9406), which ends slow start before it overflows a queue; and undoing a reduction that a spurious loss or timeout caused (section 4.9), which needs D-SACK or timestamps' Eifel detection. In slow start, the window counts as limiting when half of it is in flight at the end of a transmission, where Linux remembers the most in flight over the last window, so that an application that writes a window at a time and waits grows it about 1.5 times a round trip rather than twice. In the simulator (`report`), with SACK:

   | Path | Reno | CUBIC |
   | --- | --- | --- |
   | 1 MiB, one loss | 143 ms | 120 ms |
   | 1 MiB, four losses in a window | 144 ms | 120 ms |
   | 4 MiB, a queue of one round trip | 386 ms, 17 losses in one recovery | 386 ms, 46 in two |
   | 2 MiB, 1% random loss each way | 1,110 ms | 825 ms |
   | 32 MiB, 0.05% random loss | 4,611 ms | 4,165 ms |
   | 32 MiB, 0.05% random loss, 20 ms round trips | 8,648 ms | 7,666 ms |

   CUBIC regains the shallow queue's limit sooner, and so overflows it again. Through the lossy tap against Linux (`bench/lossy.sh`, 1% each way, 5 ms), the median of eight verified 16 MiB echoes fell from 7.5 s (0.6–12.9 s) with Reno's growth to 2.4 s (0.9–4.3 s); on the tap without loss, on a quiet host, throughput did not change. Long, fast paths gain less than they could while the receive buffer is 256 KiB: at 20 ms, the window it allows is about the path's bandwidth-delay product at 100 Mbit/s, which buffer autotuning is to lift.

   Then keep-alive, base-scheduler's `SocketKeepalive` (`SO_KEEPALIVE`), with Linux's default timing, which the option leaves to the system: a connection that has heard nothing from its peer for two hours (`KEEPALIVE_TIME`, RFC 1122's least default), with nothing in flight or waiting to be sent, whose loss the retransmission timer would notice instead, sends a probe, a segment one before SND.UNA as Linux sends it, every 75 seconds until one is answered, and after nine unanswered gives up, as on a retransmission timeout, with a reset and `TimedOut`. Any acceptable acknowledgment counts as hearing from the peer; turning keep-alive on counts the idle time from then, at the earliest. Established, CLOSE-WAIT and FIN-WAIT-2 connections probe. A socket's options are now one `tcp::Settings`, `nodelay` and `keepalive`, which moves with a socket that binding sends to another shard, is copied to a listener's replicas, and is taken by the connections a listener accepts; the selector's `configure` changes a socket and its replicas at once. Against Linux on the tap, a connection whose Linux end probes every second, giving up after two unanswered, outlives eight idle seconds with none unanswered. Two hours is longer than many NATs and load balancers keep an idle flow (AWS's network load balancer, 350 seconds), so programs behind them need shorter times, which `SocketKeepalive` cannot express: per-socket timing (`TCP_KEEPIDLE` and its kin) or a kernel parameter is to follow when a program needs it.

   Then buffers that grow as the path needs, as Linux's do, since 256 KiB capped a connection at 2.5 MB/s over 100 ms, and at about 4 Gbit/s even over half a millisecond, within a cloud zone. The receive buffer grows by dynamic right-sizing (Linux's `tcp_rcv_space_adjust`): once a round trip, as the receiver measures it, from its timestamps' echoes in full segments, or, without them, by how long a window takes to arrive, the connection counts what the application read; once that exceeds the most it read in a round trip before, it asks for twice that and 16 segments more, and more in proportion as the rate grew, up to 8 MiB (`BUFFER_LIMIT`); until the receiver has a round trip, the measurement restarts with each arrival, so that a connection of small messages cannot count an hour of reads as one round trip's. The send buffer asks to grow to twice the congestion window, as `tcp_sndbuf_expand`, up to the same limit. The socket table grants both from one budget, 32 MiB a shard (`BUFFER_MEMORY`), the receive buffer first, with a running total of what it granted, which connections give back when they go, so that a grant costs nothing to count though the send buffer asks at nearly every acknowledgment while the window grows; so that readers that slow down, or peers that stop acknowledging, after the buffers grew cannot hold more than that between them; first come, first served. Window scaling is chosen for 8 MiB, a shift of 8. Buffers never shrink.

   Windows of 256-byte steps made the window's right edge move back whenever the room, rounded down, fell short of what the last acknowledgment offered. So a window now never takes back what it offered (RFC 9293, section 3.8.6.2.2): what is left of the offer is kept, rounded up, as Linux's `tcp_select_window` keeps it, and taken, even beyond the buffer's end. A first attempt kept offers only while the buffer had room for them, and took them back once it was full. The lossy check against Linux then stalled about one run in four: Linux had sent into the offer the guest took back, so the guest refused the rest of that data; and, its window closed, it refused Linux's acknowledgments of its own data too, whose sequence numbers lay beyond. Its send buffer full, the echo never read, and only Linux's retransmissions, 26 seconds apart, carried an acknowledgment it could take. Rounding up makes the edge creep by less than a step at each acknowledgment while what is left is not a whole step, which a peer sending whole segments ends by filling it; offers are kept only while the buffer holds less than 64 KiB beyond its end (`OVERFILL`), against a peer that sends tiny segments to make it creep. Thirty runs of the lossy check then passed, median 2.4 s.

   Larger windows took away the cap that had kept slow start from overflowing queues: on the simulator's shallow queue, autotuning alone lost 328 segments, with a timeout. So slow start ends as HyStart does on Linux with CUBIC (`tcp/hystart.rs`): when the least of a round trip's first eight samples, from timestamps' echoes, exceeds the least round trip by an eighth of it, between 4 and 16 ms (RFC 9406's threshold); or when a round's acknowledgments keep coming, under 2 ms apart, for longer than half the least round trip, the ACK train, which catches a queue of a round trip's bytes or less that slow start would fill within one round, before samples could show it; from a window of 16 segments. RFC 9406's HyStart++ instead grows a quarter as fast for five more rounds, which on a 100 ms path took the window from 866 KB to 4.7 MB into a 4 MiB queue, and was dropped: as on Linux, slow start ends at once. The least round trip is the connection's nanosecond samples', once a window, forgotten on a retransmission timeout, as Linux's `bictcp_reset`, since the path may have changed. In the simulator (`report`), CUBIC with SACK:

   | Path | 256 KiB buffers | Autotuning and HyStart |
   | --- | --- | --- |
   | 4 MiB, a queue of one round trip | 386 ms, 46 losses in two recoveries | 378 ms, 20 losses in one |
   | 32 MiB, 0.05% random loss, 20 ms | 7,666 ms | 7,014 ms |
   | 32 MiB, 100 Mbit/s over 100 ms, a queue of 8 MiB | 13,172 ms, 2.5 MB/s | 4,388 ms, 7.6 MB/s |
   | 64 MiB, 1 Gbit/s over 20 ms | 5,193 ms, 12.9 MB/s | 700 ms, 96 MB/s |

   Over 100 ms, HyStart ends slow start a little before the bandwidth-delay product, since unpaced slow start's bursts raise the round trip, from where CUBIC probes gently. Against Linux through a tap in a user namespace that delays frames to the guest by 50 ms (`bench/lossy.sh`'s path, without its losses), a verified 64 MiB echo took 6.6–10.2 s, as the host's load varied, rather than 15.3–15.6 s; with its losses, the lossy check passes as before.

Then, towards a first complete release, which serves TCP and UDP over IPv4 and IPv6 at native speed, copying nothing where it need not, on QEMU, KVM, Firecracker, Cloud Hypervisor, GCP and AWS, in this order: IPv6, configured by SLAAC, with neighbor discovery and dual-stack sockets; a DNS client as a `NameResolver`; the clouds, booting from a disk image, with GCP's virtio-net and gVNIC, AWS's ENA, Firecracker's and Cloud Hypervisor's devices, and the metadata services; zero-copy receive and transmission where it pays; and TCP's hardening, SYN cookies, compact TIME-WAIT, a deadline heap, RACK-TLP, unless measurements bring it forward. After: files (read-only image, virtio-blk), QUIC over zero-copy UDP with segmentation offload, aarch64.

## Testing

- `base-kernel-net` on the host: unit tests per protocol, recorded packet traces replayed through the TCP state machine, and fuzzing of every parser.
- Kernel and selector in QEMU: the examples through `test.sh`; from milestone 4, the `base-scheduler-conformance` suites, one boot per case since the target aborts on panic (the proof of concept's harness, `conformance.sh` and `tests/conformance.rs` in commit `89185e5`, is the starting point); and TCP interoperability against Linux peers on the tap network, and through loss on a tap device in a user and network namespace (`bench/lossy.sh`).
- Performance: `bench/run.py`, extended to the kernel as a second guest, with the Linux guest as the reference.
- Inlining: a probe program built with the release profile, whose disassembly is checked so that the fast paths (`Instant::now`, allocation, uncontended lock release, an operation on the current shard) contain no calls into the kernel, as a test that fails when a change stops them inlining.

## Drivers for production performance (proposed)

A proposal, not yet scheduled: to match or beat Linux with `io_uring` in throughput and p99 latency on cloud VMs and KVM hosts, not only on a local tap device with vhost-net, whose host path bounds what any guest can show.

- **GCP: gVNIC.** A native driver gives a direct path to Andromeda, with Toeplitz RSS and TSO; whether gVNIC offers USO is still to be checked. It should use the DQO queue format, not the legacy GQI. Third-generation machine types and later offer only gVNIC, and older ones offer virtio-net too. Which format each machine type offers is still to be checked: older ones may offer only GQI, so the driver may need both. By default the device has a queue per vCPU on third-generation machines, and one per two vCPUs on older ones, but at most 16 per vNIC (64 on a few types, such as C4N, Z4D and Z4M), so a large VM has far fewer queues than vCPUs.
- **AWS: ENA, with low-latency queues (LLQ).** LLQ writes transmit descriptors and headers through device memory (a write-combined BAR) to the Nitro card, with no host software in the path. Nitro instances offer no virtio device, so the clouds step needs ENA in any case: its admin queue, asynchronous event notifications, and device reset. Whether newer instance types require LLQ is still to be checked, as is how ENA and gVNIC filter multicast, which IPv6's neighbor discovery needs, where the virtio driver negotiates no filter.
- **KVM hosts.** The guest keeps virtio-net, and the host's backend changes: vhost-user over `AF_XDP`, or a virtio-capable SR-IOV VF through vhost-vdpa, removes the host's `sk_buff`s and vhost-net's scheduling stalls. A VF passed through VFIO instead would need its own driver in the guest (iavf, mlx5), not virtio-net. This is host work. It is first worth building as a benchmark rig, to tell the guest's limits from tap and vhost-net's.
- **virtio-net, as a fallback.** Proposed: packed rings (`VIRTIO_F_RING_PACKED`), indirect descriptors, RSS (`VIRTIO_NET_F_RSS`), and USO. QEMU offers RSS over a tap with vhost-net only through its eBPF steering program, which needs BPF privileges on the host. Packed rings cut cache misses, but the in-kernel vhost-net is believed not to offer them (to be checked), so they would help only with vhost-user, vDPA or hardware. RSS and zero-copy come first.

Guest work, across these drivers:

- **Zero-copy.** By the current code, the guest copies a received byte two or three times: gathering a frame that spans mergeable buffers, into the connection's buffer, and into the application's. It copies a sent byte twice: into the send buffer, and into the frame. vhost-net copies once more each way. The proposal: receive into a page pool whose pages connections lease, copying segments under a copybreak instead, as Linux's drivers do (ENA's and gVNIC's defaults are believed to be 256 bytes; to be checked), and transmit through scatter-gather chains of indirect descriptors. This is the zero-copy step of the roadmap above.
- **RSS, and fewer queues than vCPUs.** Program the device's indirection table and key directly. Then each shard could choose its ephemeral ports so that replies hash to its own queue, as Seastar's native stack does. With that, connections a shard starts are not forwarded, even when the device, not a tap, chooses queues; today `p % n` relies on the tap's steering. With fewer queues than vCPUs, shards no longer map one to a CPU.
- **Handing frames between shards without locks.** Forwarding takes the other shard's lock, so a lock holder that the host preempts stalls other vCPUs (lock-holder preemption). Proposed: per-shard single-producer queues instead. Forwarding is rare on a tap today, so first measure how often it happens under the device's RSS.
- **UDP for QUIC.** Transmit with USO (`VIRTIO_NET_F_HOST_USO`, UDP GSO; the host's tap needs Linux 6.2 or later). Deliver received datagrams to QUIC in per-flow batches within a selector turn, which works without UDP GRO on the device. This belongs to the QUIC step.
- **Interrupt moderation and bounded polling.** Bound the receive and transmit work done per turn (`BATCH`, 64 frames, bounds receiving already). Use the device's interrupt coalescing (`VIRTIO_NET_F_NOTF_COAL`, gVNIC's or ENA's moderation) to flatten p99 latency under bursty fan-in. Which virtio backends offer `NOTF_COAL` is still to be checked; it is mainly vDPA and hardware.

The proposed order:
1. Zero-copy, packed rings, RSS and USO on virtio-net.
2. Benchmark on KVM with vhost-user over `AF_XDP`.
3. gVNIC with DQO, and ENA with LLQ.
4. Per-flow UDP batching for QUIC.

The first release's order stands for now: IPv6, DNS, then the clouds. The clouds step needs working ENA and gVNIC drivers, which are this proposal's starting point. Their performance features, and the rest of the proposal, then go into the zero-copy step and later work, in the order measurements on the clouds' own VMs give.

## Open questions

- Performance targets for milestones 5–7, relative to the Linux guest; the current baseline is in [the proof of concept's record](hermit.md#measurements).
- Receive steering beyond tap multiqueue: whether `VIRTIO_NET_F_RSS` or a device's own steering keeps flows on the queue that transmits on them, as a tap device does (milestone 6), which decides how often frames are forwarded between shards.
- Whether the standard-library interface stays stable enough across Rust releases, given that Hermit publishes `rust-std-hermit` for specific releases.
- Debugging support beyond the serial console: QEMU's GDB stub with symbols, per-shard counters, packet capture.
