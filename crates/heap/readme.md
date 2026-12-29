# `base-kernel-heap`

A per-CPU cache of free memory blocks for [`base-kernel`](https://github.com/base-rs/base-kernel).

The kernel has one heap behind one lock. Each CPU keeps the blocks it frees in a cache of its own, and allocates from there first. It takes the heap's lock only to move a batch of blocks.

The crate is `no_std` and does not depend on the kernel, so it builds and tests on any host. The kernel supplies the heap by implementing the `Source` trait.
