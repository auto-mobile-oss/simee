# Compose recomposition and skip counts through an injected agent

How simee reads, from a running Android app and with no change to the app, how often each
composable recomposed and how often it skipped: the `inspector` source of `ui_updates`, the one
method and result shape every platform's sources answer in (it replaces the
`compose_recompositions {device, package}` method issue #722 first asked for). This is what
Android Studio's Layout Inspector shows as recomposition counts; simee gets it with its own agent
and none of Studio's binaries.

Measured 2026-11-28 on an M-series Mac, on simee's `emu` running the SDK's API 36 `google_apis`
arm64 image (`BE2A.250530.026.F3`, a userdebug build). The host was busy the whole time (1-minute
load 25 to 60), so every timing here is indicative and none is in `docs/benchmarks.md`; the
counts are exact and do not depend on load.

## Method

A JVMTI agent, `crates/sim-android/native/compose_inspector.c`, is loaded into the app with
`cmd activity attach-agent <pid> <agent.so>=<command>,<file>`. It asks ART for the breakpoint
capability and sets two breakpoints, on the first instruction of the Compose runtime's

- `startRestartGroup(int)`, which the Compose compiler makes every restartable composable call on
  entry, and
- `skipToGroupEnd()`, which the composable calls instead of running its body when its inputs did
  not change.

In the breakpoint event the agent reads the caller's frame (`GetFrameLocation`, depth 1): that
method is the composable. It keeps `starts` and `skips` per method in a fixed table. On `stop` it
resolves each method to class, name, signature, source file and first line (`GetMethodName`,
`GetSourceFileName`, `GetLineNumberTable`) and writes a text report, which the host parses
(`sim_guest::compose_inspector`).

- **Recompositions** of a composable are `starts - skips`: the times its body ran. The first
  composition counts too; a window that starts after the screen is up sees only recompositions.
- Nothing in the app is rewritten. While the breakpoints are set ART runs those two runtime
  methods in its interpreter and everything else as compiled. `stop` clears them.
- The composer class is found by what it has, not by name: any loaded
  `androidx.compose.runtime` class with a `startRestartGroup(int)` that has code. That is
  `ComposerImpl` up to Compose 1.12 and `GapComposer` and `LinkComposer` from 1.13.

### Composable lambdas

A composable lambda (`content = { ... }`) does not call `startRestartGroup` itself:
`ComposableLambdaImpl.invoke` starts the group and then calls the lambda, so the caller's frame
is the same for every lambda in the app. For those starts the agent reads the frame's receiver
(`GetLocalInstance`), its `_block` field (the lambda object) and that object's class, and counts
by class, using a JVMTI tag on the class as the key. The lambda's body is a different method
again (a desugared lambda's class only forwards to a static method such as `Screen$lambda$3`), and
the body is where a skip is counted and where the name and line are. The agent learns it from the
stack of the next event that happens inside the lambda (`GetStackTrace`): the frame below the
lambda class's own frames. A lambda whose body calls no restartable composable and never skips
is never seen that way and stays named by its class.

Names are made readable on the host: `BasicText-RWo7tUw` is `BasicText`,
`InfiniteTransition.run$animation_core_release` is `InfiniteTransition.run`, `Screen$lambda$3` is
`Screen.<lambda>`, `LazyListItemProviderImpl$Item$1.invoke` is `Item.<lambda>`.

### The agent's form

It is freestanding C: no libc, no NDK headers, no imported symbol. It reaches the runtime only
through the JVMTI and JNI function tables, whose slot numbers are fixed by their specifications,
and it writes its report with `java.io.FileOutputStream` through JNI. So it needs no NDK sysroot:
simee builds it on the host on first use with any clang that can emit Android ELF objects
(Xcode's does) and any `ld.lld` (the Android SDK's build-tools ship one as `lld`), for
`arm64-v8a` or `x86_64`, and caches it by source hash under `~/Library/Caches/simee/compose-inspector`
(`sim_android::compose_inspector`, the way `sim-netshape` builds its shaper). `SIMEE_ANDROID_CLANG` and
`SIMEE_ANDROID_LLD` override the tools; an NDK's are used when the SDK has one. The built agent is
35 KB.

One thing the first version got wrong, kept here because it cost an app crash to find: with a
`.data` section the library's `.bss` began mid-page after it, and the API 36 guest's loader left
the rest of that file page as it was on disk, so "zeroed" globals held symbol-table bytes. The
agent now has no initialized globals, and a unit test keeps it that way.

### Transport

Files, not sockets. Each command is one `attach-agent` (ART calls `Agent_OnAttach` again for an
agent that is already loaded): `start,<file>` zeroes the counts, `stop,<file>` writes them and
clears the breakpoints. The file is written as `<file>.tmp` and renamed, inside the app's own
`code_cache/simee/`, and the host reads it with `run-as <package> cat` (a debuggable app) or
`su 0 cat` (a userdebug image). No port is forwarded, so there is none to clean up.

The agent itself has to be inside the app's directory too: an app may not load code from
`/data/local/tmp` (`avc: denied { execute } ... tcontext=u:object_r:shell_data_file`). simee
pushes it to `/data/local/tmp`, copies it into `code_cache/simee/` and leaves it there for the
next window.

## Results

The sample app is `tests/compose-sample`: a counter, a `LazyColumn` of 500 rows, an animation
that recomposes on every frame, and children that take a changed `Int`, an equal `String`, an
equal stable data class and a new unstable object. The scripted interaction is 10 taps on the
counter, the animation on for 4 s, and 6 swipes of the list.

| Composable | starts | skips | recompositions | why |
| --- | --- | --- | --- | --- |
| `Screen` | 12 | 0 | 12 | reads the count and the animation flag |
| `CounterLabel(count)` | 12 | 2 | 10 | the 2 animation toggles leave the count as it was |
| `StaticLabel("static")` | 12 | 12 | 0 | an equal `String` |
| `StableLabel(StableData(1, …))` | 12 | 12 | 0 | a new instance that equals the old one |
| `UnstableLabel(Unstable(count))` | 12 | 0 | 12 | a new instance of an unstable class |
| `TapButton` (two of them) | 24 | 24 | 0 | the same text and remembered lambdas |
| `AnimationSlot(on)` | 12 | 10 | 2 | changes on the 2 toggles |
| `Pulse`, `PulseBar` | 236 | 0 | 236 | one per frame of the animation |
| `RowItem` | 31 | 0 | 31 | rows composed as they scroll in |
| `Item.<lambda>`, `SkippableItem.<lambda>` (foundation) | 31 | 0 | 31 | one per row |

Every count is what the source predicts, with `MainActivity.kt` and the function's line beside
each. The same run through ART method tracing (#723) gave the same starts and skips for every
composable.

### One change that recomposes many

The interaction above mostly recomposes one composable per change. `FanOutActivity` in the same sample
does the opposite: one number is read by 24 siblings directly, by 6 through a `CompositionLocal`, by 4
parents with 2 children and 16 grandchildren under them, and by readers of two values derived from it
(its parity, its tens), beside 10 composables that never change. Every body also counts
itself in a plain array, so the app states the truth. `fanout.py` changes the number 20 times inside one
`ui_updates` window and compares the two.

Checked on 2026-12-26, Compose 1.13.0, API 36 `google_apis` arm64 (BE2A.250530.026.F3, userdebug) under
simee's `emu`, 3 runs per build, all identical:

| Composable | the app's own count | updates, debug | updates, release with `mapping` | skips |
| --- | --- | --- | --- | --- |
| `FanOut` (writes and reads the number) | 20 | 20 | 20 | 0 |
| `SharedReader` × 24 | 480 | 480 | 480 | 0 |
| `LocalReader` × 6 (`CompositionLocal`) | 120 | 120 | 120 | 0 |
| `Parent` × 4 | 80 | 80 | 80 | 0 |
| `Child` × 8 | 160 | 160 | 160 | 0 |
| `Leaf` × 16 | 320 | 320 | 320 | 0 |
| `ParityReader` × 4 (`derivedStateOf`) | 80 | 80 | 80 | 0 |
| `TensReader` × 4 (`derivedStateOf`) | 80 | 80 | 80 | 0 |
| `Cell` (the text under all of them) | 1,008 | 1,008 | 1,008 | 72 |
| `Bystander` × 10 (same arguments) | 0 | 0 | 0 | 200 |

`TensReader` ran on all 20 changes although its value changed on 2 of them: the other
18 show one level down, as the 72 skips of `Cell`. The app's count and simee's agree on it; why Compose
ran it wasn't looked into.

The release build is minified and obfuscated by R8 and not debuggable, so the image was opened to agents
first (below) and `ui_updates` got the build's mapping file. Names and files came back for every
composable; line numbers didn't (`line` is null), and lambdas are one node,
`ComposableLambdaImpl.invoke`. Without the mapping the call is refused and says it needs one.

### Which apps

| App | Result |
| --- | --- |
| Debuggable build, Compose 1.13.0 | Counted. Full JVMTI environment, lambdas told apart |
| Debuggable build, Compose 1.8.1 | Counted, the same counts (`ComposerImpl`; lambdas are classes there) |
| Debuggable build made by R8 (`minifyEnabled` with `debuggable`) | Counted, names intact: R8 does not obfuscate a debuggable build |
| Release build (R8, obfuscated), not debuggable | Refused without its mapping file: no Compose runtime found by name; counted with the runtime's names given (see below) |
| `com.google.android.photopicker` (on the image, not debuggable, R8 without obfuscation) | Counted after the image was opened to agents (below). Names kept, no source files (`go/retraceme_…`) |
| `com.android.settings` (its app list is Compose) | Refused: a system-user app can load no code from its data directory (`avc: denied { execute } ... scontext=u:r:system_app`) |
| Google's Play apps on the image (Contacts, Maps, Gmail, Drive, Photos, Dialer, Messages) | Obfuscated: `startRestartGroup` is in none of their dex files, as in the release build |

### What each build gives

`ui_updates` has two sources on Android: `inspector` (this agent) and `trace` (the runtime's own trace
sections, [compose-trace.md](compose-trace.md)). What each says about an app depends on how it was built:

| Build | `inspector` | `trace` |
| --- | --- | --- |
| Debug, or any build with `debuggable` | updates and skips of every restartable composable, with file and line | passes, compositions, frames, update time |
| The same with `androidx.compose.runtime:runtime-tracing` | the same | also updates per composable by name; from Compose 1.13 what caused them, with the line of the state write |
| Release | refused, except on a userdebug image opened to agents (below); then updates and skips, by source name with the build's `mapping` and by minified name for lambdas | passes, compositions, frames, update time |
| Release with `<profileable android:shell="true"/>` | as release | as release (the tag matters only on user images before Android 12) |
| Release with `runtime-tracing` | as release | also updates per composable by name (R8 leaves the names alone); causes give the state's type, not the line |

Skips come only from the inspector. Android Studio's Layout Inspector counts at the same two runtime
methods, so it has the same blind spots (`inline` composables) and also needs a debuggable app; its
counts weren't compared with these, since it has no command line.

**Images.** The debuggable build was also counted on API 30 and API 34 `google_apis` arm64
guests, with the same counts and the same gate (the debuggable app has the `ADB-JDWP Connec`
thread, the release build beside it has none). The agent also builds for `x86_64`; no x86_64
guest was run (this host boots arm64 images).

**Debuggability.** ART loads an agent only into a process that allows debugging
(`Dbg::IsJdwpAllowed`): a debuggable app, or any app when the zygote was started with
`persist.debug.dalvik.vm.jdwp.enabled=1` on a userdebug or eng image. The SDK's `google_apis`
images are userdebug (`ro.debuggable=1`), but the property is not set, so out of the box only
debuggable apps take an agent. Setting it needs a framework restart
(`adb shell setprop persist.debug.dalvik.vm.jdwp.enabled 1; adb shell stop; adb shell start`),
since the zygote reads it once. A `google_apis_playstore` image is a user build: debuggable apps
only.

Attaching to a process that does not allow it is not refused cleanly: ART throws
`SecurityException: Can't attach agent, process is not debuggable` on the app's main thread and
the app dies. So simee decides before attaching, from what the process shows: ART starts a thread
named `ADB-JDWP Connec` exactly when it allows debugging, and `ps -T` lists it. Measured both
ways on the non-debuggable release build: no such thread with the property off, one with it on.

A non-debuggable process gives the agent ART's best-effort environment (`kArtTiVersion`) instead
of JVMTI 1.2. Breakpoints, frames, receivers and tags all worked in it; the report says which
environment it had.

**R8.** In the sample's release build R8 renamed the composer (`GapComposer` is `uo`,
`startRestartGroup` is `U`, `skipToGroupEnd` is `P`), merged the `Composer` interface away, merged
`MainActivityKt` into another class and removed every composable name from the dex: no
`sourceInformation` strings, no `traceEventStart` strings, and the `SourceFile` attribute is an
`r8-map-id`. Nothing in the running app names a composable, so there is nothing to find without
the build's `mapping.txt`. With the three runtime names taken from the mapping by hand and passed
to the agent (`start,<file>,Luo;,U,P`), it counted the release build correctly: the same
12/12/236 pattern, under names like `t00.d`.

`ui_updates` does that from the build's mapping file (#743): `mapping` is the host path of its
`mapping.txt`. `sim_guest::r8` parses it (R8's format: class lines, member lines with residual
`a:b:` and original `:c:d` line ranges, inlined frames sharing one residual range, `sourceFile`,
`residualsignature` and `synthesized` metadata; other metadata, outlines included, is skipped)
and `sim_guest::compose_inspector` takes from it the composer class (`GapComposer`, else
`ComposerImpl`, else `LinkComposer`) with `startRestartGroup(int)` and `skipToGroupEnd()` under
their minified names, which the agent's `start` gets. Each node is then retraced the way R8's
`retrace` does: the method's first line through the residual ranges to the innermost source
frame there, its file from `sourceFile` or derived from the class name (`MainActivityKt` is
`MainActivity.kt`), overloads that share a name and lines told apart by their minified
signature. A node the mapping doesn't know keeps the app's names, and `limits` counts them.
The parser is a few hundred lines with no new dependency; Sentry's `proguard` crate retraces
too, but its mapper looks up minified names (finding the composer is the reverse lookup, a walk
over its records anyway) and it would add `thiserror` and `watto`. Checked on a device with the sample's release
build ("One change that recomposes many" above). Composable lambdas stay one node,
`ComposableLambdaImpl.invoke`: the agent finds that class and its `_block` field by their
source names.

**More than one process.** An agent sees its own process. simee attaches to every process of the
package that allows it and adds the counts up. A process whose activity had been stopped did not
answer within 15 s; simee waits 5 s, counts the processes that did answer and names the ones that
did not.

**Restart.** The agent dies with the process. The next window loads it again from the copy in
the app's `code_cache`.

### Overhead

- **Attach:** 0.2 s from sending `start` to the agent's answer (0.19 to 0.22 s over three runs
  through simee; 0.4 to 1.5 s through a shell script that also pushed the file). A whole call
  takes about 1 s more than its window.
- **Per event:** the agent times its own callback: 1.3 to 3.6 µs per start or skip (2.1 ms for
  1,720 events in a 7.7 s window; up to 12 ms for 3,491 events in the worst round). A lambda's
  first few starts cost more (a stack walk to find its body), then the same.
- **Whole app:** over 5 alternating rounds of 10 s of the animation, the app used 405, 259, 379,
  398 and 176 CPU ticks (10 ms each, `/proc/<pid>/stat`) without the agent and 438, 152, 389, 150
  and 434 with it: the difference is smaller than the spread between rounds on this host. Frame
  percentiles (`dumpsys gfxinfo`) were as scattered and show no shift. Not measured: a quiet host,
  and an app with thousands of events per frame.

The cost while the breakpoints are set is the two interpreted methods and the callback. After
`stop` the app runs as before; the agent's 35 KB and its 400 KB table stay mapped until the
process exits.

## Routes compared

| Route | Verdict |
| --- | --- |
| **Breakpoints on `startRestartGroup` and `skipToGroupEnd`, caller's frame** | Chosen. Starts and skips, any Compose version tried, no dex rewriting, microseconds per event |
| Bytecode rewriting of the same two methods (what Studio's App Inspection does through `ArtTooling` entry and exit hooks) | Not built: it needs a dex rewriter inside the agent (Studio links the `slicer` library) and buys nothing over two breakpoints at this event rate |
| JVMTI `MethodEntry` events | Rejected: they deoptimize every method of the app |
| `Composer.setTracer` (`CompositionTracer.traceEventStart(key, dirty1, dirty2, info)`) | Rejected as the source of counts: it reports bodies that ran, never a skip; it needs a tracer object, so a dex loaded by a native agent anyway; and R8 strips the `info` strings (the release dex has none) |
| `CompositionObserver` / `RecomposeScopeObserver` | Rejected: experimental, changed between runtime versions, sees invalidated scopes and not parent-driven skips |
| JDWP from the host (the debugger protocol, no agent) | Rejected: the same gate as an agent (ART's JDWP is a JVMTI agent), a round trip per event, and `adb jdwp` did not return on this guest |
| ART method tracing | A separate method, `method_trace` (#723, [compose-method-trace.md](compose-method-trace.md)): it agrees on the counts and adds time per composable, at a much higher cost |

## In simee

`ui_updates {device, app, source: "inspector", duration_s?(5), top?(50), mapping?}` on a running Android
device (`crates/sim-api/src/android_ui_updates.rs`): the window is one `start` and one `stop` of
the agent, so every call counts from zero. The result is the shared shape: `nodes` are
composables by recompositions, each with `skips`, `file` and `line`; `updates` and `skips` are
the totals; `frames` is what `dumpsys gfxinfo` says the app drew in the window; `exact` is true
unless the agent's table overflowed. `passes`, `update_ms`, `total_ms`, `per_frame` and `causes`
are null or empty, with the reason in `limits`. A measured window of the sample app through the
API took 12.46 s for a 12 s window.

Not there yet: the method's row in the method table (so the CLI's `simee ui-updates` and the MCP
tool) and the shared `sim_core::ui_updates` types arrive with the shared foundation the four
sources are built against; until then `android::call` answers the method and builds the same
JSON. Each window is kept as a record of the performance store (#747, kind `ui_updates`:
`device` the AVD, `platform: "android"`, `app` the package, `[t0, t1]` the window in Unix ms inside
the call, `tool: "simee"`, `format: "json"`), whose artifact `ui_updates.json` is the answer
itself and whose `summary` has the totals and the top three nodes. `record` is its id, and
`perf_records {kind: "ui_updates"}` lists them. When the store can't keep it (no `SIMEE_PERF_DIR`
or absolute `HOME`, or `records_gb` refuses it) the window still answers, with `record` null and
the reason in `limits`. The agent's raw report isn't kept beside it. The desktop's
Performance pane is not on main, so there is no "UI updates" section.

## Limits

- Only restartable composables have a restart group: `inline` composables (`Column`, `Row`,
  `Box` with content), `@NonRestartableComposable` ones and those that return a value are not
  nodes. The Layout Inspector has the same blind spot for the same reason.
- No time per composable and no per-frame timeline: the agent counts.
- Minified apps need their mapping file (`mapping`), and their composable lambdas are one node.
  The `method_trace` source (#723) does not take a mapping yet.
- System-user apps can't be read at all.
- If a call is interrupted between `start` and `stop`, the breakpoints stay set until the next
  window's `stop` or the app's exit.
- The table holds 12,288 distinct composables and 4,096 lambda classes per process; past that
  events are counted as `dropped` and the result says it is not exact.
- The agent's file stays in the app's `code_cache/simee/` and in `/data/local/tmp` (35 KB each)
  for the next window; a newer simee replaces it.

## What it relies on

No code is copied from anywhere, and no Android Studio binary is used or shipped. The mechanism
rests on how these Apache-2.0 projects behave, each point confirmed on the device as described
above rather than taken on trust:

- androidx `compose/runtime`: the compiler makes a restartable composable call
  `Composer.startRestartGroup(key)` first and `skipToGroupEnd()` when it skips;
  `ComposableLambdaImpl.invoke` starts a lambda's group and holds the lambda in `_block`.
- androidx `compose/ui/ui-inspection` (the Layout Inspector's side in the app): it marks
  recompositions and skips at those same two runtime methods, through App Inspection's entry and
  exit hooks.
- AOSP `art/openjdkjvmti`: agents are loaded only where debugging is allowed; a non-debuggable
  runtime gives the best-effort environment under `kArtTiVersion`.
- AOSP `frameworks/base`: `cmd activity attach-agent` runs `Agent_OnAttach` on the app's main
  thread, and the zygote reads `persist.debug.dalvik.vm.jdwp.enabled` once.

The JVMTI and JNI function-table slot numbers are from their specifications and were checked
against a JDK's `jvmti.h` and the NDK's `jni.h`; the agent is compiled against neither.

## Reproduce

"One change that recomposes many", with `simee serve` running:

```sh
bazel build --config=android //tests/compose-sample:debug //tests/compose-sample:release
adb -s emulator-5554 install -r bazel-bin/tests/compose-sample/debug.apk
python3 -I tests/compose-sample/fanout.py emulator-5554 dev.simee.composesample.debug --runs 3

# The release build, on a userdebug image only; set the property back to "" afterwards.
adb -s emulator-5554 root
adb -s emulator-5554 shell 'setprop persist.debug.dalvik.vm.jdwp.enabled 1; stop; start'
adb -s emulator-5554 install -r bazel-bin/tests/compose-sample/release.apk
python3 -I tests/compose-sample/fanout.py emulator-5554 dev.simee.composesample.release \
  --mapping bazel-bin/tests/compose-sample/release_proguard.map --runs 3
```

The other results:

```sh
# The sample app (Gradle 9.9, JDK 21, compileSdk 37.1); -PcomposeVersion=1.8.1
# -PcomposeActivityVersion=1.10.1 for the older runtime.
cd tests/compose-sample && gradle :app:assembleDebug :app:assembleRelease :app:assembleMinified
adb -s emulator-5720 install -r app/build/outputs/apk/debug/app-debug.apk
adb -s emulator-5720 shell am start -n dev.simee.composesample.debug/dev.simee.composesample.MainActivity

# A window through the API, driven from a second shell (the counter is at 360,104 and the
# animation toggle at 360,216 on a 720x1280 AVD).
SIMEE_E2E_AVD=<avd> SIMEE_UI_UPDATES_APP=dev.simee.composesample.debug SIMEE_UI_UPDATES_SECONDS=12 \
  cargo test -p simee-api ui_updates_on_a_device -- --ignored --nocapture
```
