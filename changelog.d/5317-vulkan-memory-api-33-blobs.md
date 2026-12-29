---
kind: fixed
---
`emu` shares the memory an app maps with `vkMapMemory` with the GPU on API 33 guests with software Vulkan too
(#5317): on macOS with `-gpu lavapipe`, `software` or `off`. It needs simee's renderer `simee-2026.12.30` or newer.
