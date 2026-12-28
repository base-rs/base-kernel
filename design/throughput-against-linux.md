# Throughput Against Linux

## Requirement

A network server written once against base-scheduler's capabilities, run on base-kernel with Native, must serve **at least twice the requests per second** that the same program serves on Linux on the same machine type, at saturation, for each reference workload.

The Linux reference is the best, per workload, of three guests running the same program on the same Debian image:

- `linux`: Native over io_uring.
- `linux-tokio`: base-scheduler's Tokio adapter over Tokio's multi-threaded runtime, with one worker per CPU.
- `linux-tuned`: Native over io_uring, with Linux's CPU vulnerability mitigations off (`mitigations=off`) and busy polling on (`net.core.busy_poll` and `net.core.busy_read` at 50 µs).

Both kernels' programs are built alike: release profile, fat LTO, one codegen unit, and on aarch64, Large System Extensions atomics and RCpc loads (`+lse,+rcpc`).

Saturation is reached when the server's busy CPUs are at least 95% of its CPUs. When the client limits base-kernel first, base-kernel's capacity, its CPUs divided by its CPU time per request, stands in for its saturated rate. It must be reported as an estimate beside the measured rate, and the multiple claimed must be the measured rate's unless the estimate is stated as such.

The following must also hold, so that the multiple is not bought with other properties:

- **Latency:** p99 latency at or below the Linux reference's on each reference workload, at the rates each serves.
- **Bulk transfer:** 64 KiB echo over 1 and 8 connections serves at least 99% of the Linux reference's requests per second, so that both may sit at the network's limit, where base-kernel's is 0.2% below Linux's today.
- **Other requirements:** no requirement of base-scheduler's design documents is weakened for throughput. In particular, stall rescue (base-scheduler's `design/stall-rescue.md`) and affine selector workers (`design/selector-affinity.md`) keep their contracts.

### Agreed target, not yet met

**Three times the Linux reference's requests per second at saturation**, which on c4a-standard-1 means at most about 0.75 µs of CPU per HTTP request. This is a target, not yet a requirement. When a measurement shows it met, it replaces the twofold floor above.

### Proposed, not agreed

These targets are recorded so that they can be agreed or rejected. Until then, they are not acceptance criteria.

- **Run to completion:** at most 0.5 µs per HTTP request, four to five times the Linux reference. See [run to completion](../context/architecture.md#run-to-completion-proposed).
- **One connection:** 64-byte echo over one connection at most 1.68 µs per request on c4a-standard-4, as it cost before base-scheduler `eeb2f24`, with p50 latency at or below the Linux reference's.
- **Bulk transfer:** 64 KiB echo at most 15 µs per request on c4a-standard-4, through segmentation offload.

## Rationale

Applications choose base-kernel to serve more requests per machine than Linux does. Twice is what base-kernel can serve today, and three times is the goal set when the comparison began:

> if I run the same workload on Linux + base-scheduler (and that's optimized to be aligned with or better than tokio/monoio) and base-kernel + base-scheduler, we can do 2x or 3x the RPS on the same hardware

The Linux reference includes Tokio and a tuned Linux, so that the multiple is measured against the strongest Linux configuration available to the same program, not against one default. On a c4a-standard-1 server in December 2026, Tokio served as Native did on Linux, within 1%, and tuning gained Linux 9–10%. Against the tuned guest, base-kernel served:

- 1.93 times its HTTP requests per second (881,000 against 457,000), at 88% of its CPU;
- 1.56 times its echo, at 72%, with the client limiting both;
- by CPU time per request, 0.99 µs against 2.07 for HTTP and 0.97 against 2.10 for echo, a capacity of 2.1 and 2.2 times.

A profile of both kernels on Axion found about half of Linux's CPU time per request in layers base-kernel does not have:

- crossing into the kernel (system calls, io_uring, the socket layer);
- `sk_buff`s and their memory accounting;
- the network device layer and software interrupts;
- the kernel's thread scheduler.

The rest is work both kernels do: TCP/IP, the driver and the runtime. Further gains have to come from that shared work. The measurements, and where each kernel's time goes, are recorded in [the architecture record](../context/architecture.md), from "Then the comparison with Linux made fair".

The latency guardrail keeps throughput from being bought with queueing. The bulk-transfer guardrail keeps it from being bought with per-byte costs.

## Scope

- **Reference workloads:**
  - `http 64`: HTTP/1.1 "Hello, world!" responses over 64 kept-alive connections, from oha.
  - `echo 64x64`: 64-byte messages echoed over 64 connections, from base-scheduler's echo benchmark client.
- **Guardrail workloads:** `echo 1x64`, `echo 8x65536` and `echo 1x65536`.
- **Machine:** Google Cloud Axion. The server is a c4a-standard-1, where both kernels can saturate, and the client a c4a-standard-8, in one compact placement. A c4a-standard-4 server is the secondary configuration, for CPU per request.
- **Not yet in scope:**
  - x86 machine types, until both kernels are profiled there;
  - Firecracker, Cloud Hypervisor and local QEMU, whose host paths limit both guests;
  - other clouds.

## Validation

- **Run:** `cloud/gcp_bench.sh --machine-type c4a-standard-1 --client-type c4a-standard-8 --placement compact --order "…"`, with an order that interleaves `base-kernel` with the three Linux guests, at least five rounds of each, every guest once in each block of rounds, in a varied order.
- **Report:** each guest's median, with [minimum, maximum], of:
  - requests per second;
  - p50 and p99 latency;
  - busy CPUs;
  - CPU time per request.
- **Saturation:** check the busy CPUs against the 95% threshold before calling a rate saturated.
- **Multiple:** base-kernel's requests per second divided by the best Linux guest's, per workload.
- **Violations:**
  - a multiple below two, with the Linux reference saturated;
  - a p99 above the Linux reference's;
  - bulk-transfer requests per second below 99% of the Linux reference's;
  - a weakened base-scheduler requirement, found by inspecting the change against base-scheduler's design documents.
- **Breakdowns:** profile both kernels with `--profile 1000`. Group the samples into the same categories, scaled to the unprofiled CPU time per request. Profiles explain a result; they do not replace the unprofiled measurement.
- **Comparing two base-kernel revisions:** `--baseline PATH` interleaves them with the same client. A change that costs CPU per request on a reference workload must say so, and why, in its pull request.

## Open questions

- **A stronger client.** An 8-vCPU client delivers about 900,000 requests per second, which limits base-kernel before it saturates. A larger client needs more quota than the project's 12 vCPUs.
- **x86 targets.** Linux's mitigations are heavier there, so the multiple may differ.
- **Tuned Linux.** Its gain is mostly `mitigations=off`, since busy polling does little for io_uring's reads. It does not yet include io_uring's own busy polling (`IORING_REGISTER_NAPI`), kernel-side submission polling or multishot receive, which base-scheduler's io_uring selector and portable readers do not use.
