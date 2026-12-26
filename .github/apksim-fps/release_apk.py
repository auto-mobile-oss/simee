#!/usr/bin/env python3
"""The same APK as a release build: its manifest's `debuggable` set to false, aligned and signed with a key made here and thrown away.

ART never compiles a debuggable app ahead of time, so on a device a debug build is only interpreted and JIT compiled.
    release_apk.py IN.apk OUT.apk BUILD_TOOLS WORK_DIR
"""

import struct
import subprocess
import sys
import zipfile
from pathlib import Path

DEBUGGABLE = 0x0101000F


def not_debuggable(manifest):
    out, at, ids, found = bytearray(manifest), 8, (), 0
    while at < len(out):
        kind, head, size = struct.unpack_from("<HHI", out, at)
        if kind == 0x0180:
            ids = struct.unpack_from(f"<{(size - head) // 4}I", out, at + head)
        if kind == 0x0102:
            start, each, count = struct.unpack_from("<HHH", out, at + 24)
            for i in range(count):
                attribute = at + 16 + start + i * each
                name = struct.unpack_from("<I", out, attribute + 4)[0]
                if name < len(ids) and ids[name] == DEBUGGABLE:
                    struct.pack_into("<I", out, attribute + 16, 0)
                    found += 1
        at += size
    assert found == 1, found
    return bytes(out)


source, target, tools, work = (Path(a) for a in sys.argv[1:])
work.mkdir(parents=True, exist_ok=True)
with zipfile.ZipFile(source) as old, zipfile.ZipFile(work / "raw.apk", "w") as new:
    for item in old.infolist():
        if item.filename.startswith("META-INF/") and item.filename.endswith((".SF", ".RSA", ".EC", ".DSA", "MANIFEST.MF")):
            continue
        data = old.read(item)
        new.writestr(item, not_debuggable(data) if item.filename == "AndroidManifest.xml" else data, item.compress_type)
run = lambda *cmd: subprocess.run([str(c) for c in cmd], check=True)  # noqa: E731
run(tools / "zipalign", "-f", "-P", "16", "4", work / "raw.apk", target)
key = work / "throwaway.jks"
key.unlink(missing_ok=True)
run("keytool", "-genkeypair", "-keystore", key, "-storepass", "throwaway", "-alias", "a", "-keyalg", "RSA", "-keysize", "2048", "-validity", "30", "-dname", "CN=bench")
run(tools / "apksigner", "sign", "--ks", key, "--ks-pass", "pass:throwaway", target)
run(tools / "apksigner", "verify", target)
