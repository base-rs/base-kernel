#!/usr/bin/env python3
"""Compare the same echo and HTTP servers (examples/bench.rs) in two QEMU guests:

- Hermit: NativeScheduler<HermitSelector>, booted through the Hermit loader.
- Linux: NativeScheduler<IoUringSelector> as /init of a minimal initramfs, on the host's installed kernel.

Both guests get the same QEMU configuration (KVM, vCPUs, memory, virtio-net over a tap device with vhost-net) and are measured from the host by the same clients: base-scheduler's echo benchmark client, and oha for HTTP.

Create the tap device once, owned by the user running this script:

    sudo ip tuntap add dev bktap0 mode tap user "$USER"
    sudo ip addr add 10.77.0.1/24 dev bktap0
    sudo ip link set bktap0 up

Run with rustup's cargo on the PATH:

    python3 -I bench/run.py --loader path/to/hermit-loader-x86_64-multiboot
"""

import argparse
import json
import os
import random
import statistics
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCHEDULER = ROOT.parent / "base-scheduler-portable-native"
OUTPUT = ROOT / "target" / "bench"
GUEST_ADDRESS = "10.77.0.2"
PORT = 9000


def run(command, **options):
    print("$", " ".join(str(part) for part in command), file=sys.stderr)
    return subprocess.run(command, check=True, **options)


def build(kernel_release):
    # Hermit's build: its feature, its own target directory, and an empty RUSTFLAGS, which replaces .cargo/config.toml's flags for our kernel, since Hermit's loader needs position-independent images.
    run(
        ["cargo", "build", "--release", "--target", "x86_64-unknown-hermit", "--example", "bench",
         "--no-default-features", "--features", "virtio-net"],
        cwd=ROOT,
        env={**os.environ, "RUSTFLAGS": "", "CARGO_TARGET_DIR": str(ROOT / "target/hermit")},
    )
    run(
        ["cargo", "build", "--release", "--target", "x86_64-unknown-linux-gnu", "--example", "bench"],
        cwd=ROOT,
        env={**os.environ, "RUSTFLAGS": "-C target-feature=+crt-static"},
    )
    run(["cargo", "build", "--release", "--locked", "-p", "base-scheduler-benchmark-echo"], cwd=SCHEDULER)
    initramfs = OUTPUT / "linux-initramfs.cpio"
    modules = Path("/lib/modules") / kernel_release / "kernel"
    write_initramfs(
        initramfs,
        ROOT / "target/x86_64-unknown-linux-gnu/release/examples/bench",
        [
            modules / "net/core/failover.ko.zst",
            modules / "drivers/net/net_failover.ko.zst",
            modules / "drivers/net/virtio_net.ko.zst",
        ],
    )
    return {
        "hermit": ROOT / "target/hermit/x86_64-unknown-hermit/release/examples/bench",
        "initramfs": initramfs,
        "client": SCHEDULER / "target/release/base-scheduler-benchmark-echo",
    }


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
    log = OUTPUT / f"{guest}-{mode}.log"
    command = [
        "taskset", "-c", options.guest_cpus,
        "qemu-system-x86_64", "-accel", "kvm", "-cpu", "host",
        "-smp", str(options.vcpus), "-m", "1G",
        "-display", "none", "-serial", f"file:{log}",
        "-netdev", f"tap,id=net0,ifname={options.tap},script=no,downscript=no,vhost=on",
        "-device", "virtio-net-pci,netdev=net0,disable-legacy=on",
    ]
    if guest == "hermit":
        command += [
            "-kernel", options.loader, "-initrd", artifacts["hermit"],
            "-append", f"ip={GUEST_ADDRESS}/24:10.77.0.1 -- {mode} {PORT}",
        ]
    else:
        command += [
            "-kernel", options.kernel, "-initrd", artifacts["initramfs"],
            "-append", f"console=ttyS0 quiet -- {mode} {PORT} {GUEST_ADDRESS}/24",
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


def http_sample(options, connections):
    url = f"http://{GUEST_ADDRESS}:{PORT}/"
    oha = ["taskset", "-c", options.client_cpus, "oha", "--no-tui", "--output-format", "json", "-c", str(connections)]
    run(oha + ["-z", f"{options.warmup}s", url], capture_output=True)
    result = json.loads(run(oha + ["-z", f"{options.seconds}s", url], capture_output=True, text=True).stdout)
    statuses = result.get("statusCodeDistribution", {})
    percentiles = result["latencyPercentiles"]
    if set(statuses) - {"200"} or percentiles["p50"] is None:
        raise RuntimeError(f"HTTP failed: statuses {statuses}, errors {result.get('errorDistribution')}")
    return {
        "requests_per_second": result["summary"]["requestsPerSec"],
        "p50_us": percentiles["p50"] * 1e6,
        "p99_us": percentiles["p99"] * 1e6,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--loader", required=True, help="hermit-loader-x86_64-multiboot")
    parser.add_argument("--kernel-release", default=sorted(os.listdir("/lib/modules"))[-1])
    parser.add_argument("--tap", default="bktap0")
    parser.add_argument("--vcpus", type=int, default=4)
    parser.add_argument("--guest-cpus", default="0-5", help="host CPUs for QEMU, including its vhost thread")
    parser.add_argument("--client-cpus", default="8-15", help="host CPUs for the load generators")
    parser.add_argument("--client-workers", type=int, default=4)
    parser.add_argument("--connections", type=int, nargs="+", default=[1, 32])
    parser.add_argument("--bytes", type=int, nargs="+", default=[64, 4096])
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--warmup", type=float, default=1)
    parser.add_argument("--seconds", type=float, default=5)
    parser.add_argument("--guests", nargs="+", default=["linux", "hermit"])
    parser.add_argument("--modes", nargs="+", default=["echo", "http"])
    options = parser.parse_args()
    options.kernel = Path("/lib/modules") / options.kernel_release / "vmlinuz"

    artifacts = build(options.kernel_release)
    cases = [("echo", connections, size) for connections in options.connections for size in options.bytes]
    cases += [("http", connections, None) for connections in options.connections]
    cases = [case for case in cases if case[0] in options.modes]

    samples = []
    # Each repetition boots every guest once per mode, in shuffled order, so that drift affects both guests alike.
    order = random.Random(1)
    for repeat in range(options.repeats):
        runs = [(guest, mode) for guest in options.guests for mode in options.modes]
        order.shuffle(runs)
        for guest, mode in runs:
            process = boot(guest, mode, artifacts, options)
            try:
                for case_mode, connections, size in cases:
                    if case_mode != mode:
                        continue
                    try:
                        if mode == "echo":
                            sample = echo_sample(artifacts, options, connections, size)
                        else:
                            sample = http_sample(options, connections)
                    except (RuntimeError, subprocess.CalledProcessError, ValueError, KeyError) as error:
                        # Record the failure and keep the guest's log; later cases in this boot are likely to fail too.
                        sample = {"error": str(error)[:300], "requests_per_second": 0.0, "p50_us": float("nan"), "p99_us": float("nan")}
                    sample.update(guest=guest, mode=mode, connections=connections, bytes=size, repeat=repeat)
                    print(json.dumps(sample), file=sys.stderr)
                    samples.append(sample)
            finally:
                process.kill()
                process.wait()

    OUTPUT.mkdir(parents=True, exist_ok=True)
    (OUTPUT / "results.json").write_text(json.dumps({"options": {key: str(value) for key, value in vars(options).items()}, "samples": samples}, indent=1))

    print(f"\nMedians of {options.repeats} runs; {options.vcpus} vCPUs, {options.seconds:g} s each.\n")
    print("| Workload | Connections | Guest | Requests/s | p50 µs | p99 µs |")
    print("| --- | --- | --- | --- | --- | --- |")
    for mode, connections, size in cases:
        for guest in options.guests:
            group = [s for s in samples if (s["guest"], s["mode"], s["connections"], s["bytes"]) == (guest, mode, connections, size)]
            if not group:
                continue
            label = f"echo {size} B" if mode == "echo" else "HTTP hello"
            median = lambda key: statistics.median(sample[key] for sample in group)
            failures = sum("error" in sample for sample in group)
            group = [sample for sample in group if "error" not in sample]
            if not group:
                print(f"| {label} | {connections} | {guest} | failed ({failures}/{failures}) | | |")
                continue
            note = f" ({failures} failed)" if failures else ""
            print(f"| {label} | {connections} | {guest} | {median('requests_per_second'):,.0f}{note} | {median('p50_us'):,.0f} | {median('p99_us'):,.0f} |")


if __name__ == "__main__":
    main()
