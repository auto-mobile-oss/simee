#!/usr/bin/env python3
"""Whether a screenshot shows anything: `png-drawn.py <png> <least bytes> [<like png>]` exits 0 when
the file is a whole 8-bit PNG over that size and not one solid color, and, with a third argument,
shows what that one does: at most 1 pixel in 100 differs (a clock, a status icon)."""
import struct
import sys
import zlib


def rows(d: bytes):
    """Each row's pixels, unfiltered, with the bytes a pixel takes."""
    if d[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("not a PNG")
    w, h, depth, kind = struct.unpack(">IIBB", d[16:26])
    bpp = {0: 1, 2: 3, 4: 2, 6: 4}[kind] * depth // 8
    data, i = b"", 8
    while i < len(d):
        n, name = struct.unpack(">I4s", d[i : i + 8])
        data += d[i + 8 : i + 8 + n] if name == b"IDAT" else b""
        i += 12 + n
    raw, stride = zlib.decompress(data), w * bpp
    prev = bytearray(stride)
    for y in range(h):
        at = y * (stride + 1)
        f, line = raw[at], bytearray(raw[at + 1 : at + 1 + stride])
        for x in range(stride) if f else ():
            a, b = line[x - bpp] if x >= bpp else 0, prev[x]
            c = prev[x - bpp] if x >= bpp else 0
            if f == 4:
                p = a + b - c
                near = min((abs(p - a), 0, a), (abs(p - b), 1, b), (abs(p - c), 2, c))
                a = near[2]
            line[x] = (line[x] + (a if f in (1, 4) else b if f == 2 else (a + b) // 2)) & 255
        yield line, bpp
        prev = line


def differing(a: bytes, b: bytes) -> float:
    """The share of pixels that differ by more than 8 in some color; one may have alpha and the other not."""
    if a[16:24] != b[16:24]:
        return 1.0
    other = total = 0
    for (x, p), (y, q) in zip(rows(a), rows(b)):
        total += len(x) // p
        if x != y:
            other += sum(any(abs(x[i * p + k] - y[i * q + k]) > 8 for k in range(min(p, q, 3))) for i in range(len(x) // p))
    return other / total


def main() -> int:
    path, least = sys.argv[1], int(sys.argv[2])
    with open(path, "rb") as f:
        d = f.read()
    try:
        first = None
        for line, bpp in rows(d):
            first = first or bytes(line[:bpp])
            if line != first * (len(line) // bpp):
                print(f"{path}: {len(d)} bytes, drawn")
                break
        else:
            print(f"{path}: {len(d)} bytes, one solid color")
            return 1
        if len(sys.argv) > 3:
            with open(sys.argv[3], "rb") as f:
                share = differing(d, f.read())
            print(f"{path}: {share:.2%} of its pixels differ from {sys.argv[3]}")
            if share > 0.01:
                return 1
        return 0 if len(d) > least else 1
    except (ValueError, KeyError, IndexError, struct.error, zlib.error) as e:
        print(f"{path}: {len(d)} bytes, unreadable: {e}")
    return 1


if __name__ == "__main__":
    sys.exit(main())
