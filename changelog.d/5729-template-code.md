---
kind: changed
---
Prototypes on host ART start faster on a Mac: simee compiles the prototype template's own code once and every prototype starts from it. `simee serve` makes it after the first prototype, or `simee host-app APP --install` before a run; the answer's `compiled` says whether a run had it (#5729).
