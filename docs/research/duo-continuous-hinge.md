# iPhone Duo: a continuous hinge angle (spike, #887)

Can simee move an iPhone Duo's hinge continuously, so SpringBoard's posture and its continuous
fold follow a slider? Measured on 2026-11-30 on a new `iPhone Duo` (`iPhone19,4`) on the
`iOS-27-2-iPhone19-4` runtime (24B91016s), with Xcode 27.2, on the simee Mac.

**Answer: yes, but not through an Indigo hinge-angle event.** The simulator's HID channel drops a
hinge-angle event. The Duo runtime has its own route: `locationd` runs a device-state relay, the
one Xcode 27.2's hinge slider feeds. A vendor-defined HID event carrying an angle makes the relay
move its virtual hinge there over 0.3 s, posting hinge-angle events every 10 ms. SpringBoard's
device pose follows them frame by frame, through its `.continuousLive` fold with
`ContinuousFoldSnapshotOverlay`. simee can be that event's source: a small in-device program owns
a virtual HID service and posts one event per angle. sim-coresim has a working prototype
(`HingeRelay`), checked on the live device.

## The Indigo path: no

- **No builder.** Xcode 27.2's SimulatorKit builds Indigo messages for the keyboard, mouse,
  pressure, scroll, the Digital Crown and dial, buttons, game controllers, watch gestures, the
  trackpad and device motion (`IndigoHIDMessageForDeviceMotionLiteEvent`). None is for a hinge.
  The `IndigoHIDMessage` union (its type encoding) has no hinge member either. visionOS's Paloma
  events (`XROS.simdeviceui`) are the only plugin-built messages, and Xcode 27.2 has no Duo or
  foldable `.simdeviceui`.
- **The guest drops it.** `_IOHIDEventFromIndigoHIDData` in CoreSimulator's iphoneos
  `SimulatorHID.framework` (the bundle that `SimulatorClient`'s `IndigoHIDSystemSpawnLoopback`
  loads into backboardd) handles event types 1, 2, 4–7, 9, 11, 17, 23, 0x20, 0x23 and 0x7a41
  (its jump table and compare chain). Every other type returns no event. It doesn't import
  `IOHIDEventCreateHingeAngleEvent`, and none of its virtual services (buttons, keyboard,
  digitizers, mouse, trackpad, CarPlay, proximity, dial, Paloma) is a hinge.
  `kIOHIDEventTypeHingeAngle` is 44 (0x2c): the runtime's `IOHIDEventCreateHingeAngleEvent`
  calls `IOHIDEventCreate(…, 0x2c, …)` and stores angle, mechanical angle and velocity (doubles at
  0x10, 0x18, 0x20) and a state byte (0x28).
- **Live:** an Indigo message of type 0x2c (120°), sent through `SimDeviceLegacyHIDClient` the
  way `Hid` sends events, completed without error and changed nothing. Neither SpringBoard's
  `DevicePose` nor `locationd` logged anything.
- **Other direct routes, live:** a hinge-angle event from an admin client
  (`IOHIDEventSystemClientDispatchEvent`) changed nothing. So did a 0→150° sweep of hinge-angle
  events at 60 Hz from simee's own virtual service with the relay's usage (0xff0c/0x22).
  backboardd added the service, but the angle reader only follows locationd's own.

## Who reads the hinge

`locationd`'s `CLAngleNotifier::onIoHidEvent` is the IOHIDEventSystem client for hinge-angle
events (it asserts `IOHIDEventGetType(event) == kIOHIDEventTypeHingeAngle`). It takes them from a
physical sensor or a virtual service (`onIoHidEventBounce`, `onIoHidEventBounceVirtual`).
CoreMotion's `CMAngleManager` carries them to SpringBoardFoundation's `SBFDevicePoseProvider`
(`_handleAngle:`), which drives the display content mode and the continuous fold.

On the Duo runtime, locationd starts a `CMDeviceStateRelayManager` at boot. It logs "Relay service
started" and opens two virtual services through `CLHIDVirtualService`: `DeviceState`
(0xff0c/0x21) and `Crane` (0xff0c/0x22, its hinge). Its `CLAVPMonitor` subscribes to
vendor-defined events on usage page **0xff61**, usage **0x5b**. `handleAVPEvent:fromService:`
checks the page and usage and takes the event's data (1–256 bytes, "Relay payload too large"
above). It runs `IOCFUnserializeWithSize` on the data and expects a dictionary with `source` and
`type`:

| source | type | value | what it does |
|---|---|---|---|
| `hinge-slider-control` | `range` | integer degrees | interpolates the Crane hinge to it |
| `orientation-picker-control` | `enum` | an orientation name | sets the reported orientation |

A keyboard-type event sets standby. Xcode 27.2's DeviceKit plugin
`CoreDevicePopDeviceKitExtension` uses the same `hinge-slider-control` name, with a
`HingeController`, a send loop (`sendFrameInterval`, `sendSmoothTime`) and a "hinge-slider-control"
UI element. It imports CoreDevice's vendor-defined HID `send(usagePage:version:data:)`, which a device's
`dtuhidd` ("posts them to the IOHIDEventSystem using the relevant IOHIDVirtualServices"; CoreSimulator
ships it for the iphoneos platform) serves as `com.apple.coredevice.feature.remote.hid.vendordefined`.

The payload is what `IOCFSerialize` writes, its NUL included (154 bytes for 120°):
`<dict><key>type</key><string>range</string><key>value</key><integer size="64">0x78</integer><key>source</key><string>hinge-slider-control</string></dict>`.
Checked live:

- `<integer>` with or without `size` works. `<real>` is refused ("IOCFUnserialize: syntax error"),
  so angles are whole degrees, and the 0.3 s interpolation smooths the steps.
- The relay doesn't clamp: 500 and −20 were interpolated toward as given. SpringBoard saw up to
  170.5°, then 0°. simee clamps to the Duo's 0–180°.
- Each value starts "[Interpolation] Starting interpolation to N with duration 0.300000s". Hinge
  reports follow every 10 ms (median interval 10.0 ms over 543 reports) until the target is
  reached.

## SpringBoard follows it

One event, 0→120°: SpringBoard logged "Likely to transition out of .closed: mechanical 4.01°,
velocity 400.0°/s", then 8.01°. It started `.cover:pri→aux .inner:off→pri | style .continuousLive`
at 8.1° and installed `ContinuousFoldSnapshotOverlay`. It passed 86.4° at fold progress 0.48 and
completed on the inner screen at 123.5°.

Slow sweeps (one event per frame of a linear sweep):

| sweep | events | relay reports | SpringBoard |
|---|---|---|---|
| 120→0°, 6 s, 30 Hz | 181 | 718 | `.continuousLive` from 123.2°, swap at 60.4°, fullyClosed at 0° |
| 0→120°, 6 s, 30 Hz | 181 | n/a | the inner screen fades in and its far half un-blurs frame by frame |
| prototype, 0→150→0°, 3 s each way, 30 Hz | 182 | n/a | swap at 85.2° opening and 75.3° closing; completed inner, then fullyClosed |

Recordings of the inner and outer screens (`simctl io recordVideo`) show the fold effect
progressing over consecutive frames throughout each sweep.

**Holding an angle.** SpringBoard settles a fold whose hinge stalls, as on the real device ("Marking
stuck transition as needing autocompletion"). The threshold falls as the hinge opens: 0.58 s at
30.8°, 0.52 s at 61.7°, 0.47 s at 92.6° and 0.19 s at 154.4°. A sweep from rest to 30°, 60° or
90° and held there was cancelled back to the outer screen. The angle is still reported ("DCMPose:
92.6° … closed"), and the swap point moves with where the hinge started (`closed: 0.00→0.64
Active` from 61.7°). So intermediate fold visuals exist while the hinge moves, not at rest; a held
mid angle is a posture with one screen in use. The mechanical angle SpringBoard reports sits a
little above the value sent: 30.8, 61.7, 92.6 and 154.4° for 30, 60, 90 and 150°.

**Rate.** The relay posts at 100 Hz whatever rate it is fed at, and each value restarts its 0.3 s
interpolation. Sweeps 0→150° over 4 s, then held:

| events per second | events | relay reports | mid-sweep stalls | result |
|---|---|---|---|---|
| 2 | 9 | 248 | 0 | completed inner at 154.4° |
| 4 | 17 | 416 | 0 | completed inner at 154.4° |
| 10 | 41 | 441 | 0 | completed inner at 154.4° |
| 30 | 121 | 485 | 0 | completed inner at 154.4° |
| 60 | 241 | 544 | 0 | completed inner at 154.4° |

The only stall in each run was the hold at the end. Below about 3.4 events per second, the gaps
between values outlast the interpolation, so the hinge moves in steps (37.5° each at 2 Hz).
`sim_core::hinge_relay::SEND_EVERY` is 1/30 s, and the desktop's `hinge::SEND_EVERY` (0.05 s)
also fits.

One oddity: at the end of the 120→0° sweep, SpringBoard went fullyClosed, briefly reopened to
9.3° and cancelled back to closed within 0.3 s. It didn't recur in the other closing sweeps.

## API shape

`fold {angle, continuous: true}` on an iPhone Duo of a verified runtime:

- The first call starts a hinge relay session for the device (`HingeRelay::start`). Each call
  writes one angle (`HingeRelay::set`) and returns at once with the whole degrees sent (clamped
  to 0–180) and the posture name. Callers send angles as a slider moves, every 1/30 s or so; the
  session closes after a few idle seconds, or on a `fold` without `continuous`.
- It doesn't take the display tool's 10 s testing lock and doesn't snap to postures. The desktop
  can treat a Duo as `hinge::Sync::Angles`, as it does simee's emulator, instead of `Postures`.
- Which screen is in use still comes from the screens' pixels (`display=main`). SpringBoard
  decides the swap point and settles a held mid angle.
- `fold` without `continuous` keeps today's display tool path: fixed postures with SpringBoard's
  hand-fold timing.
- A runtime other than iOS 27.2 is refused (`hinge_relay::refusal`): the payload is private.

## Prototype

- `sim_core::hinge_relay`: the usage page and usage, the payload (byte for byte the guest's
  `IOCFSerialize`), rounding and clamping, the hex line protocol, and the runtime gate, with tests.
- `sim_coresim::HingeRelay` (`crates/sim-coresim/src/hinge.rs`): checks the device is a Duo of a
  verified runtime, starts the in-device program, waits for `ready`, and writes one line per angle.
  Its ignored test sweeps a live Duo 0→150→0° and checks the clamps: it passed on this device.
  `Device::spawn_io` and `Device::exec_piped` give an in-device program a stdin pipe (the
  service's `stdin` spawn option). No new `unsafe`.
- `crates/sim-coresim/native/hingerelay.m` and `hingerelay.entitlements`: the program. It looks up
  every IOKit symbol with `dlsym` (a missing one prints `unavailable: <name>`). It makes a simple
  event system client and a virtual service with usage 0xff61/0x5b; IOKit reads its callbacks
  without a version field, and property queries come back through `copyProperty`. Then it posts
  one vendor-defined event per line until EOF, answering each with `ok` once it is dispatched. Its
  one entitlement (the HID admin client; event dispatch and protected services turned out
  unneeded, checked on a live Duo on 2026-11-30) goes in `__TEXT,__entitlements`, like the display tool's.
- **The first event needs an opened service.** An event dispatched right after the virtual
  service is made is dropped: from a fresh program, 0 of 10 first events reached the relay. The
  event system opens the service about 3 ms after it is made (`setProperty
  DeviceOpenedByEventSystem`); waiting for that before `ready` delivered 30 of 30 (with no settle,
  30 ms and 100 ms after it). The program waits for it, plus 30 ms of margin.

Wired in #1193: `fold {angle, continuous: true}` builds the program with
`sim_netshape::objc_tool` (cached by source hash) and keeps one relay per device on its input
worker, ended on `shutdown`, `erase` or `delete`; the desktop slider sends angles as it drags on a
Duo of a verified runtime (`hinge::profile_on`). A display tool fold (`opened`) right after relay
angles completed (opened, inner 2853x2007); whether its sweep starts from the relay's angle is
still unchecked.

## Reproduce

Build `hingerelay.m` for the simulator with its entitlements in `__TEXT,__entitlements`
(`xcrun -sdk iphonesimulator clang -arch arm64 -fobjc-arc -framework Foundation
-Wl,-sectcreate,__TEXT,__entitlements,crates/sim-coresim/native/hingerelay.entitlements`). Then,
against a booted Duo:

```bash
SIMEE_E2E_UDID=<duo> SIMEE_E2E_HINGE_RELAY=<built program> \
  cargo test -p simee-coresim --lib hinge -- --ignored
xcrun simctl spawn <duo> log show --last 1m --predicate \
  '(process == "locationd" AND eventMessage CONTAINS "interpolation") OR (process == "SpringBoard" AND category == "DevicePose")'
```

The screens are `LCD` (outer) and `LCD-1` (inner) for `simctl io screenshot|recordVideo --display`.
