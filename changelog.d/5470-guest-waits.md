---
kind: changed
---
Android API 36 on x86_64 Linux with KVM takes 13 to 14% less CPU while it scrolls: its graphics driver sleeps while it waits for the renderer, where it used to spin (#5470). `EMU_GUEST_WAITS=stock` or `-unmodified-image` turns it off.
