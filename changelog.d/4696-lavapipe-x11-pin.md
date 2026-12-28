---
kind: fixed
---
simee's pinned lavapipe is now `lavapipe-26.2.8-2`, built with X11. `lavapipe-26.2.8-1` lacked `VK_KHR_surface` and `VK_KHR_xcb_surface`, so gfxstream could not create its Vulkan instance and Android never booted on it (#4696). The driver now needs the host's X client libraries (`libX11`, `libX11-xcb`, `libxcb` and its `dri3`, `present`, `randr`, `shm`, `sync` and `xfixes` extensions, `libxshmfence`).
