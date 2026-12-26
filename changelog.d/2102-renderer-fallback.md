---
kind: changed
---
On Apple silicon Macs and on x86_64 Linux with the QEMU board, `emu`, whose default is simee's own gfxstream renderer, now runs Google's instead when simee's doesn't load, and says which one runs and why (#2102). Boots on simee's own x86 board and Linux boots with `-gpu lavapipe` keep simee's and stop with its error. A renderer asked for with `SIMEE_RENDERER_SOURCE` is no longer replaced by the other: the boot stops with the reason, and `-dry-run` reports it.
