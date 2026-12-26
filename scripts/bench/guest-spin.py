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
        path = os.path.join(out, f"lib-{name}-{sha[:8]}.so")
        open(path, "wb").write(b)
        dis = subprocess.run(["llvm-objdump", "-d", "-C", path], capture_output=True, text=True).stdout.splitlines()
        os.remove(path)
        hits = [i for i, l in enumerate(dis) if re.search(r"0x2faf08|0xfd050f|0xfa0a1|-0x2faf|-0x5f5e|usleep@plt", l)]
        keep = sorted({j for i in hits for j in range(max(0, i - 25), min(len(dis), i + 25))})
        places = [hex(r.start()) for r in re.finditer(rb"[\x7f\x80\x81]\xf0\xfa\x02", b)]
        with open(os.path.join(out, f"{name}-{sha[:8]}.txt"), "w") as o:
            o.write(f"{img} at {at} size {size} sha256 {sha}\nimmediates {places}\n")
            last = -1
            for j in keep:
                if j != last + 1:
                    o.write("...\n")
                o.write(dis[j] + "\n")
                last = j
        print(img, name, sha, size, len(hits))
