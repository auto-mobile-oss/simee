#!/usr/bin/env python3
"""The Robolectric SDKs each on-device Android module's tests run on, as Gradle computes them.

    python3 bazel/android/robolectric_sdks.py           # print <module> <sdks>
    python3 bazel/android/robolectric_sdks.py --check   # fail if a BUILD.bazel's robolectric_sdks differs

A port of build-logic's RobolectricAndroidAll.moduleSdks: every SDK a test's @Config(sdk = ...)
names, the sdk= pin of every robolectric.properties under src/test*, and the oldest SDK (24) when
src/test/resources/robolectric.properties has no pin. Bazel downloads only these android-all jars
for a module's tests (//bazel/android:defs.bzl, robolectric_sdks).
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
ANDROID = ROOT / "ondevice" / "android"
OLDEST = 24
CODES = {"P": 28, "O": 26, "O_MR1": 27, "N": 24, "N_MR1": 25, "M": 23, "Q": 29, "R": 30, "S": 31,
         "TIRAMISU": 33, "UPSIDE_DOWN_CAKE": 34, "VANILLA_ICE_CREAM": 35, "BAKLAVA": 36}


def source_sdks(text):
    text = re.sub(r"(?s)/\*.*?\*/|//[^\n]*", " ", text)
    out = set()
    for ann in re.finditer(r"@(?:[\w.]+\.)?Config\s*\((.*?)\)", text, re.S):
        for arg in re.finditer(r"\bsdk\s*=\s*(\[[^]]*]|\{[^}]*}|[A-Za-z0-9_.]+)", ann.group(1), re.S):
            for item in arg.group(1).strip().strip("[]{}").split(","):
                item = item.strip()
                if not item:
                    continue
                if item.startswith("Config."):
                    if item == "Config.OLDEST_SDK":
                        out.add(OLDEST)
                    continue
                for m in re.finditer(r"Build\.VERSION_CODES\.([A-Z][A-Z0-9_]*)|(?<![\w.])(\d+)", item):
                    sdk = CODES.get(m.group(1)) if m.group(1) else int(m.group(2))
                    if sdk:
                        out.add(sdk)
    return out


def module_sdks(module):
    src = module / "src"
    sdks = set()
    primary = src / "test" / "resources" / "robolectric.properties"
    has_primary = False
    for d in sorted(src.glob("test*")):
        for f in d.rglob("*"):
            if f.suffix in (".kt", ".java"):
                sdks |= source_sdks(f.read_text())
            elif f.name == "robolectric.properties":
                m = re.search(r"^\s*sdk\s*=\s*(\d+)\s*$", f.read_text(), re.M)
                if m:
                    sdks.add(int(m.group(1)))
                    if f == primary:
                        has_primary = True
    if not has_primary:
        sdks.add(OLDEST)
    return sorted(sdks)


def main():
    check = "--check" in sys.argv
    bad = 0
    for build in sorted(ANDROID.rglob("BUILD.bazel")):
        text = build.read_text()
        m = re.search(r"robolectric_sdks = \[([^\]]*)\]", text)
        if not m:
            continue
        module = build.parent
        want = module_sdks(module)
        have = [int(x) for x in re.findall(r"\d+", m.group(1))]
        name = module.relative_to(ANDROID)
        if check and have != want:
            print(f"{name}: robolectric_sdks = {have}, its tests ask for {want}", file=sys.stderr)
            bad = 1
        elif not check:
            print(name, want)
    return bad


if __name__ == "__main__":
    sys.exit(main())
