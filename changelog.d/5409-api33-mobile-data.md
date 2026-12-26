---
kind: fixed
---
Android: an API 33 device has mobile data, so it has a network without `EMU_VIRTIO_WIFI=1`. The modem describes SIM files the way a USIM does, as stock's does; API 33's radio refused the old form, and the device never finished loading its SIM (#5409).
