---
kind: changed
---
`emu` on x86_64 Linux draws with simee's own renderer and its lavapipe by default instead of SwiftShader, which cuts emu's CPU per frame while scrolling to about a quarter. `emu -provision-renderer` installs it; without it, or without the X11 libraries lavapipe needs, SwiftShader still runs and `emu` says so. It uses more memory: about 0.7 GB more for four phones at once. `-gpu swiftshader` and `SIMEE_RENDERER_SOURCE=prebuilt` go back.
