# Reading the accessibility tree from the host (#671)

Decision (2026-12-04): no agent in the device or the app on either platform.

| Platform | Source | Cost per call | Notes |
| --- | --- | --- | --- |
| iOS 27.2 simulator | `AXPTranslator` (AccessibilityPlatformTranslation) driven through `-[SimDevice sendAccessibilityRequestAsync:completionQueue:completionHandler:]` by a bridge-token delegate | first call in a process 3.3 s (framework and service load), then 8-10 ms for a 9-node tree | `sim-coresim`'s `ax.rs`; frames are points, scaled to screen pixels |
| Android API 36 `google_apis` AVD (4 vCPU) | `uiautomator dump --compressed` over `adb exec-out` | 1.93-2.06 s, five calls, 12-node tree, an animation running (none failed) | the time is the JVM start, not the tree size |

Numbers are smoke numbers from one host (the research comment on #671, simee 4279b39a, 2026-12-04),
not a benchmark-protocol run; they are not in `docs/benchmarks.md`.

## Why uiautomator first

About 2 s per call is too slow for the inspector's pick mode and for per-step agent use, and the dump
lacks the heading flag, state description, pane title and accessibility focus. It is enough for one-shot
`a11y_tree` and for the audit (#672). The follow-up decision stands: a small accessibility service that
simee installs and talks to over adb is the real fix for speed and for those fields. Until then the
fields are null and `docs/api.md` says so.

## TalkBack

A running TalkBack stays enabled across a dump, but its focus ring resets to the first element. This
matters for screen-reader navigation (#673).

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
