---
kind: added
---
A recording whose picture changed size, because the device was folded or turned, says which size each part of its video has and where it lies in the frame (`video.pictures` in its manifest). The WebM of a foldable keeps both screens at full size: the open screen used to be shrunk into the closed one's frame. `recording_frame` cuts the black bars off, and `recording_frame {display: outer|inner}` (`simee recording frame --display`) gives the last frame that screen showed. The screens' names come only once a device records its display, which none does yet: until then the names are left out and `display` answers that the recording doesn't say (#6295).
