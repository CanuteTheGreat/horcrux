#!/usr/bin/env python3
"""mklog.py OUT.log SBSTATE [SBAT_LEVEL]: a crypto-agile TCG event log for PCR 7 like the one a real firmware + shim leaves (config events, separator, shim's SbatLevel),
and the SHA-256 digests to extend into a software TPM in the same order. Prints the digests, one per line."""
import hashlib, struct, sys

out, sb = sys.argv[1], sys.argv[2]
level = sys.argv[3].encode().decode("unicode_escape").encode() if len(sys.argv) > 3 and sys.argv[3] != "none" else None
SHIM = bytes([0x50, 0xab, 0x5d, 0x60, 0x46, 0xe0, 0x00, 0x43, 0xab, 0xb6, 0x3d, 0xd8, 0x10, 0xdd, 0x8b, 0x23])


def var(guid, name, data):
    u = name.encode("utf-16-le")
    return guid + struct.pack("<QQ", len(name), len(data)) + u + data


events = [
    (7, 0x80000001, var(bytes([1]) * 16, "SecureBoot", b"\x01")),
    (7, 0x80000001, var(bytes([2]) * 16, "db", ("keys-" + sb).encode())),
    (7, 4, b"\0\0\0\0"),
]
if level is not None:
    events.append((7, 0x800000e0, var(SHIM, "SbatLevel", level)))
hd = b"Spec ID Event03\0" + struct.pack("<IBBBB", 0, 0, 2, 0, 2) + struct.pack("<I", 2) + struct.pack("<HHHH", 4, 20, 0x0b, 32) + b"\0"
log = struct.pack("<II", 0, 3) + b"\0" * 20 + struct.pack("<I", len(hd)) + hd
for pcr, t, data in events:
    d = hashlib.sha256(data).digest()
    log += struct.pack("<III", pcr, t, 2) + struct.pack("<H", 4) + b"\0" * 20 + struct.pack("<H", 0x0b) + d + struct.pack("<I", len(data)) + data
    print(d.hex())
open(out, "wb").write(log)
