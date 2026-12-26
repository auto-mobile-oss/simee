---
kind: fixed
---
macOS with software Vulkan (`-gpu lavapipe`, `software`, `off`, or when MoltenVK doesn't start): graphics memory an app maps
is its own until its mapping is gone, and starts as zeroes (#5219). Devices from API 33 up need a renderer that can
make shared memory there: `emu -provision-renderer` installs one, and the boot stops with that advice when the
renderer is the one from Google's emulator 37.2.13.
