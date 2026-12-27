---
kind: added
---
On x86-64 Linux, `emu` boots API 34 phone images by default, on the image's own ANGLE (#5317). It needs the
renderer that no longer signals an exported fence early (#5355). Older API 34 revisions, Wear OS and
Automotive with the Play Store are still refused; `EMU_GUEST_EGL=angle` tries them.
