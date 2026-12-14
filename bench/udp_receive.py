#!/usr/bin/env python3
"""Count UDP datagrams arriving at ADDRESS:PORT until none arrive for IDLE seconds: udp_receive.py ADDRESS PORT [IDLE].

Datagrams carry 32-bit big-endian sequence numbers; prints how many distinct ones arrived, and writes "listening" first so that a sender can start.
"""

import socket
import sys


def main():
    address, port = sys.argv[1], int(sys.argv[2])
    idle = float(sys.argv[3]) if len(sys.argv) > 3 else 3.0
    receiver = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    # A burst arrives faster than this loop reads it, so buffer as much as the host allows (net.core.rmem_max).
    receiver.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 26)
    receiver.bind((address, port))
    print("listening", flush=True)
    receiver.settimeout(30.0)
    sequences = set()
    while True:
        try:
            payload, _ = receiver.recvfrom(65536)
        except TimeoutError:
            break
        receiver.settimeout(idle)
        if len(payload) == 4:
            sequences.add(int.from_bytes(payload, "big"))
    print(f"{len(sequences)} distinct datagrams received")


if __name__ == "__main__":
    main()
