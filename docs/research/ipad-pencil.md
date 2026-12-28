# An Apple Pencil with pressure, tilt and hover on an iPad simulator (#4124)

Can simee give an app on an iPad simulator a pencil's force, angle and hover? Measured on
2026-12-25 on an iPad simulator with iOS 27.2 and Xcode 27.2, with the probe app in
[`ipad-pencil/`](ipad-pencil/), which logs every touch and hover it receives.

**Answer: yes, on the stock simulator, with no change to it.** `backboardd` takes any HID service
with the digitizer page's stylus usage (0x0d/0x20) as the pencil's digitizer. A program inside the
simulator can own such a service and post its events. simee's is
`crates/sim-coresim/native/pencil.m`; `stylus` uses it when a call has `pressure`, `tilt`, `hover`
or `leave`.

## What an app receives

| Sent | Received |
|---|---|
| 120, 350 and 700 g | `force` 1.000, 2.917 and 5.833, `maximumPossibleForce` 5.833 |
| 1,400 g | 5.833: the most is 700 g, and `force` is grams over 120 |
| tilt 0.5 and 1.0 rad from upright | `altitudeAngle` 1.071 and 0.571 (π/2 less the tilt) |
| azimuth 1.0 rad | `azimuthAngle(in:)` 5.283 (2π − 1.0): the event's runs counterclockwise |
| twist 0.5 rad | `rollAngle` 0.500 (simee sends none) |
| in range, not touching, height 0.5 | `UIHoverGestureRecognizer` begins, `zOffset` 0.500, then changes, and ends when it goes out of range at that height |
| out of range at height 0 | nothing: the hover never ends for the app, and the next one goes on from it |
| hover, touch down, lift back to hover | one hover, a touch with `type` pencil, the hover again |
| touch, then out of range at height 0.5 | the touch, with a hover that begins as it lifts and then ends |
| the program ends with the tip down | the touch is cancelled |

## What it takes

- **The entitlement** `com.apple.private.hid.client.admin`, linked into `__TEXT,__entitlements`,
  which is where a simulator reads them; the iPhone Duo's hinge relay
  ([duo-continuous-hinge.md](duo-continuous-hinge.md)) needs the same one. A signature with the
  hardened runtime, as a release has, changes nothing.
- **Usage 0x20.** With the touch screen's 0x04, `backboardd` logs "already have a main display
  digitizer". Apps then get the touches as a pencil's with their angles, but `force` and
  `maximumPossibleForce` stay 0: only a stylus service gets the 700 g maximum. With usage 0x02 and
  event masks that were wrong at the time, nothing arrived; it wasn't tried again.
- **`displayUUID`** of the touch screen's own service, `Built-In` and `DisplayIntegrated`.
- **`MaxHoverHeight`**, which `backboardd` asks the service for: what a height of 1 is.
- **An event of two levels**: a hand (`IOHIDEventCreateDigitizerEvent`, transducer 3) holding one
  stylus event with polar orientation. The constructor leaves the stylus's touch flag 0 whatever it
  is given, so it is set on the event.
- **The right event mask**: 1 range, 2 touch, 4 position, only for what changed. A mask with 0x80 is
  a cancel, and `backboardd` then skips the rest of the stroke.

The program is ready about 0.4 s after it is started through `simctl spawn`; each event is
answered within 5 ms.

## What the other routes give

The simulator's own input channel makes finger events only (`docs/form-factors.md`, "iPad stylus").
A touch marked as a stylus there is a pencil with no force, tilt or hover. simee still sends a plain
tap or stroke that way: it works on every runtime, and outlives the simee process that sent it.

## Not checked

iOS 26.5 and 18.6 (their runtimes aren't installed on this Mac), so simee refuses pressure, tilt and
hover there. The barrel's double tap and squeeze, which come from the Pencil's accessory and not its
digitizer.
