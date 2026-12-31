---
kind: changed
---
emu on Linux with KVM: Android's graphics driver waits for the renderer as the image ships it again, because apps crashed more when it slept (#6310):
Google Maps, started again and again on API 36, crashed 51 times in 3,330 starts with the sleeps and 20 times in 3,312 without. Android therefore takes more
CPU while it draws than in 0.6.0 to 0.7.1. `EMU_GUEST_WAITS=sleep` turns the sleeps on.
