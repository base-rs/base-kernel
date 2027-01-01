# `base-kernel-heap`

A per-CPU cache of free memory blocks for [`base-kernel`](https://github.com/base-rs/base-kernel).

The kernel has one heap behind one lock. Each CPU keeps the blocks it frees in a cache of its own, and allocates from there first. It takes the heap's lock only to move a batch of blocks. A limit, the kernel parameter `heap-cache=`, which the crate finds on the command line and parses, says which size classes are cached, up to 128 KiB, and so how much memory a CPU keeps; the crate also counts what a cache does, and suggests a limit from the counts.

The crate is `no_std` and does not depend on the kernel, so it builds and tests on any host. The kernel supplies the heap by implementing the `Source` trait.

[Kani](https://model-checking.github.io/kani/) proves that a layout has a size class exactly when it is neither too large, too aligned nor of no size, that the class is in range and fits it, and that every class's layout is valid and its own, as the cache's unchecked indexing and the heap's freeing by layout rely on; and, for a cache of the classes of 128 KiB and 10 KiB, that allocating and freeing hand out and give back each block once, with the cases of `release` that `src/kani.rs` lists for them and for the class of 16 bytes, whose list of 256 blocks goes back in two rounds. With Kani 0.69.0 installed (`cargo install --locked kani-verifier --version 0.69.0`, then `cargo kani setup`), run them from this directory, where Kani reads its flags from `Cargo.toml`:

```bash
cargo kani
```
