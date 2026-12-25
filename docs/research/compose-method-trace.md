# Composable call counts and time from ART method traces

Whether ART's method tracing can say, for a short window and with no change to the app, how often
each composable was called, how often it skipped and how long it took: the `method_trace` source
of `ui_updates` ([ui-updates.md](ui-updates.md)). Issue #723. Compared throughout with the
`inspector` source ([compose-inspector.md](compose-inspector.md), #722), on the same app, the
same interaction and, for accuracy, the very same window.

Measured 2026-11-28 on an M-series Mac, on simee's `emu` running the SDK's API 36 `google_apis`
arm64 image (`BE2A.250530.026.F3`, userdebug). The host was busy (1-minute load 40 to 57), so the
timings are indicative and none is in `docs/benchmarks.md`. The counts do not depend on load.

**Verdict: worth shipping, as the expensive, more detailed source.** An instrumented, streamed
trace gives exactly the inspector's starts and skips, adds what the inspector can't see (time per
composable, composables with no restart group, Recomposer passes on a timeline), and reaches
non-debuggable apps on a userdebug image with nothing changed on the device. It costs about twice
the app's CPU while it runs and about 15 MB of trace per second. Sampled tracing and simpleperf
are not usable for this.

## Method

```sh
adb shell am profile start --streaming <package> /data/local/tmp/simee-method-trace-<pid>.trace
# the window
adb shell am profile stop <package>
adb pull /data/local/tmp/simee-method-trace-<pid>.trace
```

`am profile start` without `--sampling` instruments every method entry and exit in the process.
The trace is the long-standing "SLOW" format, version 3 with two clocks (thread CPU and wall);
`sim_core::method_trace` reads both its layouts, the classic one (text sections, then records)
and the streaming one (methods and threads in-band), from a reader, so a 100 MB trace is never
held in memory.

From the records:

- **A composable** is a method whose parameters end with the `Composer` and then only `int`s
  (`(…Landroidx/compose/runtime/Composer;I)V`): the Compose compiler gives every composable that
  tail (`$composer`, `$changed`, and `$default` when it has defaults). The runtime's helpers that
  merely take a composer (`sourceInformationMarkerStart(Composer, int, String)`) don't match.
- **Calls** are its enter records. **Skips** are the calls during which it called the composer's
  `skipToGroupEnd` itself (the method on top of the stack when that call enters). **Starts** are
  the same for `startRestartGroup`; a composable with calls and no starts is not restartable.
- **Time** is exit minus enter on the thread-CPU clock, inclusive of everything it called.
- **A lambda** is one node, its body. `ComposableLambdaImpl.invoke` (the runtime's wrapper), a
  lambda class's erased `invoke(Object, …)` that only forwards, synthetic `access$` methods and
  the restart callback the compiler writes for each restartable composable (`Screen$lambda$7`,
  which has a composable's signature and only calls `Screen`) are folded away.
- **Passes** are calls of `Recomposer.performRecompose`, each with its start on the wall clock and
  the bodies that ran in it: the timeline.

## Results

### Accuracy against the inspector

The inspector agent and a streaming trace ran over one window of the sample app's scripted
interaction (10 counter taps, the animation for 4 s, 6 list swipes): the agent was started, then
the trace; the trace was stopped, then the agent. Both saw the same events.

| Composable | inspector starts / skips | trace calls / starts / skips | trace time (inclusive CPU) |
| --- | --- | --- | --- |
| `Screen` | 12 / 0 | 12 / 12 / 0 | 105.2 ms |
| `CounterLabel` | 12 / 2 | 12 / 12 / 2 | 55.3 ms |
| `StaticLabel` | 12 / 12 | 12 / 12 / 12 | 3.6 ms |
| `StableLabel` | 12 / 12 | 12 / 12 / 12 | 3.1 ms |
| `UnstableLabel` | 12 / 0 | 12 / 12 / 0 | 14.9 ms |
| `TapButton` | 24 / 24 | 24 / 24 / 24 | 4.1 ms |
| `AnimationSlot` | 12 / 10 | 12 / 12 / 10 | 8.5 ms |
| `Pulse` | 131 / 0 | 131 / 131 / 0 | 215.7 ms |
| `PulseBar` | 131 / 0 | 131 / 131 / 0 | 123.4 ms |
| `InfiniteTransition.run` | 131 / 130 | 131 / 131 / 130 | 27.4 ms |
| `BasicText` | 46 / 2 | 46 / 46 / 2 | 82.5 ms |
| `RowItem` | 24 / 0 | 24 / 24 / 0 | 25.2 ms |
| `rememberInfiniteTransition` (not restartable) | not seen | 131 / 0 / 0 | 30.6 ms |

All 21 composable functions and all 4 lambdas in the inspector's report have the same starts and
skips in the trace (a unit test holds the two reports of that window against each other). The
times are those of a traced app, which is several times slower than an untraced one; they rank
composables, they are not what a user's device spends.

### Overhead

The same interaction, alternating untraced and traced runs (`/proc/<pid>/stat` CPU ticks of 10 ms,
`dumpsys gfxinfo` frames):

| Run | App CPU ticks | Frames drawn | 50th / 90th percentile frame | Trace size |
| --- | --- | --- | --- | --- |
| untraced | 369, 216, 219 | 304, 339, 323 | 19/48, 17/21, 5/21 ms | — |
| instrumented, streaming | 698, 605, 576 | 298, 294, 259 | 22/48, 19/46, 22/77 ms | 145, 125, 121 MB |
| untraced | 100, 191 | 350, 339 | 5/5, 5/25 ms | — |
| sampled every 1 ms | 149, 261 | 349, 337 | 5/19, 5/22 ms | 0.7, 0.8 MB |

Instrumented tracing took 1.6 to 2.8 times the app's CPU and dropped up to a fifth of its frames;
in the window shared with the inspector, the 4 s animation drew 131 frames where an untraced run
draws about 236. The inspector's own cost in that window was 4.9 ms of callbacks for 1,181
events. The trace was 101 MB for 9.2 s (7.08 million records), about 15 MB/s for this small app.

### What does not work

- **Without `--streaming`** the API 36 guest's trace is cut short without saying so. Two captures
  of six taps stopped at 174,793 and 175,171 records (three taps' worth, 2.8 MB), with
  `data-file-overflow=false`. An API 34 guest kept all 311,951 records of the same six taps.
  Streaming has no such limit on either, so simee always streams.
- **Sampling** (`--sampling 1000`) can't count: it sees a method when a sample lands in it.
  `Pulse` ran about 236 times and the sampled trace has 21 enters for it; `Screen` ran 12 times
  and has 1, `CounterLabel` none.
- **simpleperf** recorded nothing on this guest: `cpu-cycles` is not supported (no PMU), and
  with `-e cpu-clock` an 8 s record of the animating app ended with `Samples recorded: 0` (#745).
  It samples in any case, so it could rank hot paths but not count.
- **The wall clock** in the trace is not always in the format's microseconds (#744). On the API 36
  guest every trace had it in milliseconds (6,552 units for 7 s). On an API 34 guest a debuggable
  app's streaming trace was in milliseconds (7,991 for 9 s) while its classic trace and a
  non-debuggable app's streaming trace were in microseconds; an API 30 guest wrote microseconds.
  The thread-CPU clock was right everywhere and is what the times above use; for the timeline the
  unit is chosen by which one fits the window's known length (`wall_unit_us`).

### Which apps

| App | Result |
| --- | --- |
| Debuggable build (Compose 1.13.0) | Traced, counts exact |
| Release build, not debuggable, on this userdebug image, nothing changed on the device | Traced (`am profile` allows any process when `ro.debuggable=1`). R8 renamed the composer, so no method has a composable's signature: 0 composables (#743) |
| `com.google.android.photopicker` (not debuggable, R8 without obfuscation) | Traced: `StandardBottomSheet`, `Surface`, `PhotopickerAppWithBottomSheet`'s lambda, 3 calls each for the same gestures the inspector counted 3 for in its own run. R8 inlined the lambdas' typed `invoke` into the erased one, which is why an erased `invoke` called by the wrapper is taken as the body |
| The debuggable build on API 30 and API 34 `google_apis` arm64 guests | Traced, the same counts |
| An app on a user image that is neither debuggable nor profileable by the shell | Not tried (one device per lane). The activity manager's own refusal ("Process not debuggable, and not profileable by shell") is passed on |

This is a wider reach than the inspector's, which needs a debuggable app or a framework restart
with `persist.debug.dalvik.vm.jdwp.enabled=1`. Unlike the inspector, a trace can also start with
the process (`am start --start-profiler <file> --streaming` wrote a 13 MB trace of the sample's
launch with its first composition in it); `ui_updates` measures a running app and does not use
that.

**R8.** Names in a trace are the dex's. A debuggable R8 build keeps them. An obfuscated one has
`(…Luo;I)V` where the composer was, so composables can't be told apart from other methods
without the build's mapping file (#743).

## Shipped

`ui_updates {source: "method_trace"}`: nodes are composables by body runs (calls minus skips),
with skips and inclusive CPU time; `passes` and `per_frame` come from the Recomposer's passes;
`update_ms` is the time inside outermost composable calls; `exact` is true unless the trace was
cut short. It traces the app's main process only.

Not shipped: sampled traces and simpleperf (above), tracing from process start, and other
processes of the app.

## Reproduce

```sh
adb -s emulator-5720 shell am start -n dev.simee.composesample.debug/dev.simee.composesample.MainActivity
simee ui-updates emulator-5720 dev.simee.composesample.debug --source method_trace --duration 10
```

The test fixtures (`crates/sim-core/testdata/method-trace-sample-*.trace`) are real traces of the
sample app cut down by `docs/research/method-trace-trim.py`, which keeps every record of the
composables, of whatever called `startRestartGroup` or `skipToGroupEnd`, and of
`Recomposer.performRecompose`, and drops the other methods whole. The streaming one is the window
shared with the inspector; `…-streaming-api36.inspector.txt` is the agent's report of it.
