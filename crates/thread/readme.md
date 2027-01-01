# `base-kernel-thread`

The protocols by which [`base-kernel`](https://github.com/base-rs/base-kernel)'s threads block and are woken: a thread's park and unpark, a futex wait's giving back of the unpark it may have taken, and the idle states by which giving a CPU work, or asking its idle loop for something, knows whether to interrupt it. Event loops, each with a thread of its own, work together through two more: the signals that wake a loop, and the exchange by which all of them give up what they own, such as a device's queue pairs, and get it replaced. They are `no_std`, and independent of the kernel, which uses them on its own atomic words, inlined, so that they build and test on any host.

[Loom](https://github.com/tokio-rs/loom) checks them, every interleaving of a few threads within a bound on preemptions:

```bash
RUSTFLAGS="--cfg loom" cargo test --release --package base-kernel-thread --lib loom::
```
