# iOS Playground

## Device Events

`DeviceEventsDemo` shows what the app receives from the device, for checks that a call had an effect and not only an answer. `device_events_authenticate` asks for Face ID or Touch ID with no passcode fallback, and `device_events_biometric_result` shows the answer (`accepted`, `failed: not recognized`, `unavailable: not enrolled`). `device_events_shakes` counts shakes while the screen shows. `device_events_url_count` and `device_events_last_url` show the `automobile://` URLs the app was opened with. `automobile://playground/demos/device_events` opens the screen.

## Notifications

`NotificationsDemo` posts a plain notification and a message with a sender, an avatar and a Reply action, and shows the reply and the tap that came back. `automobile://playground/demos/notifications` opens it. Its ids are in [../FIXTURES.md](../FIXTURES.md).

## Tap At Targets

`TapAtTargetsDemo` is a screenshot-only fixture for checking `tapAt` coordinate accuracy. It draws 11 colored targets in a fixed, non-scrolling canvas. T1–T8 are squares of 120, 88, 44, 32, 24, 16, 10, and 6 pt respectively; T9 is a 64×8 pt horizontal bar, T10 an 8×64 pt vertical bar, and T11 a 36 pt circle. Targets are distributed near the upper and lower corners, top and side edges, and center. Their point dimensions stay fixed while positions follow the canvas size.

The target graphics and all labels, including annotations beside the targets 24 pt and smaller, are drawn by one SwiftUI `Canvas`. Its container uses `.accessibilityElement(children: .ignore)` and `.accessibilityLabel("Tap target canvas")`, so individual target text and bounds are absent from the accessibility tree. The result panel remains accessible: `tapat-last-result` shows the latest hit or miss, screen point, and distance from the hit target center (or nearest target center on a miss); `tapat-summary` lists targets not yet hit and counts background misses; `tapat-reset` clears the run; and `tapat-crosshairs-toggle` optionally draws center marks.

To open it directly in Simulator, set `SIMCTL_CHILD_PLAYGROUND_INITIAL_TAB=demos` and `SIMCTL_CHILD_PLAYGROUND_DEEP_LINK=tapAtTargets` for the Playground launch. `PLAYGROUND_INITIAL_TAB` selects the Demos tab, and `PLAYGROUND_DEEP_LINK` makes that tab push `TapAtTargetsDemo` on first appearance.
