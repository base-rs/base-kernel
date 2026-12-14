# The Hermit Proof of Concept

Before our kernel, `base-kernel` ran Native's executor and timers on the [Hermit](https://github.com/hermit-os/kernel) kernel, through `HermitSelector`: one readiness driver per Native worker, waiting in Hermit's `poll` on the descriptors its pending operations registered. That code was removed after commit `89185e5`, where it remains (`src/hermit_selector/`, `conformance.sh`, `tests/conformance.rs`, `patches/`, and the Hermit guest of `bench/run.py`). This note keeps what it established, which motivated [the architecture](architecture.md).

## Measurements

`bench/run.py` booted the same echo and HTTP servers (`examples/bench.rs`) in Hermit, as `NativeScheduler<HermitSelector>`, and in a minimal Linux guest, as `NativeScheduler<IoUringSelector>`, with the same QEMU configuration: KVM, virtio-net over a tap device with vhost-net, measured from the host by base-scheduler's echo client and `oha`. Host kernel 7.3.8, Hermit main at `21f7b0e` with loader v0.5.8, December 2026:

Medians of 3 runs; 4 vCPUs, 5 s each.

| Workload | Connections | Guest | Requests/s | p50 µs | p99 µs |
| --- | --- | --- | --- | --- | --- |
| echo 64 B | 1 | linux | 37,602 | 26 | 36 |
| echo 64 B | 1 | hermit | 25,266 | 38 | 61 |
| echo 4096 B | 1 | linux | 27,736 | 35 | 53 |
| echo 4096 B | 1 | hermit | 26,151 | 35 | 68 |
| echo 64 B | 32 | linux | 377,215 | 86 | 123 |
| echo 64 B | 32 | hermit | 9,967 | 2,327 | 11,067 |
| echo 4096 B | 32 | linux | 186,074 | 170 | 252 |
| echo 4096 B | 32 | hermit | 6,808 | 4,243 | 13,607 |
| HTTP hello | 1 | linux | 35,184 | 28 | 38 |
| HTTP hello | 1 | hermit | 23,584 | 38 | 61 |
| HTTP hello | 32 | linux | 305,804 | 102 | 145 |
| HTTP hello | 32 | hermit | 12,324 | 1,876 | 9,000 |

With one connection Hermit reached 0.67–0.94 of Linux's throughput; with 32 it fell to 1/25–1/38.

## Conformance

The `base-scheduler-conformance` socket suites ran against `HermitSelector`, one boot per case, since Hermit aborts on panic. With the connect fix below, 25 of 28 cases passed. The remaining three needed capabilities Hermit lacks:

- `datagram::addresses_peek_and_truncation` and `datagram_poll::addresses_peek_and_truncation` send with `dont_route`; Hermit ignores send flags.
- `stream_poll::stack_transfers` peeks; Hermit's `recv` rejects every flag, and its `recvfrom` ignores them, so a datagram peek would consume the datagram.

## Hermit issues found

- TCP `connect` ignores a prior `bind` and always uses a new ephemeral port (`src/fd/socket/tcp.rs`); fixed by `patches/hermit-tcp-connect-bound-port.patch`, and upstream by the pull request below.
- Closing a TCP socket blocks the calling thread until the peer has also closed (`Drop for Socket` awaits the close); POSIX `close` returns at once. The selector closes sockets on short-lived threads to compensate.
- Each smoltcp socket keeps one waker per direction, so `poll` calls for the same socket from different threads replace each other's wakers. The selector routes every wait for a descriptor to one driver.
- Binding to port zero binds port zero literally; the selector assigns listener ports from 32768–49151, below Hermit's outgoing range.
- `recv` rejects every flag and `recvfrom` ignores them, so neither supports `MSG_PEEK`, and send flags such as `MSG_DONTROUTE` are ignored.
- `connect` completes the handshake inside the call even on a nonblocking socket, briefly blocking the calling worker.
- The `hermit` build script does not rebuild the kernel when `HERMIT_MANIFEST_DIR` changes, so `conformance.sh` clears the kernel build when it is set.
- Creating threads on several CPUs at once page-faults in `TaskStacks::new` (`hermit_memset`): page-table updates are not synchronized. With one CPU, 5 of 5 runs passed; with four, 4 of 8 failed. Not yet reported upstream.

The connect fix was submitted upstream as [hermit-os/kernel#2888](https://github.com/hermit-os/kernel/pull/2888), "fix(tcp): connect from the bound address and port".

## Limitations of the selector

- Hermit pre-creates one listening smoltcp socket, with 64 KiB receive and send buffers, per backlog slot, and resets connections beyond them.
- `poll` takes milliseconds, so timer waits round up to the next millisecond, and it scans every registered descriptor on each call.
- Packet reads receive into a 64 KiB scratch buffer and copy, to report truncation, and vectored packet writes gather into one buffer. `submit` writes the whole buffer before it returns.
- A forgotten (not dropped) pending operation leaves its readiness registration behind until the selector closes.
- QEMU's user networking limits throughput; measure with a tap device and vhost-net instead.
