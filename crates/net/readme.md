# `base-kernel-net`

The network protocols of [`base-kernel`](https://github.com/base-rs/base-kernel): Ethernet, ARP and the neighbor table, IPv4, ICMP echo, and UDP with its socket table. They are `no_std` with `alloc`, and independent of the kernel and its devices: a stack takes received frames and the time, writes frames to transmit through a sink, and says when its timers next need it, so it builds and tests on any host.
