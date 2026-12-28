---
kind: added
---
On arm64 Linux with KVM, `emu -avd NAME` attaches the gfxstream renderer, on software Vulkan (lavapipe), and `emu -provision` installs it. Images whose GLES isn't ANGLE (API 33 and older, most API 34) are refused with the reason. A full Android boot there is still unverified (#2239).
