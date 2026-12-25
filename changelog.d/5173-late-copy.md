---
kind: fixed
---
`emu` keeps a graphics buffer's memory for 100 ms after the guest frees it, so a copy the renderer was asked for just before still finds the picture instead of empty memory (#5173).
