---
kind: changed
---
emu on Linux with KVM: the Play Store images of API 35 and 36 use less CPU while Android draws, as the other images already did: the graphics driver sleeps while it waits for the renderer (#5968). `EMU_GUEST_WAITS=stock` boots it as shipped.
