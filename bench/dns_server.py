#!/usr/bin/env python3
"""Answer DNS queries over UDP for a small zone, logging each: python3 -I bench/dns_server.py IPV4 IPV6

Listens on port 53 of every address, of both families, and answers as a recursive server would for `test.`:
- service.test: A IPV4, AAAA IPV6;
- alias.test: an alias (CNAME) of service.test, with its addresses;
- v4only.test: A IPV4, and no IPv6 address;
- any other name: no such name.

Each answer is sent from the address its query came to. Negative answers carry the zone's SOA record, so that they may be remembered for a minute. Each query is logged on a line of its own, `query NAME TYPE`, as it comes. Binding port 53 needs root, or a user and network namespace of its own.
"""

import ipaddress
import socket
import struct
import sys

A, CNAME, SOA, AAAA = 1, 5, 6, 28
NAMES = {1: "A", 28: "AAAA"}


def encode(name):
    return b"".join(bytes([len(label)]) + label.encode() for label in name.split(".")) + b"\0"


def record(owner, kind, ttl, data):
    return owner + struct.pack("!HHIH", kind, 1, ttl, len(data)) + data


def answer(query, ipv4, ipv6):
    (identifier,) = struct.unpack("!H", query[:2])
    # The question: labels, then its type and class; queries are not compressed.
    offset, labels = 12, []
    while query[offset]:
        length = query[offset]
        labels.append(query[offset + 1 : offset + 1 + length].decode().lower())
        offset += 1 + length
    kind, _ = struct.unpack("!HH", query[offset + 1 : offset + 5])
    question = query[12 : offset + 5]
    name = ".".join(labels)
    print(f"query {name} {NAMES.get(kind, kind)}", flush=True)
    # The question's name, by a pointer to it.
    pointer = b"\xc0\x0c"
    data = {A: ipv4.packed, AAAA: ipv6.packed}
    answers, code = [], 0
    if name == "service.test":
        answers = [record(pointer, kind, 300, data[kind])] if kind in data else []
    elif name == "alias.test":
        answers = [record(pointer, CNAME, 300, encode("service.test"))]
        if kind in data:
            answers.append(record(encode("service.test"), kind, 300, data[kind]))
    elif name == "v4only.test":
        answers = [record(pointer, A, 300, ipv4.packed)] if kind == A else []
    else:
        code = 3
    authority = []
    if not answers:
        soa = encode("ns.test") + encode("admin.test") + struct.pack("!IIIII", 1, 7200, 3600, 1_209_600, 60)
        authority = [record(encode("test"), SOA, 60, soa)]
    # A response, recursion desired and available.
    header = struct.pack("!HHHHHH", identifier, 0x8180 | code, 1, len(answers), len(authority), 0)
    return header + question + b"".join(answers) + b"".join(authority)


def main():
    ipv4, ipv6 = ipaddress.IPv4Address(sys.argv[1]), ipaddress.IPv6Address(sys.argv[2])
    sock = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
    sock.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_V6ONLY, 0)
    # Each answer from the address its query was sent to, as a client expects (RFC 5452), rather than the one Linux would choose.
    sock.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_RECVPKTINFO, 1)
    sock.bind(("::", 53))
    print("listening", flush=True)
    while True:
        query, ancillary, _, peer = sock.recvmsg(2048, socket.CMSG_SPACE(20))
        info = [(level, kind, data) for level, kind, data in ancillary if kind == socket.IPV6_PKTINFO]
        sock.sendmsg([answer(query, ipv4, ipv6)], info, 0, peer)


if __name__ == "__main__":
    main()
