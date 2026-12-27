---
kind: fixed
---
Android on x86_64 Linux: a device that started on a busy host, such as four at once, could stay on a black
screen and never finish booting (#5423). Android's graphics services sometimes started before the image's GPU
driver was loaded. emu now has it loaded first on every x86_64 image from API 33 on, as it already did on API 37.
