#!/usr/bin/env python3
"""The Linux side of the `exclusive` example: the proxy's clients, and the echo server behind it.

python3 bench/exclusive.py HOST GUEST OWNERS REQUESTS [--reset]

Start this first. Then boot the example with the arguments HOST:7008 REQUESTS, or [HOST]:7008 for IPv6. Each of REQUESTS records must reach the echo server once, and come back to its client intact.

The echo server keeps the last worker to connect from starting until another one has answered a record. With --reset, that record asks for a reset of the device, and nothing else goes on until a worker is about to do it. So the check fails if ending the run, or resetting the device, waits for every worker to have started.

A worker listens once it has started. Until then, its shard refuses the clients whose connections map to it, and they try again. So the check does not depend on where connections map. exclusive_test.py checks this.
"""

import argparse
import asyncio

RECORD = 64
CLIENTS = 16


async def check(host, guest, owners, requests, reset, connect=asyncio.open_connection, listening=None):
    connected = asyncio.Event()
    # Set when the last worker may start, and with --reset, when the other clients may go on.
    go_on = asyncio.Event()
    asked = False
    # How many records each owner has forwarded, and all the records seen.
    counts = {}
    seen = set()

    async def echo(reader, writer):
        hello = await reader.readexactly(RECORD)
        if hello.startswith(b"echo"):
            # From a worker that is about to reset the device.
            go_on.set()
            writer.write(hello)
            while data := await reader.read(65536):
                writer.write(data)
            writer.close()
            return
        owner = hello[0]
        assert hello == bytes([owner]) * RECORD and owner < owners and owner not in counts, f"unexpected owner {owner}"
        counts[owner] = 0
        if len(counts) == owners:
            connected.set()
            if owners > 1:
                await go_on.wait()
        writer.write(hello)
        # The worker closes the connection when it is done.
        while record := await reader.read(RECORD):
            record += await reader.readexactly(RECORD - len(record))
            assert record not in seen, "a record arrived twice"
            seen.add(record)
            counts[owner] += 1
            writer.write(record)
        writer.close()

    async def connect_to_a_started_worker():
        while True:
            try:
                return await connect(guest, 7007, local_addr=(host, 0))
            except ConnectionRefusedError:
                # The next connection has another port, which may map to another shard.
                await asyncio.sleep(0.001)

    async def client(first):
        nonlocal asked
        for sequence in range(first, requests, CLIENTS):
            reader, writer = await connect_to_a_started_worker()
            # The greeting is the number of the worker's shard.
            assert (await reader.readexactly(1))[0] in counts
            name = b"record"
            if reset and not asked:
                asked, name = True, b"reset"
            elif reset:
                await go_on.wait()
            record = name.ljust(8) + sequence.to_bytes(8, "big") + bytes((sequence + i) % 256 for i in range(RECORD - 16))
            writer.write(record)
            assert await reader.readexactly(RECORD) == record, f"record {sequence} came back changed"
            writer.close()
            await writer.wait_closed()
            if not reset:
                go_on.set()

    async with await asyncio.start_server(echo, host, 7008):
        print(f"listening on {host}:7008", flush=True)
        if listening is not None:
            listening.set()
        await connected.wait()
        await asyncio.gather(*(client(first) for first in range(CLIENTS)))
        assert len(seen) == requests, f"{len(seen)} of {requests} records reached the echo server"
        print(f"verified {requests} records, by owner: {dict(sorted(counts.items()))}", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("host")
    parser.add_argument("guest")
    parser.add_argument("owners", type=int)
    parser.add_argument("requests", type=int)
    parser.add_argument("--reset", action="store_true")
    asyncio.run(check(**vars(parser.parse_args())))
