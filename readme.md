# `base-kernel`

A unikernel for Base's explicit scheduler capabilities: a Rust program built as a bootable image, running `base-scheduler-native`'s executor and timers over a selector supplied by this crate, on our own kernel.

The workspace is released as four crates at one shared version, once base-scheduler releases the selector split it depends on (crates.io rejects its current Git dependency):

- `base-kernel`: the selector and `scheduler()`, which applications use.
- `base-kernel-system` (`crates/system`): the `no_std` kernel, compiled into the application.
- `base-kernel-net` (`crates/net`): the network protocols, independent of the kernel and tested on the host.
- `base-kernel-heap` (`crates/heap`): a per-CPU cache of free memory blocks in front of the kernel's heap, tested on the host.

`base_kernel::scheduler(options)` returns `NativeScheduler<KernelSelector>`, with one Native worker per CPU, each driving one `KernelDriver`. It supports UDP and TCP over IPv4 and IPv6, through the scheduler's packet and stream handles, over loopback and a multiqueue virtio-net device, with the network divided into a shard per CPU, each with its own queue pair, and configured by DHCP unless given an address. It resolves names through a resolver chosen at compile time: `base_kernel::scheduler_with_resolver(options, resolver)` takes any `NameResolver`, or a tuple of them tried in turn; the default, `Literals`, takes IP literals, the absent name and `localhost`, and finds no other names; `(Literals, Dns::default())` looks the rest up by DNS, with the servers given at boot, leased by DHCP or advertised by routers, and caches the answers. With `address_configured`, only the families the interface has an address of are kept, IPv4's or a global IPv6 one, besides loopback and unspecified addresses: so, before DHCP has leased an address, IPv4's are left out. The [architecture](context/architecture.md) records the milestones and what comes next. A proof of concept on the [Hermit](https://github.com/hermit-os/kernel) kernel preceded it; [its findings](context/hermit.md) motivated the architecture.

It depends on the [`main` branch of `base-scheduler`](https://github.com/base-rs/base-scheduler), which builds Native without the readiness selector, until a release does.

## Requirements

- `rustup`, with the toolchain from `rust-toolchain.toml` (1.99.0) and Hermit's prebuilt standard library for it, [`rust-std-hermit` 1.99.0](https://github.com/hermit-os/rust-std-hermit/releases/tag/1.99.0) (run its `install.sh`). Images build for its target, `x86_64-unknown-hermit`, whose standard library calls the `sys_*` functions our kernel defines.
- QEMU with KVM.
- For aarch64 images, optionally: `rust-std-hermit`'s `aarch64-unknown-hermit` library (`rust-std-1.99.0-aarch64-unknown-hermit.tar.gz`, its `install.sh`) and `qemu-system-aarch64`, which emulates aarch64 on another host. aarch64 images run on CPUs with the Large System Extensions' atomics and RCpc load-acquire, as Neoverse N1 and later have (Graviton 2 on, Ampere Altra, Axion), and QEMU's emulated Neoverse N2; on a CPU without them, booted directly, the kernel stops before it writes anything, and the UEFI loader refuses it, saying why.

Run Cargo from `rustup` (`~/.cargo/bin` on the `PATH`), so that `rust-toolchain.toml` applies.

## Build and run

`base-kernel-system` is the kernel; see [the architecture](context/architecture.md). It is compiled into the application for `x86_64-unknown-hermit`, linked as a static executable at 2 MiB, and booted by QEMU directly through PVH. `.cargo/config.toml` holds those settings, and `cargo boot`, its alias for `cargo run --target x86_64-unknown-hermit`, boots an example with `crates/system/run.sh`; other Cargo commands build for the host, where the kernel compiles to nothing:

```bash
BASE_KERNEL_CPUS=4 cargo boot --release --example smoke
BASE_KERNEL_PARAMETERS="env=GREETING=hello" cargo boot --release -p base-kernel-system --example hello -- first second
```

`BASE_KERNEL_CPUS` (default 1) and `BASE_KERNEL_MEMORY` (default `512M`) size the virtual machine, and `BASE_KERNEL_TAP` attaches a virtio-net device on a tap device, with vhost-net, or, without it, `BASE_KERNEL_USER_NETWORK` one on QEMU's user-mode network, with its value's options (such as `hostfwd=tcp:127.0.0.1:17007-:7`). The kernel command line holds kernel parameters, then `--`, then the program's arguments, split at whitespace without quoting. `env=KEY=VALUE` sets an environment variable. `ip=ADDRESS/PREFIX` sets the IPv4 address, and `gateway=ADDRESS` the router for destinations off the network; without `ip=`, or with `ip=dhcp`, a DHCP server configures them, and boot waits up to 10 s for it; `ip=off` leaves IPv4 unconfigured. `ipv6=ADDRESS/LENGTH` sets an IPv6 address beside the link-local one, and `gateway6=ADDRESS` its router; without `ipv6=`, or with `ipv6=slaac`, routers' advertisements configure IPv6; `ipv6=off` leaves it unconfigured. `dns=ADDRESS[,ADDRESS...]` names DNS servers, of either family, to ask before those DHCP or routers name. `offload=off` has the network device complete no checksums and cut no TCP segments, the kernel doing both. `interrupt-intervals=RECEIVE,TRANSMIT` spaces its interrupts, of its receive and transmit queues, at least so many microseconds apart, up to 8190 each, where its driver can, gVNIC's DQO queues, in 2 µs units: by default 20 and 50, as Linux's driver spaces them; `interrupt-intervals=0,0` has them come at once. The boot log's gVNIC line says what it used. An image built for one platform alone has only what it needs, with `--no-default-features --features platform-qemu`, `platform-firecracker`, `platform-cloud-hypervisor` or `platform-gce` (see `crates/system/Cargo.toml` for the capabilities each takes); one booted on another platform's machine says what it lacks. A platform's profile has IPv4; an IPv6-only image for one platform lists its capabilities instead, such as `--no-default-features --features timer-tsc-deadline,pci-ecam,virtio-modern`; one without `virtio-modern` or `virtio-legacy`, which bring the virtio-net driver, or another network driver, has loopback alone, and names the network device it found, with the feature that would drive it. An image built without the default `ipv4` feature (`--no-default-features --features all-platforms`) has IPv6 alone: IPv4 is then off, and its sockets and addresses are refused. A family turned off is off on the device: its frames are dropped, and nothing is sent to its addresses, though loopback keeps it. Of a repeated parameter, the last counts. A value that cannot be parsed leaves the network device unused, saying why. `placement=work-stealing` or `placement=exclusive` chooses Native's task placement in place of the program's (`NativeExecutorOptions::placement`, work stealing by default) as `base_kernel::scheduler` creates the scheduler: whether idle workers take busy ones' tasks, or every task stays on the worker it is queued on; of several, the last counts, the boot log saying which it chose, and a value that is neither fails the scheduler's creation, even before one that would override it. `BASE_KERNEL_VMM=cloud-hypervisor` boots the same image in Cloud Hypervisor instead (its binary `BASE_KERNEL_CLOUD_HYPERVISOR`, or `cloud-hypervisor` on the `PATH`), with `BASE_KERNEL_TAP` but no user-mode network; there the power button does nothing, since its ACPI is hardware-reduced, and Ctrl-C at a terminal reaches the program as `SIGINT`, since Cloud Hypervisor puts the terminal in raw mode. `BASE_KERNEL_BOOT=uefi` boots it in QEMU as the clouds will, through UEFI firmware (OVMF, found where distributions install it, or `BASE_KERNEL_OVMF_CODE` and `BASE_KERNEL_OVMF_VARS`) from a disk image that base-kernel's loader starts it from. `cargo run -p base-kernel-image -- --loader LOADER --kernel IMAGE [--command-line LINE] [--size MIB] --output DISK` makes such a disk image, as small as holds its files unless given a size, a GPT disk whose EFI system partition holds the loader (`cargo build -p base-kernel-boot --target x86_64-unknown-uefi`, or `aarch64-unknown-uefi`, whose loader goes where aarch64's firmware looks, and which takes the image flattened, as `run.sh` flattens it), the image and its kernel parameters and arguments. `BASE_KERNEL_VMM=firecracker` boots it in Firecracker (`BASE_KERNEL_FIRECRACKER`, or `firecracker`), with its devices on PCI and a virtio-net device of one queue pair, so `BASE_KERNEL_TAP` must name a tap device of one queue; it has no power button, and stops when the kernel resets the machine. Images build for aarch64 too, with `cargo run --target aarch64-unknown-hermit` (default features: the x86_64 capabilities do nothing there): `run.sh` flattens the image to a Linux arm64 Image and boots it in QEMU's `virt` machine, with a GICv3, emulated on a host that is not aarch64, and under KVM on one that is. Threads, timers, every CPU, the network, with `BASE_KERNEL_TAP` or `BASE_KERNEL_USER_NETWORK` as on x86_64, Ctrl-C on the console, and the conformance suites run there. With `BASE_KERNEL_BOOT=uefi` it boots as GCP's Axion machines do, through UEFI firmware (AAVMF, found where distributions install it, or `BASE_KERNEL_AAVMF_CODE` and `BASE_KERNEL_AAVMF_VARS`) and the loader built for `aarch64-unknown-uefi`, the machine described by ACPI's tables rather than a device tree, its wall clock the firmware's, which the loader reads. Firecracker and Cloud Hypervisor on an aarch64 host are still to come. The kernel prints `base-kernel: exit status N` as the program exits, which is how `run.sh` reports the status where there is no debug exit device. `run.sh` exits with the program's status; a CPU exception, including a thread overflowing its stack, reports 70, an abort or panic 71, and a failure of the virtual machine monitor 125. The power button (`system_powerdown` through the monitor that `BASE_KERNEL_MONITOR` names) raises `SIGTERM`, and Ctrl-C on the serial console `SIGINT`, which programs receive through base-scheduler's `Signals`; a signal no subscription takes stops the machine with status 0. An exit powers the machine off through ACPI after reporting its status to QEMU's debug exit device, which `BASE_KERNEL_DEBUG_EXIT=0` leaves out. The target aborts on panic, so a panic in any thread ends the program.

`./test.sh [--release]` runs the protocol tests on the host (`cargo test -p base-kernel-net`), then boots each example and checks its status:

- `hello` (`-p base-kernel-system`): arguments, environment, allocation, entropy, sleeping and clocks.
- `threads` (`-p base-kernel-system`), on 1 to 8 CPUs: placement on every CPU, contended mutexes, channels, condition variables and their timeouts, concurrent sleeps, barriers, thread-locals, 2,000 sequential and 3,200 concurrent thread creations, and a large requested stack.
- `overflow` (`-p base-kernel-system`): a thread overflowing its stack faults on its guard page.
- `smoke`: Native's tasks, timers and shutdown, with tasks running on every CPU.
- The `base-scheduler-conformance` datagram, stream, address resolution and signals suites, and the selector's own cases (119 cases: the 111 generated suite cases, with the stream helpers Native and the readiness selector run, resolution through a table resolver plugged into the selector, and signals raised by `base_kernel::raise`, plus the selector's own 8: closing ends pending reads; abandoned reads leave no wakers behind; TCP options move with sockets to their shards and to the connections a listener accepts; under exclusive placement, a task waiting on one of the selector's timers stays on its worker, though the others turn after the timer is due while that worker is held, and a root future's timer fires though a held worker's is overdue), on 2 and 4 CPUs, through `./conformance.sh [--release] [FILTER]`, which boots each case on its own, since the target aborts on panic.
- `network`, on 1 and 4 CPUs, when the `bktap0` tap device exists (see [Benchmark](#benchmark) to create it): the image answers ARP and 700 pings, small and full-size, and ignores fragmented ones, which it cannot reassemble, echoes 1,000 UDP datagrams of up to 1,472 bytes intact (`bench/udp_echo.py`), and echoes TCP intact: 500 exchanges of up to 9,000 bytes, 64 connections, and 64 MiB in bulk (`bench/tcp_echo.py`).
- `network` through a lossy path to Linux, where user namespaces, tap devices and netem allow it: in a user and network namespace (`unshare -rn bench/lossy.sh`), which needs no privileges, on a tap device of its own whose frames to the guest are delayed by 5 ms and 1% lost, and 1% of those from it, the image echoes 16 MiB over TCP intact (`bench/bulk_echo.py`).
- On Google Compute Engine itself, with `gcloud` signed in and a project and zone set: `cloud/gcp.sh` uploads a disk image of `network`, boots an e2-micro of it (the E2 machines it has run on have neither an MCFG, nor a modern virtio-net, nor the TSC-deadline timer, which the kernel does without), which, with its disk, GCP's free tier covers in us-central1, us-east1 and us-west1, though not its external IPv4 address beyond an hour a month, at about $0.005 an hour, and pings it and echoes UDP and TCP through it from here, then deletes what it made; `--dry-run` prints the commands alone. Its instances delete themselves after 30 minutes, and `--sweep` deletes what a failed run left. Each run keeps its instance's serial output, the firmware's and the kernel's, fetched before the instance is deleted, or else as it was when the program answered, in the target directory's `cloud/gcp/INSTANCE.serial.log` (`target/`, unless CARGO_TARGET_DIR moves it).
- Over IPv6 on Google Compute Engine too, with `cloud/gcp.sh --ipv6`, which puts the instance on a dual-stack subnet of the run's own, where GCE's DHCPv6 leases it an address, and checks it over both families, from a host that reaches the internet over IPv6.
- On gVNIC, Google Compute Engine's own NIC, with `cloud/gcp.sh --gvnic`, which marks the image as supporting it and gives the instance one instead of virtio-net: the `gvnic` feature, which `platform-gce` has, drives it (see `crates/gvnic`), with DQO's queues, as C3 and later machines have them alone (`--machine-type c3-standard-4 --any-machine`), or GQI's, as E2 and N2 machines have them. `--pings COUNT` pings each family COUNT times before the echoes. `cloud/gcp_bench.sh` measures our kernel against Linux on GCE, from a client in the same zone (see `context/architecture.md`).
- `network` as Google Compute Engine boots it, through UEFI from a disk image, where OVMF and tc's filters allow it (`unshare -rn bench/gce.sh`): on a tap device as a GCP network presents one, whose MTU of 1460 is enforced, with a DHCP server that leases a /32 address beyond its router, the MTU, and the metadata server as DNS server (`bench/dhcp_server.py`), and, for IPv6, router advertisements that say addresses come from DHCPv6 and a DHCPv6 server that leases a /128 for 40 seconds and fails the first renewal (`bench/dhcpv6_server.py`), the image takes both leases as given, keeps its IPv6 address through renewals, idles while waiting, answers pings of the full MTU, and echoes UDP and 64 MiB of TCP within it, over each family.
- `network` on QEMU's user-mode network, without an address: the image leases one by DHCP, with its router and DNS server, before the program starts, and echoes a megabyte over TCP through a forwarded port.
- `stop`, which waits for a signal and exits with its number: the power button gives it `SIGTERM` and Ctrl-C `SIGINT`; `network`, which handles neither, stops with status 0 when the button is pressed; and `hello`, without the debug exit device, powers the machine off when it exits.
- `udp_send`, on 1 and 4 CPUs, with the tap device: a thread outside the scheduler's workers sends a burst of 2,000 datagrams, more than the transmit queue holds, all of which must reach the host (`bench/udp_receive.py`), and a datagram to an absent host, which the stack must give up on after its ARP retries. The host's `net.core.rmem_max` must allow the receiver about 4 MiB of buffer.

To answer pings and echo UDP and TCP by hand:

```bash
BASE_KERNEL_TAP=bktap0 BASE_KERNEL_PARAMETERS="ip=10.77.0.2/24" cargo boot --release --example network -- 60
ping 10.77.0.2
python3 -I bench/udp_echo.py 10.77.0.2
python3 -I bench/tcp_echo.py 10.77.0.2
```

## Benchmark

`examples/bench.rs` is one echo and HTTP server, written against the scheduler capabilities. On Linux it runs as `NativeScheduler<IoUringSelector>`, as `/init` of a minimal initramfs that loads the virtio network driver itself; on our kernel, as `NativeScheduler<KernelSelector>`. `bench/run.py` boots each guest with the same QEMU configuration (KVM, 4 vCPUs, multiqueue virtio-net over a tap device with vhost-net, a queue pair per vCPU), drives it from the host with base-scheduler's echo client and `oha`, and reports median requests per second and latency percentiles. The Linux results measured alongside the Hermit proof of concept are in [its record](context/hermit.md#measurements).

Create the tap device once, multiqueue and owned by you (needs the `tun` and `vhost_net` modules of the running kernel). A tap device created without `multi_queue`, as earlier versions of this readme did, must be deleted (`sudo ip link delete bktap0`) and created again: guests open it with a queue pair per CPU.

```bash
sudo ip tuntap add dev bktap0 mode tap user "$USER" multi_queue
sudo ip addr add 10.77.0.1/24 dev bktap0
sudo ip link set bktap0 up
```

For `udp_send`'s burst, let receivers buffer more than the default:

```bash
sudo sysctl -w net.core.rmem_max=4194304
```

Then, with a [base-scheduler](https://github.com/base-rs/base-scheduler) checkout beside this one (or `--scheduler PATH`), which builds the echo client:

```bash
python3 -I bench/run.py
```

The Linux guest boots the newest kernel in `/lib/modules` (`--kernel-release` to choose). QEMU runs on host CPUs 0–5 and the load generators on 8–15 (`--guest-cpus`, `--client-cpus`); choose separate physical cores. Results are written to `target/bench/results.json`.

## Contributing

Please open an issue or pull request on [GitHub](https://github.com/base-rs/base-kernel).

### Agent Context

Run `cargo bake agent:context:install` to install shared context and skills. Use `cargo bake agent:context:list` and `cargo bake agent:context:show` to discover relevant guides, follow `agents.md`, and apply skills under `.agents/skills/`. The installer preserves repository-owned `agents.md`; it does not create or regenerate that file.
