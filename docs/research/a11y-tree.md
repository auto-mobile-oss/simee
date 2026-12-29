# Reading the accessibility tree from the host (#671)

Decision (2026-12-04): no agent in the device or the app on either platform.

| Platform | Source | Cost per call | Notes |
| --- | --- | --- | --- |
| iOS 27.2 simulator | `AXPTranslator` (AccessibilityPlatformTranslation) driven through `-[SimDevice sendAccessibilityRequestAsync:completionQueue:completionHandler:]` by a bridge-token delegate | first call in a process 3.3 s (framework and service load), then 8-10 ms for a 9-node tree | `sim-coresim`'s `ax.rs`; frames are points, scaled to screen pixels |
| Android API 36 `google_apis` AVD (4 vCPU) | `uiautomator dump --compressed` over `adb exec-out` | 1.93-2.06 s, five calls, 12-node tree, an animation running (none failed) | the time isn't the tree's size: `uiautomator` printing only its usage took 0.93 s of a 1.94 s dump (medians of 6, 2026-12-29, same image, 4 vCPU, Mac in use), so about half is its start and half is the wait for a still screen and the read |

Numbers are smoke numbers from one host (the research comment on #671, simee 4279b39a, 2026-12-04),
not a benchmark-protocol run; they are not in `docs/benchmarks.md`.

## Why uiautomator first

About 2 s per call is too slow for the inspector's pick mode and for per-step agent use, and the dump
lacks the heading flag, state description, pane title and accessibility focus. It is enough for one-shot
`a11y_tree` and for the audit (#672). The follow-up decision stands: a small accessibility service that
simee installs and talks to over adb is the real fix for speed and for those fields. Until then the
fields are null and `docs/api.md` says so.

Decision (2026-12-29, the owner, #5160): `a11y_tree`, `a11y_element` and `a11y_audit` on Android read
through observe's UiAutomation server by default (`native/SimeeUi.java`, #2104), started for the call and
stopped after it when none runs: a program in `/data/local/tmp`, no APK and no accessibility service. The
dump stays as `backend: stock`, and `auto` falls back to it when the server can't be started or read. The
two trees differ in their windows, node ids and audit findings, so baselines recorded from a dump may need
recording again.

## TalkBack

A running TalkBack stays enabled across a dump, but its focus ring resets to the first element. This
matters for screen-reader navigation (#673).

### VoiceOver's focus (#673)

Found in the iOS 26.5 simulator's frameworks by disassembly: `-[AXElement assistiveTechFocused]` reads
accessibility attribute **2018** of an element, which UIKit answers from `accessibilityElementIsFocused`, and VoiceOver sets the
same attribute when it moves. So the in-device helper asks each element of its last read for 2018 until one says yes
(`{"op":"reader_focus"}`), then that one for its hint (attribute **2002**, `accessibilityHint`). It asks
for at most 5 s, and a process that answers `kAXErrorCannotComplete` is asked nothing more. An element that answers with an AX
error, or wasn't asked, counts as not answered; when no element says yes and one of the app in front didn't answer,
`screen_reader_nav` says the focus can't be read. Seen on iPhone 17 simulators (iOS 26.5 and 27.2, 2026-12-29): the element that
says yes is the one VoiceOver's box is on in a screenshot.

### Whether VoiceOver takes a simulator's touches (#673)

VoiceOver takes touches with an HID event filter, which `-[AXEventTapManager _installHIDFilter:skipDeviceMatching:filterEvents:]`
(AccessibilityUtilities, iOS 26.5) installs for services matched by usage. Of the digitizers a simulator's touch screen is page 13,
usage 4, and that pair is in the list only when `-[AXSettings automationTrueTouch]` is on. Without it VoiceOver on iOS 26.5 is on and
draws its box, but every touch goes to the app: a swipe scrolls or types, and `next` never moves. With `AutomationTrueTouch` true in
`com.apple.Accessibility` before VoiceOver starts, its swipes, four-finger tap and double tap work on 26.5. On 27.2 they work either
way. `accessibility {voiceover: true}` writes it.

VoiceOver's double tap asks the element to activate, and when the app says no (`accessibilityActivate` false, a plain UIKit button
or switch) it presses at a point. For touches from a simulator that point is where the finger was, not the element's: a double tap in
the middle of the screen pressed nothing, one on the element pressed it, on both runtimes.

## What was not verified in this change

The iOS reader was written against the probe's description and type-checked and linted for
`aarch64-apple-darwin` from a Linux host; it has not run against a simulator. Settle that with the issue's
device check (Settings and a test app's form on both platforms) before relying on it. Hit-testing uses the
tree (`sim_core::a11y::hit`), not `objectAtPoint:displayId:bridgeDelegateToken:`. The uiautomator fixtures
in `crates/sim-core/testdata/` are written to the dump's format, and the iOS fixture is rebuilt from the
probe's printed output, not recorded files.

## In-device helper spikes (#2117)

Feasibility checks for the in-device accessibility helper (#2118-#2120), run 2026-12-06 on two
throwaway iPhone 17 simulators, iOS 26.5 (23F77) and iOS 27.2 (24B8117), Xcode 27.2, simee
c500b26f. The spike is `a11y-tree/axspike.m` (build and run lines in its header), started with
`xcrun simctl spawn`, which makes the same `-[SimDevice spawnWithPath:options:terminationHandler:error:]`
call as `Device::spawn`. Timings are only what was observed in the spike; none is a benchmark.

### S1, the one-call read: works, with two preconditions

- `XCTAccessibilityFramework` and `userTestingSnapshotForElement:options:error:` exist on both runtimes, in
  `<runtime root>/Developer/Library/PrivateFrameworks/XCTAutomationSupport.framework`. The app element
  comes from `_AXUIElementCreateAppElementWithPid` (AXRuntime); there is no `AXUIElementCreateApplication`.
- The instance must be `initForRemoteAccess`; `initForLocalAccess` refuses other processes (error 3).
- `options` must be XCTest's: `{attributes: [AX attribute numbers], maxArrayCount, maxChildren, maxDepth: INT_MAX,
  traverseFromParentsToChildren: 1}`. With `{}` it returns nil and no error; with nil, `kAXErrorIllegalArgument`.
  The spike gets the 22 numbers from XCTest's own `XCTElementSnapshotRequest` (its `request` mode prints them).
- The result is a dictionary: `UIAccessibilitySnapshotKeyElement` (the `AXUIElementRef`),
  `UIAccessibilitySnapshotKeyAttributes` (keyed by attribute number), `UIAccessibilitySnapshotKeyChildren`.
- Precondition 1: the target process must have its accessibility server loaded. On a fresh device every read
  fails with `kAXErrorServerNotFound` until `_AXSApplicationAccessibilitySetEnabled(1)` (or
  `_AXSSetAutomationEnabled(1)`, which sets both); for a few seconds after that, reads return -25218, then
  succeed. A process keeps its server after the switches go back off.
- Precondition 2: one call per process. The system-wide element (pid 0) returns nil, and
  `XC_kAXXCAttributeFocusedApplications` on it was empty, so the helper needs the frontmost pids from
  elsewhere (RunningBoard, or notification 1021 below).
- Results, both runtimes: SpringBoard 239-247 nodes; Settings 167 nodes (134 with automation off). A
  SpringBoard alert (notification and location prompts) is in SpringBoard's tree under `SBAlertItemWindow` /
  `_UIAlertControllerPhoneTVMacView` with its title and buttons. The keyboard is in the app's own tree
  (`UIRemoteKeyboardWindow`, 38 `UIAccessibilityElementKBKey`), no extra call. A Safari page is an
  `AXRemoteElement` leaf owned by the WebContent pid; one more call on that element returns the page (18
  nodes on example.com, its text included). A remote subtree holds a placeholder back to its host, so the
  helper must remember which remote elements it has read.
- Observed in the spike: a warm read took tens of milliseconds; the first read after an app launched took a
  few hundred.
- The `com.apple.runningboard.process-state` entitlement is not needed for the read: a build without it read
  SpringBoard on both runtimes. Keep it only if the helper asks RunningBoard for the frontmost apps.

### S2, notifications: works; the useful set is wider than 4002 and 1021

`AXObserverCreate(0, …)` plus `AXObserverAddNotification(observer, system-wide, n)` accepted every id in
1000-1200, 2000-2100, 3000-3100, 4000-4100 and 5000-5100 (605 registrations, none refused). Driving Safari
and Settings with simee (tap, type, scroll, home gesture and button, launch, a navigation tap), both runtimes
delivered:

| Id | Payload seen | Fires on |
| --- | --- | --- |
| 1000 | `{pid}` | screen changed (launch, navigation, alert) |
| 1001 | `{pid, data}` | layout changed (most UI changes) |
| 1005 | `AXValueChangeType…` | text value changed (each keystroke) |
| 1008 | `{data}` (announcement) | keyboard sounds, announcements |
| 1017 | none | focus moved to a text field, each keystroke |
| 1021 | `{pid, suspended-status, display-type}` | an app resumed or suspended (frontmost tracking) |
| 1025 | none | very often, including on an idle Settings screen (100+ in 6 s) |
| 1031 | `{visible}` | keyboard and visibility changes |
| 1072 | `{url, progress}` | web page load progress |
| 4002 | `{event}`: `TouchEventsCompleted`, `ButtonEventsCompleted`, `KeyEventComplete`, `ViewDidAppear`, `ViewDidDisappear` | input done; view controllers appearing |
| 5000 | `{bundleID, pid}` | app launched |

A static Safari page delivered nothing for 8 s on 27.2 and one 1021 on 26.5. The names are inferred from
payloads and timing, not from headers. Scrolling a web page gave only 1025 and 4002, so scrolling relies on
the 4002-then-read path. 1025 is too noisy to trigger reads on its own.

### S3, element identity: partial

An element's identity is its pid plus the remote `uid` (`[ID:n hash:0x…]`; the hash looks like an object
address). Two reads of an unchanged Settings screen shared 164 identities, and no identity ever named a
different node. But it is not a usable `key` by itself: after scrolling away and back, 5 of 21 labeled
SwiftUI rows came back with new identities (rebuilt nodes), and 3 identities appeared twice in one tree (the
same element reachable from two parents). Use a structural key (the path of role and index or identifier)
and keep the identity only as a hint for matching within one session.

### S4, automation mode: works; restoring it needs care

- `_AXSSetAutomationEnabled` and `_AXSAutomationEnabled` (libAccessibility) keep `AutomationEnabled` in the
  device's `com.apple.Accessibility` domain; `defaults read` shows it at once, the plist file later. Turning it
  on also turns `ApplicationAccessibilityEnabled` on; turning it off turns both off.
- It changes the tree: Settings went from 134 to 167 nodes on both runtimes; the extra nodes are plain
  containers (`UIView`, `_UICollectionViewListCellContentView`, `_UISystemBackgroundView`).
- Any process that created a pid-0 `AXObserver` resets both switches to off when it exits, whether it exits
  normally, by SIGINT or by SIGKILL, even when another process turned them on and even while a second
  observer process is still running. A process that only reads does not. So the helper's exit restores "off"
  for free, but it also turns automation off under any other client that wanted it on.
- Coexistence: with testmanagerd running and Maestro 1.41.0's XCTest driver used before and after, the helper's
  reads worked, and `maestro hierarchy` still returned the same tree after the helper's observer reset the
  switches. AutoMobile's XCUITest runner was not tried.
- Follow-up (#2120, iOS 27.2): the reset happens only while testmanagerd isn't running; once an XCUITest
  runner has started it (it stays running), an observer's exit, SIGKILL included, leaves the switches alone.
  A runner itself turns automation mode on for its session and both switches off when it ends. A process
  that only sets the switches leaves them when it exits, and setting them right after an observer's exit
  sticks. `docs/observe.md` "Automation mode (iOS)" has the rules simee follows.

### S5, a host-only push: doesn't (static check)

CoreSimulator's `com.apple.CoreSimulator.accessibility` connection is request and reply only
(`-[SimDevice sendAccessibilityRequestAsync:…]` over `xpc_connection_send_message_with_reply`); its event
handler drops incoming messages, and `SimDevice` has no notification API. Not run against a device.

## The helper or the translator for `a11y_tree` (#2746)

Decision (2026-12-10): `a11y_tree` and `a11y_element` on iOS read through observe's in-device helper
by default (`backend: native`); the host's `AXPTranslator` stays selectable as `backend: stock`, and
`auto` falls back to it when the helper fails. `observe`, `act` and `settle {ready: "ui"}` already read
through the helper; `wait_idle` reads neither (it counts the display's frames).

Measured on two throwaway iPhone 17 Pro simulators, iOS 26.5 (23F77) and iOS 27.2 (24B8117),
Xcode 27.2, simee 9781f29a, with `crates/sim-coresim/tests/ax_parity_e2e.rs` (its header has the
command): per screen, both trees read back to back and compared over the front app's windows; nodes
matched by role and label, bounds equal within 2 px. 3 runs on 26.5, 4 on 27.2; the helper's numbers are
the whole round trip, its build excluded (cached). Smoke numbers from one loaded host, not a
benchmark-protocol run ([benchmarks-pending.md](../benchmarks-pending.md)).

| Screen | iOS | Nodes, translator / helper | Translator's labeled nodes the helper has (same role and bounds) | Only the translator | Warm read, median of 30-40: translator / helper |
| --- | --- | --- | --- | --- | --- |
| SpringBoard (Home) | 26.5 | 14 / 265-269 | 13 of 13 | none | 54 / 68 ms |
| SpringBoard (Home) | 27.2 | 14 / 339-343 | 13 of 13 | none | 60 / 93 ms |
| Settings | 26.5 | 15-16 / 133 | 13 of 14 | the application node's label | 55 / 57 ms |
| Settings | 27.2 | 17 / 133 | 13 of 15 | the application node's label; `Screen Time`, a row below the screen's bottom edge (y 2650 of 2622) | 154 / 63 ms |
| Safari (start page) | 26.5 | 19 / 112 | 13 of 18; 4 more as `list_item`, not `button` | the application node's label | 64 / 48 ms |
| Safari (start page) | 27.2 | 20-22 / 124-132 | 14-16 of 17-19; 4 more as `list_item` | the application node's label | 94 / 56 ms |
| SwiftUI sample (`swiftui-updates/`) | 26.5 | 35 / 95 | 33 of 34 (32-33 same bounds: one rotating image) | the application node's label | 125 / 50 ms |
| SwiftUI sample | 27.2 | 35 / 95 | 33 of 34 (32 same bounds: the rotating image) | the application node's label | 151 / 52 ms |

First call in a new process: the translator took 3.3 s (26.5) and 1.0 s (27.2) the first time on the
host after a boot, then 74-139 ms in later processes; the helper's start and first read took 0.30-0.50 s
(26.5) and 0.55-0.94 s (27.2) every time.

What the table says:

- Labels and bounds: the helper is a superset of the translator on every screen. It also lists the
  containers, scroll bars, the home screen's widgets and Settings' account row's parts, which the
  translator folds away (`only_axserver` in the test's JSON: 1-19 labels per screen).
- The translator's two extras are its application node's label (the app's name; the helper's tree has
  `native.bundle_id` on that node instead) and one Settings row drawn below the screen on 27.2.
- Roles: the helper calls Safari's favorites `list_item` (their cell trait), the translator `button`.
- Latency: the helper is faster on every app screen warm, slower on the home screen (it reads
  SpringBoard's every window and the widgets), and its first call costs a helper start where the
  translator's costs a framework load. The doc string's old "about 10 ms warm" for the translator was
  not reproduced: 54-154 ms.

Shaping the helper's answer like the translator's (`sim_core::foreground::ios_front_tree`): the front
app's windows (its keyboard and alerts too) and SpringBoard's alerts over it, under one application node
the size of the screen; UIKit's empty layout views and windows (an empty full-screen group over
Settings' list, SpringBoard's recording-indicator window) are dropped, and `a11y_element` passes the
pixel through a bare container (no label, value or action) with nothing under it, so a row under
Safari's screen-sized `CapsuleViewController` or Settings' floating bar container is the hit, as it is
with the translator.
