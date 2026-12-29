# Throughput Against Linux

## Requirement

The benchmark server, `examples/bench.rs`, is written once against base-scheduler's capabilities. On base-kernel with Native, it must spend **at most half the CPU time per request** that the same program spends on Linux, on the same machine type, at the same base-scheduler revision, **at equal load**: at the same number of connections, offered the same rate. It must do so for each reference workload, at every number of connections at which Linux is saturated.

The goal is **a third**, three times as many requests for the same CPU time. It is agreed as a target, not yet a requirement. It becomes the requirement only through a deliberate edit of this document, once a measurement shows it met.

- **Numbers of connections:** each reference workload is measured at every power of two from 1 to 1,024 connections, the same for both kernels at each.
- **Linux is saturated** at a number of connections when the Linux reference's median busy CPUs, measured unpaced, are at least 90% of the server's. The reference there is the Linux guest serving the most requests per second, unpaced. On one vCPU, Linux shows at most about 95% busy however many connections it serves, and its busy CPUs jump from about 72% to 94% as its rate stops rising, so 90% falls in that gap.
- **The offered rate** at each such number of connections is 90% of the unpaced median requests per second of the Linux guest serving the least there, from an earlier sweep on the same machine type. Every guest can then serve it below its limit. Each guest is offered that rate over the same connections: oha's rate limit for HTTP, and the echo client's paced sends for echo. The echo client measures latency from each request's scheduled send; oha, from when its rate limiter releases the request, which leaves out the limiter's own lateness, about a millisecond, so the two are not alike.
- **oha's rate is split** over several processes, as one cannot offer a high rate: its single rate-limiting task sleeps until each request's release and falls behind, and as its corrected latency starts at the task's late wake, the lag shows only as a lower rate achieved. At an offered rate, HTTP is offered by K processes, K being the least of 4, the rate over 100,000 rounded up, and the connections, with 3 made 4, or 2 where the connections or the client's CPUs are fewer than 4. Each is pinned to an even block of its own of the client's CPUs, with as many worker threads, and offers its share of the connections and of the rate; all start together. Their rates are summed, of successes alone, as oha's own rate counts its errors as requests, and so are their errors; a measurement with more errors than connections fails, as a request cut short at the end is one a connection at most. Their latencies are the worst process's, each percentile the highest any process had, so a paced HTTP tail is the worst of K processes' and not comparable with those of earlier runs, which used one. It is fair across guests at a number of connections, as K depends only on the rate, the connections and the client's CPUs, the same for every guest there. Unpaced HTTP is a single oha process.
- **A guest keeps up** with the offered rate when its median requests per second over its rounds is at least 99% of it. Only guests that keep up are compared, as the others did not serve the same load. Each paced round records the share of the offered rate it achieved; its requests in flight, by Little's law its rate achieved times its median latency; and, for HTTP, its oha processes and the least share any of them achieved of its own rate. **The client fell behind** in a round when it achieved less than 98% of the offered rate, while the server's busy CPUs were below 90% of its CPUs and fewer than half the connections had a request in flight, so that most connections sat idle waiting for the client to send. For HTTP, the requests in flight may exceed the connections, as oha's corrected latency includes a released request's wait for a free connection. The last condition tells a slow client from a server limited by each connection's latency: there, every connection is busy and the server need not be, as with every Linux guest at 32 connections in December 2026, which achieved 95% of the offered rate at 81–87% busy. When base-kernel falls behind at a number of connections, and a majority of its rounds there say the client fell behind, the shortfall is reported as the client's, but the requirement is still not shown to hold there.
- **The multiple** at a number of connections is the least median CPU time per request of the Linux guests that kept up, divided by base-kernel's. The requirement holds when the least of the multiples, over the numbers of connections at which Linux is saturated, is at least two.

CPU time is the server's busy time, by its own idle accounting, read over HTTP before and after each measurement and divided by the requests it served: base-kernel counts its idle loop's polling as idle, as Linux counts its own idle loop; `linux-tuned`'s busy polling in its system calls counts as busy, as Linux reports it.

The **unpaced multiple of requests per second** is reported beside the requirement at every number of connections, with the Linux reference's: base-kernel's median divided by the reference's. So is its geometric mean over the numbers of connections at which Linux is saturated, unless the client is shown to be the limit there. Then CPU time per request is compared instead, against the Linux guest spending the least. **The client is shown to be the limit** only by its own busy CPUs: over base-kernel's rounds whose client sample did not fail, the median of the client's busy CPUs is at least 95% of its CPUs, and base-kernel's server is below 95% of its own. These are reported, not required: they show how base-kernel's capacity compares where the load is not equal.

A change must also not lower base-kernel's unpaced rate: it fails if its median requests per second, at any number of connections at which Linux is saturated, is below the main branch's lowest round there, measured in the same run with `--baseline`.

The client's CPUs are sampled from 1 s into each measurement to 1 s before its end, so that its starting and summing up, which leave CPUs idle, do not dilute them. They count as busy all but its idle and I/O-waiting time, its stolen time among them, which is not recorded. A result whose client sample failed says `"client_sampled": false`, and the table says `failed`.

Which Linux configuration is the reference, and which guardrails go with the requirement, are not yet agreed. They are listed under [decisions needed](#decisions-needed), each with a proposal. While the requirement is unmet, a review of a change reports it as violated, noting whether the shortfall predates the change.

## Rationale

Applications choose base-kernel to serve more requests per machine than Linux does. The goal was set when the comparison began:

> if I run the same workload on Linux + base-scheduler (and that's optimized to be aligned with or better than tokio/monoio) and base-kernel + base-scheduler, we can do 2x or 3x the RPS on the same hardware

Comparing at equal load and equal concurrency matters because, unpaced, each connection sends its next request when the last reply arrives: a faster server serves more requests per second over the same connections, and so carries more load, measured at a different point than Linux's. Below its saturation, its rate is then about the number of connections divided by its latency, so that the multiple of rates measures latency rather than capacity. At an offered rate, both kernels do the same work over the same connections, and their CPU time per request says how much more traffic the same machine would carry.

A profile of both kernels on Axion found about half of Linux's CPU time per request in layers base-kernel does not have:

- crossing into the kernel (system calls, io_uring, the socket layer);
- `sk_buff`s and their memory accounting;
- the network device layer and software interrupts;
- the kernel's thread scheduler.

The rest is work both kernels do: TCP/IP, the driver and the runtime. Further gains have to come from that shared work; [run to completion](../context/architecture.md#run-to-completion-proposed) lists the candidates. The measurements are recorded in [the architecture record](../context/architecture.md), from "Then the comparison with Linux made fair".

### Where it stands

In December 2026, on a c4a-standard-1 server driven from a c4a-standard-8 client, a sweep of every guest unpaced at 1 to 1,024 connections set the offered rates, and a second run measured every guest at them, with 20 rounds over the four guests. Linux was saturated from 32 connections up. At every number of connections offered a rate, the Linux guest spending the least CPU time per request was `linux-tuned` (defined under [scope](#scope)).

- **Echo meets the requirement.** At every saturated number of connections, every guest kept up, and base-kernel spent 0.93–1.07 µs per request against `linux-tuned`'s 2.29–2.83. The least multiple was 2.46 times, at 64 connections, and the geometric mean over the six was 2.56.
- **HTTP meets it wherever a Linux guest kept up.** The multiple was 2.16 times at 64 connections (1.03 µs against 2.22), 2.15 at 128 (1.08 against 2.32), 2.33 at 256 (1.10 against 2.57), 2.45 at 512 (1.16 against 2.86) and 2.35 at 1,024 (1.22 against 2.87): at least 2.15 times, and about 2.3 as their geometric mean, the levels coming from two runs.
  - **At 32 connections,** no Linux guest kept up with the offered rate, serving 349,000–355,000 of 369,000, so there was nothing to compare with. That is not a violation, but nor does it show the requirement holding there.
  - **At 128, 256 and 512 connections,** the run with one oha process had base-kernel serve about 290,000 of the 307,000–365,000 offered, its CPUs 30% busy, and fewer requests in flight, its rate times its median latency, than connections: about 111 of 128, 90 of 256 and 102 of 512. oha releases every request from a single rate-limiting task, whose lateness its corrected latency leaves out. So those levels were measured again, the offered rate split over four oha processes, each pinned to two of the client's CPUs, with 10 rounds of each guest. Every guest then kept up, at least 99.8% of the offered rate in every round, and so did each process: the least were at 256 connections, where `linux` and `linux-tuned` each had a round at 99.88% and a process at 99.87–99.88%. base-kernel's median latency was 324–355 µs, and its p99 735–874 µs, against `linux-tuned`'s 543–664 µs and 1.5–5.0 ms. Its multiples there are those above. At 128 connections, base-kernel kept up only just, at its limit for each connection: 129.8 requests in flight of 128, its median latency 355 µs against the 350 µs that 128 connections at 365,503 requests a second leave each request. And the single process's 111 in flight of 128 would not have counted as the client's limit under the rule above, which needs fewer than half the connections in flight; 90 of 256 and 102 of 512 would have.

Unpaced, by requests per second alone, base-kernel served 2.13 times the Linux reference's HTTP requests and 2.02 times its echoes, as geometric means over the saturated numbers of connections; at 128, 256 and 512 connections the client was shown to be HTTP's limit, and taking CPU time per request there instead makes HTTP's 2.21. As geometric means over every number of connections, Linux's least CPU time per request was 2.60 times base-kernel's for HTTP, and 2.72 times for echo, though unpaced the load is not equal.

## Scope

- **Reference workloads**, each at every power of two from 1 to 1,024 connections, unpaced and at the offered rates:
  - `http`: HTTP/1.1 "Hello, world!" responses over kept-alive connections, from oha.
  - `echo`: 64-byte messages echoed, from base-scheduler's echo benchmark client.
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

1. **Offered rates:** from an earlier sweep on the same machine type, as below without `--offered`, write the rates with `cargo bake cloud:benchmark:offered PATH > OFFERED`, `PATH` being that run's `NAME.json` relative to the project root. `gcp_bench.sh` keeps a copy beside the run's results, as `NAME.offered`, the rates the run was offered.
2. **Run** the comparison:

   ```sh
   cloud/gcp_bench.sh --machine-type c4a-standard-1 --client-type c4a-standard-8 --placement compact --offered OFFERED \
       --order "base-kernel linux linux-tuned linux-tokio linux-tokio linux-tuned base-kernel linux linux linux-tokio linux-tuned base-kernel linux-tuned base-kernel linux-tokio linux base-kernel linux-tokio linux linux-tuned"
   ```

   That is five rounds of each guest, each guest once in every block of four, in an order varied from run to run, with 10-second measurements (the default `--seconds`). Use base-scheduler's checkout at the revision base-kernel's `Cargo.lock` names, since it builds the echo client. To assess a change, add `--baseline PATH`, a checkout of the main branch, and as many `baseline` rounds to `--order` as `base-kernel` has, interleaved with them.

   To measure only some tests again, such as the HTTP levels at equal load, name them with `--tests`, of `ping`, `connect`, `echo`, `http`, `echo-offered` and `http-offered`; each round's time is budgeted from the measurements it makes:

   ```sh
   cloud/gcp_bench.sh --machine-type c4a-standard-1 --client-type c4a-standard-8 --placement compact --offered OFFERED --tests http-offered --order "..."
   ```

   Such a run is compared at equal load alone, with no unpaced levels, and so cannot say which numbers of connections Linux is saturated at, or which were not offered a rate: read those from the earlier sweep that set `OFFERED`.
3. **Report** with `cargo bake cloud:benchmark:sweep PATH`, from the run's `NAME.json`:
   - at equal load, at each number of connections offered a rate: the offered rate, base-kernel's requests per second, CPU time per request and busy CPUs, the Linux guest compared and its CPU time per request, the Linux guests that fell behind, and the multiple; the least multiple and their geometric mean; each number of connections not compared and why, the client's falling behind among the reasons; and whether the requirement is met;
   - unpaced, at each number of connections: both kernels' requests per second and busy CPUs, the client's busy CPUs, the multiple and how it was taken, whether Linux is saturated there, and the ratio of CPU time per request; and the geometric means over the saturated numbers of connections and over all of them.

   `cargo bake cloud:benchmark:medians PATH` gives each guest's median, with [minimum, maximum], of every measurement, `--test` and `--case` choosing some, such as `--test http-offered`, among them each paced measurement's share of its offered rate achieved, its requests in flight and, for HTTP, its oha processes and the least share any of them achieved; `:: output:json` gives either as data.
4. **Violation:** a multiple at equal load below two at any number of connections at which Linux is saturated; such a number of connections not compared because base-kernel fell behind its offered rate, even where the client fell behind it, or because its measurement there failed or is incomplete, as the requirement cannot then be shown to hold; such a number of connections not offered a rate; or, for a change, base-kernel's unpaced median requests per second below the main branch's lowest round, at any number of connections at which Linux is saturated.
5. **Explaining a result:** profile both kernels with `--profile 1000`, and group the samples into the same categories, scaled to the unprofiled CPU time per request. Profiles explain a result; they do not replace the unprofiled measurement.

## Decisions needed

Each item is a proposal by the author, recorded so that it can be agreed, changed or rejected. None of them is a requirement until it is decided.

1. **The Linux reference.** *Proposal:* the best of the three guests at each number of connections: at equal load, the one spending the least CPU time per request of those that kept up; unpaced, the one serving the most requests per second, or, where the client limits base-kernel, the one spending the least CPU time per request. That leaves open whether `mitigations=off` belongs in a fair reference, and whether io_uring's own busy polling (`IORING_REGISTER_NAPI`), kernel-side submission polling and multishot receive should be added first. base-scheduler's io_uring selector does not use any of these yet.
2. **Latency.** *Proposal:* p99 at equal load at or below the Linux guest compared's, at each number of connections offered a rate. Unpaced, latency follows throughput; at an offered rate, measured from each request's scheduled send, it catches throughput bought with queueing, though oha's corrected latency starts only at its rate limiter's release, so HTTP's would need the limiter's lateness bounded first, as base-scheduler's `design/worker-progress.md` describes. A noise tolerance and the workloads covered, including `echo 1x64`, also need deciding.
3. **Bulk transfer.** *Proposal:* 64 KiB echo over 1 and 8 connections at no less than 99% of the reference's requests per second, both being at the network's limit. base-kernel is 0.2% below Linux over 8 connections today, and about 15% above it over one.
4. **Stall rescue.** *Proposal:* the benchmark runs Native with stall rescue on, `KernelWorker` stays affine and offers the monitor's host, and the `rescue` example passes on 2 and 4 CPUs. A c4a-standard-1 cannot exercise rescue itself.
5. **Other machine types.** *Proposal:* the requirement applies on c4a-standard-1 only, until other types are measured at saturation, x86 included. On a c4a-standard-4, the client limits both kernels, at about 1.2 times.
6. **Further targets.** *Proposed:*
   - 0.5 µs per HTTP request on c4a-standard-1, about four times the reference, by running requests to completion. That would need base-scheduler's worker-progress requirement revised; see [run to completion](../context/architecture.md#run-to-completion-proposed).
   - 64-byte echo over one connection at most 1.68 µs per request on a c4a-standard-4, as it cost before base-scheduler `eeb2f24`.
   - 64 KiB echo over 8 connections at most 15 µs per request on a c4a-standard-4, through segmentation offload.
