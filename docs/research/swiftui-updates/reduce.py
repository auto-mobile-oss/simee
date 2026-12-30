#!/usr/bin/env python3
"""Cuts an AttributeGraph trace down to a test fixture.

Keeps, bytes unchanged: every node type (field 3), the subgraph update events (field 1, kinds 3 and
4), and the events of view and modifier body nodes: added (39), update begun (7) and ended (8).
A subgraph snapshot (field 2: one when a subgraph is torn down, all of them when the trace is
stopped) is kept with only its body nodes: the record is framed again, each kept node's bytes unchanged. Drops the updates of every
other node (layout, display lists, environment: most of a trace), the other event kinds, and
every event after --until (a time on the trace's clock: the sample app's `up_s`; the snapshots
after it stay, since the last ones name the views made before the trace).

With --causes (a level 3 trace, #735) it also keeps what update causes are read from: the input
writes (49) and Observation invalidations (41) of body nodes, the indirect attribute (44) made just
before a body node (its link to its parent), the added events (39) of `_External` nodes (the
dynamic properties' inputs), and the change (43) right before an input write that names its input
(#4733).

    reduce.py in.ag-trace out.ag-trace [--until SECONDS] [--causes]
"""
import struct
import sys


def varint(buf, at):
    value = shift = 0
    while True:
        byte = buf[at]
        at += 1
        value |= (byte & 0x7F) << shift
        shift += 7
        if not byte & 0x80:
            return value, at


def records(buf):
    """(field, start, end, payload start) of each complete top-level record."""
    at = 0
    while at < len(buf):
        start = at
        try:
            key, at = varint(buf, at)
            length, at = varint(buf, at)
        except IndexError:
            return
        if at + length > len(buf):
            return
        yield key >> 3, start, at + length, at
        at += length


def event(buf, at, end):
    """kind, timestamp, arguments 3, 4 and 5 of an event."""
    kind = stamp = a3 = a4 = a5 = None
    while at < end:
        key, at = varint(buf, at)
        field, wire = key >> 3, key & 7
        if wire == 0:
            value, at = varint(buf, at)
            if field == 1:
                kind = value
            elif field == 3:
                a3 = value
            elif field == 4:
                a4 = value
            elif field == 5:
                a5 = value
        elif wire == 1:
            if field == 2:
                stamp = struct.unpack_from("<d", buf, at)[0]
            at += 8
        elif wire == 2:
            length, at = varint(buf, at)
            at += length
        elif wire == 5:
            at += 4
        else:
            raise ValueError(f"wire type {wire}")
    return kind, stamp, a3, a4, a5


def body_types(buf, externals=None):
    """The ids of the node types that evaluate a view's or a modifier's body; `externals`, when
    given, gets the ids of the `_External` type."""
    ids = set()
    for field, _, end, at in records(buf):
        if field != 3:
            continue
        type_id = name = None
        while at < end:
            key, at = varint(buf, at)
            if key & 7 == 0:
                value, at = varint(buf, at)
                if key >> 3 == 1:
                    type_id = value
            elif key & 7 == 2:
                length, at = varint(buf, at)
                if key >> 3 == 2 and name is None:
                    name = buf[at : at + length].decode("utf-8", "replace")
                at += length
            else:
                break
        if externals is not None and name == "_External":
            externals.add(type_id)
        if name and name.split("<", 1)[0] in ("StaticBody", "DynamicBody"):
            accessor = name.split("<", 2)[1]
            if accessor in ("ViewBodyAccessor", "ModifierBodyAccessor"):
                ids.add(type_id)
    return ids


def put_varint(value):
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if not value:
            out.append(byte)
            return bytes(out)
        out.append(byte | 0x80)


def first_varint(buf, at, end, number):
    """The first varint field `number` of a message."""
    while at < end:
        key, at = varint(buf, at)
        if key & 7 == 0:
            value, at = varint(buf, at)
            if key >> 3 == number:
                return value
        elif key & 7 == 2:
            length, at = varint(buf, at)
            at += length
        elif key & 7 == 1:
            at += 8
        elif key & 7 == 5:
            at += 4
        else:
            return None
    return None


def snapshot(buf, at, end, bodies, node_type):
    """A snapshot record with only its body nodes (field 6: `1` the node, `2` {`1` its type}), or
    None when it has none. Records each node's type in `node_type`."""
    kept, bodies_kept = bytearray(), 0
    while at < end:
        start = at
        key, at = varint(buf, at)
        if key & 7 == 0:
            _, at = varint(buf, at)
        elif key & 7 == 2:
            length, at = varint(buf, at)
            entry_end = at + length
            if key >> 3 == 6:
                node = type_id = None
                inner = at
                while inner < entry_end:
                    k, inner = varint(buf, inner)
                    if k & 7 == 0:
                        v, inner = varint(buf, inner)
                        if k >> 3 == 1:
                            node = v
                    elif k & 7 == 2:
                        n, inner = varint(buf, inner)
                        if k >> 3 == 2:
                            type_id = first_varint(buf, inner, inner + n, 1)
                        inner += n
                    else:
                        raise ValueError("snapshot node")
                at = entry_end
                node_type[node] = type_id
                if type_id not in bodies:
                    continue
                bodies_kept += 1
            else:
                at = entry_end
        else:
            raise ValueError("snapshot field")
        kept += buf[start:at]
    if not bodies_kept:
        return None
    return bytes([0x12]) + put_varint(len(kept)) + bytes(kept)


def main():
    args = sys.argv[1:]
    until = None
    causes = "--causes" in args
    if causes:
        args.remove("--causes")
    if "--until" in args:
        i = args.index("--until")
        until = float(args[i + 1])
        del args[i : i + 2]
    source, target = args
    buf = open(source, "rb").read()
    externals = set()
    bodies = body_types(buf, externals)
    # First pass: the type of each node made before the trace, from the first snapshot that holds
    # it (unless the trace added a node of that id first).
    earlier, added = {}, set()
    for field, start, end, payload in records(buf):
        if field == 1:
            kind, _, a3, _, _ = event(buf, payload, end)
            if kind == 39:
                added.add(a3)
        elif field == 2:
            seen = {}
            snapshot(buf, payload, end, bodies, seen)
            for node, type_id in seen.items():
                if node not in added:
                    earlier.setdefault(node, type_id)
    node_type, clock = {}, 0.0
    # The last indirect attribute event, written only if a body node is added right after it; and the
    # last change event with its attribute, only if a write of that input to a body comes right after.
    indirect = change = None
    with open(target, "wb") as out:
        for field, start, end, payload in records(buf):
            if field == 3:
                out.write(buf[start:end])
            elif field == 2:
                cut = snapshot(buf, payload, end, bodies, {})
                if cut:
                    out.write(cut)
            elif field == 1:
                kind, stamp, a3, a4, a5 = event(buf, payload, end)
                if stamp is not None:
                    clock = stamp
                if until is not None and clock > until:
                    continue
                if kind == 39:
                    node_type[a3] = a5
                body = node_type.get(a3, earlier.get(a3)) in bodies
                before, indirect = indirect, (buf[start:end] if kind == 44 else None)
                changed, change = change, ((a3, buf[start:end]) if kind == 43 else None)
                if causes and kind == 39 and body and before:
                    out.write(before)
                if causes and kind == 49 and body and changed and changed[0] == a4:
                    out.write(changed[1])
                if kind in (3, 4) or (kind in (7, 8, 39) and body):
                    out.write(buf[start:end])
                elif causes and ((kind in (41, 49) and body) or (kind == 39 and a5 in externals)):
                    out.write(buf[start:end])


if __name__ == "__main__":
    main()
