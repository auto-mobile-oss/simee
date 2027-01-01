# iOS per-app frames and hitches without Instruments (#676)

`frame_stats` on Android reads `dumpsys gfxinfo` (#665 Tier B). iOS has no equivalent, and simee
ships no in-app SDK or XCTest runner. This records what each host-side route gives and costs, and
what was built.

## What each route gives

Checked 2026-12-04 on an iPhone 17, iOS 27.2, Xcode 27.2 (the owner's host check on #676).

| Route | Gives | Cost | Verdict |
|---|---|---|---|
| Instruments "Animation Hitches" (`xctrace record --template 'Animation Hitches'`) | Hitch intervals and causes | n/a | **Doesn't run on a simulator.** xctrace: `Hitches is not supported on this platform`; the trace has no hitch data. Not checked on iOS 26.5. |
| Core Animation `Commit` signposts (`log stream --signpost`, subsystem `com.apple.coreanimation`) | One event per transaction commit of an app, with its time | One in-device `log stream`, filtered in the device | **Built.** |
| UIKit `UpdateSequence` signposts | Begin and end of each UIKit update sequence, per app | Same stream | **Built** (slow UI thread). |
| Hitch signposts (`HitchTracking`) | none exist in the log | | Not available. |
| Thread-level proxies (libproc main-thread CPU) | CPU of the main thread, not frame times | cheap | Not tried: the signposts cover the need. |
| Sampled `xctrace` windows (Time Profiler) | Where time went in a window | seconds per window | Not tried. It records on a simulator and is the on-demand tier (#668). |

On a test app that stalled its main thread for 60 ms every 500 ms (the app printed each stall time),
the commit gaps were 16.7 ms normally, 83 ms at each stall (about 5 frames, 4 missed) and 33 ms:
the injected jank. So the commit cadence is the ground truth on a simulator, as the owner decided
on #676 (2026-12-04, default: ground truth is the cadence or the app's own stall log).

## What was built

`sim_guest::hitches` parses `log stream --signpost --style ndjson` lines (`Commit` and
`UpdateSequence`) and keeps a bounded ring per process. `frame_stats` on iOS names an app with
`bundle_id` or `pid`, and the first call for a device starts one in-device
`log stream --signpost --style ndjson --predicate 'subsystem == "com.apple.coreanimation" OR subsystem == "com.apple.UIKit"'`
(the device filters), waits up to 3 s for commits and reads the window. The stream stops after 2
minutes without a call.

On iOS 27.2 both signposts are `event`s, not begin/end pairs: the message starts with the
interval's begin time in mach ticks and the line's `machTimestamp` is its end. A commit counts at
its line's time; an `UpdateSequence` lasts `machTimestamp` less that begin, converted with the
host's mach timebase (simulator processes are host processes). Begin/end pairs are taken too.

Rules, the same as Android's and AutoMobile's:

- A frame is the interval between two consecutive commits of the app.
- Janky: interval above 1.5 vsync periods. `janky_pct`, `p50/p90/p95/p99_ms` are over the intervals.
- `missed_vsync`: `round(interval / period) - 1` summed over janky frames (an 83 ms gap at 60 Hz is
  5 periods, 4 missed). The period comes from `refresh_hz` (default 60): the log doesn't say the
  display's rate, so a 120 Hz device must pass 120.
- `slow_ui_thread`: `UpdateSequence`s longer than one period.
- Beyond Android's fields: `hitch_ms` (time frames ran over their period, Instruments' measure),
  `worst_ms`, `idle_gaps`, `covered_s`, `streaming_s`.

Commits happen only when something changed. A gap of 250 ms or more is an idle app, not a hitch:
it is counted in `idle_gaps` and is not a frame. A real stall that long reads as idle (a hang
detector is #184's).

Not derivable, absent from the result and named with the reason in `unavailable`:
`high_input_latency`, `slow_bitmap_uploads`, `slow_draw_commands` (no input or render-thread stage
timing in the log) and `deadline_missed` (no frame timeline outside Instruments).

## Device check (2026-12-12)

The janky test app is `docs/research/ios-app-frames/` (`build.sh <out dir> release`, bundle
`dev.simee.research.stall`): a layer moved every display frame, and the main thread asleep 60 ms
every 500 ms, each stall logged with its wall times to `<tmp>/stalls.log`. `-stallMs 0` makes it
steady; `-stallIn layout` stalls inside a view's `layoutSubviews` (UIKit's update sequence) instead
of in a timer. Instruments' Animation Hitches doesn't run on a simulator, so the app's own log is
the ground truth (the owner's decision on #676, 2026-12-08).

Checked on an iPhone 17 simulator, iOS 27.2, Xcode 27.2, through `simee serve` and
`simee call frame_stats '{"device":…,"bundle_id":"dev.simee.research.stall","window_s":…}'`,
each read against the stalls the app logged in the same window:

| App mode | Window | `frame_stats` | App's log |
|---|---|---|---|
| timer stalls | 10 s | 518 frames, 20 janky, 81 missed, p50 16.67 ms, p99 82.4 ms, slow_ui_thread 0 | 20 stalls, 61.6 ms mean |
| layout stalls | 5 s | 269 frames, 10 janky, 40 missed, slow_ui_thread 10 | 10 stalls |
| steady (`-stallMs 0`) | 5 s | 299 frames, 0 janky, worst 18.3 ms | no stalls |

Each stall is one janky frame of about 83 ms (5 periods, 4 missed). The host was loaded (load
average 95 to 360 during the runs) and the steady app still had no janky frame, so a janky frame
here is the app's, not the host's. Before this check `slow_ui_thread` was always 0 on a device:
the parser paired begin and end lines, which iOS 27.2 doesn't send; it now measures the events.

`crates/sim-guest/testdata/hitches-commit-stall-ios27.ndjson` is a capture from that run (1.1 s,
two logged stalls; only `backtrace` and `senderImagePath` dropped and the user's home renamed), and
`sim_guest::hitches`' tests read it. The older synthetic fixture stays for the begin/end shape.

## Limits and what isn't measured

- Not measured: the host CPU of the in-device `log` under a busy app on a quiet host (run
  `scripts/bench/quiet.sh`, then sample the simulator's `log` process while an app animates). It
  isn't in `docs/benchmarks.md` until it is.
- The `signpostName` filter is applied in simee's parser, not in the predicate, so the device sends
  every signpost of the two subsystems.
- Not checked on iOS 26.5 or 18.6, whose signposts may be begin/end pairs (both shapes parse).
