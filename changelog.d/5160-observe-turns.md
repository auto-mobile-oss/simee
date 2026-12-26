---
kind: changed
---
`observe`, `watch` and `foreground` on iOS simulators answer sooner: each read looks at how the interface is turned over a display simee keeps open, instead of opening the device three times (#5160).
