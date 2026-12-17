#!/usr/bin/env python3
"""Echo bytes through a TCP echo server: bulk_echo.py ADDRESS BYTES [PORT].

Writes BYTES on one connection while reading them back, and checks that every byte returns intact; prints how long it took. Exits with status 1 if any did not.
"""

import socket
import sys
import threading
import time


def main():
    address, total = sys.argv[1], int(sys.argv[2])
    port = int(sys.argv[3]) if len(sys.argv) > 3 else 7
    data = bytes(index % 251 for index in range(total))
    connection = socket.create_connection((address, port), timeout=60)
    start = time.monotonic()
    sender = threading.Thread(target=connection.sendall, args=(data,))
    sender.start()
    received = bytearray()
    while len(received) < total:
        chunk = connection.recv(1 << 20)
        if not chunk:
            break
        received += chunk
    elapsed = time.monotonic() - start
    sender.join()
    connection.close()
    if bytes(received) != data:
        print(f"{len(received)} of {total} bytes came back, {'intact' if data.startswith(received) else 'changed'}")
        sys.exit(1)
    print(f"{total} bytes echoed intact in {elapsed * 1000:.0f} ms, {total / elapsed / 1e6:.1f} MB/s")


main()
