# `base-kernel-net`

The network protocols of [`base-kernel`](https://github.com/base-rs/base-kernel). They are `no_std` with `alloc`, and independent of the kernel and its devices, so they build and test on any host: a `Stack` takes received frames and the time, writes the frames to transmit through a `FrameSink`, and says when its timers next need it.

So far they cover Ethernet, ARP with a neighbor table, IPv4 without fragmentation, ICMP echo and port unreachable, UDP sockets, connected or not, over an Ethernet interface and loopback.
