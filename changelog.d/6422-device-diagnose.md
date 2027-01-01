---
kind: added
---
`device_diagnose` says why an iOS simulator is slow, hangs as it boots or went away (#6422): its runtime's image was
unmounted, a daemon keeps crashing (with how often), the boot stands still and at what, or the host is short of memory.
`device_incidents` now also lists simulators that simee booted and that shut down without `shutdown`, with whether the
runtime was still there.
