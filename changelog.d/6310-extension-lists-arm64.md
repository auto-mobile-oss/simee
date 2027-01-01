---
kind: fixed
---
emu, arm64 images of API 35 and 36, Apple silicon Macs included: apps that start graphics on two threads at once, Google Maps among them, crash less
(#6310). The guest's Vulkan driver could tell one of the threads there was no swapchain; emu now changes the driver in memory so that it doesn't.
