#!/usr/bin/env python3
"""Send UDP datagrams to an echo server and check every reply: udp_echo.py ADDRESS [COUNT] [PORT].

Each datagram carries its sequence number and a payload of varying size, up to the largest that fits in one unfragmented frame; each must come back intact, from the server's address. Prints the round trips' median and 99th percentile, and exits with status 1 on any loss or mismatch.
"""

import socket
import statistics
import sys
import time

LARGEST = 1472


def main():
    address = sys.argv[1]
    count = int(sys.argv[2]) if len(sys.argv) > 2 else 1000
    port = int(sys.argv[3]) if len(sys.argv) > 3 else 7
    client = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    client.settimeout(1.0)
    round_trips = []
    failures = 0
    for sequence in range(count):
        size = 8 + (sequence * 37) % (LARGEST - 8)
        payload = sequence.to_bytes(8, "big") + bytes((sequence + index) % 256 for index in range(size - 8))
        start = time.perf_counter()
        client.sendto(payload, (address, port))
        try:
            reply, source = client.recvfrom(65536)
        except TimeoutError:
            failures += 1
            continue
        round_trips.append(time.perf_counter() - start)
        if reply != payload or source != (address, port):
            failures += 1
    round_trips.sort()
    if round_trips:
        median = statistics.median(round_trips) * 1e6
        tail = round_trips[min(len(round_trips) - 1, int(len(round_trips) * 0.99))] * 1e6
        print(f"{len(round_trips)} of {count} datagrams echoed intact; round trip median {median:.0f} µs, p99 {tail:.0f} µs")
    print(f"{failures} lost or mismatched")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
