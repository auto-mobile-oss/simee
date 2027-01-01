---
kind: added
---
On simee's own arm64 CPU, `EMU_ARM_TRIMS=default,animations` sets Android's three animation scales to 0 once the guest has booted (it needs adb on the host's `PATH`): scrolling Settings finishes a frame 20 to 30 % sooner on hosted runners. Not in the default trims, since an app that waits for an animation never sees it (#6365).
