---
kind: added
---
`network_inspect` with `trust: "image"` works on x86_64 devices on Linux: `emu` adds the CA to the system store in memory at each boot, so a Play Store image without root takes it too (#4728).
