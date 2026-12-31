---
kind: fixed
---
emu, x86_64 images of API 35 and 36: Google Maps and other apps that start graphics on two threads at once crash much less (#6310). The guest's Vulkan
driver could tell one of the threads there was no swapchain; emu now changes the driver in memory so that it doesn't.
