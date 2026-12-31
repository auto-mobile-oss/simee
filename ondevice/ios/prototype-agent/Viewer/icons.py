#!/usr/bin/env python3
"""Writes plain icons into an .app: `icons.py APP [NAME]`, the viewer template's unless NAME says another.
A prototype's own app replaces the template's."""

import struct
import sys
import zlib

COLOR = (0x2E, 0x59, 0xBF)


def png(size: int) -> bytes:
    def chunk(kind: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    rows = (b"\0" + bytes(COLOR) * size) * size
    head = struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", head) + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b"")


PREFIX = sys.argv[2] if len(sys.argv) > 2 else "PrototypeViewerIcon"

for name, side in (
    ("60x60@2x", 120),
    ("60x60@3x", 180),
    ("76x76@2x~ipad", 152),
    ("83.5x83.5@2x~ipad", 167),
):
    with open(f"{sys.argv[1]}/{PREFIX}{name}.png", "wb") as f:
        f.write(png(side))
