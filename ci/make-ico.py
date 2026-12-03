#!/usr/bin/env python3
"""make-ico.py OUT.ico PNG... : a Windows icon holding the given PNG images
as they are (PNG-compressed ICO entries, Windows Vista and newer), e.g. the
branding/horcrux-mark-*.png scales for the Horcrux Console MSI's Start menu
shortcut and Programs and Features entry. Standard library only."""
import struct
import sys


def png_size(data):
    if data[:8] != b"\x89PNG\r\n\x1a\n" or data[12:16] != b"IHDR":
        raise SystemExit("not a PNG")
    return struct.unpack(">II", data[16:24])


def main():
    out, pngs = sys.argv[1], sys.argv[2:]
    if not pngs:
        raise SystemExit(__doc__)
    imgs = sorted((open(p, "rb").read() for p in pngs), key=lambda d: png_size(d)[0])
    head = struct.pack("<HHH", 0, 1, len(imgs))
    off = 6 + 16 * len(imgs)
    dirs, body = b"", b""
    for d in imgs:
        w, h = png_size(d)
        if w > 256 or h > 256:
            raise SystemExit(f"{w}x{h}: an icon entry is at most 256x256")
        dirs += struct.pack("<BBBBHHII", w % 256, h % 256, 0, 0, 1, 32, len(d), off + len(body))
        body += d
    open(out, "wb").write(head + dirs + body)


if __name__ == "__main__":
    main()
