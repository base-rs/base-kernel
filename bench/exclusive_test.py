#!/usr/bin/env python3
# Released under the MIT License.
# Copyright, 2026, by Elijah McPherson.

"""Check exclusive.py against a model of the `exclusive` example, without a machine: python3 bench/exclusive_test.py

The model's shards give each of the first clients to a worker that has not started. A real device does so too rarely to rely on, and exclusive.py must not wait for such a worker.
"""

import asyncio
import random
import socket

from exclusive import CLIENTS, RECORD, check


async def run(owners, requests, reset):
    # The clients of each worker that has started.
    clients = {}
    attempts = 0
    answered = 0

    async def connect(*_, **__):
        nonlocal attempts
        attempts += 1
        late = [index for index in range(owners) if index not in clients]
        index = late[0] if late and attempts <= CLIENTS else random.randrange(owners)
        if index not in clients:
            raise ConnectionRefusedError
        ours, theirs = socket.socketpair()
        clients[index].put_nowait(await asyncio.open_connection(sock=theirs))
        return await asyncio.open_connection(sock=ours)

    async def worker(index):
        nonlocal answered
        upstream, to_upstream = await asyncio.open_connection("127.0.0.1", 7008)
        to_upstream.write(bytes([index]) * RECORD)
        await upstream.readexactly(RECORD)
        clients[index] = asyncio.Queue()
        while answered < requests and (client := await clients[index].get()):
            reader, writer = client
            writer.write(bytes([index]))
            record = await reader.readexactly(RECORD)
            if record.startswith(b"reset"):
                echo, to_echo = await asyncio.open_connection("127.0.0.1", 7008)
                to_echo.write(b"echo".ljust(RECORD))
                await echo.readexactly(RECORD)
                to_echo.close()
            to_upstream.write(record)
            writer.write(await upstream.readexactly(RECORD))
            assert await reader.read(1) == b""
            writer.close()
            answered += 1
            if answered == requests:
                for queue in clients.values():
                    queue.put_nowait(None)
        to_upstream.close()

    async with asyncio.TaskGroup() as tasks:
        tasks.create_task(check("127.0.0.1", "127.0.0.1", owners, requests, reset, connect))
        # Give the echo server time to listen.
        await asyncio.sleep(0.1)
        for index in range(owners):
            tasks.create_task(worker(index))
    assert answered == requests and attempts >= requests + CLIENTS


for owners in 2, 4:
    for reset in False, True:
        asyncio.run(asyncio.wait_for(run(owners, 64, reset), timeout=20))
print("ok with 2 and 4 owners, with a reset and without")
