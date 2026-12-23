"""both.py REPO: host_test on host ART over Bazel's dex and over Gradle's, module by module, then the edges."""
import collections, json, os, pathlib, shutil, subprocess, sys, time
repo = pathlib.Path(sys.argv[1]); out = repo / "out"; out.mkdir(exist_ok=True)
android = "ondevice/android"
bad = []
def say(*a, **k): print(*a, flush=True, **k)
def check(ok, what):
    say("ok  " if ok else "FAIL", what)
    if not ok: bad.append(what)
def simee(name, module, *extra, root=repo, path=None):
    env = dict(os.environ, **({"PATH": path} if path else {}))
    t = time.time()
    r = subprocess.run([str(repo / "target/debug/simee"), "host-test", "--project", str(root / android), "--module", module, "--json", *extra], capture_output=True, text=True, env=env, cwd=root)
    try: v = json.loads(r.stdout)
    except ValueError: v = {"error": (r.stdout + r.stderr)[-1500:]}
    v["wall"] = round(time.time() - t, 1); v["exit"] = r.returncode
    (out / f"{name}.json").write_text(json.dumps(v, indent=1))
    return v
def native(name, module, *extra, **k): return simee(name, module, "--install", "--backend", "native", *extra, **k)
gradlew = repo / android / "gradlew"
class NoGradle:
    """Gradle can't run: a call that reaches it leaves a mark."""
    def __enter__(self):
        self.text, self.mode = gradlew.read_bytes(), gradlew.stat().st_mode
        gradlew.write_text(f"#!/bin/sh\ntouch {repo}/out/GRADLE-RAN\nexit 99\n")
    def __exit__(self, *a):
        gradlew.write_bytes(self.text); gradlew.chmod(self.mode)
        check(not (out / "GRADLE-RAN").exists(), "no Gradle")
def table(v): return collections.Counter((r["class"], r["test"], r["status"]) for r in v.get("results", []))
def short(v): return v.get("error") or {k: v.get(k) for k in ("status", "tests", "ok", "failures", "errors", "ignored", "prepare_ms", "prepared_with", "duration_ms", "wall")}
MODULES = [(":playground:demos", 1), (":playground:discover", 1), (":playground:design:system", 1), (":prototype-saved", 1), (":protocol", 0), (":test-plan-validation", 0), (":junit-runner", 0)]
def sh(*a, **k): return subprocess.run(a, capture_output=True, text=True, **k)
part = sys.argv[2]
# One disk cache, so the workspace at a path with a space builds little again; out of the way before the timings.
if part == "edges": (repo / "user.bazelrc").write_text("build --disk_cache=/tmp/disk-cache\n")
for module, is_android in MODULES if part == "modules" else MODULES[:1]:
    n = module.strip(":").replace(":", "-")
    say("\n==", module)
    with NoGradle(): b = native(n + "-bazel", module)
    g = native(n + "-gradle", module, "--task", "testDebugUnitTest" if is_android else "test")
    say("bazel ", short(b)); say("gradle", short(g))
    a, c = table(b), table(g)
    for k in sorted((a - c))[:20]: say("  only bazel ", k)
    for k in sorted((c - a))[:20]: say("  only gradle", k)
    refused = lambda v: sorted(r["class"] for r in v.get("results", []) if "D8 refused" in r.get("stack", ""))
    check(b.get("prepared_with") == "bazel" and g.get("prepared_with") == "gradle", "made as asked")
    check(a == c and sum(a.values()) > 0, f"{module}: the same {sum(a.values())} results"); check(refused(b) == refused(g), f"refused classes: {len(refused(b))}")
if part == "modules":
    say("\nFAILED:" if bad else "\nall ok", *bad, sep="\n  "); sys.exit(bool(bad))
say("\n== a module whose own code is one resource")
m = repo / android / "resonly"
for f, text in {"BUILD.bazel": 'load("//bazel/android:defs.bzl", "android_jvm_module")\nandroid_jvm_module(test_deps = ["@maven//:junit_junit"])\n',
    "src/main/resources/hello.txt": "hello",
    "src/test/kotlin/ResTest.kt": "import org.junit.Assert.assertEquals\nimport org.junit.Test\nclass ResTest { @Test fun reads() = assertEquals(\"hello\", javaClass.getResource(\"/hello.txt\")!!.readText()) }\n"}.items():
    (m / f).parent.mkdir(parents=True, exist_ok=True); (m / f).write_text(text)
v = native("resonly", ":resonly"); check(v.get("passed") and v.get("tests") == 1, f"it reads it: {short(v)} {str(v.get('results'))[:600]}")
shutil.rmtree(m)
say("\n== edges")
demos = repo / android / "playground/demos/src/test/kotlin"; demo = next(demos.rglob("PointerProbeFormatterTest.kt")).parent
new = demo / "ZBench.kt"
with NoGradle():
    good = len(json.loads((out / "playground-demos-bazel.json").read_text())["results"])
    new.write_text("package dev.jasonpearson.automobile.demos\nimport org.junit.Assert.assertEquals\nimport org.junit.Test\n"
      "class BenchFailTest { @Test fun fails() = assertEquals(\"four\", 4, 5)\n @Test fun asserts() { kotlin.assert(false) } }\nclass BenchRefusedTest { @Test fun `one, two`() {} }\n")
    v = native("edge-fail", ":playground:demos"); by = {(r["class"].split(".")[-1], r["test"]): r for r in v.get("results", [])}
    say(short(v)); check(by.get(("BenchFailTest", "fails"), {}).get("status") == "failure", "a failing test fails")
    check(by.get(("BenchFailTest", "asserts"), {}).get("status") in ("failure", "error"), "assert is on")
    r = by.get(("BenchRefusedTest", "<class>"), {}); check(r.get("status") == "error" and "one, two" in r.get("stack", ""), "a refused class is named: " + r.get("stack", "")[:200])
    v = simee("edge-auto", ":playground:demos"); check(v.get("backend_used") == "stock" and "bazel" in v and "BenchRefusedTest" in str(v.get("fallback_reason")), f"auto: a refused class sends it to bazel test: {v.get('fallback_reason')}")
    new.write_text("package dev.jasonpearson.automobile.demos\nclass Broken { val x: Int = \"no\" }\n")
    for name, extra in (("native", ("--backend", "native")), ("auto", ())):
        v = simee("edge-broken-" + name, ":playground:demos", *extra); check("error" in v and v["exit"] != 0 and "ZBench.kt" in v["error"], f"a build that fails is an error ({name}): {v.get('error', short(v))[-400:]}")
    new.unlink()
    v = native("edge-after", ":playground:demos"); check(len(v.get("results", [])) == good and v.get("passed"), f"the removed classes are gone: {short(v)}")
    v = simee("auto", ":playground:demos"); check(v.get("backend_used") == "native" and v.get("prepared_with") == "bazel", f"auto is native: {short(v)}")
say("\n== a path with a space")
spaced = pathlib.Path("/tmp/a b/si mee"); spaced.parent.mkdir(exist_ok=True)
say(sh("git", "worktree", "add", "--detach", str(spaced), "HEAD", cwd=repo).stderr[-200:])
(spaced / "user.bazelrc").write_text("build --disk_cache=/tmp/disk-cache\n")
sh("bazel", "shutdown", cwd=repo); sh(str(gradlew), "--stop", cwd=repo / android)
(spaced / android / "gradlew").write_text("#!/bin/sh\nexit 99\n")
for m in (":playground:demos",):
    v = native("spaced" + m.replace(":", "-"), m, root=spaced); w = json.loads((out / (m.strip(":").replace(":", "-") + "-bazel.json")).read_text())
    say(short(v)); check(v.get("prepared_with") == "bazel" and table(v) == table(w) and len(table(v)) > 0, f"{m} in {spaced}")
say("\n== no bazel on the PATH")
where = {os.path.dirname(p) for n in ("bazel", "bazelisk") for p in [shutil.which(n)] if p}
farm = pathlib.Path("/tmp/nobazel"); farm.mkdir()
for d in where:
    for f in pathlib.Path(d).iterdir():
        if f.name not in ("bazel", "bazelisk") and not (farm / f.name).exists(): (farm / f.name).symlink_to(f)
path = ":".join(str(farm) if p in where else p for p in os.environ["PATH"].split(":"))
v = native("no-bazel", ":playground:demos", path=path); check(v.get("prepared_with") == "gradle" and "on the PATH" in str(v.get("notes")), f"Gradle, and says why: {v.get('notes')}, {short(v)}")
sh("bazel", "shutdown", cwd=spaced); (repo / "user.bazelrc").unlink()
say("\n== timings, :protocol")
test = repo / android / "protocol/src/test/kotlin/dev/jasonpearson/automobile/protocol/EmitContextResolverTest.kt"
text = test.read_text(); head = "fun eventFieldsAreOmittedEvenWhenDefaultsAreEncoded()"
one = ("--filter", "*.EmitContextResolverTest")
def edit(n):
    i = text.index("\n", text.index(head)); test.write_text(text[:i] + f"\n    check({n} == {n})" + text[i:])
for way, extra in (("bazel", ()), ("gradle", ("--task", "test"))):
    # Cold: no outputs of the project's, everything downloaded, no kept dex, the build tool's server warm.
    if way == "bazel": sh("bazel", "clean", cwd=repo)
    else:
        sh(str(gradlew), "clean", "--no-build-cache", cwd=repo / android)
        shutil.rmtree(pathlib.Path(os.environ["ANDROID_HOME"]) / "simee/host-art/dex", ignore_errors=True)
    row = [native(f"time-{way}-cold", ":protocol", *one, *extra).get("prepare_ms")]
    row += [[native(f"time-{way}-warm", ":protocol", *one, *extra).get("prepare_ms") for _ in range(3)]]
    edits = []
    for n in range(3): edit(n + 10 * (way == "gradle")); edits.append(native(f"time-{way}-edit", ":protocol", *one, *extra).get("prepare_ms"))
    test.write_text(text); say(way, "cold, warm, edited (ms):", *row, edits)
say("\nFAILED:" if bad else "\nall ok", *bad, sep="\n  ")
sys.exit(bool(bad))
