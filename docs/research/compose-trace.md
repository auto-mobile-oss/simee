# Recompositions from Compose's own trace sections

Spike #721 (milestone #663): count a Jetpack Compose app's recompositions without changing the
app. The graphics stack can't see recomposition, which happens on the CPU in the app before
anything is drawn. The Compose runtime, though, writes trace sections around its own work in every
build, and the device's `perfetto` records them. This note says what is written, by which builds,
what it costs, and how simee turns a capture into the result `ui_updates` returns for its source
`trace` (the shape #721 to #724 share: `sim_core::ui_updates::UiUpdates`).

**Verdict: worth shipping, and built.** Passes, frames and durations come from any Compose app,
debug or minified release, with nothing added to it. Per-composable counts come from an app that
bundles `androidx.compose.runtime:runtime-tracing`; nothing else gives names. Skips aren't visible
this way at all.

**Where it stands.** The reader, the summary and the device capture are in `sim-core` and
`sim-android`, and the Android backend answers `ui_updates` with the shared result as JSON
(`crates/sim-api/src/android_ui_updates.rs`). The method's row in the API's table, and with it
MCP and the CLI, arrive with the shared `ui_updates` work the four sources hang from; until then
the call is reachable from the backend and from the two examples under "Reproduce".

## What was measured, and where

- Host: Apple M3 Max, 16 cores, macOS 26.6.2, 2026-11-28. The host was busy throughout (1-minute
  load 20 to 130 on 16 cores, other lanes' builds and devices). Counts don't depend on load.
  Times do: each time below says how it was taken, and none is a `docs/benchmarks.md` row.
- Guests: `emu` on the SDK's arm64 images. API 36 `google_apis` (userdebug,
  `BE2A.250530.026.F3`), API 36 `google_apis_playstore` (user build, `BE2A.250530.026.D1`), and
  API 33 and API 30 `google_apis` (userdebug). 720x1280, 60 Hz.
- A sample app, [compose-trace/sample](compose-trace/sample): a counter, a `LazyColumn` of 500
  rows and an infinite animation, about 110 lines. Each composable counts its own runs in a
  `SideEffect` and the app prints the counts to logcat, so every capture has the app's own number
  beside it. Variants, all built with AGP 9.5.3, Kotlin 2.4.21 and R8 for release:

  | Variant | Compose | Added |
  | --- | --- | --- |
  | `plain` | 1.13.0 (BOM 2026.11.01) | nothing |
  | `profileable` | 1.13.0 | `<profileable android:shell="true"/>` |
  | `traced` | 1.13.0 | `runtime-tracing` 1.13.0 |
  | `legacy` | 1.12.1 (BOM 2026.09.00) | `runtime-tracing` 1.12.1 and `tracing-perfetto-binary` 1.0.1 |
  | `legacynobin` | 1.12.1 | `runtime-tracing` 1.12.1 only |

  Each in debug and in release (`isMinifyEnabled`, `isShrinkResources`).
- Public apps already on the images: Settings, the Photo picker, the Android 16 Easter egg,
  SystemUI.

## What the runtime writes with nothing added

The section names, from the string constants of `runtime-android`, `ui-android` and
`foundation-android` 1.13.0, and seen in captures:

| Layer | Sections |
| --- | --- |
| Recomposer | `Recomposer:recompose`, `Recomposer:animation` |
| Composition | `Compose:recompose`, `Compose:applyChanges`, `Compose:sideeffects`, `Compose:onRemembered`, `Compose:onForgotten`, `Compose:abandons`, `Compose:deactivate`, `Compose:unobserve`, `Compose:recordChanges`, `Compose:applyObservers`, `Compose:insertMovableContent`, `Compose:Composer.dispose`, `Compose:LaunchedEffect`, `Compose:SideEffect:effect`, `Compose:DisposableEffect:effect`, `Compose:DisposableEffect:dispose`, `Compose:coroutineScope` |
| UI | `AndroidOwner:measureAndLayout`, `AndroidOwner:onMeasure`, `AndroidOwner:onLayout`, `AndroidOwner:draw`, `AndroidOwner:onTouch`, `AndroidOwner:outOfFrameExecutor`, `AndroidOwner:androidViewMeasure`, `AndroidOwner:viewLayout`, `Compose:measure`, `Compose:remeasure`, `Compose:layout`, `Compose:lookahead*`, `Compose:onPositionedCallbacks`, `Compose:semantics:*` |
| Lazy layouts | `compose:lazy:prefetch:compose`, `:measure`, `:apply`, `:execute:urgent`, `:idle_frame`, `:resolve-nested`, `compose:lazy:cache_window:keepAroundItems` |

They are `android.os.Trace` sections on the app's trace tag, so they exist only while a capture
names the app (`atrace_apps`). One frame of the sample's counter changing, on the main thread:

```text
Choreographer#doFrame 27163           3.442 ms
  animation                           0.865
    Recomposer:recompose              0.825
      Compose:recompose               0.220
      Compose:applyChanges            0.217
      Compose:sideeffects             0.003
  traversal                           2.566
    draw-VRI[MainActivity]            2.541
      Record View#draw()              0.796
        AndroidOwner:measureAndLayout 0.542
        AndroidOwner:draw             0.223
      postAndWait                     1.730
```

`Choreographer#doFrame` is the framework's (the `view` tag): it bounds the frame.

Debug and release builds write the same sections. Compose 1.12.1 and 1.13.0 write the same ones.
The Settings app on the image writes them with an older runtime that has no `AndroidOwner:draw`.

### Which apps are recorded

| Image | App | Sections recorded |
| --- | --- | --- |
| API 36 userdebug | debug, release, profileable | yes, all |
| API 36 user (Play) | debug | yes |
| API 36 user (Play) | release, minified, no `<profileable>` | yes |
| API 36 user (Play) | release with `<profileable android:shell="true"/>` | yes |
| API 33 userdebug | release, minified | yes |
| API 30 userdebug | release, minified | yes |
| a user image older than Android 12 | release without `<profileable android:shell="true"/>` | not measured |

The last row is how we read AOSP's `ActivityThread`: before Android 12 it allows an app's trace
tag only when the app is debuggable or profileable by the shell; from Android 12 any app whose
manifest doesn't say `<profileable android:enabled="false"/>` is allowed. The SDK has no user
image that old installed here, so it stays unmeasured (#731).

### Public apps on the image

Eleven packages on the API 36 `google_apis` image carry the Compose runtime (found by looking for
`androidx/compose/runtime/Recomposer;` in each APK's dex, which misses apps that R8 renamed):
Gmail, Settings, SystemUI, the permission controller, the Photo picker, Health Connect, the
credential manager, the intent resolver, the wallpaper picker, the avatar picker and the Easter
egg. All four that were captured write the sections:

| App | What was done | Window | Frames | Passes | Compositions recomposed | Time updating |
| --- | --- | --- | --- | --- | --- | --- |
| Settings, All apps (`SpaActivity`) | 8 scroll swipes | 8 s | 317 | 281 | 514 | 320.7 ms |
| Settings, All apps, on the user image | 6 scroll swipes | 6 s | 224 | 200 | 405 | 296.4 ms |
| Easter egg (`landroid`) | left running | 6 s | 348 | 348 | 696 | 140.1 ms |
| Photo picker | 6 scroll swipes | 6 s | 35 | 19 | 3 | 1.9 ms |
| SystemUI | shade opened and closed | 6 s | 79 | 1 | 1 | 2.3 ms |

The launcher, which is drawn with views, drew 110 frames in 5 s of swiping and wrote no Compose
section. simee answers zeros for it and says what that can mean (below).

### Frames

`Choreographer#doFrame` is not a drawn frame. A coroutine that resumes on Compose's dispatcher
runs in a frame callback, so an idle Compose app whose code wakes once a second has one callback
a second that draws nothing (6 in 6 s, 5 µs each, on the idle sample), and the sample's counter
run has 211 callbacks for 100 drawn frames. `frames` counts the callbacks on the main thread that
recorded a draw (`Record View#draw()`, the same name from API 30 to 36). The first version of
this source counted callbacks, and refused an idle Compose app as "drew 5 frames and wrote no
Compose section"; that is how it was found.

## Accuracy

The sample's `ticker` mode changes the counter N times, 50 ms apart. Each change recomposes
`CounterText` once. The app's own count of `CounterText` runs is compared with the capture's
`Recomposer:recompose` count:

| Runs | Image | Variants | App's count = trace's count |
| --- | --- | --- | --- |
| 9 | API 36 userdebug | plain, profileable, traced, legacy, legacynobin; debug and release | 9 of 9 (100, 100, 100, 100, 100, 100, 98, 100, 99) |
| 25 | API 36 userdebug | traced and legacy release, each naming mode | 25 of 25 (98 to 100 each) |
| 5 | API 36 user | plain, plain debug, profileable, traced, legacy | 5 of 5 (19 or 20 each) |
| 3 | API 33 userdebug | plain, traced, legacy | 3 of 3 (20 each) |
| 8 | API 30 userdebug | plain, traced, legacy, legacynobin | 8 of 8 (20 each) |

A count below N is the app's own: two changes landed in one frame, and Compose recomposed once.

Scrolling the sample's `LazyColumn` (8 swipes, 8 s): the app counted 140 row compositions; the
capture has 143 `Compose:recompose` and 140 `Compose:onRemembered`. A lazy list composes each new
row as its own composition, so `Compose:recompose` counts rows there (and 3 compositions that
weren't rows).

Two things the counts are not:
- `Recomposer:recompose` is a pass of the Recomposer, and a pass can recompose nothing. The same
  scroll has 272 passes that took 2.4 ms in total: scrolling moves state the Recomposer watches
  without invalidating a composition.
- `Compose:recompose` counts compositions, not composables. A screen is one composition however
  many of its composables ran.

## Per-composable names

The Compose compiler wraps each composable's body in `traceEventStart(key, ..., "com.example.Screen
(Screen.kt:42)")` and `traceEventEnd()`, guarded by `isTraceInProgress()`. That is false unless a
tracer is installed, and only `androidx.compose.runtime:runtime-tracing` installs one. So names
need that library in the app. It reaches the outside two different ways.

**Compose up to 1.12** (runtime-tracing depends on `androidx.tracing:tracing-perfetto`). The app
has an exported receiver, `androidx.tracing.perfetto.TracingReceiver`. The broadcast
`androidx.tracing.perfetto.action.ENABLE_TRACING` loads the Perfetto SDK in the app, which then
serves the `track_event` data source to the device's tracing service: composables arrive in the
same capture, as slices in category `rendering`. The broadcast answers JSON:

| `exitCode` | Meaning | Seen |
| --- | --- | --- |
| 1 | enabled | `legacy`, debug and release |
| 2 | already enabled | a second broadcast |
| 11 | `libtracing_perfetto.so` missing | `legacynobin`: `dlopen failed: library "/system/lib64/libtracing_perfetto.so" ...` |
| (broadcast result 0) | no receiver | `plain` |

Without the bundled library it still works: push `libtracing_perfetto.so` (from
`androidx.tracing:tracing-perfetto-binary`'s `jni/<abi>/`, 3.7 MB for arm64) to
`/sdcard/Android/media/<package>/` and send the broadcast again with `--es path <that file>`. The
app copies and loads it. Measured on `legacynobin`, debug and release on API 36 and release on
API 30: exit code 1, names in the capture. simee does this when `SIMEE_TRACING_PERFETTO` names the
library or its `jni` directory, else with the copy `emu -provision-tracing <version>` fetched
(#730). simee never ships the library and never fetches it unasked: the command downloads the
AAR from Google's Maven (`androidx.tracing:tracing-perfetto-binary`, Apache-2.0), checks its size
and SHA-256 against the version's pin in `emu-sdk`'s `tracing.rs` (the `.aar.sha256` Maven
publishes agrees; 1.0.0 and 1.0.1 are pinned) and unpacks `jni/<abi>/` into
`$ANDROID_HOME/simee/tracing-perfetto/<version>/<abi>/`. `ui_updates` picks the directory of the
version the app asks for and the device's ABI.

**Compose 1.13** (runtime-tracing depends on `androidx.tracing:tracing-wire`, androidx.tracing 2).
The Perfetto SDK is gone. The app writes a Perfetto trace of its own, in-process, and three
shell-only broadcasts to `androidx.tracing.profiler.ConnectedProfilerTracingReceiver` drive it:

| Action | Answer |
| --- | --- |
| `androidx.tracing.profiler.action.START` | result 1; tracing starts at once, no relaunch |
| `androidx.tracing.profiler.action.FLUSH_TRACES_GET_PATH` | result 2, data `/storage/emulated/0/Android/media/<package>/perfetto_traces`: the files are copied there, where the shell can read them |
| `androidx.tracing.profiler.action.STOP` | result 1 |

Composables are slices in category `androidx.compose`, timestamped on the boot clock like the
capture's own events, so the two traces line up without a clock sync.

The app keeps one trace file per process and appends to it for as long as it runs: four 3 s
windows on an app recomposing every frame, with state events, grew it from 12.5 to 19.0 MB, about
0.7 MB per measured second. simee therefore flushes once before the window to learn the file's
size and reads only what the window added (`tail -c +<size + 1>`). A flush ends on a whole packet,
and the tracer describes its threads again at each start, so the tail reads as a trace of its
own. The file itself is the app's and stays until the app restarts.

A fourth broadcast,
`androidx.compose.tracing.action.START_RECOMPOSE_TRACING` to
`androidx.compose.runtime.tracing.RecompositionTracingReceiver`, turns on Compose 1.13's
recomposition tracer: every state read and write becomes an instant event (`State write of
MutableIntState(value=2)@40499906`) with its call stack. A composable that read a state object
written earlier in the window has its cause: simee reports it as
`MutableIntState written at dev.simee.composesample.MainActivityKt.Screen$lambda$2 (MainActivity.kt:253)`,
the first frame of the write's stack that isn't the runtime's or the platform's.

**What R8 does.** Names survive minification untouched: they are string constants the compiler
put in the app, and the release builds report `dev.simee.composesample.CounterText
(MainActivity.kt:94)` exactly as the debug builds do. No mapping file is needed for names. The
call stacks of state writes are obfuscated (`bi0.a (r8-map-id-5b411dbc...:3)`), and the libraries'
frames are renamed with them, so on a minified app simee reports the state's type alone
(`MutableIntState written`) and says which R8 map id would retrace it.

**An app without runtime-tracing** has neither receiver (both broadcasts complete with result 0).
Its result has passes, frames and durations and no nodes, and says so. Pushing the tracing library
doesn't help: the receiver that would load it is part of the library the app doesn't have.

Results on the sample (20 changes, release builds, the app's own count 20):

| Variant | Nodes | `CounterText` updates | Cause on `Screen` |
| --- | --- | --- | --- |
| `plain` | none | - | - |
| `legacy` (Perfetto SDK) | 10 composables, 239 runs | 20 | none: the SDK tracer has no state events |
| `legacynobin`, library pushed | 10 composables, 239 runs | 20 | none |
| `traced` (own trace) | 10 composables, 240 runs | 20 | `MutableIntState written` |
| `traced` debug | 10 composables, 240 runs | 20 | `MutableIntState written at ...Screen$lambda$2 (MainActivity.kt:253)` |

The nodes are every composable that ran, the libraries' included (`androidx.compose.material3.Text
(Text.kt:122)`).

## Overhead

Three methods; the first was useless on this host.

**Process CPU time (rejected).** `utime + stime` from `/proc/<pid>/stat` across 600 recompositions.
With no capture at all, five rounds gave 2.7 to 18.6 ms of CPU per recomposition for identical
work (host load 20 to 65): a guest thread the host preempts keeps accruing guest CPU time. No
difference between capture modes is readable under that.

**The cost of one section.** The sample's `bench` mode times 300 batches of 1000
`Trace.beginSection`/`endSection` pairs on the main thread and logs the fastest and the median
batch; the fastest batch is the one the host didn't preempt. Three rounds each way, alternating,
release build, API 36, host load 23 to 28:

| | Fastest batch, per pair | Median batch, per pair |
| --- | --- | --- |
| no capture | 12, 17, 11 ns | 18, 18, 17 ns |
| under simee's capture | 688, 689, 660 ns | 738, 745, 734 ns |

A recomposing frame of the sample writes 17 sections across the app's threads, the Easter egg 51,
Settings while scrolling 61 (all sections of the app in the capture, over its frames). At 0.74 µs
each that is 13 to 45 µs of CPU per frame: 0.08% to 0.27% of a 16.7 ms frame. The `view` tag is on
for every process during the capture, so other apps pay for their frame sections too.

**The cost of naming composables.** The same 100 recompositions (12 composables run in each),
five interleaved rounds, comparing the median duration of the `Recomposer:recompose` section
within each capture (a median over 100 passes is not moved by the passes the host preempted).
Host load 23 to 35. Median of the five medians, and the fastest pass seen:

| App | Naming | Median pass | Fastest pass | Capture size, 10 s |
| --- | --- | --- | --- | --- |
| `traced` (1.13) | none | 584 µs | 352 µs | 0.38 MB |
| `traced` (1.13) | own trace | 603 µs (+3%) | 336 µs | 0.38 MB + 0.15 MB |
| `traced` (1.13) | own trace with state events | 674 µs (+15%) | 412 µs | 0.39 MB + 0.92 MB |
| `legacy` (1.12) | none | 448 µs | 283 µs | 0.42 MB |
| `legacy` (1.12) | Perfetto SDK | 615 µs (+37%) | 327 µs | 0.55 MB |

The +3% is inside the spread between rounds (527 to 686 µs with no naming). The other two are
outside it. simee turns state events on whenever the app has them, because a cause is the one
thing no other field says; a result with names carries a limit saying its times include the
tracer's. State events also grow the app's own trace six times faster (0.92 MB against 0.15 MB for
the same 100 passes).

**Capture size and time.** 17 KB/s for the counter (20 changes a second), 170 to 245 KB/s for an
app recomposing or scrolling every frame. The capture streams to the host over `adb exec-out`.
The whole call for a 6 s window took 6.4, 6.4 and 6.7 s on an app without runtime-tracing (host
load 40 to 50) and 7.9 to 10.4 s over four runs on one with its own trace, where nine more `adb`
round trips start, flush, read and stop the tracer (host load 60). Reading and summarizing a 2.3 MB
capture takes 10 ms or less.

## Reading the trace

`trace_processor_shell` is not on this host, and simee must not need it. Three ways were
considered:

| Way | For | Against |
| --- | --- | --- |
| `trace_processor_shell` and SQL | complete, tested upstream | a download per host from outside the SDK; a process per query |
| `atrace` text output | trivial to parse | no track events, so no names; `atrace` is the legacy front end |
| read the protobuf directly | no dependency; one capture carries sections and names; the same reader reads the app's own trace | simee owns a reader |

simee reads the protobuf: `sim_core::perfetto` is under 500 lines with no dependency. A Perfetto
trace is `repeated TracePacket`, and protobuf's wire format can be walked by field number without
the schema, skipping everything unknown. The reader takes exactly:

- ftrace `print` events (`TracePacket.ftrace_events.event.print.buf`): the `B|pid|name` and
  `E|pid` lines, with the event's thread and timestamp;
- track events (`TracePacket.track_event`) with what they need to be placed: interned names and
  categories, the sequence's default track and clock, track descriptors (thread and process), and
  clock snapshots, since the Perfetto SDK writes timestamps as deltas on a clock of its own;
- the tracing service's first clock snapshot (the capture's start) and the two loss signals.

Things real captures taught that the format's description doesn't:

- The service writes clock snapshots at the start only. The window is the start plus the
  requested duration, not "first snapshot to last".
- `previous_packet_dropped` is set on the first packet of every writer. It means loss only on a
  later one.
- `track_event` with `enabled_categories: "*"` pulls in every producer on the device: a 14 s
  capture had 53,639 track events, 2,375 of them the app's, the rest other processes'
  (SurfaceFlinger's buffer events among them). The config asks for category `rendering` from the one producer whose name is the
  package.
- ftrace events begin about 0.3 s after the capture's start (the first event of one 20 s capture
  came 313 ms in): updates in the first few hundred milliseconds of a window can be missed.

Field numbers are from Perfetto's `protos/perfetto/trace` (Apache-2.0). The androidx behavior
described above was read from the published AARs (`runtime-tracing` 1.12.1 and 1.13.0, `tracing`
2.0.5, `tracing-wire` 2.0.5, Apache-2.0) with `javap`, and confirmed on the devices.

## What simee does

`ui_updates {device, app, source: "trace", duration_s (5, at most 120), top (50)}` on a running
Android app:

1. `pidof <package>`: the app must be running.
2. Per-composable tracer: `START` (the app's own trace), then `START_RECOMPOSE_TRACING`, then a
   flush to note how large the app's trace file already is; if the app has no such receiver,
   `ENABLE_TRACING` (the Perfetto SDK), pushing the library first when the app says it is missing
   and `SIMEE_TRACING_PERFETTO` names it.
3. `adb exec-out "echo '<config>' | perfetto -c - --txt -o -"`: the trace is the command's
   output, and no trace file is left on the device (`perfetto`'s messages go to a file under
   `/data/local/tmp` that is read and removed). The config:

   ```text
   buffers { size_kb: 8192 fill_policy: DISCARD }
   data_sources { config { name: "linux.ftrace" ftrace_config {
     ftrace_events: "ftrace/print" atrace_categories: "view" atrace_apps: "<package>" } } }
   data_sources { config { name: "track_event" track_event_config {
     disabled_categories: "*" enabled_categories: "rendering" } }
     producer_name_filter: "<package>" }          (Perfetto SDK tracer only)
   duration_ms: <window>
   ```

4. The app's own trace, when it has one: `FLUSH_TRACES_GET_PATH`, `adb exec-out tail` of what
   the copies gained, `STOP`, `STOP_RECOMPOSE_TRACING`, and the copies removed.
5. `sim_core::compose_trace::summarize`, into the shared shape:

| Field | From |
| --- | --- |
| `frames` | `Choreographer#doFrame` callbacks on the main thread that recorded a draw (`Record View#draw()`) |
| `passes` | `Recomposer:recompose` sections |
| `updates` | composable runs when the app names them, else `Compose:recompose` sections |
| `update_ms` | outermost time in `Recomposer:recompose`, `Compose:recompose` and `Compose:applyChanges`, every thread |
| `per_frame` | each frame that did update work: its time from the window's start, the updates that began in it, the update time in it |
| `nodes` | per composable: name, file, line, runs, inclusive time, causes |
| `skips` | `null`: a skipped composable writes nothing |
| `exact` | `false` when the trace reports loss |
| `limits` | why there are no names, that times include the tracer's, that causes are obfuscated, that skips aren't counted |

An app that drew frames and wrote no Compose section gets zeros and a limit: it doesn't draw with
Compose, or nothing in its Compose UI changed (or, on a user image older than Android 12, its
sections are dropped). It is not refused: a Compose app that only redraws, on a runtime too old
to write `AndroidOwner:draw` (Settings' is), looks exactly like a views app in the capture. An app
that drew nothing gives zeros and says nothing shows whether it uses Compose.

## Limits

- No skips. No names without runtime-tracing in the app.
- A views app is not told apart from a Compose app in which nothing changed: both are zeros with
  a limit.
- `update_ms` is the composition phase. Measure, layout and draw are other sections in the same
  capture (`AndroidOwner:measureAndLayout`, `AndroidOwner:draw`) and are not in the result.
- The first 0.3 s or so of a window may miss events.
- The capture turns the app's own tracer on and off. A tracing session a developer had started in
  the app by hand is stopped with it.
- An app with its own tracer (Compose 1.13) keeps what it traced in its private storage until it
  restarts: about 0.7 MB per measured second at worst (above).
- Android 9 and 10 have `perfetto` but ship the tracing service disabled (`persist.traced.enable`,
  per Perfetto's documentation), and nothing older than API 30 was run.
- A user image older than Android 12 and a release app: unmeasured (above).
- One measurement per app at a time: two at once would start and stop the same tracer.
- Windows hosts: the capture is plain `adb`; not run there.

## Not built

- An always-on series of recompositions per frame for the framerate HUD. This source is a
  capture: it needs a tracing session per window and the app's trace tag on, which is not free
  (above). A long-lived session read in slices could feed a series (#732).
- The desktop's "UI updates" section: the Performance pane is not on main (#662, #706). The data
  is reachable from the API, MCP and the CLI.
- Downloading `tracing-perfetto-binary` (#730).

## Reproduce

```bash
# The sample (Gradle 9.9, JDK 21, the installed SDK; no wrapper is checked in)
cd docs/research/compose-trace/sample && gradle assemble
adb -s <serial> install -r app/build/outputs/apk/plain/release/app-plain-release.apk
# Or the plain flavor alone, without Gradle: bazel build --config=android //docs/research/compose-trace/sample:plain

# One measured run: the app's own count beside the capture's summary
docs/research/compose-trace/measure.sh <serial> dev.simee.composesample.plain none ticker /tmp/run 10 100
docs/research/compose-trace/measure.sh <serial> dev.simee.composesample.traced own-causes ticker /tmp/run 10 100
docs/research/compose-trace/measure.sh <serial> dev.simee.composesample.legacy sdk ticker /tmp/run 10 100
docs/research/compose-trace/measure.sh <serial> dev.simee.composesample.plain none bench /tmp/run 9

# Any capture, by hand
cargo run -p simee-core --example compose_trace -- capture.pftrace <pid> <seconds> [own.perfetto-trace]
cargo run -p simee-core --example compose_trace -- --sections capture.pftrace <pid>

# Through simee's device code, on a running AVD
cargo run -p simee-android --example compose_trace_device -- <avd> <package> <seconds>
# The API's `ui_updates` with `source: "trace"` through the Android backend, printing the result
# (`ui_updates_on_a_device` is the inspector's: `source` defaults to `inspector`)
SIMEE_UI_UPDATES_AVD=<avd> SIMEE_UI_UPDATES_APP=<package> \
  cargo test -p simee-api --lib ui_updates_trace_on_a_device -- --ignored --nocapture
# The same through the CLI (`source` defaults to `inspector` there too)
simee ui-updates <device> <package> --source trace --duration 5
```

The fixtures in `crates/sim-trace/testdata/compose-trace` are captures of the sample (8 changes,
release builds, API 36) and of the Play Store's sign-in page, cut down by
[compose-trace/fixture.py](compose-trace/fixture.py): it keeps the app's print events, the track
events and the clock snapshots byte for byte and drops the rest.
