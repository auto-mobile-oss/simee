#!/usr/bin/env python3
"""Builds host ART's boot jar from the pinned libcore sources: core-oj, core-libart, okhttp and
ICU4J as one dex jar (`<out>/framework/core-all.jar`), the way Soong's core-all compiles them
(javac with --patch-module java.base, then D8), so the jar matches the runtime built from the
same tag. Also lays out the runtime root dalvikvm reads (`<out>/root`: ICU data).

  java.py --tree <aosp tree> --out <out dir> --r8 <r8.jar>

aconfig flags compile as Flags classes whose flags all read false, like gen.py's C headers.
Compile-only stand-ins (shims/java) satisfy references to other APEXes' jars and are left out
of the jar.
"""
import argparse
import os
import re
import shutil
import subprocess
import sys
import zipfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import bp as B  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
FILEGROUPS = ["core_oj_java_files", "core_libart_java_files", "okhttp_impl_files"]
EXTRA_DIRS = [  # (dir, glob root) compiled in like Soong's srcs from other repos
    "external/icu/android_icu4j/src/main/java",
    "external/icu/android_icu4j/libcore_bridge/src/java",
]
ANNOTATIONS = [
    "frameworks/libs/modules-utils/java/android/annotation",
    "frameworks/libs/modules-utils/java/com/android/aconfig/annotations",
    "tools/platform-compat/java/android/compat/annotation",
]
ACONFIG = [
    "libcore/libcore.aconfig",
    "art/build/flags/art-flags.aconfig",
    "art/build/flags/art-rw-flags.aconfig",
    "external/icu/icu.aconfig",
]
# (resource root, files under it or None for all)
RESOURCES = [
    ("libcore/luni/src/main/java", ["java/util/logging/logging.properties", "java/security/security.properties"]),
    ("libcore/ojluni/src/main/resources", None),
]
ICU_DATA = "external/icu/icu4c/source/stubdata"
# The time zone module's files, laid out as its APEX is (system/timezone/output_data/Android.bp).
# libcore and ICU read versioned/<the module's format version>, tz_version's first number.
TZ_DATA = "system/timezone/output_data"
TZ_FILES = ("iana/tzdata", "android/tzlookup.xml", "android/telephonylookup.xml", "version/tz_version")


def flags_java(tree, gen):
    out = []
    for rel in ACONFIG:
        with open(os.path.join(tree, rel)) as f:
            t = f.read()
        pkg = re.search(r'^package:\s*"([^"]+)"', t, re.M).group(1)
        names = re.findall(r'flag\s*{[^}]*?name:\s*"([a-z0-9_]+)"', t, re.S)
        d = os.path.join(gen, *pkg.split("."))
        os.makedirs(d, exist_ok=True)
        lines = [f"package {pkg};", "/** aconfig flags from " + rel + ", all false (no release config). */",
                 "public final class Flags {", "    private Flags() {}"]
        for n in names:
            camel = re.sub(r"_([a-z0-9])", lambda m: m.group(1).upper(), n)
            lines.append(f'    public static final String FLAG_{n.upper()} = "{pkg}.{n}";')
            lines.append(f"    public static boolean {camel}() {{ return false; }}")
        lines.append("}")
        path = os.path.join(d, "Flags.java")
        with open(path, "w") as f:
            f.write("\n".join(lines) + "\n")
        out.append(path)
    return out


def java_files(root):
    found = []
    for base, _, files in os.walk(root):
        found += [os.path.join(base, f) for f in files if f.endswith(".java")]
    return sorted(found)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--tree", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--r8", required=True)
    a = ap.parse_args()
    tree, out = os.path.abspath(a.tree), os.path.abspath(a.out)
    work = os.path.join(out, "java")
    shutil.rmtree(work, ignore_errors=True)
    os.makedirs(work)

    bp = B.Bp(tree)
    bp.load(["libcore", "external/okhttp"])
    host = B.Host()
    srcs = []
    for name in FILEGROUPS:
        m = bp.module(name)
        p = bp._resolve(m, host, ())
        srcs += B.expand_srcs(bp, m.dir, p.get("srcs"), p.get("exclude_srcs") or (), host)
    srcs = [os.path.join(tree, s) for s in srcs]
    for d in EXTRA_DIRS + ANNOTATIONS:
        srcs += java_files(os.path.join(tree, d))
    srcs.append(os.path.join(tree, "libcore/luni/src/module/java/module-info.java"))
    srcs += flags_java(tree, os.path.join(work, "gen"))
    stubs = java_files(os.path.join(HERE, "shims", "java"))
    srcs += stubs
    missing = [s for s in srcs if not os.path.isfile(s)]
    if missing:
        sys.exit(f"java.py: {len(missing)} sources missing, first {missing[0]}")
    argfile = os.path.join(work, "srcs.txt")
    with open(argfile, "w") as f:
        f.write("\n".join(srcs) + "\n")

    cls = os.path.join(work, "classes")
    subprocess.run(["javac", "-J-Xmx8g", "--system=none", "-encoding", "UTF-8", "-nowarn", "-proc:none",
                    "-source", "21", "-target", "21", "-XDstringConcat=inline",
                    f"--patch-module=java.base={tree}", "-d", cls, "@" + argfile], check=True)
    os.remove(os.path.join(cls, "module-info.class"))
    for s in stubs:  # compile-only: the real class lives in another APEX's jar
        rel = os.path.relpath(s, os.path.join(HERE, "shims", "java"))
        os.remove(os.path.join(cls, rel[: -len(".java")] + ".class"))

    classes = [os.path.join(b, f) for b, _, fs in os.walk(cls) for f in fs if f.endswith(".class")]
    clist = os.path.join(work, "classes.txt")
    with open(clist, "w") as f:
        f.write("\n".join(sorted(classes)) + "\n")
    fw = os.path.join(out, "framework")
    os.makedirs(fw, exist_ok=True)
    jar = os.path.join(fw, "core-all.jar")
    if os.path.exists(jar):
        os.remove(jar)
    subprocess.run(["java", "-Xmx8g", "-cp", a.r8, "com.android.tools.r8.D8", "--release",
                    "--min-api", "36", "--output", jar, "@" + clist], check=True)
    with zipfile.ZipFile(jar, "a", zipfile.ZIP_DEFLATED) as z:
        for root, files in RESOURCES:
            base = os.path.join(tree, root)
            for rel in files or [os.path.relpath(os.path.join(b, f), base)
                                 for b, _, fs in os.walk(base) for f in fs]:
                z.write(os.path.join(base, rel), rel)

    icu = os.path.join(out, "root", "i18n", "etc", "icu")
    os.makedirs(icu, exist_ok=True)
    for f in os.listdir(os.path.join(tree, ICU_DATA)):
        if f.startswith("icudt") and f.endswith(".dat"):
            shutil.copyfile(os.path.join(tree, ICU_DATA, f), os.path.join(icu, f))
    tz = os.path.join(tree, TZ_DATA)
    with open(os.path.join(tz, "version/tz_version")) as f:
        version = int(f.read().split(".")[0])
    zones = os.path.join(out, "root", "tzdata", "etc", "tz", "versioned", str(version))
    os.makedirs(os.path.join(zones, "icu"), exist_ok=True)
    for f in TZ_FILES:
        shutil.copyfile(os.path.join(tz, f), os.path.join(zones, os.path.basename(f)))
    for f in os.listdir(os.path.join(tz, "icu_overlay")):
        if f.endswith(".res"):
            shutil.copyfile(os.path.join(tz, "icu_overlay", f), os.path.join(zones, "icu", f))
    for d in ("art", "system", "data"):
        os.makedirs(os.path.join(out, "root", d), exist_ok=True)
    print(jar)


if __name__ == "__main__":
    main()
