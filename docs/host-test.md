# host_test: an Android module's JUnit tests with no emulator

`host_test` (#4486) runs a module's JUnit tests without booting a device and without KVM, and answers
in the shape of an instrumentation run. It is the test tier between JVM unit tests and a booted
emulator ([research/host-art.md](research/host-art.md) section 6): the tests run on **host ART**,
Android's own runtime built for a plain Linux host, with the dex a build produced.

```bash
# Dex the module's tests (Gradle builds them, D8 dexes them), then run them on host ART:
python3 -I scripts/host-art/test-dex.py --project ondevice/android --module :playground:demos --out /tmp/demos
simee host-test --install --tests /tmp/demos/tests.jar --classpath /tmp/demos/classpath.jar \
    --cwd ondevice/android/playground/demos
# The same module through Gradle's own unit test task:
simee host-test --project ondevice/android --module :playground:demos
```

`--install` fetches the pinned runtime the first time (below); `simee host-test` exits non-zero
unless every test ran and passed. The method is `host_test` (`simee call host_test '{...}'`, and an
MCP tool in the `host` toolset, a task there), Android only, and names no device.

## Two backends

`backend: auto|native|stock` ([docs/api.md](api.md#backends)):

| | native | stock |
|---|---|---|
| Runs | host ART: `dalvikvm64` over a JUnit runner and the dex you give it | the project's Gradle unit test task |
| Input | `tests` (dex, jar or APK files holding the test classes) and `classpath` (what they need) | `project`, `module`, `task?` |
| Needs | Linux x86_64 and the pinned runtime; nothing else, not a JDK | a JDK and the project's `gradlew` (else `gradle` on the PATH) |
| Result | the runner's JSON lines | Gradle's JUnit XML reports |

`auto` runs native when `tests` is given and the host and runtime allow it, else stock when `project`
and `module` are given. The answer says `backend_used` and, after a fallback, `fallback_reason`.
A test runs the method both ways over one small fixture and checks the two answers agree
(`apps/simee/tests/e2e_host_test.rs`, and a unit test over fakes in `host_test_tests.rs`). Stock
reads an assumption failure as `ignored`: Gradle writes both as skipped.

## The answer

The shape of `am instrument`'s results:

```json
{"status": "failed", "passed": false, "summary": "FAILURES!!! Tests run: 5, Failures: 3",
 "tests": 8, "ok": 3, "failures": 2, "errors": 1, "ignored": 2, "assumption_failures": 0,
 "ending": {"kind": "completed"},
 "results": [{"class": "fixture.CalcTest", "test": "wrong", "status": "failure", "code": -2,
              "current": 2, "duration_ms": 4, "stack": "java.lang.AssertionError: expected:<4> but was:<5>\n..."}],
 "backend_used": "native"}
```

Each result's `status` is named for an instrumentation status code (`ok` 0, `error` -1,
`failure` -2, `ignored` -3, `assumption_failure` -4), and `summary` is the line `am instrument`
ends with. A run whose tests fail is a normal answer (`passed: false`, and the envelope's
`failure` says why); only a run that could not start is an error.

**A test that ends the process is never a pass.** The runner appends a `started` line before each
test and a `finished` line after it, and a `done` line at the end. A file with a test still
`started`, or with no `done`, is how the run ended:

| `status` / `ending.kind` | What happened |
|---|---|
| `exit` | the process ended with no `done`: a test called `System.exit` (its `exit_code`), or the runner failed |
| `timeout` | `timeout_s` passed; the child process was killed and the test it was in is named in `ending.during` |
| `crash` | a signal ended it (the runtime crashed): `ending.signal` |
| `no_tests` | it ended well and found nothing to run (an empty file list, a filter that matched nothing) |

The test that was running becomes an `error` result saying how the process ended.

## The native backend

**Inputs.** ART loads dex, so `tests` and `classpath` are `.dex` files or jars and APKs holding
`classes.dex`. A zip of Java class files is refused with the D8 command, since ART would find
nothing in it. `scripts/host-art/test-dex.py` makes the two files from a Gradle module: it builds the
test classes, prints the classpath Gradle's test task uses, dexes the test classes into `tests.jar`
and everything else into `classpath.jar` (with the jars' resources and `META-INF/services` files
merged beside the dex, which JUnit's engines are found through), and leaves out Gradle's mockable
`android.jar`. It needs a JDK, Gradle and the Android SDK's build tools.

D8 refuses a class with a name a dex can't hold: a Kotlin test called `` `invalid, unsorted and
duplicate requires are rejected` `` has a comma. `test-dex.py` lists each class it leaves out
(`protocol` of `ondevice/android`: 20 of 121 classes, 166 of 16,789 tests) and runs the rest.

**What runs.** JUnit 4 (through `JUnitCore`) and any JUnit Platform engine on the classpath
(Jupiter, and the vintage engine for JUnit 4 when it is there). The runner is
`crates/emu-hostart/runner/SimeeRunner.java`, checked in as a 19 KB dex built by `runner/build.sh`
(a test fails while the two disagree). `filter` is `Class`, `Class#method` or `pkg.*`, with `*` for
any run of characters. `cwd` is where the tests run: a module's own directory, as Gradle runs them,
for tests that read `../../test/fixtures`.

**The process.** Each run starts `dalvikvm64` as a child in a process group of its own, reports its
PID, waits up to `timeout_s` (900 by default, at most 4 hours) and kills that child and what it
started, nothing else. Its output is read as it comes and only the last 64 KiB are kept (the answer's
`output` carries the last 16 KiB). `jobs: N` splits the test classes over up to N processes: one
short process lists the classes, then each shard runs side by side with its own deadline.

**The runtime.** R8's prebuilt host ART of Android 15 (`art-15.0.0-beta2`, a glibc x86-64
`dalvikvm64` with libcore, ICU and its boot image), pinned in `emu-sdk`'s `hostart.rs` by URL, size
and SHA-256. `install: true` fetches it through `emu-sdk`'s verified download (resumable, deleted on
a size or hash mismatch, never unpacked unverified), keeps only the 92 MB a run loads of the 979 MB
archive under `<sdk>/simee/host-art/art-15.0.0-beta2/`, and deletes the archive. It is never fetched
at build time, and a run with no `install` and no runtime says how to get one.

**The framework.** `framework: true` boots with an API 35 system image's `android.*` on the boot
classpath: the 40-odd boot jars read out of the image in process (`emu-ext4`; the SDK's
`system-images/android-35/*/x86_64`, or `system_image`) and cached per image build, with layoutlib
15.0.1's host `libandroid_runtime` (fetched the same way, 75 MB) for the natives, the image's
`build.prop` as system properties, layoutlib's fonts, and a main `Looper`. That is the matched set
the research found runnable ([research/host-art.md](research/host-art.md) section 9): `Uri`,
`Bundle`, `Parcel` and `Bitmap` run in the end-to-end test; `Binder`, `SurfaceControl` and the
window system do not exist on host ART yet. `api` other than 35 is refused with why (API 36
needs an Android 16 host ART nobody publishes).

**Hosts.** Linux x86_64 only. Any other host answers `unsupported: host ART runs on Linux x86_64
only (this host is ...)`; the whole gate is `emu_hostart::support()`, and macOS follows with its own
build ([research/host-art.md](research/host-art.md) section 10). The crate and every other piece
build on macOS and Windows.

## Measured

A smoke run on one 4-vCPU cloud VM (Intel Xeon 2.2 GHz, 16 GB), 2026-12-20, no quiet-host gate, so
these are not [benchmark](benchmarks.md) rows (the claim waits in
[benchmarks-pending.md](benchmarks-pending.md)). Gradle: warm daemon, configuration cache on, compile
up to date, `./gradlew <task> --rerun`, median of 3. Host ART: the dex already built, a fresh process
each run, median of 3.

| Module | Tests | Host ART ran | Passed | Gradle, warm | Host ART |
|---|---|---|---|---|---|
| `playground:demos` (JUnit 4, API 35 framework on the boot classpath) | 19 | 19 | 19 | 6 s | 1.6 s |
| `protocol` (Jupiter, pure JVM, three classes of thousands of generated cases) | 16,789 | 16,623 | 16,602 | 76 s, two forks | 144 s in one process, 76 s with two |

Host ART wins where a test needs the Android runtime and is small, and ties where it is CPU-bound:
its per-process speed on `protocol` is HotSpot's (101 s in tests against 94 s in Gradle's report),
with more startup and no AOT. The D8 step is extra and comes after the project's own compile (a
minute for the 297 classpath jars of `playground:demos`, cold).

## Not yet

- **Robolectric.** 333 of `ondevice/android`'s 969 test files, 2,879 of its 7,683 tests, run under
  Robolectric and are out of scope (they need a shadowed `Application`, resources and window
  system, none of which host ART has). What they call, by the files that import it: the Compose test
  rule (`createComposeRule`, 74 files: an Activity, a window, a Choreographer, Skia drawing),
  `Context` and `ApplicationProvider` (39 and 31: an `Application` with `PackageManager` and
  resources, so `framework-res.apk` and the asset natives), `Intent` (34), `Looper` (28: a paused,
  steppable main looper), `View` and `ViewGroup` (19 and 13: inflation and a window), `Uri` (20) and
  `Bundle` (18) (these two work), `AccessibilityNodeInfo` and `AccessibilityWindowInfo` (11 and 15),
  `Settings` (11: a content provider), `Bitmap` (11), `Build` (10). The follow-up is the in-process
  fake services of research section 6.
- The other 636 files, 4,804 tests: 574 files with 4,279 tests import nothing from `android.*` and
  run on the `jvm` profile; 57 files with 503 tests use `android.*` (mostly `InputType` constants,
  `Log`, accessibility classes) and need `framework: true`, where they see the real framework instead
  of Gradle's mockable `android.jar`; 5 files with 22 tests use mockk or Mockito, whose JVM agents
  host ART can't load.
- API 36 and later: needs a host ART built from an Android 16 branch.
- A test whose NDK libraries need bionic: host ART links glibc.
- macOS and Windows hosts answer `unsupported`.
