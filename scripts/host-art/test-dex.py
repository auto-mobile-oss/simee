#!/usr/bin/env python3
"""Dexes a Gradle module's unit tests for `simee host_test` (#4486).

    python3 -I scripts/host-art/test-dex.py --project ondevice/android --module :protocol --out out [--task test] [--api 35]

Runs Gradle to build the module's unit test classes and print the classpath its test task uses, then
turns it into what host ART loads:

  <out>/tests.jar      the test classes' dex (`host_test`'s `tests`)
  <out>/classpath.jar  everything the tests need, as dex with the jars' resources beside it, and
                       `META-INF/services` files merged (`host_test`'s `classpath`)

and prints the `simee host_test` command for them. Needs a JDK (D8 runs on it), Gradle (the
project's `gradlew`, else `gradle`) and the Android SDK's build tools (`ANDROID_HOME`, for `d8` and
the platform's `android.jar`). Gradle's own mockable `android.jar` is left out: the framework comes
from the runtime (`framework: true`).

D8 refuses a class that holds a name a dex can't have (a Kotlin test named `` `a, b` `` has a
comma): this lists each such class on stderr and leaves it out, so the rest of the module runs.
"""
import argparse
import glob
import os
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile

INIT = """\
allprojects { p ->
  p.tasks.register("simeePrintTestCp") {
    def t = p.tasks.findByName(System.getenv("SIMEE_TEST_TASK")) ?: p.tasks.findByName("test")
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


def as_jar(path, work, n):
    """A class directory as a jar; a jar as it is."""
    if os.path.isdir(path):
        jar = os.path.join(work, f"dir{n}.jar")
        with zipfile.ZipFile(jar, "w") as z:
            for dp, _, files in os.walk(path):
                for f in files:
                    p = os.path.join(dp, f)
                    z.write(p, os.path.relpath(p, path))
        return jar
    return path


def d8(d8_jar, android_jar, api, out, programs, libs, classpath=()):
    """Dexes `programs`; classes D8 refuses are dropped one pass at a time. Returns the dropped names."""
    work = tempfile.mkdtemp()
    classes = os.path.join(work, "classes")
    for j in programs:
        zipfile.ZipFile(j).extractall(classes)
    dropped = []
    try:
        while True:
            files = [os.path.join(dp, f) for dp, _, fs in os.walk(classes) for f in fs if f.endswith(".class")]
            if not files:
                with zipfile.ZipFile(out, "w"):
                    pass
                return dropped
            jar = os.path.join(work, "p.jar")
            with zipfile.ZipFile(jar, "w") as z:
                for f in files:
                    z.write(f, os.path.relpath(f, classes))
            cmd = ["java", "-Dfile.encoding=UTF-8", "-cp", d8_jar, "com.android.tools.r8.D8", "--release", "--min-api", str(api), "--lib", android_jar, "--output", out]
            for c in classpath:
                cmd += ["--classpath", c]
            r = subprocess.run(cmd + [jar] + list(libs), capture_output=True, text=True)
            if r.returncode == 0:
                return dropped
            bad = re.findall(r"^Error in .*?\.jar:(.*?\.class):", r.stderr, re.M)
            if not bad:
                die("d8 failed:\n" + r.stderr[:3000])
            for b in bad:
                os.remove(os.path.join(classes, b))
                dropped.append(b[: -len(".class")].replace("/", "."))
    finally:
        shutil.rmtree(work, ignore_errors=True)


def with_resources(out, dex_jar, sources):
    """`dex_jar` plus the resources of `sources` (jars and directories), META-INF/services merged."""
    files, services = {}, {}
    for s in sources:
        if os.path.isdir(s):
            entries = ((os.path.relpath(os.path.join(dp, f), s), open(os.path.join(dp, f), "rb").read()) for dp, _, fs in os.walk(s) for f in fs)
        elif zipfile.is_zipfile(s):
            z = zipfile.ZipFile(s)
            entries = ((n, z.read(n)) for n in z.namelist())
        else:
            continue
        for name, data in entries:
            if name.endswith((".class", "/")) or name.startswith(("META-INF/MANIFEST", "META-INF/versions/")) or name.endswith((".SF", ".RSA", ".DSA")):
                continue
            if name.startswith("META-INF/services/"):
                services.setdefault(name, []).append(data.decode().rstrip("\n"))
            else:
                files.setdefault(name, data)
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as o:
        d = zipfile.ZipFile(dex_jar)
        for n in d.namelist():
            o.writestr(n, d.read(n))
        for n, data in files.items():
            o.writestr(n, data)
        for n, lines in services.items():
            o.writestr(n, "\n".join(lines) + "\n")


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--project", required=True, help="the Gradle project's directory")
    ap.add_argument("--module", required=True, help="the module's path, :protocol or :playground:demos")
    ap.add_argument("--task", help="the unit test task (default: testDebugUnitTest for an Android module, else test)")
    ap.add_argument("--api", type=int, default=35, help="the API level to dex for (default 35)")
    ap.add_argument("--out", required=True, help="where tests.jar and classpath.jar go")
    a = ap.parse_args()
    project = os.path.abspath(a.project)
    module = ":" + a.module.strip(":")
    root = sdk()
    d8_jar = newest_d8(root) or die("no build-tools with lib/d8.jar under " + root)
    android_jar = os.path.join(root, "platforms", f"android-{a.api}", "android.jar")
    if not os.path.isfile(android_jar):
        die(f"no {android_jar}: install platforms;android-{a.api}")
    task = a.task
    if not task:
        mod_dir = os.path.join(project, *module.strip(":").split(":"))
        build_file = next((open(os.path.join(mod_dir, f)).read() for f in ("build.gradle.kts", "build.gradle") if os.path.isfile(os.path.join(mod_dir, f))), "")
        task = "testDebugUnitTest" if re.search(r"com\.android\.|automobile\.android-|android-library|android-application|android \{", build_file) else "test"
    gradle = os.path.join(project, "gradlew")
    gradle = gradle if os.access(gradle, os.X_OK) else (shutil.which("gradle") or die("no gradlew in the project and no gradle on PATH"))
    work = tempfile.mkdtemp()
    os.makedirs(a.out, exist_ok=True)
    try:
        init = os.path.join(work, "cp.init.gradle")
        open(init, "w").write(INIT)
        cp_out = os.path.join(work, "cp.txt")
        env = dict(os.environ, SIMEE_TEST_TASK=task, SIMEE_CP_OUT=cp_out)
        r = subprocess.run([gradle, "--console=plain", "--no-configuration-cache", "-I", init, f"{module}:simeePrintTestCp"], cwd=project, env=env, capture_output=True, text=True)
        if r.returncode != 0 or not os.path.exists(cp_out):
            die("gradle failed:\n" + (r.stdout + r.stderr)[-3000:])
        cp = [l.strip() for l in open(cp_out) if l.strip()]
        tests = [l.strip() for l in open(cp_out + ".tests") if l.strip()]
        mockable = lambda p: p.endswith("/transformed/android.jar") or "/platforms/" in p
        test_jars = [as_jar(p, work, f"t{i}") for i, p in enumerate(tests) if os.path.exists(p)]
        rest = [p for p in cp if os.path.exists(p) and p not in tests and not mockable(p)]
        rest_jars = [as_jar(p, work, f"c{i}") for i, p in enumerate(rest)]
        dex_tests = os.path.join(work, "tests-dex.jar")
        dex_rest = os.path.join(work, "classpath-dex.jar")
        dropped = d8(d8_jar, android_jar, a.api, dex_tests, test_jars, [], classpath=rest_jars)
        dropped += d8(d8_jar, android_jar, a.api, dex_rest, rest_jars, [])
        for c in dropped:
            print(f"test-dex: left out {c}: D8 refuses a name in it (not representable in dex)", file=sys.stderr)
        shutil.copy(dex_tests, os.path.join(a.out, "tests.jar"))
        with_resources(os.path.join(a.out, "classpath.jar"), dex_rest, rest)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    out = os.path.abspath(a.out)
    print(f"{out}/tests.jar and {out}/classpath.jar ({len(dropped)} class(es) left out)")
    print(f"simee host-test --install --tests {out}/tests.jar --classpath {out}/classpath.jar --cwd {os.path.join(project, *module.strip(':').split(':'))}")


if __name__ == "__main__":
    main()
