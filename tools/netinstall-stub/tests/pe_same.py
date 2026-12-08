#!/usr/bin/env python3
"""pe_same.py A B: exit 0 when two PE images are identical except for the optional header CheckSum (sbattach --remove leaves the
signed image's checksum behind; everything the firmware executes and the Authenticode hash covers must match)."""
import struct
import sys


def norm(p):
    b = bytearray(open(p, "rb").read())
    off = struct.unpack_from("<I", b, 0x3C)[0]
    if b[off:off + 4] != b"PE\0\0":
        sys.exit(f"pe_same: {p} is not a PE image")
    b[off + 24 + 64:off + 24 + 68] = b"\0\0\0\0"     # OptionalHeader.CheckSum
    return bytes(b)


if norm(sys.argv[1]) != norm(sys.argv[2]):
    sys.exit(f"pe_same: {sys.argv[1]} and {sys.argv[2]} differ beyond the PE checksum")
print(f"pe_same: {sys.argv[1]} == {sys.argv[2]} (signature removed, checksum ignored)", file=sys.stderr)
