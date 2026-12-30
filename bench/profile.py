#!/usr/bin/env python3
# Released under the MIT License.
# Copyright, 2026, by Samuel Williams.

"""Name a profile's samples, as `examples/bench.rs`'s `GET /profile/stop` reports them, with the program's ELF, and rank where the CPUs' cycles went.

    bench/profile.py ELF PROFILE [--top N] [--callers NAME [--depth N]] [--within NAME]

A profile of an image built with `heap-statistics` carries the heap's caches' counts too, as lines beginning `heap:`, which it shows first, as they are. A profile cut short, as `cloud/gcp_bench.sh` cuts the client's to its most sampled addresses, may give the rest's count, `others COUNT`, which counts to the whole, unnamed. Each sample is a stack, the interrupted instruction's address and its callers' return addresses, as far as frame pointers gave them; each is named by `llvm-symbolizer` (or `$LLVM_SYMBOLIZER`), a return address at the call before it, with the functions inlined there, and ranked: by the innermost function, inlined or not, where the cycles were spent; by the symbol, the function the compiler emitted, that holds it; inclusively, each function counted once for each sample it is on the stack of, inlined or called; and by line. `--callers NAME` ranks, too, the chains of calls into the functions whose names contain NAME, `--depth` callers each, but the standard library's, whose wrappers hide who called; and `--within NAME` counts only the samples with such a function on their stack, to see what it spends its time on.
"""

import argparse
import collections
import json
import os
import subprocess
import sys


def parse(path):
    """The report's header, each CPU's counts, and its samples by stack: the interrupted instruction's address, then its callers' return addresses."""
    header, cpus, stacks = {}, [], collections.Counter()
    with open(path) as file:
        for line in file:
            fields = line.split()
            if not fields:
                continue
            if fields[0] == "heap:":
                header.setdefault("heap", []).append(line.rstrip("\n"))
            elif fields[0] == "cpu":
                cpus.append(tuple(int(field) for field in fields[1:5]))
            elif fields[0].startswith("0x"):
                stacks[tuple(int(address, 16) for address in fields[0].split(","))] += int(fields[1])
            else:
                header[fields[0]] = int(fields[1])
    return header, cpus, stacks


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
            path = frame.get("FileName") or "??"
            chain.append((name, f"{os.path.basename(path)}:{frame.get('Line', 0)}", "/library/" in path))
        chains[address] = chain or [(f"{address:#x}", "??", False)]
    return chains


def short(name, width=110):
    """`name`, cut to `width`."""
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
    parser.add_argument("--callers", metavar="NAME", help="also rank the chains of calls into the functions whose names contain NAME")
    parser.add_argument("--depth", type=int, default=4, help="the callers of each chain --callers shows")
    parser.add_argument("--within", metavar="NAME", help="count only the samples with a function whose name contains NAME on their stack, as shares of all the samples")
    arguments = parser.parse_args()
    header, cpus, stacks = parse(arguments.profile)
    others = header.get("others", 0)
    total = sum(stacks.values()) + others
    if total == 0:
        sys.exit("profile.py: the profile has no samples")
    # Built with `heap-statistics`, the heap's caches' counts, shown as they are.
    for line in header.pop("heap", []):
        print(line)
    seconds = header.get("nanoseconds", 0) / 1e9
    rate = header.get("rate", 0)
    # The rate is of a second's cycles as the kernel took them: on x86_64, the TSC's ticks, which a core clocked faster exceeds, taking more samples a second than the rate; on aarch64, the cycles counted against the generic timer. The samples tell shares of the cycles, not how many CPUs were busy.
    print(f"{total} samples over {seconds:.1f} s, each of about 1/{rate} s of a CPU's cycles")
    for index, samples, dropped, stray in cpus:
        print(f"  cpu {index}: {samples} samples, {dropped} dropped, {stray} stray")
    if others:
        print(f"  {others} samples ({100 * others / total:.2f}%) in stacks not listed, counted unnamed")
    deep = sum(count for stack, count in stacks.items() if len(stack) > 1)
    print(f"  {100 * deep / total:.1f}% of the samples with their callers, by frame pointers")
    # A return address is named at the call before it.
    addresses = sorted({stack[0] for stack in stacks} | {address - 1 for stack in stacks for address in stack[1:]})
    chains = symbolize(arguments.elf, addresses)

    def frames(stack):
        """The sample's functions, innermost first: the instruction's inlined chain, then each caller's."""
        return [frame for address in (stack[0], *(address - 1 for address in stack[1:])) for frame in chains[address]]

    innermost, symbols, inclusive, lines, callers = (collections.Counter() for _ in range(5))
    if arguments.within:
        stacks = collections.Counter({stack: count for stack, count in stacks.items() if any(arguments.within in name for name, _, _ in frames(stack))})
        print(f"  {100 * sum(stacks.values()) / total:.1f}% of the samples with {arguments.within!r} on their stack, which alone the tables count")
    for stack, count in stacks.items():
        chain = chains[stack[0]]
        innermost[chain[0][0]] += count
        symbols[chain[-1][0]] += count
        lines[f"{chain[0][0]} ({chain[0][1]})"] += count
        names = [name for name, _, _ in frames(stack)]
        for name in set(names):
            inclusive[name] += count
        if arguments.callers:
            matched = next((index for index, name in enumerate(names) if arguments.callers in name), None)
            if matched is not None:
                # The callers above it, but the standard library's, whose wrappers, as allocation's, hide who called.
                above = [name for name, _, library in frames(stack)[matched + 1 :] if not library][: arguments.depth]
                callers[" <- ".join([names[matched], *above])] += count
    table("By function, inlined or not, where the cycles were spent:", innermost, total, arguments.top)
    table("By symbol, the function emitted, that holds them:", symbols, total, arguments.top)
    table("Inclusively, by each function on the stack, inlined or called, once a sample:", inclusive, total, arguments.top)
    table("By line:", lines, total, arguments.top)
    if arguments.callers:
        table(f"Chains of calls into functions named with {arguments.callers!r}, innermost first:", callers, total, arguments.top)


if __name__ == "__main__":
    main()
