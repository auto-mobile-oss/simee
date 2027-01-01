# Exact composable call counts through ART method tracing (#723)

Status: the capture and the host reader are built (`method_trace`); the paired accuracy run against the
inspector agent is not done (it needs a device), so there is no verdict table yet and no number below
is a published benchmark.

## Question

Can ART's own method tracing give exact composable call counts, with time per composable, for a short
window, on a debuggable or profileable app, with nothing added to the app?

## Options compared

| Route | Exact counts | Time | Needs | Verdict |
| --- | --- | --- | --- | --- |
| `am profile start --streaming` (ART instrumentation: every method entry and exit) | yes, calls | wall and thread CPU per call | debuggable app or `<profileable android:shell="true"/>`; no root | Built as `method_trace` |
| `am profile start --sampling` / `simpleperf` | no: sampling gives hot paths | statistical | the same | Not built: it can't meet "exact counts" |
| The Compose inspector agent (`ui_updates source: "inspector"`) | yes, starts and skips of restart groups | none | a debuggable app | Stays the default for counts: skips, low cost |
| The runtime's own trace sections (`ui_updates source: "trace"`) | per composable only with `runtime-tracing` | yes | any app (system) | Stays: no app change |

Method tracing's added value over the agent is time per composable and the whole call tree's cost
(`self_ms` vs `total_ms`), not counts. Its cost is bytes and speed, so it is a short, targeted capture.

## What was measured

A host check on a lane-owned API 36 `google_apis` arm64 AVD, with `tests/compose-sample` (a debug build
with an animation that recomposes every frame, and the docs sample's `profileable` release), on a loaded
shared host. Smoke numbers, not publishable:

- `am profile start --streaming <pkg> <file>`, then `am profile stop <pkg>`, works as `shell` with no
  root on a debuggable app and on a `profileable android:shell="true"` release app. On a release app that
  is neither it silently writes a 64-byte file of nothing and says nothing: that is how `method_trace`
  tells it, and what its error says.
- Volume: a 4 s window of the debug sample was 99.2 MB (7,038,487 records, 3,519,264 method entries,
  2,865 distinct methods, 9 threads); a second run was 157 MB for about 6 s. About 25 to 30 MB/s, which
  is why a window is at most 8 s and the read is capped at 256 MiB.
- Overhead on the same app and interaction, `frame_stats` over 5 s: untraced 303 frames, p50 5 ms, p90
  5 ms, p99 6 ms, 0% janky; traced 302 frames, p50 8 ms, p90 9 ms, p99 11 ms, 0% janky. A heavier app
  costs more.
- Counts (debug build, about 4 s, animation on): `MainActivityKt.Pulse`, `PulseBar`, `Pulse$lambda$0` and
  `$lambda$1` 241 entries each; `Composer.startRestartGroup`-named methods 964, `skipToGroupEnd` 723.
  Composable names are intact in a debug build.

## The format

Streaming ART trace, little endian, as an API 36 guest writes it (`sim_core::art_trace` reads it):

- A 32-byte header: `SLOW`, version `0xf3`, the data offset (32), the start time (u64 µs), the record
  size (14).
- Items: a u16 thread id of 0 escapes to an opcode byte: 1 = new method (u16 length, then
  `<hex id>\t<class>\t<name>\t<signature>\t<file>\n`), 2 = new thread (u16 id, u16 length, name),
  3 = the summary text block (`*version`, `*threads`, `*methods`, `*end`), which ends the data.
- Any other thread id starts a 14-byte record: u16 thread, u32 method id with the action in the low two
  bits (0 enter, 1 exit, 2 unwind), u32 thread CPU time, u32 wall time (µs).

The record's two times are read as ART's `ReadClocks` writes them (wall since the trace started, CPU since
the thread's first event), not as deltas between events: a method's time is the exit's minus the entry's,
the same either way unless the writer differs. **This reading is from ART's source, not yet checked
against a captured trace**: the reader's tests run on a synthetic trace built in that format
(`crates/sim-trace/testdata/art-trace/compose-tiny.trace`, rewritten by `SIMEE_REGEN_FIXTURES=1`).

The reader keeps a stack per thread: self time is a frame's total minus its callees', a recursive call's
time is counted once in its outermost frame, an unwind leaves the frames above the method it names, calls
open at the end run to the thread's last event, and an exit with no entry in the trace (a call that began
before it) is counted as an orphan and nowhere else.

A composable is a method that takes `Landroidx/compose/runtime/Composer;` and isn't in
`androidx.compose.runtime`. A call that skips is still a call, so counts are higher than the agent's
updates, which exclude skips and count restart groups: inline composables (`Column`, `Row`) are calls here
and not nodes there.

## In simee

`method_trace {device, app, duration_s?(3, max 8), top?(30)}` (Android): `crates/sim-android/src/method_trace.rs`
starts, waits, stops, reads over `adb exec-out cat` and removes the device file on every path;
`crates/sim-api/src/android_method_trace.rs` ranks and shapes the answer; docs/api.md "Method trace".
Nothing is kept: a record of the capture belongs with trace capture (#668), which this does not touch.

## Not yet

- The paired run: the same app, window and scripted interaction (10 taps, 4 s animation, 6 swipes) once
  with the inspector agent and once with `method_trace`, counts per composable and frame-time overhead,
  on a quiet host (`scripts/bench/quiet.sh`), and the verdict. Until then the counts' agreement with
  the agent is expected, not shown.
- The trace's version on API levels other than 36, and on images where `am profile` writes the older
  non-streaming format: the reader says which version it refused.
- An R8-minified profileable build lists obfuscated names; retracing with `sim_guest::r8` is not wired.
- A kept record of the window (the perf store) and a Performance pane view.

## Wall-clock unit (#744, #4201)

ART's streaming trace header names no unit for the wall clock. Some API 36 traces (the stock
emulator writes the same) carry milliseconds where the format says microseconds, while the CPU
clock stays in microseconds: a 2 s window spans about 2,000 wall units and shows `cpu_ms` above
`total_ms`. `sim_trace::art_trace::wall_unit_us` picks the unit that makes the span fit the traced
window (without one, the unit that keeps wall time at or above CPU time), and `method_trace`
reports `duration_ms`, `total_ms` and `self_ms` after that scaling. Its fixture test is modeled on
the sizes in those issues; a captured trace is still to be added from a Mac. `framework` is
`compose` when a composable was called, `view` when only the view system was, else `unknown`.
