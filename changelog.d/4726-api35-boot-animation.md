---
kind: fixed
---
`emu` on x86_64 Linux no longer leaves some boots of the Android 15 (API 35) `default` image stuck on the boot animation: it fixes a fence wait in the image's Vulkan driver in memory (#4726). The SDK's image file is never changed.
