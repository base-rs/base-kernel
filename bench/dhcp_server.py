#!/usr/bin/env python3
"""Answer DHCP as Google Compute Engine's network does: python3 -I bench/dhcp_server.py INTERFACE ADDRESS ROUTER

Offers and acknowledges ADDRESS with a /32 mask, so that every destination, the router included, is off the interface's network; ROUTER as the router; 169.254.169.254, the metadata server, as the DNS server and as the server's identifier; an MTU of 1460, the default of GCP's networks; and a lease of a day. Replies go by broadcast on INTERFACE, as clients that have no address yet ask. Each message received is logged, `discover`, `request` and so on. Binding port 67 and the interface needs root, or a user and network namespace of its own.
"""

import ipaddress
import socket
import struct
import sys

SERVER = ipaddress.IPv4Address("169.254.169.254")
KINDS = {1: "discover", 3: "request", 4: "decline", 7: "release", 8: "inform"}
OFFER, ACK, NAK = 2, 5, 6


def options(message):
    """The options of a message, after its fixed part and the magic cookie."""
    found, offset = {}, 240
    while offset < len(message) and message[offset] != 255:
        code = message[offset]
        if code == 0:
            offset += 1
            continue
        length = message[offset + 1]
        found[code] = message[offset + 2 : offset + 2 + length]
        offset += 2 + length
    return found


def reply(request, kind, address, router):
    """The reply of `kind` to `request`, granting `address`."""
    message = bytearray(240)
    message[0] = 2
    message[1], message[2] = 1, 6
    message[4:8] = request[4:8]
    # Broadcast, as asked, and the client's hardware address.
    message[10:12] = request[10:12]
    # A refusal grants no address (RFC 2131, section 4.3.2).
    message[16:20] = address.packed if kind != NAK else bytes(4)
    message[28:44] = request[28:44]
    message[236:240] = b"\x63\x82\x53\x63"
    def option(code, value):
        message.extend(bytes([code, len(value)]) + value)
    option(53, bytes([kind]))
    option(54, SERVER.packed)
    if kind != NAK:
        option(1, ipaddress.IPv4Address("255.255.255.255").packed)
        option(3, router.packed)
        option(6, SERVER.packed)
        option(26, struct.pack("!H", 1460))
        option(51, struct.pack("!I", 86_400))
    message.append(255)
    return bytes(message)


def main():
    interface = sys.argv[1]
    address, router = ipaddress.IPv4Address(sys.argv[2]), ipaddress.IPv4Address(sys.argv[3])
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_BINDTODEVICE, interface.encode())
    sock.bind(("0.0.0.0", 67))
    print("listening", flush=True)
    while True:
        message, _ = sock.recvfrom(2048)
        if len(message) < 240 or message[0] != 1:
            continue
        found = options(message)
        kind = found.get(53, b"\0")[0]
        print(KINDS.get(kind, f"message {kind}"), flush=True)
        if kind == 1:
            answer = OFFER
        elif kind == 3:
            requested = found.get(50) or message[12:16]
            answer = ACK if requested == address.packed else NAK
        else:
            continue
        sock.sendto(reply(message, answer, address, router), ("255.255.255.255", 68))


if __name__ == "__main__":
    main()
