---
kind: fixed
---
`emu` on x86_64 Linux plays video on Android 15 (API 35): it fixes the image's graphics allocator in memory, as it already did on macOS, so SurfaceFlinger can draw decoded frames. The SDK's image file is never changed.
