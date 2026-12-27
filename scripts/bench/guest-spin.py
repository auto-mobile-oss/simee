"""One-off: every compare with the wait limit in an unpacked vendor partition's libraries, as path, SHA-256 and offsets.
guest-spin.py DIR (DIR holds the partition's lib64)."""
import hashlib, os, re, sys

root = sys.argv[1]
for d, _, names in sorted(os.walk(root)):
    for n in sorted(names):
        p = os.path.join(d, n)
        if os.path.islink(p) or not os.path.isfile(p):
            continue
        b = open(p, "rb").read()
        at = [m.start() for m in re.finditer(rb"[\x80\x81]\xf0\xfa\x02", b)]
        if not at:
            continue
        print(f"/{os.path.relpath(p, root)} size {len(b)} sha256 {hashlib.sha256(b).hexdigest()}")
        for i in at:
            cmp = b[i - 2:i] == b"\x48\x3d" or (b[i - 3] | 1) == 0x49 and b[i - 2] == 0x81 and b[i - 1] >= 0xF8
            print(f"  {i:#x} {b[i - 7:i + 4].hex(' ')} {'compare' if cmp else ''}")
        # The first sleep's length: mov qword [r64+0x150], 1, after the count's own reset (mov qword [r64+0x148], 0).
        for m in re.finditer(rb"[\x48\x49]\xc7[\x80-\x87]\x50\x01\x00\x00\x01\x00\x00\x00", b):
            i = m.start()
            print(f"  length {i + 7:#x} {b[i - 11:i].hex(' ')} | {b[i:i + 11].hex(' ')}")
