---
kind: fixed
---
`emu` on Linux shares the memory an app maps with `vkMapMemory` with the GPU on API 34 guests (#5317):
the google-xr image, and the others when they are told to draw with ANGLE. The guest maps it through
virtio-gpu, as on API 35 and newer.
