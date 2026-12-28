# Throughput Against Linux

## Requirement

The benchmark server, `examples/bench.rs`, is written once against base-scheduler's capabilities. On base-kernel with Native, it must serve **at least twice the requests per second** that the same program serves on Linux, on the same machine type, at the same base-scheduler revision, for each reference workload, at the number of connections given below.

The goal is **three times**. It is agreed as a target, not yet a requirement. It becomes the requirement only through a deliberate edit of this document, once a measurement shows it met.

Both multiples are of requests per second, at 64 connections, with two exceptions, and the condition for the second:

- **More connections decide where the comparison is made.** If base-kernel's median requests per second at 256 connections is above its highest round at 64, the 64 connections were a limit, and the multiple is taken at 256, for both kernels. Otherwise it is taken at 64.
- **When the client is the limit,** the multiple is instead the ratio of CPU time per request: the Linux reference's divided by base-kernel's, from the same run and at the same number of connections, as both kernels' CPU time per request is measured alike.
- **The client is shown to be the limit** only by its own busy CPUs: at the number of connections the multiple is taken at, over base-kernel's rounds of the workload whose client sample did not fail, the median of the client's busy CPUs is at least 95% of its CPUs, and base-kernel is below saturation. A server is saturated when the median of its busy CPUs over the rounds is at least 95% of its CPUs; only base-kernel's is tested, over the same rounds. A rate that stays flat with more connections does not show the client to be the limit, as a limit of the network's, or one within base-kernel, would leave it flat too. If every round's client sample failed, the client is not shown to be the limit.

A change assessed by CPU time per request must also not lower base-kernel's measured rate: it fails if its median requests per second at the workload, at the number of connections the multiple is taken at, is below the main branch's lowest round there, measured in the same run with `--baseline`.

The client's CPUs are sampled from 1 s into each measurement to 1 s before its end, so that its starting and summing up, which leave CPUs idle, do not dilute them. They count as busy all but its idle and I/O-waiting time, its stolen time among them, which is not recorded. A result whose client sample failed says `"client_sampled": false`, and the table says `failed`.

The Linux reference need not be saturated: its measured requests per second, or its CPU time per request, is taken as it is. A Linux guest may read under 95% busy though nothing else visibly limits it, as `linux-tuned`'s HTTP rounds did, at 94%; why is not known.

CPU time per request is reported beside every multiple. In the configuration measured, about 0.7 µs per HTTP request on base-kernel would correspond to three times today's Linux reference, but that figure is a guide, not the target.

Which Linux configuration is the reference, and which guardrails go with the requirement, are not yet agreed. They are listed under [decisions needed](#decisions-needed), each with a proposal. While the requirement is unmet, a review of a change reports it as violated, noting whether the shortfall predates the change.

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

base-kernel's CPUs were 72–88% busy, so something else limited it: probably the client, which delivers about 900,000 HTTP requests and 740,000 echoes a second, or the 64 connections themselves. With 64 closed-loop connections, each request waits about 70 µs for HTTP and 87 µs for echo, against base-kernel's ping of 20 µs (p99 24) in the same run, and which side that time is spent on is not known. By CPU time per request (0.99 µs against 2.07 for HTTP, and 0.97 against 2.10 for echo), the ratio is 2.1 and 2.2 times.

So the twofold requirement is unmet today, at 1.93 and 1.56 times, and a review reports it as violated. That run could not show the client to be the limit, as the harness recorded neither the client's busy CPUs nor more connections then. It records the client's busy CPUs at every measurement now, and runs 256 connections beside 64, so that the next comparison decides.

## Scope

- **Reference workloads:**
  - `http 64`: HTTP/1.1 "Hello, world!" responses over 64 kept-alive connections, from oha.
  - `echo 64x64`: 64-byte messages echoed over 64 connections, from base-scheduler's echo benchmark client.
- **Measured beside them:** `http 256` and `echo 256x64`, the same over 256 connections. They show whether 64 connections were a limit, and carry the multiple in place of the two above only when more connections raise base-kernel's rate, as under [requirement](#requirement).
- **Machine:** Google Cloud Axion. The server is a c4a-standard-1, where Linux comes close to saturating, and the client is a c4a-standard-8, in one compact placement. It is the only configuration measured in which Linux does; whether the requirement applies to others is decision 5.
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

   That is five rounds of each guest, each guest once in every block of four, with 10-second measurements (the default `--seconds`). Use base-scheduler's checkout at the revision base-kernel's `Cargo.lock` names, since it builds the echo client. To assess a change by CPU time per request, add `--baseline PATH`, a checkout of the main branch, and as many `baseline` rounds to `--order` as `base-kernel` has, interleaved with them.
2. **Report**, for each guest and workload, the median, with [minimum, maximum], of:
   - requests per second;
   - p50 and p99 latency;
   - the server's busy CPUs;
   - CPU time per request;
   - the client's busy CPUs.

   These come from the run's `NAME.json`, which also records how many CPUs the client has; `cargo bake cloud:benchmark:medians PATH`, with `PATH` relative to the project root, gives these medians and ranges for every guest and measurement of the run, `--test` and `--case` choosing some, and `:: output:json` as data. The client's busy CPUs leave out the rounds whose client sample failed, whose `client_busy_cpus` is `null` there. The reference workloads also run at 256 connections (`http 256`, `echo 256x64`), as under [scope](#scope).
3. **Multiple:** divide base-kernel's median requests per second by the Linux reference's, per workload. If the client is shown to be the limit, as under [requirement](#requirement), divide the reference's median CPU time per request by base-kernel's instead, at the same number of connections, and say so. Take both at 256 connections where those raise base-kernel's rate, and say that too. Report both ratios, both kernels' busy CPUs and the client's, so that a reader can see which side limited the run.
4. **Violation:** a multiple below two, by whichever of the two ratios the requirement applies; or, for a change assessed by CPU time per request, base-kernel's median requests per second below the main branch's lowest round, at the number of connections the multiple is taken at.
5. **Explaining a result:** profile both kernels with `--profile 1000`, and group the samples into the same categories, scaled to the unprofiled CPU time per request. Profiles explain a result; they do not replace the unprofiled measurement.

## Decisions needed

Each item is a proposal by the author, recorded so that it can be agreed, changed or rejected. None of them is a requirement until it is decided.

1. **The Linux reference.** *Proposal:* the best of the three guests, per workload, by whichever ratio applies: the most requests per second, or, where the client limits base-kernel, the least CPU time per request. That leaves open whether `mitigations=off` belongs in a fair reference, and whether io_uring's own busy polling (`IORING_REGISTER_NAPI`), kernel-side submission polling and multishot receive should be added first. base-scheduler's io_uring selector does not use any of these yet.
2. **Latency.** *Proposal:* p99 at or below the reference's. With 64 closed-loop connections, latency follows throughput, so a fixed-offered-rate measurement, as base-scheduler's `design/worker-progress.md` describes, would be needed to catch throughput bought with queueing. A noise tolerance and the workloads covered, including `echo 1x64`, also need deciding.
3. **Bulk transfer.** *Proposal:* 64 KiB echo over 1 and 8 connections at no less than 99% of the reference's requests per second, both being at the network's limit. base-kernel is 0.2% below Linux over 8 connections today, and about 15% above it over one.
4. **Stall rescue.** *Proposal:* the benchmark runs Native with stall rescue on, `KernelWorker` stays affine and offers the monitor's host, and the `rescue` example passes on 2 and 4 CPUs. A c4a-standard-1 cannot exercise rescue itself.
5. **Other machine types.** *Proposal:* the requirement applies on c4a-standard-1 only, until other types are measured at saturation, x86 included. On a c4a-standard-4, the client limits both kernels, at about 1.2 times.
6. **Further targets.** *Proposed:*
   - 0.5 µs per HTTP request on c4a-standard-1, about four times the reference, by running requests to completion. That would need base-scheduler's worker-progress requirement revised; see [run to completion](../context/architecture.md#run-to-completion-proposed).
   - 64-byte echo over one connection at most 1.68 µs per request on a c4a-standard-4, as it cost before base-scheduler `eeb2f24`.
   - 64 KiB echo over 8 connections at most 15 µs per request on a c4a-standard-4, through segmentation offload.
