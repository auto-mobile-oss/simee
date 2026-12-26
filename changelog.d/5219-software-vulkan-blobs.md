---
kind: fixed
---
macOS with software Vulkan (`-gpu lavapipe`, `software`, `off`, or when MoltenVK doesn't start): graphics memory an app maps
is its own until its mapping is gone, and starts as zeroes (#5219). API 34 devices now share that memory with the GPU there
too. Devices from API 33 up need a renderer that can make shared memory: with the one from Google's emulator 37.2.13 the boot
is refused, and `emu -provision-renderer` installs a newer one (`emu -provision` keeps 37.2.13).
