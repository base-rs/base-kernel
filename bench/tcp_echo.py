#!/usr/bin/env python3
"""Check a TCP echo server: tcp_echo.py ADDRESS [PORT] [MIB].

Three checks, each of which must return every byte intact: request and reply exchanges of varying sizes on one connection, timing their round trips; many connections at once, each echoing its own data; and a bulk transfer of MIB mebibytes, 64 unless given, written and read concurrently, timing its throughput, which fails if either direction makes no progress for `STALL` seconds, however long the whole takes, so that a slow path, as to a cloud far away, passes. Exits with status 1 on any failure.
"""

import concurrent.futures
import hashlib
import os
import select
import socket
import statistics
import sys
import threading
import time


def receive_exactly(connection, length):
    chunks = []
    while length:
        chunk = connection.recv(min(length, 1 << 20))
        if not chunk:
            raise EOFError("the server closed the connection early")
        chunks.append(chunk)
        length -= len(chunk)
    return b"".join(chunks)


def connect(address, port):
    connection = socket.create_connection((address, port), timeout=10)
    connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    return connection


def exchanges(address, port, count):
    """Request and reply on one connection, of sizes up to several segments; returns the round trips."""
    round_trips = []
    with connect(address, port) as connection:
        for sequence in range(count):
            size = 1 + (sequence * 997) % 9000
            payload = bytes((sequence + index) % 256 for index in range(size))
            start = time.perf_counter()
            connection.sendall(payload)
            if receive_exactly(connection, size) != payload:
                raise ValueError(f"exchange {sequence} came back changed")
            round_trips.append(time.perf_counter() - start)
        connection.shutdown(socket.SHUT_WR)
        if connection.recv(1) != b"":
            raise ValueError("the server sent more than it was sent")
    return round_trips


def one_of_many(address, port, index):
    payload = os.urandom(64 * 1024 + index)
    with connect(address, port) as connection:
        sender = threading.Thread(target=connection.sendall, args=(payload,))
        sender.start()
        echoed = receive_exactly(connection, len(payload))
        sender.join()
    if echoed != payload:
        raise ValueError(f"connection {index} came back changed")


# The longest either direction of the bulk transfer may go without progress.
STALL = 10


def wait(connection, writing, failures):
    """Wait until `connection` is ready to write, or to read, failing after `STALL` seconds, or at once, with its error, once the other direction has failed."""
    for _ in range(STALL * 10):
        if failures:
            raise failures[0]
        ready = select.select([], [connection], [], 0.1) if writing else select.select([connection], [], [], 0.1)
        if any(ready):
            return
    raise TimeoutError(f"no progress {'sending' if writing else 'receiving'} for {STALL} s")


def bulk(address, port, length):
    """Write `length` bytes while reading the echo; returns the seconds taken."""
    payload = os.urandom(length)
    with connect(address, port) as connection:
        # Without a total timeout: each direction waits for progress instead.
        connection.setblocking(False)
        failures = []

        def send():
            view = memoryview(payload)
            try:
                while view:
                    wait(connection, True, receiving)
                    try:
                        view = view[connection.send(view[: 1 << 20]) :]
                    except BlockingIOError:
                        pass
                connection.shutdown(socket.SHUT_WR)
            except Exception as error:
                failures.append(error)

        receiving = []
        start = time.perf_counter()
        # A daemon, so that a failed receive does not keep the process waiting for it.
        sender = threading.Thread(target=send, daemon=True)
        sender.start()
        digest = hashlib.sha256()
        received = 0
        try:
            while True:
                wait(connection, False, failures)
                try:
                    chunk = connection.recv(1 << 20)
                except BlockingIOError:
                    continue
                if not chunk:
                    break
                digest.update(chunk)
                received += len(chunk)
        except Exception as error:
            receiving.append(error)
            raise
        sender.join()
        if failures:
            raise failures[0]
        elapsed = time.perf_counter() - start
    if received != length or digest.digest() != hashlib.sha256(payload).digest():
        raise ValueError(f"the bulk transfer came back changed: {received} of {length} bytes")
    return elapsed


def main():
    address = sys.argv[1]
    port = int(sys.argv[2]) if len(sys.argv) > 2 else 7
    mebibytes = int(sys.argv[3]) if len(sys.argv) > 3 else 64
    try:
        round_trips = sorted(exchanges(address, port, 500))
        median = statistics.median(round_trips) * 1e6
        tail = round_trips[int(len(round_trips) * 0.99)] * 1e6
        print(f"500 exchanges intact; round trip median {median:.0f} µs, p99 {tail:.0f} µs")
        with concurrent.futures.ThreadPoolExecutor(max_workers=32) as pool:
            list(pool.map(lambda index: one_of_many(address, port, index), range(64)))
        print("64 connections, 32 at a time, intact")
        length = mebibytes << 20
        elapsed = bulk(address, port, length)
        print(f"{length >> 20} MiB echoed intact in {elapsed:.2f} s: {length / elapsed / 1e6:.0f} MB/s each way")
    except Exception as error:
        print(f"failed: {error!r}")
        sys.exit(1)


if __name__ == "__main__":
    main()
