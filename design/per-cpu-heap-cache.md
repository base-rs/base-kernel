# Per-CPU Heap Cache

## Requirement

Threads on different CPUs must be able to allocate and free common block sizes without waiting for each other.

- **Common sizes** are layouts of up to 64 KiB, by default, that need an alignment of at most 16 bytes. Layouts that need a larger alignment count too, if neither their size nor their alignment is over 4 KiB or the limit. All others bypass the cache: they take the heap's lock each time, with their own size, unrounded.
- **A limit set at boot.** The kernel parameter `heap-cache=SIZE` sets the largest block cached, in bytes or KiB (`4K`, `16K`, `64K`), from 16 bytes up to `128K`, the largest class built in; a size between classes caches those below it. `heap-cache=off` caches nothing. Of several, the last counts. The boot log says what was asked for, and a value that cannot be parsed fails the boot. The limit is fixed once, before the heap holds any block that outlives it, and never changes, so that every block is freed with the size it was allocated with.
- **No lock on the common path.** When a CPU has a free block of the right size, allocating it takes no lock and performs no atomic read-modify-write. The same is true of freeing a block that the CPU has room to keep.
- **One lock per batch.** When a CPU has no block to give, or no room to keep one, it takes the heap's lock once and moves several blocks. It links the blocks it takes, and gathers those it returns, outside the lock.
- **Blocks can be freed on any CPU.** A block stays with the CPU that frees it.
- **Bounded memory.** A CPU keeps at most four batches of each class it caches: about 6.19 MiB at the default limit, 64 KiB, 2.84 MiB at `4K`, 3.75 MiB at `16K` and 9.44 MiB at `128K`. The boot log gives the bound of a limit asked for.
- **Memory comes back.** A CPU about to halt, idle, keeps one batch of each class and returns the rest. If the heap runs out of memory, the CPU that needs some returns its own free blocks, asks every other CPU to return theirs, wakes those that idle, waits for them, and tries again: unless the cache is off, and holds none, or the block is larger than all the heap's memory, which no blocks returned would make room for. A CPU whose idle loop is in a wait when asked, polling, halted or in MWAIT, returns its blocks as the wait ends, before it runs anything, and the asking CPU waits for it for as long as it takes, as a virtual CPU the host has not run for a while, under steal time, may take: an idle CPU's blocks never leave an allocation to fail. Every other CPU returns its blocks at its next allocation or free of a cached class (with `heap-statistics`, at any allocation), pass of its idle loop, or wait it tries to begin; for those the asking CPU waits a few milliseconds at most, as best effort: a running thread that allocates or frees a cached class's block within them answers, and one that does not keeps its CPU's blocks. So an allocation that still fails has had this CPU's blocks returned, and those of every CPU that was in a wait, and of every other that allocated or freed a cached class's block, passed through its idle loop or tried to begin a wait within the few milliseconds; not those of a CPU whose thread did none of these, which can fail the allocation; and blocks in use stay in use. The request word each CPU has is changed only by read-modify-writes, each seeing the last, so that a CPU that asks knows whether the other is in a wait, and one in a wait sees the request as it ends; see `base-kernel-thread`'s `idle`.
- **Built in by default.** The cache is the `heap-cache` feature, a default one, which every platform's feature has. An image built without it is the heap as it was: every allocation takes the lock. It ignores `heap-cache=`, and says so for any value but `off`.
- **Counted on request.** An image built with `heap-statistics` counts, for each CPU and class, the allocations, the cache's hits and misses, the batches taken and returned and the bytes lost to rounding up to the class; for each CPU, the most bytes its cache held at once; and the allocations that bypassed the cache, by size. It prints the table, summed over the CPUs, as it exits and in the profiler's report, with a suggestion. It starts from the smallest power of two, from 512 bytes, whose blocks hold 99% of the allocations within the classes, and suggests it only if the change is worth it: a smaller limit if it would take the heap's lock more often by under 1% of the allocations, and a larger one if it would take it less often by 1% of them or more, for the memory it holds. Otherwise it says the current limit suits them. Each counter is written only by its own CPU, as a plain load and store. An image without the feature has none of this.

## Rationale

Every CPU shares one heap behind one spin lock. A program that allocates on several CPUs at once spends much of its time waiting for that lock.

Elijah McPherson, who proposed the cache in [#113](https://github.com/base-rs/base-kernel/pull/113), found it so in an RPC proxy at full load on four Axion CPUs: 15,845 of a profile's 19,482 samples were in the heap's spin lock or its callees. On `c4a-standard-4`, at 250,000 calls/s over 256 connections, with up to 16 calls in flight per connection and 64 bytes each way, the proxy used 3.74 [3.67, 3.80] µs of CPU a call without his cache and 3.16 [3.14, 3.18] with it, medians [min, max] of four interleaved runs per build, both builds with the same exclusive network shards and park fix on `a765876`.

`examples/bench.rs` measures it: `GET /work?allocations=N` parses the request into owned strings, decodes `N` fields of mostly small, sometimes large sizes, builds a JSON body, and hands the request to a task that frees it, often on another CPU. On a Ryzen 9 9950X3D under KVM, over 32 connections, against main at 1344391, in rounds of each build interleaved in a varied order, 20 at no allocations and 10 otherwise (median [min, max]):

| CPUs | Allocations a request | Load | Requests/s without the cache | With it | CPU µs a request without the cache | With it |
| --- | --- | --- | --- | --- | --- | --- |
| 4 | 0 | unpaced | 438,192 [306,829, 646,861] | 495,549 [298,416, 655,326] | 4.98 [3.44, 6.17] | 4.53 [3.35, 5.99] |
| 4 | 0 | 250,000/s | 249,907 | 249,897 | 6.05 [5.53, 6.91] | 5.89 [5.42, 14.88] |
| 1 | 0 | unpaced | 239,037 [228,502, 248,199] | 241,344 [51,870, 256,794] | 3.06 [2.85, 3.26] | 2.98 [2.39, 11.61] |
| 1 | 0 | 125,000/s | 124,944 | 124,941 | 4.01 [3.67, 4.31] | 4.01 [3.49, 5.00] |
| 4 | 16 | unpaced | 171,979 [116,703, 176,294] | 301,735 [215,555, 328,807] | 21.89 [20.86, 26.14] | 11.89 [10.38, 13.81] |
| 4 | 16 | 80,000/s | 79,962 | 79,971 | 17.18 [16.53, 17.90] | 12.83 [11.73, 16.11] |
| 1 | 16 | unpaced | 90,324 [87,412, 92,132] | 93,436 [93,101, 96,508] | 10.93 [10.72, 11.30] | 10.57 [10.23, 10.60] |
| 1 | 16 | 45,000/s | 44,978 | 44,983 | 11.24 [10.92, 11.31] | 10.85 [10.56, 10.91] |
| 4 | 64 | unpaced | 76,720 [73,411, 78,152] | 173,382 [79,807, 205,773] | 47.81 [43.79, 53.80] | 22.10 [18.70, 36.54] |
| 4 | 64 | 35,000/s | 34,981 | 34,988 | 34.41 [32.42, 39.83] | 21.27 [20.17, 30.12] |
| 1 | 64 | unpaced | 50,290 [24,584, 51,969] | 52,415 [19,934, 54,299] | 19.61 [19.09, 37.33] | 18.90 [18.26, 45.33] |
| 1 | 64 | 25,000/s | 24,985 | 24,990 | 22.40 [19.32, 37.38] | 19.54 [19.06, 43.91] |

Paired round by round, the cache's CPU time a request against main's was 44.8% less at 4 CPUs and 16 allocations unpaced, 23.9% less at 80,000/s, 53.6% and 37.4% less at 64, in every round. On 1 CPU, where nothing contends for the lock, it was 3.3–4.6% less at 16 allocations, in every round, and 3.2% and 6.2% less at 64, in 8 of 10. With no allocations there was no measurable difference: the paired medians were 0.6–3.4% lower with the cache, at 4 CPUs and 1, unpaced and paced, with the cache costing more in 5 to 7 rounds of 20. Every unpaced median with the cache was at or above main's lowest round; the cache's own lowest round was below main's lowest at 1 CPU with no allocations (51,870 against 228,502), at 4 CPUs with none (298,416 against 306,829), and at 1 CPU with 64 (19,934 against 24,584), the first and the last of them stalled rounds. Rounds stalled, a paced one reaching under 98% of its rate or a median latency over 10 ms, an unpaced one under half its build's median rate, in both builds: 7 of main's 160 and 11 of the cache's, 6 and 8 paced, 1 and 3 unpaced, too few to tell whether the cache makes them likelier; they occur on main too.

On Axion, in us-central1-b, from a c4a-standard-8 client to a c4a-standard-4 server, the cache at its 64 KiB default, at 7975d49, whose `crates/` match 3d645e8's, only `examples/bench.rs`, the docs and `.contributors.toml` differing, against main at 1344391, in 10 rounds interleaved in the order B K B K K B K B B K, 5 of each build, every round reaching its offered rate, medians [min, max] of CPU µs a request: echo of 64 bytes over 64 connections at 200,000/s, 1.65 [1.63, 1.67] against 1.83 [1.75, 1.87], 9.6% less; HTTP over 64 connections at 200,000/s, 1.53 [1.50, 1.54] against 1.63 [1.59, 1.67], 5.8% less; and over 256 at 300,000/s, 1.48 [1.46, 1.50] against 1.58 [1.54, 1.61], 6.1% less. Every round with the cache was below every round of main's, in all three. No unpaced run was made on Axion at 64 KiB; locally, on a Ryzen 9 9950X3D under KVM at 4 CPUs, the cache at d5d34ca, whose bench image is unchanged since, against main at 6babbdd, in 10 rounds of each build interleaved in a varied order, each round begun with the host's 1-minute load average below 4 (2.8 to 3.97), median [min, max]: echo of 64 bytes over 64 connections at 200,000/s took 7.855 [7.733, 12.318] µs of CPU a request against main's 7.863 [7.737, 12.163], HTTP over 64 connections at 200,000/s 4.516 [3.960, 6.595] against 4.230 [3.335, 22.141], and over 256 at 300,000/s 3.005 [2.564, 4.278] against 2.963 [2.598, 6.306], their paired medians +0.2%, +4.7% and −0.6%, the cache lower in 5, 4 and 5 rounds of 10, which shows no difference at this load and CPU count, where the heap's lock is little contended; unpaced, HTTP over 64 connections ran at 827,030 [674,975, 874,192] requests a second against 814,545 [728,954, 862,532], a paired median of +0.8%, meeting the unpaced rule, its median above main's lowest round, though one round of its was below it. Main's last round stalled in each paced test, and the cache's in echo; without that round, the cache's medians differ from main's by −0.4% (7.824 against 7.854 µs), +3.5% (4.370 against 4.223) and +1.0% (2.977 against 2.948), and unpaced by +1.3% (832,711 against 822,257 requests a second). The reclaim's wait, at 4df7a96, was measured the same way, in 10 further rounds, each booting main at 6babbdd, the cache at d5d34ca, without the wait, and 4df7a96, in a varied order, each round begun at a load average of 2.66 to 3.66, median [min, max]: echo took 7.837 [7.584, 8.371] µs of CPU a request at 4df7a96, against 7.812 [7.718, 8.602] at d5d34ca and 7.788 [7.593, 8.069] on main; HTTP over 64 connections 4.633 [4.198, 5.725], against 4.562 [4.024, 4.959] and 4.460 [4.030, 7.245]; and over 256, 2.866 [2.573, 3.513], against 3.008 [2.582, 4.220] and 3.001 [2.605, 3.463]. Paired by round, 4df7a96 against d5d34ca, which isolates the wait's compare-and-swap and swap around each idle wait, was +0.2%, +3.4% and −5.8%, lower in 5, 4 and 7 rounds of 10, and against main +1.8%, +4.0% and −1.8%, lower in 3, 3 and 5; d5d34ca against main was +0.3%, +2.1% and −2.1% in the same rounds. Unpaced, HTTP over 64 connections ran at 835,647 [670,720, 866,030] requests a second at 4df7a96, 817,149 [647,533, 864,239] at d5d34ca and 833,384 [746,093, 862,380] on main, paired medians −0.7% against main and +1.6% against d5d34ca, meeting the unpaced rule, 4df7a96's median above main's lowest round, though one of its rounds was below it. Only d5d34ca's echo in one round stalled. These show no cost of the wait, nor of the cache, at this load on 4 CPUs, within differences of a few percent either way from round to round. These were measured before the benchmark's `/work` handler moved into a boxed future of its own (`working`): until then each HTTP connection's future held the handler's state, 688 bytes against main's 656 on aarch64, and its poll the handler's code, 8,992 bytes against 4,368, so the HTTP figures include that larger connection future; the future is now main's size again, and its poll 4,184 bytes.

The allocator itself is too small a part for that: in profiles of main on Axion, at a765876, whose heap is 1344391's, it was 0.28–0.53% of the busy samples, its inlined callers included. Where the blocks land is the likely cause, inferred from x86 and not yet measured on Axion: in a trace of every allocation under echo and HTTP load, 324 of main's 1,478 long-lived blocks shared a 64-byte line with a live block allocated on another CPU, against 1 of 1,490 with the cache, most often a task block whose last line held another connection's send-queue chunk header, which the heap had fitted beside it.

In the profiles of the first measurement, of #113's cache against main at eac9f61, unpaced and paced at 4 CPUs, the image without the cache spent 36–59% of its busy samples waiting for or taking the heap's lock at 16 and 64 allocations, and 43–68% in the allocator; with the cache, under 1% in the lock and 7–12% in the allocator, the cache included. Profiles of this cache, before its rebase, against main at eac9f61 with no allocations, at 4 CPUs and 1, found the allocator in at most 0.3% of either image's busy samples, 16 ns a request, and the idle loop's trimming in none.

These were measured at the cache's first default limit, 16 KiB, which holds 99.9% of the handler's allocations. The default is now 64 KiB, at most 6.19 MiB a CPU: at 16 KiB, the only allocations of the benchmark's ordinary echo and HTTP servers that bypassed the cache were each connection's 64 KiB read buffer, one a connection, and a few of 24 to 32 KiB; a server that allocates such buffers more often would take the lock for each. `heap-statistics` shows whether a program would gain from another limit, and `heap-cache=` sets it without a rebuild.

An image built with `heap-statistics` and `profiler`, at the default limit and 4 CPUs, gave this table after a round of `GET /work?allocations=16` and one of `allocations=64`, unpaced over 32 connections, in one boot. Its counts are the boot's; the rounding column is the bytes lost to rounding up over all those allocations, not memory held:

```text
heap: cache of blocks up to 64 KiB, at most 6.19 MiB per CPU; the most one of 4 CPUs held, 3.07 MiB
heap:      block  allocations         hits     misses   refills  releases   returned   bypassed    rounding
heap:       16 B     30039534     30015451      24083     24083     12650    1541033          0  205.34 MiB
heap:       32 B     27314839     27283930      30909     30909     15855    1977895          0  203.01 MiB
heap:       48 B     20864177     20838886      25291     25291     13005    1618341          0  126.55 MiB
heap:       64 B     18038551     18013042      25509     25509     13155    1632299          0  126.74 MiB
heap:       80 B      1195913      1194218       1695      1695      1125     108236          0    8.54 MiB
heap:       96 B      4405732      4404052       1680      1680      1140     107280          0    8.49 MiB
heap:      112 B      1194529      1192848       1681      1681      1074     107346          0    8.49 MiB
heap:      128 B      1192294      1190618       1676      1676      1104     107023          0     8.6 MiB
heap:      160 B      5626430      5622995       3435      3435      2074     219569          0  103.06 MiB
heap:      192 B      8842543      8836381       6162      6162      3470     394140          0   35.41 MiB
heap:      224 B      2423543      2420088       3455      3455      2044     220911          0   35.79 MiB
heap:      256 B      2405037      2401643       3394      3394      2001     216987          0   35.67 MiB
heap:      320 B      4817068      4810206       6862      6862      3778     438912          0  144.68 MiB
heap:      384 B     11225100     11215770       9330      9330      5056     596864          0  145.51 MiB
heap:      448 B      4793642      4786819       6823      6823      3761     436452          0  144.41 MiB
heap:      512 B      4825655      4818794       6861      6861      3780     438865          0  145.11 MiB
heap:      640 B       602430       601383       1047      1047       708      53232          0   36.36 MiB
heap:      768 B      1789382      1788090       1292      1292       807      54092          0   36.51 MiB
heap:      896 B       595358       593870       1488      1488       934      53423          0   35.82 MiB
heap:      1 KiB       601405       599659       1746      1746      1088      55748          0   36.11 MiB
heap:   1.25 KiB      1200902      1196554       4348      4348      2377     108608          0  146.68 MiB
heap:    1.5 KiB      2391786      2379464      12322     12322      6401     258683          0  146.72 MiB
heap:   1.75 KiB      1219075      1212914       6161      6161      3292     110826          0  147.98 MiB
heap:      2 KiB      1217763      1210790       6973      6973      3675     111505          0  148.55 MiB
heap:    2.5 KiB      2411429      2392805      18624     18624      9534     223443          0  590.72 MiB
heap:      3 KiB      2436323      2413688      22635     22635     11535     226306          0  593.09 MiB
heap:    3.5 KiB      2428773      2403398      25375     25375     12914     228339          0  594.15 MiB
heap:      4 KiB      2698367      2669055      29312     29312     14997     234459          0   591.9 MiB
heap:      5 KiB       285769       281309       4460      4460      2321      26740          0  140.09 MiB
heap:      6 KiB       279859       274688       5171      5171      2685      25835          0  135.44 MiB
heap:      7 KiB       281962       275268       6694      6694      3444      26760          0   137.7 MiB
heap:      8 KiB       279869       273268       6601      6601      3404      26390          0  135.82 MiB
heap:     10 KiB       555840       537347      18493     18493      9381      55467          0  542.32 MiB
heap:     12 KiB       568594       536655      31939     31939     16156      63870          0  556.22 MiB
heap:     14 KiB       560269       528809      31460     31460     15924      62912          0  546.99 MiB
heap:     16 KiB       558296       527229      31067     31067     15703      62126          0  546.93 MiB
heap:     20 KiB            1            0          1         1         0          0          0       1 KiB
heap:     32 KiB           17            7         10        10         0          0          0         0 B
heap:     40 KiB            3            1          2         2         1          1          0   11.04 KiB
heap:     48 KiB            4            2          2         2         0          0          0         0 B
heap:     64 KiB          141           83         58        58        57        104          0         0 B
heap:     80 KiB            6            0          0         0         0          0          6         0 B
heap:      512 B           20           18          2         2         0          0          0    2.13 KiB aligned
heap:      1 KiB            1            0          1         1         0          0          0       384 B aligned
heap:      4 KiB           15           10          5         5         0          0          0   11.44 KiB aligned
heap:     larger           94                                                                94
heap: about 648745 acquisitions of the lock: each batch taken or returned, and each bypassing allocation and its release
heap: 99.9% of allocations fit in blocks of up to 16 KiB; caching up to 16 KiB (heap-cache=16K) would hold at most 3.75 MiB per CPU rather than 6.19 MiB, for about 332 more lock acquisitions
```

For this workload, whose only allocations above 16 KiB are one 64 KiB buffer per connection, it suggests 16 KiB, which a program with steady connections could take; the default stays at 64 KiB for programs that open connections often or move larger buffers. How often the lock is taken varies from boot to boot with where blocks are freed: in 10 boots with a round of 64 allocations, five at each limit, it was taken for 0.09% to 0.77% of the allocations at 16 KiB, and 0.28% to 0.65% at 64 KiB.

A CPU's cache needs no synchronization, because nothing else on its CPU uses it at the same time: threads stay on their CPU and run with interrupts masked until they block, the idle loop runs them only between its own uses of the cache, and no interrupt or exception handler may allocate or free. That rule covers the profiler too, whose interrupt threads take: on x86_64 a non-maskable interrupt, and on aarch64, in an image built with `profiler`, an interrupt above the priority mask, so that threads there run with interrupts unmasked, behind the mask. A debug build stops with a message if a handler enters the cache while it is in use. If the kernel gains preemptible threads, as the [architecture](../context/architecture.md) plans, they must not be preempted while they use the cache.

## Scope

All allocations through the kernel's allocator, by the kernel and by programs. Before a CPU has its per-CPU data, it allocates from the heap directly, with the class's size for a cached layout, so that the block can later be freed into a cache. The cache is `base-kernel-heap`, which does not depend on the kernel.

Not covered: memory locality between NUMA nodes, and tuning each class separately.

## Validation

- Run `cargo test -p base-kernel-heap`. The tests cover every size class, the limits and their memory bounds, against figures summed by hand, the kernel parameter's place on the command line and its values, reallocation, running out of memory, blocks freed on another CPU, trimming, and the counts and suggestion of `heap-statistics`. Run them under Miri when unsafe code changes.
- Run `./test.sh`, which boots every example on the allocator, and, on x86_64 and aarch64 (`heap_cache_check`), checks that a `heap-cache=` that cannot be parsed fails the boot, saying why, that images with `heap-cache=off` and with `heap-statistics` run, and that a CPU that finds the heap exhausted takes the blocks another, idle, CPU's cache holds (the `heap` example), asking again until it does, as the other CPU may not yet be in a wait when first asked, when the wait for it is a few milliseconds only, which an emulated CPU on a busy host may outlast; a lost wake of a CPU in a wait hangs the kernel's own wait, into `test.sh`'s timeout.
- Run `base-kernel-thread`'s Loom models with `RUSTFLAGS="--cfg loom"`, among them an idle CPU's request (`idle::loom`): a halting or polling CPU in a wait answers before it runs a thread; two CPUs asking one each have their answer, by number; and two asking each other finish. Each fails with any of the request word's acquiring or releasing orders weakened, and the models kept to fail, a wait that ends without taking the request and askers that wait for the mark to clear, do. The asking CPU parks between looks there, where the kernel's spins, as Loom may never run the answering thread beside a spinning one within its bound on preemptions.
- Build and test without the cache (`--no-default-features` and a platform without `heap-cache`) and with `heap-statistics`, as CI does.
- Run `bench/run.py --allocations 0 16 64 --image NAME=PATH` against an image without the change, at 4 CPUs and 1, unpaced and at an offered rate. With no allocations, throughput and CPU time per request must not get worse.
- Profile the same benchmark with the `profiler` feature. Few of its samples should be in the heap's lock.
- Run `cloud/gcp_bench.sh --baseline PATH`, `PATH` a checkout of `main`, with as many `baseline` rounds in `--order` as `base-kernel` has, interleaved with them, as in [Throughput Against Linux](throughput-against-linux.md#validation). Its echo and HTTP servers barely allocate, so their CPU time per request at equal offered load and their throughput unpaced must not get worse.
