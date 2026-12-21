#!/usr/bin/env python3
"""Send UDP datagrams to an echo server and check every reply: udp_echo.py ADDRESS [COUNT] [PORT] [MTU].

Each datagram carries its sequence number and a payload of varying size, up to the largest that fits in one unfragmented packet of the path's MTU, 1500 bytes unless given, over IPv4 or, for an address with colons, IPv6; each must come back intact, from the server's address, within a second. A reply that comes later is set aside, not taken for the next datagram's, and said, with how late it was; as is a second reply to one already answered. Prints the round trips' median and 99th percentile, and the datagrams that failed, and exits with status 1 on any loss, lateness or mismatch.
"""

import ipaddress
import socket
import statistics
import sys
import time

# The headers before a payload: IPv4's or IPv6's, and UDP's.
HEADERS = {socket.AF_INET: 28, socket.AF_INET6: 48}


def main():
    address = sys.argv[1]
    count = int(sys.argv[2]) if len(sys.argv) > 2 else 1000
    port = int(sys.argv[3]) if len(sys.argv) > 3 else 7
    mtu = int(sys.argv[4]) if len(sys.argv) > 4 else 1500
    family = socket.AF_INET6 if ":" in address else socket.AF_INET
    server = ipaddress.ip_address(address.split("%")[0])
    largest = mtu - HEADERS[family]
    client = socket.socket(family, socket.SOCK_DGRAM)
    round_trips = []
    failures = 0
    # When each datagram was sent, for a late reply's lateness; and the late, the lost and the mismatched.
    sent = {}
    late = {}
    answered = set()
    duplicated = []
    lost = []
    mismatched = []
    for sequence in range(count):
        payload = sequence.to_bytes(8, "big") + bytes((sequence + index) % 256 for index in range(size(sequence, largest) - 8))
        start = time.perf_counter()
        sent[sequence] = start
        client.sendto(payload, (address, port))
        while True:
            remaining = start + 1.0 - time.perf_counter()
            if remaining <= 0:
                reply = None
                break
            client.settimeout(remaining)
            try:
                reply, source = client.recvfrom(65536)
            except TimeoutError:
                reply = None
                break
            number = int.from_bytes(reply[:8], "big")
            # An earlier datagram's reply, come again, or late.
            if len(reply) >= 8 and number < sequence and number in sent:
                if number in answered or number in late:
                    duplicated.append(number)
                else:
                    late[number] = time.perf_counter() - sent[number]
                continue
            break
        if reply is None:
            failures += 1
            lost.append(sequence)
            continue
        elapsed = time.perf_counter() - start
        # IPv6's source carries its flow and scope too, the scope apart from its address; and an address may be written more than one way, `::` or zeros.
        if reply != payload or ipaddress.ip_address(source[0].split("%")[0]) != server or source[1] != port:
            failures += 1
            mismatched.append(sequence)
            continue
        answered.add(sequence)
        round_trips.append(elapsed)
    # Replies still to come, a second at most after the last datagram.
    client.settimeout(1.0)
    try:
        while True:
            reply, _ = client.recvfrom(65536)
            number = int.from_bytes(reply[:8], "big")
            if number in answered or number in late:
                duplicated.append(number)
            elif number in sent:
                late[number] = time.perf_counter() - sent[number]
    except TimeoutError:
        pass
    never = [sequence for sequence in lost if sequence not in late]
    if never:
        print(f"never answered: {never}")
    if late:
        print("answered late: " + ", ".join(f"{number} ({size(number, largest)} bytes) after {seconds * 1000:.0f} ms" for number, seconds in sorted(late.items())))
    if duplicated:
        print(f"answered twice: {duplicated}")
    if mismatched:
        print(f"mismatched: {mismatched}")
    round_trips.sort()
    if round_trips:
        median = statistics.median(round_trips) * 1e6
        tail = round_trips[min(len(round_trips) - 1, int(len(round_trips) * 0.99))] * 1e6
        print(f"{len(round_trips)} of {count} datagrams echoed intact; round trip median {median:.0f} µs, p99 {tail:.0f} µs")
    print(f"{failures} lost or mismatched")
    sys.exit(1 if failures else 0)


def size(sequence, largest):
    """The size of datagram `sequence`'s payload."""
    return 8 + (sequence * 37) % (largest - 8)


if __name__ == "__main__":
    main()
