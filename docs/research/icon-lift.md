# Home-screen icon drags: XCUITest against simee

Issue [#1841](https://github.com/auto-mobile-oss/simee/issues/1841): `drag_path` with a hold and
`drag_and_drop` pick up an item in an app but did not lift a home-screen icon. The owner asked for
a baseline: does XCUITest's own `press(forDuration:thenDragTo:)` move an icon, what does that
gesture look like at the HID level, and how does simee's differ.

- Measured 2026-12-08 on an Apple M3 Max (16 cores, macOS 26.6.2), Xcode 27.2 (27B52), simee at
  `d4d8dce4` (a debug build of the CLI), on two new iPhone 17 simulators in the default device set:
  iOS 27.2 (24B8117) and iOS 26.5 (23F77). The host's load averages were between 12 and 73.
- The UI-test project is [icon-lift/](icon-lift/): a touch probe app and two XCUITests, built with
  XcodeGen and `xcodebuild` ([Reproduce](#reproduce)).
- Timings below are milliseconds from SpringBoard's "Icon touch began" log line, from one run
  each; they move by a few tens of milliseconds between runs and with the host's load.

## Verdict

| Runtime | XCUITest `press(forDuration:thenDragTo:)` | simee `drag_and_drop` (defaults: 600, 500, 200 ms) | simee `drag_path` |
| --- | --- | --- | --- |
| iOS 26.5 | moves the icon with a 0.5 s or 2 s hold; not with 1 s | **moves the icon** | moves it with a 2000 ms hold; not with 1000 or 1500 (600 ms wasn't run as `drag_path`; `drag_and_drop`'s 600 ms hold moves it) |
| iOS 27.2 | never: holds of 0.5, 1, 2 and 3 s, at XCTest's speed and at 100 pt/s, with a 0.5 s hold on the target, and in edit mode | never | never: holds of 600, 1000 and 3000 ms |

- **simee's gesture matches XCUITest's outcome on both runtimes.** Where XCUITest moves an icon
  simee does too, with the same timing; where XCUITest can't, neither can simee. No change to
  simee's gesture logic or HID messages came out of this: the differences that remain between the
  two inputs (below) change nothing SpringBoard does.
- **iOS 26.5:** SpringBoard begins an icon drag only when the finger first moves before the
  context menu starts to present (about 740 ms after touch down) or after it has finished
  presenting (about 1,770 ms). A first move between the two lets the menu finish; the drag then
  starts late (1,495 ms in XCUITest's 1 s run, 1 ms before the finger lifted) or not at all.
  `drag_and_drop`'s 600 ms default hold is inside the first window, which is why it works.
- **iOS 27.2:** SpringBoard never starts the drag: at about 410 ms, the moment 26.5 starts it,
  27.2 reverses the icon's lift instead, then shows the context menu, and moves later only dismiss
  the menu or scroll the page. XCTest's touches come from a different digitizer than simee's
  (below) and get the same result. Whether a mouse drag in Simulator.app moves an icon on 27.2
  wasn't tested: lanes don't drive Simulator.app.
- **The 27.2 gate isn't in the touch.** Every home-screen icon view is "paused", and 27.2 refuses
  to drag a paused icon view; with the pause cleared, simee's unchanged `drag_and_drop` moves the
  icon on both 27.2 runtimes ([The gate on iOS 27.2](#the-gate-on-ios-272)). No touch property,
  force or timing changes it.

## How the gestures were observed

- **SpringBoard and backboardd:** `log stream` on the device (`simctl spawn <udid> log stream
  --level debug`) with SpringBoard's lines about icons, drags and context menus, backboardd's touch
  lines and testmanagerd's. backboardd logs every digitizer event it routes (`Digitizer token: …;
  down|move|up; subevents: [path …; {x, y} …]`), with the point in points; SpringBoard's
  `IconDragging` and `IconContextMenu` categories log the drag's states. A screen recording ran
  beside it (`simctl io recordVideo`).
- **XCTest's plan:** testmanagerd logs the synthesized event it plays ("touch down {x, y}", "touch
  move … with pressure 0.0000", "Added action … offset:2.000") and the virtual HID service it
  plays it through.
- **What an app receives:** the probe app ([icon-lift/Probe/Probe.swift](icon-lift/Probe/Probe.swift))
  records every `UITouch` it is sent (time, phase, location, `force`, `majorRadius`, its tolerance,
  type) and, for the first event of each phase, the `IOHIDEvent` behind it with every digitizer
  field. The same drag went to it from XCUITest (`testProbeDrag`) and from `simee drag-path`.
- **Did the icon move:** `testDragHomeScreenIcon` lists the page's app icons in reading order
  before and after; simee's runs were checked by SpringBoard's "icon drop" line and a screenshot.

## The gesture XCUITest plays

`press(forDuration: 2, thenDragTo:)` on a home-screen icon, as testmanagerd plans it: touch down,
a move to the same point at offset 0 with pressure 0, a move to the target at offset 2.000 s (the
hold's end), touch up at 2.317 s. The drag's duration comes from the gesture's velocity
(`.default`; 0.32 s for 158 pt here). It is played through a virtual HID service testmanagerd
creates, "(Recap) touchscreen digitizer", sender `0x00010BB220000022`, not the simulator's own
digitizer; backboardd logs "touch down without previous range event" for its first contact.

During the hold it sends moves at the touch-down point: backboardd logged them at 23, 37, 66, 90,
103, 171, 216 and 284 ms after the down, then a few hundred ms apart. UIKit drops moves that don't
move, so an app sees none. The drag itself is a move every 16.7 ms (60 Hz), interpolated on the
line to the target; the up comes with the last move.

## simee against XCUITest

The same drag on the probe app on iOS 27.2: down at (120.7, 262.3) pt, a 1 s hold, a drag to
(301.7, 393.3) pt. XCUITest: `testProbeDrag`; simee: `drag-path 362 787 905 1180 --hold-ms 1000
--segment-ms 433` (pixels; 3 per point).

| What the app sees | XCUITest | simee `drag_path` |
| --- | --- | --- |
| Hold before the first move | 1,016.7 ms | 1,058.6 ms |
| Moves during the hold | none (the same-point moves are dropped) | none |
| Moves during the drag | 27, every 16.7 ms, over 432 ms | 9, every 39 to 53 ms, over 384 ms |
| Up | with the last move, at the target | with the last move, at the target |
| `UITouch.force`, `maximumPossibleForce` | 0, 0 | 0, 0 |
| `UITouch.majorRadius` (tolerance) | 23.6 pt (0) | 20.0 pt (5.0) |
| `UITouch.type` | direct | direct |

The `IOHIDEvent`s (a hand event with one finger child):

| Field | XCUITest | simee |
| --- | --- | --- |
| Sender | `0x00010BB220000022`, Recap virtual digitizer, `BuiltIn` 0 | `0x0ACEFADE00000007`, SimulatorHID's digitizer, `BuiltIn` 1 |
| Hand flags | `0xb0005` | `0xb0015` |
| Finger `TransducerIndex`, `Identity` | 2, 2 | 1, 2 |
| Finger event mask: down / move / up | Range Touch Identity / Position Attribute / Touch Identity | Range Touch / Position / Range Touch |
| `Pressure` | 60 while down, 0 at the up | 0 |
| `MajorRadius`, `MinorRadius` | 0.027, 5.0 | 4.6, 3.8 |
| `Twist` | 0 | 90 |
| `Quality`, `Density`, `Irregularity` | 1, 1, 1 | 1.5, 1.5, 0 |

None of these decides an icon drag. On 26.5 both start one with the same timing; on 27.2 both get
the same lift reversal at about 410 ms, before any move. simee's messages come from SimulatorKit's
builder (`IndigoHIDMessageForMouseNSEvent`, the one Simulator.app uses); writing XCTest's
pressure, radius or masks into them would be guessing at fields that made no difference here.

## SpringBoard's timelines

Milliseconds from "Icon touch began"; "lift" is SpringBoard's "will animate drag lift" and "lift
preview (active)", "begin" its "will begin drag", "drop" its "icon drop".

| Run | Lift | Context menu | First move | Drag | Up | Result |
| --- | --- | --- | --- | --- | --- | --- |
| 26.5, XCUITest, 0.5 s hold | 414 | dismissed at 564 | 500 | begin 579 | 981 | drop 1,001: moved |
| 26.5, XCUITest, 1 s hold | 419 | presenting from 740 | 1,000 | begin 1,495 | 1,496 | not moved |
| 26.5, XCUITest, 2 s hold | 414 | presented at 1,770 | 2,000 | begin 2,015 | 2,498 | drop 2,518: moved |
| 26.5, simee `drag_and_drop` (defaults) | 415 | dismissed at 664 | 600 | begin 679 | 1,303 | drop 1,315: moved |
| 26.5, simee `drag_and_drop`, `hold_ms` 2000 | 416 | presented at 1,770 | 2,000 | begin 2,015 | 2,686 | drop 2,699: moved |
| 26.5, simee `drag_and_drop`, `release_hold_ms` 1500 | 416 | dismissed at 649 | 600 | begin 663 | 2,590 | drop 2,599: moved |
| 26.5, simee `drag_path`, 1000 ms hold | 415 | presenting from 738 | 1,000 | none | 1,310 | not moved |
| 26.5, simee `drag_path`, 1500 ms hold | 414 | presented at 1,761 | 1,500 | none | 1,818 | not moved |
| 26.5, simee `drag_path`, 2000 ms hold | 414 | presented at 1,770 | 2,000 | begin 2,016 | 2,307 | drop 2,320: moved |
| 27.2, XCUITest, 2 s hold | reversed at 416 | presented at 1,972 | 2,000 | none | 2,327 | not moved |
| 27.2, XCUITest, edit mode, 0.3 s hold | reversed at 101 | none | 300 | none: the page scrolls at 331 | | not moved |
| 27.2, simee `drag_and_drop` (defaults) | reversed at 408 | dismissed at 707 | 600 | none | 1,297 | not moved |
| 27.2, simee `drag_path`, 600 ms hold | reversed at 414 | dismissed at 647 | 600 | none | 914 | not moved |
| 27.2, simee `drag_path`, 1000 ms hold | reversed at 411 | presenting from 737 | 1,000 | none | 1,432 | not moved |
| 27.2, simee `drag_path`, 3000 ms hold | reversed at 416 | presented at 1,837 | 3,000 | none | 3,309 | not moved |

On 26.5 the lift is the drag interaction's: SpringBoard registers the drag item
(`com.apple.springboard.private.appdrag`), starts tracking a drag and puts it in "lift preview
(active)". On 27.2 none of those lines appear: the drag interaction never asks for an item, and
the icon view's own lift animation turns back. 27.2 also starts a text input session whenever a
context menu presents, so the on-screen keyboard comes up (the side note in #1841).

## The gate on iOS 27.2

Measured 2026-12-08 on the same Mac with the same simee build, on two new simulators: an iPhone 17
on iOS 27.2 (24B8117) and an iPhone Duo on the second 27.2 runtime
(`com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4`, 24B91016s). lldb (Xcode 27.2) was
attached to each device's SpringBoard, found by PID under that device's `launchd_sim`, with
logging breakpoints that let SpringBoard keep running. Each breakpoint stalls SpringBoard for tens
of milliseconds, so the times below are not comparable with the timelines above; the order of the
calls is what the trace shows. The traces are from `drag_and_drop` with its defaults and from
`drag_path` with a 2,500 ms hold.

**Where the lift is cancelled.** On 27.2 the icon's own drag-interaction drivers don't start the
drag. When the context menu's long press begins, `_UIClickPresentationInteraction` replaces them
with a `_UIDragInteractionClickPresentationDriver` (`-[UIDragInteraction _setInitiationDrivers:]`
cancels the long-press drivers). At about 410 ms, `-[_UIClickPresentationInteraction
_driverClickedDown]` calls `_attemptDragLiftAtLocation:useDefaultLiftAnimation:`, and the drag
driver's state machine then runs, all on one call stack:

1. `canBeginLiftAtLocation:` returns YES; `beginLiftAtLocation:…` sends event 0 (no delay).
2. The driver enters "preparing": `-[UIDragInteraction _prepareForLiftAtPoint:invocationType:completion:]`
   completes with YES and sends event 6.
3. `_queryDelegate:forItemsForBeginningSession:` asks the icon view for items:
   `-[SBIconView dragInteraction:itemsForBeginningSession:]` → `canBeginDrags` (YES) →
   `-[SBIconView dragItems]` → **`-[SBIconView canStartDrags]` returns NO**, so `dragItems` returns
   an empty array.
4. `_beginLiftForItems:session:animated:` gets no items and sends event 5 (cancel):
   `didTransitionToCancelState` → `-[UIDragInteraction dragDriverCancelLift:]` →
   `_endLiftWithoutDragging` → `-[SBIconView _dragInteraction:liftAnimationDidChangeDirection:]`
   with direction 1. This is the lift reversal SpringBoard's log shows at about 410 ms.

Dismissing the menu later (`-[UIContextMenuInteraction dismissMenu]` →
`beginDragIfPossibleWithTouch:`) runs the same sequence and is cancelled at the same step.
`-[SBHIconManager iconDragManager:canBeginDragForIconView:]` is never reached.

**Why `canStartDrags` is NO.** Disassembled, `-[SBIconView canStartDrags]` is
`icon != nil && [icon canParticipateInDrags] && ![self isPaused]`. On the Calendar icon the icon is
an `SBHCalendarApplicationIcon`, `canParticipateInDrags` is YES and `isPaused` is YES. Every icon
view on the page is paused, with one reason: `pauseReasonsDescriptions` is `(other)`, bit `0x20`.
That bit comes from SpringBoard itself: `-[SBHomeScreenController iconManager:configureIconView:forIcon:]`
is four instructions, `[iconView setPaused:YES forReason:0x20]`, and runs every time
`SBHIconManager` configures an icon view (`-[SBIconListView _addIconViewsForIcons:metrics:]`). A
breakpoint on `setPaused:forReason:` and `setPaused:` through page swipes, launching and leaving
Settings, and a lock and unlock showed no call that clears bit `0x20`: the calls with `NO` clear
`0x10` (content visibility), `0x8`, `0x2`, or all bits in `prepareForReuse`. An icon view that is
configured again (the one just dropped, for one) is paused again. Both 27.2 runtimes have the same
`configureIconView:forIcon:` and `canStartDrags`. Whether 26.5 pauses icon views or checks
`isPaused` in its drag path wasn't checked.

**The check.** Clearing the pause on the page's icon views from lldb
(`[iconView setPaused:NO]`, which clears every reason) and detaching, then running simee's
unchanged `drag_and_drop` with its defaults:

| Runtime | Icon views paused | Result |
| --- | --- | --- |
| 27.2 (24B8117), iPhone 17 | yes (as booted) | not moved (every run above) |
| 27.2 (24B8117), iPhone 17 | no | **moved**: Calendar to Settings' slot, the page in edit mode; then Photos to the end of the row |
| 27.2 (24B8117), iPhone 17 | yes again (`setPaused:YES`) | Photos not moved |
| 27.2 (24B91016s), iPhone Duo | yes (as booted) | not moved |
| 27.2 (24B91016s), iPhone Duo | no | **moved**: Calendar dropped on Settings and made a folder |

**What this means for simee.** The gate is SpringBoard state, not the touch: no touch property,
force, radius, digitizer or timing reaches `canStartDrags`. What clears bit `0x20` on hardware, if
anything, isn't known; nothing a simulator session did here cleared it. simee could only satisfy
the gate by changing SpringBoard's state from inside SpringBoard (for example from code it already
injects into a boot-injected device's processes), which is a design decision, not a gesture
change. XCUITest gets the same result for the same reason.

## Reproduce

```sh
export DEVELOPER_DIR=/Applications/Xcode-27.2.0.app/Contents/Developer   # and `brew install xcodegen`
UDID=$(xcrun simctl create iconlift "iPhone 17" com.apple.CoreSimulator.SimRuntime.iOS-27-2)
xcrun simctl bootstatus "$UDID" -b

# XCUITest drags the first app icon on the page (ICONLIFT_ICON=<label> picks one); the hold in s
docs/research/icon-lift/run.sh /tmp/iconlift "$UDID" drag 2.0
ICONLIFT_EDIT=1 docs/research/icon-lift/run.sh /tmp/iconlift "$UDID" drag 0.3     # in edit mode
ICONLIFT_VELOCITY=100 ICONLIFT_RELEASE=0.5 docs/research/icon-lift/run.sh /tmp/iconlift "$UDID" drag 1.0
# the same drag on the probe; prints where its touches.log was copied
docs/research/icon-lift/run.sh /tmp/iconlift "$UDID" probe 1.0

# simee: the probe (launch it first), then an icon (the first slot on an iPhone 17's first page)
simee launch "$UDID" dev.simee.research.iconlift
simee drag-path "$UDID" 362 787 905 1180 --hold-ms 1000 --segment-ms 433
simee drag-and-drop "$UDID" 186 1002 905 1180

# what SpringBoard, backboardd and testmanagerd say, in another terminal during a run
xcrun simctl spawn "$UDID" log stream --level debug --style compact --predicate \
  '(process == "SpringBoard" AND (category CONTAINS[c] "drag" OR category CONTAINS[c] "icon"
    OR message CONTAINS[c] "drag" OR message CONTAINS[c] "context menu"))
   OR process == "testmanagerd" OR (process == "backboardd" AND message CONTAINS[c] "touch")'
```

The test runner's `ICONLIFT` lines give the icon, its frame, the page's layout before and after,
and the gesture's time. `testDragHomeScreenIcon` passes when the page's icons change order.

The 27.2 gate, on a throwaway device (`SB` is the device's SpringBoard: the `SpringBoard` child of
the `launchd_sim` whose arguments name the device's UDID):

```sh
LV='[[[(id)[NSClassFromString(@"SBIconController") sharedInstance] iconManager] rootFolderController] currentIconListView]'
xcrun lldb -p "$SB" -b \
  -o "expression -l objc -O -- [[$LV subviews] valueForKey:@\"pauseReasonsDescriptions\"]" \
  -o "expression -l objc -O -- [[$LV subviews] valueForKey:@\"canStartDrags\"]" \
  -o 'disassemble -n "-[SBHomeScreenController iconManager:configureIconView:forIcon:]"' \
  -o "expression -l objc -- (void)[[$LV subviews] makeObjectsPerformSelector:@selector(setPaused:) withObject:nil]" \
  -o detach
simee drag-and-drop "$UDID" 186 1002 905 1180    # now moves the icon on 27.2
```
