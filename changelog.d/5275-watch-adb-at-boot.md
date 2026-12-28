---
kind: fixed
---
adb no longer goes `offline` for good at the end of about one boot in eleven of an API 36 watch: the image's USB service could stop adbd after the image had started it for the last time. emu now sets the USB properties that the boot ends with from the start, so nothing stops adbd.
