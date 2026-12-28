---
kind: fixed
---
`logs` on a running Android device whose emulator was started without `-logcat-output` (by hand, by another tool, or the stock emulator) reads the device's own log; it answered no lines, or another boot's (#4754).
