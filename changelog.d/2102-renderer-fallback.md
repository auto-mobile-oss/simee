---
kind: changed
---
Where simee's own gfxstream renderer is the default (Linux), `emu` now runs Google's instead when simee's doesn't load, and says which one runs and why (#2102). A renderer asked for with `SIMEE_RENDERER_SOURCE` is no longer replaced by the other: the boot stops with the reason.
