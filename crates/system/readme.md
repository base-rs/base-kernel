# `base-kernel-system`

The `no_std` kernel of [`base-kernel`](https://github.com/base-rs/base-kernel): boot through PVH, memory, threads on every CPU, time, PCI and virtio devices, and network shards. It is compiled into the application for `x86_64-unknown-hermit`, whose prebuilt standard library calls the `sys_*` functions it defines, and builds nothing for other targets.

Applications use it through `base-kernel`, which supplies the scheduler. See the [`base-kernel` readme](https://github.com/base-rs/base-kernel#readme) for building and booting images, and [the architecture](https://github.com/base-rs/base-kernel/blob/main/context/architecture.md) for its design.

A program that brings its own event loops can use the network directly instead, with a shard for each thread (`network::exclusive`). `examples/exclusive.rs` is such a program. Boot it with `cargo boot -p base-kernel-system --example exclusive`, or run it as a proxy on a temporary tap device with `unshare -rn bench/exclusive.sh`.
