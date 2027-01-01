#!/usr/bin/env python3
"""A linker fork shares the compiler heap but also allocates private pages."""
import os
from pathlib import Path
import runpy
import socket

tree_anon = runpy.run_path(str(Path(__file__).with_name("rustc-peak.py")))["tree_anon"]
mib = 1024 * 1024
shared = bytearray(64 * mib)
shared[::4096] = b"x" * (len(shared) // 4096)
parent, child = socket.socketpair()
pid = os.fork()
if pid == 0:
    parent.close()
    private = bytearray(32 * mib)
    private[::4096] = b"y" * (len(private) // 4096)
    child.sendall(b"1")
    child.recv(1)
    os._exit(0)

child.close()
try:
    assert parent.recv(1) == b"1"
    total = tree_anon(os.getpid())
    print("shared 64 MiB, private 32 MiB, tree bytes", total)
    assert 92 * mib <= total < 140 * mib, total
finally:
    parent.close()
    os.waitpid(pid, 0)
