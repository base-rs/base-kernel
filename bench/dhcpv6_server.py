#!/usr/bin/env python3
"""Answer DHCPv6 as Google Compute Engine's network does: python3 -I bench/dhcpv6_server.py INTERFACE ADDRESS DNS [PREFERRED VALID] [--unreliable]

Leases ADDRESS to every client that asks for an address (an IA_NA), preferred and valid for PREFERRED and VALID seconds, a day each unless given, with T1 and T2 of half and four fifths of the preferred lifetime, naming DNS as the DNS server; answers an Information-Request with DNS alone, and a Decline with success; and refuses to renew or rebind any other address, with NoBinding. Requests, Renews and Declines for another server, or for none, and Solicits and Rebinds for any, are ignored. With `--unreliable`, the first Renew is answered with UnspecFail, which a client must survive. Listens on the servers' group, ff02::1:2, on INTERFACE, and answers each client at the link-local address it sent from. Each message received is logged, `solicit`, `request` and so on, and each failure sent, `unspecfail`. Binding port 547 needs root, or a user and network namespace of its own.
"""

import ipaddress
import socket
import struct
import sys

KINDS = {1: "solicit", 3: "request", 4: "confirm", 5: "renew", 6: "rebind", 8: "release", 9: "decline", 11: "information-request"}
ADVERTISE, REPLY = 2, 7
CLIENT, SERVER, IA_NA, IAADDR, STATUS, DNS = 1, 2, 3, 5, 13, 23
UNSPEC_FAIL, NO_BINDING = 1, 3
# The server's identifier: DUID-LL of a made-up link address.
DUID = bytes([0, 3, 0, 1, 0x42, 0x01, 0x0A, 0x80, 0x00, 0x01])


def options(data):
    """The options in `data`, as (code, value) pairs."""
    found, offset = [], 0
    while offset + 4 <= len(data):
        code, length = struct.unpack_from("!HH", data, offset)
        found.append((code, data[offset + 4 : offset + 4 + length]))
        offset += 4 + length
    return found


def option(code, value):
    return struct.pack("!HH", code, len(value)) + value


def answer(message, address, dns, lifetimes, fail):
    """The answer to `message`, if it gets one: with UnspecFail, if `fail`."""
    kind, transaction = message[0], message[1:4]
    found = options(message[4:])
    client = next((value for code, value in found if code == CLIENT), None)
    server = next((value for code, value in found if code == SERVER), None)
    association = next((value for code, value in found if code == IA_NA), None)
    if client is None:
        return None
    # Those addressed to a server must be addressed to this one, and those to any must name none (RFC 8415, section 16).
    if kind in (3, 5, 9) and server != DUID or kind in (1, 6) and server is not None:
        return None
    reply = bytes([ADVERTISE if kind == 1 else REPLY]) + transaction + option(CLIENT, client) + option(SERVER, DUID)
    if fail:
        return reply + option(STATUS, struct.pack("!H", UNSPEC_FAIL) + b"try again")
    if kind == 9:
        return reply + option(STATUS, struct.pack("!H", 0))
    preferred, valid = lifetimes
    if kind in (1, 3, 5, 6) and association is not None:
        iaid = association[:4]
        asked = [value[:16] for code, value in options(association[12:]) if code == IAADDR]
        if kind in (5, 6) and asked and asked[0] != address.packed:
            # Not this server's to extend.
            inner = option(STATUS, struct.pack("!H", NO_BINDING) + b"not leased here")
            reply += option(IA_NA, iaid + struct.pack("!II", 0, 0) + inner)
        else:
            leased = option(IAADDR, address.packed + struct.pack("!II", preferred, valid))
            reply += option(IA_NA, iaid + struct.pack("!II", preferred // 2, preferred * 4 // 5) + leased)
    elif kind != 11:
        return None
    return reply + option(DNS, dns.packed)


def main():
    unreliable = "--unreliable" in sys.argv
    arguments = [argument for argument in sys.argv[1:] if argument != "--unreliable"]
    interface = arguments[0]
    address, dns = ipaddress.IPv6Address(arguments[1]), ipaddress.IPv6Address(arguments[2])
    lifetimes = (int(arguments[3]), int(arguments[4])) if len(arguments) > 4 else (86_400, 86_400)
    index = socket.if_nametoindex(interface)
    sock = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_BINDTODEVICE, interface.encode())
    group = socket.inet_pton(socket.AF_INET6, "ff02::1:2") + struct.pack("@I", index)
    sock.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_JOIN_GROUP, group)
    sock.bind(("::", 547))
    print("listening", flush=True)
    while True:
        message, sender = sock.recvfrom(2048)
        if len(message) < 4:
            continue
        print(KINDS.get(message[0], f"message {message[0]}"), flush=True)
        fail = unreliable and message[0] == 5
        reply = answer(message, address, dns, lifetimes, fail)
        if reply is not None:
            sock.sendto(reply, sender)
            if fail:
                print("unspecfail", flush=True)
                unreliable = False


if __name__ == "__main__":
    main()
