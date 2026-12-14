# `base-kernel-net`

The network protocols of [`base-kernel`](https://github.com/base-rs/base-kernel). They are `no_std`, and independent of the kernel and its devices, so they build and test on any host: an interface takes a received frame and a buffer for its answer, and returns the answer's length.

So far they cover Ethernet, ARP, IPv4 and ICMP echo: enough for an interface to answer ARP and ping.
