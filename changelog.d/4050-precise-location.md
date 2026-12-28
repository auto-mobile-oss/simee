---
kind: fixed
---
On Android 12 and later a prototype's precise `location.request` asks for high accuracy. It asked for a balanced one, which never starts
GPS, so a device with no other source gave no position (#4050).
