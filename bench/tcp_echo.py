#!/usr/bin/env python3
"""Check a TCP echo server: tcp_echo.py ADDRESS [PORT].

Three checks, each of which must return every byte intact: request and reply exchanges of varying sizes on one connection, timing their round trips; many connections at once, each echoing its own data; and a bulk transfer of several megabytes, written and read concurrently, timing its throughput. Exits with status 1 on any failure.
"""

import concurrent.futures
import hashlib
import os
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


def bulk(address, port, length):
    """Write `length` bytes while reading the echo; returns the seconds taken."""
    payload = os.urandom(length)
    with connect(address, port) as connection:
        start = time.perf_counter()
        sender = threading.Thread(target=lambda: (connection.sendall(payload), connection.shutdown(socket.SHUT_WR)))
        sender.start()
        digest = hashlib.sha256()
        received = 0
        while True:
            chunk = connection.recv(1 << 20)
            if not chunk:
                break
            digest.update(chunk)
            received += len(chunk)
        sender.join()
        elapsed = time.perf_counter() - start
    if received != length or digest.digest() != hashlib.sha256(payload).digest():
        raise ValueError(f"the bulk transfer came back changed: {received} of {length} bytes")
    return elapsed


def main():
    address = sys.argv[1]
    port = int(sys.argv[2]) if len(sys.argv) > 2 else 7
    try:
        round_trips = sorted(exchanges(address, port, 500))
        median = statistics.median(round_trips) * 1e6
        tail = round_trips[int(len(round_trips) * 0.99)] * 1e6
        print(f"500 exchanges intact; round trip median {median:.0f} µs, p99 {tail:.0f} µs")
        with concurrent.futures.ThreadPoolExecutor(max_workers=32) as pool:
            list(pool.map(lambda index: one_of_many(address, port, index), range(64)))
        print("64 connections, 32 at a time, intact")
        length = 64 << 20
        elapsed = bulk(address, port, length)
        print(f"{length >> 20} MiB echoed intact in {elapsed:.2f} s: {length / elapsed / 1e6:.0f} MB/s each way")
    except Exception as error:
        print(f"failed: {error!r}")
        sys.exit(1)


if __name__ == "__main__":
    main()
