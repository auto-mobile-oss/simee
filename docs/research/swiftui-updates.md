# SwiftUI view-body evaluation counts on an iOS simulator

How to count which SwiftUI views re-evaluated their `body`, how often and at what cost, on a
simulator and without changing the app: the iOS side of `ui_updates`
(`docs/research/ui-updates.md`, which arrives with the shared `ui_updates` method, has the shape it
shares with Compose). Spike
[#724](https://github.com/auto-mobile-oss/simee/issues/724), milestone
[#663](https://github.com/auto-mobile-oss/simee/issues/663).

- Measured 2026-11-28 on an Apple M3 Max (16 cores, macOS 26.6.2), Xcode 27.2 (27B52), an iPhone 16
  on the iOS 27.2 runtime (24B8117), in a device set of its own (`simctl --set`).
- The host was busy throughout: its 1-minute load was between 35 and 130 on 16 cores. Counts don't
  depend on that. The CPU and wall-clock figures do, so each one says its rounds and the load, and
  none of them is in `docs/benchmarks.md`: they were not taken under the quiet-host protocol.
- Logs, traces and scripts of the runs are kept outside the repository; what is needed to repeat
  them is in [swiftui-updates/](swiftui-updates/) and under [Reproduce](#reproduce).

## Verdict

| Route | Per-view counts | Needs | Cost | Verdict |
| --- | --- | --- | --- | --- |
| AttributeGraph's own trace, started and stopped from inside the app | Exact; time per view; passes | The app launched with a small inserted library; any build, any device set | App CPU +7 % while a window is open, about +2 % (inside the noise) otherwise; 175 KB/s of trace, read and removed | **Shipped: `ui_updates`, source `trace`** |
| The same trace from launch (`AG_TRACE=1` in the app's environment) | Exact | An environment variable at launch | App CPU +8 % for the app's whole life; 153 KB/s forever; the newest 64 KB can't be read | Not shipped: the on-demand trace is the same data without the two limits |
| Instruments' SwiftUI template (`xctrace record --template SwiftUI`) | Yes, with causes | A device in the default device set; Xcode that can save the trace | Not measurable here (see below); a host-wide 5 s recording took 55 to 65 s and 186 MB | **Records nothing on a simulator** ([why](#instruments-on-a-simulator)): source `instruments` refuses one |
| `Self._printChanges()` | Exact, with what changed | A line of code in every `body`, a debug build | 25 KB of stdout in 8 s | Reference only |
| os_signpost (`log stream --signpost`) | None | Nothing | | Rejected: no per-view signposts |
| UIKit's and Core Animation's signposts (`log stream --signpost`), for UIKit screens | Per kind of work, not per view: update cycles, commits, cell configuration | Nothing in the app | One in-device `log` for the window | **Shipped: `ui_updates`, source `uikit`** ([UIKit screens](#uikit-screens)) |
| `AG_DEBUG_SERVER`, `AG_PROFILE` | | | | Rejected: nothing listens, nothing is printed |

## The sample app

[swiftui-updates/UpdatesSample.swift](swiftui-updates/UpdatesSample.swift), built with `swiftc` for
the simulator (no Xcode project). With `-autodrive 1` a timer ticks 4 times a second. Every `body`
counts itself, and the app reports the counts once a second with a timestamp on the clock
AttributeGraph stamps its events with, so a capture can be compared with the app's own numbers at
the same instant.

| View | What it reads | Expected `body` evaluations |
| --- | --- | --- |
| `RootView` | `@State tick` | one a tick (4/s) |
| `CounterLabel` | `tick`, passed in | one a tick |
| `EighthLabel` | `tick / 8`, passed in | one every 8 ticks: its input is equal the other 7 |
| `PublishedLabel` | an `ObservableObject` published every 2nd tick | one every 2 ticks |
| `ObservedLabel` | one property of an `@Observable` (changed every 4th tick); another changes every tick | one every 4 ticks |
| `StaticHeader` | nothing | once, at launch |
| `Spinner` | a repeat-forever rotation | a few at launch (3 to 6 in these runs), none in a measured window: the animation doesn't run `body` |
| `PulseDot` | a `TimelineView(.animation)` date | one a frame |
| `Rows`, `Row` | a 500-row `List` scrolled once a second | `Rows` once a second; `Row` as rows come into view |

## AttributeGraph's trace

SwiftUI keeps its views in a dependency graph, the private AttributeGraph framework. Searching the
runtime's shared cache for switches found `AG_TRACE`, `AG_TRACE_FILE`, `AG_TRACE_STACK_FRAMES`,
`AG_PROFILE`, `AG_DEBUG_SERVER`, `SWIFTUI_TRACE` and the notify name `com.apple.swiftuitrace.state`.

`AG_TRACE=1` in an app's environment makes it write `$TMPDIR/trace-0001.ag-trace` from launch
(`AG_TRACE_FILE` is the name's prefix, or an absolute path's). `2` adds value and dirty events
(`AG_TRACE=3`: 2.7 times the bytes), `4` adds stack frames to the events that make nodes and edges.
The file is a protobuf stream with no header; `crates/sim-trace/src/agtrace.rs` documents what was
decoded, all of it from files this runtime wrote:

- an event has a kind, a timestamp in seconds on the host's uptime clock, and arguments;
- kinds 7 and 8 begin and end one node's update; 3 and 4 a subgraph's update pass; 39 adds a node
  with its type;
- a node type has a name, and a view's body is a node of type
  `StaticBody<ViewBodyAccessor<V>, …>` or `DynamicBody<ViewBodyAccessor<V>, …>` (a `ViewModifier`'s:
  `ModifierBodyAccessor<M>`).

So one update of such a node is one evaluation of `V.body`, and the time between its begin and end
is the evaluation's cost.

**Accuracy.** Events up to one of the app's reports, against that report, over a 10 s window:

| View | App's own count | Trace, debug build | Trace, release build |
| --- | --- | --- | --- |
| `CounterLabel` | 40 | 40 | 40 |
| `RootView` | 40 | 40 | 40 |
| `EighthLabel` | 5 | 5 | 5 |
| `PublishedLabel` | 20 | 20 | 20 |
| `ObservedLabel` | 10 | 10 | 10 |
| `PulseDot` | 637 (debug run), 594 (release run) | 637 | 594 |
| `Rows` | 10 | 10 | 10 |
| `Row` | 73 | 73 | 73 |
| `Spinner`, `StaticHeader` | 0 | 0 | 0 |

Since launch, the trace has one `RootView` more than the app counted: SwiftUI has a view of that
name too, and type names in the trace carry no module. See [Modules](#modules) for how the two are
told apart.

**The limit that rules the launch variable out.** The file grows in blocks of about 64 KB, and
nothing outside the process flushes the last one: not ending the app (`simctl terminate`, SIGTERM
and SIGINT all left the file as it was). A busy app fills a block in under half a second; an idle
one that is tapped once keeps those updates in memory indefinitely. And the trace runs for the
app's whole life: 153 KB/s for the sample, about 13 GB a day.

**Starting and stopping it from inside.** `AGGraphStartTracing(NULL, 1)` and
`AGGraphStopTracing(NULL)` start and stop the same trace in a running process. Stopping writes
every subgraph's nodes with their types (how a view made before the trace began gets its name)
and closes the file, so nothing is left in a buffer. They have to be called in the app, so
`launch {ui_trace: true}` inserts a library (`crates/sim-api/native/uitrace.c`, about 250 lines of C)
through `DYLD_INSERT_LIBRARIES`. It looks the two functions up by name, watches one directory with
kqueue, and otherwise does nothing: no thread, no timer. `ui_updates` asks it through files in the
app's `TMPDIR` (a simulator app's files are the host's), and the trace's own first and last
timestamps are the window.

**An app already running without the library** ([#738](https://github.com/auto-mobile-oss/simee/issues/738)).
`ui_updates` refuses it and names the fix. `ui_updates {relaunch: true}` builds the library first
(so a failed build leaves the app running), terminates the app, launches it again with the
arguments it ran with and the libraries it had inserted (the shaper) plus the tracer, waits up to
15 s for the new process's `<pid>.ready`, then measures. Its state is reset and the window starts
right after launch, so the result carries `relaunched: true` and says so in `limits`. The rest of
the old process's environment isn't carried (most of it is launchd's and the device's). Two other
routes were checked on a device (2026-12-04) and not built: `launchctl setenv
DYLD_INSERT_LIBRARIES <uitrace.dylib>` in the booted device makes every app launched afterwards
load the library, with no reboot (system daemons too, 12 processes in about a minute; `launchctl
unsetenv` undoes it), but the running app still needs a relaunch; and `lldb -p <pid>` calling
`dlopen` loads it into the running app without a relaunch, stopping it about 2.7 s (one run), which
fails for an app already under Xcode's debugger.

Checked against the app's own counts between two of its reports inside such a trace (2.00 s):
`CounterLabel` 8/8, `EighthLabel` 1/1, `ObservedLabel` 2/2, `PublishedLabel` 4/4, `PulseDot`
120/120, `RootView` 8/8, `Row` 8/8, `Rows` 2/2. That capture, reduced, is the parser's test fixture.

**Cost** (release build, `-autodrive 1`, CPU seconds of the app over 15 s read from `ps`, frames
from the app's own per-frame counter; medians):

| | App CPU in 15 s | Frame rate | Trace | Rounds, host load |
| --- | --- | --- | --- | --- |
| Plain launch | 1.21 s (1.17 to 1.29) | 60.0 | | 5, 40 to 60 |
| Library inserted, not tracing | 1.24 s (1.23 to 1.25) | 59.9 | | 5, 45 to 66 |
| Library inserted, tracing | 1.29 s (1.11 to 1.37) | 60.0 | 2.6 MB (175 KB/s) | 5, 45 to 65 |
| `AG_TRACE=1` from launch | 1.32 s (1.31 to 1.39) | 60.0 | 153 KB/s | 3, 44 to 58 |
| `AG_TRACE=3` | 1.35 s (1.28 to 1.46) | 60.0 | 415 KB/s | 3, 43 to 58 |
| `AG_TRACE=7` (stacks) | 2.24 s (2.19 to 2.28) | 58.7 | 494 KB/s | 3, 35 to 71 |

The spread of the plain runs is as large as the difference to the idle library, so the idle cost
is not shown to be above zero. The `ui_updates` call took 56 ms and 95 ms longer than the window
it measured on the sample (5 s and 10 s windows) and 679 ms longer on Settings (a 4 s window; one
call each): the app's answers to start and stop, reading the trace, and removing it.

**Apps it works on.** Debug and release builds of the sample (stripped, `-O`). A system app:
Settings (`com.apple.Preferences`), launched with the library, names its views
(`SettingsListItem<SettingsSidebarListItemIdentifier>`, `ListLink`, `SidebarSection`,
`NavigationLinkLabel<Label>`); 883 body evaluations in a 4 s window after launch. A process with no
AttributeGraph in it answers that it has no SwiftUI. Not tried: an app with a hardened runtime
that refuses inserted libraries, and physical devices, which simee doesn't drive.

**Other platforms** ([#740](https://github.com/auto-mobile-oss/simee/issues/740)). The library is
built for the platform of the device's runtime. The same sample, built by `build.sh <out dir> debug
<platform>`, a 5 s window on each (2026-12-25, one run each, on a busy Mac). Its label changes four
times a second, so 20 is the count to expect:

| Simulator | `CounterLabel` | `PulseDot` | Updates | Commits |
| --- | --- | --- | --- | --- |
| Apple TV 4K, tvOS 26.5 | 20 | 301 | 3233 | 336 |
| Apple Watch Series 12, watchOS 27.2 | 20 | 315 | 675 | 346 |
| Apple Vision Pro, visionOS 27.2 | 20 | 296 | 1555 | 511 |

The older runtimes (watchOS and visionOS 26.5) weren't tried.

## Skips

A skip is an evaluation of a parent's body that wrote no new input for a child it already had. The
trace says which node wrote which input, but it names a child's parent only as the child is made. Every
view of an app that was running before the trace was made earlier, so `skips` read 0 for all of them
until [#3283](https://github.com/auto-mobile-oss/simee/issues/3283). The snapshot the trace ends with
has each node's inputs, and an indirect attribute there names the node it reads: a view's parent is the
first body one of its inputs leads to.

The sample on an iPhone 17 simulator (iOS 27.2, 2026-12-25): three 12 s windows of the running app, in each
of which `RootView` ran 48 times and every count was the same. The updates match the app's own count of its bodies.

| View | Its input changes | Updates | Skips |
| --- | --- | --- | --- |
| `CounterLabel` | every tick | 48 | 0 |
| `EighthLabel` | every 8th | 6 | 42 |
| `Rows` | every 4th | 12 | 36 |
| `StaticHeader`, `Spinner` | never | 0 | 48 |
| `PublishedLabel` | never: it observes a model that changes every 2nd | 24 | 48 |
| `ObservedLabel` | never: it reads a value that changes every 4th | 12 | 48 |

A `List`'s rows have no body as their parent in the graph, so they have no skips.

## Modules

A node type record in this runtime has `1` its id, `2` the computing type's name, `3` the value
type's name, `4` a small number (4, 28), `5` a size in bytes (48, 64, 376) and `6` flags (10, 14,
19, 34): no metadata pointer, image or module ([#737](https://github.com/auto-mobile-oss/simee/issues/737),
checked 2026-12-04 on 255 type records of a 4 s trace). The module is known inside the process, so
the library writes it: at `stop`, before it answers, `<pid>.modules` lists the nominal types of
every image inside the app's bundle (the directory of its executable: the app, its frameworks and
dylibs), read from each image's `__swift5_types` and `__swift5_types2` (relative offsets to type
context descriptors, the stable Swift ABI: name at +8, the parent chain up to the module), with
nested types as `Outer.Inner` (a type declared in `extension Outer` is listed as `Inner`: an
extension's descriptor names its extended type only as a mangled name, not a parent context, so
the parent isn't known without demangling; a known limit); then the types of SwiftUI's images that share a name with one of
them. `sim_core::agtrace::Modules` reads it (the format; the sample's real list is below):

```
1
app	UpdatesSample	RootView
app	UpdatesSample	Row
framework	SwiftUI	RootView
```

A view whose name (generics left out) is the app's carries its module and `app: true`; every other
view is a framework's (`app: false`); its module is null, except the framework row of a shared name,
which says the module that declares it: `SwiftUI`, or `SwiftUICore` for a type declared there. A name both declare has one body node type for
each (on the sample, type 61 `DynamicBody<ViewBodyAccessor<RootView>>` is the app's and type 35
`StaticBody<ViewBodyAccessor<RootView>>` SwiftUI's). Of those, the app's are the ones whose value
type (what the body returns) names a type only the app declares (a name SwiftUI declares too, such
as `Row` or `Label` if both do, is no evidence, or the two rows could swap): the app's `RootView` returns a
`TupleView` of `StaticHeader`, `CounterLabel` and so on, SwiftUI's a `ModifiedContent` of its own
types. Where all or none do, the rule can't tell them apart and they stay one row, the app's. A
`StaticBody` and a `DynamicBody` of one type have one value type, so they stay one row.

**On a simulator** (iOS 27.2, debug build, 2026-12-05): the list the tracer wrote for the sample has
no `framework` line, and one line that isn't the app's (`app __C WritingOptions`, the imported
`JSONSerialization.WritingOptions`; the reader drops module `__C`). SwiftUI declares no top-level
`RootView`: its `RootView`s are nested (`TabItem.RootView`, `MainMenuItemHost.RootView`,
`_TestApp.RootView`, UIKit's `ToolbarVisualProvider.RootView`), the tracer lists them as
`Outer.RootView`, and the trace names a nested type by its own name alone, so type 35 prints as
`RootView` with no list entry to match. Two body types of one whole name with different value types
are two types, so the value-type rule splits them unlisted too, the framework's row with module null.
On the launch fixture with that captured list, `RootView` is the app's 8 (what the app counted) and
the framework's 1. A `ui_updates` window can't show that split on the sample: type 35 is evaluated
once, at launch, before the tracer's `start` (with `relaunch: true` too). Over a window of the
running app the rows match the app's own counts between two of its reports (4.0 s: `CounterLabel`
16/16, `RootView` 16/16, `PulseDot` 232/232, `PublishedLabel` 8/8, `Row` 7/7, `ObservedLabel` 4/4,
`Rows` 4/4, `EighthLabel` 2/2), every one `app: true` in module `UpdatesSample`, and SwiftUI's views
`app: false`. The same nesting means an app's nested view (`Outer.Inner`, `Inner` in the trace)
finds no list entry and is classed a framework's: not yet handled.

Checked on the host, not on a simulator: the library inserted into a macOS SwiftUI program lists
its types (a nested and a private one included) and SwiftUI's `Text` and `EmptyView` for the
program's types of those names, in 24 ms from `stop` to the answer. A library built before this
writes no list, and the rows are one a name, as before.

## Instruments' SwiftUI template

`xctrace record --template SwiftUI` is Time Profiler, Hangs, Points of Interest and the SwiftUI
instrument; the instrument alone is `--instrument SwiftUI`. It reads the same graph trace through
the kernel trace buffer rather than a file.

**It can't reach a simulator outside the default device set** (Xcode 27.2):

- the device is not in `xctrace list devices`, and `--device <udid>` answers
  `No devices found matching: <udid>`;
- on the host target, `--attach <pid>` of the simulator app answers
  `Cannot find process for provided pid`, and by name `Cannot find process matching name`;
- `HOME` and `CFFIXED_USER_HOME` pointed at a directory whose
  `Library/Developer/CoreSimulator/Devices` is the lane's set change nothing;
- a host-wide recording (`--instrument SwiftUI --all-processes`) has rows for macOS processes
  only (NotificationCenter), none for the simulator app, also with `com.apple.swiftuitrace.state`
  set to 1 inside the device.

The lane's rule was to leave the default device set alone, so a recording of a simulator app was
not made. What was measured is the host-wide recording:

| | |
| --- | --- |
| Does Xcode 27.2 finish saving? | Two of three host-wide 5 s recordings saved, in 55 s and 65 s; one was still "Stopping recording" after 170 s and was killed. [#668](https://github.com/auto-mobile-oss/simee/issues/668)'s report was Xcode 26.6 never saving on an iOS 26.5 simulator; that pair wasn't installed to retry |
| Trace size | 186 MB for 5 s, all processes |
| Export | `--toc` 2.5 s; one table 2.1 s |
| xctrace's own CPU, and the app's with a recording attached | Not measured |

The export's tables (`sim_core::xctrace` reads them; the test fixtures are the first rows of
these): `swiftui-updates` with start and duration in nanoseconds, update type (`View Body
Updates`, `Representable Updates`, `Other Updates`), the node's description, module, view name,
process, thread, root causes, severity and downstream cost; `swiftui-update-groups` with one row
per update transaction; `swiftui-causes`, `swiftui-full-causes`, `swiftui-changes` and
`swiftui-layout-updates`. A view made before the recording began has
`[unknown view: created before tracing started?]` for its name and `<unknown>` for its module;
its description is still the graph node's type, which is what `ui_updates` names it from.

`ui_updates {source: "instruments"}` is built on that: the recording with a deadline (the window
plus 180 s to stop and save), a refusal for a device outside the default set and for Xcode 26.6
with iOS 26.5, the export and the parser. It is tested with a stand-in `xctrace` and the real
exports.

### Instruments on a simulator

A recording of a simulator app is empty, and `ui_updates` refuses to make one
([#739](https://github.com/auto-mobile-oss/simee/issues/739)):

- **What a recording does** (2026-12-04, Xcode 27.2 with iOS 27.2 and 26.5, devices in the default set). `--template
  SwiftUI` stops at once with `Hitches is not supported on this platform.` `--instrument SwiftUI` alone attaches, saves in
  6 to 7 s and warns `Trace file had no SwiftUI data`; every SwiftUI table has no rows.
- **Why** (2026-12-25, iOS 27.2). SwiftUI, UIKit and Core Animation don't write the instrument's data themselves. When
  `com.apple.swiftuitrace.state` is set they load `SwiftUITracingSupport.framework`, whose code registers the app with the
  `swiftuitraced` daemon. macOS has both. The simulator runtime has neither, and an app there logs it
  (subsystem `com.apple.UIKit.tracing`): `handle_trace_notification: failed to load SwiftUITracingSupport`. So nothing is
  emitted that simee could collect in Instruments' place.
- **What would change it.** A runtime that has the framework: `ui_updates` looks for it and stops refusing. The source
  `trace` reads the same dependency graph through AttributeGraph's own trace, which the runtime does have.

## Other routes

- **`Self._printChanges()`** in every `body` of the sample: the lines per view equal the app's
  counts for all ten views over 8 s (`CounterLabel` 28, `PulseDot` 411, `Row` 544, …), and each
  says what changed (`@self`, `_model`, `__tick`, `\Observed.value`). It needs the call in the source and prints to stdout
  (25 KB in those 8 s). It is the one route that names the changed property; the trace has that
  information in its edges, which are not decoded.
- **os_signpost.** `log stream --signpost --process UpdatesSample` in the device shows
  `com.apple.UIKit` (`UpdateCycle`, `CollectionView`, `ScrollView`), `com.apple.coreanimation`
  (`Transaction`/`Commit`) and Foundation's interaction tracking. Nothing from SwiftUI or
  AttributeGraph, per view or otherwise, with `com.apple.swiftuitrace.state` at 0 or 1. The
  instrument's data goes to the kernel trace buffer, which only a tracing session reads.
- **`AG_DEBUG_SERVER=1`** (values 1 and 3): the process listens on no socket and logs no
  `graph://` address. **`AG_PROFILE=1`**: no output and no file.
- **`com.apple.swiftuitrace.state`** set to 1, 2 or 3 inside the device makes no trace file.

## What `ui_updates` returns on iOS, and what it can't

Source `trace`: `nodes` with the view's type name, its `module` and whether it is the app's (`app`), its evaluations and `total_ms` (time inside
them, what they pulled included); `updates`; `update_ms` (time in outermost evaluations); `passes`
(update passes of a view graph that evaluated a body: a list's cells are graphs of their own, so
there can be several a frame); `per_frame` (one entry per Core Animation commit that followed a
pass, or without commits the passes that begin within 8 ms of each other); `exact: true`; `duration_ms` from the trace's own first and last event.

| Field | iOS | Why |
| --- | --- | --- |
| `skips` | null; with `skips: true`, parent evaluations that wrote no new input for an existing child | SwiftUI keeps no count of its own: read from the level 3 trace's input writes ([#733](https://github.com/auto-mobile-oss/simee/issues/733)); checked against the sample on a device ([Skips](#skips)) |
| `file`, `line` | the app's views: the file and line of their `var body`, from the build's dSYM; null with the reason in `limits` without one, for a stripped build, a framework's view, a type local to a function, a body in a constrained extension or another module's extension, and a name two of the app's types share (two files' private types of one name included); only types with a SwiftUI `View` conformance count | The trace has type names only, so each name's `body` getter is looked up in the app's symbols ([Source locations](#source-locations), [#734](https://github.com/auto-mobile-oss/simee/issues/734)). Tested with stand-in tools and against the real ones on a host `swiftc -g` build; not yet checked on a device |
| `causes`, `cause` | empty and null for `trace`; with `causes: true`, classes (`@self (parent V)`, `@self`, `dynamic property #id`, `observation`, `initial evaluation`), and `cause` counts each update's own (`parent`, `dynamic_property`, `observation`, `initial`, `unknown`, or classes joined by `+`) | Read from the type of the input written ([#735](https://github.com/auto-mobile-oss/simee/issues/735)): an `_External` input is a dynamic property, any other is `@self`, a `41` is observation. `@State`, `@StateObject` and `@ObservedObject` are one class: on the sample, RootView's `__tick` (9056), `__target` (9084), `_model` (9112, the `@StateObject`) and `__observed` (9140), and PublishedLabel's `@ObservedObject` `_model` (22752), are all `_External` nodes of value type `()`, written alike (telling them apart needs `AG_TRACE=7`'s creation stacks, not built). A `TimelineView` writes its child's input outside any body: `@self` with no parent (PulseDot). Names (`__tick`, `_model`, `\Observed.value`) aren't in the trace; `instruments` names them. Device check, 2026-12-10, iPhone 17, iOS 27.2 (24B8117), 22 s of the sample at `AG_TRACE=3 -autodrive 1 -printChanges 1 -rows 200`, per update against `_printChanges`: 1600 of 1947 agree (82.2 %); the 346 misses that are first evaluations (`initial` here, `@self` there: all 343 of `Row`'s, which are new list cells, and one each of `EighthLabel`, `ObservedLabel`, `StaticHeader`) left aside, 1600 of 1601 (99.9 %); the one other is a `Spinner` toggle that also had its parent write a new input (`dynamic_property+parent`, where `_printChanges` says `__on`). Every other view agreed on every update. `_printChanges` lost its last lines when the app was terminated (stdout unflushed: 1337 PulseDot lines, 1382 evaluations in the trace), so the trace's tail is not compared |
| `frames` | the app's Core Animation `Commit` signposts in the trace's span; null with the reason in `limits` when the device's `log stream` didn't run | Commits, not yet confirmed as displayed frames: `limits` says commits may outnumber them. `per_frame` is keyed by commit ([Frames](#frames), [#736](https://github.com/auto-mobile-oss/simee/issues/736)) |
| `module`, `app` | the app's types: their module and `true`; others: null and `false`, except the SwiftUI row of a name the app also declares (`SwiftUI`, `false`); both null from a tracer that lists no modules | The trace has no module: the library lists the app's types at `stop` ([Modules](#modules), [#737](https://github.com/auto-mobile-oss/simee/issues/737)). A name the app and SwiftUI share is two rows where the body's value type tells them apart, listed or not (SwiftUI's nested `RootView`s aren't). Checked on an iOS 27.2 simulator ([Modules](#modules)); an app's nested view is classed a framework's; no `app_only` filter yet |
| A running app | must be launched with `ui_trace` | Tracing starts from inside the process ([#738](https://github.com/auto-mobile-oss/simee/issues/738)) |
| `instruments` | refused on a runtime without `SwiftUITracingSupport.framework`, every one so far | Its apps write no data for the instrument ([Instruments on a simulator](#instruments-on-a-simulator), [#739](https://github.com/auto-mobile-oss/simee/issues/739)) |
| tvOS, watchOS, visionOS | as on iOS | The library is built for each ([#740](https://github.com/auto-mobile-oss/simee/issues/740)) |
| UIKit screens | source `trace`: nothing counted; `limits` says so in every window, with the time SwiftUI's graph took and its share of the window. Source `uikit`: the app's update cycles, their time and instructions, Core Animation commits, and a node per UIKit signpost kind | Only SwiftUI bodies are graph nodes ([#741](https://github.com/auto-mobile-oss/simee/issues/741)). The share is wall time (the trace has no thread ids) and the rest includes idle: the sample app, all SwiftUI, spends 20 ms of a 2 s window (1 %) in its graph, so a small share does not mean UIKit. Source `uikit` reads UIKit's own signposts ([UIKit screens](#uikit-screens)); it has no per-view-class counts |
| `record` | null | The measurement is not written to the performance store yet ([#742](https://github.com/auto-mobile-oss/simee/issues/742)) |

The desktop's Performance pane has no "UI updates" section yet: the pane is not on main.

## UIKit screens

`ui_updates {source: "uikit"}` ([#741](https://github.com/auto-mobile-oss/simee/issues/741)) counts a
UIKit screen's updates from UIKit's and Core Animation's own signposts. It needs no library in the
app and no relaunch, so it works on any running app, Apple's included.

Measured 2026-12-13 on a new iPhone 17 Pro, iOS 27.2 (24B8117), Xcode 27.2. The host was busy (1-minute
load 50 to 70 on 16 cores), so the counts below are one run each, and the times are not benchmarks.
`xcrun simctl spawn <udid> log stream --signpost --style ndjson --predicate 'processID == <pid>'`
ran against Settings (`com.apple.Preferences`, a UIKit collection view hosting some SwiftUI) and
Files (`com.apple.DocumentsApp`):

| Window | `UpdateSequence` | `Commit` | Other UIKit signposts |
| --- | --- | --- | --- |
| Settings, 8 s idle | 3 | 3 | none |
| Settings, 11 s, four swipes | 299 + 2 in `UpdateCycle.Stalls` | 312 + 3 in `Transaction.Stalls` | `NotifyIdleObservers` 111, `UsePrefetchedCell` 26, `PrefetchCellForItem` 13, `CellForItem` 2, `Scroll_*` 4 each |
| Files, 8 s idle | 1 | 1 | none |

What was learned:

- Every update cycle with work is one UIKit `UpdateSequence` `event` (category `UpdateCycle`), its
  message the begin in mach ticks and `instructionCountDelta=<n>`. Every commit is one
  `com.apple.coreanimation` `Commit`. All 312 commits were on the main thread.
- A long cycle or commit is logged under `UpdateCycle.Stalls` or `Transaction.Stalls` instead of
  the plain category, not as well (none of the stall stamps were among the plain ones; the two
  stall cycles lasted 22 and 14 ms). Both are counted; the stall ones also as `stalls`.
- An idle screen emits almost nothing: a window with no UI work counts zero.
- There is no signpost per view class, `layoutSubviews` or `drawRect`. The finest UIKit gives is
  per kind of work: `CollectionView` and `TableView` cell configuration and prefetch, scroll
  phases, batch updates. Counting layout per view class would need swizzling in an inserted
  library, a new private-API surface. That is not built.
- xctrace's Core Animation instruments were not needed: the same signposts arrive with no
  recording, export or default-set limit.

How it is built: `sim_ios_guest::uikit_updates` sums one process's signposts that ended inside the
window, and `ui_uikit.rs` attaches the stream before the window and reads it until 250 ms after.
Both backends run the same `log` with the same predicate. Native spawns it through CoreSimulator.
Stock runs `xcrun simctl spawn <udid> log stream` and stops it with SIGINT, which `simctl` passes
on. In the result, `updates` and `passes` are cycles, `update_ms` their summed time,
`instructions` their summed `instructionCountDelta`, `frames` the commits, and `per_frame` has one
entry per commit with the cycles before it. Each node is one signpost kind (`category.name`).

Device check, same device, `simee ui-updates <udid> <app> --source uikit`:

| Run | updates | frames | update_ms |
| --- | --- | --- | --- |
| Settings, 5 s idle, native | 0 | 0 | 0 |
| Settings, 8 s, four swipes, native | 300 | 308 | 378 |
| Settings, 8 s, four swipes, stock | 298 | 316 | 380 |
| Settings, 4 s idle, native | 0 | 0 | 0 |
| Files, 4 s idle | 0 | 0 | 0 |
| Files, 5 s, a tab tap and a swipe | 159 (3 stalls) | 138 | 297 |

## Source locations

How `file` and `line` are found ([#734](https://github.com/auto-mobile-oss/simee/issues/734), host check
2026-12-04 on the sample's debug build, an iPhone 17, iOS 27.2). The first idea was the trace's
stack frames (`AG_TRACE=7`, with `AG_TRACE_STACK_FRAMES=40`): a node-added event carries frames as
`{image index, offset}` against the image table in the trace's first event. Even with 40 frames, a
body node's creation stack had exactly one app frame, the protocol witness thunk
`static View._makeViewList(view:inputs:) in conformance CounterLabel`, which `atos` places at
`<compiler-generated>:0`: the parent's body call isn't on the stack, so the frames give the type,
which the trace already names. They also nearly doubled the app's CPU (2.24 s against 1.21 s in
15 s) at 494 KB/s of trace. That route is dropped; the trace stays at level 1.

Instead the body is looked up by name. A debug build keeps each type's getter as a local symbol
(`$s13UpdatesSample12CounterLabelV4bodyQrvg`, `UpdatesSample.CounterLabel.body.getter`), and its
dSYM's line table places it on the `var body` line. After a window, `crates/sim-api/src/ui_symbols.rs`:

1. reads the traced process's executable path (a simulator app is a host process) and its UUID for
   the host's architecture (`xcrun dwarfdump --uuid`);
2. finds the dSYM: the caller's `dsym`, else `<App>.app.dSYM` beside the bundle, else the one
   Spotlight indexed (`mdfind "com_apple_xcode_dsym_uuids == <UUID>"`, which covers Xcode's
   DerivedData products), each checked for the same UUID; with none, the executable itself, whose
   debug map `atos` can follow to the build's object files while they exist;
3. lists every text symbol that may be a `body` getter and every SwiftUI `View` conformance
   descriptor (`nm -U`), demangles them (`swift-demangle --compact`: identifiers share words,
   `0B5Label`, so a plain parse misreads them), keeps the getters of types that conform to `View`
   (a model's stored `var body: String` is no view's), and places each with `atos -arch arm64 -o <DWARF> <addresses>`, once per UUID for the
   server's life;
4. matches each app node's name (generic arguments dropped at any depth, so `Outer<Int>.Inner` is
   `Outer.Inner`; a nested type by its whole path or its innermost names; a `private` or
   `fileprivate` type, demangled `M.(Row in _3F2B…)`, by its name) in its `module`, or in the
   executable's own module when names collide.

`sim_core::swift_symbols` has the parsing and matching, tested on `nm`, `swift-demangle` and `atos`
output from a `swiftc -Onone -g` build. A generic type's getter is mangled without its arguments, so
`Row<Text>` finds `Row.body.getter`. A getter in a constrained extension or another module's
extension, a type local to a function, a name two of the app's types share (two files' private types
of one name included), and a stripped release build (`strip -x` leaves no body
symbols) all leave the node's `file` and `line` null, and `limits` says how many were filled and why
the rest weren't, or why none could be. The window never fails for it.

## Frames

Why `frames` is null ([#736](https://github.com/auto-mobile-oss/simee/issues/736), checked 2026-12-05 on the
code, without a device). AttributeGraph records when a view graph updated, not what Core Animation
committed or the display showed. So `per_frame` groups the passes that begin within 8 ms of each
other. That is a frame's worth of updating, not a drawn frame. Dividing the window by a refresh
interval is no answer either: it assumes a display rate (60 or 120 Hz) and counts frames the app
didn't draw.

What would fill it is Core Animation's `Commit` signpost. `log stream --signpost --style ndjson` in
the device shows one per committed transaction, with `machTimestamp`, `processID` and `threadID`
(iOS 27.2 host check on #736: Commit to Commit median 16.7 ms, and stalls show as 33 ms and 83 ms
gaps). The host side is tested on hand-written lines. `sim_core::signpost::commits` reads
the lines, keeps one process's commits and converts mach ticks with a `StreamClock`. `next_commit`
assigns a pass to the commit that follows it. `ui_trace::trace_result_with` then fills `frames`
with the commits inside the trace's span and keys `per_frame` by commit.

The clocks don't join without an offset. The trace's seconds are `CLOCK_UPTIME_RAW`
(`mach_absolute_time`, stopped while the host sleeps), but `log`'s `machTimestamp` is mach
continuous time, which counts sleep. A host check on 2026-12-05 (`log stream --style ndjson
--signpost` for 2 s on an Apple silicon Mac that had slept since boot): all 1,983 stamps, times
125/3, fell inside the `CLOCK_MONOTONIC_RAW` readings taken around the stream and none inside the
`CLOCK_UPTIME_RAW` ones; the two clocks were 71,642 s apart. Without the offset every commit lands
20 hours past the trace and `frames` is 0. So `StreamClock` subtracts the continuous clock's lead,
`sim_hostclock::continuous_offset_ns` (`CLOCK_MONOTONIC_RAW` read between two `CLOCK_UPTIME_RAW`
reads), read just before the window opens. A host sleep during the window moves it; such a window's
trace is unreliable anyway.

Wired on 2026-12-05, without a device. `ios.rs`'s `ui_updates` starts `log stream --signpost
--style ndjson --predicate` with `signpost::predicate(pid)` (`PREDICATE` and `processID == pid`)
through `Device::exec_stream`, before `start`. `ui_trace::measure_with_commits` waits up to 5 s for
the stream's first line (the `Filtering the log data` banner) before sending `start`, reads on for
250 ms after `stop` answered, then signals the stream and waits up to 5 s for its output to end.
The host timebase is `sim_hostclock::mach_timebase` (`mach_timebase_info`; `(1, 1)` off macOS).
The stream is started only once the app's window lock is held, so a window refused because
another is open doesn't start it; a window the app refuses (no SwiftUI) has started it and stops it.
A stream whose output ended on its own is never signaled afterwards: its pid may be reused.
A stream that fails to start, ends at once or prints nothing leaves the window as it was: `frames`
null and the reason in `limits`. A stream that delivered no commit of the app gives `frames` 0, and
`limits` says it may be the stream. Tested on fake stream output (`ui_trace`'s tests).

What is left, all on a device:

1. Check the gate: that the banner comes after `log` is attached, so commits from the trace's first
   milliseconds are seen, and that 250 ms after `stop` is enough for the last commits to arrive.
   Check that `processID == pid` is accepted in the predicate; if it isn't, every window reports
   `frames` 0 and the predicate falls back to `PREDICATE` (the parser keeps one process anyway).
2. Device checks before `frames` is published as drawn frames:
   - The host check saw 578 commits in 8 s on the sample. That is 72/s against a 60 Hz display, so
     some commits are not frames: transactions committed off the main thread, or with nothing to
     draw. Keeping only the main thread's commits (`threadID` of the first commit at
     launch, or the thread the library answers on) may close the gap. Until that is checked,
     `limits` says `frames` counts commits and that commits may exceed displayed frames.
   - Measure the in-device `log` process's CPU while it streams.
   - Expect about 60 commits a second on the sample while `PulseDot` animates.

Routes in the inserted library were considered and set aside. Each needs device research, and none
counts commits honestly without it:

- A run loop observer ordered after Core Animation's commit observer (order 2000000) fires on every
  main run loop turn, including turns with nothing to commit. It counts turns, not frames.
- A `CADisplayLink` counts display refreshes, not frames the app drew. It also wakes the main
  thread every refresh, which changes what the window measures.
- Interposing `CA::Transaction::commit` does not work: it is a call inside QuartzCore, and
  `DYLD_INSERT_LIBRARIES` interposing only rebinds calls between images.
- Interposing the signpost emit function does not help either. Core Animation emits only while
  the signpost is enabled, which is while a `log stream` is attached, so the stream is needed
  anyway.
- `+[CATransaction addCommitHandler:forPhase:]` is private, registers for the current
  transaction only, and was not tried.

The frame monitor (#665, #667) counts what a device presented on the host, and would be a
cross-check by time. It is not needed for the signpost route.

## Reproduce

```sh
export DEVELOPER_DIR=/Applications/Xcode-27.2.0.app/Contents/Developer
docs/research/swiftui-updates/build.sh /tmp/out release          # /tmp/out/UpdatesSample-release.app
SET=/tmp/set; UDID=$(xcrun simctl --set $SET create ui "iPhone 16" com.apple.CoreSimulator.SimRuntime.iOS-27-2)
xcrun simctl --set $SET boot $UDID && xcrun simctl --set $SET install $UDID /tmp/out/UpdatesSample-release.app

# ui_updates end to end, checked against the rates the sample is built to have
SIMEE_UI_UPDATES_UDID=$UDID SIMEE_UI_UPDATES_SET=$SET SIMEE_UI_UPDATES_APP=dev.simee.research.updates \
SIMEE_UI_UPDATES_ARGS="-autodrive 1" SIMEE_UI_UPDATES_SECONDS=10 \
SIMEE_UI_UPDATES_EXPECT="CounterLabel:4,RootView:4,PublishedLabel:2,ObservedLabel:1,EighthLabel:0.5,Rows:1" \
  cargo test -p simee-api --lib ui_updates_on_a_device -- --ignored --nocapture

# the trace from launch, by hand; the app prints `PROBE {...}` with its own counts
SIMCTL_CHILD_AG_TRACE=1 xcrun simctl --set $SET launch --console-pty $UDID dev.simee.research.updates -autodrive 1
ls "$(xcrun simctl --set $SET get_app_container $UDID dev.simee.research.updates data)/tmp/"

# the parser's fixtures: a trace cut down to its body nodes
python3 docs/research/swiftui-updates/reduce.py trace-0001.ag-trace out.ag-trace --until <up_s of a PROBE line>
```

`-printChanges 1` turns on `Self._printChanges()` in the sample; `-rows N` sets the list's length.
