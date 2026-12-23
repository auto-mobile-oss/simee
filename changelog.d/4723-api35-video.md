---
kind: fixed
---
`emu` on x86_64 Linux plays video on the Android 15 (API 35) images `default` and `google_apis`: it fixes their graphics allocator in memory, as it already did on macOS, so SurfaceFlinger can draw decoded frames. The SDK's image file is never changed. The Google Play image isn't covered yet.
