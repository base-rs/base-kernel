# Per-CPU Heap Cache

## Requirement

Threads on different CPUs must be able to allocate and free common block sizes without waiting for each other.

- **Common sizes** are layouts of up to 128 KiB that need an alignment of at most 16 bytes. Layouts that need a larger alignment count too, if neither their size nor their alignment is over 4 KiB. All others bypass the cache, and take the heap's lock each time.
- **No lock on the common path.** When a CPU has a free block of the right size, allocating it takes no lock and performs no atomic operation. The same is true of freeing a block that the CPU has room to keep.
- **One lock per batch.** When a CPU has no block to give, or no room to keep one, it takes the heap's lock once and moves several blocks.
- **Blocks can be freed on any CPU.** A block stays with the CPU that frees it.
- **Bounded memory.** A CPU keeps at most 10 MiB of free blocks. If the heap runs out of memory, the CPU that needs some returns its own free blocks to the heap and tries again. Free blocks on other CPUs stay where they are.

## Rationale

Every CPU shares one heap behind one spin lock. A program that allocates on several CPUs at once spends much of its time waiting for that lock. An RPC proxy that allocates for every call, at its limit on four CPUs, used 2.8 to 4.9 times as much CPU for each call without this cache as with it.

A CPU's cache needs no synchronization, because threads stay on their CPU and run with interrupts disabled until they block. If the kernel gains preemptible threads, as the [architecture](../context/architecture.md) plans, they must not be preempted while they use the cache.

## Scope

All allocations through the kernel's allocator, by the kernel and by programs, once a CPU has its per-CPU data. The cache is `base-kernel-heap`, which does not depend on the kernel.

Not covered: memory locality between NUMA nodes, and reclaiming free blocks from other CPUs.

## Validation

- Run `cargo test -p base-kernel-heap`. The tests cover every size class, the limits, running out of memory, and blocks freed on another CPU. Run them under Miri when unsafe code changes.
- Run `./test.sh`, which boots every example on the allocator.
- Run `cloud/gcp_bench.sh` before and after a change. The benchmark server barely allocates, so its throughput and CPU time per request must not get worse.
- Profile a program that allocates on every CPU, with the `profiler` feature. Few of its samples should be in the heap's lock.
