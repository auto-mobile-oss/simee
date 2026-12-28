---
kind: fixed
---
Vulkan works on Android 11 (API 30) devices on `emu`. The first Vulkan call of any app never returned, so Chrome, whose GPU process makes one, showed a black page and then crashed.
