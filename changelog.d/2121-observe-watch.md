---
kind: added
---
`observe`, `watch`, `observe_stop` and `act` (#2121, #2118, #2429): every window on every display with its accessibility tree in one read by a resident reader on the device (Android: a UiAutomation server started with `app_process`, no APK; iOS: an in-device accessibility helper), diffs as the screen changes, and accessibility actions on a node, in wire format v1 (docs/observe.md).
