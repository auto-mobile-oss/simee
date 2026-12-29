---
kind: changed
---
`host_app` and `prototype` on host ART start faster on a Mac: simee compiles what every app uses of Android once, on the user's own machine, and starts from that. `simee host-app APP --install` or `simee serve` makes it; the answer's `boot_image` says whether a run had it (#5702).
