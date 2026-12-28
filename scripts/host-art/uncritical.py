#!/usr/bin/env python3
"""Call chosen @CriticalNative methods as @FastNative, in the dex files of a jar.

layoutlib's host libandroid_runtime builds its graphics natives (hwui's JNI) for HotSpot, which
ignores @CriticalNative, so those take (JNIEnv*, jclass, ...). ART calls a @CriticalNative
method without those two arguments, so they arrive shifted and the native crashes. Some core
classes' natives are built the same way (MotionEvent's, and Parcel's from 16.0.1 on); Parcel's in
15.0.1 are real @CriticalNative and must stay so. For each method of a class named by a prefix,
less those in REAL, whose annotation set is exactly {@CriticalNative}, this points the method at
an existing {@FastNative} set of the same dex: same arguments as plain JNI, so the native gets
what it expects.

    python3 -I uncritical.py <in.jar> <out.jar> <class-prefix>[,<class-prefix>...]

A prefix is a binary class name (android.graphics.Paint), which covers nested classes too, or a
package with everything below it (android.graphics.*). Prints
"<methods changed> <methods left, no {@FastNative} set in their dex>". The dex checksum and
SHA-1 signature are recomputed.
"""
import hashlib
import struct
import sys
import zipfile
import zlib

CRITICAL = b"Ldalvik/annotation/optimization/CriticalNative;"
FAST = b"Ldalvik/annotation/optimization/FastNative;"

# Natives written without (JNIEnv*, jclass) on every platform, in classes whose others have them:
# called as @CriticalNative they get what they expect.
REAL = {("android.view.MotionEvent", "nativeGetSurfaceRotation")}


def named(name, prefix):
    """Whether class `name` is one `prefix` covers."""
    if prefix.endswith(".*"):
        return name.startswith(prefix[:-1])
    return name == prefix or name.startswith(prefix + "$")


def uleb(data, off):
    result = shift = 0
    while True:
        b = data[off]
        off += 1
        result |= (b & 0x7F) << shift
        shift += 7
        if not b & 0x80:
            return result, off


class Dex:
    def __init__(self, data):
        self.d = data
        u = lambda off: struct.unpack_from("<I", data, off)[0]
        self.u = u
        self.string_ids_off = u(60)
        self.type_ids_off = u(68)
        self.method_ids_off = u(92)
        self.class_defs_size, self.class_defs_off = u(96), u(100)

    def string(self, idx):
        off = self.u(self.string_ids_off + 4 * idx)
        _, start = uleb(self.d, off)
        return self.d[start : self.d.index(b"\0", start)]

    def type_name(self, idx):
        return self.string(self.u(self.type_ids_off + 4 * idx))

    def method_name(self, idx):
        return self.string(self.u(self.method_ids_off + 8 * idx + 4)).decode("utf-8", "replace")

    def set_types(self, set_off):
        """The (visibility, type descriptor) of each annotation in the set."""
        n = self.u(set_off)
        out = []
        for i in range(n):
            item = self.u(set_off + 4 + 4 * i)
            t, _ = uleb(self.d, item + 1)
            out.append((self.d[item], self.type_name(t)))
        return out


def patch(data, prefixes):
    if not data.startswith(b"dex\n"):
        return None, 0, 0
    dex = Dex(data)
    out = bytearray(data)
    fast_set = None
    targets = []  # offsets of method_annotation.annotations_off fields to repoint
    for c in range(dex.class_defs_size):
        cdef = dex.class_defs_off + 32 * c
        ann_dir = dex.u(cdef + 20)
        if not ann_dir:
            continue
        name = dex.type_name(dex.u(cdef)).decode("utf-8", "replace")[1:-1].replace("/", ".")
        wanted = any(named(name, p) for p in prefixes)
        fields, methods = dex.u(ann_dir + 4), dex.u(ann_dir + 8)
        base = ann_dir + 16 + 8 * fields
        for m in range(methods):
            entry = base + 8 * m
            set_off = dex.u(entry + 4)
            types = dex.set_types(set_off)
            if types == [(0, FAST)] and fast_set is None:
                fast_set = set_off
            if wanted and types == [(0, CRITICAL)] and (name, dex.method_name(dex.u(entry))) not in REAL:
                targets.append(entry + 4)
    if not targets:
        return None, 0, 0
    if fast_set is None:
        return None, 0, len(targets)
    for t in targets:
        struct.pack_into("<I", out, t, fast_set)
    out[12:32] = hashlib.sha1(bytes(out[32:])).digest()
    struct.pack_into("<I", out, 8, zlib.adler32(bytes(out[12:])) & 0xFFFFFFFF)
    return bytes(out), len(targets), 0


def main():
    src, dst = sys.argv[1], sys.argv[2]
    prefixes = [p for p in sys.argv[3].split(",") if p]
    changed = left = 0
    with zipfile.ZipFile(src) as zin, zipfile.ZipFile(dst, "w", zipfile.ZIP_STORED) as zout:
        for info in zin.infolist():
            data = zin.read(info)
            if info.filename.endswith(".dex"):
                new, n, missed = patch(data, prefixes)
                changed += n
                left += missed
                if new is not None:
                    data = new
            zout.writestr(info.filename, data, zipfile.ZIP_STORED)
    print(changed, left)


if __name__ == "__main__":
    main()
