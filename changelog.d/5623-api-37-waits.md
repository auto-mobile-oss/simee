---
kind: changed
---
emu on Linux with KVM: Android's graphics driver sleeps while it waits for the renderer on API 37.2, 37.0 and 36.1 too, so scrolling takes less CPU (#5623). `EMU_GUEST_WAITS=stock` turns it off.
