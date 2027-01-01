# `base-kernel-net`

The network protocols of [`base-kernel`](https://github.com/base-rs/base-kernel). They are `no_std` with `alloc`, and independent of the kernel and its devices, so they build and test on any host: a `Stack` takes received frames and the time, writes the frames to transmit through a `FrameSink`, and says when its timers next need it.

So far they cover Ethernet, ARP with a neighbor table, IPv4 without fragmentation, ICMP echo and port unreachable, UDP sockets, connected or not, over an Ethernet interface and loopback.

[Kani](https://model-checking.github.io/kani/) proves what `tcp::FlowKey` says of itself, for every key, every pair of addresses and every port: that it hashes as receive-side scaling does, so that a device with the key agrees with the stack; that it gives the 128 buckets to the shards in turn; and that any 128 local ports that start at a multiple of 128 reach every bucket, so that each shard has a port to reach any peer from. With Kani 0.69.0 installed (`cargo install --locked kani-verifier --version 0.69.0`, then `cargo kani setup`), run the proofs from this directory:

```bash
cargo kani
```
