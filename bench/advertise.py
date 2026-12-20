#!/usr/bin/env python3
"""Send an IPv6 router advertisement on an interface, as a router would: python3 -I bench/advertise.py INTERFACE PREFIX|managed

Advertises PREFIX, a /64 such as 2001:db8:1::, on the link and for addresses, from this host's link-local address, with a router lifetime of 30 minutes and a DNS server, PREFIX::53. With `managed` instead, advertises as Google Compute Engine's network does: addresses come from DHCPv6 (the M flag), the MTU is 1460, and there is no prefix or DNS server, so that only DHCPv6 can give the guest an address. Needs a raw socket, so root, or a user and network namespace of its own; the kernel fills in the checksum.
"""

import ipaddress
import socket
import struct
import sys


def managed():
    # Hop limit 64, addresses from DHCPv6, router lifetime 1800 s; then the MTU.
    return struct.pack("!BBHBBHII", 134, 0, 0, 64, 0x80, 1800, 0, 0) + struct.pack("!BBHI", 5, 1, 0, 1460)


def advertisement(prefix):
    # Hop limit 64, no flags, router lifetime 1800 s, reachable time and retransmit timer unspecified.
    message = struct.pack("!BBHBBHII", 134, 0, 0, 64, 0, 1800, 0, 0)
    # Prefix information: /64, on the link and for addresses, valid a day, preferred four hours.
    message += struct.pack("!BBBBIII", 3, 4, 64, 0xC0, 86_400, 14_400, 0) + prefix.packed
    # Recursive DNS server: one, for ten minutes.
    server = ipaddress.IPv6Address(int(prefix) + 0x53)
    message += struct.pack("!BBHI", 25, 3, 0, 600) + server.packed
    return message


def main():
    interface = sys.argv[1]
    message = managed() if sys.argv[2] == "managed" else advertisement(ipaddress.IPv6Address(sys.argv[2]))
    index = socket.if_nametoindex(interface)
    sock = socket.socket(socket.AF_INET6, socket.SOCK_RAW, socket.IPPROTO_ICMPV6)
    sock.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_MULTICAST_HOPS, 255)
    sock.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_MULTICAST_IF, index)
    sock.sendto(message, ("ff02::1", 0, 0, index))


if __name__ == "__main__":
    main()
