#!/usr/bin/env python3
"""Builds host ART's boot jar from the pinned sources: core-oj, core-libart, okhttp, ICU4J,
conscrypt, Bouncy Castle and Apache XML as one dex jar (`<out>/framework/core-all.jar`), the way Soong's core-all compiles them
(javac with --patch-module java.base, then D8), so the jar matches the runtime built from the
same tag. Also lays out the runtime root dalvikvm reads (`<out>/root`: ICU data).

  java.py --tree <aosp tree> --out <out dir> --r8 <r8.jar> --cxx <C++ compiler>

aconfig flags compile as Flags classes whose flags all read false, like gen.py's C headers.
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
CONSCRYPT = "external/conscrypt"
APACHE_XML = "external/apache-xml/src/main/java"
OS_CONSTANTS = "libcore/luni/src/main/java/android/system/OsConstants.java"
EXTRA_DIRS = [  # (dir, glob root) compiled in like Soong's srcs from other repos
    "external/icu/android_icu4j/src/main/java",
    "external/icu/android_icu4j/libcore_bridge/src/java",
    # The security providers libcore's security.properties names. Android has them in jars of their
    # own (conscrypt.jar, bouncycastle.jar); without them MessageDigest and SecureRandom fail.
    CONSCRYPT + "/repackaged/common/src/main/java",
    CONSCRYPT + "/repackaged/platform/src/main/java",
    CONSCRYPT + "/publicapi/src/main/java",
    "external/bouncycastle/repackaged/bcprov/src/main/java",
    APACHE_XML,  # apache-xml.jar: what javax.xml.transform and javax.xml.xpath run on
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
    CONSCRYPT + "/conscrypt.aconfig",
    CONSCRYPT + "/networksecurity.aconfig",
]
# (resource root, files under it or None for all)
RESOURCES = [
    ("libcore/luni/src/main/java", ["java/util/logging/logging.properties", "java/security/security.properties"]),
    ("libcore/ojluni/src/main/resources", None),
    (APACHE_XML, [f"org/apache/xml/serializer/{f}.properties" for f in (
        "Encodings", "HTMLEntities", "XMLEntities", "output_html", "output_text", "output_unknown", "output_xml")]
     + ["org/apache/xalan/res/XSLTInfo.properties"]),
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


def conscrypt_java(tree, gen, cxx):
    """The sources external/conscrypt/Android.bp's genrules make."""
    package = "com.android.org.conscrypt"
    d = os.path.join(gen, *package.split("."))
    os.makedirs(os.path.join(d, "metrics"), exist_ok=True)
    src = os.path.join(tree, CONSCRYPT, "constants/src/gen")
    # BoringSSL's constants, printed by a program compiled against its headers.
    tool = os.path.join(gen, "generate_constants")
    subprocess.run([cxx, "-std=c++17", "-I", os.path.join(tree, "external/boringssl/src/include"),
                    os.path.join(src, "cpp/generate_constants.cc"), "-o", tool], check=True)
    out = [os.path.join(d, "NativeConstants.java"), os.path.join(d, "StaticBlocklist.java"),
           os.path.join(d, "metrics", "ConscryptStatsLog.java")]
    with open(out[0], "w") as f:
        subprocess.run([tool, package], check=True, stdout=f)
    with open(out[1], "w") as f:
        subprocess.run(["awk", "-v", "package=" + package, "-f", os.path.join(src, "java/generate_blocklist.awk"),
                        os.path.join(src, "java/cert_verify_proc_blocklist.inc")], check=True, stdout=f)
    # Soong generates ConscryptStatsLog from statsd's atoms. No statsd runs here: the same names,
    # numbered in order, and a write that drops the event.
    names = set()
    for f in java_files(os.path.join(tree, CONSCRYPT, "repackaged/common/src/main/java")):
        with open(f, encoding="utf-8") as h:
            names.update(re.findall(r"import static \S+\.ConscryptStatsLog\.([A-Z0-9_]+);", h.read()))
    with open(out[2], "w") as f:
        f.write(f"package {package}.metrics;\n/** Stands in for statsd's generated log. */\n"
                "public final class ConscryptStatsLog {\n    private ConscryptStatsLog() {}\n")
        for i, n in enumerate(sorted(names)):
            f.write(f"    public static final int {n} = {i + 1};\n")
        f.write("    public static void write(int atom, Object... values) {}\n}\n")
    return out


OS_HEADERS = ("arpa/inet.h errno.h fcntl.h ifaddrs.h net/if.h netdb.h netinet/in.h netinet/tcp.h netinet/udp.h poll.h "
              "signal.h sys/ioctl.h sys/mman.h sys/resource.h sys/socket.h sys/stat.h sys/un.h sys/wait.h sys/xattr.h unistd.h")


def os_constants_java(tree, gen, cxx):
    """OsConstants.java with macOS's numbers. libcore writes out the constants that are the same on
    every Linux (O_CREAT, AF_INET6, EAGAIN) and asks C only for the others (OsConstantsHolder), but
    the C library here takes and returns macOS's. A name macOS lacks keeps Linux's number."""
    with open(os.path.join(tree, OS_CONSTANTS), encoding="utf-8") as f:
        text = f.read()
    assigned = re.compile(r"^( {8})(\w+)( = )(-?\w+)(;)$", re.M)
    names = [m.group(2) for m in assigned.finditer(text)]
    src = os.path.join(gen, "os_constants.cc")
    with open(src, "w") as f:
        f.write("".join(f"#include <{h}>\n" for h in OS_HEADERS.split()) + "#include <stdio.h>\nint main() {\n")
        f.write("".join(f'#ifdef {n}\n  printf("{n} %d\\n", static_cast<int>({n}));\n#endif\n' for n in names) + "}\n")
    tool = os.path.join(gen, "os_constants")
    subprocess.run([cxx, "-std=c++17", src, "-o", tool], check=True)
    printed = subprocess.run([tool], check=True, stdout=subprocess.PIPE, text=True).stdout
    here = dict(line.split() for line in printed.splitlines())
    path = os.path.join(gen, "android", "system", "OsConstants.java")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(assigned.sub(lambda m: "".join(m.group(1, 2, 3)) + here.get(m.group(2), m.group(4)) + ";", text))
    return path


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
    ap.add_argument("--cxx", required=True)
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
    srcs += conscrypt_java(tree, os.path.join(work, "gen"), a.cxx)
    if sys.platform == "darwin":
        srcs[srcs.index(os.path.join(tree, OS_CONSTANTS))] = os_constants_java(tree, os.path.join(work, "gen"), a.cxx)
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
