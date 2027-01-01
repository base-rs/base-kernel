#!/usr/bin/env python3
"""Measure the echo and HTTP servers (examples/bench.rs) in QEMU guests:

- linux: NativeScheduler<IoUringSelector> as /init of a minimal initramfs, on the host's installed kernel: the baseline.
- base-kernel: NativeScheduler<KernelSelector> on our kernel, booted directly. The Hermit guest of the proof of concept was removed after commit 89185e5; its results are in context/hermit.md.
- `--image LABEL=PATH`: our kernel again, from an image built elsewhere, such as another revision's, measured as a guest of its own, LABEL, in the same rounds, so that two kernels are compared under the same drift.

Every guest gets the same QEMU configuration (the q35 machine, KVM, vCPUs, memory, virtio-net over a tap device with vhost-net) and is measured from the host by the same clients: base-scheduler's echo benchmark client, and oha for HTTP.

HTTP is measured at `GET /`, and with `--allocations N...` at `GET /work?allocations=N` too, the handler that allocates (`examples/bench.rs`), unpaced, or at each of `--rates`, requests a second offered across the connections, by as many oha processes as `cloud/gcp_bench.sh` would start, each pinned to an even block of the client's CPUs, with `--latency-correction`. Each HTTP measurement also asks the server's `GET /cpu` before and after, for its busy CPUs through it and so its CPU time a request (`cpu_us`). With `--profile RATE`, each measurement of our kernel is profiled, as `cloud/gcp_bench.sh --profile` does, for an image built with the `profiler` feature, and its report kept beside the results, for `bench/profile.py`. With `--lock PATH`, each round holds an exclusive lock on PATH (`flock`), so that other measurements on the host interleave with this one's rounds rather than overlap them.

Create the tap device once, multiqueue, owned by the user running this script:

    sudo ip tuntap add dev bktap0 mode tap user "$USER" multi_queue
    sudo ip addr add 10.77.0.1/24 dev bktap0
    sudo ip link set bktap0 up

Run with rustup's cargo on the PATH:

    python3 -I bench/run.py
"""

import argparse
import fcntl
import json
import math
import os
import random
import statistics
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
GUEST_ADDRESS = "10.77.0.2"
PORT = 9000


def run(command, **options):
    print("$", " ".join(str(part) for part in command), file=sys.stderr)
    return subprocess.run(command, check=True, **options)


def cpu_list(value):
    cpus = []
    for item in value.split(","):
        bounds = [int(part) for part in item.split("-")]
        cpus.extend(range(bounds[0], bounds[-1] + 1))
    return cpus


def build(options):
    """Build what the guests and modes measured need: the Linux guest's initramfs, our kernel's image, and the echo client."""
    artifacts = {"images": dict(options.image)}
    if "linux" in options.guests:
        run(
            ["cargo", "build", "--release", "--target", "x86_64-unknown-linux-gnu", "--example", "bench"],
            cwd=ROOT,
            env={**os.environ, "RUSTFLAGS": "-C target-feature=+crt-static"},
        )
        artifacts["initramfs"] = options.output / "linux-initramfs.cpio"
        modules = Path("/lib/modules") / options.kernel_release / "kernel"
        write_initramfs(
            artifacts["initramfs"],
            TARGET / "x86_64-unknown-linux-gnu/release/examples/bench",
            [
                modules / "net/core/failover.ko.zst",
                modules / "drivers/net/net_failover.ko.zst",
                modules / "drivers/net/virtio_net.ko.zst",
            ],
        )
    if "base-kernel" in options.guests:
        run(["cargo", "build", "--release", "--target", "x86_64-unknown-hermit", "--example", "bench"], cwd=ROOT)
        artifacts["images"]["base-kernel"] = TARGET / "x86_64-unknown-hermit/release/examples/bench"
    if "echo" in options.modes:
        run(["cargo", "build", "--release", "--locked", "-p", "base-scheduler-benchmark-echo"], cwd=options.scheduler)
        artifacts["client"] = options.scheduler / "target/release/base-scheduler-benchmark-echo"
    return artifacts


def write_initramfs(path, init, modules):
    """Write a newc cpio archive. Device nodes are described in the archive, so creating it needs no privileges."""
    entries = [
        ("dev", 0o040755, b"", 0, 0),
        ("dev/console", 0o020600, b"", 5, 1),
        ("proc", 0o040755, b"", 0, 0),
        ("modules", 0o040755, b"", 0, 0),
        ("init", 0o100755, init.read_bytes(), 0, 0),
    ] + [(f"modules/{module.name}", 0o100644, module.read_bytes(), 0, 0) for module in modules]

    def pad(length):
        return b"\0" * (-length % 4)

    archive = bytearray()
    for inode, (name, mode, data, major, minor) in enumerate(entries + [("TRAILER!!!", 0, b"", 0, 0)], 1):
        encoded = name.encode() + b"\0"
        fields = [inode, mode, 0, 0, 1, 0, len(data), 0, 0, major, minor, len(encoded), 0]
        header = b"070701" + b"".join(b"%08X" % field for field in fields)
        archive += header + encoded + pad(len(header) + len(encoded)) + data + pad(len(data))
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(bytes(archive))


def boot(guest, mode, artifacts, options):
    log = options.output / f"{guest}-{mode}.log"
    command = [
        "taskset", "-c", options.guest_cpus,
        "qemu-system-x86_64", "-machine", "q35", "-accel", "kvm", "-cpu", "host",
        "-smp", str(options.vcpus), "-m", "1G",
        "-display", "none", "-serial", f"file:{log}",
        "-netdev", f"tap,id=net0,ifname={options.tap},script=no,downscript=no,vhost=on,queues={options.queues}",
        "-device", f"virtio-net-pci,netdev=net0,disable-legacy=on,mq=on,vectors={2 * options.queues + 2}",
    ]
    if guest == "linux":
        command += [
            "-kernel", options.kernel, "-initrd", artifacts["initramfs"],
            "-append", f"console=ttyS0 quiet -- {mode} {PORT} {GUEST_ADDRESS}/24",
        ]
    else:
        parameters = f" {options.parameters}" if options.parameters else ""
        command += [
            "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
            "-kernel", artifacts["images"][guest],
            "-append", f"ip={GUEST_ADDRESS}/24{parameters} -- {mode} {PORT}",
        ]
    process = subprocess.Popen([str(part) for part in command], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        if log.exists() and "bench: serving" in log.read_text(errors="replace"):
            return process
        if process.poll() is not None:
            break
        time.sleep(0.2)
    process.kill()
    raise RuntimeError(f"{guest} did not start serving; see {log}")


def echo_sample(artifacts, options, connections, size):
    output = run(
        [
            "taskset", "-c", options.client_cpus, artifacts["client"], "client",
            f"{GUEST_ADDRESS}:{PORT}", str(options.client_workers), str(connections), str(size),
            str(options.warmup), str(options.seconds),
        ],
        capture_output=True, text=True,
    ).stdout
    result = json.loads(output.strip().splitlines()[-1])
    return {
        "requests_per_second": result["requests_per_second"],
        "p50_us": result["rtt_p50_us"],
        "p99_us": result["rtt_p99_us"],
    }


def get(path, timeout=5):
    with urllib.request.urlopen(f"http://{GUEST_ADDRESS}:{PORT}{path}", timeout=timeout) as response:
        return response.read().decode()


def ohas(options, url, connections, rate, seconds):
    """oha's reports of one measurement of `url`: one process, unpinned to any block but the client's CPUs, if unpaced; at `rate`, as `cloud/gcp_bench.sh` splits a rate, ceil(rate / 100,000) processes, at most 4 and the connections, 3 made 4 (or 2 where the connections or the client's CPUs are fewer than 4), and at most the client's CPUs, each with its share of the connections and of the rate, pinned to an even block of the client's CPUs, the last taking any remainder."""
    base = ["oha", "--no-tui", "--output-format", "json"]
    if not rate:
        command = ["taskset", "-c", options.client_cpus] + base + ["-c", str(connections), "-z", f"{seconds}s", url]
        return [(json.loads(run(command, capture_output=True, text=True).stdout), None)]
    cpus = cpu_list(options.client_cpus)
    processes = min(4, math.ceil(rate / 100_000), connections)
    if processes == 3:
        processes = 4 if connections >= 4 and len(cpus) >= 4 else 2
    processes = min(processes, len(cpus))
    share = len(cpus) // processes
    started = []
    for index in range(processes):
        block = cpus[index * share:] if index == processes - 1 else cpus[index * share:(index + 1) * share]
        connections_share = connections // processes + (index < connections % processes)
        rate_share = rate // processes + (index < rate % processes)
        command = ["taskset", "-c", ",".join(map(str, block))] + base + [
            "--worker-threads", str(len(block)), "-c", str(connections_share), "-q", str(rate_share),
            "--latency-correction", "-z", f"{seconds}s", url,
        ]
        print("$", " ".join(command), file=sys.stderr)
        started.append((subprocess.Popen(command, stdout=subprocess.PIPE, text=True), rate_share))
    reports = []
    for process, rate_share in started:
        output, _ = process.communicate()
        if process.returncode:
            raise RuntimeError(f"oha failed with status {process.returncode}")
        reports.append((json.loads(output), rate_share))
    return reports


def http_sample(options, guest, connections, allocations, rate, repeat):
    """Measure HTTP at `GET /`, or with `allocations`, at `GET /work?allocations=N`: its rate of successes, the worst oha process's latencies, and the server's busy CPUs and CPU time a request, from its `GET /cpu` before and after; paced, also the rate offered and the least share of its own any process achieved."""
    path = "/" if allocations is None else f"/work?allocations={allocations}"
    url = f"http://{GUEST_ADDRESS}:{PORT}{path}"
    ohas(options, url, connections, rate, options.warmup)
    profiled = options.profile and guest != "linux"
    if profiled:
        get(f"/profile/start?rate={options.profile}")
    before = json.loads(get("/cpu"))
    reports = ohas(options, url, connections, rate, options.seconds)
    after = json.loads(get("/cpu"))
    if profiled:
        label = f"{guest}-{connections}-{allocations}-{rate}-{repeat}"
        (options.output / f"profile-{label}.txt").write_text(get("/profile/stop", timeout=60))
    requests_per_second = 0.0
    for report, _ in reports:
        statuses = report.get("statusCodeDistribution", {})
        if set(statuses) - {"200"} or report["latencyPercentiles"]["p50"] is None:
            raise RuntimeError(f"HTTP failed: statuses {statuses}, errors {report.get('errorDistribution')}")
        # oha's rate counts its errors, such as the requests cut short at its deadline, as requests: its successes' alone.
        requests_per_second += sum(statuses.values()) / report["summary"]["total"]
    wall = after["now_ns"] - before["now_ns"]
    busy = after["cpus"] - (after["idle_ns"] - before["idle_ns"]) / wall
    sample = {
        "requests_per_second": requests_per_second,
        "p50_us": max(report["latencyPercentiles"]["p50"] for report, _ in reports) * 1e6,
        "p99_us": max(report["latencyPercentiles"]["p99"] for report, _ in reports) * 1e6,
        "busy_cpus": busy,
        "cpu_us": busy * 1e6 / requests_per_second,
    }
    if rate:
        sample.update(
            offered_requests_per_second=rate,
            oha_processes=len(reports),
            min_process_achieved_ratio=min(sum(report["statusCodeDistribution"].values()) / report["summary"]["total"] / share for report, share in reports),
        )
    return sample


def summary(values):
    return f"{statistics.median(values):,.{2 if max(values) < 100 else 0}f} [{min(values):,.{2 if max(values) < 100 else 0}f}, {max(values):,.{2 if max(values) < 100 else 0}f}]"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--kernel-release", default=sorted(os.listdir("/lib/modules"))[-1])
    parser.add_argument("--tap", default="bktap0")
    parser.add_argument("--scheduler", type=Path, default=ROOT.parent / "base-scheduler", help="a base-scheduler checkout, which builds the echo benchmark client")
    parser.add_argument("--vcpus", type=int, default=4)
    parser.add_argument("--queues", type=int, help="virtio-net queue pairs, which guests use as they can: by default one per vCPU, and at least two, which a multiqueue tap device requires")
    parser.add_argument("--guest-cpus", default="0-5", help="host CPUs for QEMU, including its vhost thread")
    parser.add_argument("--client-cpus", default="8-15", help="host CPUs for the load generators")
    parser.add_argument("--client-workers", type=int, default=4)
    parser.add_argument("--connections", type=int, nargs="+", default=[1, 32])
    parser.add_argument("--bytes", type=int, nargs="+", default=[64, 4096])
    parser.add_argument("--allocations", type=int, nargs="+", default=[], help="also measure HTTP at GET /work?allocations=N, for each N")
    parser.add_argument("--hello", action=argparse.BooleanOptionalAction, default=True, help="measure HTTP at GET / (on by default)")
    parser.add_argument("--rates", type=int, nargs="+", default=[0], help="HTTP requests a second offered across the connections, 0 for unpaced")
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--warmup", type=float, default=1)
    parser.add_argument("--seconds", type=float, default=5)
    parser.add_argument("--guests", nargs="*", default=["linux", "base-kernel"], choices=["linux", "base-kernel"])
    parser.add_argument("--image", action="append", default=[], type=lambda value: tuple(value.split("=", 1)), metavar="LABEL=PATH", help="also measure our kernel from the image at PATH, as the guest LABEL")
    parser.add_argument("--parameters", default="", help="further kernel parameters for our kernel's guests, such as placement=exclusive")
    parser.add_argument("--modes", nargs="+", default=["echo", "http"])
    parser.add_argument("--profile", type=int, help="profile each measurement of our kernel at RATE samples a second, keeping each report")
    parser.add_argument("--lock", type=Path, help="hold an exclusive lock on this file through each round")
    parser.add_argument("--seed", type=int, default=1, help="the seed of the rounds' shuffled order")
    parser.add_argument("--output", type=Path, default=TARGET / "bench", help="where the results, logs and profiles go")
    options = parser.parse_args()
    options.kernel = Path("/lib/modules") / options.kernel_release / "vmlinuz"
    options.queues = options.queues or max(2, options.vcpus)
    options.output.mkdir(parents=True, exist_ok=True)
    guests = options.guests + [label for label, _ in options.image]

    artifacts = build(options)
    cases = [("echo", connections, size, None) for connections in options.connections for size in options.bytes]
    paths = ([None] if options.hello else []) + options.allocations
    cases += [("http", connections, allocations, rate) for connections in options.connections for allocations in paths for rate in options.rates]
    cases = [case for case in cases if case[0] in options.modes]

    samples = []
    # Each repetition boots every guest once per mode, in shuffled order, so that drift affects both guests alike, and measures its cases in shuffled order too.
    order = random.Random(options.seed)
    for repeat in range(options.repeats):
        runs = [(guest, mode) for guest in guests for mode in options.modes]
        order.shuffle(runs)
        with open(options.lock or os.devnull, "a") as lock:
            if options.lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
            print(f"round {repeat + 1} started {time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())}", file=sys.stderr)
            for guest, mode in runs:
                process = boot(guest, mode, artifacts, options)
                try:
                    measured = [case for case in cases if case[0] == mode]
                    order.shuffle(measured)
                    for case_mode, connections, parameter, rate in measured:
                        try:
                            if mode == "echo":
                                sample = echo_sample(artifacts, options, connections, parameter)
                            else:
                                sample = http_sample(options, guest, connections, parameter, rate, repeat)
                        except (RuntimeError, subprocess.CalledProcessError, ValueError, KeyError, OSError) as error:
                            # Record the failure and keep the guest's log; later cases in this boot are likely to fail too.
                            sample = {"error": str(error)[:300], "requests_per_second": 0.0, "p50_us": float("nan"), "p99_us": float("nan")}
                        sample.update(guest=guest, mode=mode, connections=connections, parameter=parameter, rate=rate, repeat=repeat, started=time.time())
                        print(json.dumps(sample), file=sys.stderr)
                        samples.append(sample)
                        (options.output / "results.json").write_text(json.dumps({"options": {key: str(value) for key, value in vars(options).items()}, "samples": samples}, indent=1))
                finally:
                    process.kill()
                    process.wait()

    print(f"\nMedian [min, max] of {options.repeats} runs; {options.vcpus} vCPUs, {options.queues} queue pairs, {options.seconds:g} s each.\n")
    print("| Workload | Connections | Offered/s | Guest | Requests/s | CPU µs a request | p50 µs | p99 µs |")
    print("| --- | --- | --- | --- | --- | --- | --- | --- |")
    for mode, connections, parameter, rate in cases:
        for guest in guests:
            group = [s for s in samples if (s["guest"], s["mode"], s["connections"], s["parameter"], s["rate"]) == (guest, mode, connections, parameter, rate)]
            if not group:
                continue
            label = f"echo {parameter} B" if mode == "echo" else "HTTP hello" if parameter is None else f"HTTP work, allocations={parameter}"
            failures = sum("error" in sample for sample in group)
            group = [sample for sample in group if "error" not in sample]
            offered = f"{rate:,}" if rate else "unpaced"
            if not group:
                print(f"| {label} | {connections} | {offered} | {guest} | failed ({failures}/{failures}) | | | |")
                continue
            note = f" ({failures} failed)" if failures else ""
            cpu = summary([sample["cpu_us"] for sample in group]) if "cpu_us" in group[0] else ""
            print(f"| {label} | {connections} | {offered} | {guest} | {summary([s['requests_per_second'] for s in group])}{note} | {cpu} | {summary([s['p50_us'] for s in group])} | {summary([s['p99_us'] for s in group])} |")


if __name__ == "__main__":
    main()
