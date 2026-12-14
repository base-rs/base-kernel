# `base-kernel`

A unikernel for Base's explicit scheduler capabilities: a Rust program built as a bootable image, running `base-scheduler-native`'s executor and timers over a selector supplied by this crate.

By default the image runs on our own kernel, `crates/kernel` (see [Kernel](#kernel)), and `base_kernel::scheduler(options)` returns `NativeScheduler<KernelSelector>`, with one Native worker per CPU. It has no sockets until the network milestones of [the architecture](context/architecture.md).

The proof of concept that preceded it runs on [Hermit](https://github.com/hermit-os/kernel), with the `hermit` feature. There `Scheduler` is `NativeScheduler<HermitSelector>`: one Native worker per CPU, each driving one `HermitDriver`. A driver's turn waits in Hermit's `poll` on the descriptors its waiting operations registered, plus an eventfd for wakeups. Operations make the nonblocking call first and wait for readiness only after `WouldBlock`.

The selector supports TCP and UDP socket opening, binding, listening, connecting, accepting, shutdown, closing and endpoint addresses, the default heap buffer pool, and bound stream and packet readers and writers. Data passes through Hermit's smoltcp socket buffers, so every transfer is copied; zero-copy needs a selector that owns the network device.

It depends on the `portable-native` branch of `base-scheduler` (`../base-scheduler-portable-native`), which builds Native without the readiness selector.

## Requirements

- `rustup`, with:
  - the toolchain from `rust-toolchain.toml` (1.99.0) and Hermit's prebuilt standard library for it, [`rust-std-hermit` 1.99.0](https://github.com/hermit-os/rust-std-hermit/releases/tag/1.99.0) (run its `install.sh`);
  - `nightly-2026-12-01` with `rust-src` and `llvm-tools`, which the `hermit` build script uses to compile the kernel.
- QEMU, and the [Hermit loader](https://github.com/hermit-os/loader/releases) (`hermit-loader-x86_64-multiboot`, v0.5.7 or later).

The kernel is Hermit's main branch at a pinned commit. Released `hermit` crates (0.13.2 and earlier) panic with loaders from v0.5.7, which map RAM with huge pages that those kernels try to remap; use loader v0.5.6 with them.

## Build and run on Hermit

Build with `rustup`'s `cargo` on the `PATH`, so that the kernel's build honors its own toolchain file. Hermit builds select the `hermit` feature (`virtio-net` includes it), and set an empty `RUSTFLAGS`, which replaces `.cargo/config.toml`'s flags for our kernel, since Hermit's loader needs position-independent images; a target directory of their own avoids rebuilding everything when switching:

```bash
export RUSTFLAGS="" CARGO_TARGET_DIR=target/hermit
cargo build --release --examples --no-default-features --features virtio-net
```

`smoke` checks tasks, timers and shutdown:

```bash
qemu-system-x86_64 -accel kvm -cpu host -smp 4 -m 512M \
    -display none -serial stdio \
    -device isa-debug-exit,iobase=0xf4,iosize=0x04 \
    -kernel hermit-loader-x86_64-multiboot \
    -initrd target/hermit/x86_64-unknown-hermit/release/examples/smoke
```

QEMU exits with status 3 when the program succeeds, because of the `isa-debug-exit` device.

`echo` serves TCP port 9975, returning what each connection sends until the peer ends its output. With QEMU's user networking, Hermit acquires 10.0.2.15 by DHCP, and the port is forwarded to the host:

```bash
qemu-system-x86_64 -accel kvm -cpu host -smp 4 -m 1G \
    -display none -serial stdio \
    -netdev user,id=net0,hostfwd=tcp:127.0.0.1:9975-:9975 \
    -device virtio-net-pci,netdev=net0,disable-legacy=on \
    -kernel hermit-loader-x86_64-multiboot \
    -initrd target/hermit/x86_64-unknown-hermit/release/examples/echo
```

A client must read while it writes: echoed data that the client does not read fills the buffers along the path, which stops the server reading, which blocks the client's writes.

## Kernel

`crates/kernel` is the kernel that replaces Hermit; see [the architecture](context/architecture.md). It is compiled into the application for `x86_64-unknown-hermit`, linked as a static executable at 2 MiB, and booted by QEMU directly through PVH. `.cargo/config.toml` holds those settings and boots examples with `crates/kernel/run.sh`:

```bash
BASE_KERNEL_CPUS=4 cargo run --release --example smoke
BASE_KERNEL_PARAMETERS="env=GREETING=hello" cargo run --release -p kernel --example hello -- first second
```

`BASE_KERNEL_CPUS` (default 1) and `BASE_KERNEL_MEMORY` (default `512M`) size the virtual machine. The kernel command line holds kernel parameters, then `--`, then the program's arguments, split at whitespace without quoting. `env=KEY=VALUE` sets an environment variable. `run.sh` exits with the program's status; a CPU exception, including a thread overflowing its stack, reports 70, and an abort or panic 71. The target aborts on panic, so a panic in any thread ends the program.

`./test.sh [--release]` boots each example and checks its status:

- `hello` (`-p kernel`): arguments, environment, allocation, entropy, sleeping and clocks.
- `threads` (`-p kernel`), on 1 to 8 CPUs: placement on every CPU, contended mutexes, channels, condition variables and their timeouts, concurrent sleeps, barriers, thread-locals, 2,000 sequential and 3,200 concurrent thread creations, and a large requested stack.
- `overflow` (`-p kernel`): a thread overflowing its stack faults on its guard page.
- `smoke`: Native's tasks, timers and shutdown, with tasks running on every CPU.

## Benchmark: Hermit against Linux with io_uring

`examples/bench.rs` is one echo and HTTP server, written against the scheduler capabilities, built for both guests: `NativeScheduler<HermitSelector>` on Hermit, and `NativeScheduler<IoUringSelector>` on Linux, where it is `/init` of a minimal initramfs and loads the virtio network driver itself. `bench/run.py` boots each guest with the same QEMU configuration (KVM, 4 vCPUs, virtio-net over a tap device with vhost-net), drives it from the host with base-scheduler's echo client and `oha`, and reports median requests per second and latency percentiles.

Create the tap device once, owned by you (needs the `tun` and `vhost_net` modules of the running kernel):

```bash
sudo ip tuntap add dev bktap0 mode tap user "$USER"
sudo ip addr add 10.77.0.1/24 dev bktap0
sudo ip link set bktap0 up
```

Then, with rustup's `cargo` on the `PATH`:

```bash
python3 -I bench/run.py --loader target/bench/hermit-loader-x86_64-multiboot
```

The Linux guest boots the newest kernel in `/lib/modules` (`--kernel-release` to choose). QEMU runs on host CPUs 0–5 and the load generators on 8–15 (`--guest-cpus`, `--client-cpus`); choose separate physical cores. Results are written to `target/bench/results.json`.

## Conformance

`tests/conformance.rs` runs the `base-scheduler-conformance` socket suites against `HermitSelector`: stream, stream message, stream poll, stream message poll, datagram, datagram poll and packet handles. Hermit aborts on panic, so `conformance.sh` boots one image per case over Hermit's loopback device and reports each result:

```bash
HERMIT_LOADER=path/to/hermit-loader-x86_64-multiboot ./conformance.sh [filter]
```

With [`patches/hermit-tcp-connect-bound-port.patch`](patches/hermit-tcp-connect-bound-port.patch) applied to a checkout of the pinned kernel commit, named by `HERMIT_MANIFEST_DIR`, 25 of the 28 cases pass. The remaining three need capabilities Hermit lacks, which the selector reports as `Unsupported`:

- `datagram::addresses_peek_and_truncation` and `datagram_poll::addresses_peek_and_truncation` send with `dont_route`; Hermit ignores send flags.
- `stream_poll::stack_transfers` peeks; Hermit's `recv` rejects every flag, and its `recvfrom` ignores them, so a datagram peek would consume the datagram.

Without the patch, every stream case fails in its fixture, because Hermit connects from a fresh ephemeral port instead of the port the socket was bound to.

## Hermit issues found

- TCP `connect` ignores a prior `bind` and always uses a new ephemeral port (`src/fd/socket/tcp.rs`); fixed by the patch above.
- Closing a TCP socket blocks the calling thread until the peer has also closed (`Drop for Socket` awaits the close); POSIX `close` returns at once. The selector closes sockets on short-lived threads to compensate.
- Each smoltcp socket keeps one waker per direction, so `poll` calls for the same socket from different threads replace each other's wakers. The selector routes every wait for a descriptor to one driver.
- Binding to port zero binds port zero literally; the selector assigns listener ports from 32768–49151, below Hermit's outgoing range.
- `recv` rejects every flag and `recvfrom` ignores them, so neither supports `MSG_PEEK`, and send flags such as `MSG_DONTROUTE` are ignored.
- `connect` completes the handshake inside the call even on a nonblocking socket, briefly blocking the calling worker.
- The `hermit` build script does not rebuild the kernel when `HERMIT_MANIFEST_DIR` changes, so `conformance.sh` clears the kernel build when it is set.

## Limitations

- Hermit pre-creates one listening smoltcp socket, with 64 KiB receive and send buffers, per backlog slot, and resets connections beyond them.
- `poll` takes milliseconds, so timer waits round up to the next millisecond, and it scans every registered descriptor on each call.
- Packet reads receive into a 64 KiB scratch buffer and copy, to report truncation, and vectored packet writes gather into one buffer. `submit` writes the whole buffer before it returns.
- A forgotten (not dropped) pending operation leaves its readiness registration behind until the selector closes.
- QEMU's user networking limits throughput; measure with a tap device and vhost-net instead.
