#!/usr/bin/env python3
"""Cuts a recorded Perfetto trace down to a test fixture (docs/research/compose-trace.md).

    fixture.py <trace in> <pid> <trace out> [milliseconds]

Keeps, byte for byte: the tracing service's clock snapshots, the ftrace print events one process
wrote (and other processes' Compose sections, when the capture has any), and every track-event
packet with its track descriptors, defaults and interned names. Drops the rest: the trace's
config, system info, statistics and other processes' events. Nothing is rewritten except the
framing of the ftrace bundles the dropped events sat in. With a fourth argument only the print
events of the process's first that many milliseconds are kept (a busy app's first moments).
"""
import sys


def varint(buf, at):
    value = shift = 0
    while True:
        byte = buf[at]
        at += 1
        value |= (byte & 0x7F) << shift
        if byte < 0x80:
            return value, at
        shift += 7


def encode(value):
    out = bytearray()
    while value >= 0x80:
        out.append(value & 0x7F | 0x80)
        value >>= 7
    out.append(value)
    return bytes(out)


def fields(buf):
    """(field number, wire type, value, the field's raw bytes) for each field of a message."""
    at = 0
    while at < len(buf):
        start = at
        key, at = varint(buf, at)
        wire = key & 7
        if wire == 0:
            value, at = varint(buf, at)
        elif wire == 1:
            value, at = buf[at : at + 8], at + 8
        elif wire == 2:
            size, at = varint(buf, at)
            value, at = buf[at : at + size], at + size
        elif wire == 5:
            value, at = buf[at : at + 4], at + 4
        else:
            raise ValueError(f"wire type {wire}")
        yield key >> 3, wire, value, buf[start:at]


def delimited(number, body):
    return encode(number << 3 | 2) + encode(len(body)) + body


def print_event(event):
    """An ftrace event's timestamp and its print line, or None when it isn't a print event."""
    timestamp, line = 0, None
    for number, wire, value, _ in fields(event):
        if number == 1 and wire == 0:
            timestamp = value
        elif number == 3 and wire == 2:
            for n, w, v, _ in fields(value):
                if n == 2 and w == 2:
                    line = v.decode("utf-8", "replace")
    return (timestamp, line) if line is not None else None


def wanted(event, pid, until):
    """An ftrace event is kept when it is a print line of `pid` before `until`, or anyone's Compose section."""
    parsed = print_event(event)
    if parsed is None:
        return False
    timestamp, line = parsed
    parts = line.rstrip("\n").split("|")
    if len(parts) >= 2 and parts[1] == str(pid):
        return timestamp <= until
    return any(s in line for s in ("Recomposer:", "Compose:", "AndroidOwner:"))


def events(data):
    """Every ftrace event of a trace."""
    for number, wire, packet, _ in fields(data):
        if number == 1 and wire == 2:
            for n, w, bundle, _ in fields(packet):
                if n == 1 and w == 2:
                    for bn, bw, event, _ in fields(bundle):
                        if bn == 2 and bw == 2:
                            yield event


def trim_bundle(bundle, pid, until):
    out = bytearray()
    kept = 0
    for number, wire, value, raw in fields(bundle):
        if number == 2 and wire == 2:
            if wanted(value, pid, until):
                out += raw
                kept += 1
        elif number in (1, 3):  # the CPU, and whether events were lost
            out += raw
    return bytes(out), kept


# TracePacket fields kept whole: clock_snapshot, track_event, interned_data, trace_packet_defaults,
# track_descriptor; and the scalars that qualify them.
WHOLE = {6, 11, 12, 59, 60}
SCALARS = {8, 10, 13, 42, 58}


def main():
    source, pid, target = sys.argv[1], int(sys.argv[2]), sys.argv[3]
    data = open(source, "rb").read()
    until = 1 << 63
    if len(sys.argv) > 4:
        own = [e[0] for e in map(print_event, events(data)) if e and e[1].split("|")[1:2] == [str(pid)]]
        until = min(own) + int(sys.argv[4]) * 1_000_000
    out = bytearray()
    for number, wire, packet, _ in fields(data):
        if number != 1 or wire != 2:
            continue
        body = bytearray()
        content = False
        for n, w, value, raw in fields(packet):
            if n == 1 and w == 2:
                bundle, kept = trim_bundle(value, pid, until)
                if kept:
                    body += delimited(1, bundle)
                    content = True
            elif n in WHOLE:
                body += raw
                content = True
            elif n in SCALARS:
                body += raw
        if content:
            out += delimited(1, bytes(body))
    open(target, "wb").write(out)
    print(f"{source}: {len(data)} -> {len(out)} bytes")


if __name__ == "__main__":
    main()
