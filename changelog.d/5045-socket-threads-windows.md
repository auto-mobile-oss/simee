---
kind: fixed
---
On Windows a connection simee ends lets go of the thread reading it, though the other side stays connected
and silent (#5045): an emulator console session evicted to make room, the Bluetooth link to netsimd, a live
logcat stopped while its guest hangs, and `audio_inject` into an emulator that never answers, which hung
instead of failing.
