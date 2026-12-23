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

D8 refuses a class it can't express in dex (a Kotlin test named `` `a, b` `` has a comma). Each such
class is left out so the rest of the module runs, and is named with D8's reason on stderr and in
`META-INF/simee/rejected.json` inside tests.jar, which `host_test` reads: a test class left out is an
error of the run, never missing from it.
"""
import argparse
import contextlib
import glob
import hashlib
import json
import os
import re
import shutil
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


def dex(d8_jar, android_jar, api, out, sources, work_in, classpath=()):
    """Dexes the classes of `sources` into the jar `out`, the first of two classes of one name as a
    class loader takes it. Classes D8 refuses are left out, a pass at a time; returns them as
    [(class, D8's reason)]. Its own files go in a directory under `work_in`."""
    work = tempfile.mkdtemp(dir=work_in)
    rejected = {}
    try:
        while True:
            jar = os.path.join(work, "p.jar")
            seen = set()
            with zipfile.ZipFile(jar, "w") as z:
                for s in sources:
                    for name, data in entries(s):
                        if is_class(name) and name not in seen and name not in rejected:
                            seen.add(name)
                            z.writestr(name, data)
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
            new = {n: re.sub(r"^com\.android\.tools\.r8\.\S+: ", "", " ".join(why.split()))[:500] for n, why in bad if n in seen}
            if not new:
                die("d8 failed:\n" + r.stderr[:3000])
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
    h = hashlib.sha256(f"2 {api} {os.path.getsize(d8_jar)} {d8_jar} {android_jar}".encode())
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
                    o.writestr("classes.dex" if n == 1 else f"classes{n}.dex", z.read(name))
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
        with zipfile.ZipFile(tests_dex, "a") as z:
            listed = [{"class": c, "reason": why, "test": True} for c, why in bad_tests] + [{"class": c, "reason": why, "test": False} for c, why in bad_rest]
            z.writestr(REJECTED, json.dumps(listed))
        shutil.copy(tests_dex, os.path.join(out, "tests.jar"))
        join(os.path.join(out, "classpath.jar"), [own_dex, libs_dex], tests + rest)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    print(f"{out}/tests.jar and {out}/classpath.jar ({len(bad_tests)} test class(es) and {len(bad_rest)} other(s) left out)")
    print(f"simee host-test --install --tests {out}/tests.jar --classpath {out}/classpath.jar --cwd {mod_dir}")


if __name__ == "__main__":
    main()
