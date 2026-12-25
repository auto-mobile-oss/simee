---
kind: changed
---
emu asks a booting guest's adbd for a connection every 25 ms for the first 30 s instead of every 500 ms, so adb sees the device sooner after adbd starts (#3933).
