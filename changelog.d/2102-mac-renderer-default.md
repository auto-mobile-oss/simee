---
kind: changed
---
On Apple silicon Macs `emu` draws with simee's own build of the gfxstream renderer instead of Google's (#2102). `emu -provision` and `simee tooling setup --platform android` install it (2 MB); a Mac that has only Google's keeps using that, and the boot says that `emu -provision-renderer` installs simee's. `SIMEE_RENDERER_SOURCE=prebuilt` goes back to Google's. Their speed on a Mac hasn't been compared yet.
