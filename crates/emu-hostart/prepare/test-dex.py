#!/usr/bin/env python3
"""Dexes a Gradle module's unit tests for `simee host_test` (#4486).

    python3 -I scripts/host-art/test-dex.py --project ondevice/android --module :protocol --out out [--task test] [--api 35]

Runs Gradle to build the module's unit test classes and print the classpath its test task uses, then
turns it into what host ART loads:

  <out>/tests.jar      the test classes' dex (`host_test`'s `tests`)
  <out>/classpath.jar  everything the tests need, as dex with the jars' resources beside it, and
                       `META-INF/services` files merged (`host_test`'s `classpath`)

and prints the `simee host-test` command for them. `host_test` runs this itself when it is given only
`project` and `module`: the binary carries this file (crates/emu-hostart/src/prepare.rs), and
scripts/host-art/test-dex.py runs it from a checkout.

Needs a JDK (D8 runs on it), Gradle (the project's `gradlew`, else `gradle`) and the Android SDK's
build tools and `platforms;android-<api>` (`ANDROID_HOME`). Gradle's own mockable `android.jar` is
left out: the framework comes from the runtime (`framework: true`). Java and Kotlin `assert`s are
on, as they are in Gradle's test JVM. With `--cache DIR` the dex of the libraries (every jar from
outside the project) is kept there by content, so only the project's own classes are dexed again.

A dex can't hold every name a class file can (a Kotlin test named `` `a, b` `` has a comma), so such
names are changed in the class files first: each character c a dex refuses becomes U+F000 + c, which
the runner turns back in what it reports (docs/host-test.md "Names a dex can't hold").

A class D8 refuses all the same is left out so the rest of the module runs, and is named with D8's
reason on stderr and in `META-INF/simee/rejected.json` inside tests.jar, which `host_test` reads: a
test class left out is an error of the run, never missing from it.
"""
import argparse
import contextlib
import functools
import glob
import hashlib
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import zipfile

# The entry of tests.jar that lists what D8 refused (`sim_core::host_test::REJECTED_ENTRY`).
REJECTED = "META-INF/simee/rejected.json"
# How many library dex sets a cache directory keeps.
CACHE_KEPT = 8
# How old a part of one is when no run can still be making it.
PART_KEPT_S = 24 * 3600

INIT = """\
allprojects { p ->
  p.tasks.register("simeePrintTestCp") {
    def name = System.getenv("SIMEE_TEST_TASK")
    def t = p.tasks.findByName(name)
    if (t == null) throw new GradleException("no task " + name + " in " + p.path + ": name the module's unit test task")
    if (!(t instanceof Test)) throw new GradleException(p.path + ":" + name + " is not a unit test task")
    dependsOn t.classpath, t.testClassesDirs
    doLast {
      new File(System.getenv("SIMEE_CP_OUT")).text = t.classpath.files.collect { it.absolutePath }.join("\\n") + "\\n"
      new File(System.getenv("SIMEE_CP_OUT") + ".tests").text = t.testClassesDirs.files.collect { it.absolutePath }.join("\\n") + "\\n"
    }
  }
}
"""


# The characters no dex name holds, and the spaces one holds from API 30, as measured with D8 8.6.2,
# 9.2.4 and 9.6.3 (docs/host-test.md). SimeeRunner.java, HostArtDexer.kt and sim-core's dex_classes.rs
# have the same lists. The JVM itself has no name with one of `. ; [ /`.
NEVER = [*range(0x20), *map(ord, "!\"#%&'()*+,:<=>?@\\]^`{|}~"), *range(0x7F, 0xA0), *range(0x200B, 0x2010), *range(0x2028, 0x202F), 0xFEFF, *range(0xFFF0, 0x10000)]
SPACES = [0x20, 0xA0, 0x1680, *range(0x2000, 0x200B), 0x202F, 0x205F, 0x3000]
BASE = 0xF000


class Names:
    """Class files with the names a dex of an API level can't hold changed to ones it can.

    Only references to names change: the constant pool gets new entries at its end, and the class,
    member, descriptor and signature indexes point at those. An old entry stays as it is, since a
    string constant or an annotation's value may be the same entry, and a string that holds a name
    (one for Class.forName) isn't touched. The exception is Kotlin's @Metadata: kotlin-reflect looks
    each function it lists up by its name there, and JUnit 6 asks it about a class's `suspend` tests."""

    def __init__(self, api):
        chars = NEVER + (SPACES if api < 30 else [])
        self.table = {c: BASE + c for c in chars}
        self.back = {BASE + c: c for c in chars}
        self.any = re.compile("[" + re.escape("".join(map(chr, chars))) + "]")
        self.fixed = functools.lru_cache(maxsize=1 << 16)(self._fixed)

    def name(self, s):
        """A member's name, or a class's with its package and slashes."""
        return s if s in ("<init>", "<clinit>") else s.translate(self.table)

    def original(self, text):
        """`text` with every changed name in it as it was."""
        return text.translate(self.back)

    def _descriptor(self, s):
        return re.sub("L[^;]*;", lambda m: m[0].translate(self.table), s)

    def _type(self, s, i, out):
        """Copies the type at `i` of the generic signature `s` to `out`; returns where it ends."""
        while s[i] in "[^+-":
            out.append(s[i])
            i += 1
        if s[i] == "T":
            end = s.index(";", i) + 1
            out.append(s[i:end])
            return end
        if s[i] != "L":
            out.append(s[i])
            return i + 1
        while s[i] != ";":  # at L, or at the dot before a nested class
            end = re.compile("[^<;.]*").match(s, i + 1).end()
            out += (s[i], self.name(s[i + 1 : end]))
            i = end
            if s[i] == "<":
                out.append("<")
                i += 1
                while s[i] != ">":
                    i = self._type(s, i, out)
                out.append(">")
                i += 1
        out.append(";")
        return i + 1

    def _signature(self, s):
        out, i = [], 0
        if s[0] == "<":
            out.append("<")
            i = 1
            while s[i] != ">":
                end = s.index(":", i)
                out.append(s[i:end])
                i = end
                while s[i] == ":":
                    out.append(":")
                    i += 1
                    if s[i] != ":":
                        i = self._type(s, i, out)
            out.append(">")
            i += 1
        while i < len(s):
            if s[i] in "()":
                out.append(s[i])
                i += 1
            else:
                i = self._type(s, i, out)
        return "".join(out)

    def _fixed(self, kind, raw):
        """The bytes of the entry to use for `raw`, itself when it can stay."""
        s = raw.replace(b"\xc0\x80", b"\0").decode("utf-8", "surrogatepass")
        if not self.any.search(s):
            return raw
        new = {"name": self.name, "descriptor": self._descriptor, "signature": self._signature}[kind](s)
        # A class file holds a character past U+FFFF as its two surrogates.
        new = re.sub("[\U00010000-\U0010ffff]", lambda m: chr(0xD7C0 + (ord(m[0]) >> 10)) + chr(0xDC00 | ord(m[0]) & 0x3FF), new)
        return raw if new == s else new.encode("utf-8", "surrogatepass")

    def rewrite(self, data):
        """The class file `data`, itself when it has no such name or can't be read (D8 then says why)."""
        try:
            return _ClassFile(data, self.fixed).rewritten()
        except (IndexError, KeyError, ValueError, OverflowError):
            return data


DESCRIPTOR = re.compile(rb"(\((\[*([BCDFIJSZ]|L[^;]+;))*\))?\[*([BCDFIJSZV]|L[^;]+;)")


class _ClassFile:
    """One pass over a class file (JVM specification, chapter 4) that points names at `fixed` ones."""

    def __init__(self, data, fixed):
        self.data, self.fixed = data, fixed
        self.out = None  # a copy, once something changes
        self.added = []
        self.new = {}  # (kind, index) -> the index to use
        self.members = set()  # the names of the fields and methods it declares

    def u2(self, at):
        return self.data[at] << 8 | self.data[at + 1]

    def u4(self, at):
        return self.u2(at) << 16 | self.u2(at + 2)

    def point(self, at, kind):
        """The u2 at `at` is the index of an Utf8 entry used as `kind`."""
        key = kind, self.u2(at)
        index = self.new.get(key)
        if index is None:
            raw = self.utf8[key[1]]
            new = self.fixed(kind, raw)
            index = key[1]
            if new != raw:
                if new not in self.added:
                    self.added.append(new)
                index = self.count + self.added.index(new)
            self.new[key] = index
        if index != key[1]:
            self.out = self.out or bytearray(self.data)
            self.out[at : at + 2] = index.to_bytes(2, "big")

    def rewritten(self):
        at = self.pool()
        end = at
        at += 6
        at += 2 + 2 * self.u2(at)
        for _ in range(2):  # fields, then methods
            count = self.u2(at)
            at += 2
            for _ in range(count):
                self.members.add(self.utf8[self.u2(at + 2)])
                self.point(at + 2, "name")
                self.point(at + 4, "descriptor")
                at = self.attributes(at + 6)
        self.attributes(at)
        if self.out is None:
            return self.data
        self.out[8:10] = (self.count + len(self.added)).to_bytes(2, "big")
        self.out[end:end] = b"".join(b"\1" + len(a).to_bytes(2, "big") + a for a in self.added)
        return bytes(self.out)

    def pool(self):
        """Reads the constant pool, and points at names from it; returns where it ends."""
        if self.data[:4] != b"\xca\xfe\xba\xbe":
            raise ValueError("not a class file")
        size = {3: 5, 4: 5, 5: 9, 6: 9, 7: 3, 8: 3, 9: 5, 10: 5, 11: 5, 12: 5, 15: 4, 16: 3, 17: 5, 18: 5, 19: 3, 20: 3}
        self.count, self.utf8 = self.u2(8), {}
        data, utf8, i, at, uses = self.data, self.utf8, 1, 10, []
        while i < self.count:
            tag = data[at]
            if tag == 1:
                end = at + 3 + self.u2(at + 1)
                utf8[i] = data[at + 3 : end]
                at = end
            else:
                if tag in (7, 12, 16):
                    uses.append((tag, at + 1))
                at += size[tag]
            i += 2 if tag in (5, 6) else 1  # a long or a double takes two indexes
        for tag, use in uses:
            if tag == 12:
                self.point(use, "name")
                self.point(use + 2, "descriptor")
            else:  # a Class entry is a name, or an array's descriptor
                self.point(use, "name" if tag == 7 and utf8[self.u2(use)][:1] != b"[" else "descriptor")
        return at

    def attributes(self, at):
        count = self.u2(at)
        at += 2
        for _ in range(count):
            name, start = self.utf8[self.u2(at)], at + 6
            at = start + self.u4(at + 2)
            if name == b"Code":
                code_end = start + 8 + self.u4(start + 4)
                self.attributes(code_end + 2 + 8 * self.u2(code_end))
            elif name == b"Signature":
                self.point(start, "signature")
            elif name == b"InnerClasses":
                for e in range(start + 2, start + 2 + 8 * self.u2(start), 8):
                    if self.u2(e + 4):
                        self.point(e + 4, "name")
            elif name in (b"LocalVariableTable", b"LocalVariableTypeTable"):
                for e in range(start + 2, start + 2 + 10 * self.u2(start), 10):
                    self.point(e + 6, "descriptor" if name == b"LocalVariableTable" else "signature")
            elif name == b"Record":
                e = start + 2
                for _ in range(self.u2(start)):
                    self.point(e, "name")
                    self.point(e + 2, "descriptor")
                    e = self.attributes(e + 4)
            elif name == b"AnnotationDefault":
                self.value(start)
            elif name in (b"RuntimeVisibleAnnotations", b"RuntimeInvisibleAnnotations"):
                self.annotations(start)
            elif name in (b"RuntimeVisibleParameterAnnotations", b"RuntimeInvisibleParameterAnnotations"):
                e = start + 1
                for _ in range(self.data[start]):
                    e = self.annotations(e)
            elif name in (b"RuntimeVisibleTypeAnnotations", b"RuntimeInvisibleTypeAnnotations"):
                e = start + 2
                for _ in range(self.u2(start)):
                    e = self.annotation(self.target(e))
        return at

    def annotations(self, at):
        count = self.u2(at)
        at += 2
        for _ in range(count):
            at = self.annotation(at)
        return at

    def target(self, at):
        """Where the annotation of a type_annotation starts: past its target and path."""
        kind = self.data[at]
        at += 1
        if kind in (0x40, 0x41):  # a local variable's ranges
            at += 2 + 6 * self.u2(at)
        elif kind in (0x00, 0x01, 0x16):
            at += 1
        elif 0x47 <= kind <= 0x4B:
            at += 3
        elif not 0x13 <= kind <= 0x15:
            at += 2
        return at + 1 + 2 * self.data[at]

    def annotation(self, at):
        kotlin = self.utf8[self.u2(at)] == b"Lkotlin/Metadata;"
        self.point(at, "descriptor")
        count = self.u2(at + 2)
        at += 4
        for _ in range(count):
            if kotlin and self.utf8[self.u2(at)] == b"d2":
                self.metadata(at + 2)
            self.point(at, "name")
            at = self.value(at + 2)
        return at

    def metadata(self, at):
        """The array of strings Kotlin's @Metadata takes names from: this class's members and descriptors."""
        for e in range(at + 3, at + 3 + 3 * self.u2(at + 1), 3):
            text = self.utf8[self.u2(e + 1)]
            if text in self.members:
                self.point(e + 1, "name")
            elif DESCRIPTOR.fullmatch(text):
                self.point(e + 1, "descriptor")

    def value(self, at):
        """An element_value: its class and enum constant names change, its strings don't."""
        tag = chr(self.data[at])
        at += 1
        if tag == "@":
            return self.annotation(at)
        if tag == "[":
            count = self.u2(at)
            at += 2
            for _ in range(count):
                at = self.value(at)
            return at
        if tag in "ec":
            self.point(at, "descriptor")
        if tag == "e":
            self.point(at + 2, "name")
            return at + 4
        return at + 2


def die(msg):
    print(f"test-dex: {msg}", file=sys.stderr)
    sys.exit(1)


def sdk():
    root = os.environ.get("ANDROID_HOME") or os.environ.get("ANDROID_SDK_ROOT")
    if not root or not os.path.isdir(root):
        die("set ANDROID_HOME to an Android SDK with build-tools and a platform")
    return root


def newest_d8(root):
    """The d8.jar of the newest build-tools directory under `root`."""

    def version(d):
        return [int(x) if x.isdigit() else 0 for x in re.split(r"[.\-]", os.path.basename(d))]

    for d in sorted(glob.glob(os.path.join(root, "build-tools", "*")), key=version, reverse=True):
        jar = os.path.join(d, "lib", "d8.jar")
        if os.path.isfile(jar):
            return jar
    return None


def entries(path):
    """(name, bytes) of everything in a jar or a class directory, directories left out."""
    if os.path.isdir(path):
        for dp, dirs, files in os.walk(path):
            dirs.sort()
            for f in sorted(files):
                p = os.path.join(dp, f)
                with open(p, "rb") as h:
                    yield os.path.relpath(p, path).replace(os.sep, "/"), h.read()
    elif zipfile.is_zipfile(path):
        with zipfile.ZipFile(path) as z:
            for n in z.namelist():
                if not n.endswith("/"):
                    yield n, z.read(n)


def is_class(name):
    """Whether a classpath entry is a class the runtime loads by name."""
    return name.endswith(".class") and not name.startswith("META-INF/") and os.path.basename(name) not in ("module-info.class", "package-info.class")


def is_framework_stub(path):
    """Whether a jar is a stand-in for the platform (the SDK's android.jar, or Gradle's mockable copy)."""
    if not os.path.isfile(path) or not zipfile.is_zipfile(path):
        return False
    with zipfile.ZipFile(path) as z:
        names = set(z.namelist())
    return {"android/app/Activity.class", "android/os/Build.class", "android/view/View.class"} <= names


def renamed(names, sources, work):
    """`sources` for `--classpath`, each one with a name a dex can't hold as a jar with those changed."""
    out = []
    for i, source in enumerate(sources):
        classes = [(n, data, names.rewrite(data)) for n, data in entries(source) if is_class(n)]
        if any(new is not data for _, data, new in classes):
            source = os.path.join(work, f"cp{i}.jar")
            with zipfile.ZipFile(source, "w") as z:
                for n, _, new in classes:
                    z.writestr(names.name(n), new)
        out.append(source)
    return out


def dex(d8_jar, android_jar, api, out, sources, work_in, classpath=()):
    """Dexes the classes of `sources` into the jar `out`, the first of two classes of one name as a
    class loader takes it, the names a dex can't hold changed (`Names`). Classes D8 refuses are left out, a pass at a time; returns them as
    [(class, D8's reason)]. Its own files go in a directory under `work_in`."""
    work = tempfile.mkdtemp(dir=work_in)
    names, rejected = Names(api), {}
    try:
        while True:
            jar = os.path.join(work, "p.jar")
            seen = set()
            with zipfile.ZipFile(jar, "w") as z:
                for s in sources:
                    for name, data in entries(s):
                        if is_class(name) and name not in seen and name not in rejected:
                            seen.add(name)
                            z.writestr(names.name(name), names.rewrite(data))
            if not seen:
                with zipfile.ZipFile(out, "w"):
                    pass
                break
            # An argument file: a module's classpath can be longer than a command line may be.
            args = ["--release", "--force-enable-assertions", "--min-api", str(api), "--lib", android_jar, "--output", out]
            for c in classpath:
                args += ["--classpath", c]
            argfile = os.path.join(work, "args")
            with open(argfile, "w", encoding="utf-8") as h:
                h.write("\n".join(args + [jar]) + "\n")
            r = subprocess.run(["java", "-Dfile.encoding=UTF-8", "-Dstderr.encoding=UTF-8", "-cp", d8_jar, "com.android.tools.r8.D8", "@" + argfile], capture_output=True, encoding="utf-8", errors="replace")
            if r.returncode == 0:
                break
            bad = [(m[1], m[2].strip()) for m in re.finditer(r"^Error in .*?p\.jar:(.*?\.class)(?::| at)(.*(?:\n(?!Error|Warning|Compilation).*)?)", r.stderr, re.M)]
            bad = [(names.original(n), names.original(why)) for n, why in bad]
            new = {n: re.sub(r"^com\.android\.tools\.r8\.\S+: ", "", " ".join(why.split()))[:500] for n, why in bad if n in seen}
            if not new:
                # D8 reads the odd class of --classpath, and gives up over a name in it. Looking for
                # one takes seconds over a module's libraries, so only then.
                fixed = renamed(names, classpath, work)
                if fixed == list(classpath):
                    die("d8 failed:\n" + names.original(r.stderr[:3000]))
                classpath = fixed
            rejected.update(new)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    return sorted((n[: -len(".class")].replace("/", "."), why) for n, why in rejected.items())


def sweep(cache):
    """Removes the library dex beyond the newest few, and parts a killed run left: a day old, longer
    than any run may take, so another run's part in the making stays."""
    def age(path):
        try:
            return time.time() - os.path.getmtime(path)
        except OSError:
            return 0  # another run removed it
    old = sorted(glob.glob(os.path.join(cache, "libraries-*.jar")), key=age)[CACHE_KEPT:]
    for path in old + [p for p in glob.glob(os.path.join(cache, ".part-*.jar")) if age(p) > PART_KEPT_S]:
        with contextlib.suppress(OSError):
            os.remove(path)


def library_dex(cache, d8_jar, android_jar, api, out, libs, work_in):
    """`dex` of the libraries, kept under `cache` by the content of every jar."""
    if not cache or not libs:
        return dex(d8_jar, android_jar, api, out, libs, work_in)
    h = hashlib.sha256(f"3 {api} {os.path.getsize(d8_jar)} {d8_jar} {android_jar}".encode())
    for p in libs:
        with open(p, "rb") as f:
            h.update(hashlib.sha256(f.read()).digest())
    os.makedirs(cache, exist_ok=True)
    kept = os.path.join(cache, f"libraries-{h.hexdigest()[:32]}.jar")
    if not os.path.isfile(kept):
        part = os.path.join(cache, f".part-{os.getpid()}.jar")
        try:
            rejected = dex(d8_jar, android_jar, api, part, libs, work_in)
            with zipfile.ZipFile(part, "a") as z:
                z.writestr(REJECTED, json.dumps(rejected))
            os.replace(part, kept)
        finally:
            if os.path.exists(part):
                os.remove(part)
    os.utime(kept)
    shutil.copy(kept, out)
    sweep(cache)
    with zipfile.ZipFile(out) as z:
        return [tuple(r) for r in json.loads(z.read(REJECTED))]


def store_dex(z, name, data):
    """Stored on a multiple of 4, the only place ART maps a dex from."""
    info = zipfile.ZipInfo(name)
    # An extra field is 4 bytes and what it holds. This one is zipalign's.
    padding = -(z.fp.tell() + 30 + len(name)) % 4
    if padding:
        info.extra = struct.pack("<HH", 0xD935, padding) + bytes(padding)
    z.writestr(info, data)


def join(out, dex_jars, sources):
    """One jar of the dex of `dex_jars` in order, then the resources of `sources` (jars and
    directories), META-INF/services merged. Stored, so ART maps the dex from the file."""
    services, seen, n = {}, set(), 0
    with zipfile.ZipFile(out, "w", zipfile.ZIP_STORED) as o:
        for jar in dex_jars:
            with zipfile.ZipFile(jar) as z:
                names = [x for x in z.namelist() if re.fullmatch(r"classes\d*\.dex", x)]
                for name in sorted(names, key=lambda x: int(x[7:-4] or 1)):
                    n += 1
                    store_dex(o, "classes.dex" if n == 1 else f"classes{n}.dex", z.read(name))
        for s in sources:
            for name, data in entries(s):
                if name.endswith((".class", ".dex", ".SF", ".RSA", ".DSA")) or name.startswith(("META-INF/MANIFEST", "META-INF/versions/", "META-INF/simee/")):
                    continue
                if name.startswith("META-INF/services/"):
                    services.setdefault(name, []).append(data.decode("utf-8", "replace").rstrip("\n"))
                elif name not in seen:
                    seen.add(name)
                    o.writestr(name, data)
        for name, lines in services.items():
            o.writestr(name, "\n".join(lines) + "\n")


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--project", required=True, help="the Gradle project's directory")
    ap.add_argument("--module", required=True, help="the module's path, :protocol or :playground:demos")
    ap.add_argument("--task", help="the unit test task (default: testDebugUnitTest for an Android module, else test)")
    ap.add_argument("--api", type=int, default=35, help="the API level to dex for (default 35)")
    ap.add_argument("--out", required=True, help="where tests.jar and classpath.jar go")
    ap.add_argument("--cache", help="where the libraries' dex is kept between runs (default: nowhere)")
    a = ap.parse_args()
    project = os.path.realpath(a.project)
    module = ":" + a.module.strip(":")
    mod_dir = os.path.join(project, *[s for s in module.split(":") if s])
    root = sdk()
    d8_jar = newest_d8(root) or die("no build-tools with lib/d8.jar under " + root)
    android_jar = os.path.join(root, "platforms", f"android-{a.api}", "android.jar")
    if not os.path.isfile(android_jar):
        die(f"no {android_jar}: install platforms;android-{a.api}")
    if not shutil.which("java"):
        die("no java on the PATH: D8 needs a JDK")
    task = a.task
    if not task:
        build_file = ""
        for f in ("build.gradle.kts", "build.gradle"):
            if os.path.isfile(os.path.join(mod_dir, f)):
                with open(os.path.join(mod_dir, f), encoding="utf-8", errors="replace") as h:
                    build_file = h.read()
                break
        # The markers of `sim_core::gradle_test::default_task`.
        android = r"com\.android\.|automobile\.android-|android-library|android-application|androidApplication|androidLibrary|android \{"
        task = "testDebugUnitTest" if re.search(android, build_file) else "test"
    gradle = os.path.join(project, "gradlew")
    gradle = gradle if os.access(gradle, os.X_OK) else (shutil.which("gradle") or die("no gradlew in the project and no gradle on PATH"))
    out = os.path.abspath(a.out)
    os.makedirs(out, exist_ok=True)
    # Under `out`, which the caller removes: a killed run can't clean up after itself.
    work = tempfile.mkdtemp(dir=out)
    try:
        init = os.path.join(work, "cp.init.gradle")
        with open(init, "w", encoding="utf-8") as h:
            h.write(INIT)
        cp_out = os.path.join(work, "cp.txt")
        env = dict(os.environ, SIMEE_TEST_TASK=task, SIMEE_CP_OUT=cp_out)
        path = module if module != ":" else ""
        cmd = [gradle, "--console=plain", "--no-configuration-cache", "-I", init, f"{path}:simeePrintTestCp"]
        r = subprocess.run(cmd, cwd=project, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, errors="replace")
        if r.returncode != 0 or not os.path.exists(cp_out):
            die("gradle failed:\n" + (r.stdout + r.stderr)[-3000:])

        def paths(name):
            with open(name, encoding="utf-8") as h:
                return [line for line in h.read().split("\n") if line and os.path.exists(line)]

        tests = paths(cp_out + ".tests")
        rest = [p for p in paths(cp_out) if p not in tests and not is_framework_stub(p)]
        # Jars from outside the project change rarely: they are dexed on their own, and kept.
        libs = [p for p in rest if os.path.isfile(p) and not os.path.realpath(p).startswith(project + os.sep)]
        own = [p for p in rest if p not in libs]
        # --classpath takes class directories as they are, and jars.
        needs = [p for p in rest if os.path.isdir(p) or zipfile.is_zipfile(p)]
        tests_dex, own_dex, libs_dex = (os.path.join(work, n) for n in ("tests.jar", "own.jar", "libs.jar"))
        bad_tests = dex(d8_jar, android_jar, a.api, tests_dex, tests, work, classpath=needs)
        bad_rest = dex(d8_jar, android_jar, a.api, own_dex, own, work, classpath=[p for p in needs if p in libs])
        bad_rest += library_dex(a.cache, d8_jar, android_jar, a.api, libs_dex, libs, work)
        for c, why in bad_tests + bad_rest:
            print(f"test-dex: left out {c}: D8 refuses it: {why}", file=sys.stderr)
        with zipfile.ZipFile(tests_dex) as z:
            if "classes.dex" not in z.namelist():
                die("no test class could be dexed: " + ("D8 refused " + ", ".join(c for c, _ in bad_tests) if bad_tests else f"{module} has no unit test classes"))
        listed = [{"class": c, "reason": why, "test": True} for c, why in bad_tests] + [{"class": c, "reason": why, "test": False} for c, why in bad_rest]
        join(os.path.join(out, "tests.jar"), [tests_dex], [tests_dex])
        with zipfile.ZipFile(os.path.join(out, "tests.jar"), "a") as z:
            z.writestr(REJECTED, json.dumps(listed))
        join(os.path.join(out, "classpath.jar"), [own_dex, libs_dex], tests + rest)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    print(f"{out}/tests.jar and {out}/classpath.jar ({len(bad_tests)} test class(es) and {len(bad_rest)} other(s) left out)")
    print(f"simee host-test --install --tests {out}/tests.jar --classpath {out}/classpath.jar --cwd {mod_dir}")


if __name__ == "__main__":
    main()
