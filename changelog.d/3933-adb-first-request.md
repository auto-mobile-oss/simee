---
kind: fixed
---
adb no longer stays `offline` for the whole run on API 34 x86_64 images: their guest often never answers emu's first request for a connection to adbd, and emu now asks again.
