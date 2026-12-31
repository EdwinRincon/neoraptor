"""Sends one Ethernet frame, given in hexadecimal, exactly as it is.

Rust's standard library has no raw sockets. Rewriting frames with nftables is not possible
either: newer kernels refuse it in a user namespace.
"""

import socket
import sys

interface, frame = sys.argv[1:]
with socket.socket(socket.AF_PACKET, socket.SOCK_RAW) as sender:
    sender.bind((interface, 0))
    sender.send(bytes.fromhex(frame))
