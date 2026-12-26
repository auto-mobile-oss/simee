---
kind: fixed
---
An Android AVD with `hw.lcd.vsync` above 60 draws at that rate in `emu` (#5435). At 120 Hz, API 36 kept apps at 60 frames
a second, as it does in the SDK emulator; `emu` now raises the guest's `min_refresh_rate` after a boot, unless it is
already set or the image boots with `-unmodified-image`. `swipe` moves the finger once a frame of such a display, so a
drag can draw that often too.
