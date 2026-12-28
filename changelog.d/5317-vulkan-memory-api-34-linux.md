---
kind: fixed
---
`emu` on Linux shares the memory an app maps with `vkMapMemory` with the GPU on API 34 phone and
Automotive guests (#5317), which boot there only with `EMU_GUEST_EGL=angle`. Their screen was black and
now shows the launcher and apps. The guest maps the memory through virtio-gpu, as on API 35 and newer.
