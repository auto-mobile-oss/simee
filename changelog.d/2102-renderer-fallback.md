---
kind: changed
---
On x86_64 Linux with the QEMU board, where simee's own gfxstream renderer is the default, `emu` now runs Google's instead when simee's doesn't load, and says which one runs and why (#2102). Boots on simee's own x86 board and boots with `-gpu lavapipe` keep simee's and stop with its error. A renderer asked for with `SIMEE_RENDERER_SOURCE` is no longer replaced by the other: the boot stops with the reason, and `-dry-run` reports it.
