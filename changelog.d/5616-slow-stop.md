---
kind: fixed
---
Stopping an Android device on a slow disk: `simee shutdown` waits while the device writes its disks out, where it gave up after 15 s before, and `emu` no longer cuts that short after a signal.
