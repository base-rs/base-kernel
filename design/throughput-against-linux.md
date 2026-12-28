# Throughput Against Linux

## Requirement

The benchmark server, `examples/bench.rs`, is written once against base-scheduler's capabilities. On base-kernel with Native, it must serve **at least twice the requests per second** that the same program serves on Linux, on the same machine type, at the same base-scheduler revision, for each reference workload.

The goal is **three times**. It is agreed as a target, not yet a requirement. It becomes the requirement only through a deliberate edit of this document, once a measurement shows it met.

Both multiples are of requests per second. CPU time per request is reported beside them. In the configuration measured, about 0.7 µs per HTTP request on base-kernel would correspond to three times today's Linux reference, but that figure is a guide, not the target.

How the multiple is measured, which Linux configuration is the reference, and which guardrails go with it are not yet agreed. They are listed under [decisions needed](#decisions-needed), each with a proposal. Until they are decided, measured requests per second decide, by the method under [validation](#validation), and estimates are for information only. While the requirement is unmet, a review of a change reports it as violated, noting whether the shortfall predates the change.

## Rationale

Applications choose base-kernel to serve more requests per machine than Linux does. The goal was set when the comparison began:

> if I run the same workload on Linux + base-scheduler (and that's optimized to be aligned with or better than tokio/monoio) and base-kernel + base-scheduler, we can do 2x or 3x the RPS on the same hardware

A profile of both kernels on Axion found about half of Linux's CPU time per request in layers base-kernel does not have:

- crossing into the kernel (system calls, io_uring, the socket layer);
- `sk_buff`s and their memory accounting;
- the network device layer and software interrupts;
- the kernel's thread scheduler.

The rest is work both kernels do: TCP/IP, the driver and the runtime. Further gains have to come from that shared work; [run to completion](../context/architecture.md#run-to-completion-proposed) lists the candidates. The measurements are recorded in [the architecture record](../context/architecture.md), from "Then the comparison with Linux made fair".

### Where it stands

In December 2026, on a c4a-standard-1 server driven from a c4a-standard-8 client, the strongest Linux guest was `linux-tuned` (defined under [scope](#scope)). Against it, base-kernel served:

- **HTTP 64:** 881,000 requests per second against 457,000, a measured 1.93 times. base-kernel's CPUs were 88% busy and Linux's 94%.
- **Echo 64x64:** 739,000 against 473,000, a measured 1.56 times. base-kernel was 72% busy and Linux 99%.

base-kernel did not saturate. The client probably limited it first: it delivers about 900,000 HTTP requests and 740,000 echoes a second. By CPU time per request (0.99 µs against 2.07 for HTTP, and 0.97 against 2.10 for echo), base-kernel could serve 2.1 and 2.2 times as many.

So the twofold requirement is not met today on measured rates, which decide until the first decision below is made.

## Scope

- **Reference workloads:**
  - `http 64`: HTTP/1.1 "Hello, world!" responses over 64 kept-alive connections, from oha.
  - `echo 64x64`: 64-byte messages echoed over 64 connections, from base-scheduler's echo benchmark client.
- **Machine:** Google Cloud Axion. The server is a c4a-standard-1, where Linux comes close to saturating, and the client is a c4a-standard-8, in one compact placement. It is the one configuration measured where Linux comes close to saturating; whether the requirement applies to others is decision 7.
- **Linux guests**, the same program on the same Debian 13 image:
  - `linux`: Native over io_uring.
  - `linux-tokio`: base-scheduler's Tokio adapter over Tokio's multi-threaded runtime, with one worker per CPU.
  - `linux-tuned`: Native over io_uring, with `mitigations=off` and busy polling on (`net.core.busy_poll` and `net.core.busy_read` at 50 µs).
- **Builds:** both kernels' programs are built alike: release profile, fat LTO, one codegen unit, and on aarch64, the Large System Extensions' atomics and RCpc loads (`+lse,+rcpc`).
- **Not yet in scope:**
  - x86 machine types, until both kernels are measured at saturation and profiled there;
  - Firecracker, Cloud Hypervisor and local QEMU, whose host paths limit both guests;
  - other clouds.

## Validation

1. **Run** the comparison:

   ```sh
   cloud/gcp_bench.sh --machine-type c4a-standard-1 --client-type c4a-standard-8 --placement compact \
       --order "base-kernel linux linux-tuned linux-tokio linux-tokio linux-tuned base-kernel linux linux linux-tokio linux-tuned base-kernel linux-tuned base-kernel linux-tokio linux base-kernel linux-tokio linux linux-tuned"
   ```

   That is five rounds of each guest, each guest once in every block of four, with 10-second measurements (the default `--seconds`). Use base-scheduler's checkout at the revision base-kernel's `Cargo.lock` names, since it builds the echo client.
2. **Report**, for each guest and workload, the median, with [minimum, maximum], of:
   - requests per second;
   - p50 and p99 latency;
   - busy CPUs;
   - CPU time per request.

   These come from the run's `NAME.json`.
3. **Multiple:** divide base-kernel's median requests per second by the Linux reference's, per workload. Also report the ratio of CPU time per request, and both kernels' busy CPUs, so that a reader can see which side limited the run.
4. **Violation:** a multiple of measured rates below two.
5. **Explaining a result:** profile both kernels with `--profile 1000`, and group the samples into the same categories, scaled to the unprofiled CPU time per request. Profiles explain a result; they do not replace the unprofiled measurement.

## Decisions needed

Each item is a proposal by the author, recorded so that it can be agreed, changed or rejected. None of them is a requirement until it is decided.

1. **When the client limits base-kernel.** An 8-vCPU client delivers about 900,000 requests per second, below base-kernel's capacity on 1 vCPU.
   - *Proposal:* when base-kernel is below saturation and the client is shown to be the limit, compare CPU time per request instead of requests per second, on both sides alike. Showing the client is the limit means recording the client's CPU, or the rate staying flat with more connections. Alongside that, base-kernel's measured requests per second must not fall against the main branch beyond the noise.
   - *Alternative:* count only measured rates, so that the twofold requirement is unmet until a stronger client, which needs more than the project's 12-vCPU quota.
2. **Saturation.** *Proposal:* a server is saturated at 95% busy CPUs. `linux-tuned`'s HTTP rounds measured 94%, so the threshold, or what applies when the reference is just under it, needs deciding.
3. **The Linux reference.** *Proposal:* the best of the three guests, per workload. That leaves open whether `mitigations=off` belongs in a fair reference, and whether io_uring's own busy polling (`IORING_REGISTER_NAPI`), kernel-side submission polling and multishot receive should be added first. base-scheduler's io_uring selector does not use any of these yet.
4. **Latency.** *Proposal:* p99 at or below the reference's. With 64 closed-loop connections, latency follows throughput, so a fixed-offered-rate measurement, as base-scheduler's `design/worker-progress.md` describes, would be needed to catch throughput bought with queueing. A noise tolerance and the workloads covered, including `echo 1x64`, also need deciding.
5. **Bulk transfer.** *Proposal:* 64 KiB echo over 1 and 8 connections at no less than 99% of the reference's requests per second, both being at the network's limit. base-kernel is 0.2% below Linux over 8 connections today, and about 15% above it over one.
6. **Stall rescue.** *Proposal:* the benchmark runs Native with stall rescue on, `KernelWorker` stays affine and offers the monitor's host, and the `rescue` example passes on 2 and 4 CPUs. A c4a-standard-1 cannot exercise rescue itself.
7. **Other machine types.** *Proposal:* the requirement applies on c4a-standard-1 only, until other types are measured at saturation, x86 included. On a c4a-standard-4, the client limits both kernels, at about 1.2 times.
8. **Further targets.** *Proposed:*
   - 0.5 µs per HTTP request on c4a-standard-1, about four times the reference, by running requests to completion. That would need base-scheduler's worker-progress requirement revised; see [run to completion](../context/architecture.md#run-to-completion-proposed).
   - 64-byte echo over one connection at most 1.68 µs per request on a c4a-standard-4, as it cost before base-scheduler `eeb2f24`.
   - 64 KiB echo over 8 connections at most 15 µs per request on a c4a-standard-4, through segmentation offload.
