#!/usr/bin/env python3
# Released under the MIT License.
# Copyright, 2026, by Samuel Williams.

"""Name a profile's samples, as `examples/bench.rs`'s `GET /profile/stop` reports them, with the program's ELF, and rank where the CPUs' cycles went.

    bench/profile.py ELF PROFILE [--top N]

A profile cut short, as `cloud/gcp_bench.sh` cuts the client's to its most sampled addresses, may give the rest's count, `others COUNT`, which counts to the whole, unnamed. Each sampled address is named by `llvm-symbolizer` (or `$LLVM_SYMBOLIZER`), with the functions inlined into it, and ranked three ways: by the innermost function, inlined or not, where the cycles were spent; by the symbol, the function the compiler emitted, that holds it; and inclusively, each function counted once for each sample in which it is on the chain of inlined calls, which, without a stack walk, is all of the calls the profile sees.
"""

import argparse
import collections
import json
import os
import subprocess
import sys


def parse(path):
    """The report's header, each CPU's counts, and its samples by address."""
    header, cpus, addresses = {}, [], collections.Counter()
    with open(path) as file:
        for line in file:
            fields = line.split()
            if not fields:
                continue
            if fields[0] == "cpu":
                cpus.append(tuple(int(field) for field in fields[1:5]))
            elif fields[0].startswith("0x"):
                addresses[int(fields[0], 16)] += int(fields[1])
            else:
                header[fields[0]] = int(fields[1])
    return header, cpus, addresses


def symbolize(elf, addresses):
    """Each address's chain of functions, innermost first, as `(function, file:line)`."""
    symbolizer = os.environ.get("LLVM_SYMBOLIZER", "llvm-symbolizer")
    command = [symbolizer, "--obj", elf, "--inlines", "--demangle", "--output-style=JSON"]
    query = "".join(f"{address:#x}\n" for address in addresses)
    output = subprocess.run(command, input=query, capture_output=True, text=True, check=True).stdout
    chains = {}
    for line, address in zip(output.splitlines(), addresses):
        frames = json.loads(line).get("Symbol", [])
        chain = []
        for frame in frames:
            name = frame.get("FunctionName") or "??"
            location = f"{os.path.basename(frame.get('FileName') or '??')}:{frame.get('Line', 0)}"
            chain.append((name, location))
        chains[address] = chain or [(f"{address:#x}", "??")]
    return chains


def short(name, width=110):
    """`name`, without its generic arguments' paths, cut to `width`."""
    return name if len(name) <= width else name[: width - 1] + "…"


def table(title, counter, total, top):
    print(f"\n{title}")
    for name, count in counter.most_common(top):
        print(f"{100 * count / total:6.2f}% {count:7d}  {short(name)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("elf")
    parser.add_argument("profile")
    parser.add_argument("--top", type=int, default=30)
    arguments = parser.parse_args()
    header, cpus, addresses = parse(arguments.profile)
    others = header.get("others", 0)
    total = sum(addresses.values()) + others
    if total == 0:
        sys.exit("profile.py: the profile has no samples")
    seconds = header.get("nanoseconds", 0) / 1e9
    rate = header.get("rate", 0)
    # The rate is of the TSC's ticks, not the cores' cycles, which a core clocked faster counts more of: a busy CPU takes more samples a second than the rate, and so the samples tell shares of the cycles, not how many CPUs were busy.
    print(f"{total} samples over {seconds:.1f} s, each of about 1/{rate} s of the TSC's ticks of a CPU's cycles")
    for index, samples, dropped, stray in cpus:
        print(f"  cpu {index}: {samples} samples, {dropped} dropped, {stray} stray")
    if others:
        print(f"  {others} samples ({100 * others / total:.2f}%) at addresses not listed, counted unnamed")
    chains = symbolize(arguments.elf, sorted(addresses))
    innermost, symbols, inclusive, lines = (collections.Counter() for _ in range(4))
    for address, count in addresses.items():
        chain = chains[address]
        innermost[chain[0][0]] += count
        symbols[chain[-1][0]] += count
        lines[f"{chain[0][0]} ({chain[0][1]})"] += count
        for name in {name for name, _ in chain}:
            inclusive[name] += count
    table("By function, inlined or not, where the cycles were spent:", innermost, total, arguments.top)
    table("By symbol, the function emitted, that holds them:", symbols, total, arguments.top)
    table("Inclusively, by each function on the chain of inlined calls:", inclusive, total, arguments.top)
    table("By line:", lines, total, arguments.top)


if __name__ == "__main__":
    main()
