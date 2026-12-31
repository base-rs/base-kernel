# `base-kernel-heap`

A per-CPU cache of free memory blocks for [`base-kernel`](https://github.com/base-rs/base-kernel).

The kernel has one heap behind one lock. Each CPU keeps the blocks it frees in a cache of its own, and allocates from there first. It takes the heap's lock only to move a batch of blocks. A limit, the kernel parameter `heap-cache=`, which the crate finds on the command line and parses, says which size classes are cached, up to 128 KiB, and so how much memory a CPU keeps; the crate also counts what a cache does, and suggests a limit from the counts.

The crate is `no_std` and does not depend on the kernel, so it builds and tests on any host. The kernel supplies the heap by implementing the `Source` trait.
