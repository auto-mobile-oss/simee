---
kind: fixed
---
On x86-64 Linux, videos play on API 34 phone and Wear OS images booted with `EMU_GUEST_EGL=angle`, with the
right colors (#5317). The image's decoder crashed before. `emu` fixes a few bytes of the image's Vulkan driver in
memory, and says so in the boot plan. The images are still refused by default, because a screenshot can be
unfinished (#5355).
