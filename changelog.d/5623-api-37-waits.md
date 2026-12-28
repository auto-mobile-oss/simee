---
kind: changed
---
emu on Linux with KVM: Android's graphics driver sleeps while it waits for the renderer on API 37.2, 37.0 and 36.1 too. That is 7 to 14% less CPU in a Settings scroll and 4 to 11% less in launcher swipes on GitHub's runners (#5623). `EMU_GUEST_WAITS=stock` turns it off.
