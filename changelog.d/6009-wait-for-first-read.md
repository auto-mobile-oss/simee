---
kind: fixed
---
`wait_for` on Android goes on when the UI reader couldn't read the screen the first time, as on a device that has just booted and is still busy. It gave up at once, while the same failure on a later read was waited through (#6009).
