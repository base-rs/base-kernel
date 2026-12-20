# `base-kernel-ena`

The ENA driver of [`base-kernel`](https://github.com/base-rs/base-kernel): the Elastic Network Adapter of Amazon EC2's Nitro instances, configured through its admin queue, with a queue pair for each CPU as far as the device allows, its transmit queues in the device's own memory (low-latency queues, LLQ) where it offers them, as newer generations require, or in host memory. It is `no_std` with `alloc`, and independent of the kernel, which gives it the device's registers, its memory, memory the device reaches, and a pause between polls, so that it builds and tests on any host, against a model of the device: no emulator has ENA.

It follows Linux's driver (`drivers/net/ethernet/amazon/ena`) and Amazon's (`amzn-drivers`), their structures and their order of operations.
