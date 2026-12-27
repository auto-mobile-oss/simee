---
kind: fixed
---
With simee's own renderer (the default on Linux and Apple silicon Macs), a screen or a video no longer shows an unfinished frame when an app destroys or resets a Vulkan fence right after it exported it (#5355), and a color buffer whose image is replaced forgets the old image's fence (#5289). A video frame with more rows or columns than its buffer, such as 1920x1088 for 1920x1080, is clipped where the picture used to stop changing (#5444).
