#!/usr/bin/env python3
"""Checks a recording by Android's screenrecord, for container-boot.sh: container-record.py FILE.

The file is a whole MP4 with an H.264 track of several frames that aren't empty.
"""
import struct
import sys


def boxes(data):
    """The boxes in `data`, as pairs of a name and what it holds."""
    at = 0
    while at + 8 <= len(data):
        size, name = struct.unpack_from(">I4s", data, at)
        head = 8
        if size == 1:
            size, head = struct.unpack_from(">Q", data, at + 8)[0], 16
        size = size or len(data) - at
        if size < head:
            break
        yield name.decode("latin1"), data[at + head : at + size]
        at += size


def inside(data, *path):
    for name in path:
        data = next((held for found, held in boxes(data) if found == name), b"")
    return data


try:
    with open(sys.argv[1], "rb") as file:
        movie = file.read()
except OSError as error:
    sys.exit(f"::error::no recording: {error}")
tables = [inside(held, "mdia", "minf", "stbl") for name, held in boxes(inside(movie, "moov")) if name == "trak"]
video = next((t for t in tables if b"avc1" in inside(t, "stsd")), b"")
sizes = inside(video, "stsz")
frames = struct.unpack_from(">I", sizes, 8)[0] if len(sizes) >= 12 else 0
print(f"a recording of {len(movie)} bytes and {frames} frames")
if frames < 5 or len(movie) < 20_000:
    sys.exit("::error::the recording is empty or has no H.264 frames")
