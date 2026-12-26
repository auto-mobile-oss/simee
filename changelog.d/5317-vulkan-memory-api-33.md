---
kind: fixed
---
`emu` on macOS shares the memory an app maps with `vkMapMemory` with the GPU on API 33 and API 34
Automotive guests (#5317). The calls succeeded, but what the app wrote never reached the GPU, and what
the GPU wrote never reached the app, so vertices, textures and uniforms were missing. With a renderer
build `emu` doesn't know, API 34 maps the memory another way, and on API 33 a line on stderr says that
it isn't shared. Software Vulkan (`-gpu lavapipe`, `software` or `off`) on macOS, and Linux and Windows
hosts, still have the problem.
