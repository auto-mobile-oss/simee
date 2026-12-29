# One iOS app as a plain macOS process

Can a simulator-built iOS app run on the simulator runtime's own libraries with no simulator booted, and
what does that save? The iOS counterpart of [host-art.md](host-art.md). Trial on 2026-12-28, macOS 27.3,
Xcode 27.2, iOS 27.2 runtime (24B8117), iPhone 17 Pro geometry; repeated on iOS 26.5 (23F77). Sources: [ios-host-app/](ios-host-app/).

- **[verified]**: run here. **[inferred]**: reasoned, not run.
- Every time and size below was measured on a busy Mac (1-minute load 12 to 261), so none of them is publishable.

## Answer

Yes, for one small SwiftUI app **[verified, iOS 27.2]**. The real `UIApplicationMain`, UIKit and SwiftUI
run in one process, with no device record, no CoreSimulator service and no bootstrap port. The app draws
its screen; a HID touch presses its button and focuses its text field; the state and layout update. None of
the simulator's processes is started: one inserted library (`fakes.m`, about 350 lines, and the test driver) answers for
`backboardd` and SpringBoard. No Apple file and no security setting is changed.

Two follow-up trials the same day also worked: pictures drawn by Core Animation's own renderer match a
simulator's screenshots, and simee's Playground app runs unmodified with a full accessibility tree
([Trial 1](#trial-1-pictures), [Trial 2](#trial-2-playground)). Neither needed a daemon of iOS. A third ran the same sources on
iOS 26.5 with small changes and the same result ([Trial 3](#trial-3-ios-265)).

What it saves is memory, processes and the boot. Launching the app is not faster than launching it in a
simulator that is already booted.

## Steps

1. **A plain binary.** `DYLD_ROOT_PATH=<RuntimeRoot> ./hello` runs. Without it dyld stops: "DYLD_ROOT_PATH
   not set for simulator program". `simctl spawn -s <udid>` also works on a device that was never booted, but
   needs a device record and CoreSimulator, and its help calls `-s` deprecated. It adds only an environment and
   a null bootstrap port, which `launch.c` copies.
2. **Views with no app.** `UILabel` and a SwiftUI `ImageRenderer` card draw correct PNGs. Foundation stops in
   `libsystem_featureflags` unless `SIMULATOR_SHARED_RESOURCES_DIRECTORY` (or another of the variables added
   with it) is set.
3. **A whole app.** `App.swift` is an ordinary SwiftUI `App` with a button and a text field.

The null bootstrap port is deliberate: with the Mac's own port, the app could reach the Mac's daemons.

## Services

What had to be imitated, each found by a crash or a stall without it (`fakes.m`):

| Stands for | Without it | Answer |
| --- | --- | --- |
| `com.apple.backboard.display.services` | `BKSDisplayServicesStart` traps | returns YES |
| `com.apple.CARenderServer`: displays | 5 s wait in `query_displays` | a hand-made `FBSDisplayConfiguration` with the runtime's default screen edges |
| `com.apple.CARenderServer`: window context | "Failed to create remote render context" | `+[CAContext localContextWithOptions:]` |
| `com.apple.CARenderServer`: display ticks | a pushed screen spins forever | a stand-in `CADisplay`; `CADisplayLink` on a 60 Hz timer |
| `com.apple.frontboard.workspace` (SpringBoard) | no scene, so no window | an `FBSScene` with an updater of ours |
| `backboardd` event routing | `BKSHIDEventDeliveryManager` traps | all `BKS*` singletons stubbed; two were called (`BKSHIDEventDeliveryManager`, `BKSHIDEventObserver`) |
| Dictation (`assistantd`) | an endless notification loop once a field has focus | the notification is dropped |

Looked up, not answered, and the app carried on: `com.apple.runningboard`, `com.apple.iohideventsystem`,
`com.apple.backboard.hid.services`, `com.apple.uiintelligencesupport.agent`, `com.apple.fontservicesd`,
`com.apple.containermanagerd.system`, `com.apple.SystemConfiguration.NetworkInformation_sim`. The log
(`services.c`) sees named XPC connections and bootstrap lookups only, so it can miss others.

UIKit's own `_compellApplicationLaunchToCompleteUnconditionally` must run before the scene is connected. It
installs the event queue; without it HID events are queued and never delivered. A `UITouch` passed to
`sendEvent:` does not press a SwiftUI button, in a real simulator either (control run); `_enqueueHIDEvent:` does.

## Numbers

**Not publishable**: the Mac was busy (1-minute load 25 to 30). Five rounds by turns with `measure.sh`, the
same app binary, against a slim simulator already booted (simee 0.5.1). Medians, with ranges:

| Measure | Host process | Slim simulator, booted |
| --- | --- | --- |
| Process start to first committed frame | 503 ms (408-754) | 401 ms (388-532) |
| Launch command to first frame | 802 ms (604-1069) | 832 ms (746-1050) |
| Footprint, app | 27 MB | 16 MB |
| Footprint, everything needed | 27 MB | 743 MB (742-743) |
| Processes | 1 | 101 |

- Eight host apps at once: 213 MB in total (`footprint`, shared pages once), first frames in 1.3 to 1.7 s
  (one run).
- Boots of that slim device, one each: 20.1 s for the first, then 2.4 s and 11.8 s under different load.
- The host frame is committed to a local context and never composited, so its time leaves out work the
  simulator's render server does.
- `docs/benchmarks.md` has 1158 MB and 148 processes for a slim device. This one was measured differently
  (another device type, simee version and settling time), so compare within the table only.

## Trial 1: pictures

**Works [verified].** `CARenderer` draws the app's windows into a Metal texture, with materials, blur, Liquid
Glass and the app's own Metal views. One picture per screen of `Gallery.swift`, against a slim iOS 27.2
simulator's screenshot of the same screen. Differences are 0 to 255; the status bar and home bar are left out,
since SpringBoard draws them:

| Screen | `CARenderer`: mean, max | The app's own `layer.render`: mean, max |
| --- | --- | --- |
| Text and controls | 0.00, 8 | 0.03, 118 |
| Blur, filters, 3D, shadow, mask | 0.09, 4 | 7.82, 237 |
| Materials | 0.84, 3 | 34.31 (materials missing) |
| Liquid Glass | 0.78, 61 (over 8 on 0.04% of pixels) | a black picture |
| Metal view (`MTKView`) | 0.00, 0 | not compared |

The runtime's Metal is a client of a Mac service, so three more things had to be answered. All of it is private
API, reached without registering anything with launchd:

- **GPU**: `launch --metal` serves `com.apple.metal.simulator` with macOS's `MTLSimImplementation.framework`, as
  CoreSimulator does, and hands the app the port at spawn.
- **Shader compiler**: the runtime's own `MTLCompilerService`, run as one more plain process.
- **Shared surfaces**: macOS's `IOSurfaceRemoteServer`, in the launcher.

A sixth screen (`drawn`: `drawRect:`, `UILabel`, `UITextView`, `UITextField`) matches with a difference of 0.

**Fixed: upside-down text [verified].** `CARenderer` draws from the bottom up, so the driver turns the windows over for the
drawing. That starts a layout pass, and TextKit redraws the text of a `UITextView` or `UITextField` in it, the wrong way
up. No layer lays itself out while the windows are turned now.

## Trial 2: Playground

**Works [verified].** The app is simee's Playground, unmodified: an existing build (SDK 27.2). That it matches this commit
exactly is **[inferred]** from its strings. The walk opens 26 screens, each in a fresh process, by tapping and scrolling;
the same driver did the same walk in a slim simulator. These are the results after the fixes below, one walk on each side:

- **It runs**: all 26 screens open; the share sheet's says that it is not available.
- **Accessibility tree**: 23 screens have the same elements as in the simulator: labels, values, identifiers, traits and
  frames, within 2 points. The other three are the share sheet, StoreKit's error row, and a rotating icon caught at another
  angle. A tree took 2 to 11 ms and no daemon: three switches that `libAccessibility` reads are answered with 1. Compared with
  the same reader in the simulator, not with XCUITest or `simee a11y tree`.
- **Pictures**: the same 23 match the simulator's screenshot, tab bar included (mean at most 0.01, max 8 of 255).
- **Also works**: alerts, sheets, menus, switches, back, tab changes, inserted text, and real networking: the
  app's `network` contract scenario (URLSession, WebSocket, `NWConnection` over loopback) completed.
- **Cost**: app 54 to 71 MB; launcher 4.5 MB; shader compiler 3.4 MB. A picture took 61 to 181 ms, PNG
  included (median 76).

Two things had to be found, neither a daemon:

- **Time.** UIKit schedules its updates against a display, so without one every pushed screen spun forever. `fakes.m` gives
  it a 60 Hz stand-in display and passes on the ticks UIKit defers.
- **The screen's edges.** The tab bar sat 13 points too high: it reads how far it may sink into the home bar's space (21 of
  the 34 points) from the screen's `UISDisplayContext`, not from the scene. The runtime's own defaults for the device model
  (`UISApplicationSupportDisplayEdgeInfo`) now go in there.

**Open [verified]:** a pushed screen was sometimes still moving 2 s after the tap (3 of 7 runs of one screen). It always
finished, within the 6 s then given. The cause is not known; the walk waits longer for that screen.

### Not available here

What needs another process ends with a plain answer and a log line, `not available here: ...`, instead of a crash or a
hang (`unavailable.m`). All were run **[verified]** except where noted:

| Feature | Before | Now | Needs **[inferred]** |
| --- | --- | --- | --- |
| Share sheet | crash in `FBProcessManager` | an alert, "Not available here"; the app is told it was cancelled | a scene drawn by another process |
| Document picker | an empty sheet | the same alert | the same |
| Photo picker, Safari view | not tried | the same alert | the same |
| Document browser, image picker, contacts, mail, messages, App Store page | not tried | the same alert, **not run** | the same |
| Web view | a load never ended (a 30 s timeout) | the load fails at once (`WebKitErrorDomain` 102); the view says so | WebKit's processes |
| On-screen keyboard | none | none, with a log line; `insertText:` types | the keyboard's process |
| Notifications | `NSCocoaErrorDomain` 4099 | `UNErrorDomain` 1, not allowed | `usernotificationsd` |
| Biometrics | error 4099 | `LAError.biometryNotAvailable` | `coreauthd` |
| StoreKit | `SKInternalErrorDomain` 16 | the same error, with a log line | `storekitd` |

The log also names the keychain, photo library, location, push, contacts and calendars when an app looks their services up;
no app here did.

## Trial 3: iOS 26.5

**Works, with small changes [verified].** The same Playground binary and the same walk, against a simulator on 26.5:

| | iOS 27.2 | iOS 26.5 |
| --- | --- | --- |
| Screens that open | 26 of 26 | 26 of 26 |
| Same accessibility elements, within 2 points | 23 | 23 |
| Same picture, whole screen | 23 | 23 (mean at most 0.06, max 12) |
| App footprint | 54 to 71 MB | 55 to 72 MB |
| A picture, median (range) | 76 ms (61-181) | 76 ms (57-237) |

The three that differ are the same on both: the share sheet, StoreKit's error row and the rotating icon. On 26.5 one screen
(Device Events) was still sliding in at the first try and matched when both sides were run again with 6 s more: the open
question above, on both versions.

What the older runtime took **[verified]**. `uses.txt` lists the 59 private names the sources depend on, and `uses.m` looks each
one up. 56 are the same on both, types included; three initializers have one argument fewer on 26.5.

| Part | On 26.5 |
| --- | --- |
| Display server, scene, screen edges, window context, event routing, display ticks, dictation, touches, GPU, shared surfaces, share sheet, web view, notifications, biometrics | as it is |
| Display configuration | another selector: `FBSDisplayIdentity` and `FBSDisplayConfiguration` without `alwaysConnected:` and `pixelDensity:` |
| List of displays | an addition: with accessibility on, `FBSDisplayMonitor` stops the app if `+[CADisplay displays]` is empty, so it names the stand-in display, and a configuration made from that is ours (selector differs by one argument) |
| Shader compiler | a correction: 26.5's crashes when two compiles share a process. launchd starts one per connection; ours now does one compile at a time |
| Keyboard | an addition: UIKit takes the focus away when the keyboard's service fails, so that notice is dropped |
| Shared library cache | another path: CoreSimulator makes it on the Mac (3.0 GB), the 27.2 runtime contains it. Without it the app ran at 236 to 241 MB |

The host walk and the gallery ran again on 27.2 with the changed sources: the same results. In one run of four a title there
lacked its static text trait.

Nothing was rewritten. The list of names could show only the first of these five changes: the others took running the app.

Pictures of `Gallery.swift` match as in Trial 1, except Liquid Glass: mean 1.48, and 3.2% of pixels differ by more than 8 (0.04%
on 27.2). Glass buttons come out slightly lighter than in the simulator. The cause is not known.

## Not known

- Animations frame by frame, rotation, a second scene, video, maps, keychain, photos, location, app groups and
  extensions.
- Why a push is sometimes slow (above).
- Whether an XCUITest or CtrlProxy can drive the app. The trials used their own driver inside the process.
- Whether each fake is needed: they were added one at a time and never removed one at a time.
- iOS versions other than 27.2 and 26.5, and apps that are not ours. Every fake names private API, so each yearly release
  can break it.
- Whether a compile at a time slows an app that has many shaders.

## Recommendation

**Go on**, as a test tier beside the simulator and not a replacement: many small UI and screenshot tests per Mac, as
`host_test` is for Android. The stop condition (many real daemons) was not met: the only extra process is the
shader compiler. In this order:

1. Done: the walk on iOS 26.5. The fakes needed small additions, not a rewrite.
2. Next, `host_app` for iOS ([design/host-app-ios.md](../design/host-app-ios.md)). Run `uses` against each new runtime first: it names
   the interfaces that moved, though not the changes in behavior.

Tests that need the share sheet, a picker, web views, the keyboard, notifications or StoreKit stay on a
simulator.

## Reproduce

```bash
cd docs/research/ios-host-app && . ./env.sh
bash b.sh                                                   # builds through waaagh
"$O/launch" "$R" "$H" "$O/view" "$O"                        # step 2: uikit.png, swiftui.png in $O
CHILD_TOUCH_ENQUEUE=1 CHILD_TAP=201,453 CHILD_FIELD=201,469 bash run.sh   # step 3: app-*.png in $O
bash measure.sh <your booted device> 5                      # step 4, with HostApp.app installed on it
APP=$O/Gallery.app METAL=1 CHILD_SCREEN=glass CHILD_SCRIPT='wait 2;pic glass;quit' bash run.sh   # trial 1
bash pg-walk.sh <Playground.app> < pg-screens.txt           # trial 2, then the same in a simulator you made:
bash pg-simwalk.sh <udid> <Playground.app> < pg-screens.txt
python3 -I trees.py "$O/w" "$O/ws" demos forms              # trees
python3 compare.py "$O/w/forms-ca.png" "$O/ws/forms.png"    # pictures
"$O/launch" "$R" "$H" "$O/uses" < uses.txt                 # trial 3: which private names this runtime has
export RUNTIME='iOS 26.5'                                   # then the same commands, in a fresh shell
```
