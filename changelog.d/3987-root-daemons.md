---
kind: added
---
On macOS `host` reports root daemons that spin (`mds`, `bluetoothd`, `WindowServer` and the rest) in `hogs` without running as root: their CPU time comes from their coalition, which the kernel tells any user (#3987). `host` and `devices_usage` also share one pass over the process table a second instead of two, and a process that refuses to be read isn't asked again.
