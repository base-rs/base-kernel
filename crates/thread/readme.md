# `base-kernel-thread`

The protocols by which [`base-kernel`](https://github.com/base-rs/base-kernel)'s threads block and are woken: a thread's park and unpark, a futex wait's giving back of the unpark it may have taken, and the idle states by which giving a CPU work knows whether to interrupt it. They are `no_std`, and independent of the kernel, which uses them on its own atomic words, inlined, so that they build and test on any host.

[Loom](https://github.com/tokio-rs/loom) checks them, every interleaving of a few threads within a bound on preemptions:

```bash
RUSTFLAGS="--cfg loom" LOOM_MAX_PREEMPTIONS=6 cargo test --release --package base-kernel-thread --test loom
```
