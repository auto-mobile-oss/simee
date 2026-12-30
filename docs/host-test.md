# host_test: an Android module's JUnit tests with no emulator

`host_test` (#4486) runs a module's JUnit tests without booting a device and without KVM, and answers
in the shape of an instrumentation run. It is the test tier between JVM unit tests and a booted
emulator ([research/host-art.md](research/host-art.md) section 6): the tests run on **host ART**,
Android's own runtime built for a plain Linux host or an Apple silicon Mac, with the dex a build produced. Tests that need
**Robolectric** run on a plain JVM instead, through the project's Bazel build.

```bash
# On Linux x86_64 or an Apple silicon Mac: build the module's tests, dex them and run them on host ART. Anywhere else, or
# when they can't run there, the same command runs the project's own build tool and says why.
simee host-test --install --project ondevice/android --module :playground:demos
# One class, one method, or a package:
simee host-test --project ondevice/android --module :playground:demos --filter '*.PointerProbeFormatterTest'
# Robolectric tests, on any host with Bazel; no Gradle:
simee host-test --project ondevice/android --module :protoviewer --jobs 2
```

`--install` fetches the pinned runtime the first time (below). An Android module also needs a
system image: API 36, arm64-v8a on a Mac and x86_64 on Linux, in the SDK (`emu -provision 36 -tag default -abi x86_64`). `simee host-test` exits
non-zero unless every test ran and passed. The method is `host_test` (`simee call host_test '{...}'`,
and an MCP tool in the `host` toolset, a task there), Android only, and names no device.

To start an app's screen on the same runtime instead of its tests, see [host-app.md](host-app.md) (experimental).

## Two backends

`backend: auto|native|stock` ([docs/api.md](api.md#backends)):

| | native | stock |
|---|---|---|
| Runs | host ART: `dalvikvm64` over a JUnit runner and the dex you give it | `bazel test` of the module's `:tests` target, or the project's Gradle unit test task |
| Input | `project` and `module`, whose tests it builds as dex, or `tests` (dex, jar or APK files holding the test classes) and `classpath` (what they need) | `project`, `module`; `task?` (Gradle's) |
| Needs | Linux x86_64 or an Apple silicon Mac, and the pinned runtime; to make the dex, `bazel` or `bazelisk`, or for a module with no Bazel target python3, a JDK, the project's `gradlew` and the SDK's build tools and `platforms;android-35` | `bazel` or `bazelisk`; for Gradle a JDK and the project's `gradlew` (else `gradle` on the PATH) |
| Result | the runner's JSON lines | the same from Bazel's runner, or JUnit XML reports |

`auto` runs native when the host and runtime allow it, else stock when `project` and `module` are
given. The answer says `backend_used` and, after a fallback, `fallback_reason`; a stock answer has a
`bazel` or a `gradle` object with the command that ran. Making the dex is part
of the check, so a module that doesn't build for host ART, or whose selected tests need Robolectric,
goes to stock as a whole: one answer never mixes the two. `task` defaults to `testDebugUnitTest` for an
Android module and `test` for others; a module with product flavors names its own (`testBaseDebugUnitTest`).
A test runs the method both ways over one small fixture and checks the two answers agree
(`apps/simee/tests/e2e_host_test.rs`, and a unit test over fakes in `host_test_tests.rs`). Stock
reads an assumption failure as `ignored`: Gradle writes both as skipped.

## The answer

The shape of `am instrument`'s results:

```json
{"status": "failed", "passed": false, "summary": "FAILURES!!! Tests run: 5, Failures: 3",
 "tests": 8, "ok": 3, "failures": 2, "errors": 1, "ignored": 2, "assumption_failures": 0, "duration_ms": 812,
 "ending": {"kind": "completed"},
 "results": [{"class": "fixture.CalcTest", "test": "wrong", "status": "failure", "code": -2,
              "current": 2, "duration_ms": 4, "stack": "java.lang.AssertionError: expected:<4> but was:<5>\n..."}],
 "backend_used": "native"}
```

Each result's `status` is named for an instrumentation status code (`ok` 0, `error` -1,
`failure` -2, `ignored` -3, `assumption_failure` -4), and `summary` is the line `am instrument`
ends with. The run's `duration_ms` is wall time; a test's own is cut to whole milliseconds, so the
tests' don't add up to it (making the dex is `prepare_ms`, apart). A run whose tests fail is a normal answer (`passed: false`, and the envelope's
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

**A class that didn't run is never missing.** Each of these is an `error` result that names the class,
with `<class>` as its `test`: a class the process died before or in the middle of, a class ART can't
load, a class D8 refused, a Jupiter class with no launcher to run it, and in stock a report Gradle left
unreadable. A refused class nested in another counts when `filter` names the outer one; Jupiter then runs none
of that class's `@Nested` classes, the intact ones included, and the outer class has an error that says so. A stock run where Gradle fails and no failed test explains it (its test process died, say)
has `status` `exit`, not `passed`, and reports of an earlier run are deleted before Gradle starts. Two calls for one module take turns, by a
lock file in the project's `.gradle/simee`; a Gradle run started by hand doesn't take it.

## Bazel, and Robolectric

Stock is Bazel for a module whose directory is a Bazel package (a `BUILD.bazel` in a workspace) with a
`tests` target, as every tested module of `ondevice/android` is ([bazel.md](bazel.md) "On-device
Android"). `host_test` runs `bazel test` on it, so the classpath and its order, the Robolectric SDK jars
and `test_config.properties`, the pinned JDK 21 and the module's directory as working directory are
Bazel's, and an edit rebuilds only what it reaches. No Gradle runs. It passes `--config=android` when the
workspace's `.bazelrc` defines that configuration. Gradle runs a module with no Bazel package or
`tests` target, a call that names a Gradle `task`, and a host with no `bazel` (`notes` says so); a
Bazel build that fails is an error, never a reason to try Gradle.

- **Routing.** `auto` reads the module's test sources first: when a class the call selects is in a
  file that uses Robolectric, or extends a class of one, the call goes to Bazel before any dex is made.
  A `filter` that leaves those out keeps host ART.
- **The runner** is `bazel/android/testing/ModuleTestRunner.kt`, one for JVM and Android modules and
  for `bazel test` by hand: JUnit 3, 4 and Jupiter on the JUnit Platform. It is compiled with the
  Kotlin the modules are, so a test JVM has one Kotlin standard library. It writes host ART's records
  to `simee-results.jsonl` in the test's undeclared outputs as well as Bazel's `test.xml`, so
  a `System.exit`, a hang and a class that never ran are reported as above. A target with another runner
  answers from its `test.xml`, which can't say those.
- **`filter`** becomes `--test_filter`, a regular expression over `package.Class#method`. One that
  matches nothing is `no_tests` here; by hand the target stays green and its log says `NO TESTS RAN`.
- **A failure is never a pass.** A target that failed counts as its tests' failure only when a test in its
  results is bad; else the run is `exit` with its exit code. A module with no test class, or whose
  classes hold no test when nothing was filtered out, fails its target. A `tests` that is a
  `test_suite` answers with every target's results.
- **`timeout_s`** is each test process's (`--test_timeout`). The whole run is given up on after `timeout_s`
  for the build, `timeout_s` + 15 s for each test process that may have to wait its turn (every shard of
  every target, three times for one marked `flaky`), and 60 s more.
- **`jobs: N`** forces N shards. Without it the target's own count holds (one JVM unless its BUILD
  file says `shards`); each JVM takes up to 1 GB of heap.
- A cancel, or a Ctrl-C of `simee host-test`, asks Bazel's client to stop, and the test and its processes
  end within a few seconds. On Windows the client is killed and Bazel's server lets the test finish.
- A `bazel test` of the same target started by hand while this runs can replace the files it reads.

Why `bazel test` and not a JVM that `simee` starts: the test process is the same JVM on the same
classpath, and Bazel already does the sharding, the deadline and the cleanup. What it adds to a warm run
is to be measured ([benchmarks-pending.md](benchmarks-pending.md)).
`scripts/bench/host-test.sh` times the two backends against each other on the same modules.

## The native backend

**Inputs.** ART loads dex, so `tests` and `classpath` are `.dex` files or jars and APKs holding
`classes.dex`. A zip of Java class files is refused with the D8 command, since ART would find
nothing in it. With `project` and `module` and no `tests`, the method makes them itself, `assert` on as in the
JVM's test runs, with `framework` on when the module applies an Android plugin (`framework: false` turns it
off). `prepare_ms` says how long it took and `prepared_with` who did it, `bazel` or `gradle`.

**With Bazel** (#4732), for a module whose package has a `tests` target: `bazel build` of the `tests_dex`
target beside it, and no Gradle, python3, JDK or SDK build tools. It is three jars, in classpath order: `tests.jar`,
`project.jar` (the workspace's own code) and `libraries.jar`, made from the runtime classpath `tests` runs
on, without its runner and the mockable `android.jar`, by `bazel/android/testing/HostArtDexer.kt` over the D8 that dexes the
APKs. Each is an action of its own, so Bazel caches it, a remote cache shares it and an edit of a test dexes
the test classes alone. The jars are read from that build's events and copied before they are used, so a
file an earlier build left is never run. A build that fails is an error with what Bazel said; `auto`
then asks `bazel test`, which fails the same way, and never Gradle. A project with a `tests` target
and no `tests_dex` runs in stock.

**With Gradle**, for a module with no such target, a call that names a `task`, and a host with no `bazel` (`notes` says so):
Gradle builds the test classes and prints the classpath its test task uses, D8 dexes the test classes
into `tests.jar` and everything else into `classpath.jar` (with the jars' resources and
`META-INF/services` files merged beside the dex, which JUnit's engines are found through). Gradle's
mockable `android.jar` is left out. The dex of the libraries is
kept by content under `<sdk>/simee/host-art/dex`, so the next call dexes only the project's own
classes. `scripts/host-art/test-dex.py` is the same step by hand:

```bash
python3 -I scripts/host-art/test-dex.py --project ondevice/android --module :playground:demos --out /tmp/demos
simee host-test --tests /tmp/demos/tests.jar --classpath /tmp/demos/classpath.jar --framework \
    --cwd ondevice/android/playground/demos
```

**Names a dex can't hold** (#4694). D8 refuses a class with a name outside the dex format's: a Kotlin test
called `` `invalid, unsorted and duplicate requires are rejected` `` has a comma (`protocol` of
`ondevice/android` had 20 of 121 classes like that when it was measured). So both dexers first change such
names in the class files: each character c a dex refuses becomes U+F000 + c, a private-use character
for all of ASCII, in the names of methods, fields and classes (a Kotlin object or coroutine in a test is a
class named for the test) and wherever a class file refers to one. A class with no such name is passed to D8 as it is.
The runner turns the names back, so results, the frames of a stack and `filter` have the source's:

```bash
simee host-test --project ondevice/android --module :test-plan-validation \
    --filter "*.CoordinationParamsParityTest#shared fixture cases reach the daemon's verdicts and messages"
```

What D8 refuses was measured, the same in 8.6.2, 9.2.4 and 9.6.3: ASCII but letters, digits, `$`, `-`, `_` and,
from `--min-api 30`, the space; U+007F to U+009F, U+200B to U+200F (an emoji's joiner), U+2028 to U+202E, U+FEFF and
U+FFF0 to U+FFFF; and below 30 every other kind of space.

Code in a test that asks for such a name at run time gets the dex's: `Method.getName()`, JUnit 4's
`TestName`, Jupiter's `TestInfo`, `KFunction.name`. A class looked up by a string with such a name isn't found. The
names in Kotlin's `@Metadata` are changed with the members they stand for, since kotlin-reflect, and
through it JUnit 6 for a `suspend` test, finds a function by them; `javaMethod` of a reference to such a
function (`` ::`a, b` ``) still fails, as the reference holds the name as a string.

**A class D8 refuses all the same** (a class file newer than D8 reads, say) is left out. The rest of the module runs, and each refused test
class is an error of the run with D8's reason. The list travels in `tests.jar` as `META-INF/simee/rejected.json`.
That is `backend: native`; `auto` runs a module with such a test class in stock, whole, unless `filter` leaves
the class out.

**What runs.** JUnit 3 and 4 (through `JUnitCore`) and any JUnit Platform engine on the classpath
(Jupiter, and the vintage engine for JUnit 3 and 4 when it is there), static nested classes included.
JUnit 3 and 4 classes run even with no vintage engine, where Gradle's `useJUnitPlatform()` passes over them
and says nothing: `protocol` has 6 such classes with 16 tests, which only native reports.
The runner is `crates/emu-hostart/runner/SimeeRunner.java`, checked in as a 30 KB dex built by `runner/build.sh`
(a test fails while the two disagree). `filter` is `Class`, `Class#method` or `pkg.*`, with `*` for
any run of characters; a space or a comma is the name's own (a Kotlin test called `` `adds two` ``), and only a control
character is refused. `cwd` is where the tests run: a module's own directory, as Gradle runs them,
for tests that read `../../test/fixtures`.

In a test, `localhost` is 127.0.0.1 alone, as a device's own hosts file has it. Linux hosts often list
`::1` too and answer it first, so a test server on `localhost` was out of reach of a client that dials
127.0.0.1.

**The process.** Each run starts `dalvikvm64` as a child in a process group of its own, reports its
PID, waits up to `timeout_s` (900 by default, at most 4 hours) and kills that child and what it
started, nothing else. What a test started and left running is killed when its process ends, however it ends,
unless it moved to a process group of its own. Its output is read as it comes and only the last 64 KiB are kept (the answer's
`output` carries the last 16 KiB). `jobs: N` splits the test classes over up to N processes, never more
than there are classes: one short process lists the classes, then each shard runs side by side with its
own deadline. The default is the host's physical cores, and 1 when `filter` names one class. The shards
share the module's directory, so tests that write the same file there, or take the same port, need
`jobs: 1` (Gradle runs one process unless the build says otherwise).

**The runtime.** simee's own build of Android 16's host ART (`dalvikvm64` with libcore, ICU, the time zone data and
simee's own natives, a glibc x86-64 build on Linux), pinned in `emu-sdk`'s `hostart.rs` by URL, size and SHA-256.
`install: true` fetches it through `emu-sdk`'s verified download (resumable, deleted on a size or hash mismatch, never
unpacked unverified), keeps the archive's files under `<sdk>/simee/host-art/<release>/`, and deletes the archive. It is never fetched at build time, and a run with
no `install` and no runtime says how to get one (34 MB downloaded, 87 MB on disk). Until the Linux archive has a release, its pin's URL is a placeholder, and
`install: true` says so instead of fetching.

**Starting from the dex** (#4718). Two passes over every byte of the dex took a large part of each process's
start, and simee spares ART both. The jars it makes or reads out of an image hold their dex stored on a multiple of 4,
the only place ART maps one from; any other is copied into memory first. Both runtimes' boot jar comes compressed, so a
copy like that is made once, under `<sdk>/simee/host-art/boot/<release>/` (about 11 MB). And beside each jar of the
call's own dex simee writes a `.dm` file holding a vdex (`sim_core::vdex`), which tells ART not to check the file's checksum and structure
again. It says of every class that it isn't verified, so ART verifies each one when it is first used, as it does without the file. `tests`
and `classpath` files a caller names get none. A framework an older simee read out
of its image with unaligned jars is read out again, once. The libraries aren't compiled ahead with `dex2oat` (#4718, closed): ART ignores compiled code once a
jar before it on the classpath has changed, which every edit of a test does, and it is no gain everywhere
(rough runs in [benchmarks-pending.md](benchmarks-pending.md)).

**The framework.** `framework: true` boots with a system image's `android.*` on the boot
classpath: the 40-odd boot jars read out of the image in process (`emu-ext4`; the SDK's
`system-images/android-36/*/x86_64`, on a Mac `android-36/*/arm64-v8a`, or `system_image`) and cached per
image build, with layoutlib's host `libandroid_runtime` of the same Android release (16.0.1; fetched the same way, 76 MB) for the natives, the image's
`build.prop` as system properties, layoutlib's fonts, and a main `Looper`. That is the matched set
the research found runnable ([research/host-art.md](research/host-art.md) section 9): `Uri`,
`Bundle`, `Parcel` and `Bitmap` run in the end-to-end test; `Binder`, `SurfaceControl` and the
window system do not exist on host ART yet. layoutlib's library has no natives for `Binder`, `Trace`, `Process`
and the Perfetto classes on either host, and on a Mac none for `Parcel` and `MessageQueue` either: simee's own, in the runtime's
archive, are loaded after it, on Linux too, where they answer for `Parcel` and `MessageQueue` as on a Mac
(layoutlib's Linux library has those two, which the profile doesn't ask it to register). A runtime takes the framework of its own Android release only, so any
other `api` is refused with why.

**Hosts.** Two have a runtime (`sim_core::host_art::Build`; the gate is `emu_hostart::support()`):

| Host | Runtime | `framework: true` |
|---|---|---|
| Linux x86_64 | simee's own build of Android 16's ([auto-mobile-oss/host-art](https://github.com/auto-mobile-oss/host-art)), a 34 MB archive, 87 MB on disk, with `dex2oat` for [host_app's boot image](host-app.md#boot-image) | yes, with an API 36 image |
| macOS arm64 | simee's own build of Android 16's ([auto-mobile-oss/host-art](https://github.com/auto-mobile-oss/host-art)), a 29 MB archive, 68 MB on disk | yes, with an API 36 image |

simee's own is built, checked and published by [auto-mobile-oss/host-art](https://github.com/auto-mobile-oss/host-art),
which holds Android's sources and simee's changes to them; a release's tag is its complete source, and
its archive holds the licenses. Any other host answers `unsupported: host ART runs on Linux
x86_64 and Apple silicon Macs only (this host is ...)`. The crate and every other piece build on Windows
too.

No speed is claimed here: what was measured so far is smoke runs on two kinds of machine, in
[research/host-art.md](research/host-art.md) section 11, and the comparison with Gradle waits in
[benchmarks-pending.md](benchmarks-pending.md).

## Not yet

- **Robolectric, by design** ([#4692](https://github.com/auto-mobile-oss/simee/issues/4692), closed): its tests run on a plain JVM through Bazel (above). A prototype that ran them on host ART was
  faster for one module and slower for another (rough medians of 3 on GitHub runners, making the dex not counted: `auto-mobile-sdk` 12.8 s against 18.8 s on the JVM,
  `prototype-compose` 77.4 s against 46.8 s), can't run mockk, and would replace parts of Robolectric that each of its releases can change. A selected class whose `@RunWith` is
  Robolectric's runner, a subclass of it or `AndroidJUnit4` is refused before anything runs: `auto` runs
  the whole call in stock (above) and says so, and `backend: native` names the classes. 333 of `ondevice/android`'s 969 test files, 2,879 of its 7,683 tests, run under
  Robolectric and are out of scope (they need a shadowed `Application`, resources and window
  system, none of which host ART has). What they call, by the files that import it: the Compose test
  rule (`createComposeRule`, 74 files: an Activity, a window, a Choreographer, Skia drawing),
  `Context` and `ApplicationProvider` (39 and 31: an `Application` with `PackageManager` and
  resources, so `framework-res.apk` and the asset natives), `Intent` (34), `Looper` (28: a paused,
  steppable main looper), `View` and `ViewGroup` (19 and 13: inflation and a window), `Uri` (20) and
  `Bundle` (18) (these two work), `AccessibilityNodeInfo` and `AccessibilityWindowInfo` (11 and 15),
  `Settings` (11: a content provider), `Bitmap` (11), `Build` (10: it works). The follow-up is the in-process
  fake services of research section 6.
- The other 636 files, 4,804 tests: 574 files with 4,279 tests import nothing from `android.*` and
  run on the `jvm` profile; 57 files with 503 tests use `android.*` (mostly `InputType` constants,
  `Log`, accessibility classes) and need `framework: true`, where they see the real framework instead
  of Gradle's mockable `android.jar`; 5 files with 22 tests use mockk or Mockito, whose JVM agents
  host ART can't load.
- What a Gradle test task sets up beyond its classpath: `systemProperty`, `jvmArgs`, `environment`,
  tags and its own filters don't reach host ART.
- When a process dies, the classes after the test that killed it are reported and not run again; `jobs`
  puts them in other processes.
- API 36 and later: needs a host ART built from an Android 16 branch.
- A test whose NDK libraries need bionic: host ART links glibc.
- `SystemProperties.find`: layoutlib's library has no property handles off a device and ends the runtime. Reads by
  name (`get`, `getInt`) work.
- Native dexes a module with no Bazel `tests` target from Gradle's build.
- macOS and Windows hosts answer `unsupported` for `native`. In stock with Gradle on Windows, a timeout or a cancel ends
  `gradlew.bat` and not the Java processes it started: Gradle's daemon, and the tests it runs, go on until they end.
