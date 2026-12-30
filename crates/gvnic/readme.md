# `base-kernel-gvnic`

The gVNIC driver of [`base-kernel`](https://github.com/base-rs/base-kernel): Google Compute Engine's virtual NIC, configured through its admin queue, with GQI queues and queue page lists (GQI_QPL), as Google's second-generation machines, such as E2 and N2, have them. It is `no_std` with `alloc`, and independent of the kernel, which gives it the device's registers, memory the device reaches, and a pause between polls, so that it builds and tests on any host, against a model of the device: no emulator has gVNIC. The kernel can also configure receive-side scaling (RSS), which decides the queue that receives each connection's packets.

Google publishes no specification of the device; the driver follows Linux's (`drivers/net/ethernet/google/gve`), its structures and its order of operations.
