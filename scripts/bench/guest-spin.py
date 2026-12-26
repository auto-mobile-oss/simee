"""One-off: the code around the ring's spin limit in the guest's two graphics libraries.
guest-spin.py IMAGE_DIR OUT. The libraries are found in the raw images by their ELF headers, so any file system
that stores them uncompressed and in one piece works."""
import hashlib, mmap, os, re, struct, subprocess, sys

d, out = sys.argv[1:]
for img in sorted(os.listdir(d)):
    if img not in ("vendor.img", "system.img"):
        continue
    with open(os.path.join(d, img), "rb") as f:
        m = mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ)
    pos = 0
    while (pos := m.find(b"\x7fELF\x02\x01\x01", pos)) >= 0:
        at, pos = pos, pos + 4096
        if at % 4096:
            continue
        h = m[at:at + 64]
        shoff, shent, shnum = struct.unpack_from("<Q", h, 40)[0], *struct.unpack_from("<HH", h, 58)
        size = shoff + shent * shnum
        if h[18] != 62 or not 4096 < size < 64 << 20:
            continue
        b = m[at:at + size]
        name = "vulkan" if b"gfxstream_vk_QueueSubmit" in b or b"vulkan.ranchu.so" in b else "gl" if b"libOpenglSystemCommon.so\0" in b and b"AddressSpaceStream" in b else None
        if not name or b"\x80\xf0\xfa\x02" not in b and b"\x81\xf0\xfa\x02" not in b:
            continue
        sha = hashlib.sha256(b).hexdigest()
        places = [r.start() for r in re.finditer(rb"[\x7f\x80\x81]\xf0\xfa\x02", b)]
        lo, hi = (places[0] - 1024) & ~15, places[-1] + 1024
        with open(os.path.join(out, f"{name}-{sha[:8]}.txt"), "w") as o:
            o.write(f"{img} at {at} size {size} sha256 {sha}\nfrom {lo:#x}\n{b[lo:hi].hex()}\n")
        print(img, name, sha, size, len(places))
