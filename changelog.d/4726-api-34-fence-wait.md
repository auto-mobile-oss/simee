---
kind: fixed
---
On x86-64 Linux, an app on an API 34 image can no longer hang in a wait for the GPU (#4726). It showed on Wear OS,
where the watch's own UI could hang on a first boot and Android said that Wear OS isn't responding. The fault is in
the image's Vulkan driver; `emu` fixes it in memory, as it does for API 35, on the phone and Automotive images too.
