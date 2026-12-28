#!/usr/bin/env python3
"""R8 left the method simee's host ART calls by name (shell.pro): attach_entry_test.py FILE...

FILE... is what the android_binary builds; the signed APK among them is checked.
"""

import struct
import sys
import zipfile

OWNER = "Ldev/jasonpearson/automobile/prototype/appshell/AppAttachStreams;"
METHOD = ("serve", ("Ljava/lang/String;", "Ljava/io/InputStream;", "Ljava/io/OutputStream;"), "V")
PUBLIC_STATIC = 0x9


def methods(dex, owner):
    """The (flags, name, parameters, result) of each method `owner` defines in a dex file."""

    def u16(at):
        return struct.unpack_from("<H", dex, at)[0]

    def u32(at):
        return struct.unpack_from("<I", dex, at)[0]

    def uleb(at):
        value = shift = 0
        while True:
            byte = dex[at]
            at += 1
            value |= (byte & 0x7F) << shift
            shift += 7
            if byte < 0x80:
                return value, at

    def string(i):
        _, at = uleb(u32(u32(60) + 4 * i))
        return dex[at : dex.index(0, at)].decode("utf-8", "replace")

    def type_name(i):
        return string(u32(u32(68) + 4 * i))

    for i in range(u32(96)):
        definition = u32(100) + 32 * i
        at = u32(definition + 24)
        if type_name(u32(definition)) != owner or not at:
            continue
        counts = []
        for _ in range(4):
            count, at = uleb(at)
            counts.append(count)
        for _ in range(2 * (counts[0] + counts[1])):
            _, at = uleb(at)
        for count in counts[2:]:
            index = 0
            for _ in range(count):
                step, at = uleb(at)
                flags, at = uleb(at)
                _, at = uleb(at)
                index += step
                method = u32(92) + 8 * index
                proto = u32(76) + 12 * u16(method + 2)
                listed = u32(proto + 8)
                given = tuple(type_name(u16(listed + 4 + 2 * n)) for n in range(u32(listed))) if listed else ()
                yield flags, string(u32(method + 4)), given, type_name(u32(proto + 4))


def main():
    signed = [f for f in sys.argv[1:] if f.endswith(".apk") and not f.endswith("_unsigned.apk")]
    if not signed:
        print("no signed APK among:", *sys.argv[1:])
        return 1
    with zipfile.ZipFile(signed[0]) as z:
        found = [m for n in z.namelist() if n.endswith(".dex") for m in methods(z.read(n), OWNER)]
    if any(m[1:] == METHOD and m[0] & PUBLIC_STATIC == PUBLIC_STATIC for m in found):
        return 0
    print(f"{signed[0]} lacks {OWNER} {METHOD}; the class has {found}")
    return 1


sys.exit(main())
